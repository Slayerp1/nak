# Roadmap

This roadmap tracks the main areas of work planned after `v0.1`. Self-contained tasks that can move in parallel live in [GitHub Issues](https://github.com/nak-labs/nak/issues). Before starting work on a major item below, open an Issue or a Discussion to set the design on the right track.

## Near-Term Priorities

- **Process-per-origin isolation:** run each origin in a dedicated sandboxed OS process (with live per-pane RAM/fuel inspection and `about:tasks`) while keeping the single `vkCmdDraw` renderer. Once isolation lands, publish a sandbox escape CTF.
- **Recovery and CI signing keys:** add offline recovery keys in the pin store and short-lived CI signing keys under an offline root.
- **Permissions and storage:** add per-origin permissions (background execution, OS file picker access scoped to user-selected files, permission-gated HTTPS API calls, and external SSO callbacks), sandboxed per-origin storage, and session restore.
- **Signed origin assets and offline cache:** pack and serve verified static assets alongside `.nak` binaries, with local folder loading (`nak ./dist`), a configurable disk cache, and offline pinning.
- **Language SDKs and ecosystem:** expand `guests/hello-c/nak.h` into a full C99 guest SDK, add a Zig SDK (`nak.zig`), and support standalone `#![no_std]` guest crates outside the core repository, maybe starting with a 2D canvas crate (`nak-canvas`) on a separate repo.

## Further Out

- **Text, layout, and accessibility:** `rustybuzz` text shaping, BiDi/RTL layout, color emoji, app-supplied fonts (`.ttf`/`.woff2`), inline and grid layout, find-in-page (`Ctrl+F`), PDF export, and native OS accessibility (`AccessKit`).
- **Graphics and media:** GPU gradients (Oklab), SVG, rounded child clipping and declarative transitions, 10-bit Display P3 / HDR, hardware video decode, audio playback, camera and microphone capture, and two-way guest streams and QUIC datagrams.
- **Compute and performance:** `rv32imfd` floating-point instructions in the JIT, dynamic heap growth, guest worker threads, an optimizing `x86_64` JIT, and Vulkan 1.4 `hostImageCopy`.
- **Platforms and packaging:** `AArch64` JIT, macOS (`MoltenVK`), Android, iOS, cross-origin embedded views, standalone packaging (`nak --app`, `nak-pack bundle`), and `nak-native` as a Rust GUI library.
- **Wire spec and app discovery:** full RFC-style wire specification for IANA permanent registration, plus a `LIST_APPS` indexer (with publisher views by genesis key and `--peer` server discovery) served as a `.nak` search app for the address bar.

## Stability

While NAK is in `0.x`, the guest UI and SDK APIs (`nak-ui`, `nak-sdk`, `nak.h`) are expected to evolve based on real application usage and feedback. The binary ABI (`nak-abi`, version `1`) is designed to stay durable and grow primarily through additive extensions, though breaking revisions remain possible before `1.0`.

## Upstream Dependencies

Upstream PRs and crate releases that NAK waits for are tracked automatically in the pinned [Upstream status](https://github.com/nak-labs/nak/issues/1) issue.
