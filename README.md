# NAK (`nak://`)

**NAK (`nak://`): A Networked Application Kernel, Protocol, and Binary Format** (`nak-labs/nak`).

* **Payloads (`.nak`):** Cryptographically signed (`ed25519`) integer-only `rv32im` binaries (~5 to 6 KB with `core::fmt`, see `PERFORMANCE.md` §2) served over `nak://` by `nakd`.
* **Execution & Memory:** Event-driven `render()` inside a 4 GB hardware-enforced MMU Sandbox (`MmuSandbox`) with 64 KB Lower and Upper Guard Pages, power-of-two index-masked `JALR` jump tables, and a per-instruction fuel counter.
* **Host Layout:** Zero-copy flat `UiElement` array in the Arena Output Region, solved on the Host in integer device pixels using a 5-pass linear Clay-style layout solver (Pass 0 Validation + Passes 1..4). Window resizing re-runs only the Host layout solver with 0 guest CPU cycles.
* **Rendering:** One Vulkan Core pipeline through `ash` (a 1.4 instance over any device with the 1.3 Core features it uses: `bufferDeviceAddress`, `dynamicRendering`, `synchronization2`, `timelineSemaphore`), 64-bit `BufferDeviceAddress` (BDA) pointers in 24-byte Push Constants (`PrimitiveBuffer` + 1D `AtlasBuffer` + `vec2 viewport`), `VK_FORMAT_B8G8R8A8_UNORM` swapchain, Shader Slang (`uber_ui.slang`), and Premultiplied Alpha blending. The layout solver writes its primitives straight into the mapped ring slot, and both the `nak` shell UI and all active `.nak` views render in **1 instanced draw call (`vkCmdDraw`)**.
* **Window & Shell:** `winit` window with MAILBOX present (FIFO fallback), `ControlFlow::Wait` so an idle window draws 0 frames and the GPU stays in P8, tabs with a two-row bar (pills, an address field with caret and selection, Reload, Split, DevTools), host pages (`about:home`, `about:licenses`) beside the guests, split views (1x2, 2x1, 2x2) with draggable dividers that re-run only the host solver, error banners per pane, a menu with About, and a DevTools overlay (F12) with Performance, Elements, Memory and Network tabs, all built with the same `nak-ui` builder the guests use and drawn in the same single `vkCmdDraw`. See `archive/USAGE.md` §2 for running it and `archive/PERFORMANCE.md` §7 for the startup numbers on Windows and Linux.

## Workspace Layout

* [`nak-abi`](./nak-abi): `#![no_std]` shared ABI (`NakHeader`, `NakManifestSection`, `FrameContext`, `UiElement`, `GpuPrimitive`).
* [`nak-ui`](./nak-ui): `#![no_std]` immediate-mode UI builder shared by the guests and the host shell (`Ui<S: ElementSink>`, `Style`, `Theme`, `button`, `icon_button`, `kv_row`, `tab_pill`, `text_field`, `style_panel`).
* [`nak-sdk`](./nak-sdk): `#![no_std]` guest side of the builder without `alloc` (`ArenaSink` over the Frame Arena, `nak_main!`, `heap_alloc`, the guest linker script).
* [`nak-pack`](./nak-pack): `rv32im` ELF to `ed25519`-signed `.nak` packager (ELF32 reader, `.nak_manifest`, layout cross-check, `.sym` sidecar).
* [`guests`](./guests): separate cargo workspace for the `rv32im` guest apps (`hello`, `stress`, `hang`).
* [`nakd`](./nakd): `nak://` server daemon.
* [`nak-host`](./nak-host): Native `nak` client (MMU sandbox, 5-pass layout solver, AOT font and icon atlas baked by `build.rs`, Vulkan BDA renderer, `winit` window and the shell).
* [`scripts`](./scripts): `measure-counters.sh`, the Linux `perf stat` runner of the measure tests.
