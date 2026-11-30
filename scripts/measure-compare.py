"""Compares the measure rows of a filter between a base commit and the working tree.

    python scripts/measure-compare.py <base> <filter>

Builds the base in a temporary worktree with a separate target folder, runs the rows five times on each build,
alternated, and prints the five medians of each row with their range. Both builds align their code the same way.
A row of the working tree is slower or faster when the median of its five medians leaves the range of the base.
"""

import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
import time
from pathlib import Path

RUNS = 5
ROW_LINE = re.compile(r"^(?:test \S+ \.\.\. )?(?P<name>.+): (?P<best>[0-9.]+) ms best, (?P<median>[0-9.]+) ms median, ")
ROOT = Path(__file__).resolve().parent.parent
ALIGNED_RUSTFLAGS = "-C llvm-args=-align-all-functions=6 -C llvm-args=-align-all-nofallthru-blocks=5"


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: python scripts/measure-compare.py <base> <filter>")
    base, row_filter = sys.argv[1], sys.argv[2]
    started = time.monotonic()
    commit = read_git(["rev-parse", "--short", base])
    work_dir = Path(tempfile.mkdtemp(prefix="nak-measure-compare-"))
    tree = work_dir / "tree"
    env = dict(os.environ, CARGO_INCREMENTAL="0", NAK_DATA_DIR=str(work_dir / "data"))
    (work_dir / "data").mkdir()
    try:
        subprocess.run(["git", "worktree", "add", "--detach", str(tree), commit], cwd=ROOT, check=True)
        builds = {
            "base": build(tree, dict(env, CARGO_TARGET_DIR=str(work_dir / "target"))),
            "work": build(ROOT, env),
        }
        medians = {label: {} for label in builds}
        for run in range(RUNS):
            order = ["base", "work"] if run % 2 == 0 else ["work", "base"]
            for label in order:
                print(f"run {run + 1} of {RUNS}, {label}", file=sys.stderr, flush=True)
                for name, median in run_rows(builds[label], row_filter, env).items():
                    medians[label].setdefault(name, []).append(median)
        print_table(commit, medians)
    finally:
        subprocess.run(["git", "worktree", "remove", "--force", str(tree)], cwd=ROOT)
        shutil.rmtree(work_dir, ignore_errors=True)
    minutes, seconds = divmod(round(time.monotonic() - started), 60)
    print(f"\nThe comparison took {minutes} min {seconds} s.")


def read_git(args):
    return subprocess.run(["git", *args], cwd=ROOT, check=True, capture_output=True, text=True).stdout.strip()


def build(tree, env):
    """Builds the guests and every test binary of `tree` in the measure profile, and returns the binaries.

    The guests keep the target folder of their tree, since the rows read their ELFs from `guests/target`. The test
    binaries start every function on a line of 64 bytes and every jump target on 32 bytes, so a row moves with the
    code it runs and stays put when unrelated code shifts.
    """
    guest_env = {key: value for key, value in env.items() if key not in ("CARGO_TARGET_DIR", "RUSTFLAGS")}
    run_build(["cargo", "build", "--release", "--offline"], tree / "guests", guest_env)
    output = run_build(
        ["cargo", "test", "--workspace", "--offline", "--profile", "measure", "--no-run", "--message-format=json"],
        tree,
        dict(env, RUSTFLAGS=ALIGNED_RUSTFLAGS),
    )
    binaries = []
    for line in output.splitlines():
        if not line.startswith("{"):
            continue
        message = json.loads(line)
        if message.get("reason") == "compiler-artifact" and message.get("executable") and message["profile"]["test"]:
            binaries.append((message["executable"], tree))
    return binaries


def run_build(command, cwd, env):
    print(f"building {cwd}", file=sys.stderr, flush=True)
    done = subprocess.run(command, cwd=cwd, env=env, capture_output=True, text=True)
    if done.returncode != 0:
        sys.stderr.write(done.stdout + done.stderr)
        sys.exit(f"the build in {cwd} failed")
    return done.stdout


def run_rows(binaries, row_filter, env):
    rows = {}
    for binary, tree in binaries:
        command = [binary, "--ignored", "--nocapture", "--test-threads=1", row_filter]
        done = subprocess.run(command, cwd=tree, env=env, capture_output=True, text=True)
        if done.returncode != 0:
            sys.stderr.write(done.stdout + done.stderr)
            sys.exit(f"the rows of {binary} failed")
        for line in done.stdout.splitlines():
            match = ROW_LINE.match(line)
            if match:
                rows[match["name"]] = float(match["median"])
    return rows


def print_table(commit, medians):
    print(f"\nmedians in ms, base {commit} and the working tree, {RUNS} runs each")
    for name, base in medians["base"].items():
        work = medians["work"].get(name, [])
        low, high = min(base), max(base)
        middle = sorted(work)[len(work) // 2] if work else 0
        if not work:
            verdict = "absent in the working tree"
        elif middle > high:
            verdict = f"median {middle:.3f}, above the range of the base by {(middle - high) / high * 100:.1f} %"
        elif middle < low:
            verdict = f"median {middle:.3f}, below the range of the base by {(low - middle) / low * 100:.1f} %"
        else:
            verdict = f"median {middle:.3f}, inside the range of the base"
        print(f"\n{name}")
        print(f"  base  {format_values(base)}  range {low:.3f} .. {high:.3f}  ({spread(base):.1f} %)")
        if work:
            print(f"  work  {format_values(work)}  range {min(work):.3f} .. {max(work):.3f}  ({spread(work):.1f} %)")
        print(f"  {verdict}")
    for name in medians["work"].keys() - medians["base"].keys():
        print(f"\n{name}\n  work  {format_values(medians['work'][name])}\n  absent in the base")


def format_values(values):
    return " ".join(f"{value:9.3f}" for value in values)


def spread(values):
    return (max(values) - min(values)) / min(values) * 100


if __name__ == "__main__":
    main()
