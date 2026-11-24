#![no_std]
#![no_main]

use nak_sdk::{
    Frame, MB, Style, TextBuffer, Tone, Ui, Variant, WatchEntry, find_watch, heap_alloc_slice, id,
    item_id, item_index, nak_main, read_watches,
};

const DEFAULT_CARD_COUNT: u32 = 10_000;
const MAX_CARD_COUNT: u32 = 20_000;
const COUNT_FIELD_BYTES: usize = 16;
const COUNT_FIELD_WIDTH: u16 = 68;
const COUNT_FIELD_HEIGHT: u16 = 24;
const BAR_ROW_HEIGHT: u16 = 38;
const PAGE_PADDING: u16 = 16;
const BAR_TOP_PADDING: u16 = 16;
const BAR_BOTTOM_PADDING: u16 = 12;
const CARD_WIDTH: u16 = 220;
const CARD_PADDING: u16 = 12;
const BOARD_GAP: u16 = 12;
const CARD_STRIDE: u32 = CARD_WIDTH as u32 + BOARD_GAP as u32;
const GRID_ROW_ESTIMATE: u32 = 315;
const GRID_ROW_STRIDE: u32 = GRID_ROW_ESTIMATE + BOARD_GAP as u32;
const MASONRY_CARD_ESTIMATE: u32 = 235;
const MAX_LANES: usize = 16;
const GRID_CHOICE: u64 = id("grid");
const MASONRY_CHOICE: u64 = id("masonry");
const LIVE_TOGGLE: u64 = id("live");
const VIRTUAL_TOGGLE: u64 = id("virtual");
const COUNT_FIELD: u64 = id("count");
const BAR: u64 = id("bar");
const BOARD: u64 = id("board");
const OPEN_ID_NAME: &str = "open";
const ROW_ID_NAME: &str = "row";
const CARD_ID_NAME: &str = "card";
const TITLES: [&str; 8] = [
    "Requests",
    "Latency p99",
    "Disk Usage",
    "Active Worker Connections",
    "Gateway Error Disconnects",
    "Edge Cache Aggregations",
    "Active Stream Subscriptions Backpressure",
    "Replica Write Transactions Checkpoints",
];
const NOTES: [&str; 8] = [
    "",
    "Upstream tail latency spike isolated on shard four ingress worker pool during regional failover drill and retry budget drain.",
    "Write ahead log compaction queued behind active checkpoint flush.",
    "",
    "TLS session ticket rotation increased handshake retries across edge listener pools before route convergence.",
    "",
    "Consumer lag crossed high watermark on partition twelve while downstream sink acknowledgements throttled batch commits across standby brokers.",
    "Read replica checkpoint sync completed after snapshot hash check.",
];
const RISING_DELTAS: [&str; 4] = ["+0.4%", "+1.2%", "+3.8%", "+9.1%"];
const FALLING_DELTAS: [&str; 4] = ["-0.3%", "-1.7%", "-4.2%", "-8.6%"];
const HEALTHY: Status = Status {
    tone: Tone::Success,
    label: "ok",
};
const WATCHED: Status = Status {
    tone: Tone::Warning,
    label: "watch",
};
const ALERTING: Status = Status {
    tone: Tone::Danger,
    label: "alert",
};

#[rustfmt::skip]
struct App {
    card_count        : u32,
    layout            : Layout,
    live              : bool,
    is_virtual        : bool,
    step              : u32,
    clicks            : u32,
    was_count_focused : bool,
    count_text        : TextBuffer<COUNT_FIELD_BYTES>,
    grid_rows         : [u32; 2],
    grid_cols         : u32,
    masonry           : MasonryLayout,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Layout {
    Grid,
    Masonry,
}

#[rustfmt::skip]
struct MasonryLayout {
    heights      : &'static mut [u16],
    tops         : &'static mut [u32],
    lanes        : &'static mut [u8],
    last_in_lane : [u32; MAX_LANES],
    lane_count   : u32,
    width        : u32,
    total_h      : u32,
    needs_layout : bool,
}

impl MasonryLayout {
    #[cold]
    #[inline(never)]
    fn allocate_cards(&mut self) {
        let cards = MAX_CARD_COUNT as usize;
        self.heights = heap_alloc_slice(cards, 0).expect("the heap holds the card heights");
        self.tops = heap_alloc_slice(cards, 0).expect("the heap holds the card tops");
        self.lanes = heap_alloc_slice(cards, 0).expect("the heap holds the card lanes");
    }

    fn card_h(&self, index: u32) -> u32 {
        match self.heights[index as usize] {
            0 => MASONRY_CARD_ESTIMATE,
            h => u32::from(h),
        }
    }

    fn fit_lanes_to_width(&mut self, width: u32) -> bool {
        let lane_count = ((width + u32::from(BOARD_GAP)) / CARD_STRIDE).clamp(1, MAX_LANES as u32);
        let is_new_width = lane_count != self.lane_count || width != self.width;
        if is_new_width {
            self.heights.fill(0);
            self.lane_count = lane_count;
            self.width = width;
            self.needs_layout = true;
        }
        is_new_width
    }

    fn read_heights(&mut self, frame: &Frame, card_count: u32) {
        for entry in read_watches(frame) {
            let Some(index) = item_index(entry.id, CARD_ID_NAME).filter(|&i| i < card_count) else {
                continue;
            };
            let h = entry.h.min(u32::from(u16::MAX)) as u16;
            if self.heights[index as usize] != h {
                self.heights[index as usize] = h;
                self.needs_layout = true;
            }
        }
    }

    fn place_cards(&mut self, card_count: u32) {
        if !self.needs_layout {
            return;
        }
        let lane_count = self.lane_count as usize;
        let mut lane_tops = [0u32; MAX_LANES];
        self.last_in_lane = [u32::MAX; MAX_LANES];
        for index in 0..card_count {
            let lane = (0..lane_count)
                .min_by_key(|&lane| lane_tops[lane])
                .unwrap_or(0);
            self.tops[index as usize] = lane_tops[lane];
            self.lanes[index as usize] = lane as u8;
            self.last_in_lane[lane] = index;
            lane_tops[lane] += self.card_h(index) + u32::from(BOARD_GAP);
        }
        let tallest = lane_tops[..lane_count].iter().copied().max().unwrap_or(0);
        self.total_h = tallest.saturating_sub(u32::from(BOARD_GAP));
        self.needs_layout = false;
    }
}

#[cold]
#[inline(never)]
fn init(app: &mut App) {
    write_u32_into_count_text(&mut app.count_text, DEFAULT_CARD_COUNT);
}

fn render(ui: &mut Ui, frame: &Frame, app: &mut App) {
    if frame.is_first_frame() {
        init(app);
    }
    ui.sync_text(COUNT_FIELD, &mut app.count_text);
    let is_count_focused = frame.focused_id == COUNT_FIELD;
    let was_count_focused = app.was_count_focused;
    app.was_count_focused = is_count_focused;
    if ui.respond(COUNT_FIELD).submitted || (was_count_focused && !is_count_focused) {
        apply_count_input(app);
    }
    apply_click(app, frame.clicked_id);
    if app.live {
        app.step = app.step.wrapping_add(1);
        ui.request_redraw();
    }
    let board = find_watch(frame, BOARD).copied();
    if app.is_virtual {
        prepare_virtual_board(app, frame, board.as_ref());
    }

    let card_count = app.card_count;
    let step = app.step;
    let masonry = app.layout == Layout::Masonry;
    let theme = ui.theme;
    ui.container(Style::new().col().scroll_y().bg(theme.bg), |ui| {
        let page = Style::new().col().expand_w().pad_xy(PAGE_PADDING, 0);
        ui.container(page, |ui| {
            write_bar(ui, app);
            if app.is_virtual {
                ui.isolate(|ui| {
                    if masonry {
                        write_virtual_masonry(ui, app, board.as_ref(), frame.viewport_h);
                    } else {
                        write_virtual_grid(ui, app);
                    }
                });
            } else {
                let board = if masonry {
                    Style::new().masonry().expand_w().gap(BOARD_GAP)
                } else {
                    Style::new().row().wrap().expand_w().gap(BOARD_GAP)
                };
                ui.container(board, |ui| {
                    for index in 0..card_count {
                        write_card::<true>(ui, index, step, masonry);
                    }
                });
            }
            ui.element(Style::new().h(PAGE_PADDING));
        });
    });
}

fn apply_click(app: &mut App, clicked_id: u64) {
    match clicked_id {
        0 | COUNT_FIELD | BAR | BOARD => {}
        GRID_CHOICE => app.layout = Layout::Grid,
        MASONRY_CHOICE => app.layout = Layout::Masonry,
        LIVE_TOGGLE => app.live = !app.live,
        VIRTUAL_TOGGLE => {
            app.is_virtual = !app.is_virtual;
            app.grid_rows = [0, 0];
            app.masonry.needs_layout = true;
        }
        other
            if item_index(other, CARD_ID_NAME).is_some()
                || item_index(other, ROW_ID_NAME).is_some() => {}
        _ => app.clicks = app.clicks.wrapping_add(1),
    }
}

fn apply_count_input(app: &mut App) {
    if let Some(count) = parse_card_count(app.count_text.as_str()) {
        app.card_count = count.clamp(1, MAX_CARD_COUNT);
        app.masonry.needs_layout = true;
    }
    write_u32_into_count_text(&mut app.count_text, app.card_count);
}

fn parse_card_count(text: &str) -> Option<u32> {
    let trimmed = text.trim_ascii();
    if trimmed.is_empty() {
        return None;
    }
    let mut acc = 0u32;
    for &byte in trimmed.as_bytes() {
        if !byte.is_ascii_digit() {
            return None;
        }
        acc = acc
            .saturating_mul(10)
            .saturating_add(u32::from(byte - b'0'));
    }
    (acc > 0).then_some(acc)
}

fn write_u32_into_count_text(count_text: &mut TextBuffer<COUNT_FIELD_BYTES>, mut value: u32) {
    let mut buf = [b'0'; 10];
    let mut pos = buf.len();
    while value > 0 {
        pos -= 1;
        buf[pos] = b'0' + (value % 10) as u8;
        value /= 10;
    }
    if pos == buf.len() {
        pos -= 1;
    }
    if let Ok(text) = core::str::from_utf8(&buf[pos..]) {
        count_text.set(text);
    }
}

fn write_bar(ui: &mut Ui, app: &mut App) {
    let theme = ui.theme;
    let bar = Style::new()
        .sticky_y()
        .col()
        .expand_w()
        .bg(theme.bg)
        .id(BAR);
    ui.container(bar, |ui| {
        ui.element(Style::new().h(BAR_TOP_PADDING));
        let row = Style::new()
            .row()
            .wrap()
            .center_cross()
            .expand_w()
            .gap(12)
            .min_h(BAR_ROW_HEIGHT);
        ui.container(row, |ui| {
            ui.text(Style::new().font_size(20), "Dashboard");
            ui.container(Style::new().row().center_cross().gap(6), |ui| {
                let count_field = Style::new()
                    .row()
                    .center_cross()
                    .id(COUNT_FIELD)
                    .w(COUNT_FIELD_WIDTH)
                    .h(COUNT_FIELD_HEIGHT)
                    .pad_xy(8, 0)
                    .radius(6)
                    .bg(theme.surface)
                    .border(theme.border, 1);
                ui.text_input(count_field, &mut app.count_text, "");
                ui.text(Style::new().text_color(theme.text_muted), "cards");
            });
            ui.container(ui.style_choice_group(), |ui| {
                ui.choice(GRID_CHOICE, "Grid", app.layout == Layout::Grid);
                ui.choice(MASONRY_CHOICE, "Masonry", app.layout == Layout::Masonry);
            });
            ui.toggle(LIVE_TOGGLE, "Live", app.live);
            ui.toggle(VIRTUAL_TOGGLE, "Virtual", app.is_virtual);
            let counter = Style::new();
            ui.text(counter, ("clicks: ", app.clicks));
        });
        ui.element(Style::new().h(BAR_BOTTOM_PADDING));
    });
}

fn prepare_virtual_board(app: &mut App, frame: &Frame, board: Option<&WatchEntry>) {
    let page_w = u32::from(frame.viewport_w).saturating_sub(2 * u32::from(PAGE_PADDING));
    let width = board.map_or(page_w, |entry| entry.w);
    match app.layout {
        Layout::Grid => {
            let cols = ((width + u32::from(BOARD_GAP)) / CARD_STRIDE).max(1);
            let rows = app.card_count.div_ceil(cols);
            let old_cols = if app.grid_cols == 0 {
                cols
            } else {
                app.grid_cols
            };
            let view_h = u32::from(frame.viewport_h);
            let range = calculate_grid_rows(board, app.grid_rows, rows, old_cols, cols, view_h);
            app.grid_rows = range;
            app.grid_cols = cols;
        }
        Layout::Masonry => {
            let masonry = &mut app.masonry;
            if masonry.heights.is_empty() {
                masonry.allocate_cards();
            }
            if !masonry.fit_lanes_to_width(width) {
                masonry.read_heights(frame, app.card_count);
            }
            masonry.place_cards(app.card_count);
        }
    }
}

fn calculate_grid_rows(
    board: Option<&WatchEntry>,
    [first, end]: [u32; 2],
    rows: u32,
    old_cols: u32,
    cols: u32,
    view_h: u32,
) -> [u32; 2] {
    let Some(entry) = board else {
        return [0, (2 * view_h).div_ceil(GRID_ROW_STRIDE).clamp(1, rows)];
    };
    let written = end.saturating_sub(first);
    let row_h = (entry.rendered_h.checked_div(written)).map_or(GRID_ROW_STRIDE, |h| h.max(1));
    let row_anchor = item_index(entry.anchor_id, ROW_ID_NAME).map(|row| row * old_cols);
    let open_anchor = item_index(entry.anchor_id, OPEN_ID_NAME);
    let anchor = (row_anchor.or(open_anchor))
        .map(|card| card / cols)
        .filter(|&row| row < rows);
    let (anchor, anchor_offset, row_below_anchor) = match anchor {
        Some(row) if row_anchor.is_some() => (row, i64::from(entry.anchor_offset), 0),
        Some(row) => (row, i64::from(entry.anchor_offset), row_h),
        None => {
            let scroll_y = entry.scroll_y.max(0) as u32;
            let row = (scroll_y / GRID_ROW_STRIDE).min(rows - 1);
            let top = i64::from(row * GRID_ROW_STRIDE);
            (row, top - i64::from(scroll_y), 0)
        }
    };
    let h = i64::from(entry.h);
    let above = (h + anchor_offset).max(0) as u32;
    let below = (2 * h - anchor_offset).max(h) as u32 + row_below_anchor;
    let first = anchor.saturating_sub(above.div_ceil(row_h));
    let end = anchor.saturating_add(below.div_ceil(row_h).max(1));
    [first, end.min(rows)]
}

#[cold]
#[inline(never)]
fn write_virtual_grid(ui: &mut Ui, app: &App) {
    let [first, end] = app.grid_rows;
    let cols = app.grid_cols.max(1);
    let rows = app.card_count.div_ceil(cols);
    let above_h = first * GRID_ROW_STRIDE;
    let below_h = rows.saturating_sub(end) * GRID_ROW_STRIDE;
    let board = Style::new().gap(BOARD_GAP).virtual_list(above_h, below_h);
    ui.container(board.id(BOARD), |ui| {
        for row in first..end {
            let cards = row * cols..((row + 1) * cols).min(app.card_count);
            let style = Style::new()
                .row()
                .gap(BOARD_GAP)
                .id(item_id(ROW_ID_NAME, row));
            ui.container(style, |ui| {
                for index in cards {
                    write_virtual_card(ui, index, app.step, false);
                }
            });
        }
    });
}

#[cold]
#[inline(never)]
fn write_virtual_masonry(ui: &mut Ui, app: &App, board: Option<&WatchEntry>, first_view_h: u16) {
    let masonry = &app.masonry;
    let card_count = app.card_count;
    let lane_count = masonry.lane_count as usize;
    let (view_top, view_h) = board.map_or((0, i64::from(first_view_h)), |entry| {
        (i64::from(entry.scroll_y), i64::from(entry.h))
    });
    let mut top = (view_top - view_h).max(0) as u32;
    let mut bottom = (view_top + 2 * view_h).max(0) as u32;
    if top >= masonry.total_h {
        top = masonry.total_h.saturating_sub((3 * view_h) as u32);
        bottom = u32::MAX;
    }
    let is_written = |index: u32| {
        let card_top = masonry.tops[index as usize];
        card_top < bottom && card_top + masonry.card_h(index) > top
    };
    let mut first_tops = [u32::MAX; MAX_LANES];
    let mut written_bottom = 0;
    let mut first_written = card_count;
    let mut last_written = 0;
    for index in 0..card_count {
        if is_written(index) {
            let lane = masonry.lanes[index as usize] as usize;
            let card_top = masonry.tops[index as usize];
            first_tops[lane] = first_tops[lane].min(card_top);
            written_bottom = written_bottom.max(card_top + masonry.card_h(index));
            first_written = first_written.min(index);
            last_written = index;
        }
    }
    let above_h = first_tops[..lane_count].iter().copied().min().unwrap_or(0);
    let above_h = if above_h == u32::MAX { 0 } else { above_h };
    let has_every_end = masonry.last_in_lane[..lane_count]
        .iter()
        .all(|&last| last == u32::MAX || is_written(last));
    let below_h = if has_every_end {
        0
    } else {
        masonry.total_h.saturating_sub(written_bottom).max(1)
    };
    let list = Style::new().virtual_list(above_h, below_h);
    ui.container(list.id(BOARD), |ui| {
        let lanes = Style::new().row().expand_w().gap(BOARD_GAP);
        ui.container(lanes, |ui| {
            for (lane, &first_top) in first_tops[..lane_count].iter().enumerate() {
                ui.container(Style::new().col().expand_w(), |ui| {
                    if first_top != u32::MAX && first_top > above_h {
                        ui.element(Style::new().h((first_top - above_h) as u16));
                    }
                    let mut is_first = true;
                    for index in first_written..=last_written {
                        if masonry.lanes[index as usize] as usize != lane || !is_written(index) {
                            continue;
                        }
                        if !is_first {
                            ui.element(Style::new().h(BOARD_GAP));
                        }
                        is_first = false;
                        let is_measured = masonry.heights[index as usize] != 0 && !app.live;
                        let card = Style::new()
                            .col()
                            .expand_w()
                            .id(item_id(CARD_ID_NAME, index));
                        let card = if is_measured {
                            card
                        } else {
                            card.watch_size_and_visibility()
                        };
                        ui.container(card, |ui| write_virtual_card(ui, index, app.step, true));
                    }
                });
            }
        });
    });
}

#[cold]
#[inline(never)]
fn write_virtual_card(ui: &mut Ui, index: u32, step: u32, masonry: bool) {
    write_card::<false>(ui, index, step, masonry);
}

// @PERF Separate const specialization gives the non-virtual card loop its own container closure types so LLVM keeps the card
// body inlined alongside the virtual callers
#[inline(always)]
fn write_card<const INLINE_CLOSURES: bool>(ui: &mut Ui, index: u32, step: u32, masonry: bool) {
    let theme = ui.theme;
    let slot_idx = (index as usize) % TITLES.len();
    let seed = index.wrapping_add(step);
    let value = seed.wrapping_mul(7919) % 100_000;
    let permille = (seed.wrapping_mul(37) % 1001) as u16;
    let status = pick_status(permille);
    let delta_slot = (seed as usize) % RISING_DELTAS.len();
    let rising = !seed.is_multiple_of(3);
    let delta = if rising {
        RISING_DELTAS[delta_slot]
    } else {
        FALLING_DELTAS[delta_slot]
    };
    let delta_color = if rising { theme.success } else { theme.danger };
    let panel = ui
        .style_panel()
        .col()
        .w(CARD_WIDTH)
        .pad(CARD_PADDING)
        .gap(8);
    let panel = if masonry { panel.expand_w() } else { panel };
    let note = NOTES[slot_idx];
    ui.container(panel, |ui| {
        ui.container(Style::new().row().expand_w().center_cross().gap(8), |ui| {
            let title = Style::new().wrap().expand_w();
            ui.text(title, TITLES[slot_idx]);
            ui.text(ui.style_badge(status.tone), status.label);
        });
        let value_style = Style::new().font_size(24);
        ui.text(value_style, value);
        ui.text(Style::new().text_color(delta_color), delta);
        ui.progress_bar(permille, status.tone);
        if !note.is_empty() {
            let note_style = Style::new().wrap().expand_w().text_color(theme.text_muted);
            ui.text(note_style, note);
        }
        ui.container(Style::new().row().gap(8), |ui| {
            let open = ui.style_button(item_id(OPEN_ID_NAME, index), Variant::Secondary);
            ui.text(open, "Open");
        });
    });
}

fn pick_status(permille: u16) -> Status {
    if permille < 600 {
        HEALTHY
    } else if permille < 850 {
        WATCHED
    } else {
        ALERTING
    }
}

#[derive(Copy, Clone)]
struct Status {
    tone: Tone,
    label: &'static str,
}

nak_main!(
    render,
    state: App = App {
        card_count: DEFAULT_CARD_COUNT,
        layout: Layout::Grid,
        live: false,
        is_virtual: false,
        step: 0,
        clicks: 0,
        was_count_focused: false,
        count_text: TextBuffer::new(),
        grid_rows: [0, 0],
        grid_cols: 0,
        masonry: MasonryLayout {
            heights: &mut [],
            tops: &mut [],
            lanes: &mut [],
            last_in_lane: [u32::MAX; MAX_LANES],
            lane_count: 0,
            width: 0,
            total_h: 0,
            needs_layout: true,
        },
    },
    frame_arena_size = 16 * MB,
    title = "Dashboard"
);
