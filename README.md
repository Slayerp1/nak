# NAK (`nak://`)

**NAK (`nak://`): A Networked Application Kernel, Protocol, and Binary Format** (`nak-labs/nak`).

* **Payloads (`.nak`):** Cryptographically signed (`ed25519`) integer-only `rv32im` binaries (~5 to 6 KB with `core::fmt`, see `PERFORMANCE.md` §2) served over `nak://` by `nakd`.
* **Execution & Memory:** Event-driven `render()` inside a 4 GB hardware-enforced MMU Sandbox (`MmuSandbox`) with 64 KB Lower and Upper Guard Pages, power-of-two index-masked `JALR` jump tables, and a per-instruction fuel counter.
* **Host Layout:** Zero-copy flat `UiElement` array in the Arena Output Region, solved on the Host in integer device pixels using a 5-pass linear Clay-style layout solver (Pass 0 Validation + Passes 1..4). Window resizing re-runs only the Host layout solver with 0 guest CPU cycles.
* **Rendering:** Unified **Vulkan 1.4 Core** (`ash`) pipeline using 64-bit `BufferDeviceAddress` (BDA) pointers in 24-byte Push Constants (`PrimitiveBuffer` + 1D `AtlasBuffer` + `vec2 viewport`), `VK_FORMAT_B8G8R8A8_UNORM` swapchain, Shader Slang (`uber_ui.slang`), and Premultiplied Alpha blending. Both the `nak` shell UI and all active `.nak` views render in **1 instanced draw call (`vkCmdDraw`)**.

## Workspace Layout

* [`nak-abi`](./nak-abi): `#![no_std]` shared ABI (`NakHeader`, `NakManifestSection`, `FrameContext`, `UiElement`, `GpuPrimitive`).
* [`nak-sdk`](./nak-sdk): `#![no_std]` immediate-mode guest UI builder without `alloc` (`Ui`, `Style`, `nak_main!`, the guest linker script).
* [`nak-pack`](./nak-pack): `rv32im` ELF to `ed25519`-signed `.nak` packager (ELF32 reader, `.nak_manifest`, layout cross-check, `.sym` sidecar).
* [`guests`](./guests): separate cargo workspace for the `rv32im` guest apps (`hello`, `stress`).
* [`nakd`](./nakd): `nak://` server daemon.
* [`nak-host`](./nak-host): Native `nak` client (MMU sandbox, 5-pass layout solver, AOT font and icon atlas baked by `build.rs`, Vulkan 1.4 BDA renderer).
