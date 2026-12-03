"""Compares measure benchmark rows matching a filter between a base commit and the working tree.

    python scripts/measure-compare.py <base> <filter>

With `NAK_HOLD_FILE` set, creates that file, which other sessions read before each build, and waits until no `cargo`
or `rustc` of another session runs. While the file of `NAK_BUILD_FILE`, which a building session writes, or the hold
file of another measurement exists, looks again every 30 seconds before it creates its own. Checks out `<base>` in a temporary git worktree with its own target folder and
builds both trees with identical code alignment. Runs matching rows five times per build in alternating order,
flipping which build runs first on each round, and prints each row's five medians and range. A working tree row
counts as slower or faster when the median of its five runs falls outside the base range, and the last lines name
each row above the range. Stops at the first run when a row prints that it is skipped because a variable such as
`NAK_DOOM_IMAGE` is not set. Removes the temporary worktree and target folder before exiting, including after a failed
build (a forced kill can leave them under the system temp directory), and removes the hold file when it created it.
"""

import csv
import io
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
SKIPPED_LINE = re.compile(r"^(?P<variable>[A-Z][A-Z0-9_]*) is not set, so .+ is skipped$")
ROOT = Path(__file__).resolve().parent.parent
ALIGNED_RUSTFLAGS = "-C llvm-args=-align-all-functions=6 -C llvm-args=-align-all-nofallthru-blocks=5"
HOLD_VARIABLE = "NAK_HOLD_FILE"
BUILD_VARIABLE = "NAK_BUILD_FILE"
HOLD_POLL_SECONDS = 30
BUILD_PROCESSES = {"cargo", "rustc"}
BUILD_POLL_SECONDS = 5


def main():
    if len(sys.argv) != 3:
        sys.exit("usage: python scripts/measure-compare.py <base> <filter>")
    base, row_filter = sys.argv[1], sys.argv[2]
    if not row_filter:
        sys.exit("the filter is empty, give a part of the names of the rows to compare")
    started = time.monotonic()
    commit = find_commit(base)
    hold_file = Path(os.environ[HOLD_VARIABLE]) if os.environ.get(HOLD_VARIABLE) else None
    build_file = Path(os.environ[BUILD_VARIABLE]) if os.environ.get(BUILD_VARIABLE) else None
    is_holding = hold_file is not None
    if is_holding:
        take_hold(hold_file, build_file)
    work_dir = Path(tempfile.mkdtemp(prefix="nak-measure-compare-"))
    tree = work_dir / "tree"
    env = dict(os.environ, CARGO_INCREMENTAL="0", NAK_DATA_DIR=str(work_dir / "data"))
    (work_dir / "data").mkdir()
    try:
        if hold_file is not None:
            wait_for_other_builds()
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
        if not medians["base"] and not medians["work"]:
            sys.exit(f"no row matches {row_filter!r} in either build")
        print_table(commit, medians)
    finally:
        if tree.exists():
            subprocess.run(["git", "worktree", "remove", "--force", str(tree)], cwd=ROOT)
        shutil.rmtree(work_dir, ignore_errors=True)
        subprocess.run(["git", "worktree", "prune"], cwd=ROOT)
        if is_holding:
            hold_file.unlink(missing_ok=True)
    minutes, seconds = divmod(round(time.monotonic() - started), 60)
    print(f"\nThe comparison took {minutes} min {seconds} s.")


def find_commit(base):
    command = ["git", "rev-parse", "--verify", "--short", f"{base}^{{commit}}"]
    found = subprocess.run(command, cwd=ROOT, capture_output=True, text=True)
    if found.returncode != 0:
        sys.exit(f"{base} is not a commit of this repository")
    return found.stdout.strip()


def take_hold(hold_file, build_file):
    """Creates `hold_file` once neither it nor `build_file` exists, and gives way to a build file written meanwhile."""
    is_reported = False
    hold_file.parent.mkdir(parents=True, exist_ok=True)
    while True:
        if build_file is None or not build_file.exists():
            try:
                with open(hold_file, "x", encoding="utf-8") as file:
                    print(f"measure-compare pid {os.getpid()} since {time.strftime('%H:%M:%S')}", file=file)
            except FileExistsError:
                pass
            else:
                if build_file is None or not build_file.exists():
                    return
                hold_file.unlink(missing_ok=True)
        if not is_reported:
            print("waiting for a build or another measurement to finish", file=sys.stderr, flush=True)
            is_reported = True
        time.sleep(HOLD_POLL_SECONDS)


def wait_for_other_builds():
    """Waits until no `cargo` or `rustc` runs, since a build started before the hold file existed does not read it."""
    is_reported = False
    while True:
        running = sorted(find_build_processes())
        if not running:
            return
        if not is_reported:
            print(f"waiting for {', '.join(running)} to finish", file=sys.stderr, flush=True)
            is_reported = True
        time.sleep(BUILD_POLL_SECONDS)


def find_build_processes():
    """Returns `name pid` of each `cargo` or `rustc` process, all of another session before the builds start."""
    if os.name == "nt":
        command = [
            "powershell", "-NoProfile", "-Command",
            "Get-CimInstance Win32_Process | Select-Object ProcessId,Name | ConvertTo-Csv -NoTypeInformation",
        ]
        listing = subprocess.run(command, capture_output=True, text=True, check=True).stdout
        rows = [(row["ProcessId"], row["Name"].removesuffix(".exe")) for row in csv.DictReader(io.StringIO(listing))]
    else:
        listing = subprocess.run(["ps", "-eo", "pid=,comm="], capture_output=True, text=True, check=True).stdout
        rows = [tuple(line.split(None, 1)) for line in listing.splitlines()]
    return {f"{name} {pid}" for pid, name in rows if name in BUILD_PROCESSES}


def build(tree, env):
    """Builds the guest ELFs and workspace test binaries in `tree` under the `measure` profile.

    Guest crates build into `tree/guests/target`, where the benchmark rows load their ELFs. Test binaries align
    functions to 64 bytes and non-fallthrough jump targets to 32 bytes so unrelated layout shifts do not skew
    timings. Returns `(executable, tree)` pairs for every test binary.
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
            skipped = SKIPPED_LINE.match(line)
            if skipped:
                sys.exit(f"{line}, set {skipped['variable']} and compare again")
            match = ROW_LINE.match(line)
            if match:
                rows[match["name"]] = float(match["median"])
    return rows


def print_table(commit, medians):
    print(f"\nmedians in ms, base {commit} and the working tree, {RUNS} runs each")
    above = []
    for name, base in medians["base"].items():
        work = medians["work"].get(name, [])
        low, high = min(base), max(base)
        middle = sorted(work)[len(work) // 2] if work else 0
        if not work:
            verdict = "absent in the working tree"
        elif middle > high:
            verdict = f"median {middle:.3f}, above the range of the base by {format_percent(middle - high, high)}"
            above.append(f"{name}, {format_percent(middle - high, high)}")
        elif middle < low:
            verdict = f"median {middle:.3f}, below the range of the base by {format_percent(low - middle, low)}"
        else:
            verdict = f"median {middle:.3f}, inside the range of the base"
        print(f"\n{name}")
        print(f"  base  {format_values(base)}  range {low:.3f} .. {high:.3f}  ({spread(base)})")
        if work:
            print(f"  work  {format_values(work)}  range {min(work):.3f} .. {max(work):.3f}  ({spread(work)})")
        print(f"  {verdict}")
    for name, work in medians["work"].items():
        if name not in medians["base"]:
            print(f"\n{name}\n  work  {format_values(work)}\n  absent in the base")
    print(f"\n{len(above)} of {len(medians['base'])} rows above the range of the base")
    for row in above:
        print(f"  {row}")


def format_values(values):
    return " ".join(f"{value:9.3f}" for value in values)


def spread(values):
    return format_percent(max(values) - min(values), min(values))


def format_percent(part, whole):
    return f"{part / whole * 100:.1f} %" if whole else "n/a"


if __name__ == "__main__":
    main()
