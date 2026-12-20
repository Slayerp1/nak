# NAK Example Apps (`guests/`)

Standalone `.nak` apps in Rust and C, each written as a short, readable example of the NAK guest ABI. For the step-by-step developer guide, start with the **[NAK Guide (`docs/`)](../docs/README.md)** and the **[API Reference](https://nak-labs.github.io/nak/)**.

## Visual Gallery

| [`showcase`](showcase/src/main.rs) (all built-in widgets, canvas, images) | [`responsive`](responsive/src/main.rs) (layout modes & viewport ranges) |
| :---: | :---: |
| ![showcase](assets/showcase.png) | ![responsive](assets/responsive.png) |
| **[`fluid`](fluid/src/main.rs)** (fluid lengths, drag handles, nested tracks) | **[`form`](form/src/main.rs)** (labels, field states, choices, checkbox, toggle) |
| ![fluid](assets/fluid.png) | ![form](assets/form.png) |
| **[`dashboard`](dashboard/src/main.rs)** (10,000-card grid/masonry benchmark) | **[`doom`](doom)** (C port of DOOM in the `rv32im` sandbox) |
| ![dashboard](assets/dashboard.png) | ![doom](assets/doom.png) |

## Examples

Packed `.nak` sizes are measured from `release` builds signed with an Ed25519 key (`showcase` embeds sample PNG, JPEG, and WebP photos).

| Example | Source | `.nak` Size | Guide Chapter | What it shows |
| :--- | :--- | ---: | :--- | :--- |
| `hello` | [`hello/src/main.rs`](hello/src/main.rs) | 1.3 KB | [1. First App](../docs/01-first-app.md) | Minimal container, static text, button, and `.bss` click counter. |
| `counter` | [`counter/src/main.rs`](counter/src/main.rs) | 4.4 KB | [1. First App](../docs/01-first-app.md) | Stateful counter updating `App` at the top of `render()`. |
| `responsive` | [`responsive/src/main.rs`](responsive/src/main.rs) | 25.2 KB | [2. Layout & Responsive](../docs/02-layout-and-responsive.md) | Adaptive page combining layout modes, fluid lengths, and viewport bands. |
| `fluid` | [`fluid/src/main.rs`](fluid/src/main.rs) | 53.3 KB | [2. Layout & Responsive](../docs/02-layout-and-responsive.md) | Fluid lengths (`cq_*`) on panes resized with drag handles and nested tracks. |
| `showcase` | [`showcase/src/main.rs`](showcase/src/main.rs) | 3.7 MB | [2. Layout & Responsive](../docs/02-layout-and-responsive.md) | Every built-in widget, popups, virtual list, pixel canvas, and embedded images. |
| `dashboard` | [`dashboard/src/main.rs`](dashboard/src/main.rs) | 26.6 KB | [2. Layout & Responsive](../docs/02-layout-and-responsive.md) | 10,000-card scrollable grid and masonry layout benchmark. |
| `form` | [`form/src/main.rs`](form/src/main.rs) | 11.7 KB | [3. Input & State](../docs/03-input-and-state.md) | Labels, text fields with disabled, read only and wrong-value states, `TextBuffer`, choice groups, checkbox, toggle, and submit. |
| `animation` | [`animation/src/main.rs`](animation/src/main.rs) | 6.2 KB | [3. Input & State](../docs/03-input-and-state.md) | Display-rate animation with `ui.request_redraw()` and `frame.timestamp_us()`. |
| `clock` | [`clock/src/main.rs`](clock/src/main.rs) | 2.8 KB | [3. Input & State](../docs/03-input-and-state.md) | 1-second timer with `ui.request_wake_at()` updating the tab title even when hidden. |
| `keys` | [`keys/src/main.rs`](keys/src/main.rs) | 14.0 KB | [3. Input & State](../docs/03-input-and-state.md) | Raw input capture (`ui.request_capture()`), held scancodes, pointer motion, and wheel. |
| `hello-c` | [`hello-c/hello.c`](hello-c/hello.c) | 3.1 KB | [5. C & Other Languages](../docs/05-c-and-other-languages.md) | Minimal C99 app over [`nak.h`](hello-c/nak.h) built with `zig cc`. |
| `doom` | [`doom/`](doom) | 4.6 MB (with WAD) | [5. C & Other Languages](../docs/05-c-and-other-languages.md) | DOOM (`doomgeneric`, GPL-2.0) running inside the same `rv32im` sandbox. |

### Full-Stack Networked Apps

Two multi-user apps with server backends live in [`../guests-fullstack/`](../guests-fullstack) (see [4. Networking, Keys, and `nakd`](../docs/04-networking-and-nakd.md)):

- **[`studio`](../guests-fullstack/studio/README.md):** live stream studio with a Rust backend embedding `nakd::Router`.
- **[`gallery`](../guests-fullstack/gallery/README.md):** photo gallery with live comments and reactions over a Python 3 `nakd --upstream` backend.

## Build, Pack, and Run

Run from the repository root (requires `rustup target add riscv32im-unknown-none-elf`):

```bash
cargo run --release -p nak-pack -- keygen dev.key
cargo run --release -p nak-pack -- build guests/showcase --key dev.key --out showcase.nak
cargo run --release -p nak-host -- showcase.nak
```

- **C99 (`hello-c`):** build with `make -C guests/hello-c` (requires `zig cc` and `nak-pack`).
- **DOOM (`doom`):** see [`guests/doom/README.md`](doom/README.md) (requires `zig cc` and `DOOM_DIR`).
- **Offline screenshots:** run `nak --screenshot out.png --size 800x500 showcase.nak`. Add `--with-bars` for the whole window and `--theme <id>` to pick a theme.

## Markdown Viewer

[`viewer/`](viewer) is the app that `nak` opens for `.md` files. Every `nak` embeds a packed copy rebuilt by `python scripts/viewer.py`, and it is excluded from release guest archives.

## Internal Fixtures

[`fixtures/`](fixtures) holds internal test, gate, and benchmark guests (`app_mode`, `colors`, `crash`, `hang`, `menu`, `paragraph`, `pictures`, `plain_rust`, `requests`, `steps`, `stress`). They are part of this Cargo workspace for `nak-host` and `nak-pack` tests, and are excluded from release guest archives.
