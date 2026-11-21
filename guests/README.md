# Writing a guest

A guest is a `.nak` app that `nak` runs in its sandbox. It is a `#![no_std]` Rust binary for `riscv32im-unknown-none-elf`, signed with an Ed25519 key. It draws its page with `nak-sdk`, which re-exports the builder of `nak-ui` and the input types of `nak-abi`.

The API reference is the rustdoc of the three crates. Build it, then open `target/doc/nak_sdk/index.html`.

```bash
cargo doc --no-deps -p nak-sdk -p nak-ui -p nak-abi
```

## Examples

Each example is one short file, written to be read from top to bottom.

- [`hello`](hello/src/main.rs) is the smallest guest.
- [`counter`](counter/src/main.rs) keeps a number in its `App` and changes it at the top of `render`.
- [`form`](form/src/main.rs) has two text inputs, a choice group, a checkbox, a toggle and a submit button.
- [`animation`](animation/src/main.rs) moves a dot with `ui.request_redraw()` and `frame.timestamp_us`.
- [`clock`](clock/src/main.rs) puts the time in its title with `ui.request_wake_at`, once a second while its tab is hidden.
- [`showcase`](showcase/src/main.rs) uses every component.

Every command below runs from the repository root, on Windows and on Linux.

## 1. Set up

Install the target once.

```bash
rustup target add riscv32im-unknown-none-elf
```

## 2. Create the crate

Copy `guests/hello` to `guests/<name>` and set `name = "<name>"` in its `Cargo.toml`. Add `"<name>"` to `members` in [`guests/Cargo.toml`](Cargo.toml). The crate has one dependency.

```toml
[dependencies]
nak-sdk = { path = "../../nak-sdk" }
```

[`guests/.cargo/config.toml`](.cargo/config.toml) sets the target and the linker script `link.x` of `nak-sdk`. A guest outside `guests/` needs a copy of that file in its `.cargo/` folder.

`src/main.rs` starts with `#![no_std]` and `#![no_main]`. A guest with no state defines `fn render(ui: &mut Ui, frame: &FrameContext)` and ends with `nak_main!(render);`.

A guest with state keeps it in a struct. `nak_main!` holds one value of it for the whole run and passes it to `render`.

```rust
struct App {
    clicks: u32,
}

fn render(ui: &mut Ui, frame: &FrameContext, app: &mut App) {
    if ui.button(ADD, "Add", Variant::Primary).clicked {
        app.clicks += 1;
    }
}

nak_main!(render, state: App = App { clicks: 0 });
```

The sizes of the memory regions are optional last arguments of `nak_main!`.

```rust
nak_main!(render, state: App = App { clicks: 0 }, frame_arena_size = 4 * MB, heap_size = 8 * MB);
```

The title and the description of the app are optional last arguments too, 1 to 128 and 1 to 512 bytes of UTF-8. A control, BiDi, line separator or private use character fails the build. The tab and the window show the title, and the file name without `.nak` when the app has none.

```rust
nak_main!(render, state: App = App { clicks: 0 }, title = "Counter", description = "Counts the clicks of one button.");
```

## 3. How a frame works

- `nak` calls `render` for the first frame, on a press in the View and on a redraw request.
- It also calls it on a change in a text field, on a key or typed text, and on a hover change after `ui.is_hovered`.
- Resizes, wheel scrolling, and normal pointer moves do not run guest code, unless they change a box the guest watches. The Host lays the last frame out again.
- `ui.request_capture()` asks for the keys and the mouse. A guest that holds them also runs on each mouse move and wheel turn.
- `read_events(frame)` gives the keys, the text, the pointer and the wheel of the frame. `frame.is_scancode_down(HID_KEY_W)` is true while W is held.
- `render` writes the whole page every time. State lives in the `App` of `nak_main!`.
- `ui.container(style, |ui| ...)` writes an element. The elements of the closure become its children.
- The first element is the root. Only the root scrolls.
- A `Style` sets the layout and the look, as in `Style::new().row().gap(8).pad(12).bg(0x1E1E_2EFF)`.
- Sizes are device pixels. Colors are `0xRRGGBBAA`.
- An element takes presses only with an id made with `id("save")` or `item_id("row", i)`. Passing `DISABLED_ID` disables a button, icon button, choice, toggle or checkbox, while 0 leaves an element with its parent.
- A builder returns a `Response` with `clicked`, `focused`, `edited` and `submitted`.
- Tab moves the focus over the buttons, links, fields, checkboxes, switches and tabs. Enter or Space on a focused control clicks it.
- `clicked_item(frame.clicked_id, "row")` gives the `i` of the clicked `item_id("row", i)`, and `None` for any other click.
- `ui.request_redraw()` asks for the next frame, for an animation.
- `ui.request_redraw_at(frame.timestamp_us + 500_000)` asks for one frame half a second later.
- `ui.title("E1M1: Hangar")` names the View for this frame over the title of the manifest. The Host keeps the first 128 bytes.
- `Style::watch()` hands the guest the box of the element after each layout, read with `find_watch(frame, id)`. The Host runs `render` again when the size or the visibility of the box changes, and `Style::watch_scroll()` also when the scroll or the content changes. A watched root renders in the frame of a resize.

## 4. Common pitfalls

- **Invisible text.** `Style::new()` has a `text_color` of 0, and text with an alpha of 0 is not drawn. Set `text_color`, for example to `ui.theme.text`.
- **Text on the stack.** `ui.text` writes a `&str` as its address, and the Host reads it after `render` returns. A string literal or a `static` works. A `&str` into a local array stops the page with `TextSliceOutOfBounds`.
- **Copied text.** `ui.text_copy`, `format_args!`, a `char`, a `u32`, an `i32` and a tuple such as `("clicks ", clicks)` are copied into the frame. They take text from the stack.
- **One buffer, many lines.** A buffer passed to `ui.text` twice in one frame shows its last contents in both elements. `ui.text_copy` keeps the contents of the moment.
- **A click comes mid-frame.** `clicked` is true while `render` runs. Elements written before the check show the state from before the click. `showcase` changes its state at the top of `render`, from `frame.clicked_id`.
- **Enter comes mid-frame too.** `ui.respond(FIELD).submitted` at the top of `render` reads an Enter in the field `FIELD` before the field is written.
- **Shared ids.** Two elements with one id share clicks and hover. A loop uses `item_id`.
- **Watched ids.** A watched element has an id that no other watched element of the frame has, neither 0 nor `DISABLED_ID`, and a frame watches at most 32 elements. The first frame has no boxes, and an element watched for the first time gets its box one frame later.
- **A title on the stack.** `ui.title` writes a `&str` as its address, like `ui.text`. `ui.title_copy` takes a title from the stack.
- **Text inputs.** `ui.text_field(id, &mut app.name, "placeholder")` takes a `TextBuffer<N>` of the `App`. Its id is neither 0 nor `DISABLED_ID` and is unique among the fields of the frame. The Host refuses a frame that breaks this.
- **Reading a field early.** `ui.sync_text(id, &mut app.name)` puts the typing of the user into the buffer before the field is written. A `set` or `clear` in the same frame wins over the typing.
- **The viewport.** `frame.viewport_w` is the width when the frame was made, and a resize runs no `render`. Widths come from `expand_w`, `w_permille`, `wrap` and `masonry`.
- **Font sizes.** The Host has the sizes 12, 14, 16, 20 and 24 and draws the nearest one.
- **Characters.** The Host draws printable ASCII, Greek and the `ICON_*` characters. Any other character draws as an empty box.
- **A full Frame Arena.** Elements past the end of the Frame Arena are dropped with no error. It is 1 MB unless `frame_arena_size` sets more. `ui.has_overflowed()` reports the loss.
- **Instruction budget.** One `render` runs at most 35,000,000 instructions, and the first one 160,000,000. A guest past the budget stops with `OutOfFuel`.
- **Large arrays and buffers.** One field of `App` that is not zero puts the whole `App` into the `.nak` file. An `App` with a large buffer starts all zeros and sets its other values in the first frame.
- **Pictures.** `ui.pixels` takes premultiplied `0xRRGGBBAA` pixels. `Style` colors have straight alpha, and `premultiply` turns one into a pixel.
- **Charts and drawings.** `nak-ui` has no line, path or gradient. The guest draws a chart into pixels and shows them with `ui.pixels`.
- **Floats.** `riscv32im` has no FPU, so `f32` and `f64` run as integer code. An `f32` add costs about 60 instructions, a multiply 45 and a divide 95. `f64` costs about twice that.
- **Math functions.** `core` has no `sin` on stable Rust. The `libm` crate has it, and `libm::sinf` costs about 1,350 instructions.

A guest stops when it breaks a rule of the frame, panics or runs past its budget. Its View then shows a banner with the reason.

## 5. Patterns

A list of text fields in the `App`, as in `showcase`.

```rust
struct App {
    rows: [TextBuffer<64>; 32],
}

nak_main!(render, state: App = App { rows: [const { TextBuffer::new() }; 32] });
```

A canvas on the heap, made in the first frame. The heap is 1 MB unless `heap_size` sets more.

```rust
struct App {
    pixels: &'static mut [u32],
}

fn render(ui: &mut Ui, frame: &FrameContext, app: &mut App) {
    if app.pixels.is_empty() {
        app.pixels = heap_alloc_slice(WIDTH * HEIGHT, 0).unwrap_or_default();
    }
    ui.pixels(Style::new(), app.pixels, WIDTH as u16, HEIGHT as u16);
}

nak_main!(render, state: App = App { pixels: &mut [] });
```

A canvas painted at the size of its box, as in the Canvas section of `showcase`, with `app.pixels` holding `MAX_W * 64` pixels. The first frame paints one pixel, and the next one gets the box.

```rust
let [w, h] = find_watch(frame, CANVAS)
    .map_or([1, 1], |entry| [entry.dev_inner_w.clamp(1, MAX_W), entry.dev_inner_h.clamp(1, 64)]);
let canvas = Style::new().id(CANVAS).watch().expand_w().h(64).max_w(MAX_W);
ui.pixels(canvas, &app.pixels[..usize::from(w) * usize::from(h)], w, h);
```

A label that sits beside its controls and moves above them on a narrow page. The label column keeps at least 320 pixels, and the row breaks when the controls no longer fit beside it.

```rust
ui.container(Style::new().row().wrap().center_cross().expand_w().gap(16), |ui| {
    ui.container(Style::new().col().expand_w().min_w(320), |ui| {
        ui.text(Style::new().wrap().expand_w().font(16).text_color(theme.text), "Smooth scrolling");
    });
    ui.container(Style::new().row().gap(8), |ui| {
        ui.toggle(SMOOTH, "", smooth);
    });
});
```

A label centered on the height `y` of a chart. The box is `2 * H` tall and centers its text, so its middle falls on `y` for any font size.

```rust
const H: i32 = 20;
ui.container(Style::new().overlay().offset(0, y - H), |ui| {
    ui.container(Style::new().row().h(2 * H as u16).center_cross(), |ui| {
        ui.text(Style::new().font(14).text_color(theme.text_muted), "50 ms");
    });
});
```

## 6. Build

```bash
cd guests
cargo build --release -p hello
cd ..
```

The ELF is `guests/target/riscv32im-unknown-none-elf/release/hello`. Without `-p` every guest of the workspace is built.

## 7. Sign and pack

Make a signing key once. `keygen` refuses to overwrite a file. Keep the key secret.

```bash
cargo run --release -p nak-pack -- keygen guest.key
```

Pack the ELF into a `.nak`. The symbol table `dist/hello.sym` is written beside it. `--title` and `--description` replace the ones of `nak_main!`.

```bash
mkdir dist
cargo run --release -p nak-pack -- pack guests/target/riscv32im-unknown-none-elf/release/hello --key guest.key --out dist/hello.nak
```

## 8. Run

Open the file in a window.

```bash
cargo run --release -p nak-host -- dist/hello.nak
```

Or serve the folder with `nakd`. It loads every `.nak` in the folder at startup and prints each address.

```bash
cargo run --release -p nakd -- dist
```

```text
[nakd] Loaded hello.nak (1050 B) nak://127.0.0.1:9000/hello.nak#<64 hex digits of the public key>
[nakd] Loaded hello.sym (61 B)
[nakd] Listening on nak://127.0.0.1:9000 (1 image)
```

Open the app from a second terminal. Restart `nakd` after repacking.

```bash
cargo run --release -p nak-host -- nak://127.0.0.1:9000/hello
```

The part after `#` in the printed address is optional. With it, `nak` refuses an image signed by another key.

## 9. Headless screenshots

`--screenshot` loads the app, draws its first frame offscreen, writes a PNG and exits. The image contains only the guest page, without window chrome. `--size` sets the page size, 1280x800 by default.

```bash
cargo run --release -p nak-host -- --screenshot dist/hello.png --size 640x400 dist/hello.nak
```

It also takes a `nak://` address. On success it prints nothing and exits with 0. A guest that stops on its first frame makes it exit with 1 and print the reason.

```text
error: hang.nak: the guest stopped with OutOfFuel at pc 0x00010000, one render() ran past 160000000 instructions
```
