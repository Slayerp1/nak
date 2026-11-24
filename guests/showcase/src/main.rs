#![no_std]
#![no_main]

use nak_sdk::{
    Frame, ICON_CLOSE, ICON_DEVTOOLS, ICON_MENU, ICON_MINUS, ICON_NEW_VIEW, ICON_PLUS, ICON_RELOAD,
    ICON_SPLIT, ICON_WARNING, Paint, Style, TextBuffer, Tone, Ui, Variant, clicked_item,
    find_watch, id, item_id, nak_main,
};

const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const SECTION_ID_NAME: &str = "section";
const SECTION_LABELS: [&str; 8] = [
    "All",
    "Controls",
    "Telemetry",
    "Masonry",
    "Canvas",
    "Text",
    "Fluid",
    "Scroll",
];
const ALL: u32 = 0;
const CONTROLS: u32 = 1;
const TELEMETRY: u32 = 2;
const MASONRY: u32 = 3;
const CANVAS_SECTION: u32 = 4;
const TEXT_SECTION: u32 = 5;
const FLUID: u32 = 6;
const SCROLL_SECTION: u32 = 7;
const TEXT_SIZES: [u32; 8] = [12, 14, 16, 20, 24, 32, 40, 48];
const BASELINE_SIZES: [u32; 3] = [14, 24, 40];
const SMALLER: u64 = id("smaller");
const LARGER: u64 = id("larger");
const MUCH_SMALLER: u64 = id("much_smaller");
const MUCH_LARGER: u64 = id("much_larger");
const SAMPLE_STYLE_ID_NAME: &str = "sample_style";
const FIRST_SAMPLE_PX: u16 = 16;
const MAX_SAMPLE_PX: u16 = 1023;
const SAMPLE_PX_STEP: u16 = 10;
#[rustfmt::skip]
const SAMPLE_STYLES: [SampleStyle; 5] = [
    SampleStyle { label: "Bold",          apply: Style::bold },
    SampleStyle { label: "Italic",        apply: Style::italic },
    SampleStyle { label: "Mono",          apply: Style::mono },
    SampleStyle { label: "Underline",     apply: Style::underline },
    SampleStyle { label: "Strikethrough", apply: Style::strikethrough },
];
const SAMPLE_TEXT: &str = "Η γρήγορη καφέ αλεπού πηδά πάνω από τον τεμπέλη σκύλο. The quick brown fox jumps over the lazy dog. 0123456789 Съешь же ещё этих мягких французских булок. 敏捷的棕色狐狸跳过了懒狗。 素早い茶色の狐がのろまな犬を飛び越える。 빠른 갈색 여우가 게으른 개를 뛰어넘는다. € ∑ ∮ ⊕ ℵ ← → ↑ ↓ ⇄";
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
const ROOT: u64 = id("root");
const CANVAS: u64 = id("canvas");
const PRIMARY: u64 = id("primary");
const SECONDARY: u64 = id("secondary");
const GHOST: u64 = id("ghost");
const HOVER_CARD: u64 = id("hover_card");
const CARD_BUTTON: u64 = id("card_button");
const WARNING_TOGGLE: u64 = id("warning_toggle");
const DANGER_TOGGLE: u64 = id("danger_toggle");
const CHECKBOX: u64 = id("checkbox");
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
const FIELD_COUNT: usize = 2;
const NOTES: u64 = id("notes");
const NOTES_BYTES: usize = 1024 * 1024;
const FIRST_PERMILLE: u32 = 400;
const NOTES_HEIGHT: u16 = 96;
const MODAL_WIDTH: u16 = 360;
const PERMILLE_STEP: u32 = 100;
const PERMILLE_MAX: u32 = 1000;
const ANIMATION_STEP_US: u64 = 2_000;
const MAX_ANIMATION_FRAME_STEP: u32 = 50;
const PROGRESS_WIDTH: u16 = 240;
const PERMILLE_TEXT_WIDTH: u16 = 96;
const CARD_WIDTH: u16 = 220;
#[rustfmt::skip]
const CARDS: [Card; 6] = [
    Card { title: "Card 1", line_count: 1 },
    Card { title: "Card 2", line_count: 5 },
    Card { title: "Card 3", line_count: 2 },
    Card { title: "Card 4", line_count: 4 },
    Card { title: "Card 5", line_count: 3 },
    Card { title: "Card 6", line_count: 1 },

];
const CARD_LINES: [&str; 5] = [
    "Each card goes to the shortest column.",
    "The Host places it from the heights.",
    "A resize reflows the columns.",
    "The cards differ in height.",
    "Heights come from the text.",
];
const PICTURE_WIDTH: u16 = 32;
const PICTURE_HEIGHT: u16 = 20;
const PICTURE_PIXELS: usize = PICTURE_WIDTH as usize * PICTURE_HEIGHT as usize;
const PICTURE_SCALE: u16 = 5;
const PICTURE_GREEN: u32 = 0x60;
const OPAQUE_ALPHA: u32 = 0xFF;
const CANVAS_HEIGHT: u16 = 64;
const MAX_CANVAS_WIDTH: u16 = 2048;
// The box is in logical pixels and the buffer in device pixels, so the canvas paints one pixel of the screen per pixel up
// to 200 % in height
const MAX_CANVAS_BUFFER_WIDTH: u16 = 2560;
const MAX_CANVAS_BUFFER_HEIGHT: u16 = 128;
const CANVAS_PIXELS: usize = MAX_CANVAS_BUFFER_WIDTH as usize * MAX_CANVAS_BUFFER_HEIGHT as usize;
const CANVAS_LINE_STEP: u32 = 16;
const WHITE: u32 = 0xFFFF_FFFF;
const FLUID_PAGE: u8 = 1;
const FLUID_FLOOR: u16 = 320;
const FLUID_CEIL: u16 = 2560;
const FLUID_PADDING: [u16; 2] = [12, 72];
const FLUID_GAP: [u16; 2] = [6, 36];
const FLUID_RADIUS: [u16; 2] = [4, 48];
const FLUID_TITLE_PX: [u16; 2] = [20, 80];
const FLUID_BODY_PX: [u16; 2] = [14, 32];
const FLUID_CIRCLE_PX: [u16; 2] = [32, 160];
const FLUID_BOX_FLOOR: u16 = 240;
const FLUID_BOX_CEIL: u16 = 960;
const FLUID_NOTE_PX: [u16; 2] = [14, 32];
const FLUID_FIXED_NOTE_PX: u16 = 20;
const FLUID_BODY: &str = "Resize the window or a view, or drag the divider of a split. The padding, the gap, the corners, the circle, the title and this text follow the width of the pane.";
const FLUID_BOX_NOTE: &str = "The size of this line follows the width of this box.";
const FLUID_PAGE_NOTE: &str = "The size of this line follows the width of the pane.";
const FLUID_INVERSE_NOTE: &str = "The size of this line shrinks as the pane grows.";
const FLUID_FIXED_NOTE: &str = "This line keeps its size.";
const CARD_LIST: u64 = id("card_list");
const SIDEBAR: u64 = id("sidebar");
const MAIN_LIST: u64 = id("main_list");
const DETAIL: u64 = id("detail");
const OUTER_LIST: u64 = id("outer_list");
const INNER_LIST: u64 = id("inner_list");
const LOG: u64 = id("log");
const STRIP: u64 = id("strip");
const SCROLL_TITLE_PX: u16 = 20;
const SCROLL_ROW_PAD: u16 = 6;
const SCROLL_CARD_MAX_H: u16 = 400;
const SCROLL_CARD_ROWS: u32 = 50;
const PANES_H: u16 = 500;
const SIDEBAR_W: u16 = 200;
const DETAIL_W: u16 = 360;
const SIDEBAR_ROWS: u32 = 30;
const MAIN_ROWS: u32 = 60;
const DETAIL_PARAGRAPHS: u32 = 12;
const DETAIL_PARAGRAPH: &str = ". The detail pane scrolls apart from the sidebar and the main list, each with the wheel, the keys and its own scrollbar.";
const NESTED_W: u16 = 360;
const OUTER_LIST_H: u16 = 360;
const INNER_LIST_H: u16 = 160;
const OUTER_ROWS: u32 = 16;
const INNER_AT_ROW: u32 = 4;
const INNER_ROWS: u32 = 20;
const LOG_W: u16 = 560;
const LOG_H: u16 = 240;
const LOG_LINES: usize = 40;
const LOG_PREFIX: &[u8] = b"Entry ";
const LOG_SUFFIX: &[u8] = b"  This log is one text element that scrolls inside its box.";
const LOG_LINE_BYTES: usize = LOG_PREFIX.len() + 2 + LOG_SUFFIX.len() + 1;
const LOG_BYTES: [u8; LOG_LINES * LOG_LINE_BYTES - 1] = write_log();
const LOG_TEXT: &str = match core::str::from_utf8(&LOG_BYTES) {
    Ok(text) => text,
    Err(_) => "",
};
const STRIP_W: u16 = 280;
const STRIP_H: u16 = 160;
const STRIP_ROWS: u32 = 20;

static PICTURE: [u32; PICTURE_PIXELS] = paint_picture();
// @PERF The App starts all zeros and takes its first values in the first frame, because one other value puts the whole App
// with its 1 MB of notes into the .data of the .nak
#[rustfmt::skip]
struct App {
    section             : u32,
    clicks              : u32,
    warning_on          : bool,
    danger_on           : bool,
    checked             : bool,
    permille            : u32,
    animate_on          : bool,
    last_animation_tick : u32,
    modal_open          : bool,
    sent                : TextBuffer<FIELD_BYTES>,
    fields              : [TextBuffer<FIELD_BYTES>; FIELD_COUNT],
    notes               : TextBuffer<NOTES_BYTES>,
    canvas              : [u32; CANVAS_PIXELS],
    canvas_size         : [u16; 2],
    sample_px           : u16,
    sample_styles       : [bool; SAMPLE_STYLES.len()],
}

#[cold]
#[inline(never)]
fn init(app: &mut App) {
    app.permille = FIRST_PERMILLE;
    app.sample_px = FIRST_SAMPLE_PX;
}

fn render(ui: &mut Ui, frame: &Frame, app: &mut App) {
    if frame.is_first_frame() {
        init(app);
    }
    let tick = (frame.timestamp_us / ANIMATION_STEP_US) as u32;
    apply_click(app, frame.clicked_id, tick);
    let section = app.section;
    let root = Style::new().col().scroll_y().bg(ui.theme.bg);
    let root = if is_shown(section, CANVAS_SECTION) {
        root.id(ROOT).watch()
    } else {
        root
    };
    ui.container(root, |ui| {
        let page = Style::new().col().expand_w().pad(16).gap(12);
        ui.container(page, |ui| {
            write_bar(ui, section);
            if is_shown(section, CONTROLS) {
                write_controls(ui, app);
            }
            if is_shown(section, TELEMETRY) {
                write_telemetry(ui, app, tick);
            }
            if is_shown(section, TEXT_SECTION) {
                ui.container(Style::new().row().wrap().gap(12), |ui| {
                    write_text(ui);
                    write_sample(ui, app);
                });
            }
            if is_shown(section, FLUID) {
                write_fluid(ui);
            }
            if is_shown(section, MASONRY) {
                write_masonry(ui);
                write_picture(ui);
            }
            if is_shown(section, CANVAS_SECTION) {
                write_canvas(ui, frame, app);
            }
            if is_shown(section, SCROLL_SECTION) {
                write_scroll(ui);
            }
        });
        if app.modal_open {
            write_modal(ui);
        }
    });
}

fn apply_click(app: &mut App, clicked_id: u64, tick: u32) {
    match clicked_id {
        PRIMARY | SECONDARY | GHOST | CARD_BUTTON => app.clicks += 1,
        WARNING_TOGGLE => app.warning_on = !app.warning_on,
        DANGER_TOGGLE => app.danger_on = !app.danger_on,
        CHECKBOX => app.checked = !app.checked,
        ANIMATE => {
            app.animate_on = !app.animate_on;
            app.last_animation_tick = tick;
        }
        DISMISS_WARNING => app.warning_on = false,
        DISMISS_DANGER => app.danger_on = false,
        LESS => app.permille = app.permille.saturating_sub(PERMILLE_STEP),
        MORE => app.permille = (app.permille + PERMILLE_STEP).min(PERMILLE_MAX),
        SMALLER => app.sample_px = app.sample_px.saturating_sub(1).max(1),
        LARGER => app.sample_px = (app.sample_px + 1).min(MAX_SAMPLE_PX),
        MUCH_SMALLER => app.sample_px = app.sample_px.saturating_sub(SAMPLE_PX_STEP).max(1),
        MUCH_LARGER => app.sample_px = (app.sample_px + SAMPLE_PX_STEP).min(MAX_SAMPLE_PX),
        OPEN_MODAL => app.modal_open = true,
        CLOSE_MODAL | MODAL_BACKDROP => app.modal_open = false,
        _ => {
            if let Some(section) = clicked_item(clicked_id, SECTION_ID_NAME)
                && section < SECTION_LABELS.len() as u32
            {
                app.section = section;
            }
            if let Some(index) = clicked_item(clicked_id, SAMPLE_STYLE_ID_NAME)
                && let Some(on) = app.sample_styles.get_mut(index as usize)
            {
                *on = !*on;
            }
        }
    }
}

fn is_shown(section: u32, wanted: u32) -> bool {
    section == ALL || section == wanted
}

fn write_bar(ui: &mut Ui, section: u32) {
    ui.container(Style::new().row().center_cross().expand_w().gap(8), |ui| {
        ui.text(Style::new().font_size(20), "Showcase");
        ui.badge(VERSION, Tone::Info);
        ui.container(ui.style_choice_group(), |ui| {
            for (index, label) in SECTION_LABELS.iter().enumerate() {
                let index = index as u32;
                ui.choice(item_id(SECTION_ID_NAME, index), label, index == section);
            }
        });
        ui.spacer();
        ui.button(OPEN_MODAL, "Open Modal", Variant::Primary);
    });
}

fn write_controls(ui: &mut Ui, app: &mut App) {
    ui.container(Style::new().row().center_cross().gap(8), |ui| {
        ui.button(PRIMARY, "Primary", Variant::Primary);
        ui.button(SECONDARY, "Secondary", Variant::Secondary);
        ui.button(GHOST, "Ghost", Variant::Ghost);
    });
    ui.separator();
    ui.container(Style::new().row().gap(4), |ui| {
        for (index, icon) in ICONS.iter().enumerate() {
            ui.icon_button(item_id(ICON_ID_NAME, index as u32), *icon, Variant::Ghost);
        }
    });
    ui.separator();
    ui.toggle(WARNING_TOGGLE, "Warning banner", app.warning_on);
    if app.warning_on {
        ui.banner(Tone::Warning, "A warning raised by the guest.", |ui| {
            ui.button(DISMISS_WARNING, "Dismiss", Variant::Secondary);
        });
    }
    ui.toggle(DANGER_TOGGLE, "Danger banner", app.danger_on);
    if app.danger_on {
        ui.banner(Tone::Danger, "A failure reported by the guest.", |ui| {
            ui.button(DISMISS_DANGER, "Dismiss", Variant::Secondary);
        });
    }
    ui.checkbox(CHECKBOX, "Checkbox", app.checked);
    ui.separator();
    write_fields(ui, app);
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
        let line = Style::new().text_color(theme.text_muted);
        ui.text(line, "The Host paints this card under the pointer.");
        ui.button(CARD_BUTTON, "Press", Variant::Primary);
    });
}

fn write_fields(ui: &mut Ui, app: &mut App) {
    ui.container(Style::new().row().center_cross().expand_w().gap(8), |ui| {
        for index in 0..FIELD_COUNT {
            let id = item_id(FIELD_ID_NAME, index as u32);
            let field = ui.text_field(id, &mut app.fields[index], "Type and press Enter");
            if field.submitted {
                app.sent.set(app.fields[index].as_str());
                app.fields[index].clear();
            }
        }
        if ui.button(FOCUS_FIELD, "Focus", Variant::Secondary).clicked {
            ui.request_focus(item_id(FIELD_ID_NAME, 0));
        }
    });
    let sent = Style::new().id(SENT);
    ui.text(sent, &app.sent);
    let notes = ui.style_text_area(NOTES).h(NOTES_HEIGHT);
    ui.text_input(notes, &mut app.notes, "Notes, up to 1 MB");
}

fn write_telemetry(ui: &mut Ui, app: &mut App, tick: u32) {
    let animating = app.animate_on;
    if animating {
        ui.request_redraw();
        advance_permille(app, tick);
    }
    let permille = app.permille;
    let tone = if permille < 600 {
        Tone::Success
    } else if permille < 850 {
        Tone::Warning
    } else {
        Tone::Danger
    };
    ui.container(Style::new().row().expand_w().gap(24), |ui| {
        ui.container(Style::new().row().center_cross().gap(8), |ui| {
            ui.icon_button(LESS, ICON_MINUS, Variant::Secondary);
            ui.container(Style::new().col().w(PROGRESS_WIDTH), |ui| {
                ui.progress_bar(permille as u16, tone);
            });
            ui.icon_button(MORE, ICON_PLUS, Variant::Secondary);
            ui.container(Style::new().row().end_main().w(PERMILLE_TEXT_WIDTH), |ui| {
                ui.text(Style::new(), (permille, " / ", PERMILLE_MAX));
            });
            ui.toggle(ANIMATE, "Animate", animating);
        });
        ui.container(Style::new().col().expand_w().gap(4), |ui| {
            write_stat_row(ui, "clicks", app.clicks);
            let elements = ui.element_count();
            write_stat_row(ui, "elements", elements);
        });
    });
}

fn write_stat_row(ui: &mut Ui, label: &str, value: u32) {
    let theme = ui.theme;
    ui.container(Style::new().row().expand_w().gap(8), |ui| {
        let key_style = Style::new().w(120).text_color(theme.text_muted);
        ui.text(key_style, label);
        let value_style = Style::new().wrap().expand_w();
        ui.text(value_style, value);
    });
}

fn advance_permille(app: &mut App, tick: u32) {
    let step = tick
        .wrapping_sub(app.last_animation_tick)
        .min(MAX_ANIMATION_FRAME_STEP);
    app.last_animation_tick = tick;
    app.permille = (app.permille + step) % (PERMILLE_MAX + 1);
}

fn write_masonry(ui: &mut Ui) {
    let theme = ui.theme;
    ui.container(Style::new().masonry().expand_w().gap(12), |ui| {
        for card in &CARDS {
            let panel = ui.style_panel().col().pad(12).gap(8);
            ui.container(panel.w(CARD_WIDTH).expand_w(), |ui| {
                let title = Style::new();
                ui.text(title, card.title);
                let line = Style::new().text_color(theme.text_muted);
                for text in &CARD_LINES[..card.line_count] {
                    ui.text(line.wrap().expand_w(), *text);
                }
            });
        }
    });
}

fn write_text(ui: &mut Ui) {
    let panel = ui.style_panel().col().pad(12).gap(12);
    ui.container(panel, |ui| {
        let text = Style::new();
        ui.text(text, "Text");
        ui.container(Style::new().row().wrap().baseline_cross().gap(16), |ui| {
            for px in TEXT_SIZES {
                ui.text(text.font_size(px as u16), (px, " px"));
            }
        });
        let body = text;
        ui.container(Style::new().row().wrap().gap(16), |ui| {
            ui.text(body.bold(), "Bold");
            ui.text(body.italic(), "Italic");
            ui.text(body.mono(), "Mono 0123456789");
            ui.text(body.underline(), "Underline");
            ui.text(body.strikethrough(), "Strikethrough");
        });
        ui.container(Style::new().row().baseline_cross().gap(8), |ui| {
            for px in BASELINE_SIZES {
                ui.text(text.font_size(px as u16), "Baseline");
            }
        });
    });
}

fn write_sample(ui: &mut Ui, app: &App) {
    let panel = ui.style_panel().col().pad(12).gap(12);
    ui.container(panel, |ui| {
        ui.container(Style::new().row().center_cross().gap(8), |ui| {
            ui.button(MUCH_SMALLER, "-10", Variant::Secondary);
            ui.icon_button(SMALLER, ICON_MINUS, Variant::Secondary);
            let value = Style::new().w(80);
            ui.text(value, (u32::from(app.sample_px), " px"));
            ui.icon_button(LARGER, ICON_PLUS, Variant::Secondary);
            ui.button(MUCH_LARGER, "+10", Variant::Secondary);
        });
        ui.container(Style::new().row().wrap().gap(16), |ui| {
            for (index, style) in SAMPLE_STYLES.iter().enumerate() {
                let id = item_id(SAMPLE_STYLE_ID_NAME, index as u32);
                ui.toggle(id, style.label, app.sample_styles[index]);
            }
        });
        let mut sample = Style::new().font_size(app.sample_px);
        for (style, on) in SAMPLE_STYLES.iter().zip(app.sample_styles) {
            if on {
                sample = (style.apply)(sample);
            }
        }
        ui.text(sample.wrap().expand_w(), SAMPLE_TEXT);
    });
}

fn write_picture(ui: &mut Ui) {
    let panel = ui.style_panel().col().pad(12).gap(8);
    ui.container(panel, |ui| {
        let title = Style::new();
        ui.text(title, "Picture");
        let picture = Style::new()
            .w(PICTURE_WIDTH * PICTURE_SCALE)
            .h(PICTURE_HEIGHT * PICTURE_SCALE);
        ui.pixels(picture, &PICTURE, PICTURE_WIDTH, PICTURE_HEIGHT);
    });
}

fn write_canvas(ui: &mut Ui, frame: &Frame, app: &mut App) {
    let [view_w, view_h] = find_watch(frame, ROOT).map_or([0, 0], |entry| [entry.w, entry.h]);
    let size = find_watch(frame, CANVAS).map_or([1, 1], |entry| {
        [
            entry.dev_inner_w.clamp(1, MAX_CANVAS_BUFFER_WIDTH),
            entry.dev_inner_h.clamp(1, MAX_CANVAS_BUFFER_HEIGHT),
        ]
    });
    if size != app.canvas_size {
        app.canvas_size = size;
        paint_canvas(&mut app.canvas, size);
    }
    let [w, h] = size;
    let panel = ui.style_panel().col().expand_w().pad(12).gap(8);
    ui.container(panel, |ui| {
        let text = Style::new();
        ui.text(text, "Canvas");
        ui.text(text, ("View ", view_w, " x ", view_h));
        ui.text(text, (u32::from(w), " x ", u32::from(h), " device pixels"));
        let canvas = Style::new().id(CANVAS).watch().expand_w().h(CANVAS_HEIGHT);
        let canvas = canvas.max_w(MAX_CANVAS_WIDTH);
        ui.pixels(canvas, &app.canvas[..usize::from(w) * usize::from(h)], w, h);
    });
}

fn paint_canvas(canvas: &mut [u32], [w, h]: [u16; 2]) {
    let [w, h] = [u32::from(w), u32::from(h)];
    for y in 0..h {
        for x in 0..w {
            canvas[(y * w + x) as usize] = if x % CANVAS_LINE_STEP == 0 {
                WHITE
            } else {
                calculate_gradient_pixel(x, y, w, h)
            };
        }
    }
}

const fn paint_picture() -> [u32; PICTURE_PIXELS] {
    let width = PICTURE_WIDTH as u32;
    let height = PICTURE_HEIGHT as u32;
    let mut pixels = [0; PICTURE_PIXELS];
    let mut index = 0;
    while index < PICTURE_PIXELS {
        let [x, y] = [index as u32 % width, index as u32 / width];
        pixels[index] = calculate_gradient_pixel(x, y, width, height);
        index += 1;
    }
    pixels
}

const fn write_log() -> [u8; LOG_LINES * LOG_LINE_BYTES - 1] {
    let mut bytes = [b'\n'; LOG_LINES * LOG_LINE_BYTES - 1];
    let mut line = 0;
    while line < LOG_LINES {
        let start = line * LOG_LINE_BYTES;
        let number = line + 1;
        copy_bytes(&mut bytes, start, LOG_PREFIX);
        let digits = start + LOG_PREFIX.len();
        bytes[digits] = b'0' + (number / 10) as u8;
        bytes[digits + 1] = b'0' + (number % 10) as u8;
        copy_bytes(&mut bytes, digits + 2, LOG_SUFFIX);
        line += 1;
    }
    bytes
}

const fn copy_bytes(bytes: &mut [u8], start: usize, source: &[u8]) {
    let mut index = 0;
    while index < source.len() {
        bytes[start + index] = source[index];
        index += 1;
    }
}

const fn calculate_gradient_pixel(x: u32, y: u32, w: u32, h: u32) -> u32 {
    let red = x * 255 / if w > 1 { w - 1 } else { 1 };
    let blue = y * 255 / if h > 1 { h - 1 } else { 1 };
    red << 24 | PICTURE_GREEN << 16 | blue << 8 | OPAQUE_ALPHA
}

fn write_fluid(ui: &mut Ui) {
    let theme = ui.theme;
    let [pad_floor, pad] = FLUID_PADDING;
    let [gap_floor, gap] = FLUID_GAP;
    let [radius_floor, radius] = FLUID_RADIUS;
    let page = Style::new()
        .col()
        .expand_w()
        .cq_track(FLUID_FLOOR, FLUID_CEIL);
    ui.container(page.cq_name(FLUID_PAGE), |ui| {
        let card = ui.style_panel().col().expand_w();
        let card = card
            .cq_pad(pad_floor, pad)
            .cq_gap(gap_floor, gap)
            .cq_radius(radius_floor, radius);
        ui.container(card, |ui| {
            let heading = Style::new().row().center_cross();
            ui.container(heading.cq_gap(gap_floor, gap), |ui| {
                let [circle_floor, circle] = FLUID_CIRCLE_PX;
                let fluid = Style::new().bg(theme.primary);
                let fluid = fluid.cq_w(circle_floor, circle).cq_h(circle_floor, circle);
                ui.element(fluid.cq_radius(circle_floor / 2, circle / 2));
                let [title_floor, title] = FLUID_TITLE_PX;
                let title = Style::new().bold().cq_font_size(title_floor, title);
                ui.text(title, "Fluid");
            });
            let [body_floor, body] = FLUID_BODY_PX;
            let text = Style::new().text_color(theme.text_muted).wrap().expand_w();
            ui.text(text.cq_font_size(body_floor, body), FLUID_BODY);
            let fluid_box = Style::new().col().expand_w();
            let fluid_box = fluid_box.bg(theme.bg).border(theme.surface_active, 1);
            let fluid_box = fluid_box.pad(pad_floor).gap(gap_floor).radius(radius_floor);
            let fluid_box = fluid_box.max_w(FLUID_BOX_CEIL);
            ui.container(fluid_box.cq_track(FLUID_BOX_FLOOR, FLUID_BOX_CEIL), |ui| {
                let [note_floor, note_px] = FLUID_NOTE_PX;
                let line = Style::new().wrap().expand_w();
                let note = line.cq_font_size(note_floor, note_px);
                ui.text(note, FLUID_BOX_NOTE);
                ui.text(note.cq_of(FLUID_PAGE), FLUID_PAGE_NOTE);
                let inverse = line.cq_font_size(note_px, note_floor).cq_of(FLUID_PAGE);
                ui.text(inverse, FLUID_INVERSE_NOTE);
                ui.text(line.font_size(FLUID_FIXED_NOTE_PX), FLUID_FIXED_NOTE);
            });
        });
    });
}

fn write_scroll(ui: &mut Ui) {
    let theme = ui.theme;
    let title = Style::new().font_size(SCROLL_TITLE_PX);
    let note = Style::new().text_color(theme.text_muted).wrap().expand_w();
    let row = Style::new().pad(SCROLL_ROW_PAD);
    let card = ui.style_panel().col().expand_w().pad(12).gap(8);
    ui.container(card.max_h(SCROLL_CARD_MAX_H), |ui| {
        ui.text(title, "A card of at most 400 px");
        ui.text(note, "The list takes the height the card has left.");
        let list = Style::new().col().expand_h().scroll_y();
        ui.container(list.id(CARD_LIST), |ui| {
            for number in 1..=SCROLL_CARD_ROWS {
                ui.text(row, ("Row ", number));
            }
        });
    });
    ui.container(Style::new().row().expand_w().h(PANES_H).gap(12), |ui| {
        let pane = ui.style_panel().col().pad(8).gap(4).expand_h().scroll_y();
        ui.container(pane.w(SIDEBAR_W).id(SIDEBAR), |ui| {
            for number in 1..=SIDEBAR_ROWS {
                ui.text(row, ("Folder ", number));
            }
        });
        ui.container(pane.expand_w().id(MAIN_LIST), |ui| {
            for number in 1..=MAIN_ROWS {
                ui.text(row, ("Message ", number, " of ", MAIN_ROWS));
            }
        });
        ui.container(pane.w(DETAIL_W).id(DETAIL), |ui| {
            let paragraph = row.wrap().expand_w();
            for number in 1..=DETAIL_PARAGRAPHS {
                ui.text(paragraph, ("Paragraph ", number, DETAIL_PARAGRAPH));
            }
        });
    });
    ui.container(Style::new().row().wrap().expand_w().gap(12), |ui| {
        write_nested_lists(ui, title, row);
        let log_box = ui.style_panel().col().pad(12).gap(8);
        ui.container(log_box, |ui| {
            ui.text(title, "Log");
            let log = Style::new().mono().w(LOG_W).h(LOG_H).pad(8);
            let log = log.bg(theme.bg).border(theme.border, 1).scroll_y().id(LOG);
            ui.text(log, LOG_TEXT);
        });
        let strip_box = ui.style_panel().col().w(STRIP_W).pad(12).gap(8);
        ui.container(strip_box, |ui| {
            ui.text(title, "No scrollbar");
            ui.text(note, "The wheel and the keys still scroll this strip.");
            let strip = Style::new().col().h(STRIP_H).bg(theme.bg);
            let strip = strip.border(theme.border, 1).scroll_y().hide_scrollbar();
            ui.container(strip.id(STRIP), |ui| {
                for number in 1..=STRIP_ROWS {
                    ui.text(row, ("Item ", number));
                }
            });
        });
    });
}

fn write_nested_lists(ui: &mut Ui, title: Style, row: Style) {
    let theme = ui.theme;
    let nested = ui.style_panel().col().w(NESTED_W).pad(12).gap(8);
    ui.container(nested, |ui| {
        ui.text(title, "A list inside a list");
        let outer = Style::new().col().h(OUTER_LIST_H).bg(theme.bg);
        let outer = outer.border(theme.border, 1).scroll_y();
        ui.container(outer.id(OUTER_LIST), |ui| {
            for number in 1..=OUTER_ROWS {
                ui.text(row, ("Outer row ", number));
                if number == INNER_AT_ROW {
                    let inner = Style::new().col().h(INNER_LIST_H).bg(theme.surface);
                    let inner = inner.border(theme.primary, 1).scroll_y().id(INNER_LIST);
                    ui.container(inner, |ui| {
                        for number in 1..=INNER_ROWS {
                            ui.text(row, ("Inner row ", number));
                        }
                    });
                }
            }
        });
    });
}

fn write_modal(ui: &mut Ui) {
    let theme = ui.theme;
    ui.modal(MODAL_BACKDROP, MODAL_WIDTH, |ui| {
        ui.text(Style::new().font_size(20), "Modal");
        let body = Style::new().text_color(theme.text_muted);
        ui.text(body, "Close it here or click outside.");
        ui.button(CLOSE_MODAL, "Close", Variant::Primary);
    });
}

struct Card {
    title: &'static str,
    line_count: usize,
}

struct SampleStyle {
    label: &'static str,
    apply: fn(Style) -> Style,
}

nak_main!(
    render,
    state: App = App {
        section: ALL,
        clicks: 0,
        warning_on: false,
        danger_on: false,
        checked: false,
        permille: 0,
        animate_on: false,
        last_animation_tick: 0,
        modal_open: false,
        sent: TextBuffer::new(),
        fields: [const { TextBuffer::new() }; FIELD_COUNT],
        notes: TextBuffer::new(),
        canvas: [0; CANVAS_PIXELS],
        canvas_size: [0; 2],
        sample_px: 0,
        sample_styles: [false; SAMPLE_STYLES.len()],
    },
    title = "Showcase"
);
