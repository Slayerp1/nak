<p align="center">
  <img src=".github/assets/nak-protocol.svg" width="125" height="48" align="middle" alt="nak:// protocol" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="nak-host/assets/nak.svg" width="96" height="96" align="middle" alt="NAK logo" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="nak-host/assets/nak-file.svg" width="76" height="76" align="middle" alt=".nak app file" />&emsp;&emsp;&emsp;
</p>

<h1 align="center">NAK</h1>

<p align="center">
  A <strong>Networked Application Platform</strong>: native desktop client, binary protocol (<code>nak://</code>), and tiny signed apps (<code>.nak</code>).
</p>

A NAK server delivers kilobyte-sized apps that the client verifies, sandboxes, lays out, and renders straight on your GPU, replacing megabytes of browser HTML, CSS, and JavaScript. You get the zero-install and platform-independent delivery, responsive layout and interactive UI feel you expect from modern web apps, running at native performance.

## Table of Contents

- [How It Works](#how-it-works)
- [Quick Start](#quick-start)
- [Writing Your Own App](#writing-your-own-app)
- [Repository Layout](#repository-layout)
- [Compatibility](#compatibility)
- [Acknowledgements](#acknowledgements)

## How It Works

- **Tiny, signed apps (`.nak`):** Apps compile to small RISC-V binaries (from ~1.3 KB for `hello` to ~26 KB for a 10,000-card dashboard and tens of KB for full networked apps) signed with Ed25519 keys. The client verifies every signature before running a single instruction.
- **Fully Sandboxed:** Each app runs in an isolated memory sandbox with strict instruction budgets per frame. A buggy or infinite-looping app cannot crash the client or touch your machine. Its pane simply stops with an error banner.
- **Event-driven UI, host-side layout:** Apps only run when something changes (initial load, clicks, typing, timers, or animations). Resizing the window or scrolling does not re-run app code unless the app explicitly opts in, because the native client recalculates the layout itself.
- **Single-draw-call GPU rendering:** Text is rasterized on demand (using embedded Inter and Cascadia Mono fonts), and the entire window (tabs, chrome, DevTools, and every open app) renders in a single Vulkan draw call. When nothing is changing, the client draws zero frames.
- **Built-in desktop shell:** Tabs, split panes (up to 4 views per tab) with draggable dividers, an address bar that opens `about:` pages, `nak://` URLs, bare hosts (`wiki.org`, `localhost:9000`), and local `.nak` paths (`./app.nak`, `C:\x\app.nak`, or a double-quoted path) while searching `?query` or any other text through a `nak://` search app (`Search engine` in `about:settings` or `default_search_url` in `settings.cfg`), an F12 DevTools overlay (Performance, Elements, Memory, Network, Console), and a built-in Settings page (`about:settings`) for customizing client behavior and OS file associations. On a server without a root `index.nak` app, `nak://host/` shows a filterable catalog of its apps. The client verifies the signature and publisher identity of every entry before it shows the list. `nak://host/#<slug>` opens the catalog at the row of that app.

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

You only need to generate `dev.key` once (keep it secret and out of version control). Its public key is your publisher identity across all apps you sign. Clients verify publisher-signed delegation certificates for domain-bound servers and app signatures on load and reload, and URLs can pin it directly with `?nak-key=<pubkey>` (64 lowercase hex digits). For public hosts, the client also saves the publisher key on first visit and refuses later loads if the key changes or an app version goes backward, while leaving `localhost` and private addresses unpinned for local development.

To move to a new signing key, `nak-pack rotate --key dev.key --out dev2.key` writes a new key that `dev.key` signs over. Apps and servers signed with `dev2.key` carry that chain, so clients keep the public key of `dev.key` as your identity and accept the new key. A server that falls back to an older key of the chain is refused.

### 3. Build, pack, and open an example app

Example apps live in [`guests/`](./guests). To build `showcase` (a gallery of every built-in widget), pack it into a signed `.nak` file, and open it:

```bash
cargo run --release -p nak-pack -- build guests/showcase --key dev.key --out showcase.nak
cargo run --release -p nak-host -- showcase.nak
```

`nak-pack build` combines two steps into one: compiling the RISC-V ELF with `cargo build --release --target riscv32im-unknown-none-elf` and signing it with `nak-pack pack`. You can also run those two steps manually (for example, to pack an ELF compiled from another language). Without `--out`, each `.nak` is written beside the `Cargo.toml` of its package.

### 4. Serve apps over `nak://` (optional)

Start the local server `nakd` in the repository root to serve all packed `.nak` files in dev mode:

```bash
cargo run --release -p nakd -- --key dev.key .
```

`nakd` preloads all `.nak` files at startup (restart `nakd` after repacking an app) and prints the `nak://127.0.0.1:9000/...?nak-key=<pubkey>` URL for each served app. Open an app from a second terminal (or paste a printed URL into the address bar):

```bash
cargo run --release -p nak-host -- nak://127.0.0.1:9000/showcase
```

Pass `--help` to `nak-host`, `nakd`, or `nak-pack` for all options. Apps that make origin requests (`Query`, `Action`, `Stream`, `ui.image_path`) need a `nak://` origin from `nakd`, which a local `.nak` file lacks. [`nakd/README.md`](./nakd/README.md) shows a server that embeds `nakd` and the wire of a backend behind `nakd --upstream`.

## Writing Your Own App

Because `.nak` apps are standard 32-bit RISC-V (`rv32im`) binaries talking to the client over a flat binary ABI, NAK is language-agnostic by design. Any language whose compiler can target `rv32im` (such as C, C++, or Zig) can build `.nak` apps (for example, [`guests/doom`](./guests/doom) is compiled from C). Today, the official SDK (`nak-sdk`) is available for Rust, with SDKs for other languages planned later.

See [`guests/README.md`](./guests/README.md) for a guide to writing your own `.nak` app.

To browse the full API reference for the Rust SDK and UI widgets locally, generate the docs:

```bash
cargo doc --no-deps -p nak-sdk -p nak-ui -p nak-abi -p nakd --open
```

## Repository Layout

| Path&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; | What it is |
| :--- | :--- |
| [`nak-host`](./nak-host) | The native `nak` desktop client (sandbox, JIT/interpreter, layout engine, text rasterizer, Vulkan renderer, and shell UI). |
| [`nakd`](./nakd) | `nak/1` server daemon and Rust library (`Router`) serving signed `.nak` apps, static assets, and `--upstream` gateways over QUIC and TLS 1.3 over TCP. |
| [`nak-transport`](./nak-transport) | `#![forbid(unsafe_code)]` `nak/1` QUIC, TLS 1.3 delegation verifier, TCP credit mux, and connect racer. |
| [`nak-pack`](./nak-pack) | CLI tool that generates and rotates signing keys, signs server delegations, and builds and packages apps into signed `.nak` files. |
| [`nak-sdk`](./nak-sdk) | Rust SDK for building `.nak` apps (entrypoint macro, app state, memory helpers, origin requests, and route navigation). |
| [`nak-ui`](./nak-ui) | Immediate-mode UI builder and widgets shared by apps and the client shell. |
| [`nak-abi`](./nak-abi) | Shared binary format, `nak/1` wire contract, and delegation types between host, daemon, and apps. |
| [`guests`](./guests) | Separate Cargo workspace of example apps (`hello`, `counter`, `form`, `animation`, `clock`, `keys`, `showcase`, `fluid`, `responsive`, `requests`, `pictures`, `plain_rust`, `dashboard`, `doom`, and stress tests). |
| [`guests-fullstack`](./guests-fullstack) | Standalone full-stack networked apps with their server backends ([`studio`](./guests-fullstack/studio) on `nakd::Router` and [`gallery`](./guests-fullstack/gallery) on `nakd --upstream`). |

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
