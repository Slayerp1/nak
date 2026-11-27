# Building a NAK App

A NAK app (also called a **guest** because it runs inside the client's sandbox) is a compact 32-bit RISC-V (`rv32im`) binary signed with an Ed25519 key. Any language targeting `rv32im` can build `.nak` apps with bindings to the NAK binary ABI (for example, [`doom`](doom) is compiled from C). Today, the official SDK is for Rust (`nak-sdk`, which re-exports the `nak-ui` widget builder and `nak-abi` types), and this guide walks through using it.

To browse the full Rust API reference locally, generate the docs from the repository root:

```bash
cargo doc --no-deps -p nak-sdk -p nak-ui -p nak-abi --open
```

## Table of Contents

- [Examples](#examples)
- [Your First App](#your-first-app)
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

The workspace also includes [`dashboard`](dashboard/src/main.rs) (large scrollable layout benchmark), [`doom`](doom) (a C port of DOOM running in the same sandbox), and fault/stress tests ([`stress`](stress/src/main.rs), [`hang`](hang/src/main.rs)). [`plain_rust`](plain_rust/src/bin) writes the same cards inline and through plain helpers, as two binaries for a gate test.

## Your First App

All commands below run from the repository root (on both Windows and Linux).

### 1. Install the RISC-V target (once)

```bash
rustup target add riscv32im-unknown-none-elf
```

### 2. Create the crate

Copy `guests/hello` to `guests/<name>`, set `name = "<name>"` in its `Cargo.toml`, and add `"<name>"` to `members` in [`guests/Cargo.toml`](Cargo.toml). The crate only needs one dependency:

```toml
[dependencies]
nak-sdk = { path = "../../nak-sdk" }
```

[`guests/.cargo/config.toml`](.cargo/config.toml) configures the `riscv32im-unknown-none-elf` target, links against `nak-sdk`'s `link.x` (the linker script that places code, constants, data, and app metadata at the exact memory addresses the NAK sandbox expects). It also passes the LLVM flags `-max-store-memset=16`, `-max-store-memcpy=16` and `-inline-threshold=2000`. With them, plain `&mut Ui` helpers and element writes stay in registers, and a guest needs no attribute for speed. If you create a standalone app outside `guests/`, copy that `.cargo/config.toml` into your project folder.

### 3. Write `src/main.rs`

Apps are `#![no_std]` and `#![no_main]`. Keep persistent state in a struct and wire up your `render` function with `nak_main!`:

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

`nak_main!` also accepts optional trailing settings for metadata and memory limits:

```rust
nak_main!(
    render,
    state: App = App { clicks: 0 },
    title = "Counter",
    description = "Counts button clicks.",
    frame_arena_size = 4 * MB,
    heap_size = 8 * MB,
);
```

`title` (1 to 128 UTF-8 bytes) appears in the tab and window title bar (defaulting to the filename without `.nak`). Both `title` and `description` (1 to 512 bytes) reject control, BiDi, line separator, and private-use characters at compile time.

### 4. Build, pack, and run

Build the RISC-V ELF inside `guests/`:

```bash
cd guests
cargo build --release -p hello
cd ..
```

Generate a local signing key once (if you have not already):

```bash
cargo run --release -p nak-pack -- keygen dev.key
```

Pack and sign the binary into a `.nak` file (this also writes a matching `.sym` symbol table next to it for readable crash reports, and supports `--title` / `--description` overrides):

```bash
mkdir dist
cargo run --release -p nak-pack -- pack guests/target/riscv32im-unknown-none-elf/release/hello --key dev.key --out dist/hello.nak
```

Open it directly in `nak`:

```bash
cargo run --release -p nak-host -- dist/hello.nak
```

Or serve the whole `dist/` folder over `nak://` with `nakd` and open the printed URL in a second terminal (restart `nakd` after repacking):

```bash
cargo run --release -p nakd -- dist
cargo run --release -p nak-host -- nak://127.0.0.1:9000/hello
```

You can also render an app's first frame headlessly to a PNG for visual checks with `cargo run --release -p nak-host -- --screenshot dist/hello.png --size 640x400 dist/hello.nak` (run `nak --help` for all options).

## How NAK Apps Work

### Mental model: Host vs Guest

In NAK, you do not run a 60 FPS loop by default. Between events your app consumes **zero CPU**, so the first design question for any behavior is: **is this the Host's job or my guest app's job?**

| What you want | Who does it | What to use | Guest `render()` runs? |
| :--- | :--- | :--- | :--- |
| Hover and pressed look (colors, border, radius, shadow) | **Host** | `Style::hover(Paint)`, `Style::active(Paint)` | **No** (0 guest CPU) |
| Reflow, wrapping, grids, masonry, fluid sizing | **Host** | `Style::wrap`, `wrap_columns`, `row_or_col`, `masonry`, `cq_track` / `cq_*` | **No** |
| Scrolling, scrollbars, sticky headers, text selection, typing & caret | **Host** | `Style::scroll_y`, `scroll_x`, `sticky_y`, `ui.text_field` | Only when text changes or a watched list nears its edge |
| Cursor shape and pointer drag capture | **Host** | `Style::cursor(Cursor::...)`, `Style::draggable()` | On drag moves/release |
| App state changes (clicks, Enter, focus, keys, timers, watches) | **Guest** | Read `frame` (`clicked_id`, `submitted_id`, `focused_id`, `events`, `find_watch`) | Once per event |
| Structural UI changes on hover or viewport width | **Guest** | Query `ui` (`ui.is_hovered(ID)`, `ui.viewport_w()`, `ui.viewport_h()`) | When hover changes or viewport crosses a compared width |

The boundary between `frame` and `ui` follows one rule:

- **`frame` (`&Frame`)** tells you what happened since the previous `render()`. Reading `frame` is free and never causes extra wakes.
- **`ui` (`&mut Ui`)** is what you draw and what you ask from the Host. Querying `ui.viewport_w()`, `ui.viewport_h()`, or `ui.is_hovered(ID)` tells the Host when to run `render()` again.

### The three steps inside `render()`

Every guest follows the same top-down flow so every widget in the frame sees the updated state with zero stale UI:

1. **Step 0 (optional, first frame only):** Check `if frame.is_first_frame()` to run one-time setup, such as initial defaults or heap allocations (see [First-frame initialization](#first-frame-initialization)).
2. **Step 1 (read `frame`, update `app`):** Handle discrete events (`frame.clicked_id()`, `frame.submitted_id()`, `frame.focused_id()`), drain `frame.events()`, read `frame.find_watch(ID)`, and call `frame.sync_text(ID, &mut app.buf)` only if you read a text buffer before emitting its field during live typing.
3. **Step 2 (emit into `ui`):** Emit the full UI tree from the updated `app` state, along with any `ui` queries or requests this frame needs (`ui.viewport_w()`, `ui.is_hovered(ID)`, `ui.title()`, `ui.request_redraw()`, `ui.request_focus()`).

### Event-driven immediate-mode UI

Every time `nak` invokes `render(frame, ui, app)`, your app emits its full UI tree for the current state. Building the UI performs **zero heap allocations** (no allocator, no garbage collector, no virtual DOM): every element, formatted string, and style extension is written directly into a pre-allocated Frame Arena that resets for free after each frame. Your persistent state lives in `App`, and between events your app consumes zero CPU.

`nak` calls `render` on:

- Initial load
- Clicks, keyboard activation (`Tab` / `Enter` / `Space`, plus arrow selection inside radio and choice groups), and text input edits (edits always arrive in an earlier frame before Enter)
- Hover changes for elements you query with `ui.is_hovered(id)`
- Scheduled redraws and timers (`request_redraw`, `request_redraw_at`, `request_wake_at`)
- Watch notifications (`Style::watch_size_and_visibility()` / `Style::watch_scroll()`) and raw input capture (`ui.request_capture()`)
- Pointer moves, releases, and cancels while a `Style::draggable()` handle is dragged
- A resize that moves the viewport across a size your last frame compared with `ui.viewport_w()` or `ui.viewport_h()`

Window resizes, wheel scrolling, and regular mouse movement do **not** run your app code unless you opt in. Instead, the client re-runs its native layout engine directly on your last frame.

### Layout, styles, and IDs

- **Tree and root:** `ui.container(style, |ui| ...)` creates a parent node whose children are emitted inside the closure, top to bottom. `ui.row(style, |ui| ...)` lays them out left to right. The first element is the root container, and `ui.style_page()` gives a root that scrolls over `theme.bg`.
- **Scrolling:** A container scrolls vertically only with `Style::scroll_y()`, and the root needs it too. Any other container cuts off what overflows its box. A scroll container other than the root needs an ID that no other scroll container of the frame uses. The client keeps its scroll by that ID from frame to frame. A frame that breaks this fails with an error that names the element. Give a pane `expand_h().scroll_y()` to fill the height its parent has left and scroll the rest. `hide_scrollbar()` leaves the scrollbar undrawn, and the container still scrolls. `Style::scroll_x()` scrolls a container sideways by the same rules. In a `.scroll_x()` column, a row of fixed cells keeps its width, and wrapping text wraps at the container. `Style::stick_to_bottom()` keeps a chat or a log at its bottom while new content arrives. A scroll up lets it go, and `End` holds it at the bottom again. A scrolled container keeps the element in view where it was when content above it grows or shrinks, as browsers do. That element needs an ID. Give rows IDs that stay with them, such as `item_id("msg", n)` counted from the bottom for older messages. The `Scroll` section of [`showcase`](showcase/src/main.rs) uses all of them except `hide_scrollbar()`.
- **Long lists:** `Style::virtual_list(above_h, below_h)` makes a column that holds only the rows near the view. It fills the width of its parent, and a narrower list sets `max_w`. Put it in a scroll container with an ID, such as `h(300).scroll_y()`, or in a page that scrolls. Give the list an ID and no height. A `const VirtualList` holds the count of rows and your estimate of a row with its gap. It also holds the height the first frame fills and the name of the row IDs. Keep a `VirtualRows` in `App` and call its `update` with `frame.find_watch(LIST)` at the top of `render`. Write the rows of its `range()` with the IDs of `row_id(index)`, and pass its `above_h` and `below_h` to `virtual_list`. The client scrolls over every row and runs `render` when the view nears an end of your rows. The `100,000 rows` card of [`showcase`](showcase/src/main.rs) does this.
- **Sticky headers and bars:** `Style::sticky_y()` keeps an element in the flow and holds it at the top while its scroll container scrolls. It sticks to the nearest container above it that scrolls on y, or to the page. It never leaves its parent, so a section header gives way to the next section. `anchor_bottom()` holds it at the bottom, and `offset(x, y)` sets its distance from the edge. `sticky_x()` and `sticky_xy()` hold the first column and the corner of a table that scrolls sideways. Give it a background, since the content scrolls under it. The bar and the `Scroll` section of [`showcase`](showcase/src/main.rs) use `sticky_y()`, `sticky_x()`, `sticky_xy()` and `anchor_bottom()`.
- **Styles and units:** Chain methods on `Style::new()`, for example `Style::new().gap(8).pad(12).bg(0x1E1E_2EFF)`. `pad_top`, `pad_right`, `pad_bottom` and `pad_left` set one side. `ui.label(text)` writes a text in `theme.text`, and `ui.style_text_muted()` gives the style of a caption. Sizes are integer logical pixels, which the client draws at the display scale. A pixel canvas takes its size in device pixels from `dev_inner_w` and `dev_inner_h` of `frame.find_watch`, as in [Heap-allocated pixel canvas](#heap-allocated-pixel-canvas). `Style` colors are straight-alpha `0xRRGGBBAA`.
- **Responsive layout:** A page adapts at three levels, and [`responsive`](responsive/src/main.rs) uses all three. At level 1, the layout modes of `Style` reflow the content without guest code. These are `expand_w`, `grow_w`, `w_permille`, `min_w`/`max_w`, `wrap`, `wrap_columns`, `row_or_col`, `masonry` and `optional`. `wrap_columns` gives every card of a grid the width of one column, its last line included. `grow_w(2)` takes two parts of the free width of a row, and `expand_w` takes one. A row too narrow for its children hides every `optional()` element together before it shrinks one, as the labels of the adaptive toolbar of [`showcase`](showcase/src/main.rs) do. At level 2, fluid lengths scale paddings, gaps, text and sizes with the width of a container, also without guest code. At level 3, for another tree at some sizes, compare `ui.viewport_w()` or `ui.viewport_h()` with a size in logical pixels. `ui.viewport_w().below(600)` is true below 600 pixels, and `at_least(600)` from 600 up. A resize runs `render` only when the viewport crosses a size your last frame compared it with. Compare in every frame, since a result kept in your app state does not record a size. A sidebar of fixed width fits from `at_least(sidebar_w + content_min_w)` when both are sizes your app knows. `every_px()` returns the size itself and runs `render` on every pixel of a drag.
- **Fluid lengths:** `cq_track(floor, ceil)` makes a container a track whose progress runs from 0 to 1 as its inner width grows from `floor` to `ceil`. `cq_pad`, `cq_gap`, `cq_font_size`, `cq_radius`, `cq_shadow`, `cq_w` and `cq_h` each take the value of a length at the floor and its value at the ceil. `Style::new().cq_pad(12, 24)` gives a padding of 12 at the floor and 24 at the ceil. `cq_pad_xy([12, 24], [8, 16])` takes one such pair for the left and right sides and one for the top and bottom. An element follows the nearest track above it, and `cq_of(name)` picks the nearest track named with `cq_name(name)`. An element with no track above it stays as written. A track needs `expand_w`, a width or a share, since a track with no width keeps the width of its content. The `Fluid` section of [`showcase`](showcase/src/main.rs) uses all of them.
- **Borders on some sides:** `border_bottom(theme.border, 1)` draws the border on the bottom side only. `border_top`, `border_right` and `border_left` add their sides, and all sides share one color and one width.
- **Cursors and drag handles:** `cursor(Cursor::ColResize)` sets the pointer cursor over an element and its children, and the nearest hint above the pointer wins. The hint of a parent never reaches a disabled control. `draggable()` turns an element with an ID into a drag handle. A left press on it starts no text selection and keeps its cursor until the release. Each pointer move, release, and cancel of the drag runs `render`. `ui.resize_edge_x(id)`, `ui.resize_edge_y` and `ui.resize_corner` write ready handles with a grip icon. The grip takes the primary color while the button holds it. Their `style_*` forms take another icon or child. [`fluid`](fluid/src/main.rs) uses all of them.
- **Action states, sliders and colors:** `ui.button_state(id, label, variant, state)` draws a `ButtonState::Busy` button with three dots and a `Success` button with a check. Both keep the size of the ready button and do not take a press. `ui.slider(SLIDER, permille)` draws a slider with its thumb at `permille` thousandths. `frame.update_slider(SLIDER, &mut app.permille, &mut app.dragged_slider)` moves the value with a drag and with the keys. `dragged_slider` is one `u64` for all the sliders of a page. `slider_permille_from_pointer` and `slider_permille_from_key` serve a slider you draw yourself. `ui.radio`, `ui.disclosure` and `ui.link` complete the controls, and a disabled control shows the not-allowed cursor. `rgb`, `hex("#A6E3A1")` and `oklch!(0.7, 0.15, 250.0)` give colors at build time, so the guest does not run floating-point code. The `Controls` section of [`showcase`](showcase/src/main.rs) uses all of them.
- **Long text:** `Style::new().ellipsis()` ends a line wider than its box with `…`. With `.wrap()` and `.max_h(px)` the text keeps to the lines that fit, and the last ends with `…`. `tooltip_when_cut()` does the same and shows the whole text over it while `…` hides a part. The title of the Text card of [`showcase`](showcase/src/main.rs) uses it.
- **Tooltips:** `ui.tooltip("Save the file")` after a widget shows the text below it once the pointer rests on it. The keyboard focus shows it too, and your app runs no `render` for it. A tooltip written first inside a container belongs to the container.
- **Menus and popovers:** `ui.dropdown(MENU_LIST, |ui| ui.menu_item(COPY, "Copy"))` right after a button opens a menu below it, above the rest of the page. A press outside it or Esc closes it, and `frame.dismissed(MENU_LIST)` returns true in that frame. A press on the button closes it, so opening on `frame.clicked_id() == BUTTON` toggles it. The arrow keys move between its items. Close it on the click of an item, and the keyboard focus goes back to the button. `ui.popover` holds any content and `ui.select` lists choices. `ui.context_menu(id, x, y, ..)`, written at the level of the root, opens at the point of a right press. The `Popups` card of [`showcase`](showcase/src/main.rs) uses all four. `ui.modal` lies above the page in the same way, and Esc sends `frame.dismissed` for its backdrop.
- **Password fields:** `ui.text_input(ui.style_text_field(id).password(), buffer, placeholder)` draws one `•` for each character. A copy, a cut and the IME never get the text, and the caret moves over it as one word. A show button writes the style without `password`, as the fields card of [`showcase`](showcase/src/main.rs) does.
- **Undo:** `Ctrl+Z` undoes and `Ctrl+Y` redoes in every text field, and both reach your buffer as edits.
- **Sizes of the view:** `Style::new().h_view_permille(700)` makes a box seven tenths as tall as the view, as `70vh` does in CSS. `min_h` and `max_h` bound it, and a resize changes it without a call to `render`. `w_view_permille` does the same for the width. The viewer of the Gallery in [`showcase`](showcase/src/main.rs) uses it.
- **IDs and interaction:** Elements receive clicks, focus, and hover only when given an ID via `id("save")` or `item_id("row", i)` (pass `DISABLED_ID` to disable a control, or `0` to let pointer events pass through to the parent). Read clicks, submissions, and focus at the top of `render` via `frame.clicked_id()`, `frame.submitted_id()`, and `frame.focused_id()`. Keyboard `Tab` navigation and `Enter`/`Space` activation work automatically across interactive controls. A press on a control gives it the keyboard focus without a ring, so the arrows then move a radio or a slider. Inside a `ui.style_choice_group()` or `Style::radio_group()` container, `Tab` stops once on the selected choice and arrow keys wrap focus and activate each choice as `clicked_id()`. When a slider has keyboard focus, arrows, `Home`, `End`, `PageUp`, and `PageDown` are forwarded directly to `frame.events()` without scrolling the page.

### Timers, raw input, and titles

- **Animations:** Call `ui.request_redraw()` each frame while animating, and drive motion from `frame.timestamp_us()`.
- **Scheduled wakes:** Call `ui.request_redraw_at(ts)` for a one-shot frame while the tab is visible, or `ui.request_wake_at(ts)` to keep ticking even while the tab is hidden (check `frame.is_hidden()` to skip building UI while hidden, as in [`clock`](clock/src/main.rs)).
- **Game / canvas input:** Call `ui.request_capture()` to lock and capture keyboard and mouse input on a click in the pane, or on Enter while no control or field of the pane has the focus, then read events via `frame.events()` and check held keys with `frame.is_scancode_down(key::W)`.
- **Dynamic titles:** Call `ui.title("Inbox (3)")` (or `ui.title_copy(&buf)`) to change the tab and window title for the current frame, overriding the default title set in `nak_main!`.

### Typography and fonts

`Style::font_size(px)` accepts sizes from `1` to `1023` pixels (0 defaults to 14 px) and supports `bold`, `italic`, `mono`, `underline`, and `strikethrough`. The client ships with embedded **Inter 4.1** and **Cascadia Mono** covering Latin, Greek, and built-in `icon::*` glyphs, and automatically falls back to OS system fonts (DirectWrite on Windows, fontconfig on Linux) for other scripts and symbols.

## Common Patterns

### First-frame initialization

Keep large `App` structs all zeros in `nak_main!` so they stay in `.bss` (0 bytes in the `.nak` image on disk), and run one-time defaults or heap allocations when `frame.is_first_frame()` is `true`. Marking the helper `#[cold]` and `#[inline(never)]` keeps one-time setup code out of the hot `render` path:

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
        .hover(Paint::new().bg(ui.theme.surface_hover)),
);
for i in 0..count {
    ui.container(row.id(item_id("row", i)), |ui| { /* ... */ });
}
```

To group parent and child styles together without collisions (the Rust equivalent of scoped component styles), wrap them in a helper function such as `fn write_card(ui: &mut Ui, title: &str, body: impl FnOnce(&mut Ui))`. Any child with `id == 0` (the default) inherits hover and active state from its nearest ancestor with an ID, enabling group hover effects.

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

Avoid storing a large fixed array like `pixels: [[u8; 4]; WIDTH * HEIGHT]` directly inside `App`: it locks the buffer to a compile-time size, bloats static memory, and embeds the entire array into your `.nak` binary on disk if any field in `App` is non-zero. Instead, store an 8-byte slice reference (`&'static mut [[u8; 4]]`) in `App` and allocate the backing buffer once on the persistent heap (default 1 MB, configurable with `heap_size`):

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

To size a canvas dynamically to its laid-out box (as in [`showcase`](showcase/src/main.rs)), attach `Style::watch_size_and_visibility()` and read its dimensions with `frame.find_watch`. The box is in logical pixels, and `dev_inner_w` and `dev_inner_h` are device pixels. The buffer of `WIDTH` by `HEIGHT` pixels has room for the box at the largest display scale the app supports. A canvas adds `fit_fill()` and `pixelated()`, so its buffer covers the whole box with sharp pixels:

```rust
let [w, h] = frame
    .find_watch(CANVAS)
    .map_or([1, 1], |entry| [entry.dev_inner_w.clamp(1, WIDTH as u16), entry.dev_inner_h.clamp(1, HEIGHT as u16)]);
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

- **Do not pass stack `&str` slices to `ui.text` or `ui.title`:** Both record the slice's memory address for the client to read after `render` returns. String literals and `static`s work directly, and numbers (`u8` to `u32`, `i8` to `i32`), `char`, `format_args!`, and tuples like `("clicks: ", count)` are copied into the frame automatically. `&buffer` of a `TextBuffer` works like a `&str`. For temporary stack strings or a buffer you reuse multiple times in one frame, use `ui.text_copy` or `ui.title_copy`.

### IDs and watches

- **Keep IDs unique:** Two elements with the same ID share clicks and hover, so use `item_id("row", i)` in loops. Every `text_field` / `text_area` and every watched element must have a unique ID that is neither `0` nor `DISABLED_ID` (violating this rejects the frame).
- **Watch limits:** Up to `max_watch_entries(frame_arena_size)` watched elements per frame, which is `frame_arena_size / 512`. That is 32 on the smallest arena of 16 KB and 32,768 on an arena of 16 MB. Watch boxes are reported starting on the frame after an element is first watched.

### Binary size, memory, and CPU budgets

During development, press `F12` to open DevTools and inspect your app's live Frame Arena usage (including overflow warnings), heap usage, and per-frame instruction count against the budget.

- **Zero-initialize large `App` structs:** Even one non-zero field in `App`'s initializer embeds the entire `App` struct into your `.nak` binary on disk. If `App` holds large arrays or `TextBuffer`s, initialize it to all zeros and set default values inside `if frame.is_first_frame()` (see [`form`](form/src/main.rs)).
- **Region defaults:** Frame Arena defaults to **1 MB** (max 16 MB), heap to **1 MB** (max 64 MB), and stack to **256 KB** (max 4 MB). Elements written past the end of the Frame Arena are dropped silently (check `ui.has_overflowed()` to break early out of large loops).
- **Instruction budget:** First frame gets **160,000,000** instructions, subsequent frames get **35,000,000**. Exceeding the budget, panicking, or breaking a frame rule stops the app cleanly and displays an error banner in its pane.

### Images, pixel buffers, and math

- **Image lifetimes and limits:** Buffers passed to `ui.pixels` and `ui.image_bytes` must outlive `render` (`static` / `const`, `App`, or heap, never stack slices). Per pane, raw `ui.pixels` data and non-`const` `ui.image_bytes` buffers are each capped at **16 MB** per frame (exceeding this fails the frame), with up to **4,096** distinct images on screen at once.
- **Image style modifiers:** `fit_contain()` (default), `fit_cover()`, `fit_fill()`, `fit_scale_down()`, `fit_none()`, `pixelated()`, and `opacity(u8)` apply only to `ui.pixels` and `ui.image_bytes` (using them on any other element fails the frame). Setting only `w` or `h` preserves the image's aspect ratio.
- **Premultiplied pixels:** Unlike `Style` colors (straight alpha), `ui.pixels` expects premultiplied `[R, G, B, A]` pixels (`[u8; 4]`). Convert straight colors with `to_pixel()`.
- **No hardware FPU:** `rv32im` runs `f32` and `f64` in software (roughly 45 to 95 instructions per `f32` op, and ~1,350 instructions for `libm::sinf`), so prefer integer arithmetic in hot loops.
