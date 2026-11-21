# NAK (`nak://`)

**NAK (`nak://`): A Networked Application Kernel, Protocol, and Binary Format** (`nak-labs/nak`).

* **Payloads (`.nak`):** Cryptographically signed (`ed25519`) integer-only `rv32im` binaries served over `nak://` by `nakd`.
* **Execution & Memory:** Event-driven `render()` inside a 4 GB hardware-enforced MMU Sandbox (`MmuSandbox`) with 64 KB Lower and Upper Guard Pages, power-of-two index-masked `JALR` jump tables, and a per-instruction fuel counter.
* **Host Layout:** Flat `UiElement` array the guest writes into its Frame Arena, copied once by Pass 0 (`copy_from_guest`) and solved on the Host in integer device pixels using a 5-pass linear Clay-style layout solver (Pass 0 Validation + Passes 1..4). A window resize re-runs only the Host layout solver, apart from a root that sets a `WATCH`, which renders in the frame of the resize.
* **Rendering:** One Vulkan Core pipeline through `ash` (a 1.4 instance over any device with the 1.3 Core features it uses: `bufferDeviceAddress`, `dynamicRendering`, `synchronization2`, `timelineSemaphore`), 64-bit `BufferDeviceAddress` (BDA) pointers in 24-byte Push Constants (`PrimitiveBuffer` + 1D `AtlasBuffer` + `vec2 viewport`), `VK_FORMAT_B8G8R8A8_UNORM` swapchain, Shader Slang (`uber_ui.slang`), and Premultiplied Alpha blending. The layout solver writes its primitives straight into the mapped ring slot, and both the `nak` shell UI and all active `.nak` views render in **1 instanced draw call (`vkCmdDraw`)**.
* **Window & Shell:** `winit` window with MAILBOX present (FIFO fallback), `ControlFlow::Wait` so an idle window draws 0 frames and the GPU stays in P8, a window bar with tabs, Split, and DevTools, a per-view strip with Reload and an address field with caret and selection, host pages (`about:home`, `about:licenses`, `about:settings`) beside the guests, split views (1x2, 2x1, 2x2) with draggable dividers that re-run only the host solver, error banners per pane, a menu with Settings, Licenses and DevTools, and a DevTools overlay (F12) with Performance, Elements, Memory and Network tabs, all built with the same `nak-ui` builder the guests use and drawn in the same single `vkCmdDraw`.

## Workspace Layout

* [`nak-abi`](./nak-abi): `#![no_std]` shared ABI (`NakHeader`, `NakManifestSection`, `FrameContext`, `UiElement`, `GpuPrimitive`).
* [`nak-ui`](./nak-ui): `#![no_std]` immediate-mode UI builder shared by the guests and the host shell (`Ui<S: ElementSink>`, `Style`, `Theme`, `button`, `icon_button`, `checkbox`, `tab`, `text_field`, `style_panel`).
* [`nak-sdk`](./nak-sdk): `#![no_std]` SDK for writing NAK guest apps in Rust without the `alloc` crate (`nak_main!`, frame and heap memory, guest linker script, and re-exports of `nak-ui` and `nak-abi`).
* [`nak-pack`](./nak-pack): `rv32im` ELF to `ed25519`-signed `.nak` packager (ELF32 reader, `.nak_manifest`, layout cross-check, `.sym` sidecar).
* [`guests`](./guests): `rv32im` guest apps (`hello`, `counter`, `form`, `animation`, `stress`, `hang`, `keys`, `showcase`, `dashboard`, `doom`).
* [`nakd`](./nakd): `nak://` server daemon.
* [`nak-host`](./nak-host): Native `nak` client (MMU sandbox, 5-pass layout solver, AOT font and icon atlas baked by `build.rs`, Vulkan BDA renderer, `winit` window and the shell).
* [`scripts`](./scripts): `measure-counters.sh`, the Linux `perf stat` runner of the measure tests.
