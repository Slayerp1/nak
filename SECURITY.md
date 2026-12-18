# Security Policy

## Reporting a Vulnerability

Please report security issues privately through a [GitHub Private Security Advisory](https://github.com/nak-labs/nak/security/advisories/new) on `nak-labs/nak`. Do not open public issues or pull requests for unpatched security bugs.

Include as much of the following as you can:

- The affected crate or component (`nak-host`, `nakd`, `nak-transport`, `nak-pack`, or `nak-abi`).
- A minimal reproducer (a `.nak` binary, a packet trace, or a failing test).
- Your OS, CPU architecture, and GPU driver version (when relevant).

## Supported Versions

Only the latest release receives security fixes.

## Threat Model (`v0.1`)

NAK runs untrusted `.nak` applications fetched over `nak://` inside a native host client.

### In Scope

- **Sandbox escape or out-of-bounds memory access:** any guest `.nak` binary reading or writing host memory outside its 4 GB MMU arena, on either the `x86_64` JIT or the `rv32im` interpreter.
- **Signature, delegation, pin, or self-update bypass:** accepting a forged `.nak` signature, an invalid server delegation certificate, a broken key-rotation chain, a downgraded `app_version`, a mismatched publisher key for a pinned origin, or an unsigned, mis-signed, or downgraded `nak` self-update (`nak-host/src/update.rs`).
- **Client or server crash, panic, or unbounded resource consumption:** a malformed `.nak` binary, `UiElement` stream, encoded image, or `nak/1` network message causing a host panic, hang, or `nakd` memory/connection exhaustion past configured `--max-memory` and connection limits.
- **External handler or filesystem escape:** command/argument injection through `https:`, `http:` or `mailto:` links, or path traversal outside served directories in `nakd`.

### Known `v0.1` Boundaries

- **Hardware side-channels:** CPU microarchitectural attacks (Spectre, cache timing) remain a known boundary while guests share the host process. The `x86_64` JIT applies power-of-two masking to the indirect-jump table index (Spectre v1), guest data accesses stay bounded by 32-bit addresses inside the 4 GB arena with 64 KB guards, and multi-process per-origin isolation is planned on the [Roadmap](ROADMAP.md).

## Hardening and Verification

- **W^X native code:** the JIT writes code to read-write pages and switches them to read-execute before the first run. The code sits in a separate reservation that guest addresses cannot reach.
- **No host calls:** an `ecall` traps and stops the app. UI elements and network requests are plain data in guest memory that the host copies and validates.
- **Linear compilation:** the JIT is single-pass with no optimizer or iterative pass, so translation time and memory grow linearly with the instruction count. `.text` and `.rodata` are capped at 16 MB combined, and emitted native code has a hard 1 GB ceiling (`rel32` reach).
- **ISA compliance & differential testing:** `rv32ui` and `rv32um` compliance suites (`riscv-tests`) and differential fuzzing verify the `x86_64` JIT against the `#![forbid(unsafe_code)]` `rv32im` interpreter.
- **Hostile `.nak` suite:** tests malformed headers, signatures, sections, guard-page faults, and Pass 0 abuse on both engines.
- **Fuzzing & Miri:** `cargo-fuzz` (libFuzzer + ASan) exercises `.nak` verification, JIT vs interpreter execution, Pass 0 and layout, `nak/1` wire/SQE/CQE sequences, and image decoders, alongside `cargo miri` (Stacked and Tree Borrows) on `nak-sdk`, `sandbox`, `layout`, and `scale`.
- **Randomized network simulation:** `SimWorld` exercises `nak_sdk::net`, `nak-transport`, and `nakd` across thousands of randomized seeds.

## Trust and `unsafe` Boundaries

Every production file outside the table below uses zero `unsafe` (with `#![forbid(unsafe_code)]` enforced across `nak-ui`, `nak-transport`, and the safe core modules of `nak-host` and `nakd`).

| Location | Reason |
| :--- | :--- |
| `nak-host/src/sandbox.rs`, `sandbox/jit.rs` | 4 GB MMU arena (`mmap` / `VirtualAlloc` with 64 KB lower and upper guard pages), `x86_64` JIT codegen and execution, hardware fault recovery. |
| `nak-host/src/renderer.rs` (`vulkan_setup.rs`, `gpu_images.rs`, `offscreen.rs`) | Vulkan 1.3 (`ash`) FFI and mapped BDA GPU buffers. |
| `nak-host/src/scale.rs` | Single SSE2 block converting element coordinates over values. |
| `nak-host/src/bundle.rs` | Volatile read of the static bundle slot that `nak-pack bundle` patches in the executable, plus `Sync` for its read-only wrapper. |
| `nak-host/src/os/*.rs`, `cli.rs` (2 startup calls) | OS FFI (DirectWrite/fontconfig, Win32/X11 clipboard, D3DKMT vblank pacing, file associations, installer, external URL opener, startup environment). |
| `nakd/src/os.rs` | Raising soft `RLIMIT_NOFILE` on Linux via `getrlimit` / `setrlimit` (`counting_allocator.rs` is test-only). |
| `nak-sdk/src/**` | Guest-side Frame Arena/`.heap` cursors, `FrameContext` reads, logging, and network request slots (runs inside the untrusted guest sandbox). |

### Untrusted Input Validators

- **`.nak` & ELF verifier (`nak-host/src/sandbox.rs`, `nak-pack`):** checks Ed25519 signatures, key-rotation chains, and section bounds before loading. Indirect jump targets are checked at run time by both the interpreter and the JIT.
- **Markdown viewer (`guests/viewer`, `nak-pack/src/viewer.rs`):** runs in the same sandbox as every app and reads only from the opened file's folder. Because its signing seed is public, `nak` and `nakd` refuse that key on every external image and delegation. For a published Markdown site, `nak-pack pack` signs the same viewer with the publisher's key, so the site runs like any other app from that publisher.
- **Guest Arena copy & Pass 0 validator (`nak-host/src/sandbox.rs`, `nak-host/src/layout.rs`):** `GuestArena` performs a one-shot volatile copy from guest memory, and Pass 0 validates `parent_index < i` tree ordering and buffer bounds.
- **`nak/1` transport (`nak-transport`):** `#![forbid(unsafe_code)]` TLS 1.3 / QUIC / TCP framing and server delegation verification.
- **Image decoders (`nak-host/src/encoded_images.rs`):** validates header dimensions and memory caps before decoding, and wraps third-party decoders (`png`, `zune-jpeg`, `image-webp`) in panic isolation so a decoder fault breaks one image cleanly.
- **External link opener (`nak-host/src/link/external.rs`):** rebuilds `https:`, `http:` and `mailto:` URLs from checked components and refuses every other scheme.
- **`nakd` static file server (`nakd/src/static_files.rs`):** blocks `..` and symlink traversal outside the configured root and isolates per-app subdirectories.
