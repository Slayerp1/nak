#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};

use nak_sdk::{FrameContext, MB, Style, TextBuffer, Tone, Ui, Variant, id, id_idx, nak_main};

const DEFAULT_CARD_COUNT: u32 = 10_000;
const MAX_CARD_COUNT: u32 = 25_000;
const COUNT_FIELD_BYTES: usize = 16;
const COUNT_FIELD_WIDTH: u16 = 68;
const COUNT_FIELD_HEIGHT: u16 = 24;
const LAYOUT_PILL_HEIGHT: u16 = 24;
const LAYOUT_PILL_PADDING_X: u16 = 8;
const CARD_WIDTH: u16 = 220;
const CARD_PADDING: u16 = 12;
const GRID_LAYOUT: u32 = 0;
const MASONRY_LAYOUT: u32 = 1;
const GRID_PILL: u64 = id("grid");
const MASONRY_PILL: u64 = id("masonry");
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

static INITIALIZED: AtomicU32 = AtomicU32::new(0);
static COUNT_TEXT: TextBuffer<COUNT_FIELD_BYTES> = TextBuffer::new();
static CARD_COUNT: AtomicU32 = AtomicU32::new(DEFAULT_CARD_COUNT);
static LAYOUT: AtomicU32 = AtomicU32::new(GRID_LAYOUT);
static LIVE: AtomicU32 = AtomicU32::new(0);
static STEP: AtomicU32 = AtomicU32::new(0);
static CLICKS: AtomicU32 = AtomicU32::new(0);
static COUNT_FOCUSED: AtomicU32 = AtomicU32::new(0);

fn render(ui: &mut Ui, ctx: &FrameContext) {
    if INITIALIZED.load(Ordering::Relaxed) == 0 {
        INITIALIZED.store(1, Ordering::Relaxed);
        write_u32_into_count_text(DEFAULT_CARD_COUNT);
    }
    let is_count_focused = ctx.focused_field == COUNT_FIELD;
    let was_count_focused = COUNT_FOCUSED.load(Ordering::Relaxed) != 0;
    COUNT_FOCUSED.store(u32::from(is_count_focused), Ordering::Relaxed);
    if ui.respond(COUNT_FIELD).submitted || (was_count_focused && !is_count_focused) {
        apply_count_input();
    }
    apply_click(ctx.clicked_id);

    let card_count = CARD_COUNT.load(Ordering::Relaxed);
    let layout = LAYOUT.load(Ordering::Relaxed);
    let live = LIVE.load(Ordering::Relaxed) != 0;
    let clicks = CLICKS.load(Ordering::Relaxed);
    let step = if live {
        let next = STEP.load(Ordering::Relaxed).wrapping_add(1);
        STEP.store(next, Ordering::Relaxed);
        ui.request_redraw();
        next
    } else {
        STEP.load(Ordering::Relaxed)
    };

    let masonry = layout == MASONRY_LAYOUT;
    let theme = ui.theme;
    ui.container(Style::new().col().bg(theme.bg), |ui| {
        let page = Style::new().col().expand_w().pad(16).gap(12);
        ui.container(page, |ui| {
            ui.node(Style::new().h(24));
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
        write_pinned_bar(ui, layout, live, clicks);
    });
}

fn apply_click(clicked_id: u64) {
    match clicked_id {
        0 | COUNT_FIELD | BAR_BACKDROP => {}
        GRID_PILL => LAYOUT.store(GRID_LAYOUT, Ordering::Relaxed),
        MASONRY_PILL => LAYOUT.store(MASONRY_LAYOUT, Ordering::Relaxed),
        LIVE_TOGGLE => {
            let next = 1 - LIVE.load(Ordering::Relaxed);
            LIVE.store(next, Ordering::Relaxed);
        }
        _ => {
            let next = CLICKS.load(Ordering::Relaxed).wrapping_add(1);
            CLICKS.store(next, Ordering::Relaxed);
        }
    }
}

fn apply_count_input() {
    let parsed = COUNT_TEXT.with_str(parse_card_count);
    let next = match parsed {
        Some(count) => {
            let clamped = count.clamp(1, MAX_CARD_COUNT);
            CARD_COUNT.store(clamped, Ordering::Relaxed);
            clamped
        }
        None => CARD_COUNT.load(Ordering::Relaxed),
    };
    write_u32_into_count_text(next);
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

fn write_u32_into_count_text(mut value: u32) {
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
        COUNT_TEXT.set(text);
    }
}

fn write_pinned_bar(ui: &mut Ui, layout: u32, live: bool, clicks: u32) {
    let theme = ui.theme;
    let backdrop = Style::new()
        .overlay()
        .col()
        .expand_w()
        .bg(theme.bg)
        .id(BAR_BACKDROP);
    ui.container(backdrop, |ui| {
        ui.node(Style::new().h(16));
        let row = Style::new().row().center_cross().pad_xy(16, 0).gap(12);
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
                ui.text_input(count_field, COUNT_TEXT.get_ref(), "");
                ui.text(Style::new().font(16).text_color(theme.text_muted), "cards");
            });
            write_layout_pill(ui, GRID_PILL, "Grid", layout == GRID_LAYOUT);
            write_layout_pill(ui, MASONRY_PILL, "Masonry", layout == MASONRY_LAYOUT);
            ui.toggle(LIVE_TOGGLE, "Live", live);
            let counter = Style::new().font(16).text_color(theme.text);
            ui.text(counter, ("clicks: ", clicks));
        });
        ui.node(Style::new().h(12));
    });
}

fn write_layout_pill(ui: &mut Ui, id: u64, label: &str, is_selected: bool) {
    let variant = if is_selected {
        Variant::Secondary
    } else {
        Variant::Ghost
    };
    let pill = ui
        .style_button(id, variant)
        .h(LAYOUT_PILL_HEIGHT)
        .pad_xy(LAYOUT_PILL_PADDING_X, 0)
        .font(16);
    ui.text(pill, label);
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
            ui.badge(status.label, status.tone);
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
            ui.button(id_idx(OPEN_ID_NAME, index), "Open", Variant::Secondary);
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

nak_main!(render, frame_arena_size = 16 * MB);
