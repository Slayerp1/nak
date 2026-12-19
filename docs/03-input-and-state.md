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
- **Field states:** `ui.text_field(ID, &mut app.name, "Name").read_only()` takes the focus, the selection and the copy, and keeps its text through typing and paste. `.invalid(is_wrong)` on a field or a `ui.select` sets `A11Y_INVALID` and paints its border in `palette.danger`. A field with `DISABLED_ID` shows its text faded and takes no focus, and a frame may hold any number of them. A press on the label of a field gives the field the focus with its text selected, as `Tab` does.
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

## Raw Input Capture

Games and interactive canvases call `ui.request_capture()` so clicking the pane (or pressing `Enter` when no control is focused) locks and forwards raw keyboard, mouse motion, wheel, and text events to the guest. Holding `Esc` releases capture back to the Host. Read held keys with `frame.is_scancode_down(key::W)` and drain motion, wheel, and committed text from `frame.events()`.

## Layout and Scroll Watches

Attach `Style::watch_size_and_visibility()` or `Style::watch_scroll()` to an element with a unique ID when the guest must react to laid-out device pixel sizes, visibility, or scroll offsets (for example, sizing a pixel canvas to its box or loading the next page of an infinite list). Read the result on subsequent frames via `frame.find_watch(ID)`. Watch entries are capped at `frame_arena_size / 512` per frame (128 on a 64 KiB arena, up to 32,768 on a 16 MiB arena), and exceeding the limit rejects the frame (`InvalidWatch`).

## Accessibility

Screen readers do not work yet. Native OS accessibility through AccessKit is on the [roadmap](../ROADMAP.md).

What works today:

- **Keyboard and zoom:** The Host handles focus and activation of controls (see [Controls, Focus, and `TextBuffer`](#controls-focus-and-textbuffer)). Users can zoom each pane, and set a default zoom from 50% to 200% in `about:settings`.
- **System preferences:** `EVENT_ENVIRONMENT` reports `ENV_HIGH_CONTRAST`, `ENV_REDUCED_MOTION`, and `ENV_DARK`, so an app can adapt its contrast, animations, and palette.

To prepare an app for screen readers, use the built-in widgets such as `ui.button`, `ui.link_to`, `ui.checkbox`, `ui.select`, and `ui.modal`. They write the semantic role and state of each control. A plain box with only `Style::takes_pointer()` has no role, and `Tab` skips it.

For page structure:

- `ui.heading(style, 2, "Install")` marks text as a heading (levels 1 to 6), and `ui.paragraph(style.heading(2), ...)` marks a heading that contains inline links or code. The level does not change the font, so `style` still controls size and weight. Adding an `id` makes the heading a target for `#fragment` links.
- `Style::role` takes a `Role` for tables, rows, lists, list items, quotes, and code. Interactive controls such as links and buttons keep their own role if `heading` or `role` is also applied, so clicks and `Tab` focus keep working. For a linked heading, place the link inside `ui.paragraph(style.heading(2), ...)`.
- `Style::expanded(is_open)` marks a custom disclosure control that toggles another part of the page. `ui.select` and `ui.disclosure` set it automatically.
- `Style::selected(is_selected)` marks the active item of a custom group, such as the link to the current page in a menu. `ui.select` sets it automatically.
- The last argument of every image call describes the image (`alt`), with `""` marking a decorative image.

---

**Companion examples:** [`guests/form`](../guests/form/src/main.rs), [`guests/animation`](../guests/animation/src/main.rs), [`guests/clock`](../guests/clock/src/main.rs), [`guests/keys`](../guests/keys/src/main.rs) · **Next:** [4. Networking, Keys, and `nakd`](04-networking-and-nakd.md)
