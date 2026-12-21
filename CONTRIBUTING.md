# Contributing to NAK

Thank you for your interest in contributing to NAK.

## PR vs Issue vs Discussion

- **Open a PR directly** for bug fixes (Windows, Linux, Wayland, X11, GPU drivers), host UI/UX polish, tests, docs.
- **Open an Issue** for reproducible bugs you are not fixing yourself, scoped tasks, and concrete small proposals.
- **Open a Discussion** for open-ended ideas, architecture questions, and larger feature proposals before writing code.

See [ROADMAP.md](ROADMAP.md) and the existing issues for areas open for contributions right now, including standalone `#![no_std]` guest crates and non-Rust SDKs.

PRs are squash-merged into `main`, so name your PR `<crate or area>: <short imperative summary>` (for example, `nak-host: ...`, `nakd: ...`, `docs: ...`). For cross-crate changes, use the primary crate, list two (`nak-abi, nak-sdk: ...`), or omit the prefix for workspace-wide changes. Do not worry about squashing WIP commits on your branch before review.

## Before You Write Code

NAK keeps a small, strict core. Changes to the workspace must preserve these invariants:

- **Minimal dependencies:** prefer small, focused in-house code over pulling dependency trees. Do not add `wgpu`, `taffy`, or UI frameworks.
- **Integer-only guest ABI (`v0.1`):** keep floating-point types (`f32`, `f64`) out of guest `nak-abi` structs (`UiElement`, `FrameContext`). Floating-point guest extensions (`rv32imfd`) are planned for a later milestone.
- **Strict `unsafe` boundaries:** keep `unsafe` inside the modules listed in [SECURITY.md](SECURITY.md), and document every `unsafe` block with a `// @SAFETY` comment stating its preconditions.
- **Rendering and idle budgets:** keep the single Vulkan 1.3 draw call (`1 vkCmdDraw`), zero frames drawn while idle, and zero guest instructions on window resize inside valid viewport intervals.
- **Isolated OS FFI:** keep OS calls and FFI in dedicated modules under `nak-host/src/os/` (alongside the VM and Vulkan boundaries in `sandbox.rs` and `renderer.rs`), separate from core logic. Small per-platform constants or paths may still be gated where used.
- **Lean core repository:** keep `nak-labs/nak` focused on the core platform (client, server, protocol, packer, ABI, and base SDK/UI). App-level libraries (charts, tables, canvas) belong in separate crates or repositories built on top of `nak-sdk`. The Markdown viewer (`guests/viewer`) and its shared crate (`nak-markdown`) live here because `nak`, `nak-pack`, and the embedded viewer all depend on them.

## Markdown Viewer

`nak` embeds a packed copy of `guests/viewer`, committed as `nak-pack/viewer/viewer.nak.zlib`. The viewer, `nak-pack pack`, and `nak-host` (`about:updates`) share the Markdown parser, HTML, link, and rendering modules in `nak-markdown`. After changing `guests/viewer` or `nak-markdown`, run `python scripts/viewer.py` and commit the updated file. CI rebuilds it on such changes and before every release, and fails if the bytes differ.

The byte weights in `guests/viewer/src/weights.rs` keep a page within the instruction limit of a frame. A change to the parser or to the emitted elements needs them checked with the ignored `measure_viewer_pages` test of `nak-host`.

## Verification Gate

Run these core checks locally before pushing (`cargo test --workspace` runs without a GPU and skips GPU-only tests unless `NAK_REQUIRE_GPU=1` is set, while CI also runs `guests/doom` fmt, license metadata, rustdoc, and `--locked` checks):

```bash
cargo fmt --all --check
python scripts/check-alignment.py
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

If you touch guest crates or `nak-sdk`, check the `rv32im` workspace as well:

```bash
cargo check --target riscv32im-unknown-none-elf -p nak-abi -p nak-sdk
cd guests && cargo build --release && cargo clippy --release -- -D warnings && cargo fmt --check
```

If you modify `nak-host/shaders/uber_ui.slang`, recompile and validate `uber_ui.spv` using Slang `2026.21+` (matching the version currently used for the committed `uber_ui.spv`, since older builds such as the Vulkan SDK bundle produce different SPIR-V output):

```bash
slangc nak-host/shaders/uber_ui.slang -target spirv -profile spirv_1_6 -fvk-use-scalar-layout -o nak-host/shaders/uber_ui.spv
spirv-val --target-env vulkan1.3 --scalar-block-layout nak-host/shaders/uber_ui.spv
```

## Performance and Size Checks

- **Hot paths (`layout.rs`, `sandbox/`, `renderer/`):** run the matching `--ignored` `measure_*` test in `nak-host` and include before/after numbers in your PR.
- **Guest ABI / SDK (`nak-abi`, `nak-ui`, `nak-sdk`):** verify that `hello.nak`, `showcase.nak`, and `dashboard.nak` binary sizes do not regress unnecessarily.
- **Event loop and shell (`window.rs`, `shell.rs`):** confirm that an idle window draws zero frames.

## AI-Assisted Contributions

Using clankers to assist with an implementation is fine, but you own every line you submit. You need to understand what the code does and why, and please no AI-phrasing on comments, issues and PR bodies.

## Licensing

By contributing, you agree that your changes follow [LICENSE](LICENSE): MPL-2.0 for `nak-host`, `MIT OR Apache-2.0` for `nak-abi`, `nak-ui`, `nak-markdown`, `nak-sdk`, `nak-pack`, `nak-transport`, and `nakd`, and MIT-0 for example apps in `guests/` and `guests-fullstack/`.
