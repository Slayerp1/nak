#![no_std]
#![no_main]

use nak_sdk::{
    Frame, ICON_MENU, Style, TextBuffer, Tone, Ui, Variant, child_id, id, item_id, item_index,
    nak_main, with_alpha,
};

const MENU: u64 = id("menu");
const MENU_BACKDROP: u64 = id("menu_backdrop");
const FILTER: u64 = id("filter");
const NOTES_COLUMN: u64 = id("notes_column");
const CLEAR: u64 = id("clear");
const EVERY_PX: u64 = id("every_px");
const SECTION_ID_NAME: &str = "section";
const SECTIONS: [&str; 4] = ["All", "Ideas", "Work", "Travel"];
const ALL: u32 = 0;
const IDEAS: u32 = 1;
const WORK: u32 = 2;
const TRAVEL: u32 = 3;

// Level 3. The sidebar needs SIDEBAR_W next to the narrowest main column the cards read well in. Both are logical
// pixels this guest knows, so their sum is the width where the sidebar fits. A width the Host computes, such as a
// fit-content, w_permille or cq_* width, has no such sum.
const SIDEBAR_W: u16 = 220;
const CONTENT_MIN_W: u16 = 680;
const BAR_NAV_W: u16 = 560;
const BAR_H: u16 = 56;
const MENU_W: u16 = 240;
const CARD_MIN_W: u16 = 220;
const NOTES_MAX_W: u16 = 900;
const FILTER_MIN_W: u16 = 320;
const FILTER_BYTES: usize = 64;
const BACKDROP_ALPHA: u8 = 0x99;

#[rustfmt::skip]
const NOTES: [Note; 6] = [
    Note::new(IDEAS,  "Paper lanterns",   "A reading light that folds flat and hangs from a curtain rail."),
    Note::new(WORK,   "Quarterly review", "Move the numbers to the first page and keep the charts to three."),
    Note::new(TRAVEL, "Lisbon in May",    "Tram 28 before eight, then the castle while the lanes are still quiet."),
    Note::new(IDEAS,  "Seed library",     "A shelf at the school where neighbours swap tomato and bean seeds."),
    Note::new(WORK,   "Team offsite",     "Two days, one room, no slides. Each team brings one open question."),
    Note::new(TRAVEL, "Night train",      "Vienna to Venice, a couchette with a window on the lake side."),
];

struct Note {
    section: u32,
    title: &'static str,
    body: &'static str,
}

impl Note {
    const fn new(section: u32, title: &'static str, body: &'static str) -> Self {
        Self {
            section,
            title,
            body,
        }
    }
}

#[rustfmt::skip]
struct App {
    section   : u32,
    menu_open : bool,
    every_px  : bool,
    renders   : u32,
    filter    : TextBuffer<FILTER_BYTES>,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    // === Step 1. Read frame input and update app state ===
    app.renders += 1;
    // Sync filter before emitting so live filtering below sees the latest keystroke
    frame.sync_text(FILTER, &mut app.filter);
    apply_click(app, frame.clicked_id());

    // === Step 2. Query viewport ranges and emit the UI tree ===
    // Level 3. Each comparison narrows the widths this frame holds for. Compare in every frame, since a result kept in
    // App records no width and the Host would never run render to update it.
    let has_sidebar = ui.viewport_w().at_least(SIDEBAR_W + CONTENT_MIN_W);
    let has_inline_nav = !has_sidebar && ui.viewport_w().at_least(BAR_NAV_W);
    if has_sidebar || has_inline_nav {
        app.menu_open = false;
    }
    let viewport = app
        .every_px
        .then(|| [ui.viewport_w().every_px(), ui.viewport_h().every_px()]);
    let theme = ui.theme;
    ui.container(Style::new().col().scroll_y().bg(theme.bg), |ui| {
        write_bar(ui, app, has_sidebar, has_inline_nav);
        write_frame_strip(ui, app, has_sidebar, has_inline_nav, viewport);
        ui.container(Style::new().row().expand_w(), |ui| {
            if has_sidebar {
                write_sidebar(ui, app);
            }
            write_notes(ui, app);
        });
        if app.menu_open {
            write_menu(ui, app);
        }
    });
}

fn apply_click(app: &mut App, clicked_id: u64) {
    match clicked_id {
        MENU => app.menu_open = !app.menu_open,
        MENU_BACKDROP => app.menu_open = false,
        CLEAR => app.filter.clear(),
        EVERY_PX => app.every_px = !app.every_px,
        _ => {
            if let Some(section) = item_index(clicked_id, SECTION_ID_NAME)
                && section < SECTIONS.len() as u32
            {
                app.section = section;
                app.menu_open = false;
            }
        }
    }
}

fn write_bar(ui: &mut Ui, app: &App, has_sidebar: bool, has_inline_nav: bool) {
    let theme = ui.theme;
    let bar = Style::new()
        .row()
        .center_cross()
        .expand_w()
        .h(BAR_H)
        .pad_xy(16, 0)
        .gap(12)
        .sticky_y()
        .bg(theme.surface)
        .border_bottom(theme.border, 1);
    ui.container(bar, |ui| {
        ui.text(Style::new().bold().font_size(20), "Field Notes");
        if has_inline_nav {
            let group = ui.style_choice_group().row();
            write_sections(ui, app, group);
        }
        ui.spacer();
        if has_sidebar {
            let count = count_shown(app);
            let noun = if count == 1 { " note" } else { " notes" };
            ui.badge((count, noun), Tone::Neutral);
        } else if !has_inline_nav {
            ui.icon_button(MENU, ICON_MENU, Variant::Ghost);
        }
    });
}

fn write_frame_strip(
    ui: &mut Ui,
    app: &App,
    has_sidebar: bool,
    has_inline_nav: bool,
    viewport: Option<[u16; 2]>,
) {
    let theme = ui.theme;
    let band = match (has_sidebar, has_inline_nav) {
        (true, _) => "Wide",
        (false, true) => "Medium",
        (false, false) => "Narrow",
    };
    let strip = Style::new().col().expand_w().pad_xy(16, 8).gap(4);
    ui.container(strip, |ui| {
        let line = Style::new().row().wrap().center_cross().gap(12);
        ui.container(line, |ui| {
            ui.badge(band, Tone::Info);
            let [w_range, h_range] = ui.valid_ranges();
            write_range(ui, "valid for w ", w_range);
            write_range(ui, "h ", h_range);
            ui.text(Style::new(), ("render() ran ", app.renders));
            if let Some([w, h]) = viewport {
                ui.text(
                    Style::new(),
                    ("viewport ", u32::from(w), " x ", u32::from(h)),
                );
            }
            ui.toggle(EVERY_PX, "Every px", app.every_px);
        });
        let caption = Style::new().wrap().expand_w().text_color(theme.text_muted);
        ui.text(
            caption,
            "Drag the edge of the window inside a band, and the count stays.",
        );
    });
}

fn write_range(ui: &mut Ui, label: &str, [min, end]: [u16; 2]) {
    let text = Style::new();
    match (min, end) {
        (0, 0) => ui.text(text, (label, "any")),
        (min, 0) => ui.text(text, (label, u32::from(min), "..")),
        (min, end) => ui.text(text, (label, u32::from(min), "..", u32::from(end))),
    };
}

fn write_sidebar(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    let sidebar = Style::new()
        .col()
        .w(SIDEBAR_W)
        .expand_h()
        .pad(16)
        .gap(8)
        .border_right(theme.border, 1)
        .radio_group();
    ui.container(sidebar, |ui| {
        for (index, label) in SECTIONS.iter().enumerate() {
            let index = index as u32;
            let count = NOTES
                .iter()
                .filter(|note| is_shown_in(app, note, index))
                .count();
            let selected = index == app.section;
            ui.choice(
                item_id(SECTION_ID_NAME, index),
                (*label, "  ", count as u32),
                selected,
            );
        }
    });
}

fn write_sections(ui: &mut Ui, app: &App, group: Style) {
    ui.container(group, |ui| {
        for (index, label) in SECTIONS.iter().enumerate() {
            let index = index as u32;
            let selected = index == app.section;
            ui.choice(item_id(SECTION_ID_NAME, index), *label, selected);
        }
    });
}

fn write_notes(ui: &mut Ui, app: &mut App) {
    // Level 2. The lengths inside the main column follow its width between 360 and 1000 pixels, with no render. When
    // the sidebar opens at 900, the column loses 220 pixels and its lengths follow. NOTES_MAX_W keeps the cards at
    // three on a line, so six of them fill whole lines.
    let main = Style::new().col().expand_w().cq_track(360, 1000);
    let notes = Style::new()
        .col()
        .expand_w()
        .id(NOTES_COLUMN)
        .max_w(NOTES_MAX_W);
    ui.container(main, |ui| {
        ui.container(notes.cq_pad(16, 28).cq_gap(8, 18), |ui| {
            write_notes_column(ui, app);
        });
    });
}

fn write_notes_column(ui: &mut Ui, app: &mut App) {
    let heading = Style::new().bold().cq_font_size(20, 32);
    ui.text(heading, SECTIONS[app.section as usize]);
    // Level 1. The field and the button share one line while the field keeps FILTER_MIN_W, and stack below it.
    ui.container(Style::new().row_or_col().expand_w().gap(8), |ui| {
        let field = ui.style_text_field(FILTER).expand_w().min_w(FILTER_MIN_W);
        ui.text_input(field, &mut app.filter, "Filter the notes");
        ui.button(CLEAR, "Clear", Variant::Secondary);
    });
    // Level 1. The cards wrap onto as many lines as the width needs, each at least CARD_MIN_W wide.
    let cards = Style::new().row().wrap().expand_w().cq_gap(8, 16);
    ui.container(cards, |ui| {
        for note in NOTES.iter().filter(|note| is_shown(app, note)) {
            write_card(ui, note);
        }
    });
    if count_shown(app) == 0 {
        ui.text(Style::new(), "No note matches the filter.");
    }
}

fn write_card(ui: &mut Ui, note: &Note) {
    let card = ui.style_panel().col().expand_w().gap(6);
    ui.container(card.min_w(CARD_MIN_W).cq_pad(12, 18), |ui| {
        ui.text(Style::new().bold().wrap().expand_w(), note.title);
        ui.badge(SECTIONS[note.section as usize], Tone::Neutral);
        ui.text(Style::new().wrap().expand_w(), note.body);
    });
}

fn write_menu(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    let backdrop = Style::new()
        .overlay()
        .expand_w()
        .expand_h()
        .no_select()
        .bg(with_alpha(theme.bg, BACKDROP_ALPHA))
        .id(MENU_BACKDROP);
    let panel = ui
        .style_panel()
        .col()
        .overlay()
        .anchor_right()
        .w(MENU_W)
        .pad(12)
        .gap(8)
        .id(child_id(MENU_BACKDROP, 1));
    ui.container(backdrop, |ui| {
        ui.container(panel.offset(-12, i32::from(BAR_H)), |ui| {
            write_sections(ui, app, Style::new().col().gap(4));
        });
    });
}

fn is_shown(app: &App, note: &Note) -> bool {
    is_shown_in(app, note, app.section)
}

fn is_shown_in(app: &App, note: &Note, section: u32) -> bool {
    let filter = app.filter.as_str();
    let matches = filter.is_empty()
        || contains_ignoring_case(note.title, filter)
        || contains_ignoring_case(note.body, filter);
    (section == ALL || section == note.section) && matches
}

fn contains_ignoring_case(text: &str, part: &str) -> bool {
    let part = part.as_bytes();
    (text.as_bytes().windows(part.len())).any(|window| window.eq_ignore_ascii_case(part))
}

fn count_shown(app: &App) -> u32 {
    NOTES.iter().filter(|note| is_shown(app, note)).count() as u32
}

nak_main!(
    render,
    state: App = App {
        section: ALL,
        menu_open: false,
        every_px: false,
        renders: 0,
        filter: TextBuffer::new(),
    },
    title = "Field Notes"
);
