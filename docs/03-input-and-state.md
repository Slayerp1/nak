# 3. Input, Timers, and State

Because NAK runs `render()` only on demand, the Host handles pointer hover visuals, tooltips, text editing, focus traversal, and scrolling natively. Your guest runs only when state actually changes or when you opt into a wake source.

## IDs, Pointer Targets, and Host-Side Hover

Assign stable `u64` IDs with `id("save")`, `item_id("row", i)`, or `child_id(parent, part)`:

- Assigning an ID alone does not capture pointer events. Add `Style::takes_pointer()` on custom clickable boxes, hover cards, or opaque bars (built-in widgets set it automatically). Pass `DISABLED_ID` to render a control disabled. `ui.label_for(ID, "Name")` emits the label of that control, as `<label for>` does, and a press on it acts on the control.
- Keep IDs unique across controls, text fields, scroll containers, and watched elements. Two pointer targets with the same ID share clicks, pressed state, and `is_hovered` (declared hover paint still applies only to the element under the pointer), while duplicate text-field, scroll, or watch IDs reject the frame.
- **Host-side hover and pressed styles:** attach `Style::hover(Paint::new()...)` and `Style::active(Paint::new()...)` so the Host updates hover and active visuals without waking `render()`. A child without `takes_pointer()` follows its nearest pointer-target ancestor for group hover.
- **Guest hover queries:** call `ui.is_hovered(ID)` only when hover must change the element tree itself. Calling it tells the Host to wake `render()` whenever the hovered pointer target changes.

## Controls, Focus, and `TextBuffer`

Read discrete input at the top of `render()` before emitting widgets:

```rust
if let Some(i) = item_index(frame.clicked_id(), "row") {
    app.selected = i;
}
if frame.submitted_id() == NAME || frame.clicked_id() == SUBMIT {
    submit(app);
}
```

- **Keyboard navigation:** `Tab`, `Enter`, and `Space` move across and activate interactive controls automatically. Inside `ui.style_choice_group()` or `Style::radio_group()`, `Tab` stops once on the selected item and arrow keys cycle choices.
- **Text fields and areas:** store `TextBuffer<N>` in `App` and pass `&mut app.name` to `ui.text_field` or `ui.text_area` (for password masking or custom styles, use `ui.text_input(ui.style_text_field(ID).password(), &mut buf, "...")`, with built-in `Ctrl+Z`/`Ctrl+Y` undo). The Host sends text splices during typing (delivered before an `Enter` submission), and the SDK applies them when the field is emitted or when you call `frame.sync_text(ID, &mut app.filter)` at the top of `render()` before reading the buffer (such as live filtering).
- **Select on focus:** `ui.style_text_field(ID).selects_on_focus()` selects the whole text of a field on the press that focuses it, so typing replaces a short value such as a hex color. The next press places the caret. The hex field of `ui.color_picker` enables it.
- **Field states:** `ui.text_field(ID, &mut app.name, "Name").read_only()` takes the focus, the selection and the copy, and keeps its text through typing and paste. `.invalid(is_wrong)` on a field or a `ui.select` sets `A11Y_INVALID` and paints its border in `palette.danger`. A field with `DISABLED_ID` shows its text faded and takes no focus, and a frame may hold any number of them. A press on the label of a field gives the field the focus with its text selected, as `Tab` does.
- **Sliders:** `ui.slider(ID, &mut app.value)` and `ui.slider_steps(ID, &mut app.step, &STEPS)` let the Host own presses, drags, and focused arrow/page/Home/End keys, writing the new value into your variable before drawing. Call `frame.find_changed_value(ID)` at the top of `render()` when you need the value before emitting (and check `frame.pressed_id() != ID` when applying a value only on release).
- **Color pickers:** `ui.color_picker(ID, &mut app.color)` (with optional `.alpha()`) renders a saturation-value square, hue strip, optional alpha strip, swatch, and hex field, reserving ids `ID` through `ID + 3` (`PickedColor` holds the `0xRRGGBBAA` color and hex buffer). The Host drives presses, drags, and focused keys, and preserves hue/saturation memory on gray and black.
- **Tooltips and top-layer popups:** call `ui.tooltip("Save")` right after a widget (or first inside a container) for Host-managed hover/focus tooltips, and `tooltip_when_cut()` (which already enables `ellipsis()`) for truncated text. `ui.popover`, `ui.dropdown`, `ui.select`, `ui.context_menu`, and `ui.modal` render in the top layer with automatic clamping and dismissal via outside click or `Esc` (`frame.is_dismissed(ID)`, where pressing a `ui.modal` backdrop counts as an outside click). `frame.update_select(ID, LABELS.len(), &mut app.choice, &mut app.is_open)` opens and closes a `ui.select` and updates the selection.
- **Right clicks and context menus:** `.takes_right_click()` declares an element as the target of a right press, the `Menu` key and `Shift+F10` on it or inside it. `frame.right_clicked_id()` and `frame.right_pressed_id()` read the right button as `clicked_id()` and `pressed_id()` read the left one. While `frame.is_context_menu_open(ID)` returns `true`, `ui.context_menu(MENU, |ui| ...)` writes the menu, and the Host places it at the press point (or at the focused element for `Menu` and `Shift+F10`) and closes it automatically. A text field inside a declared element keeps the editing menu of nak. A right press anywhere else opens the menu of nak at once, with `Copy` for selected text, the editing items in a field, the link items on a link, and `Back`, `Forward`, `Reload` and `Select all`. With `Shift` held, a right press opens the menu of nak on a declared element too and closes the open menu of the app.

```rust
ui.row(row_style.id(ROW).takes_right_click(), |ui| { ... });
if frame.is_context_menu_open(ROW) {
    ui.context_menu(ROW_MENU, |ui| {
        ui.menu_item(RENAME, "Rename");
    });
}
```

## Drag Handles

Add `Style::draggable()` (or use `ui.resize_edge_x`, `ui.resize_edge_y`, `ui.resize_corner`) to capture pointer moves, releases, and cancels without triggering text selection. Drain `frame.events()` for `event.pointer()` and read `pointer.x()`, `pointer.y()` and `pointer.action` (`POINTER_ACTION_DOWN`, `POINTER_ACTION_MOVE`, `POINTER_ACTION_UP`, `POINTER_ACTION_CANCEL`), as shown in [`guests/fluid`](../guests/fluid/src/main.rs).

## Animations and Scheduled Wakes

- **Display-rate animation:** call `ui.request_redraw()` each frame while running and step from `frame.timestamp_us()`, clamping large deltas so paused or backgrounded tabs stay smooth. Use `Style::offset(dx, dy)` or `offset_permille(dx, dy)` to move a subtree without re-laying out siblings.
- **One-shot visible timer:** compute a target microsecond timestamp and call `ui.request_redraw_at(ts)` so the app sleeps until that moment (and skips waking while the tab is hidden).
- **Background timer:** call `ui.request_wake_at(ts)` to wake even when the tab is hidden (for example, updating the tab title with `ui.title(...)`). Check `if frame.is_hidden() { return; }` after updating state and title to skip building UI elements while hidden.
- **Reduced motion:** check `frame.uses_reduced_motion()` to skip or shorten animations when the OS asks for less motion.

## Raw Input Capture

Games and interactive canvases call `ui.request_capture()` so clicking the pane (or pressing `Enter` when no control is focused) locks and forwards raw keyboard, mouse motion, wheel, and text events to the guest. Holding `Esc` releases capture back to the Host. Read held keys with `frame.is_scancode_down(key::W)` and drain motion, wheel, and committed text from `frame.events()`.

## Layout and Scroll Watches

Attach `Style::watch_size_and_visibility()` or `Style::watch_scroll()` to an element with a unique ID when the guest must react to laid-out device pixel sizes, visibility, or scroll offsets (for example, sizing a pixel canvas to its box or loading the next page of an infinite list). Read the result on subsequent frames via `frame.find_watch(ID)`. Watch entries are capped at `frame_arena_size / 512` per frame (128 on a 64 KiB arena, up to 32,768 on a 16 MiB arena), and exceeding the limit rejects the frame (`InvalidWatch`).

## Colors, Palettes, and Dark Mode

The theme picked in `about:settings` colors `nak` (its tabs, bars, built-in pages, and DevTools), while apps keep the colors they emit. **Theme for apps** below it overrides that: choosing `Same as nak` or a card under `Another theme` recolors every app to match that theme.

`nak` translates the colors of each finished frame, so apps need no code changes. An app that calls [`frame.user_palette()`](#using-the-app-theme-with-user_palette) paints with the theme's exact colors, and `nak` draws the frame as written. In a translated app, text preserves its original contrast up to 4.5:1. Strong fills such as a red button keep their hue, while pictures, `ui.pixels`, and captions over pictures remain unchanged. `frame.uses_dark_mode()` follows the app theme while enabled. Right-clicking an app offers **Keep the colors of this app**, and `about:settings` lists excluded apps.

`about:themes` (opened from Appearance in `about:settings`) previews custom colors live on a sample pane or across the whole window until `Esc`, and switches between editing a full `nak` theme and a 17-color app palette. `Save` writes the colors to `<data folder>/themes/<id>.theme`, which gets a card under Appearance, and `Copy` puts either the theme file text or, in palette mode, a Rust `const` `Palette` on the clipboard.

### One Palette for the App

Every frame starts with `ui.palette` set to `&Palette::GRAY` in dark mode (a dark gray palette with white buttons and blue links) and to `&Palette::LIGHT` in light mode. Dark mode is `frame.uses_dark_mode()`, which follows the theme picked in `about:settings`, or **Theme for apps** when enabled. Assign another `&'static Palette` at the top of `render()` to recolor every widget emitted after it.

Built-in constants on `Palette` are `GRAY`, `GRAY_STEEL`, `GRAY_TEAL`, `GRAY_AMBER`, `SLATE`, `MOCHA`, `EMBER`, and `LIGHT`. Struct update syntax builds a custom variation in a `const`:

```rust
use nak_sdk::{Frame, Palette, Ui, hex};

const BRAND: Palette = Palette {
    accent: hex("#E0A458"),
    accent_hover: hex("#EDB872"),
    ..Palette::GRAY
};

fn render(_frame: &Frame, ui: &mut Ui) {
    ui.palette = &BRAND;
    // Emit the rest of the page with BRAND.
}
```

### A Toggle Between Two Palettes

Store a `bool` in `App`, flip it on click, and set `ui.palette` before emitting widgets:

```rust
use nak_sdk::{Frame, Palette, Ui, id};

const DARK: u64 = id("dark");

struct App {
    is_dark: bool,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    if frame.clicked_id() == DARK {
        app.is_dark = !app.is_dark;
    }
    ui.palette = if app.is_dark { &Palette::SLATE } else { &Palette::LIGHT };
    ui.toggle(DARK, "Dark mode", app.is_dark);
}
```

### Following the Person With `uses_dark_mode()`

`frame.uses_dark_mode()` returns the dark preference reported by `nak` without looping over `EVENT_ENVIRONMENT`. That flag follows the theme the app renders in: the `nak` theme by default, or **Theme for apps** when enabled in `about:settings`.

An app with its own toggle can initialize from the preference on the first frame and let the toggle take over after that:

```rust
fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    if frame.is_first_frame() {
        app.is_dark = frame.uses_dark_mode();
    }
    if frame.clicked_id() == DARK {
        app.is_dark = !app.is_dark;
    }
    ui.palette = if app.is_dark { &Palette::SLATE } else { &Palette::LIGHT };
    ui.toggle(DARK, "Dark mode", app.is_dark);
}
```

An app without a toggle can read `frame.uses_dark_mode()` on every frame so it updates whenever the theme changes:

```rust
fn render(frame: &Frame, ui: &mut Ui) {
    ui.palette = if frame.uses_dark_mode() { &Palette::SLATE } else { &Palette::LIGHT };
    // Emit the rest of the page.
}
```

### Using the App Theme With `user_palette()`

`frame.user_palette()` returns the 17 colors of the theme picked under **Theme for apps**. It returns `None` while **Theme for apps** is off, or when the user chooses to keep an app's colors:

```rust
fn render(frame: &Frame, ui: &mut Ui) {
    if let Some(palette) = frame.user_palette() {
        ui.palette = palette;
    }
    // Emit the rest of the page with ui.palette.
}
```

- `nak` draws a frame that calls `user_palette()` as written and translates every other frame. Call it from the app's `render` function, because a library calling it disables translation for the entire app.
- After calling `user_palette()`, fixed colors such as `#333333` can lose contrast on the chosen theme. Pass them through `readable_on` or `readable_text_on`, described below.
- The colors behind a returned reference stay the same when the user picks a different theme, and the next frame returns a new reference. The first 16 distinct themes live in static storage and use no App Heap space, while each later one takes 72 bytes of the App Heap. When the heap is full, the call returns `None` and `nak` translates the frame.

### Colors Outside the Palette

Three methods on `Palette` produce colors that stay legible on both dark and light palettes:

- `toward_text(color, percent)` mixes `percent` (clamped to `100`) of `text` into `color`, returning an opaque color. Use it for subtle steps such as a nested box inside a card.
- `readable_on(color, fill)` keeps `color` unchanged if its contrast against `fill` is at least 3:1, and otherwise blends it toward `text` just far enough to reach 3:1. Use it for lines, dots, icons, and chart series.
- `readable_text_on(color, fill)` works the same way with a 4.5:1 minimum for small text.

```rust
use nak_sdk::{Style, Ui, hex};

const YELLOW: u32 = hex("#FACC15");

fn write_legend(ui: &mut Ui) {
    let palette = ui.palette;
    let row = palette.toward_text(palette.card, 10);
    ui.container(Style::new().row().center_cross().gap(8).pad(8).bg(row), |ui| {
        ui.element(Style::new().w(12).h(12).radius(6).bg(palette.readable_on(YELLOW, row)));
        ui.text(Style::new().text_color(palette.readable_text_on(YELLOW, row)), "Requests");
    });
}
```

Contrast checks ignore alpha bytes, and blended results are opaque.

### High Contrast

`frame.uses_high_contrast()` returns the OS high-contrast setting. Check it before `uses_dark_mode()` so a high-contrast choice wins over the ordinary dark or light palette. An app that supports `user_palette()` should call it under high contrast as well and discard the result, because `nak` translates any frame that omits the call:

```rust
use nak_sdk::{Frame, Palette, hex};

const DARK_HC: Palette = Palette {
    bg: hex("#0A0C10"),
    text: hex("#FFFFFF"),
    ..Palette::SLATE
};
const LIGHT_HC: Palette = Palette {
    text: hex("#0E1116"),
    border: hex("#20252C"),
    ..Palette::LIGHT
};

fn pick_palette(frame: &Frame) -> &'static Palette {
    let user_palette = frame.user_palette();
    match (frame.uses_high_contrast(), frame.uses_dark_mode()) {
        (true, true) => &DARK_HC,
        (true, false) => &LIGHT_HC,
        (false, true) => user_palette.unwrap_or(&Palette::SLATE),
        (false, false) => user_palette.unwrap_or(&Palette::LIGHT),
    }
}
```

## Accessibility

Screen readers do not work yet. Native OS accessibility through AccessKit is on the [roadmap](../ROADMAP.md).

What works today:

- **Keyboard and zoom:** The Host handles focus and activation of controls (see [Controls, Focus, and `TextBuffer`](#controls-focus-and-textbuffer)). Users can zoom each pane, and set a default zoom from 50% to 200% in `about:settings`.
- **System preferences:** `frame.uses_dark_mode()`, `frame.uses_high_contrast()`, and `frame.uses_reduced_motion()` read `FrameContext::env_flags` directly on every frame (see [Colors, Palettes, and Dark Mode](#colors-palettes-and-dark-mode)). `EVENT_ENVIRONMENT` continues to report changes together with locale and UTC offset.

To prepare an app for screen readers, use the built-in widgets such as `ui.button`, `ui.link_to`, `ui.checkbox`, `ui.select`, and `ui.modal`. They write the semantic role and state of each control. A plain box with only `Style::takes_pointer()` has no role, and `Tab` skips it.

For page structure:

- `ui.heading(style, 2, "Install")` marks text as a heading (levels 1 to 6), and `ui.paragraph(style.heading(2), ...)` marks a heading that contains inline links or code. The level does not change the font, so `style` still controls size and weight. Adding an `id` makes the heading a target for `#fragment` links.
- `Style::role` takes a `Role` for tables, rows, lists, list items, quotes, and code. Interactive controls such as links and buttons keep their own role if `heading` or `role` is also applied, so clicks and `Tab` focus keep working. For a linked heading, place the link inside `ui.paragraph(style.heading(2), ...)`.
- `Style::expanded(is_open)` marks a custom disclosure control that toggles another part of the page. `ui.select` and `ui.disclosure` set it automatically.
- `Style::selected(is_selected)` marks the active item of a custom group, such as the link to the current page in a menu. `ui.select` sets it automatically.
- The last argument of every image call describes the image (`alt`), with `""` marking a decorative image.

---

**Companion examples:** [`guests/form`](../guests/form/src/main.rs), [`guests/animation`](../guests/animation/src/main.rs), [`guests/clock`](../guests/clock/src/main.rs), [`guests/keys`](../guests/keys/src/main.rs) · **Next:** [4. Networking, Keys, and `nakd`](04-networking-and-nakd.md)
