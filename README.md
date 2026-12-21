<p align="center">
  <img src="https://raw.githubusercontent.com/nak-labs/nak/main/.github/assets/nak-protocol.svg" width="125" align="middle" alt="nak:// protocol" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="https://raw.githubusercontent.com/nak-labs/nak/main/nak-host/assets/nak.svg" width="96" align="middle" alt="NAK logo" />
  &nbsp;&nbsp;&nbsp;&nbsp;
  <img src="https://raw.githubusercontent.com/nak-labs/nak/main/nak-host/assets/nak-file.svg" width="76" align="middle" alt=".nak app file" />&emsp;&emsp;&emsp;
</p>

<h1 align="center">NAK</h1>

<p align="center">
  A <strong>Networked Application Kernel</strong>: native desktop client, binary protocol (<code>nak://</code>), and tiny signed apps (<code>.nak</code>).
</p>

<p align="center">
  <a href="https://discord.gg/dwy5E5ar9N"><img src="https://img.shields.io/badge/chat-Discord-5865F2?logo=discord&logoColor=white" alt="Discord" /></a>
  <a href="https://github.com/nak-labs/nak/actions/workflows/ci.yml"><img src="https://github.com/nak-labs/nak/actions/workflows/ci.yml/badge.svg?branch=main" alt="CI" /></a>
  <a href="https://github.com/subamanis/mezura"><img src="https://raw.githubusercontent.com/nak-labs/nak/mezura-badge/badge.svg" alt="Lines of code" /></a>
</p>

<br />

A NAK server delivers kilobyte-sized apps that the client verifies, sandboxes, lays out, and renders straight on your GPU, replacing megabytes of browser HTML, CSS, and JavaScript. You get zero-install delivery, responsive layout, and interactive UI at native speed.

[![Three NAK apps in one tab, with a button that plays the demo video](https://raw.githubusercontent.com/nak-labs/nak/main/docs/assets/demo.webp)](https://www.youtube.com/watch?v=2cRNzguN8BI)

The [demo video](https://www.youtube.com/watch?v=2cRNzguN8BI) runs three apps side by side in one tab at 144 Hz, with 0 to 2% total CPU on a Ryzen 7 9700X and 60 to 110 MB of RAM:

- **Left (`studio`):** A live multiplayer app that receives 10,000 updates per second from a remote server.
- **Top right (`gallery`):** An online photo gallery with live comments and reactions.
- **Bottom right (`doom`):** DOOM with a UI HUD underneath the game.

## Try NAK

**Requirements:** Windows or Linux (`x86_64` JIT, portable interpreter elsewhere) with a **Vulkan 1.3+** GPU and up-to-date driver (roughly any desktop or laptop GPU from the last decade). macOS, Android, and iOS support are on the [roadmap](https://github.com/nak-labs/nak/blob/main/ROADMAP.md).

### Prebuilt Binaries

Download the release archive (`nak`, `nakd`, `nak-pack`) from the [Latest Release](https://github.com/nak-labs/nak/releases/latest). Run `nak` and click any live `nak://` app on `about:home`, or grab `nak-guests-*.zip` from the same release to open local `.nak` files directly.

### Build From Source

Requires [Rust](https://rustup.rs/) `1.100+` (stable):

```bash
cargo run --release -p nak-host
```

This builds `nak` and opens `about:home`. Active development happens on `main`, with branches on top of it for larger work-in-progress items. Build from `main` if you want to try the latest features, or use [Releases](https://github.com/nak-labs/nak/releases) for tested, stable builds.

## How It Works

- **Tiny, signed `.nak` apps:** Apps compile to 32-bit RISC-V (`rv32im`) binaries (~1.3 KB for `hello`, ~26 KB for a 10,000-card dashboard, tens of KB for full networked apps) signed with Ed25519 keys. The client verifies every signature before running an instruction. Any language targeting `rv32im` works (full Rust SDK and a low-level C99 header `nak.h` exist today, with more coming).
- **Hardware MMU sandbox & fuel budget:** Each app runs inside an isolated 4 GB guard-paged memory sandbox on a single-pass `x86_64` JIT (with a pure-Rust interpreter fallback) and strict instruction limits per frame. A crashing or infinite-looping app stops cleanly with an error banner in its pane.
- **Host-side layout, no idle work:** Apps run only when state changes (load, input, timers, network completions). Window resizes and scrolling run the native host layout solver directly, without running any guest code unless the app opts in, and an idle window does not draw any frames.
- **Single-draw-call GPU renderer:** Text is rasterized on demand, and the entire window (tabs, split panes, F12 DevTools, and every open app) renders in 1 `vkCmdDraw` using 64-bit GPU pointers and dynamic rendering.

![NAK architecture from nakd server through the client sandbox, layout solver, and single-draw-call Vulkan renderer](https://raw.githubusercontent.com/nak-labs/nak/main/docs/assets/architecture-overview.png)

See [Memory Layout](https://github.com/nak-labs/nak/blob/main/docs/01-first-app.md#memory-layout) for a guest's 4 GiB address space and [SECURITY.md](https://github.com/nak-labs/nak/blob/main/SECURITY.md) for trust and `unsafe` boundaries.

## Build Your Own App

- **[NAK Guide (`docs/`)](https://github.com/nak-labs/nak/blob/main/docs/README.md):** Progressive chapters covering your first app, layout & responsive design, input & routes, `nak://` networking & `nakd`, and targeting NAK from C or other languages.
- **Examples:** Runnable Rust and C apps [(`guests/`)](https://github.com/nak-labs/nak/blob/main/guests/README.md) and full-stack networked apps ([`guests-fullstack/`](https://github.com/nak-labs/nak/tree/main/guests-fullstack)).
- **[API Reference](https://nak-labs.github.io/nak/):** Live rustdoc for `nak-sdk`, `nak-ui`, and `nak-abi` (or build locally with `cargo doc --no-deps -p nak-sdk -p nak-ui -p nak-abi -p nakd --open`).
- **[Server & Upstream Protocol (`nakd/README.md`)](https://github.com/nak-labs/nak/blob/main/nakd/README.md):** Embedding `nakd::Router` or running backends behind `nakd --upstream`.

## Repository Layout

| Path&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp;&nbsp; | What it is |
| :--- | :--- |
| [`nak-host`](https://github.com/nak-labs/nak/tree/main/nak-host) | Native `nak` desktop client (MMU sandbox, JIT/interpreter, layout engine, text rasterizer, Vulkan 1.3 renderer, and shell). |
| [`nakd`](https://github.com/nak-labs/nak/tree/main/nakd) | `nak/1` server daemon and Rust library (`Router`) serving signed `.nak` apps, static assets, and `--upstream` backends over QUIC and TLS 1.3/TCP. |
| [`nak-transport`](https://github.com/nak-labs/nak/tree/main/nak-transport) | `#![forbid(unsafe_code)]` `nak/1` QUIC, TLS 1.3 delegation verifier, TCP credit mux, and connect racer. |
| [`nak-pack`](https://github.com/nak-labs/nak/tree/main/nak-pack) | CLI tool for generating/rotating signing keys, signing server delegations, and building/packing `.nak` files. |
| [`nak-sdk`](https://github.com/nak-labs/nak/tree/main/nak-sdk) | Rust `#![no_std]` SDK for `.nak` apps (`nak_main!`, state, Frame Arena & `.heap`, origin requests, routing). |
| [`nak-ui`](https://github.com/nak-labs/nak/tree/main/nak-ui) | Immediate-mode UI builder and widgets shared by apps and the client shell. |
| [`nak-markdown`](https://github.com/nak-labs/nak/tree/main/nak-markdown) | `#![no_std]` Markdown parser, HTML tokenizer, link resolver, and `nak-ui` renderer shared by `nak-pack`, the embedded viewer, and `nak-host`. |
| [`nak-abi`](https://github.com/nak-labs/nak/tree/main/nak-abi) | Shared binary format, `nak/1` wire contract, and delegation types. |
| [`guests`](https://github.com/nak-labs/nak/tree/main/guests) | Example `.nak` apps in Rust and C, plus `doom`. |
| [`guests-fullstack`](https://github.com/nak-labs/nak/tree/main/guests-fullstack) | Full-stack networked apps with server backends ([`studio`](https://github.com/nak-labs/nak/tree/main/guests-fullstack/studio) and [`gallery`](https://github.com/nak-labs/nak/tree/main/guests-fullstack/gallery)). |

## License

See [LICENSE](https://github.com/nak-labs/nak/blob/main/LICENSE): `nak-host` is under **MPL-2.0**, `nak-abi`, `nak-ui`, `nak-markdown`, `nak-sdk`, `nak-pack`, `nak-transport`, and `nakd` are under **MIT OR Apache-2.0**, and example apps in `guests/` and `guests-fullstack/` are under **MIT-0** (with `doom.nak` under GPL-2.0 and embedded fonts under OFL-1.1).

## Acknowledgements

This project stands on the shoulders of giants. NAK's design draws heavily from:

- **Sebastian Aaltonen (`NoGraphicsAPI`):** Modern, descriptor-less GPU rendering built around raw 64-bit GPU pointers (Buffer Device Address) and flat 1D buffers.
- **Nic Barker (`Clay`):** Fast, non-recursive multi-pass UI layout over flat arrays.
- **Wouter van Oortmerssen (`Goose` and `FlatBuffers`):** Linear bump-allocated memory arenas and zero-copy, offset-based data structures without garbage collection or parsing.
- **Jan Bujak (`PolkaVM`):** Fast single-pass JIT compilation and MMU-guarded sandboxing for untrusted 32-bit RISC-V (`rv32im`) code.
- **Casey Muratori, Jonathan Blow, and the Handmade Network:** A healthy allergy to unnecessary complexity and the drive to make software that respects the hardware it runs on.
