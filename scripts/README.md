# Measurement scripts

The dashboard comparisons with Chrome and Firefox live in the `dashboard-bench` repository.

## Hardware counters on Linux

`measure-counters.sh` runs the pinned multi-pass measure tests under `perf stat`.

```bash
bash scripts/measure-counters.sh [filter]
```

## Comparing two commits

`measure-compare.py` checks out `<base>` in a temporary worktree, builds both trees with identical code alignment, and alternates five runs of matching `measure_` rows on each build (flipping run order each round). It prints the five medians and range for every row, flags rows whose working tree median falls outside the base range, and removes the temporary worktree and target folder afterward (around 3 min for client network rows and 6 min for `nakd` rows).

```bash
python scripts/measure-compare.py <base> <filter>
```
