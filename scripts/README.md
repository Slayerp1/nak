# Measurement scripts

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
