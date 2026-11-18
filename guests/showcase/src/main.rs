#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};

use nak_sdk::{
    FrameContext, ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_NEW_VIEW, ICON_RELOAD, ICON_SPLIT,
    ICON_WARNING, Paint, Style, TextBuffer, Tone, Ui, Variant, id, id_idx, nak_main,
};

const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const SECTION_ID_NAME: &str = "section";
const SECTION_LABELS: [&str; 4] = ["All", "Controls", "Telemetry", "Masonry"];
const ALL: u32 = 0;
const CONTROLS: u32 = 1;
const TELEMETRY: u32 = 2;
const MASONRY: u32 = 3;
const ICON_ID_NAME: &str = "icon";
const ICONS: [char; 7] = [
    ICON_CLOSE,
    ICON_MENU,
    ICON_RELOAD,
    ICON_SPLIT,
    ICON_DEVTOOLS,
    ICON_WARNING,
    ICON_NEW_VIEW,
];
const PRIMARY: u64 = id("primary");
const SECONDARY: u64 = id("secondary");
const GHOST: u64 = id("ghost");
const HOVER_CARD: u64 = id("hover_card");
const CARD_BUTTON: u64 = id("card_button");
const WARNING_TOGGLE: u64 = id("warning_toggle");
const DANGER_TOGGLE: u64 = id("danger_toggle");
const DISMISS_WARNING: u64 = id("dismiss_warning");
const DISMISS_DANGER: u64 = id("dismiss_danger");
const ANIMATE: u64 = id("animate");
const LESS: u64 = id("less");
const MORE: u64 = id("more");
const OPEN_MODAL: u64 = id("open_modal");
const CLOSE_MODAL: u64 = id("close_modal");
const MODAL_BACKDROP: u64 = id("modal_backdrop");
const FIELD_ID_NAME: &str = "field";
const FOCUS_FIELD: u64 = id("focus_field");
const SENT: u64 = id("sent");
const FIELD_BYTES: usize = 64;
const NOTES: u64 = id("notes");
const NOTES_BYTES: usize = 1024 * 1024;
const NOTES_HEIGHT: u16 = 96;
const MODAL_WIDTH: u16 = 360;
const PERMILLE_STEP: u32 = 100;
const PERMILLE_MAX: u32 = 1000;
const ANIMATION_STEP_US: u64 = 2_000;
const MAX_ANIMATION_FRAME_STEP: u32 = 50;
const PROGRESS_WIDTH: u16 = 240;
const CARD_WIDTH: u16 = 220;
const CARDS: [Card; 6] = [
    Card {
        title: "Card 1",
        line_count: 1,
    },
    Card {
        title: "Card 2",
        line_count: 5,
    },
    Card {
        title: "Card 3",
        line_count: 2,
    },
    Card {
        title: "Card 4",
        line_count: 4,
    },
    Card {
        title: "Card 5",
        line_count: 3,
    },
    Card {
        title: "Card 6",
        line_count: 1,
    },
];
const CARD_LINES: [&str; 5] = [
    "Each card goes to the shortest column.",
    "The Host places it from the heights.",
    "A resize reflows the columns.",
    "No guest code runs for that.",
    "Heights come from the text.",
];
const PICTURE_WIDTH: u16 = 32;
const PICTURE_HEIGHT: u16 = 20;
const PICTURE_PIXELS: usize = PICTURE_WIDTH as usize * PICTURE_HEIGHT as usize;
const PICTURE_SCALE: u16 = 5;
const PICTURE_GREEN: u32 = 0x60;
const OPAQUE_ALPHA: u32 = 0xFF;

static PICTURE: [u32; PICTURE_PIXELS] = paint_picture();
static FIELDS: [TextBuffer<FIELD_BYTES>; 2] = [TextBuffer::new(), TextBuffer::new()];
static SENT_TEXT: TextBuffer<FIELD_BYTES> = TextBuffer::new();
static NOTES_TEXT: TextBuffer<NOTES_BYTES> = TextBuffer::new();
static SECTION: AtomicU32 = AtomicU32::new(ALL);
static CLICKS: AtomicU32 = AtomicU32::new(0);
static WARNING_ON: AtomicU32 = AtomicU32::new(0);
static DANGER_ON: AtomicU32 = AtomicU32::new(0);
static PERMILLE: AtomicU32 = AtomicU32::new(400);
static ANIMATE_ON: AtomicU32 = AtomicU32::new(0);
static LAST_ANIMATION_TICK: AtomicU32 = AtomicU32::new(0);
static MODAL_OPEN: AtomicU32 = AtomicU32::new(0);

fn render(ui: &mut Ui, ctx: &FrameContext) {
    let tick = (ctx.timestamp_us / ANIMATION_STEP_US) as u32;
    apply_click(ctx.clicked_id, tick);
    let section = SECTION.load(Ordering::Relaxed);
    let root = Style::new().col().bg(ui.theme.bg);
    ui.container(root, |ui| {
        let page = Style::new().col().expand_w().pad(16).gap(12);
        ui.container(page, |ui| {
            write_bar(ui, section);
            if is_shown(section, CONTROLS) {
                write_controls(ui);
            }
            if is_shown(section, TELEMETRY) {
                write_telemetry(ui, tick);
            }
            if is_shown(section, MASONRY) {
                write_masonry(ui);
                write_picture(ui);
            }
        });
        if MODAL_OPEN.load(Ordering::Relaxed) != 0 {
            write_modal(ui);
        }
    });
}

fn apply_click(clicked_id: u64, tick: u32) {
    match clicked_id {
        PRIMARY | SECONDARY | GHOST | CARD_BUTTON => {
            CLICKS.store(CLICKS.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        WARNING_TOGGLE => flip(&WARNING_ON),
        DANGER_TOGGLE => flip(&DANGER_ON),
        ANIMATE => {
            flip(&ANIMATE_ON);
            LAST_ANIMATION_TICK.store(tick, Ordering::Relaxed);
        }
        DISMISS_WARNING => WARNING_ON.store(0, Ordering::Relaxed),
        DISMISS_DANGER => DANGER_ON.store(0, Ordering::Relaxed),
        LESS => {
            let permille = PERMILLE
                .load(Ordering::Relaxed)
                .saturating_sub(PERMILLE_STEP);
            PERMILLE.store(permille, Ordering::Relaxed);
        }
        MORE => {
            let permille = (PERMILLE.load(Ordering::Relaxed) + PERMILLE_STEP).min(PERMILLE_MAX);
            PERMILLE.store(permille, Ordering::Relaxed);
        }
        OPEN_MODAL => MODAL_OPEN.store(1, Ordering::Relaxed),
        CLOSE_MODAL | MODAL_BACKDROP => MODAL_OPEN.store(0, Ordering::Relaxed),
        _ => {
            for index in 0..SECTION_LABELS.len() as u32 {
                if clicked_id == id_idx(SECTION_ID_NAME, index) {
                    SECTION.store(index, Ordering::Relaxed);
                }
            }
        }
    }
}

fn flip(flag: &AtomicU32) {
    flag.store(1 - flag.load(Ordering::Relaxed), Ordering::Relaxed);
}

fn is_shown(section: u32, wanted: u32) -> bool {
    section == ALL || section == wanted
}

fn write_bar(ui: &mut Ui, section: u32) {
    let theme = ui.theme;
    ui.container(Style::new().row().center_cross().gap(8), |ui| {
        ui.text(Style::new().font(20).text_color(theme.text), "Showcase");
        ui.badge(VERSION, Tone::Info);
        ui.container(ui.style_pill_group(), |ui| {
            for (index, label) in SECTION_LABELS.iter().enumerate() {
                let index = index as u32;
                ui.selectable_pill(id_idx(SECTION_ID_NAME, index), label, index == section);
            }
        });
        ui.button(OPEN_MODAL, "Open Modal", Variant::Primary);
    });
}

fn write_controls(ui: &mut Ui) {
    ui.container(Style::new().row().center_cross().gap(8), |ui| {
        ui.button(PRIMARY, "Primary", Variant::Primary);
        ui.button(SECONDARY, "Secondary", Variant::Secondary);
        ui.button(GHOST, "Ghost", Variant::Ghost);
    });
    ui.separator();
    ui.container(Style::new().row().gap(4), |ui| {
        for (index, icon) in ICONS.iter().enumerate() {
            ui.icon_button(id_idx(ICON_ID_NAME, index as u32), *icon);
        }
    });
    ui.separator();
    let warning_on = WARNING_ON.load(Ordering::Relaxed) != 0;
    ui.toggle(WARNING_TOGGLE, "Warning banner", warning_on);
    if warning_on {
        ui.banner(Tone::Warning, "A warning raised by the guest.", |ui| {
            ui.button(DISMISS_WARNING, "Dismiss", Variant::Secondary);
        });
    }
    let danger_on = DANGER_ON.load(Ordering::Relaxed) != 0;
    ui.toggle(DANGER_TOGGLE, "Danger banner", danger_on);
    if danger_on {
        ui.banner(Tone::Danger, "A failure reported by the guest.", |ui| {
            ui.button(DISMISS_DANGER, "Dismiss", Variant::Secondary);
        });
    }
    ui.separator();
    write_fields(ui);
    ui.separator();
    ui.container(Style::new().row().center_cross().gap(8), |ui| {
        ui.badge("Neutral", Tone::Neutral);
        ui.badge("Info", Tone::Info);
        ui.badge("Success", Tone::Success);
        ui.badge("Warning", Tone::Warning);
        ui.badge("Danger", Tone::Danger);
    });
    let theme = ui.theme;
    let card = ui.style_panel().col().pad(12).gap(8).id(HOVER_CARD);
    let hover = Paint::new().border(theme.primary, 2).shadow(8);
    ui.container(card.hover(hover), |ui| {
        let line = Style::new().font(14).text_color(theme.text_muted);
        ui.text(line, "The Host paints this card under the pointer.");
        ui.button(CARD_BUTTON, "Press", Variant::Primary);
    });
}

fn write_fields(ui: &mut Ui) {
    let theme = ui.theme;
    ui.container(Style::new().row().center_cross().expand_w().gap(8), |ui| {
        for (index, buffer) in FIELDS.iter().enumerate() {
            let id = id_idx(FIELD_ID_NAME, index as u32);
            let field = ui.text_field(id, buffer.get_ref(), "Type and press Enter");
            if field.submitted {
                buffer.with_str(|text| SENT_TEXT.set(text));
                buffer.clear();
            }
        }
        if ui.button(FOCUS_FIELD, "Focus", Variant::Secondary).clicked {
            ui.request_focus(id_idx(FIELD_ID_NAME, 0));
        }
    });
    let sent = Style::new().id(SENT).font(14).text_color(theme.text_muted);
    SENT_TEXT.with_str(|text| ui.text(sent, text));
    let notes = ui.style_text_area(NOTES).h(NOTES_HEIGHT);
    ui.text_input(notes, NOTES_TEXT.get_ref(), "Notes, up to 1 MB");
}

fn write_telemetry(ui: &mut Ui, tick: u32) {
    let theme = ui.theme;
    let animating = ANIMATE_ON.load(Ordering::Relaxed) != 0;
    if animating {
        ui.request_redraw();
        advance_permille(tick);
    }
    let permille = PERMILLE.load(Ordering::Relaxed);
    let tone = if permille < 600 {
        Tone::Success
    } else if permille < 850 {
        Tone::Warning
    } else {
        Tone::Danger
    };
    ui.container(Style::new().row().gap(24), |ui| {
        ui.container(Style::new().row().center_cross().gap(8), |ui| {
            ui.button(LESS, "-", Variant::Secondary);
            ui.container(Style::new().col().w(PROGRESS_WIDTH), |ui| {
                ui.progress_bar(permille as u16, tone);
            });
            ui.button(MORE, "+", Variant::Secondary);
            let value = Style::new().font(14).text_color(theme.text_muted);
            ui.text(value, (permille, " / ", PERMILLE_MAX));
            ui.toggle(ANIMATE, "Animate", animating);
        });
        ui.container(Style::new().col().gap(4), |ui| {
            ui.kv_row("clicks", CLICKS.load(Ordering::Relaxed));
            let elements = ui.get_element_count();
            ui.kv_row("elements", elements);
        });
    });
}

fn advance_permille(tick: u32) {
    let previous_tick = LAST_ANIMATION_TICK.load(Ordering::Relaxed);
    LAST_ANIMATION_TICK.store(tick, Ordering::Relaxed);
    let step = tick
        .wrapping_sub(previous_tick)
        .min(MAX_ANIMATION_FRAME_STEP);
    let permille = (PERMILLE.load(Ordering::Relaxed) + step) % (PERMILLE_MAX + 1);
    PERMILLE.store(permille, Ordering::Relaxed);
}

fn write_masonry(ui: &mut Ui) {
    let theme = ui.theme;
    ui.container(Style::new().masonry().expand_w().gap(12), |ui| {
        for card in &CARDS {
            let panel = ui.style_panel().col().pad(12).gap(8);
            ui.container(panel.w(CARD_WIDTH).expand_w(), |ui| {
                let title = Style::new().font(16).text_color(theme.text);
                ui.text(title, card.title);
                let line = Style::new().font(14).text_color(theme.text_muted);
                for text in &CARD_LINES[..card.line_count] {
                    ui.text(line.wrap().expand_w(), *text);
                }
            });
        }
    });
}

fn write_picture(ui: &mut Ui) {
    let theme = ui.theme;
    let panel = ui.style_panel().col().pad(12).gap(8);
    ui.container(panel, |ui| {
        let title = Style::new().font(16).text_color(theme.text);
        ui.text(title, "Picture");
        let picture = Style::new()
            .w(PICTURE_WIDTH * PICTURE_SCALE)
            .h(PICTURE_HEIGHT * PICTURE_SCALE);
        ui.rgba_buffer(picture, &PICTURE, PICTURE_WIDTH, PICTURE_HEIGHT);
    });
}

const fn paint_picture() -> [u32; PICTURE_PIXELS] {
    let width = PICTURE_WIDTH as u32;
    let height = PICTURE_HEIGHT as u32;
    let mut pixels = [0; PICTURE_PIXELS];
    let mut index = 0;
    while index < PICTURE_PIXELS {
        let red = (index as u32 % width) * 255 / (width - 1);
        let blue = (index as u32 / width) * 255 / (height - 1);
        pixels[index] = red << 24 | PICTURE_GREEN << 16 | blue << 8 | OPAQUE_ALPHA;
        index += 1;
    }
    pixels
}

fn write_modal(ui: &mut Ui) {
    let theme = ui.theme;
    ui.modal(MODAL_BACKDROP, MODAL_WIDTH, |ui| {
        ui.text(Style::new().font(20).text_color(theme.text), "Modal");
        let body = Style::new().font(14).text_color(theme.text_muted);
        ui.text(body, "Close it here or click outside.");
        ui.button(CLOSE_MODAL, "Close", Variant::Primary);
    });
}

struct Card {
    title: &'static str,
    line_count: usize,
}

nak_main!(render);
