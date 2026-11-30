# Measurement scripts

The dashboard comparisons with Chrome and Firefox live in the `dashboard-bench` repository.

## Hardware counters on Linux

`measure-counters.sh` runs the pinned multi-pass measure tests under `perf stat`.

```bash
bash scripts/measure-counters.sh [filter]
```

## Two commits compared

`measure-compare.py` runs the `measure_` rows of a filter on a base commit and on the working tree, five times each.

```bash
python scripts/measure-compare.py <base> <filter>
```
