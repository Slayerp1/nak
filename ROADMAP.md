# Roadmap

This roadmap tracks the main areas of work planned after `v0.1`. Self-contained tasks that can move in parallel live in [GitHub Issues](https://github.com/nak-labs/nak/issues). Before starting work on a major item below, open an Issue or a Discussion to set the design on the right track.

## Near-Term Priorities

- **Markdown pages without a compiler:** open `nak hello.md` or a folder directly in a viewer that is itself a sandboxed `.nak` app, turn a folder into a signed site with `nak-pack` without a compiler, and later embed live `.nak` apps inside a page. This work also adds inline rich text, tables with shared column widths, and heading levels in `nak-ui`.
- **User-chosen themes:** pick light, dark, or high-contrast themes in the client for its tabs, bars, built-in pages, and DevTools (while apps keep their own colors and read `ENV_DARK` and `ENV_HIGH_CONTRAST`), followed by a theme editor that saves theme files the client reads.
- **Process-per-origin isolation:** run each origin in a dedicated sandboxed OS process (with live per-pane RAM/fuel inspection and `about:tasks`) while keeping the single `vkCmdDraw` renderer. Once isolation lands, publish a sandbox escape CTF.
- **Storage, offline cache, permissions, and recovery keys:** add sandboxed per-origin storage and session restore, a size-capped disk cache with offline pinning (for `.nak` apps, verified assets, and origin images), per-origin permissions (HTTPS API calls, scoped OS file picker, background execution, and external SSO callbacks), and offline recovery keys in the pin store with short-lived CI signing keys.
- **Accessibility, text shaping, and find-in-page:** add native OS screen-reader support (`AccessKit`), `rustybuzz` text shaping with BiDi/RTL layout, and find-in-page (`Ctrl+F`).

## Further Out

- **Platforms and packaging:** `AArch64` JIT, macOS (`MoltenVK`), Android, iOS, cross-origin embedded views, and `nak-native` as a Rust GUI library.
- **Audio, video, and graphics:** audio playback, hardware video decode, camera and microphone capture, GPU gradients (Oklab), SVG, rounded child clipping and declarative transitions, 10-bit Display P3 / HDR, and two-way guest streams and QUIC datagrams.
- **Language SDKs and ecosystem:** expand `guests/hello-c/nak.h` into a full C99 guest SDK, add a Zig SDK (`nak.zig`), and support standalone `#![no_std]` guest crates outside the core repository, starting with a 2D canvas crate (`nak-canvas`).
- **Richer text, layout, and compute:** color emoji, app-supplied fonts (`.ttf`/`.woff2`), PDF export, `rv32imfd` floating-point instructions in the JIT, dynamic heap growth, guest worker threads, an optimizing `x86_64` JIT, and Vulkan 1.4 `hostImageCopy`.
- **Wire spec and app discovery:** full RFC-style wire specification for IANA permanent registration, plus a `LIST_APPS` indexer (with publisher views by genesis key and `--peer` server discovery) served as a `.nak` search app for the address bar.

## Stability

While NAK is in `0.x`, the guest UI and SDK APIs (`nak-ui`, `nak-sdk`, `nak.h`) are expected to evolve based on real application usage and feedback. The binary ABI (`nak-abi`, version `2`) is designed to stay durable and grow primarily through additive extensions, though breaking revisions remain possible before `1.0`.

## Upstream Dependencies

Upstream PRs and crate releases that NAK waits for are tracked automatically in the pinned [Upstream status](https://github.com/nak-labs/nak/issues/1) issue.
