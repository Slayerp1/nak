# Fuzz Targets

This directory is a standalone `cargo-fuzz` workspace holding 13 `libFuzzer` targets for the NAK protocol, parser, transport, server, and client boundaries.

Each target binary in `fuzz_targets/` is a thin wrapper around a plain function inside the crate it exercises (compiled only under `cfg(any(test, fuzzing))`), so the exact same code runs both under `cargo-fuzz` on nightly and under `cargo test` on stable.

## Targets

| Crate | Targets | Implementation |
| :--- | :--- | :--- |
| `nak-abi` | `wire_headers`, `wire_meta_query`, `catalog`, `nak_envelope` | [`nak-abi/src/fuzz.rs`](../nak-abi/src/fuzz.rs) |
| `nak-transport` | `delegation`, `mux_single`, `mux_pair` | [`nak-transport/src/fuzz.rs`](../nak-transport/src/fuzz.rs) |
| `nakd` | `core_tcp`, `nakd_parse_request`, `nakd_response_reader`, `nakd_flags_paths` | [`nakd/src/fuzz.rs`](../nakd/src/fuzz.rs) and child `fuzz.rs` modules |
| `nak-host` | `host_address`, `host_job` | [`nak-host/src/net/address/fuzz.rs`](../nak-host/src/net/address/fuzz.rs) and [`nak-host/src/net/job/fuzz.rs`](../nak-host/src/net/job/fuzz.rs) |

Because `nak-host` builds a binary crate that `nak-fuzz` cannot link as a library, `host_address.rs` and `host_job.rs` compile `address.rs` and `job.rs` directly from source through `#[path = "../../nak-host/src/net"]`.

## Corpus Repository

The fuzz corpus lives outside this repository in `nak-fuzz-corpus` (one directory per target name). Keeping raw binary fuzz inputs in a separate repository prevents hash-named blobs from bloating git history as campaigns grow, while allowing code changes without churning corpus files.

## Replaying the Corpus With `cargo test`

Each tested crate includes a replay test (`every_corpus_input_passes_the_fuzz_targets_of_nak_abi`, `every_corpus_input_passes_the_fuzz_targets_of_nak_transport`, `every_corpus_input_passes_the_fuzz_targets_of_nakd`, and `every_corpus_input_passes_the_fuzz_targets_of_nak_host`) that feeds every file in `$NAK_FUZZ_CORPUS/<target>` through its target function on stable Rust.

Set `NAK_FUZZ_CORPUS` to your local clone of `nak-fuzz-corpus`:

```bash
NAK_FUZZ_CORPUS=/path/to/nak-fuzz-corpus cargo test -p nak-abi -p nak-transport -p nakd -p nak-host -- every_corpus_input
```

When `NAK_FUZZ_CORPUS` is unset, these tests print a single notice line and pass, so contributors who clone only this repository can still run `cargo test --workspace`. When `NAK_FUZZ_CORPUS` is set, a missing or empty target directory fails the test so renamed targets are caught immediately.

## Running a Fuzz Campaign

`cargo-fuzz` requires Rust nightly and runs on Linux or WSL (`cargo install cargo-fuzz`). Run all commands from the repository root (set `CARGO_TARGET_DIR` to a local Linux filesystem path under WSL for build speed):

```bash
cargo +nightly fuzz list
cargo +nightly fuzz run <target> /path/to/nak-fuzz-corpus/<target> -- -max_total_time=600
```

To reproduce a crash or artifact saved by `libFuzzer`:

```bash
cargo +nightly fuzz run <target> fuzz/artifacts/<target>/<file>
```

## Closing a Campaign

1. Merge new findings into the corpus and minimize each updated target directory so only coverage-contributing inputs stay in `nak-fuzz-corpus`:
   ```bash
   cargo +nightly fuzz run <target> /path/to/nak-fuzz-corpus/<target> <new-inputs-dir> -- -merge=1
   cargo +nightly fuzz cmin <target> /path/to/nak-fuzz-corpus/<target>
   ```
   Keep `nak-fuzz-corpus` on the same filesystem as `fuzz/` when running `cargo fuzz cmin`, because cross-filesystem moves fail with `Invalid cross-device link` (under WSL, keep both repositories on the same mount).
2. Whenever fuzzing uncovers a real bug, turn the minimized crashing input into a named regression test with its bytes embedded directly in the crate it broke, so the regression stays covered even without the corpus repository.
