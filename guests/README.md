# Building a NAK App

A NAK app (also called a **guest** because it runs inside the client's sandbox) is a compact 32-bit RISC-V (`rv32im`) binary signed with an Ed25519 key. Any language targeting `rv32im` can build `.nak` apps with bindings to the NAK binary ABI (for example, [`doom`](doom) is compiled from C). Today, the official SDK is for Rust (`nak-sdk`, which re-exports the `nak-ui` widget builder and `nak-abi` types), and this guide walks through using it.

To browse the full Rust API reference locally, generate the docs from the repository root:

```bash
cargo doc --no-deps -p nak-sdk -p nak-ui -p nak-abi --open
```

## Table of Contents

- [Examples](#examples)
- [Creating an App](#creating-an-app)
- [How NAK Apps Work](#how-nak-apps-work)
- [Common Patterns](#common-patterns)
- [Gotchas and Limits](#gotchas-and-limits)

## Examples

Each learning example is a single short Rust file designed to be read from top to bottom:

- [`hello`](hello/src/main.rs): minimal app with a greeting, button, and click counter.
- [`counter`](counter/src/main.rs): stateful counter updating state at the top of `render`.
- [`form`](form/src/main.rs): text inputs, radio choices, checkbox, toggle, and form submission.
- [`animation`](animation/src/main.rs): smooth animation driven by `ui.request_redraw()` and `frame.timestamp_us()`.
- [`clock`](clock/src/main.rs): live clock that updates its tab title every second with `ui.request_wake_at`, even when hidden.
- [`keys`](keys/src/main.rs): keyboard and mouse capture (`ui.request_capture()`), held keys, pointer motion, wheel, and typed text.
- [`showcase`](showcase/src/main.rs): gallery demonstrating every built-in widget, layout mode, pixel canvas, and PNG, JPEG, and WebP pictures.
- [`fluid`](fluid/src/main.rs): fluid lengths on panes you resize with drag handles, a sidebar, and nested tracks.
- [`responsive`](responsive/src/main.rs): one page that adapts with layout modes, fluid lengths and viewport ranges.

Two full-stack networked apps with their server backends live in [`../guests-fullstack/`](../guests-fullstack): [`studio`](../guests-fullstack/studio/README.md) (shared live stream studio with a Rust server embedding `nakd::Router`) and [`gallery`](../guests-fullstack/gallery/README.md) (photo gallery with live comments and reactions over a Python 3 `nakd --upstream` backend).

The workspace also includes [`dashboard`](dashboard/src/main.rs) (large scrollable layout benchmark), [`doom`](doom) (a C port of DOOM running in the same sandbox), and fault/stress tests ([`stress`](stress/src/main.rs), [`hang`](hang/src/main.rs), [`crash`](crash/src/main.rs)). [`plain_rust`](plain_rust/src/bin) writes the same cards inline and through plain helpers, as two binaries for a gate test. [`pictures`](pictures/src/bin) draws 500 pictures by path and by bytes, as two binaries for a measure row. [`requests`](requests/src/main.rs) reads two queries and a stream of messages and sends one action for a test against a `nakd` router.

## Creating an App

Complete the prerequisites (`rustup target add riscv32im-unknown-none-elf`) and generate `dev.key` once from the [Quick Start](../README.md#quick-start), then run the steps below from the repository root.

### 1. Create the crate

Copy `guests/hello` to `guests/<name>`, set `name = "<name>"` in its `Cargo.toml`, and add `"<name>"` to `members` in [`guests/Cargo.toml`](Cargo.toml). The crate only needs one dependency:

```toml
[dependencies]
nak-sdk = { path = "../../nak-sdk" }
```

[`guests/.cargo/config.toml`](.cargo/config.toml) configures the `riscv32im-unknown-none-elf` target, links against `nak-sdk`'s `link.x` (the linker script that places code, constants, data, and app metadata at the exact memory addresses the NAK sandbox expects), and passes `-max-store-memset=16`, `-max-store-memcpy=16`, and `-inline-threshold=2000`. The higher inline threshold keeps plain `&mut Ui` helpers in registers inside tight hot loops (such as the 10,000-card `dashboard`), at the cost of roughly 30% larger `.nak` binaries for typical multi-section apps.

If you create a standalone app outside `guests/`, create a `.cargo/config.toml` in your project folder with `-inline-threshold=2000` commented out by default:

```toml
[build]
target = "riscv32im-unknown-none-elf"

[target.riscv32im-unknown-none-elf]
rustflags = [
    "-C", "link-arg=-Tlink.x",
    "-C", "llvm-args=-max-store-memset=16",
    "-C", "llvm-args=-max-store-memcpy=16",
    # Uncomment for high-element-count apps with tight hot loops (e.g. thousands of elements per frame).
    # Keeps plain `&mut Ui` helpers inlined in registers, at the cost of ~30% larger `.nak` binaries.
    # "-C", "llvm-args=-inline-threshold=2000",
]
```

Also add `panic = "abort"` to `[profile.release]` (and an empty `[workspace]` table if the folder sits inside another Cargo workspace), and run `cargo build` from inside that project folder so Cargo picks up `.cargo/config.toml` (not via `--manifest-path` from a parent directory).

### 2. Write `src/main.rs`

Apps are `#![no_std]` and `#![no_main]` (and can add `#![deny(unsafe_code)]`). Keep persistent state in a struct and wire up your `render` function with `nak_main!`:

```rust
#![no_std]
#![no_main]

use nak_sdk::{Frame, Style, Ui, Variant, id, nak_main};

const ADD: u64 = id("add");

struct App {
    clicks: u32,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    // === Step 1. Read frame input and update app state ===
    if frame.clicked_id() == ADD {
        app.clicks += 1;
    }

    // === Step 2. Emit the UI tree ===
    // Copy the &'static Theme reference once so closures can use it concisely.
    let theme = ui.theme;
    ui.container(Style::new().pad(24).gap(12).bg(theme.bg), |ui| {
        ui.button(ADD, "Add", Variant::Primary);
        ui.label(("Clicks: ", app.clicks));
    });
}

// Wire up render as the entry point, initialize persistent App state, and set the tab/window title.
nak_main!(render, state: App = App { clicks: 0 }, title = "Counter");
```

Stateless apps can omit `state` and just write `fn render(frame: &Frame, ui: &mut Ui)` with `nak_main!(render);`.

`nak_main!` also accepts optional trailing settings for metadata, memory limits, versioning, and route prefetching:

```rust
nak_main!(
    render,
    state: App = App { clicks: 0 },
    title = "Counter",
    description = "Counts button clicks.",
    frame_arena_size = 4 * MIB,
    heap_size = 8 * MIB,
    stack_size = 512 * 1024,
    app_version = 1,
    prefetch_route = false,
);
```

`title` (1 to 128 UTF-8 bytes) appears in the tab and window title bar (defaulting to the filename without `.nak`). Both `title` and `description` (1 to 512 bytes) reject control, BiDi, line separator, private-use, and invisible formatting characters at compile time. `prefetch_route = true` lets `nakd` send the initial route's `QUERY` reply alongside the app image so the first frame can display data immediately.

`nak_main!` hashes the binary name (`CARGO_BIN_NAME`) into `app_id`, so each binary in a crate gets its own identity. Clients track `app_version` per publisher and `app_id`. `nakd` refuses a folder where two apps share an `app_id`. Give each app under one publisher key a distinct package or binary name.

### 3. Build, pack, and run

Build the RISC-V ELF, sign it into a `.nak` file in the repository root, and open it in `nak`:

```bash
cargo run --release -p nak-pack -- build guests/<name> --key dev.key --out <name>.nak
cargo run --release -p nak-host -- <name>.nak
```

`nak-pack build` combines `cargo build --release --target riscv32im-unknown-none-elf` and `nak-pack pack` into a single command. It accepts repeatable `-p` and `--bin` flags, passes any arguments after `--` to `cargo build`, and without `--out` writes each `.nak` beside its package's `Cargo.toml`.

To run the two steps manually (or pack an ELF built outside Cargo):

```bash
cd guests
cargo build --release -p <name>
cd ..
cargo run --release -p nak-pack -- pack guests/target/riscv32im-unknown-none-elf/release/<name> --key dev.key --out <name>.nak
```

Packing also writes a `<name>.sym` symbol table next to the `.nak` file. The host reads function names from it for the crash banner. The signed `.nak` holds the SHA-256 of the table. Pass `--title` or `--description` to override metadata. `nak-pack verify <name>.nak` checks the signature and the `.sym`. With a private `.sym`, `nak-pack symbolize <name>.nak <pc>` gives the function of a crash address. To serve packed apps over `nak://`, run `nakd` as shown in the [Quick Start](../README.md#quick-start).

## How NAK Apps Work

### Mental model: Host vs Guest

In NAK, you do not run a 60 FPS loop by default. Between events your app consumes **zero CPU**, so the first design question for any behavior is whether it is **the Host's job or your guest app's job**.

| What you want | Who does it | What to use | Guest `render()` runs? |
| :--- | :--- | :--- | :--- |
| Hover/pressed look on pointer targets, and tooltips | **Host** | `Style::hover(Paint)`, `Style::active(Paint)`, `Style::takes_pointer`, `ui.tooltip`, `Style::tooltip_when_cut` | **No** (0 guest CPU) |
| Reflow, wrapping, grids, masonry, fluid sizing | **Host** | `Style::wrap`, `wrap_columns`, `row_or_col`, `masonry`, `grow_w`/`grow_h`, `optional`, `cq_track` / `cq_*` | **No** |
| Scrolling, scrollbars, sticky headers, text selection, typing & caret | **Host** | `Style::scroll_y`, `scroll_x`, `sticky_y`, `ui.text_field` | Only when text changes or a watched list nears its edge |
| Cursor shape and pointer drag capture | **Host** | `Style::cursor(Cursor::...)`, `Style::draggable()` | On drag moves/release |
| App state changes (clicks, Enter, focus, dismissals, keys, timers, watches) | **Guest** | Read `frame` (`clicked_id`, `pressed_id`, `submitted_id`, `focused_id`, `is_dismissed`, `events`, `find_watch`) | Once per event |
| Structural UI changes on target hover or viewport width | **Guest** | Query `ui` (`ui.is_hovered(ID)`, `ui.viewport_width()`, `ui.viewport_height()`) | When hovered pointer target changes or viewport crosses a compared width |

The boundary between `frame` and `ui` follows one rule:

- **`frame` (`&Frame`)** tells you what happened since the previous `render()`. Reading `frame` is free and does not cause extra wakes.
- **`ui` (`&mut Ui`)** is what you draw and what you ask from the Host. Querying `ui.viewport_width()`, `ui.viewport_height()`, or `ui.is_hovered(ID)` tells the Host when to run `render()` again.

### The three steps inside `render()`

Every guest follows the same top-down flow so every widget in the frame sees the updated state with zero stale UI:

1. **Step 0 (optional, first frame only):** Check `if frame.is_first_frame()` to run one-time setup, such as initial defaults or heap allocations (see [First-frame initialization](#first-frame-initialization)).
2. **Step 1 (read `frame`, update `app`):** Handle discrete events (`frame.clicked_id()`, `frame.pressed_id()`, `frame.submitted_id()`, `frame.focused_id()`, `frame.is_dismissed(ID)`), drain `frame.events()`, read `frame.find_watch(ID)`, and call `frame.sync_text(ID, &mut app.buf)` only if you read a text buffer before emitting its field during live typing.
3. **Step 2 (emit into `ui`):** Emit the full UI tree from the updated `app` state, along with any `ui` queries or requests this frame needs (`ui.viewport_width()`, `ui.is_hovered(ID)`, `ui.title()`, `ui.request_redraw()`, `ui.request_focus()`, `ui.scroll_into_view()`).

### Event-driven immediate-mode UI

Every time `nak` invokes `render(frame, ui, app)`, your app emits its full UI tree for the current state. Building the UI performs **zero heap allocations** (no allocator, no garbage collector, no virtual DOM). Every element, formatted string, and style extension is written directly into a pre-allocated Frame Arena that resets for free after each frame. Your persistent state lives in `App`, and between events your app consumes zero CPU.

`nak` calls `render` on:

- Initial load
- Clicks, keyboard activation (`Tab` / `Enter` / `Space`, plus arrow selection inside radio and choice groups), and text input edits (edits always arrive in an earlier frame before Enter)
- Top-layer dismissals (clicking outside a popover, dropdown, select, or modal, or pressing `Esc`)
- Hover changes for pointer targets you query with `ui.is_hovered(id)`
- Scheduled redraws and timers (`request_redraw`, `request_redraw_at`, `request_wake_at`)
- Watch notifications (`Style::watch_size_and_visibility()` / `Style::watch_scroll()`) and raw input capture (`ui.request_capture()`)
- Pointer moves, releases, and cancels while a `Style::draggable()` handle is dragged
- A resize that moves the viewport across a size your last frame compared with `ui.viewport_width()` or `ui.viewport_height()`

Window resizes, wheel scrolling, and regular mouse movement do **not** run your app code unless you opt in. Instead, the client re-runs its native layout engine directly on your last frame.

### Layout and styling

- **Tree and root:** `ui.container(style, |ui| ...)` stacks children vertically, `ui.row(style, |ui| ...)` lays them out horizontally. The first emitted element is the root (`ui.style_page()` gives a vertically scrolling root on `theme.bg`).
- **Styles, units, and colors:** Chain `const` methods on `Style::new()` (padding, per-side `border_*`, `gap`, `radius`, `shadow`). Sizes are integer logical pixels, and colors are straight-alpha `0xRRGGBBAA` (use `rgb`, `hex`, or `oklch!` at compile time). `ui.label(text)` draws body text and `ui.style_text_muted()` styles captions.
- **Responsive layout (3 levels):** See [`responsive`](responsive/src/main.rs) and the `Fluid` section of [`showcase`](showcase/src/main.rs):
  - **Level 1 (layout modes, Host-only):** `expand_w`, `grow_w`, `w_permille`, `min_w`/`max_w`, `wrap`, `wrap_columns`, `row_or_col`, `masonry`, and `optional` reflow content with zero guest code.
  - **Level 2 (fluid lengths, Host-only):** `cq_track(floor, ceil)` and `cq_*` scale paddings, gaps, fonts, and sizes across container widths (`cq_name`/`cq_of` for named tracks).
  - **Level 3 (structural breakpoints, Guest):** Compare `ui.viewport_width()` / `ui.viewport_height()` (`below`, `at_least`, `every_px`) on every frame. The Host wakes `render` only when a threshold is crossed.
- **Viewport-relative sizes:** `w_view_permille` and `h_view_permille` size boxes as thousandths of the viewport (like CSS `vw`/`dvh`), bounded by `min_*`/`max_*` with zero guest renders on resize.

### Scrolling, lists, and sticky

- **Scrolling:** Containers clip overflow unless given `scroll_y()` or `scroll_x()` (including the root). Every non-root scroll container needs a unique ID so scroll position persists across frames. Add `hide_scrollbar()` to hide the overlay thumb, or `stick_to_bottom()` for chat/log auto-scroll. Call `ui.scroll_into_view(ID, ScrollAlign::Start)` (or `ScrollAlign::Nearest`) to scroll an emitted element into sight across its ancestor scroll containers. Scroll anchoring keeps identified rows stable when content above them changes (see the `Scroll` section of [`showcase`](showcase/src/main.rs)).
- **Virtual lists:** Combine `Style::virtual_list(above_h, below_h)` with a `const VirtualList` and `VirtualRows` in `App` to emit only the rows near the viewport, and call `rows.scroll_to_row(ui, &LIST, index, ScrollAlign::Start)` after `rows.update(...)` to jump to an off-screen row (see the `100,000 rows` card in [`showcase`](showcase/src/main.rs)).
- **Sticky headers:** `sticky_y()`, `sticky_x()`, and `sticky_xy()` pin elements inside their parent against the nearest scrolling ancestor (with `anchor_bottom()`, `anchor_right()`, and `offset(x, y)`). Give sticky elements an opaque background, and add `takes_pointer()` when controls scroll beneath them.

### Popups, tooltips, and controls

- **Tooltips and truncation:** Call `ui.tooltip("Save")` after a widget (or first inside a container) for Host-managed hover/focus tooltips with zero guest renders, or `ui.icon_tooltip(icon::INFO, "...")` for a standalone info icon with an attached tooltip. `ellipsis()` truncates overflowing text with `…`, and `tooltip_when_cut()` adds an automatic tooltip whenever text is truncated.
- **Popovers, menus, and modals:** `ui.popover`, `ui.dropdown`, `ui.select`, `ui.context_menu`, and `ui.modal` render in the top layer with automatic flipping, clamping, arrow-key navigation, and dismissal via outside click or `Esc` (`frame.is_dismissed(ID)`). See the `Popups` card in [`showcase`](showcase/src/main.rs).
- **Built-in controls:** `ui.button`, `ui.button_with_state` (`Busy`/`Success`), `ui.checkbox`, `ui.toggle`, `ui.radio`, `ui.choice`, `ui.disclosure`, `ui.link`, `ui.slider` (with `frame.update_slider`), `ui.slider_steps` (a list of numbers with `.labels(&[..])`, with `frame.update_slider_steps`), and `ui.text_field` / `ui.text_area` (with `.password()` masking and built-in `Ctrl+Z` / `Ctrl+Y` undo/redo). See [`showcase`](showcase/src/main.rs).
- **Cursors and drag handles:** `cursor(Cursor::...)` sets the hover cursor, and `draggable()` captures pointer moves, releases, and cancels without triggering text selection. `ui.resize_edge_x`, `resize_edge_y`, and `resize_corner` provide ready-made resize grips that light while hovered or dragged (see [`fluid`](fluid/src/main.rs)). `.no_grip()` draws a thin line in place of the icon, and `.grip(icon)` takes another icon.

### Links and routes

- **Host links:** `ui.link_to(ID, "Open the Gallery tab", "/gallery")` writes a link that the Host follows. A click or `Enter` follows it, and a middle click or `Ctrl+click` opens a `nak` target in a background tab. The guest does not get `clicked_id` for it. `ui.style_link_to(ID, style, target)` turns a card or a row into a link, and a button inside the card keeps its clicks. `ui.link(ID, label)` without a target stays a guest link with `clicked_id`.
- **Targets:** `/path`, `?query`, and `#fragment` change the route of the app on screen. `nak:/path` opens a path from the root of the same server, and `nak://host/path` opens another server. `https://` and `mailto:` targets open in the handler of the system (the default browser or mail client), and a middle click, `Ctrl+click`, or `Ctrl+Enter` opens them the same way, since they leave `nak`. The Host rebuilds each web or mail target before opening it, keeps `subject`, `body`, `cc`, and `bcc` on `mailto:`, and refuses a user name in `https:` or an unknown `mailto:` field. Every other scheme is refused with a line in the `Console` tab of DevTools. The target is copied into the Frame Arena, so a target formatted into a buffer on the stack works.
- **Programmatic navigation:** Call `nak_sdk::navigate("/gallery")` to navigate from guest code (resolved relative to the current route like `ui.link_to`). It pushes a Back/Forward history entry when triggered by user input (a click, key press, or field submit) and replaces the active entry otherwise, resetting scroll on path changes and scrolling to `#fragment` targets on the same frame. Call `nak_sdk::replace_route("?tab=2")` to update the route and replace the active history entry while keeping current scroll positions.
- **Address preview:** Before a click, the Host shows the address a link opens in a box at the bottom left of the pane (and at the bottom right while the pointer is inside that box), for the link under the pointer or the link with the focus ring. A long address is shortened, and a refused target shows its reason in red.
- **Reading the route:** `frame.route()` holds the path after `/<slug>` with its query and fragment, and a local file starts at `/`. `frame.route_path()`, `frame.route_fragment()`, and `frame.query_params()` split it, and `decode_percent(raw, &mut out)` decodes a value into `out`. `frame.is_route_changed()` is true in the frame after a link, `navigate`, `replace_route`, a typed `#fragment`, `Back`, or `Forward` changes the route. A link to the address on screen sets it too. Check `frame.is_first_frame() || frame.is_route_changed()` to set the state of the app from its route.
- **Section fragments (`#name`):** A route with `#name` percent-decodes the fragment and scrolls to the first shown element with `id("name")`. A `#name-42` fragment also matches `item_id("name", 42)` for canonical `u32` digits without leading zeros. Thus `#row-007` matches only `id("row-007")`. An empty `#`, or `#top` without a matching element, scrolls the root container to `0`. Without a fragment, a link to the address on screen also aims the root at `0`. Every route scroll applies in the first frame the app draws after its route changes. The element lands at the start of each scroll container on `y`, clear of stuck sticky headers. On `x`, it lands at the nearest edge. A missing target waits across frames until the element appears. A wheel move, a pointer press, a key press, or another navigation drops a waiting target. Same-path fragments and links to the address on screen glide when smooth scrolling is enabled in Settings. Loads, `Reload`, path changes, `Back`, `Forward`, and `Leave` jump on their first frame.
- **History:** `Back`, `Forward`, `Alt+Left`, `Alt+Right`, and mouse buttons 4 and 5 step the history of the pane. Stepping restores every scroll container to the offset where you left it. A `stick_to_bottom()` container that was at the bottom returns to the bottom of its new content. Changing the path resets scroll positions, while changing only `?query` or `#fragment` keeps them. See the `Links` card (relative, `nak:/`, `https://`, `mailto:`, and `/#gallery` links), the tabs, and the section headers of [`showcase`](showcase/src/main.rs).
- **Search apps (`?q=`):** When a user searches from the address bar (or clicks `Search "<host>"` after a bare host fails DNS lookup), the Host opens `default_search_url` from `settings.cfg` (`nak://` without a `#fragment` or an existing `q` parameter) and appends `q=<encoded>` after any query parameters the address already carries, while keeping any `?nak-key=<pubkey>` off the wire and out of `frame.route()`. Every byte outside `A-Za-z0-9-._~` is written as uppercase `%XX`, so spaces arrive as `%20` and `+` arrives as `%2B`. Read `q` through `frame.query_params()` and decode it with `decode_percent(raw, &mut out)`. A search from the bar loads the new `?q=` URL (`frame.is_first_frame()`), while in-app `?q=` links, `Back`, and `Forward` keep the running instance and set `frame.is_route_changed()`, so `frame.is_first_frame() || frame.is_route_changed()` covers every search transition. A query that pushes the route past `4096` bytes (`MAX_ROUTE_BYTES`) is refused in the bar with `the search text is too long`, and searching before `default_search_url` is configured shows `No search engine is set. Enter a nak:// address or local path.`

### Requests to the server

- **Origin requirement:** A local `.nak` file opened directly from disk has no network origin, so every request fails with `NetError::Transport(TransportError::NoNetworkOrigin)`. To make network calls, serve the app through `nakd` as `index.nak` or `<slug>.nak` and open its `nak://` URL.
- **Handles, payloads, and errors:** `nak_sdk::net::Query` reads data from the origin server and `nak_sdk::net::Action` sends state changes. Store handles in the `App` struct of `nak_main!` so responses persist across frames (up to 256 active handles, each holding a 32 KiB heap buffer by default, so apps keeping more than roughly 30 handles raise `heap_size`). Responses and application error bodies arrive as `Payload` (`bytes()`, `text()`, `content_type()`, `code()`), and failures report `NetError::App(code)`, `NetError::Transport(TransportError)`, or `NetError::Cancelled`. Call `error.as_str()` on `NetError` or `TransportError` for a static UI label without pulling `core::fmt::Debug`. Every handle (`Query`, `Action`, `Stream`) also exposes `is_degraded()` to report when the origin fell back from QUIC to TCP.
- **Reading:** Call `query.fetch(ui, "/items")` on every `render` that displays the data, and inspect `data()`, `is_loading()`, `error()`, and `error_body()` in the same frame. The Host runs `render` again when the response arrives, and changing the request cancels the previous one. While `fetch` has no `Ok` data, it sets `FRAME_OUTPUT_HOLD` for up to `clamp(rtt + 40 ms, 100 ms, 250 ms)`. On an app load after the opening frame of the window, the Host keeps the loading page or the previous View until the first frame that does not hold. Inside a running app, the Host holds the previous frame after a click, key, pointer button, or navigation, and the frame right after it. A load ready before the opening frame of the window shows at once. Refreshing with `query.invalidate()` ahead of `fetch` keeps existing `Ok` data visible without holding.
- **Prefetching the opening route:** Set `prefetch_route = true` in `nak_main!` so `nakd` runs a parallel `QUERY` for the app's opening route (via `--upstream` or a matching `Router` `.query` handler) and streams the reply alongside the app image. To consume the prefetched reply, the first frame must call `Query::fetch` or `Query::fetch_swr` with `frame.route()` and no metadata or body. When a first frame queries its own route without `prefetch_route = true`, DevTools logs a hint in the `Console` tab. A prefetched reply is dropped (and resent normally) if the guest's `Query` sets `.no_0rtt()` when the load ran in 0-RTT, or `.quic_only()` when the load fell back to TCP.
- **Live typing:** Use `query.fetch_swr(ui, req)` when a search box, filter, or control updates the request frequently. It holds like `fetch` while no `Ok` `data()` has arrived, then keeps those results interactive on screen without holding while updated queries load.
- **Buffer sizing:** Responses exceeding 32 KiB succeed automatically on a second round trip at the reported size, and `query.set_buffer_bytes(bytes)` avoids that extra round trip. DevTools logs the first oversized `Query` with the exact `Query::set_buffer_bytes` size in the `Console` tab.
- **Mutations:** `action.send(ui, req("/save").content_type(CONTENT_JSON), body)` (or `send_borrowed` for static slices) returns `false` while an earlier request is in flight or waiting for frame capacity, and returns `true` both when queued and when it failed locally (such as `InvalidArg` or `OutOfMemory`, which then show up in `take_completed()` and `error()`). Inspect `action.is_pending()`, `action.error()`, and `action.reset()` (to cancel an in-flight action and clear its state). For live auto-save fields, keep a dirty flag for the latest value in `App`, poll `action.take_completed()` ahead of `send`, and clear the dirty flag once `send` returns `true`. Bind `let state = action.button_state(ui);` before calling `ui.button_with_state(..., state)` (avoiding two `&mut ui` borrows in one call) for automatic `Busy` (after 150 ms) and `Success` (for 1.5 s) states.
- **Streams:** `nak_sdk::net::Stream` subscribes to server-pushed feeds such as live updates or chat. Call `stream.open(ui, "/feed")` on every `render` that displays the stream, and read incoming data with `stream.next_chunk(ui)` for raw byte chunks or `stream.next_message(ui)` for messages sent via `nakd`'s `StreamWriter::try_send_message` (or an `--upstream` backend). Each chunk or message is yielded once, and at most one read stays in flight so a stream pauses automatically on the server while the app stops reading it. Visible Views can either drain messages in a `while let` loop or take one message per frame. Hidden Views wake immediately for completions while their background CPU budget allows, so draining fast feeds in a `while let` loop avoids burning a separate wake per message. Inspect `stream.is_connecting()` while waiting for the open response, `stream.is_ended()` once the stream has failed or ended with all buffered bytes read (check it after draining `next_message`/`next_chunk` so errors discovered mid-drain, such as `Oversized` or a truncated tail, schedule a reconnect in the same frame), `stream.error()` for any terminal error, and `stream.error_body()` for an application error payload returned on open. Call `stream.reconnect()` or `stream.close()` (or change the request) to open an ended stream again, and call `stream.set_buffer_bytes(bytes)` to raise the default 64 KiB buffer for messages larger than 64 KiB minus their 4-byte length prefix (up to 32 concurrent streams per View).
- **Request builder and limits:** `req(path)` supports `.param(key, value)`, `.meta(key, value)`, `.content_type(tag)`, `.timeout_ms(ms)`, `.no_0rtt()`, and `.quic_only()`, and `encode_percent(text)` percent-encodes dynamic path segments. `Query` and `Stream` carry no request body, `.content_type` applies to `Action::send` / `send_borrowed` only, and only `Query` is eligible for 0-RTT early data. Requests cap at 32 query parameters, 32 metadata pairs, 4096 bytes for the encoded route, 4096 packed bytes for metadata, and a 15 s default timeout (clamped to 120 s max).

### IDs, focus, and interaction

- **IDs:** Assign IDs with `id("save")`, `item_id("row", i)`, or `child_id(parent, part)` to name elements across frames. IDs serve clicks, focus, hover, watches, scroll state, scroll anchoring, and `#fragment` targets. `nak_abi::id` defines them over bytes, and `nak_ui` and `nak_sdk` re-export them over `&str`. An ID does not take the pointer. Add `Style::takes_pointer()` on custom clickable boxes, hover cards, and opaque bars (built-in controls set it automatically). Elements without `takes_pointer()` pass hover and presses through, and `DISABLED_ID` disables a control. Two pointer targets with one ID share clicks and hover. Keep section IDs distinct from widget IDs. In [`showcase`](showcase/src/main.rs), the canvas uses `id("wave_canvas")` while `write_section` gives the Canvas header row `id("canvas")`.
- **Reading input:** Check `frame.clicked_id()`, `frame.pressed_id()`, `frame.submitted_id()`, `frame.focused_id()`, and `frame.is_dismissed(ID)` at the top of `render`.
- **Keyboard navigation:** `Tab` / `Enter` / `Space` work automatically across interactive controls. Inside `ui.style_choice_group()` or `Style::radio_group()`, `Tab` stops once on the selected option and arrow keys cycle choices. Focused sliders forward arrows, `Home`, `End`, `PageUp`, and `PageDown` to `frame.events()`.

### Timers, raw input, and titles

- **Animations:** Call `ui.request_redraw()` each frame for smooth motion at the display refresh rate, driven by `frame.timestamp_us()`. For slow or discrete animations (such as a slow pulse or countdown), compute the next step timestamp and call `ui.request_redraw_at(next_ts)` so the app does not wake on every vblank. Use `Style::offset(dx, dy)` or `offset_permille(dx, dy)` to shake or slide an element and its subtree without moving siblings.
- **Scheduled wakes:** Call `ui.request_redraw_at(ts)` for a one-shot frame while the tab is visible, or `ui.request_wake_at(ts)` to keep ticking even while the tab is hidden (check `frame.is_hidden()` to skip building UI while hidden, as in [`clock`](clock/src/main.rs)).
- **Game / canvas input:** Call `ui.request_capture()` to lock and capture keyboard and mouse input on a click in the pane (or on `Enter` when no control or text field is focused), then read events via `frame.events()` and check held keys with `frame.is_scancode_down(key::W)`.
- **Dynamic titles:** Call `ui.title("Inbox (3)")` (or `ui.title_copy(&buf)`) to change the tab and window title for the current frame, overriding the default title set in `nak_main!`.

### Typography and fonts

`Style::font_size(px)` accepts sizes from `1` to `1023` pixels (0 defaults to 14 px) and supports `bold`, `italic`, `mono`, `underline`, and `strikethrough`. The client ships with embedded **Inter 4.1** and **Cascadia Mono** covering Latin, Greek, and built-in `icon::*` glyphs, and automatically falls back to OS system fonts (DirectWrite on Windows, fontconfig on Linux) for other scripts and symbols. Fallback lookups share a 16 ms budget per frame and cache for the process. On Linux, the first page in a new script can reflow over a few frames while lookups finish.

## Common Patterns

### First-frame initialization

Zero-initialize large `App` structs in `nak_main!` so they stay in `.bss` (0 bytes in the `.nak` image on disk), and run one-time defaults or heap allocations when `frame.is_first_frame()` is `true`. Marking the helper `#[cold]` and `#[inline(never)]` keeps one-time setup code out of the hot `render` path:

```rust
#[cold]
#[inline(never)]
fn init(app: &mut App) {
    app.newsletter = true;
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    if frame.is_first_frame() {
        init(app);
    }
    // ...
}
```

### Reusable styles and components

Every `Style` method is `const fn` and `Style` is `Copy`, so reusable styles work at compile time with zero runtime lookup overhead:

```rust
const CARD: Style = Style::new().pad(16).gap(8).radius(8);

fn card_style(theme: &Theme) -> Style {
    CARD.bg(theme.surface).border(theme.border, 1)
}

fn compact(style: Style) -> Style {
    style.pad(8).gap(4)
}

// Apply a modifier on a condition with Style::when, or override fields directly:
let style = card_style(ui.theme).when(is_narrow, compact).w(300);
```

When a reusable style carries hover/active paints, size bounds, or fluid lengths (`Style<Ext>`) and is emitted inside a loop, call `ui.bake(...)` once before the loop so the extension record is written only once per frame:

```rust
let row = ui.bake(
    Style::new()
        .row()
        .expand_w()
        .pad(8)
        .takes_pointer()
        .hover(Paint::new().bg(ui.theme.surface_hover)),
);
for i in 0..count {
    ui.container(row.id(item_id("row", i)), |ui| { /* ... */ });
}
```

To group parent and child styles together without collisions (the Rust equivalent of scoped component styles), wrap them in a helper function such as `fn write_card(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui))`. A child without `takes_pointer()` follows the hover and active paints of its nearest pointer-target ancestor for group hover.

### Handle events at the top of `render`

Read all frame inputs and mutate `app` before emitting any UI so every element in the frame reflects the new state:

```rust
// Clicks, list items, and Enter submissions all share one u64 id pattern.
if let Some(i) = item_index(frame.clicked_id(), "row") {
    app.selected = i;
}
if frame.submitted_id() == SEARCH || frame.clicked_id() == SUBMIT {
    app.submitted_count += 1;
}

// Call frame.sync_text only if you read a buffer before emitting its text_field during live typing
// (for example, a live search filter or a header button checking app.query.is_empty()).
frame.sync_text(FILTER, &mut app.filter);
```

### Fixed array of text inputs in `App`

```rust
struct App {
    rows: [TextBuffer<64>; 32],
}

nak_main!(render, state: App = App { rows: [const { TextBuffer::new() }; 32] });
```

### Heap-allocated pixel canvas

Avoid storing a large fixed array like `pixels: [[u8; 4]; WIDTH * HEIGHT]` directly inside `App`. It locks the buffer to a compile-time size, bloats static memory, and embeds the entire array into your `.nak` binary on disk if any field in `App` is non-zero. Instead, store an 8-byte slice reference (`&'static mut [[u8; 4]]`) in `App` and allocate the backing buffer once on the persistent heap (default 1 MB, configurable with `heap_size`):

```rust
struct App {
    // Only an 8-byte slice handle (pointer + length) lives in App, not the pixel array itself.
    pixels: &'static mut [[u8; 4]],
}

fn render(_frame: &Frame, ui: &mut Ui, app: &mut App) {
    if app.pixels.is_empty() {
        app.pixels = heap_alloc_slice(WIDTH * HEIGHT, [0; 4]).unwrap_or_default();
    }
    ui.pixels(Style::new(), app.pixels, WIDTH as u16, HEIGHT as u16);
}

nak_main!(render, state: App = App { pixels: &mut [] });
```

To size a canvas dynamically to its laid-out box (as in [`showcase`](showcase/src/main.rs)), attach `Style::watch_size_and_visibility()` and read `dev_inner_width` / `dev_inner_height` (device pixels) from `frame.find_watch`. Size the backing `WIDTH * HEIGHT` buffer for the highest display scale you want to support, and combine `fit_fill()` with `pixelated()` so pixels map 1:1 to the box without blurring:

```rust
let [w, h] = frame
    .find_watch(CANVAS)
    .map_or([1, 1], |entry| [entry.dev_inner_width.clamp(1, WIDTH as u16), entry.dev_inner_height.clamp(1, HEIGHT as u16)]);
let canvas = Style::new().id(CANVAS).watch_size_and_visibility().expand_w().h(64).max_w(MAX_W).fit_fill().pixelated();
ui.pixels(canvas, &app.pixels[..usize::from(w) * usize::from(h)], w, h);
```

### Images from PNG, JPEG, or WebP files

Embed image bytes with `include_bytes!` and pass them to `ui.image_bytes` (see the Gallery in [`showcase`](showcase/src/main.rs)). The client reads dimensions and EXIF orientation from the header on the first frame so layout never shifts, then decodes pixels asynchronously on background threads:

```rust
const LOGO: &[u8] = include_bytes!("../assets/logo.png");
const PHOTO: &[u8] = include_bytes!("../assets/photo.jpg");

fn render(_frame: &Frame, ui: &mut Ui, _app: &mut App) {
    // Natural size in logical pixels (or set one of w/h to preserve aspect ratio).
    ui.image_bytes(Style::new(), LOGO);
    // Cover a fixed box with rounded corners and a placeholder background while decoding.
    let thumbnail = Style::new().w(200).h(150).bg(ui.theme.bg).fit_cover().radius(8);
    ui.image_bytes(thumbnail, PHOTO);
}
```

Unreadable or broken files fall back to the element's `bg` without failing the frame (their count shows in DevTools under Network). Animated WebP renders its first frame.

### Images by path

`ui.image_path` draws a PNG, JPEG, or WebP file that the client fetches from the origin server as a `QUERY` (answered by a static file, a `Router` `.query` handler, or an `--upstream` backend). The path starts with `/` and takes any text source, such as a tuple.

```rust
let thumbnail = Style::new().w(200).h(150).bg(ui.theme.bg).fit_cover();
ui.image_path(thumbnail, ("/photos/", photo_id, ".webp"));
```

Give the box a size, since a picture lays out at 0 by 0 until its header arrives. For a private picture, pass a signed path that your server hands out in an authenticated `Query`. An empty, overlong, or invalid path, an app opened from a local `.nak` file without an origin, or a failed fetch or decode draws the element's `bg` placeholder and adds a line in DevTools under Network.

The client fetches image files up to `128 MiB`. A larger file falls back to the element's `bg` placeholder and logs a line in DevTools under Network with `TRANSPORT_ERR_OVERSIZED`. Cached file copies across all open tabs share a single limit, `512 MiB` by default and set in `about:settings`. When space is needed, copies leave from the longest-hidden tab first. An evicted image fetches again only when it needs a new decode, for example at a different size.

### Responsive label-and-control row

Keep a label beside its control on wide viewports and stack it on narrow panes with no viewport query:

```rust
ui.row(Style::new().wrap().center_cross().expand_w().gap(16), |ui| {
    ui.container(Style::new().expand_w().min_w(320), |ui| {
        ui.text(Style::new().wrap().expand_w(), "Smooth scrolling");
    });
    ui.row(Style::new().gap(8), |ui| {
        ui.toggle(SMOOTH, "", smooth);
    });
});
```

### Centered chart label at a given `y`

```rust
const H: i32 = 20;
ui.container(Style::new().overlay().offset(0, y - H), |ui| {
    ui.row(Style::new().h(2 * H as u16).center_cross(), |ui| {
        ui.text(ui.style_text_muted().font_size(14), "50 ms");
    });
});
```

## Gotchas and Limits

### Text and lifetimes

- **Do not pass stack `&str` slices to `ui.text`, `ui.title`, or `ui.image_path`:** All three store only the slice's address, and the client reads the bytes after `render` returns. String literals and `static`s work directly, and numbers (`u8` to `u32`, `i8` to `i32`), `char`, `format_args!`, and tuples like `("clicks: ", count)` or `("/photos/", id, ".webp")` are copied into the frame automatically. A `&TextBuffer` works like a `&str`. For temporary stack strings or a buffer you reuse multiple times in one frame, use `ui.text_copy`, `ui.title_copy`, or `format_args!` (for `ui.image_path`).

### IDs and watches

- **Keep IDs unique:** Two pointer targets with the same ID share clicks and hover, so use `item_id("row", i)` in loops. Every `text_field` / `text_area` and every watched element must have a unique ID that is neither `0` nor `DISABLED_ID` (violating this rejects the frame).
- **Watch limits:** Up to `calculate_max_watch_entries(frame_arena_size)` watched elements per frame, which is `frame_arena_size / 512`. That is 128 on the smallest arena of 64 KB and 32,768 on an arena of 16 MB. Watch boxes are reported starting on the frame after an element is first watched.

### Logging to the Console

`nak_sdk::log::info`, `warn` and `error` take a `&str`, and the `info!`, `warn!` and `error!` macros take the arguments of `format!`. The lines show in the `Console` tab of DevTools (`F12`), warnings in the color of `Tone::Warning` and errors in the color of `Tone::Danger`. The lines of the Host carry a `Host` badge.

```rust
nak_sdk::log::info("loading the cart");
nak_sdk::warn!("{} items did not fit", hidden);
```

- **Copies:** Each call copies its text, so a string on the stack works.
- **Limits:** A frame holds 32 lines and 8 KB of text. A line holds up to 1024 bytes and is cut at a character boundary past that. Lines past a limit are dropped, and so is a log call made inside the `Display` of a value another log call formats. The frame ends with a warning that counts them. An empty line is skipped.
- **Repeats:** A line equal to the one before it shows once, with a count.
- **Panics:** When the app panics, the lines of its last frame still reach the `Console`, followed by `the app panicked`.
- **Terminal:** `nak --log-stderr app.nak` also writes every line of the `Console` to stderr.
- **Binary size:** The macros pull `core::fmt` into the `.nak`, and the plain functions do not.

### Binary size, memory, and CPU budgets

During development, press `F12` to open DevTools and inspect your app's live Frame Arena usage (including overflow warnings), heap usage, and per-frame instruction count against the budget.

- **Zero-initialize large `App` structs:** Even one non-zero field in `App`'s initializer embeds the entire `App` struct into your `.nak` binary on disk. If `App` holds large arrays or `TextBuffer`s, initialize it to all zeros and set default values inside `if frame.is_first_frame()` (see [`form`](form/src/main.rs)).
- **Keep `.text` small:** Prefer `error.as_str()` and flat text tuples (such as `("Load failed: ", err.as_str())`) over `format_args!("{err:?}")`, which pulls 6 to 13 KB of `core::fmt::Debug` into `.nak`. Keep stateful logic out of `const N` generic wrappers (such as `TextSlot<const N>`) so it is not monomorphized once per buffer size.
- **Region defaults:** Frame Arena defaults to **1 MB** (min 64 KB, max 16 MB), heap to **1 MB** (max 64 MB), and stack to **256 KB** (max 4 MB). Elements written past the end of the Frame Arena are dropped silently (check `ui.has_overflowed()` to break early out of large loops).
- **Instruction budget:** First frame gets **160,000,000** instructions, subsequent frames get **35,000,000**. Exceeding the budget, panicking, or breaking a frame rule stops the app cleanly and displays an error banner in its pane.
- **Pixel budget:** Boxes, shadows, images, text and scrollbars of a frame cover at most **64 times** the area of the pane. The primitive that crosses it still draws, and every later one in paint order is dropped. DevTools counts them as dropped primitives, and the pane's Console gets one line the first time.

### Images, pixel buffers, and math

- **Image lifetimes and limits:** Buffers passed to `ui.pixels` and `ui.image_bytes` must outlive `render` (`static` / `const`, `App`, or heap, never stack slices). Per pane, raw `ui.pixels` data and non-`const` `ui.image_bytes` buffers are each capped at **16 MB** per frame (exceeding this fails the frame), with up to **4,096** distinct images on screen at once.
- **Image style modifiers:** `fit_contain()` (default), `fit_cover()`, `fit_fill()`, `fit_scale_down()`, `fit_none()`, `pixelated()`, and `opacity(u8)` apply only to `ui.pixels`, `ui.image_bytes`, and `ui.image_path` (using them on any other element fails the frame). Setting only `w` or `h` preserves the image's aspect ratio.
- **Premultiplied pixels:** Unlike `Style` colors (straight alpha), `ui.pixels` expects premultiplied `[R, G, B, A]` pixels (`[u8; 4]`). Convert straight colors with `to_pixel()`.
- **No hardware FPU:** `rv32im` runs `f32` and `f64` in software (roughly 45 to 95 instructions per `f32` op, and ~1,350 instructions for `libm::sinf`), so prefer integer arithmetic in hot loops.
