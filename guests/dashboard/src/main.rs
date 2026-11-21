#![no_std]
#![no_main]

use nak_sdk::{FrameContext, MB, Style, TextBuffer, Tone, Ui, Variant, id, item_id, nak_main};

const DEFAULT_CARD_COUNT: u32 = 10_000;
const MAX_CARD_COUNT: u32 = 25_000;
const COUNT_FIELD_BYTES: usize = 16;
const COUNT_FIELD_WIDTH: u16 = 68;
const COUNT_FIELD_HEIGHT: u16 = 24;
const BAR_ROW_HEIGHT: u16 = 38;
const CARD_WIDTH: u16 = 220;
const CARD_PADDING: u16 = 12;
const GRID_CHOICE: u64 = id("grid");
const MASONRY_CHOICE: u64 = id("masonry");
const LIVE_TOGGLE: u64 = id("live");
const COUNT_FIELD: u64 = id("count");
const BAR_BACKDROP: u64 = id("bar_backdrop");
const OPEN_ID_NAME: &str = "open";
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
    is_initialized    : bool,
    card_count        : u32,
    layout            : Layout,
    live              : bool,
    step              : u32,
    clicks            : u32,
    was_count_focused : bool,
    count_text        : TextBuffer<COUNT_FIELD_BYTES>,
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum Layout {
    Grid,
    Masonry,
}

fn render(ui: &mut Ui, ctx: &FrameContext, app: &mut App) {
    if !app.is_initialized {
        app.is_initialized = true;
        write_u32_into_count_text(&mut app.count_text, DEFAULT_CARD_COUNT);
    }
    ui.sync_text(COUNT_FIELD, &mut app.count_text);
    let is_count_focused = ctx.focused_id == COUNT_FIELD;
    let was_count_focused = app.was_count_focused;
    app.was_count_focused = is_count_focused;
    if ui.respond(COUNT_FIELD).submitted || (was_count_focused && !is_count_focused) {
        apply_count_input(app);
    }
    apply_click(app, ctx.clicked_id);
    if app.live {
        app.step = app.step.wrapping_add(1);
        ui.request_redraw();
    }

    let card_count = app.card_count;
    let step = app.step;
    let masonry = app.layout == Layout::Masonry;
    let theme = ui.theme;
    ui.container(Style::new().col().bg(theme.bg), |ui| {
        let page = Style::new().col().expand_w().pad(16).gap(12);
        ui.container(page, |ui| {
            ui.element(Style::new().h(BAR_ROW_HEIGHT));
            let board = if masonry {
                Style::new().masonry().expand_w().gap(12)
            } else {
                Style::new().row().wrap().expand_w().gap(12)
            };
            ui.container(board, |ui| {
                for index in 0..card_count {
                    write_card(ui, index, step, masonry);
                }
            });
        });
        write_pinned_bar(ui, app);
    });
}

fn apply_click(app: &mut App, clicked_id: u64) {
    match clicked_id {
        0 | COUNT_FIELD | BAR_BACKDROP => {}
        GRID_CHOICE => app.layout = Layout::Grid,
        MASONRY_CHOICE => app.layout = Layout::Masonry,
        LIVE_TOGGLE => app.live = !app.live,
        _ => app.clicks = app.clicks.wrapping_add(1),
    }
}

fn apply_count_input(app: &mut App) {
    if let Some(count) = parse_card_count(app.count_text.as_str()) {
        app.card_count = count.clamp(1, MAX_CARD_COUNT);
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

fn write_pinned_bar(ui: &mut Ui, app: &mut App) {
    let theme = ui.theme;
    let backdrop = Style::new()
        .overlay()
        .col()
        .expand_w()
        .bg(theme.bg)
        .id(BAR_BACKDROP);
    ui.container(backdrop, |ui| {
        ui.element(Style::new().h(16));
        let row = Style::new()
            .row()
            .center_cross()
            .h(BAR_ROW_HEIGHT)
            .pad_xy(16, 0)
            .gap(12);
        ui.container(row, |ui| {
            ui.text(Style::new().font(20).text_color(theme.text), "Dashboard");
            ui.container(Style::new().row().center_cross().gap(6), |ui| {
                let count_field = Style::new()
                    .row()
                    .center_cross()
                    .id(COUNT_FIELD)
                    .w(COUNT_FIELD_WIDTH)
                    .h(COUNT_FIELD_HEIGHT)
                    .pad_xy(8, 0)
                    .radius(6)
                    .font(16)
                    .bg(theme.surface)
                    .border(theme.border, 1)
                    .text_color(theme.text);
                ui.text_input(count_field, &mut app.count_text, "");
                ui.text(Style::new().font(16).text_color(theme.text_muted), "cards");
            });
            ui.container(ui.style_choice_group(), |ui| {
                ui.choice(GRID_CHOICE, "Grid", app.layout == Layout::Grid);
                ui.choice(MASONRY_CHOICE, "Masonry", app.layout == Layout::Masonry);
            });
            ui.toggle(LIVE_TOGGLE, "Live", app.live);
            let counter = Style::new().font(16).text_color(theme.text);
            ui.text(counter, ("clicks: ", app.clicks));
        });
        ui.element(Style::new().h(12));
    });
}

fn write_card(ui: &mut Ui, index: u32, step: u32, masonry: bool) {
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
            let title = Style::new()
                .wrap()
                .expand_w()
                .font(16)
                .text_color(theme.text);
            ui.text(title, TITLES[slot_idx]);
            let badge = ui.style_badge(status.tone).h(24).font(14);
            ui.text(badge, status.label);
        });
        let value_style = Style::new().font(24).text_color(theme.text);
        ui.text(value_style, value);
        ui.text(Style::new().font(14).text_color(delta_color), delta);
        ui.progress_bar(permille, status.tone);
        if !note.is_empty() {
            let note_style = Style::new()
                .wrap()
                .expand_w()
                .font(14)
                .text_color(theme.text_muted);
            ui.text(note_style, note);
        }
        ui.container(Style::new().row().gap(8), |ui| {
            let open = ui
                .style_button(item_id(OPEN_ID_NAME, index), Variant::Secondary)
                .font(14);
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
        is_initialized: false,
        card_count: DEFAULT_CARD_COUNT,
        layout: Layout::Grid,
        live: false,
        step: 0,
        clicks: 0,
        was_count_focused: false,
        count_text: TextBuffer::new(),
    },
    frame_arena_size = 16 * MB,
    title = "Dashboard"
);
