## Summary

<!-- State what this change fixes or adds, and why. Focus on the root cause or motivation, and do not narrate the diff. -->

## Verification

- [ ] Searched open and closed issues, PRs, and Discussions for related reports or prior context.
- [ ] `cargo fmt --all --check`
- [ ] `python scripts/check-alignment.py`
- [ ] `cargo clippy --workspace --all-targets -- -D warnings`
- [ ] `cargo test --workspace`
- [ ] If touching `nak-abi`, `nak-ui`, `nak-sdk`, or `guests/`: `cd guests && cargo clippy --workspace -- -D warnings`

## Invariants & Measurements

- [ ] Follows the constraints in `CONTRIBUTING.md` (minimal dependencies, integer-only `nak-abi`, single draw call, zero idle frames).
- [ ] Any new `unsafe` code sits inside the boundaries listed in `SECURITY.md` with a `// @SAFETY` comment.
- [ ] If touching hot paths (`layout.rs`, `sandbox/`, `renderer/`) or guest crates (`nak-abi`, `nak-ui`, `nak-sdk`), before/after benchmark or `.nak` size numbers are included in Summary.
