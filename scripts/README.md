# Scripts

## Release builds

`release.py` runs each step of `release.yml` and `nightly.yml`, so a step runs the same way on a runner and on a local machine. `check-paths` fails when a binary holds a path of the machine that built it.

```bash
python scripts/release.py build --target x86_64-unknown-linux-gnu --tagged
python scripts/release.py check-paths --target x86_64-unknown-linux-gnu
```

A release holds `nak-<tag>-x86_64-pc-windows-msvc.zip`, `nak-<tag>-x86_64-unknown-linux-gnu.tar.gz`, `nak-x86_64-pc-windows-msvc.zlib`, `nak-x86_64-unknown-linux-gnu.zlib`, `nak-guests-<tag>.zip` and `update-v1`.

`sign-release.py` checks the attestation of each file of a draft release, signs `update-v1` and publishes the draft as the latest release. `--no-publish` stops before the upload of `update-v1`, `--first-release` signs while the repository has no latest release, and `--dry` runs the checks and the signing on a folder of local files.

```bash
python scripts/sign-release.py v0.1.0 --key <file> --no-publish
python scripts/sign-release.py v0.1.0 --key <file>
```

## Measurements

The dashboard comparisons with Chrome and Firefox live in the `dashboard-bench` repository.

## Hardware counters on Linux

`measure-counters.sh` runs the pinned multi-pass measure tests under `perf stat`.

```bash
bash scripts/measure-counters.sh [filter]
```

## Comparing two commits

`measure-compare.py keep <folder>` builds the tree with identical code alignment. It copies the test binaries with `measure_` rows, the guest ELFs and `doom.nak` into `<folder>`. The kept build of a commit goes to `scratch/measure_builds/<tree>`, named by the first 8 characters of the tree of the commit. The tree stays the same when a commit gets new dates.

```bash
python scripts/measure-compare.py keep scratch/measure_builds/$(git rev-parse HEAD^{tree} | cut -c1-8)
```

The compare mode runs named tests on two kept builds and builds no code. A name is the full path of a test or its last `::` part. It has to match exactly one test of the base build. Before the runs the script prints the minutes each test took in its last comparison.

```bash
python scripts/measure-compare.py scratch/measure_builds/<base> scratch/measure_builds/<work> measure_dashboard_render measure_doom_timedemo
```

Each test runs five times per build, alternated, with the order flipped each round. The script prints the five medians and the range of every row. It flags rows whose work median falls outside the base range.

`scratch/measure_builds` keeps the builds of the six newest trees, each dated by the newest commit of its tree. Of the older ones, the newest of each week stays for 28 days. Then the newest of each 30 days stays for 90 more days. `keep` removes the rest after each kept build there.
