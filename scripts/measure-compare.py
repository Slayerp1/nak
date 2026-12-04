"""Keeps the measure builds of commits and compares named measure rows of two kept builds.

    python scripts/measure-compare.py keep <folder>
    python scripts/measure-compare.py <base folder> <work folder> <name> [<name> ...]

`keep` builds the tree the script runs in and copies three kinds of files into `<folder>`: the workspace test
binaries that list a `measure_` test, the guest ELFs of `guests/` into `<folder>/guests`, and the `doom.nak` at the
root of the tree. It packs `doom.nak` first when the root lacks it. The test binaries build under the `measure`
profile and align functions to 64 bytes and non-fallthrough jump targets to 32 bytes, so unrelated layout shifts do
not skew timings. The kept build of a commit goes to `scratch/measure_builds/<tree>`, where `<tree>` is the first 8
characters of `git rev-parse <commit>^{tree}`. The tree stays the same when a commit gets new dates and a new hash.
After such a build the script removes older kept builds of that folder, each dated by the newest commit of its tree.
The six newest stay. Of the older ones, the newest of each 7-day span of the last 28 days stays, then the newest of
each 30-day span of the 90 days before them. A folder whose name is not the tree of a commit stays.

The compare mode runs the named tests on two kept builds and builds no code. A name is the full path of a test or its
last `::` part, and it has to match exactly one test of the base build. Before the runs it prints the minutes each
test took in its last comparison, which `scratch/measure_builds/row_minutes.json` keeps. Each test runs five times per
build in alternating order, flipping which build runs first on each round. It runs as a separate process in the kept
folder, with `NAK_GUEST_ELF_DIR` and `NAK_DOOM_IMAGE` naming the guests and the DOOM image of that folder and a fresh
`NAK_DATA_DIR`. The script prints the five medians and the range of each row. A work row counts as slower or faster
when the median of its five runs falls outside the base range, and the last lines name each row above the range. It
stops at the first run when a row prints that it is skipped because a variable is not set.

Both modes take turns with other sessions through two files. `keep` creates the file of `NAK_BUILD_FILE` for its
build once the file of `NAK_HOLD_FILE` is gone. The compare mode creates the file of `NAK_HOLD_FILE` once neither
that file nor the file of `NAK_BUILD_FILE` exists, and then waits until no `cargo` or `rustc` runs. Each mode looks
again every 30 seconds and removes the file it created at its end, after a failure too.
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
import tomllib
from pathlib import Path
from typing import NamedTuple

RUNS = 5
ROW_LINE = re.compile(r"^(?:test \S+ \.\.\. )?(?P<name>.+): (?P<best>[0-9.]+) ms best, (?P<median>[0-9.]+) ms median, ")
SKIPPED_LINE = re.compile(r"^(?P<variable>[A-Z][A-Z0-9_]*) is not set, so .+ is skipped$")
TEST_LINE = re.compile(r"^(?P<path>\S+): test$")
ROOT = Path(__file__).resolve().parent.parent
ALIGNED_RUSTFLAGS = "-C llvm-args=-align-all-functions=6 -C llvm-args=-align-all-nofallthru-blocks=5"
HOLD_VARIABLE = "NAK_HOLD_FILE"
BUILD_VARIABLE = "NAK_BUILD_FILE"
GUEST_ELF_DIR_VARIABLE = "NAK_GUEST_ELF_DIR"
DOOM_IMAGE_VARIABLE = "NAK_DOOM_IMAGE"
DATA_DIR_VARIABLE = "NAK_DATA_DIR"
HOLD_POLL_SECONDS = 30
BUILD_PROCESSES = {"cargo", "rustc"}
BUILD_POLL_SECONDS = 5
USAGE = (
    "usage: python scripts/measure-compare.py keep <folder>\n"
    "       python scripts/measure-compare.py <base folder> <work folder> <name> [<name> ...]"
)
MEASURE_PREFIX = "measure_"
BINARY_SUFFIX = ".exe" if os.name == "nt" else ""
GUEST_ELF_DIR = Path("guests/target/riscv32im-unknown-none-elf/release")
DOOM_ELF = Path("guests/doom/target/riscv32im-unknown-none-elf/release/doom")
DOOM_KEY = "dev.key"
DOOM_IMAGE = "doom.nak"
KEPT_GUESTS = "guests"
KEPT_BUILDS = ("scratch", "measure_builds")
ROW_MINUTES = ROOT.joinpath(*KEPT_BUILDS, "row_minutes.json")
NEWEST_KEPT = 6
TREE_NAME_LENGTH = 8
DAY_SECONDS = 24 * 60 * 60
WEEK_DAYS = 7
WEEKS_KEPT_DAYS = 28
MONTH_DAYS = 30
MONTHS_KEPT_DAYS = 90

class TestBinary(NamedTuple):
    executable: Path
    package: str
    target: str

class MeasureTest(NamedTuple):
    binary: str
    path: str

def main():
    arguments = sys.argv[1:]
    if len(arguments) == 2 and arguments[0] == "keep":
        keep_build(Path(arguments[1]).resolve())
    elif len(arguments) >= 3:
        compare_builds(Path(arguments[0]).resolve(), Path(arguments[1]).resolve(), arguments[2:])
    else:
        sys.exit(USAGE)

def keep_build(folder):
    started = time.monotonic()
    if folder.exists() and any(folder.iterdir()):
        sys.exit(f"{folder} holds files already, remove it first or name another folder")
    build_file = read_turn_file(BUILD_VARIABLE)
    is_turn_taken = build_file is not None and take_turn(
        build_file, read_turn_file(HOLD_VARIABLE), "measure-compare keep", waits_for_own_kind=False
    )
    try:
        env = dict(os.environ, CARGO_INCREMENTAL="0")
        binaries = build(ROOT, env)
        doom_image = find_doom_image(env)
    finally:
        if is_turn_taken:
            build_file.unlink(missing_ok=True)
    kept = [binary for binary in binaries if any(MEASURE_PREFIX in path for path in list_tests(binary.executable))]
    folder.mkdir(parents=True, exist_ok=True)
    try:
        copy_kept_files(folder, kept, doom_image)
    except BaseException:
        shutil.rmtree(folder, ignore_errors=True)
        raise
    minutes, seconds = divmod(round(time.monotonic() - started), 60)
    print(f"kept {folder} in {minutes} min {seconds} s")
    remove_old_kept_builds(folder)

def compare_builds(base_folder, work_folder, names):
    started = time.monotonic()
    builds = {"base": base_folder, "work": work_folder}
    for folder in builds.values():
        if not folder.is_dir():
            sys.exit(f"{folder} is not a folder of a kept build")
    tests = {label: collect_tests(folder) for label, folder in builds.items()}
    chosen = choose_tests(names, tests["base"])
    row_minutes = read_row_minutes()
    print_plan(chosen, tests["work"], row_minutes)
    hold_file = read_turn_file(HOLD_VARIABLE)
    is_holding = hold_file is not None
    if is_holding:
        take_turn(hold_file, read_turn_file(BUILD_VARIABLE), "measure-compare", waits_for_own_kind=True)
    work_dir = Path(tempfile.mkdtemp(prefix="nak-measure-compare-"))
    try:
        if is_holding:
            wait_for_other_builds()
        medians, seconds = run_comparison(builds, chosen, tests["work"], work_dir)
        if not medians["base"] and not medians["work"]:
            sys.exit("the chosen tests printed no row in either build")
        print_table(builds, medians)
        write_row_minutes(row_minutes, seconds)
    finally:
        shutil.rmtree(work_dir, ignore_errors=True)
        if is_holding:
            hold_file.unlink(missing_ok=True)
    minutes, seconds = divmod(round(time.monotonic() - started), 60)
    print(f"\nThe comparison took {minutes} min {seconds} s.")

def read_turn_file(variable):
    return Path(os.environ[variable]) if os.environ.get(variable) else None

def take_turn(own_file, other_file, holder, waits_for_own_kind):
    """Creates `own_file` once `other_file` is gone, and gives way to an `other_file` written meanwhile.

    Returns whether it created `own_file`. An `own_file` of another session makes it wait when `waits_for_own_kind` is
    set, and otherwise lets it go on without the file, since builds run side by side.
    """
    is_reported = False
    own_file.parent.mkdir(parents=True, exist_ok=True)
    while True:
        if other_file is None or not other_file.exists():
            try:
                with open(own_file, "x", encoding="utf-8") as file:
                    print(f"{holder} pid {os.getpid()} since {time.strftime('%H:%M:%S')}", file=file)
            except FileExistsError:
                if not waits_for_own_kind:
                    return False
            else:
                if other_file is None or not other_file.exists():
                    return True
                own_file.unlink(missing_ok=True)
        if not is_reported:
            print(f"{holder} waits for its turn", file=sys.stderr, flush=True)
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
    """Returns `name pid` of each `cargo` or `rustc` process, all of another session before the runs start."""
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
    """Builds the guest ELFs and the workspace test binaries in `tree` under the `measure` profile.

    Guest crates build into `tree/guests/target`. Test binaries align functions to 64 bytes and non-fallthrough jump
    targets to 32 bytes so unrelated layout shifts do not skew timings. Returns a `TestBinary` for every test binary.
    """
    guest_env = {key: value for key, value in env.items() if key not in ("CARGO_TARGET_DIR", "RUSTFLAGS")}
    run_build("building the guests", ["cargo", "build", "--release", "--offline"], tree / "guests", guest_env)
    output = run_build(
        "building the test binaries",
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
            package = read_package_name(Path(message["manifest_path"]))
            binaries.append(TestBinary(Path(message["executable"]), package, message["target"]["name"]))
    return binaries

def find_doom_image(env):
    image = ROOT / DOOM_IMAGE
    if image.exists():
        return image
    if not (ROOT / DOOM_ELF).exists():
        sys.exit(f"{image} is missing and so is {ROOT / DOOM_ELF}, build guests/doom first")
    command = ["cargo", "run", "--offline", "--release", "-p", "nak-pack", "--", "pack", DOOM_ELF.as_posix()]
    run_build(f"packing {image}", [*command, "--key", DOOM_KEY, "--out", DOOM_IMAGE], ROOT, env)
    return image

def run_build(label, command, cwd, env):
    print(label, file=sys.stderr, flush=True)
    done = subprocess.run(command, cwd=cwd, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if done.returncode != 0:
        sys.stderr.write(done.stdout + done.stderr)
        sys.exit(f"{label} in {cwd} failed")
    return done.stdout

def read_package_name(manifest):
    return tomllib.loads(manifest.read_text(encoding="utf-8"))["package"]["name"]

def list_tests(executable):
    command = [str(executable), "--list", "--ignored"]
    done = subprocess.run(command, capture_output=True, text=True, encoding="utf-8", errors="replace")
    if done.returncode != 0:
        sys.stderr.write(done.stdout + done.stderr)
        sys.exit(f"{executable} did not list its tests")
    return [match["path"] for match in map(TEST_LINE.match, done.stdout.splitlines()) if match]

def copy_kept_files(folder, kept, doom_image):
    packages = [binary.package for binary in kept]
    for binary in kept:
        stem = binary.package if packages.count(binary.package) == 1 else f"{binary.package}_{binary.target}"
        target = folder / f"{stem.replace('-', '_')}{BINARY_SUFFIX}"
        shutil.copy2(binary.executable, target)
        print(f"kept {target.name} of {binary.executable.name}")
    guests = folder / KEPT_GUESTS
    guests.mkdir()
    elves = [elf for elf in sorted((ROOT / GUEST_ELF_DIR).iterdir()) if elf.is_file() and "." not in elf.name]
    for elf in elves:
        shutil.copy2(elf, guests / elf.name)
    print(f"kept {len(elves)} guest ELFs, {', '.join(elf.name for elf in elves)}")
    shutil.copy2(doom_image, folder / DOOM_IMAGE)
    print(f"kept {DOOM_IMAGE} of {doom_image}")

def remove_old_kept_builds(folder):
    parent = folder.parent
    tree_times = collect_tree_times()
    if (parent.parent.name, parent.name) != KEPT_BUILDS or folder.name not in tree_times:
        return
    dated = [(tree_times[child.name], child.name) for child in parent.iterdir() if child.name in tree_times]
    dated.sort(reverse=True)
    now = time.time()
    spans = set()
    for committed, name in dated[NEWEST_KEPT:]:
        span = find_kept_span(now - committed)
        if span is None or span in spans:
            shutil.rmtree(parent / name)
            print(f"removed {parent / name}, a commit of {time.strftime('%Y-%m-%d', time.localtime(committed))}")
        else:
            spans.add(span)

def collect_tree_times():
    command = ["git", "log", "--all", "--format=%T %ct"]
    listed = subprocess.run(command, cwd=ROOT, capture_output=True, text=True, check=True).stdout
    tree_times = {}
    for line in listed.splitlines():
        tree, committed = line.split()
        name = tree[:TREE_NAME_LENGTH]
        tree_times[name] = max(int(committed), tree_times.get(name, 0))
    return tree_times

def find_kept_span(age_seconds):
    days = max(age_seconds, 0) / DAY_SECONDS
    if days < WEEKS_KEPT_DAYS:
        return ("week", int(days // WEEK_DAYS))
    if days < WEEKS_KEPT_DAYS + MONTHS_KEPT_DAYS:
        return ("month", int((days - WEEKS_KEPT_DAYS) // MONTH_DAYS))
    return None

def collect_tests(folder):
    tests = []
    for binary in sorted(folder.iterdir()):
        if binary.is_file() and binary.suffix == BINARY_SUFFIX:
            tests.extend(MeasureTest(binary.name, path) for path in list_tests(binary))
    return tests

def choose_tests(names, base_tests):
    chosen = []
    refusals = []
    for name in names:
        matches = [test for test in base_tests if name in (test.path, test.path.rsplit("::", 1)[-1])]
        if not matches:
            refusals.append(f"{name} matches no ignored test of the base build")
        elif len(matches) > 1:
            listed = ", ".join(format_test(test) for test in matches)
            refusals.append(f"{name} matches {len(matches)} tests of the base build, {listed}")
        elif matches[0] not in chosen:
            chosen.append(matches[0])
    if refusals:
        sys.exit("\n".join(refusals))
    return chosen

def read_row_minutes():
    if not ROW_MINUTES.exists():
        return {}
    try:
        return json.loads(ROW_MINUTES.read_text(encoding="utf-8"))
    except json.JSONDecodeError:
        sys.exit(f"{ROW_MINUTES} does not hold valid JSON, fix it or remove it")

def print_plan(chosen, work_tests, row_minutes):
    print("the tests to run, with the minutes of their last comparison")
    total = 0.0
    unknown = 0
    for test in chosen:
        minutes = row_minutes.get(format_minutes_key(test))
        if minutes is None:
            unknown += 1
            spent = "no earlier time"
        else:
            total += minutes
            spent = f"{minutes:.2f} min"
        absent = "" if test in work_tests else ", absent in the work build"
        print(f"  {format_test(test)}, {spent}{absent}")
    without = f", {unknown} of {len(chosen)} without an earlier time" if unknown else ""
    print(f"  sum {total:.2f} min{without}", flush=True)

def run_comparison(builds, chosen, work_tests, work_dir):
    medians = {label: {} for label in builds}
    seconds = {test: 0.0 for test in chosen}
    for run in range(RUNS):
        order = ["base", "work"] if run % 2 == 0 else ["work", "base"]
        for label in order:
            print(f"run {run + 1} of {RUNS}, {label}", file=sys.stderr, flush=True)
            for test in chosen:
                if label == "work" and test not in work_tests:
                    continue
                started = time.monotonic()
                rows = run_test(builds[label], test, work_dir)
                seconds[test] += time.monotonic() - started
                for name, median in rows.items():
                    medians[label].setdefault(name, []).append(median)
    return medians, seconds

def run_test(folder, test, work_dir):
    data = Path(tempfile.mkdtemp(prefix="data-", dir=work_dir))
    env = dict(
        os.environ,
        **{
            GUEST_ELF_DIR_VARIABLE: str(folder / KEPT_GUESTS),
            DOOM_IMAGE_VARIABLE: str(folder / DOOM_IMAGE),
            DATA_DIR_VARIABLE: str(data),
        },
    )
    command = [str(folder / test.binary), "--ignored", "--nocapture", "--test-threads=1", "--exact", test.path]
    try:
        done = subprocess.run(
            command, cwd=folder, env=env, capture_output=True, text=True, encoding="utf-8", errors="replace"
        )
    finally:
        shutil.rmtree(data, ignore_errors=True)
    if done.returncode != 0:
        sys.stderr.write(done.stdout + done.stderr)
        sys.exit(f"{format_test(test)} failed in {folder}")
    rows = {}
    for line in done.stdout.splitlines():
        skipped = SKIPPED_LINE.match(line)
        if skipped:
            sys.exit(f"{line}, set {skipped['variable']} and compare again")
        match = ROW_LINE.match(line)
        if match:
            rows[match["name"]] = float(match["median"])
    return rows

def write_row_minutes(row_minutes, seconds):
    for test, spent in seconds.items():
        row_minutes[format_minutes_key(test)] = round(spent / 60, 3)
    ROW_MINUTES.parent.mkdir(parents=True, exist_ok=True)
    ROW_MINUTES.write_text(json.dumps(row_minutes, indent=2, sort_keys=True) + "\n", encoding="utf-8")

def print_table(builds, medians):
    print(f"\nmedians in ms, base {builds['base'].name} and work {builds['work'].name}, {RUNS} runs each")
    above = []
    for name, base in medians["base"].items():
        work = medians["work"].get(name, [])
        low, high = min(base), max(base)
        middle = sorted(work)[len(work) // 2] if work else 0
        if not work:
            verdict = "absent in the work build"
        elif middle > high:
            verdict = f"median {middle:.3f}, above the range of the base by {format_percent(middle - high, high)}"
            above.append(f"{name}, {format_percent(middle - high, high)}")
        elif middle < low:
            verdict = f"median {middle:.3f}, below the range of the base by {format_percent(low - middle, low)}"
        else:
            verdict = f"median {middle:.3f}, inside the range of the base"
        print(f"\n{name}")
        print(f"  base  {format_values(base)}  range {low:.3f} .. {high:.3f}  ({format_spread(base)})")
        if work:
            print(f"  work  {format_values(work)}  range {min(work):.3f} .. {max(work):.3f}  ({format_spread(work)})")
        print(f"  {verdict}")
    for name, work in medians["work"].items():
        if name not in medians["base"]:
            print(f"\n{name}\n  work  {format_values(work)}\n  absent in the base build")
    print(f"\n{len(above)} of {len(medians['base'])} rows above the range of the base")
    for row in above:
        print(f"  {row}")

def format_test(test):
    return f"{test.path} of {Path(test.binary).stem}"

def format_minutes_key(test):
    return f"{Path(test.binary).stem}::{test.path}"

def format_values(values):
    return " ".join(f"{value:9.3f}" for value in values)

def format_spread(values):
    return format_percent(max(values) - min(values), min(values))

def format_percent(part, whole):
    return f"{part / whole * 100:.1f} %" if whole else "n/a"

if __name__ == "__main__":
    main()
