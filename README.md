<p align="center">
  <img src="nak-host/assets/nak-protocol.svg" width="122" height="48" align="middle" alt="nak:// protocol" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="nak-host/assets/nak.svg" width="96" height="96" align="middle" alt="NAK logo" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="nak-host/assets/nak-file.svg" width="76" height="76" align="middle" alt=".nak app file" />&emsp;&emsp;&emsp;
</p>

<h1 align="center">NAK</h1>

<p align="center">
  A <strong>networked application platform</strong>: native desktop client, binary protocol (<code>nak://</code>), and tiny signed apps (<code>.nak</code>).
</p>

Instead of shipping megabytes of HTML, CSS, and JavaScript to a web browser, a NAK server delivers kilobyte-sized apps that the client verifies, sandboxes, lays out, and renders straight on your GPU. You get the responsive layout model and interactive UI feel you expect from modern web apps, running at native performance.

## Table of Contents

- [How It Works](#how-it-works)
- [Quick Start](#quick-start)
- [Repository Layout](#repository-layout)
- [Writing Your Own App](#writing-your-own-app)
- [CLI](#cli)
- [Running Tests](#running-tests)
- [Compatibility](#compatibility)
- [Acknowledgements](#acknowledgements)

## How It Works

- **Tiny, signed apps (`.nak`):** Apps compile to small RISC-V binaries (from ~1 KB for `hello` to ~14 KB for a full dashboard) signed with Ed25519 keys. The client verifies every signature before running a single instruction.
- **Sandboxed by default:** Each app runs in an isolated memory sandbox with strict instruction budgets per frame. A buggy or infinite-looping app cannot crash the client or touch your machine. Its pane simply stops with an error banner.
- **Event-driven UI, host-side layout:** Apps only run when something changes (initial load, clicks, typing, timers, or animations). Resizing the window or scrolling does not re-run app code unless the app explicitly opts in, because the native client recalculates the layout itself.
- **Single-draw-call GPU rendering:** Text is rasterized on demand (using embedded Inter and Cascadia Mono fonts), and the entire window (tabs, chrome, DevTools, and every open app) renders in a single Vulkan draw call. When nothing is changing, the client draws zero frames.
- **Built-in desktop shell:** Tabs, split panes (up to 4 views per tab) with draggable dividers, an address bar, an F12 DevTools overlay (Performance, Elements, Memory, Network), and a built-in Settings page (`about:settings`) for customizing client behavior and OS file associations.

## Quick Start

### Prerequisites

- [Rust](https://rustup.rs/) (stable)
- A Vulkan 1.3+ capable GPU and driver
- The RISC-V target, if you want to compile apps yourself:
  ```bash
  rustup target add riscv32im-unknown-none-elf
  ```

All commands below run from the repository root.

### 1. Build and run the client

```bash
cargo run --release -p nak-host
```

This builds `nak` and opens its built-in home page (`about:home`).

### 2. Generate a signing key (once)

```bash
cargo run --release -p nak-pack -- keygen dev.key
```

You only need to generate `dev.key` once (keep it secret and out of version control). Its public key is your publisher identity across all apps you sign, and clients verify it on load and reload (or pin it in `nak://` URLs with `#<pubkey>`).

### 3. Build, pack, and open an example app

Example apps live in [`guests/`](./guests). To build `showcase` (a gallery of every built-in widget) for example, pack it into a signed `.nak` file, and open it:

```bash
cd guests
cargo build --release -p showcase
cd ..

mkdir dist
cargo run --release -p nak-pack -- pack guests/target/riscv32im-unknown-none-elf/release/showcase --key dev.key --out dist/showcase.nak
cargo run --release -p nak-host -- dist/showcase.nak
```

### 4. Serve apps over `nak://` (optional)

Start the local server `nakd` pointed at your `dist/` folder:

```bash
cargo run --release -p nakd -- dist
```

Then open the served app from a second terminal (or paste the printed URL into the address bar):

```bash
cargo run --release -p nak-host -- nak://127.0.0.1:9000/showcase
```

## Repository Layout

| Path&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; | What it is |
| :--- | :--- |
| [`nak-host`](./nak-host) | The native `nak` desktop client (sandbox, JIT/interpreter, layout engine, text rasterizer, Vulkan renderer, and shell UI). |
| [`nakd`](./nakd) | Minimal server daemon that serves `.nak` apps over `nak://`. |
| [`nak-pack`](./nak-pack) | CLI tool that generates signing keys and packages compiled apps into signed `.nak` files. |
| [`nak-sdk`](./nak-sdk) | Rust SDK for building `.nak` apps (entrypoint macro, app state, and memory helpers). |
| [`nak-ui`](./nak-ui) | Immediate-mode UI builder and widgets shared by apps and the client shell. |
| [`nak-abi`](./nak-abi) | Shared binary format and wire protocol types between host and apps. |
| [`guests`](./guests) | Separate Cargo workspace of example apps (`hello`, `counter`, `form`, `animation`, `clock`, `keys`, `showcase`, `fluid`, `responsive`, `dashboard`, `doom`, and stress tests). |

## Writing Your Own App

Because `.nak` apps are standard 32-bit RISC-V (`rv32im`) binaries talking to the client over a flat binary ABI, NAK is language-agnostic by design. Any language whose compiler can target `rv32im` (such as C, C++, or Zig) can build `.nak` apps (for example, [`guests/doom`](./guests/doom) is compiled from C). Today, the official SDK (`nak-sdk`) is available for Rust, with SDKs for other languages planned later.

See [`guests/README.md`](./guests/README.md) for a walkthrough of creating, building, signing, and running your own `.nak` app.

To browse the full API reference for the Rust SDK and UI widgets locally, generate the docs:

```bash
cargo doc --no-deps -p nak-sdk -p nak-ui -p nak-abi --open
```

## CLI

Each binary (`nak`, `nakd`, and `nak-pack`) ships with `--help` and `--version` output covering the full list of commands, flags, and explanations:

```bash
cargo run --release -p nak-host -- --help
cargo run --release -p nakd -- --help
cargo run --release -p nak-pack -- --help
```

## Running Tests

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

When running tests on a machine with multiple GPUs, you can select a specific Vulkan adapter by name with `NAK_GPU=<substring>` (for example, `NAK_GPU=rtx` or `NAK_GPU=radeon`). For the `nak` binary itself, pass `--gpu <substring>`.

## Compatibility

- **GPU:** Requires a **Vulkan 1.3+** capable GPU and driver (roughly any desktop or laptop GPU from the last decade with up-to-date drivers). Older Vulkan 1.0 to 1.2 GPUs are intentionally not supported so the renderer can rely on modern Vulkan 1.3 core features (64-bit GPU pointers, dynamic rendering, and modern synchronization) and render the entire UI in a single draw call without legacy fallback paths.
- **Platforms and portability:** Today, the `nak` client builds for **Windows** and **Linux**, with a JIT compiler on **x86_64** (and a pure-Rust interpreter fallback for other architectures). Because `.nak` apps compile once to standard 32-bit RISC-V (`rv32im`), the same binary runs unchanged on any platform with a NAK client, giving developers the write-once portability of the web. On the client side, OS integration is isolated behind a small platform layer, the runtime already includes a portable interpreter alongside its JIT, and the entire renderer is a single shader pipeline, making it straightforward to expand to additional platforms such as ARM64, macOS, Android, and iOS in the future.

## Acknowledgements

This project is *standing on the shoulders of giants*, as they say. NAK's design draws heavily from the work and ideas of:

- **Sebastian Aaltonen (`NoGraphicsAPI`):** Modern, descriptor-less GPU rendering built around raw 64-bit GPU pointers (Buffer Device Address) and flat 1D buffers.
- **Nic Barker (`Clay`):** Fast, non-recursive multi-pass UI layout over flat arrays.
- **Wouter van Oortmerssen (`Goose` and `FlatBuffers`):** Linear bump-allocated memory arenas and zero-copy, offset-based data structures with no garbage collection or parsing.
- **Jan Bujak (`PolkaVM`):** Fast single-pass JIT compilation and MMU-guarded sandboxing for untrusted 32-bit RISC-V (`rv32im`) code.
- **Casey Muratori, Jonathan Blow, and the Handmade Network:** A healthy allergy to unnecessary complexity and the drive to make software that actually respects the hardware it runs on.
