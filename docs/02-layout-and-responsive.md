# 2. Layout and Responsive UI

NAK runs a 5-pass integer layout solver on the Host. A window resize re-runs that native solver directly on your last frame without running guest code, unless your app queried a viewport threshold or attached a watch whose box changed.

## Boxes, Alignment, and Styles

- `ui.container(style, |ui| ...)` stacks children vertically, and `ui.row(style, |ui| ...)` lays them out horizontally. The first element emitted is the root (`ui.style_page()` gives a vertically scrolling root on `ui.palette.bg`).
- Every `Style` builder method except `Style::when` is `const fn` and `Style` is `Copy`, so reusable styles compose at compile time (`const CARD: Style = Style::new().pad(16).gap(8).radius(8);`).
- Lengths are integer logical pixels and colors are straight-alpha `0xRRGGBBAA` (`rgb`, `hex`, or `oklch!` at compile time).
- When a `Style` carries hover/active paints, bounds, or fluid lengths (`Style<Ext>`) inside a loop, call `let row = ui.bake(...);` once before the loop so each row skips rebuilding and looking up the deduplicated style extension record.

## Paragraphs

`ui.paragraph(style, |ui| ...)` flows its direct text children into one paragraph. `ui.text`, `ui.text_copy`, `ui.label`, `ui.link`, and `ui.link_to` flow as runs when emitted directly inside it.

```rust
ui.paragraph(Style::new().expand_w().gap(4), |ui| {
    ui.label("Run ");
    ui.text(Style::new().mono().bg(ui.palette.surface), "nak-pack new");
    ui.label(" and open ");
    ui.link_to(id("docs"), Style::new(), "the guide", "/docs");
    ui.label(".");
});
```

- Runs wrap across lines and continue inline on the same baseline. Line breaks occur at spaces and `\n`, and a run boundary does not force a break. Spaces at a break, and trailing spaces that do not fit at the end of a line, do not take up width.
- `center_main()` and `end_main()` align each line horizontally, and `gap` (overridden by `line_gap`) sets the vertical spacing between lines.
- A paragraph directly inside a `scroll_x()` box (such as a code block) keeps the width of its longest line and breaks only at `\n` so the box scrolls. Set `expand_w()`, `w()`, `w_permille()`, or `max_w()` to wrap it instead.
- `align_left()`, `align_center()` and `align_right()` place a paragraph's lines, an element's text, or a container's children horizontally. They override `center_main()` and other horizontal alignments regardless of call order, while leaving vertical alignment unchanged.
- A frame holds up to 1,048,576 inline fragments across its paragraphs. Emit longer text with `ui.text` and `wrap()`.
- Runs do not inherit font size, color, or decoration from enclosing paragraphs, so each text sets its own style.
- A nested `paragraph` groups runs under one shared style, such as a link containing bold words or code. Backgrounds and padding on runs and groups split cleanly across line breaks.
- A multi-line link is clickable on every line it spans, across its text and any inline children, with one focus ring per line. Its tooltip anchors to the hovered line, and menus anchor to its first visible line.
- Text selection, double-clicking, triple-clicking, and copying flow continuously across the runs and inline boxes of a paragraph.
- Any other child (an image, badge, button, or container) becomes an inline box aligned to the line baseline. A text with a size, size bound, offset, `ellipsis`, or scroll flag stays an inline box too, and a pill whose words stay on one line is a `ui.row` around its text. Inline images clamp to their parent's inner width.
- Pass 0 rejects `scroll_y`, `scroll_x`, `space_between`, and `ellipsis` on paragraphs and groups, and `optional`, `sticky_y`, `sticky_x`, and `expand_h` on inline children. It also rejects `offset` on a group, and inline group nesting deeper than 16 levels.

## Tables

`ui.table()` lines up the cells of its rows in columns.

```rust
let cell = Style::new().pad_xy(13, 6);
let row = Style::new().border_bottom(ui.palette.border, 1);
ui.container(Style::new().id(id("files")).expand_w().scroll_x(), |ui| {
    ui.table(Style::new().expand_w(), |ui| {
        ui.header_row(row, |ui| {
            ui.text(cell.bold().expand_w(), "Name");
            ui.button(SORT_SIZE, "Size", Variant::Ghost);
        });
        for file in files {
            ui.row(row, |ui| {
                ui.text(cell.wrap(), file.name);
                ui.text(cell.align_right(), file.size);
            });
        }
    });
});
```

- A column is as wide as its widest cell, and `expand_w()` on any cell makes its column fill the remaining width.
- On a cell of the first row, `w()`, `w_permille()`, `min_w()`, and `max_w()` apply to the entire column.
- In a narrow window, cells with `wrap()` break between words, and below their widest-word width the `scroll_x()` box scrolls. Place the table directly inside that box, since an intermediate `expand_w()` card prevents scrolling.
- A cell fills its column, so `align_center()`, `align_right()`, `bg()`, and borders follow column edges. `center_cross()` on the row centers cells vertically.
- An image inside a paragraph shrinks with its column. An image emitted directly as a cell fills the column, so wrap it in a container to keep its natural size.
- Make a row into a link with `ui.row(ui.with_link(id, row, route), ...)`.
- Selecting across multiple cells copies lines separated by tabs between columns so they paste cleanly into a spreadsheet.
- A virtual list needs no table. Give it `Role::Table`, and plain rows align when their cells use the same `w()` and `expand_w()`.
- Pass 0 rejects `optional()` and `cq_w` on a cell, and `cq_*` lengths on a table or row.

`ui.aligned_rows()` aligns form labels and fields, or key-value lists, the same way.

```rust
ui.aligned_rows(Style::new().expand_w().gap(10), |ui| {
    ui.row(Style::new().gap(13).center_cross(), |ui| {
        ui.text(body, "Dark theme");
        ui.toggle(DARK, "", is_dark);
    });
    ui.row(Style::new().gap(13).center_cross(), |ui| {
        ui.text(body, "Name");
        ui.text_field(NAME, &mut name, "Your name");
    });
});
```

A text field sets `expand_w()` itself, so its column takes the remaining width even when the first row holds a toggle. Typing in a field does not shift the columns.

## The 3-Level Responsive Stack

Prefer lower levels first. Levels 1 and 2 run entirely on the Host during resize without waking the guest (unless an element carries a layout watch).

### Level 1: Layout Modes (Host-only)

Use declarative sizing and reflow on containers:

- `expand_w()` / `expand_h()`, `grow_w(weight)` / `grow_h(weight)`, `w_permille(n)`, and `min_w` / `max_w`
- `w_view_permille(n)` / `h_view_permille(n)` for viewport-relative sizes (bounded by `min_*` / `max_*`)
- `wrap()` for greedy wrapping rows, and `wrap_columns()` for equal-width wrapping card grids that keep column width on a short last line
- `row_or_col()` to place children side by side while they fit and stack them vertically below their minimum widths
- `masonry()` for multi-column staggered grids, and `optional()` for decorative children that drop when space runs out

### Level 2: Fluid Container Lengths (Host-only)

Mark a container with `cq_track(floor, ceil)` (and optionally `cq_name(TAG)` for nested tracks) so descendants interpolate padding, gaps, font sizes, radii, and widths smoothly across the container's width:

```rust
let main = Style::new().expand_w().cq_track(360, 1000);
ui.container(main, |ui| {
    ui.container(Style::new().expand_w().cq_pad(16, 28).cq_gap(8, 18), |ui| {
        ui.text(Style::new().bold().cq_font_size(20, 32), "Notes");
    });
});
```

Use `cq_of(TAG)` to bind a descendant (or top-layer drawer) to a named ancestor track and bypass closer ancestor tracks (named or unnamed). Fluid ranges interpolate in either direction (`cq_w(416, 32)` shrinks as the container widens).

### Level 3: Structural Breakpoints (Guest Validity Intervals)

When the element tree itself must change (for example, swapping a sidebar for a top-bar menu), compare `ui.viewport_width()` or `ui.viewport_height()` with `.at_least(px)` or `.below(px)` on every frame:

```rust
let has_sidebar = ui.viewport_width().at_least(900);
let has_inline_nav = !has_sidebar && ui.viewport_width().at_least(560);
```

Each comparison narrows the viewport interval for which the emitted frame stays valid. While the user drags the window inside that interval, `render()` does not run. The Host wakes `render()` once on the frame the viewport crosses a boundary. Do not cache the boolean result in `App`, because skipping the comparison stops recording the interval. Call `.every_px()` only when a view genuinely needs every single pixel of resize.

## Scrolling, Virtual Lists, and Sticky Headers

- Containers clip overflow unless given `scroll_y()` or `scroll_x()`. Every non-root scroll container requires a unique ID (a zero, disabled, or repeated ID rejects the frame) so its scroll offset persists across frames.
- Add `hide_scrollbar()` to hide the overlay thumb, or `stick_to_bottom()` for chat and log feeds. Call `ui.scroll_into_view(ID, ScrollAlign::Start)` (or `ScrollAlign::Nearest`) to bring an emitted element into sight. Scroll anchoring keeps identified rows stable when content above them changes.
- A new route resets every scroll container to the top, and Back restores each one to its saved offset. Add `keeps_scroll()` to a persistent sidebar or menu so it stays in place across route changes.
- For large lists, combine `Style::virtual_list(above_h, below_h)` with `VirtualList` and `VirtualRows` to emit only rows near the viewport (see the `100,000 rows` card in [`guests/showcase`](../guests/showcase/src/main.rs)).
- Pin headers with `sticky_y()`, `sticky_x()`, or `sticky_xy()` (plus `anchor_bottom()`, `anchor_right()`, and `offset(x, y)`). Give sticky bars an opaque background and `takes_pointer()` so clicks do not pass through to rows scrolling underneath.

## Images and Pixel Buffers

- **Embedded PNG, JPEG, or WebP:** pass `include_bytes!` to `ui.image_bytes(style, bytes, alt)`. The Host parses dimensions and EXIF orientation from the header during Pass 0 of the frame that first emits the image so layout stays stable, then decodes pixels asynchronously on background threads.
- **Origin images:** call `ui.image_path(style, ("/photos/", id, ".webp"), alt)` to fetch an image from the app's origin (see [Chapter 4](04-networking-and-nakd.md)). Packing with `--assets` records static image sizes in a signed index so layout stays stable while images load. Unindexed images start at 0 by 0 until their header arrives. Set explicit box dimensions on `Style` or pass dynamic sizes with `ui.image_path_sized(style, path, width, height, alt)`.
- **Raw RGBA pixel buffer:** allocate `pixels: &'static mut [[u8; 4]]` via `heap_alloc_slice` and emit `ui.pixels(style, pixels, w, h, alt)` with `fit_fill().pixelated()` for 1:1 canvas or game output.
- **Description:** the last argument `alt` describes the image for assistive technology, such as `"A lighthouse at dusk"`, and `""` marks a decoration.

---

**Companion examples:** [`guests/responsive`](../guests/responsive/src/main.rs), [`guests/fluid`](../guests/fluid/src/main.rs), [`guests/showcase`](../guests/showcase/src/main.rs), [`guests/dashboard`](../guests/dashboard/src/main.rs) · **Next:** [3. Input, Timers, and State](03-input-and-state.md)
