#![no_std]
#![no_main]

use nak_sdk::{
    ButtonState, Cursor, DISABLED_ID, Frame, ICON_FONT_SIZE, POINTER_ACTION_DOWN, POINTER_BUTTON_SECONDARY, Paint,
    Palette, ScrollAlign, Style, TextBuffer, Tone, Ui, Variant, VirtualList, VirtualRows, hex, icon, id, item_id,
    item_index, nak_main, oklch, rgb, to_pixel,
};

const VERSION: &str = concat!("v", env!("CARGO_PKG_VERSION"));
const SECTION_ID_NAME: &str = "section";
const SECTION_LABELS: [&str; 9] = [
    "All",
    "Controls",
    "Telemetry",
    "Layout",
    "Canvas",
    "Gallery",
    "Text",
    "Fluid",
    "Scroll",
];
const SECTION_IDS: [u64; 9] = [
    id("all"),
    id("controls"),
    id("telemetry"),
    id("layout"),
    id("canvas"),
    id("gallery"),
    id("text"),
    id("fluid"),
    id("scroll"),
];
const SECTION_ROUTE_BYTES: usize = {
    let mut longest = 0;
    let mut at = 0;
    while at < SECTION_LABELS.len() {
        if SECTION_LABELS[at].len() > longest {
            longest = SECTION_LABELS[at].len();
        }
        at += 1;
    }
    1 + longest
};
const SECTION_RULE_PX: u16 = 14;
const SECTION_GAP: u16 = 12;
const SECTION_PAD: u16 = 16;
const ALL: u32 = 0;
const CONTROLS: u32 = 1;
const TELEMETRY: u32 = 2;
const LAYOUT: u32 = 3;
const CANVAS_SECTION: u32 = 4;
const GALLERY: u32 = 5;
const TEXT_SECTION: u32 = 6;
const FLUID: u32 = 7;
const SCROLL_SECTION: u32 = 8;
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
    icon::CLOSE,
    icon::MENU,
    icon::RELOAD,
    icon::SPLIT,
    icon::DEVTOOLS,
    icon::WARNING,
    icon::NEW_VIEW,
];
const CANVAS: u64 = id("wave_canvas");
const PICTURE: u64 = id("picture");
const PROGRESS: u64 = id("progress");
const FLUID_CARD: u64 = id("fluid_card");
const PRIMARY: u64 = id("primary");
const SECONDARY: u64 = id("secondary");
const GHOST: u64 = id("ghost");
const SAVE: u64 = id("save");
const SYNC: u64 = id("sync");
const STATE_ID_NAME: &str = "button_state";
#[rustfmt::skip]
const BUTTON_STATES: [ButtonStateChoice; 3] = [
    ButtonStateChoice { label: "Ready",   state: ButtonState::Ready },
    ButtonStateChoice { label: "Busy",    state: ButtonState::Busy },
    ButtonStateChoice { label: "Success", state: ButtonState::Success },
];
const SIZE_ID_NAME: &str = "size";
const SIZE_LABELS: [&str; 3] = ["Small", "Medium", "Large"];
const SLIDER: u64 = id("slider");
const SLIDER_WIDTH: u16 = 240;
const FIRST_SLIDER_PERMILLE: u16 = 300;
const DISABLED_SLIDER_PERMILLE: u16 = 600;
const DISCLOSURE: u64 = id("disclosure");
const DISCLOSURE_CARD_WIDTH: u16 = 320;
const TEXT_CARD_WIDTH: u16 = 240;
const TWO_LINES_HEIGHT: u16 = 40;
const LINK: u64 = id("link");
const SWATCH_SIZE: u16 = 32;
#[rustfmt::skip]
const SWATCHES: [Swatch; 6] = [
    Swatch { label: "rgb",   color: rgb(0xF3, 0x8B, 0xA8) },
    Swatch { label: "hex",   color: hex("#A6E3A1") },
    Swatch { label: "oklch", color: oklch!(0.4, 0.15, 250.0) },
    Swatch { label: "oklch", color: oklch!(0.55, 0.15, 250.0) },
    Swatch { label: "oklch", color: oklch!(0.7, 0.15, 250.0) },
    Swatch { label: "oklch", color: oklch!(0.85, 0.15, 250.0) },
];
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
const MENU: u64 = id("menu");
const MENU_LIST: u64 = id("menu_list");
const VIEW_SELECT: u64 = id("view_select");
const VIEW_LABELS: [&str; 3] = ["Cards", "List", "A very long name for a table"];
const ACTIONS: u64 = id("actions");
const ACTIONS_MENU: u64 = id("actions_menu");
const CONTEXT_AREA: u64 = id("context_area");
const CONTEXT_MENU: u64 = id("context_menu");
const ACTION_ID_NAME: &str = "action";
const ACTION_LABELS: [&str; 3] = ["Copy", "Rename", "Delete"];
const HELP: u64 = id("help");
const POPUPS_CARD_WIDTH: u16 = 320;
const CONTEXT_AREA_HEIGHT: u16 = 72;
const LAST_ACTION_TEXT_WIDTH: u16 = 120;
const FIELD_ID_NAME: &str = "field";
const FOCUS_FIELD: u64 = id("focus_field");
const SENT: u64 = id("sent");
const FIELD_BYTES: usize = 64;
const FIELD_COUNT: usize = 2;
const NOTES: u64 = id("notes");
const PASSWORD: u64 = id("password");
const SHOW_PASSWORD: u64 = id("show_password");
const READ_ONLY_FIELD: u64 = id("read_only_field");
const READ_ONLY_TEXT: &str = "nak://showcase";
const LOCKED_NAME: &str = "Ada";
const CODE_FIELD: u64 = id("code_field");
const FIRST_CODE: &str = "12ab";
const NOTES_BYTES: usize = 1024 * 1024;
const FIRST_PERMILLE: u32 = 400;
const NOTES_HEIGHT: u16 = 96;
const MODAL_WIDTH: u16 = 360;
const BAR_ONE_ROW_W: u16 = 1000;
const BAR_TWO_ROWS_W: u16 = 560;

const PERMILLE_STEP: u32 = 100;
const PERMILLE_MAX: u32 = 1000;
const ANIMATION_STEP_US: u64 = 2_000;
const MAX_ANIMATION_FRAME_STEP: u32 = 50;
const PROGRESS_WIDTH: u16 = 240;
const PERMILLE_TEXT_WIDTH: u16 = 96;
const CLICKS_TEXT_WIDTH: u16 = 120;
const LINK_PRESSES_TEXT_WIDTH: u16 = 160;
const LINKS_CARD_WIDTH: u16 = 320;
const OPEN_GALLERY: u64 = id("open_gallery");
const BACK_TO_ALL: u64 = id("back_to_all");
const LOAD_FROM_ROOT: u64 = id("load_from_root");
const OPEN_RUST_LANG: u64 = id("open_rust_lang");
const WRITE_EMAIL: u64 = id("write_email");
const JUMP_TO_GALLERY: u64 = id("jump_to_gallery");
const CARD_WIDTH: u16 = 220;
const GRID_CARDS: usize = 5;
#[rustfmt::skip]
const CARDS: [Card; 6] = [
    Card { title: "Card 1", line_count: 1 },
    Card { title: "Card 2", line_count: 5 },
    Card { title: "Card 3", line_count: 2 },
    Card { title: "Card 4", line_count: 4 },
    Card { title: "Card 5", line_count: 3 },
    Card { title: "Card 6", line_count: 1 },

];
const MASONRY_LINES: [&str; 5] = [
    "Each card goes to the shortest column.",
    "The Host places it from the heights.",
    "A resize reflows the columns.",
    "The cards differ in height.",
    "Heights come from the text.",
];
const GRID_LINES: [&str; 5] = [
    "Every card shares the same column width.",
    "A short last line keeps that width.",
    "Cards on the same line match in height.",
    "Resizing reflows the columns.",
    "Heights follow the text.",
];
const PICTURE_WIDTH: u16 = 32;
const PICTURE_HEIGHT: u16 = 20;
const PICTURE_PIXELS: usize = PICTURE_WIDTH as usize * PICTURE_HEIGHT as usize;
const PICTURE_SCALE: u16 = 5;
const PICTURE_GREEN: u8 = 0x60;
const OPAQUE_ALPHA: u8 = 0xFF;
const CANVAS_HEIGHT: u16 = 64;
const MAX_CANVAS_WIDTH: u16 = 2048;
// The box is in logical pixels and the buffer in device pixels, so the canvas paints one pixel of the screen per pixel up
// to 200 % in height
const MAX_CANVAS_BUFFER_WIDTH: u16 = 2560;
const MAX_CANVAS_BUFFER_HEIGHT: u16 = 128;
const CANVAS_PIXELS: usize = MAX_CANVAS_BUFFER_WIDTH as usize * MAX_CANVAS_BUFFER_HEIGHT as usize;
const CANVAS_LINE_STEP: u32 = 16;
const WHITE: [u8; 4] = [0xFF; 4];
const SAMPLING_PICTURE_WIDTH: u16 = 48;
const SAMPLING_PICTURE_HEIGHT: u16 = 30;
const SAMPLING_PICTURE_PIXELS: usize = SAMPLING_PICTURE_WIDTH as usize * SAMPLING_PICTURE_HEIGHT as usize;
const SAMPLING_HALF_ALPHA: u32 = 0x80;
const SAMPLING_SCALE: u16 = 5;
const NAK_MARK: &[u8] = include_bytes!("../assets/nak-mark.png");
const SMALL_MARK: &[u8] = include_bytes!("../assets/nak-mark-96.png");
#[rustfmt::skip]
const PHOTOS: [Photo; 7] = [
    Photo { bytes: include_bytes!("../assets/photo-1.jpg"),           format: "JPEG" },
    Photo { bytes: include_bytes!("../assets/photo-2.jpg"),           format: "JPEG" },
    Photo { bytes: include_bytes!("../assets/photo-3-exif-turn.jpg"), format: "JPEG, EXIF turn" },
    Photo { bytes: include_bytes!("../assets/photo-4.jpg"),           format: "JPEG" },
    Photo { bytes: include_bytes!("../assets/photo-5.jpg"),           format: "JPEG" },
    Photo { bytes: include_bytes!("../assets/photo-6.webp"),          format: "WebP" },
    Photo { bytes: include_bytes!("../assets/photo-7.jpg"),           format: "JPEG" },
];
const PHOTO_COUNT: u32 = PHOTOS.len() as u32;
const FIT_PHOTO: usize = 1;
const FRAMED_PHOTO: usize = 3;
const MARK_ID_NAME: &str = "mark";
const PHOTO_FIT_ID_NAME: &str = "photo_fit";
const SMALL_MARK_ID_NAME: &str = "small_mark";
const SAMPLING_ID_NAME: &str = "sampling";
const FRAMED: u64 = id("framed");
const THUMBNAIL_ID_NAME: &str = "thumbnail";
const VIEWER: u64 = id("viewer");
const PHOTO_PREVIOUS: u64 = id("photo_previous");
const PHOTO_NEXT: u64 = id("photo_next");
const GALLERY_BOX: u16 = 160;
const FRAME_SHADOW: u8 = 12;
const FRAME_BORDER: u8 = 3;
const FRAME_RADIUS: u16 = 12;
const FIT_NOTE: &str = "The photo is larger than its box, so scale down equals contain and none shows its centre.";
const MARK_OPACITY: u8 = 128;
const VIEWER_VIEW_PERMILLE: u16 = 700;
const VIEWER_MIN_HEIGHT: u16 = 320;
const VIEWER_MAX_HEIGHT: u16 = 800;
const PHOTO_LABEL_WIDTH: u16 = 180;
const THUMBNAIL_SIZE: [u16; 2] = [200, 150];
const PHOTO_RADIUS: u16 = 8;
const SELECTED_BORDER: u8 = 2;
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
const TOOLBAR_ID_NAME: &str = "toolbar";
const TOOLBAR_ACTIONS: [(char, &str); 3] = [
    (icon::RELOAD, "Reload"),
    (icon::SPLIT, "Split"),
    (icon::NEW_VIEW, "New view"),
];
const GROW_LABEL_W: u16 = 120;
const GROW_PART_H: u16 = 28;
const GROW_PARTS: [(u8, &str); 3] = [(1, "1"), (2, "2"), (1, "1")];
const CARD_LIST: u64 = id("card_list");
const OUTER_LIST: u64 = id("outer_list");
const INNER_LIST: u64 = id("inner_list");
const WIDE_TABLE: u64 = id("wide_table");
const CAROUSEL: u64 = id("carousel");
const MAP: u64 = id("map");
const MAP_HEADER: u64 = id("map_header");
const MAP_CORNER: u64 = id("map_corner");
const MAP_TOTALS: u64 = id("map_totals");
const MAP_ROW_LABEL_ID_NAME: &str = "map_row_label";
const TABLE_HEADER: u64 = id("table_header");
const REGION_ID_NAME: &str = "region";
const CHAT: u64 = id("chat");
const NEW_MESSAGE: u64 = id("new_message");
const LOAD_OLDER: u64 = id("load_older");
const SIDEWAYS_CARD_H: u16 = 320;
const TABLE_CARD_W: u16 = 420;
const TABLE_CELL_W: u16 = 96;
const REGIONS: [&str; 8] = ["North", "South", "East", "West", "Central", "Coast", "Hills", "Islands"];
const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];
const CAROUSEL_CARD_W: u16 = 360;
const CAROUSEL_ITEM_W: u16 = 140;
const CAROUSEL_ITEMS: u32 = 12;
const MAP_CARD_W: u16 = 300;
const MAP_CELL_W: u16 = 56;
const MAP_ROWS: u32 = 30;
const MAP_COLUMNS: [&str; 20] = [
    "A", "B", "C", "D", "E", "F", "G", "H", "I", "J", "K", "L", "M", "N", "O", "P", "Q", "R", "S", "T",
];
const SCROLL_CARD_H: u16 = 320;
const SCROLL_TITLE_PX: u16 = 16;
const SCROLL_ROW_PAD: u16 = 4;
const MAX_H_CARD_W: u16 = 180;
const MAX_H_ROWS: u32 = 100;
const SENDERS: [&str; 7] = ["Maria", "Nikos", "Eleni", "Build bot", "Giorgos", "Anna", "Billing"];
const MESSAGES: [&str; 16] = [
    "Quarterly report draft",
    "Lunch on Friday?",
    "Your order has shipped",
    "Build 812 passed",
    "Invoice for November",
    "Design review notes",
    "Flight check-in is open",
    "Weekly team sync",
    "Password changed",
    "Photos from the trip",
    "New comment on your plan",
    "Renewal reminder",
    "Meeting moved to 3 pm",
    "Welcome aboard",
    "Release checklist",
    "Thanks for the feedback",
];
const NESTED_CARD_W: u16 = 220;
const INNER_LIST_H: u16 = 110;
const OUTER_ROWS: u32 = 30;
const INNER_AT_ROW: u32 = 2;
const INNER_ROWS: u32 = 30;
const CHAT_CARD_W: u16 = 300;
const CHAT_ID_NAME: &str = "chat";
const OLDER_CHAT_ID_NAME: &str = "chat_older";
const OLDER_MESSAGES_STEP: u32 = 10;
const VIRTUAL_BOX: u64 = id("virtual_box");
const JUMP_TO_ROW: u64 = id("jump_to_row");
const JUMPED_ROW: u32 = 49_999;
const VIRTUAL_LIST: u64 = id("virtual_list");
const VIRTUAL_CARD_W: u16 = 260;
const VIRTUAL_LIST_H: u16 = 300;
const LONG_LIST: VirtualList = VirtualList {
    total: 100_000,
    row_height: 40,
    view_height: 2 * VIRTUAL_LIST_H as u32,
    row_id_name: "row",
};

static PICTURE_IMAGE: [[u8; 4]; PICTURE_PIXELS] = paint_picture();
static SAMPLING_PICTURE: [[u8; 4]; SAMPLING_PICTURE_PIXELS] = paint_sampling_picture();
// @PERF The App starts all zeros and takes its first values in the first frame, because one other value puts the whole App
// with its 1 MB of notes into the .data of the .nak
#[rustfmt::skip]
struct App {
    section             : u32,

    clicks              : u32,
    warning_on          : bool,
    danger_on           : bool,
    checked             : bool,
    size                : u32,
    button_state        : u32,
    link_presses        : u32,
    disclosure_open     : bool,
    permille            : u32,

    slider_permille     : u16,
    dragged_slider      : u64,
    animate_on          : bool,
    last_animation_tick : u32,

    modal_open          : bool,
    menu_open           : bool,
    view_choice         : usize,
    view_select_open    : bool,
    actions_open        : bool,
    context_point       : Option<[i32; 2]>,
    last_action         : Option<u32>,

    sent                : TextBuffer<FIELD_BYTES>,
    fields              : [TextBuffer<FIELD_BYTES>; FIELD_COUNT],
    password            : TextBuffer<FIELD_BYTES>,
    shows_password      : bool,
    notes               : TextBuffer<NOTES_BYTES>,
    read_only_text      : TextBuffer<FIELD_BYTES>,
    locked_name         : TextBuffer<FIELD_BYTES>,
    locked_note         : TextBuffer<FIELD_BYTES>,
    code                : TextBuffer<FIELD_BYTES>,
    sample_px           : u16,
    sample_styles       : [bool; SAMPLE_STYLES.len()],

    canvas              : [[u8; 4]; CANVAS_PIXELS],
    canvas_size         : [u16; 2],
    photo               : u32,

    chat_messages       : u32,
    older_messages      : u32,
    virtual_rows        : VirtualRows,
}

#[cold]
#[inline(never)]
fn init(app: &mut App) {
    app.permille = FIRST_PERMILLE;
    app.sample_px = FIRST_SAMPLE_PX;
    app.slider_permille = FIRST_SLIDER_PERMILLE;
    app.read_only_text.set(READ_ONLY_TEXT);
    app.locked_name.set(LOCKED_NAME);
    app.code.set(FIRST_CODE);
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    ui.palette = &Palette::GRAY_AMBER;
    // === Step 0. One-time first-frame setup ===
    if frame.is_first_frame() {
        init(app);
    }
    if frame.is_first_frame() || frame.is_route_changed() {
        app.section = find_route_section(frame.route_path());
    }

    // === Step 1. Read frame input and update app state ===
    let tick = (frame.timestamp_us() / ANIMATION_STEP_US) as u32;
    apply_dismissals(frame, app);
    frame.update_select(
        VIEW_SELECT,
        VIEW_LABELS.len(),
        &mut app.view_choice,
        &mut app.view_select_open,
    );
    apply_click(app, frame.clicked_id(), tick);
    open_context_menu(frame, app);
    frame.update_slider(SLIDER, &mut app.slider_permille, &mut app.dragged_slider);
    if let Some(index) = item_index(frame.submitted_id(), FIELD_ID_NAME)
        && let Some(field) = app.fields.get_mut(index as usize)
    {
        app.sent.set(field.as_str());
        field.clear();
    }
    app.virtual_rows.update(frame.find_watch(VIRTUAL_LIST), &LONG_LIST);
    if frame.clicked_id() == JUMP_TO_ROW {
        (app.virtual_rows).scroll_to_row(ui, &LONG_LIST, JUMPED_ROW, ScrollAlign::Start);
    }

    // === Step 2. Query viewport, request focus, and emit the UI tree ===
    if frame.clicked_id() == FOCUS_FIELD {
        ui.request_focus(item_id(FIELD_ID_NAME, 0));
    }
    // One row from BAR_ONE_ROW_W, the sections on a second row down to BAR_TWO_ROWS_W, and a menu button below it.
    // Widening past BAR_TWO_ROWS_W closes the menu, since its sections are on the bar again.
    let is_one_row = ui.viewport_width().at_least(BAR_ONE_ROW_W);
    let is_two_rows = !is_one_row && ui.viewport_width().at_least(BAR_TWO_ROWS_W);
    if is_one_row || is_two_rows {
        app.menu_open = false;
    }
    let section = app.section;
    let root = ui.style_page();
    ui.container(root, |ui| {
        let page = Style::new().expand_w().pad(16).gap(12);
        ui.container(page, |ui| {
            write_bar(ui, section, is_one_row, is_two_rows, app.menu_open);
            if is_shown(section, CONTROLS) {
                write_section(ui, CONTROLS, |ui| {
                    write_controls(ui, app, frame.route());
                });
            }
            if is_shown(section, TELEMETRY) {
                write_section(ui, TELEMETRY, |ui| {
                    write_telemetry(ui, app, tick);
                });
            }
            if is_shown(section, TEXT_SECTION) {
                write_section(ui, TEXT_SECTION, |ui| {
                    ui.row(Style::new().wrap().gap(12), |ui| {
                        write_text(ui);
                        write_sample(ui, app);
                    });
                });
            }
            if is_shown(section, FLUID) {
                write_section(ui, FLUID, |ui| {
                    write_fluid(ui);
                });
            }
            if is_shown(section, LAYOUT) {
                write_section(ui, LAYOUT, |ui| {
                    write_layout(ui);
                });
            }
            if is_shown(section, CANVAS_SECTION) {
                write_section(ui, CANVAS_SECTION, |ui| {
                    write_canvas(frame, ui, app);
                    write_picture(ui);
                });
            }
            if is_shown(section, GALLERY) {
                write_section(ui, GALLERY, |ui| {
                    write_gallery(ui, app);
                });
            }
            if is_shown(section, SCROLL_SECTION) {
                write_section(ui, SCROLL_SECTION, |ui| {
                    write_scroll(ui, app);
                });
            }
        });
        if let Some([x, y]) = app.context_point {
            ui.context_menu(CONTEXT_MENU, x, y, write_action_items);
        }
        if app.modal_open {
            write_modal(ui);
        }
    });
}

fn apply_dismissals(frame: &Frame, app: &mut App) {
    if frame.is_dismissed(MENU_LIST) {
        app.menu_open = false;
    }
    if frame.is_dismissed(MODAL_BACKDROP) {
        app.modal_open = false;
    }
    if frame.is_dismissed(ACTIONS_MENU) {
        app.actions_open = false;
    }
    if frame.is_dismissed(CONTEXT_MENU) {
        app.context_point = None;
    }
}

// A right press inside the area opens the context menu at the pointer, which the page lays out from the top left of the View.
// A layer still open after the dismissals holds the press, so the area under that layer opens no menu
fn open_context_menu(frame: &Frame, app: &mut App) {
    let is_layer_open =
        app.menu_open || app.modal_open || app.view_select_open || app.actions_open || app.context_point.is_some();
    let Some(area) = frame.find_watch(CONTEXT_AREA).filter(|_| !is_layer_open) else {
        return;
    };
    for pointer in frame.events().iter().filter_map(|event| event.pointer()) {
        let point = [pointer.x(), pointer.y()];
        let is_inside = (area.x..area.x + area.width as i32).contains(&point[0])
            && (area.y..area.y + area.height as i32).contains(&point[1]);
        if pointer.action == POINTER_ACTION_DOWN && pointer.button == POINTER_BUTTON_SECONDARY && is_inside {
            app.context_point = Some(point);
        }
    }
}

fn apply_click(app: &mut App, clicked_id: u64, tick: u32) {
    match clicked_id {
        PRIMARY | SECONDARY | GHOST | SAVE | SYNC | CARD_BUTTON => app.clicks += 1,
        DISCLOSURE => app.disclosure_open = !app.disclosure_open,
        LINK => app.link_presses += 1,
        WARNING_TOGGLE => app.warning_on = !app.warning_on,
        DANGER_TOGGLE => app.danger_on = !app.danger_on,
        CHECKBOX => app.checked = !app.checked,
        SHOW_PASSWORD => app.shows_password = !app.shows_password,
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
        OPEN_MODAL => {
            app.modal_open = true;
            app.menu_open = false;
        }
        CLOSE_MODAL => app.modal_open = false,
        MENU => app.menu_open = !app.menu_open,
        ACTIONS => app.actions_open = !app.actions_open,
        NEW_MESSAGE => app.chat_messages += 1,
        LOAD_OLDER => app.older_messages += OLDER_MESSAGES_STEP,
        PHOTO_PREVIOUS => app.photo = (app.photo + PHOTO_COUNT - 1) % PHOTO_COUNT,
        PHOTO_NEXT => app.photo = (app.photo + 1) % PHOTO_COUNT,
        _ => {
            if let Some(section) = item_index(clicked_id, SECTION_ID_NAME)
                && section < SECTION_LABELS.len() as u32
            {
                app.section = section;
                app.menu_open = false;
                navigate_to_section(section);
            }
            if let Some(index) = item_index(clicked_id, SAMPLE_STYLE_ID_NAME)
                && let Some(on) = app.sample_styles.get_mut(index as usize)
            {
                *on = !*on;
            }
            if let Some(photo) = item_index(clicked_id, THUMBNAIL_ID_NAME)
                && photo < PHOTO_COUNT
            {
                app.photo = photo;
            }
            if let Some(state) = item_index(clicked_id, STATE_ID_NAME)
                && state < BUTTON_STATES.len() as u32
            {
                app.button_state = state;
            }
            if let Some(size) = item_index(clicked_id, SIZE_ID_NAME)
                && size < SIZE_LABELS.len() as u32
            {
                app.size = size;
            }
            if let Some(action) = item_index(clicked_id, ACTION_ID_NAME)
                && action < ACTION_LABELS.len() as u32
            {
                app.last_action = Some(action);
                app.actions_open = false;
                app.context_point = None;
            }
        }
    }
}

// The route of a section is its label in lowercase after a slash, written on the stack, and `/` for All
fn navigate_to_section(section: u32) {
    let label = SECTION_LABELS[section as usize];
    let len = if section == ALL { 1 } else { 1 + label.len() };
    let mut route = [b'/'; SECTION_ROUTE_BYTES];
    for (byte, letter) in route[1..len].iter_mut().zip(label.bytes()) {
        *byte = letter.to_ascii_lowercase();
    }
    nak_sdk::navigate(core::str::from_utf8(&route[..len]).unwrap_or("/"));
}

// The tab whose label in lowercase is the path, so `/gallery` opens Gallery, and `/` or an unknown path opens All
fn find_route_section(path: &str) -> u32 {
    let name = path.strip_prefix('/').unwrap_or(path);
    (SECTION_LABELS.iter())
        .position(|label| label.eq_ignore_ascii_case(name))
        .map_or(ALL, |index| index as u32)
}

fn is_shown(section: u32, wanted: u32) -> bool {
    section == ALL || section == wanted
}

fn write_section(ui: &mut Ui, section: u32, content: impl FnOnce(&mut Ui)) {
    let palette = ui.palette;
    let rule = Style::new().expand_w().center_cross().gap(8);
    ui.row(rule.id(SECTION_IDS[section as usize]), |ui| {
        let label = Style::new().font_size(SECTION_RULE_PX);
        ui.text(label, SECTION_LABELS[section as usize]);
        ui.element(Style::new().expand_w().h(1).bg(palette.border));
    });
    let body = Style::new().expand_w().gap(SECTION_GAP).pad(SECTION_PAD);
    ui.container(body, content);
}

fn write_bar(ui: &mut Ui, section: u32, is_one_row: bool, is_two_rows: bool, menu_open: bool) {
    let bar = Style::new().expand_w().gap(8);
    ui.container(bar.sticky_y().bg(ui.palette.bg).takes_pointer(), |ui| {
        ui.row(Style::new().center_cross().expand_w().gap(8), |ui| {
            ui.text(Style::new().font_size(20), "Showcase");
            ui.badge(VERSION, Tone::Info);
            if is_one_row {
                write_sections(ui, section, ui.style_choice_group());
            }
            ui.spacer();
            if is_one_row || is_two_rows {
                ui.button(OPEN_MODAL, "Open Modal", Variant::Primary);
            } else {
                ui.icon_button(MENU, icon::MENU, Variant::Ghost);
                if menu_open {
                    write_menu(ui, section);
                }
            }
        });
        if is_two_rows {
            write_sections(ui, section, ui.style_choice_group());
        }
    });
}

fn write_sections(ui: &mut Ui, section: u32, group: Style) {
    ui.container(group, |ui| {
        for (index, label) in SECTION_LABELS.iter().enumerate() {
            let index = index as u32;
            ui.choice(item_id(SECTION_ID_NAME, index), label, index == section);
        }
    });
}

fn write_menu(ui: &mut Ui, section: u32) {
    ui.dropdown(MENU_LIST, |ui| {
        ui.container(Style::new().expand_w().gap(4), |ui| {
            for (index, label) in SECTION_LABELS.iter().enumerate() {
                let index = index as u32;
                let id = item_id(SECTION_ID_NAME, index);
                let row = ui.style_choice(id, index == section).expand_w().row().start_main();
                ui.text(row, label);
            }
        });
        ui.button(OPEN_MODAL, "Open Modal", Variant::Primary);
    });
}

fn write_controls(ui: &mut Ui, app: &mut App, route: &str) {
    ui.row(Style::new().center_cross().gap(8), |ui| {
        ui.button(PRIMARY, "Primary", Variant::Primary);
        ui.button(SECONDARY, "Secondary", Variant::Secondary);
        ui.button(GHOST, "Ghost", Variant::Ghost);
        ui.text(Style::new().w(CLICKS_TEXT_WIDTH), ("clicks: ", app.clicks));
    });
    ui.separator();
    ui.row(Style::new().gap(4), |ui| {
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
    ui.row(Style::new().center_cross().gap(8), |ui| {
        ui.badge("Neutral", Tone::Neutral);
        ui.badge("Info", Tone::Info);
        ui.badge("Success", Tone::Success);
        ui.badge("Warning", Tone::Warning);
        ui.badge("Danger", Tone::Danger);
    });
    let palette = ui.palette;
    let card = ui.style_panel().pad(12).gap(8).takes_pointer();
    let hover = Paint::new().border(palette.accent, 2).shadow(8);
    ui.container(card.hover(hover), |ui| {
        let line = ui.style_text_muted();
        ui.text(line, "The Host paints this card under the pointer.");
        ui.button(CARD_BUTTON, "Press", Variant::Primary);
    });
    write_widget_cards(ui, app, route);
}

fn write_widget_cards(ui: &mut Ui, app: &App, route: &str) {
    let card = ui.style_panel().pad(12).gap(8);
    ui.row(Style::new().wrap().gap(12), |ui| {
        ui.container(card, |ui| write_button_states(ui, app));
        ui.container(card.gap(6).radio_group(), |ui| {
            for (index, label) in SIZE_LABELS.iter().enumerate() {
                let index = index as u32;
                ui.radio(item_id(SIZE_ID_NAME, index), *label, index == app.size);
            }
            ui.radio(DISABLED_ID, "Disabled", false);
        });
        ui.container(card, |ui| write_sliders(ui, app));
        ui.container(card.w(DISCLOSURE_CARD_WIDTH), |ui| write_disclosure(ui, app));
        ui.container(card, write_swatches);
        ui.container(card.w(TEXT_CARD_WIDTH), write_cut_texts);
        ui.container(card.w(POPUPS_CARD_WIDTH), |ui| write_popups(ui, app));
        ui.container(card.w(LINKS_CARD_WIDTH), |ui| write_links(ui, route));
    });
}

fn write_popups(ui: &mut Ui, app: &App) {
    ui.row(Style::new().center_cross().gap(8), |ui| {
        ui.label_for(VIEW_SELECT, "View");
        ui.select(VIEW_SELECT, &VIEW_LABELS, app.view_choice, app.view_select_open);
        ui.tooltip("List layout");
        ui.button(ACTIONS, "Actions", Variant::Secondary);
        if app.actions_open {
            ui.dropdown(ACTIONS_MENU, write_action_items);
        }
        ui.icon_button(HELP, icon::WARNING, Variant::Ghost);
        ui.tooltip("Appears after a brief hover delay with zero guest renders");
    });
    let area = ui
        .style_panel()
        .center_main()
        .center_cross()
        .expand_w()
        .h(CONTEXT_AREA_HEIGHT)
        .watch_size_and_visibility()
        .id(CONTEXT_AREA);
    ui.container(area, |ui| {
        ui.text(ui.style_text_muted(), "Right-click here");
    });
    let last = app
        .last_action
        .map_or("No action yet", |action| ACTION_LABELS[action as usize]);
    ui.text(ui.style_text_muted().w(LAST_ACTION_TEXT_WIDTH), last);
}

fn write_links(ui: &mut Ui, route: &str) {
    let note = ui.style_text_muted().wrap();
    ui.text(
        note,
        "A link here changes the route of this app. The Back button of the bar or the mouse, or Alt+Left, goes back.",
    );
    ui.row(Style::new().expand_w().gap(4), |ui| {
        ui.text(Style::new(), "Route: ");
        ui.text(Style::new().expand_w().tooltip_when_cut(), route);
    });
    let link = Style::new();
    ui.link_to(OPEN_GALLERY, link, "Open the Gallery tab", "/gallery");
    ui.link_to(BACK_TO_ALL, link, "Back to All", "/");
    ui.link_to(
        LOAD_FROM_ROOT,
        link,
        "Load this app from the server root",
        "nak:/showcase",
    );
    ui.link_to(
        OPEN_RUST_LANG,
        link,
        "Open rust-lang.org in your browser",
        "https://www.rust-lang.org",
    );
    ui.link_to(
        WRITE_EMAIL,
        link,
        "Write an email to someone@example.org",
        "mailto:someone@example.org?subject=Hello%20from%20NAK",
    );
    ui.link_to(JUMP_TO_GALLERY, link, "Jump to the Gallery section", "/#gallery");
}

fn write_action_items(ui: &mut Ui) {
    for (index, label) in ACTION_LABELS.iter().enumerate() {
        ui.menu_item(item_id(ACTION_ID_NAME, index as u32), *label);
    }
}

fn write_button_states(ui: &mut Ui, app: &App) {
    let state = BUTTON_STATES[app.button_state as usize].state;
    let group = ui.style_choice_group();
    ui.row(group, |ui| {
        for (index, choice) in BUTTON_STATES.iter().enumerate() {
            let index = index as u32;
            let id = item_id(STATE_ID_NAME, index);
            ui.choice(id, choice.label, index == app.button_state);
        }
    });
    ui.row(Style::new().center_cross().gap(8), |ui| {
        ui.button_with_state(SAVE, "Save", Variant::Primary, state);
        ui.icon_button_with_state(SYNC, icon::RELOAD, Variant::Secondary, state);
        ui.button(DISABLED_ID, "Disabled", Variant::Secondary);
    });
}

fn write_sliders(ui: &mut Ui, app: &App) {
    ui.row(Style::new().center_cross().gap(12), |ui| {
        ui.label_for(SLIDER, "Level");
        ui.container(Style::new().w(SLIDER_WIDTH), |ui| {
            ui.slider(SLIDER, app.slider_permille);
        });
        ui.row(Style::new().end_main().w(PERMILLE_TEXT_WIDTH), |ui| {
            ui.label((app.slider_permille, " / 1000"));
        });
    });
    ui.container(Style::new().w(SLIDER_WIDTH), |ui| {
        ui.slider(DISABLED_ID, DISABLED_SLIDER_PERMILLE);
    });
}

fn write_disclosure(ui: &mut Ui, app: &App) {
    ui.disclosure(DISCLOSURE, "More details", app.disclosure_open, |ui| {
        let note = ui.style_text_muted().wrap();
        ui.text(
            note,
            "A press on the header, or Enter or Space on it, opens and closes this part.",
        );
        ui.link(LINK, Style::new(), "Count a press");
        ui.text(
            Style::new().w(LINK_PRESSES_TEXT_WIDTH),
            ("link presses: ", app.link_presses),
        );
        ui.link(DISABLED_ID, Style::new(), "Disabled link");
    });
}

fn write_cut_texts(ui: &mut Ui) {
    ui.row(Style::new().center_cross().expand_w().gap(8), |ui| {
        let title = Style::new().bold().tooltip_when_cut();
        ui.text(title, "A title longer than its card");
        ui.badge("New", Tone::Info);
    });
    let note = ui.style_text_muted().wrap().tooltip_when_cut().max_h(TWO_LINES_HEIGHT);
    ui.text(
        note,
        "A paragraph that wraps keeps to two lines and ends with an ellipsis where the rest of its words would go.",
    );
}

fn write_swatches(ui: &mut Ui) {
    ui.row(Style::new().gap(12), |ui| {
        for swatch in &SWATCHES {
            ui.container(Style::new().center_cross().gap(4), |ui| {
                let color = Style::new().w(SWATCH_SIZE).h(SWATCH_SIZE).radius(6).bg(swatch.color);
                ui.element(color);
                ui.label(swatch.label);
            });
        }
    });
}

fn write_fields(ui: &mut Ui, app: &mut App) {
    ui.row(Style::new().center_cross().expand_w().gap(8), |ui| {
        for (index, field) in app.fields.iter_mut().enumerate() {
            let id = item_id(FIELD_ID_NAME, index as u32);
            ui.text_field(id, field, "Type and press Enter");
        }
        ui.button(FOCUS_FIELD, "Focus", Variant::Secondary);
    });
    let sent = Style::new().id(SENT);
    ui.text(sent, &app.sent);
    ui.row(Style::new().center_cross().expand_w().gap(8), |ui| {
        let password = ui.style_text_field(PASSWORD);
        let password = if app.shows_password {
            password
        } else {
            password.password()
        };
        ui.text_input(password, &mut app.password, "Password");
        ui.toggle(SHOW_PASSWORD, "Show", app.shows_password);
    });
    let notes = ui.style_text_area(NOTES).h(NOTES_HEIGHT);
    ui.text_input(notes, &mut app.notes, "Notes, up to 1 MB");
    let row = Style::new().center_cross().expand_w().gap(8);
    ui.row(row, |ui| {
        ui.label_for(READ_ONLY_FIELD, "Address");
        ui.text_field(READ_ONLY_FIELD, &mut app.read_only_text, "").read_only();
    });
    ui.row(row, |ui| {
        ui.label_for(DISABLED_ID, "Locked");
        ui.text_field(DISABLED_ID, &mut app.locked_name, "");
        ui.text_field(DISABLED_ID, &mut app.locked_note, "No note");
    });
    ui.row(row, |ui| {
        ui.label_for(CODE_FIELD, "Code");
        let is_invalid = !app.code.as_str().bytes().all(|byte| byte.is_ascii_digit());
        ui.text_field(CODE_FIELD, &mut app.code, "Digits only")
            .invalid(is_invalid);
    });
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
    ui.row(Style::new().center_cross().gap(8), |ui| {
        ui.icon_button(LESS, icon::MINUS, Variant::Secondary);
        ui.container(Style::new().w(PROGRESS_WIDTH).id(PROGRESS), |ui| {
            ui.progress_bar(permille as u16, tone);
        });
        ui.icon_button(MORE, icon::PLUS, Variant::Secondary);
        ui.row(Style::new().end_main().w(PERMILLE_TEXT_WIDTH), |ui| {
            ui.label((permille, " / ", PERMILLE_MAX));
        });
        ui.toggle(ANIMATE, "Animate", animating);
    });
}

fn advance_permille(app: &mut App, tick: u32) {
    let step = tick.wrapping_sub(app.last_animation_tick).min(MAX_ANIMATION_FRAME_STEP);
    app.last_animation_tick = tick;
    app.permille = (app.permille + step) % (PERMILLE_MAX + 1);
}

fn write_layout(ui: &mut Ui) {
    let title = Style::new().bold();
    ui.text(title, "Masonry");
    ui.container(Style::new().masonry().expand_w().gap(12), |ui| {
        for card in &CARDS {
            let panel = ui.style_panel().pad(12).gap(8);
            ui.container(panel.w(CARD_WIDTH).expand_w(), |ui| {
                write_card(ui, card, &MASONRY_LINES)
            });
        }
    });
    ui.text(title, "Equal columns");
    ui.container(Style::new().wrap_columns().expand_w().gap(12), |ui| {
        for card in &CARDS[..GRID_CARDS] {
            let panel = ui.style_panel().pad(12).gap(8);
            ui.container(panel.w(CARD_WIDTH).expand_w().expand_h(), |ui| {
                write_card(ui, card, &GRID_LINES)
            });
        }
    });
    write_adaptive_toolbar(ui);
    write_grow_weights(ui);
}

fn write_adaptive_toolbar(ui: &mut Ui) {
    let bar = ui.style_panel().expand_w().center_cross().pad(8).gap(8);
    ui.row(bar, |ui| {
        ui.text(Style::new().bold().ellipsis(), "Adaptive toolbar");
        ui.spacer();
        for (index, &(icon, label)) in TOOLBAR_ACTIONS.iter().enumerate() {
            let id = item_id(TOOLBAR_ID_NAME, index as u32);
            let button = ui.style_button(id, Variant::Ghost).gap(6);
            ui.row(button, |ui| {
                ui.text(Style::new().font_size(ICON_FONT_SIZE), icon);
                ui.text(Style::new().optional(), label);
            });
        }
    });
}

fn write_grow_weights(ui: &mut Ui) {
    let palette = ui.palette;
    let bar = ui.style_panel().expand_w().center_cross().pad(8).gap(8);
    ui.row(bar, |ui| {
        ui.text(Style::new().bold().w(GROW_LABEL_W), "Grow weights");
        let part = Style::new()
            .h(GROW_PART_H)
            .center_main()
            .center_cross()
            .radius(4)
            .bg(palette.surface_hover);
        for (weight, label) in GROW_PARTS {
            ui.container(part.grow_w(weight), |ui| ui.label(label));
        }
    });
}

fn write_card(ui: &mut Ui, card: &Card, lines: &[&str]) {
    ui.label(card.title);
    let line = ui.style_text_muted();
    for text in &lines[..card.line_count] {
        ui.text(line.wrap().expand_w(), *text);
    }
}

fn write_text(ui: &mut Ui) {
    let panel = ui.style_panel().pad(12).gap(12);
    ui.container(panel, |ui| {
        let text = Style::new();
        ui.label("Text");
        ui.row(Style::new().wrap().baseline_cross().gap(16), |ui| {
            for px in TEXT_SIZES {
                ui.text(text.font_size(px as u16), (px, " px"));
            }
        });
        let body = text;
        ui.row(Style::new().wrap().gap(16), |ui| {
            ui.text(body.bold(), "Bold");
            ui.text(body.italic(), "Italic");
            ui.text(body.mono(), "Mono 0123456789");
            ui.text(body.underline(), "Underline");
            ui.text(body.strikethrough(), "Strikethrough");
        });
        ui.row(Style::new().baseline_cross().gap(8), |ui| {
            for px in BASELINE_SIZES {
                ui.text(text.font_size(px as u16), "Baseline");
            }
        });
    });
}

fn write_sample(ui: &mut Ui, app: &App) {
    let panel = ui.style_panel().pad(12).gap(12);
    ui.container(panel, |ui| {
        ui.row(Style::new().center_cross().gap(8), |ui| {
            ui.button(MUCH_SMALLER, "-10", Variant::Secondary);
            ui.icon_button(SMALLER, icon::MINUS, Variant::Secondary);
            let value = Style::new().w(80);
            ui.text(value, (app.sample_px, " px"));
            ui.icon_button(LARGER, icon::PLUS, Variant::Secondary);
            ui.button(MUCH_LARGER, "+10", Variant::Secondary);
        });
        ui.row(Style::new().wrap().gap(16), |ui| {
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
    let panel = ui.style_panel().pad(12).gap(8);
    ui.container(panel, |ui| {
        ui.label("Picture");
        let picture = Style::new()
            .id(PICTURE)
            .w(PICTURE_WIDTH * PICTURE_SCALE)
            .h(PICTURE_HEIGHT * PICTURE_SCALE)
            .fit_fill()
            .pixelated();
        ui.pixels(picture, &PICTURE_IMAGE, PICTURE_WIDTH, PICTURE_HEIGHT, "");
    });
}

fn write_gallery(ui: &mut Ui, app: &App) {
    let palette = ui.palette;
    let panel = ui.style_panel().expand_w().pad(12).gap(12);
    ui.container(panel, |ui| {
        let title = Style::new().bold();
        let row = Style::new().row().wrap().gap(12);
        let square = Style::new().w(GALLERY_BOX).h(GALLERY_BOX);
        ui.text(title, "Transparency");
        ui.container(row, |ui| {
            let mark_id = |index| item_id(MARK_ID_NAME, index);
            let on_card = square.id(mark_id(0));
            write_captioned(ui, "on the card", |ui| {
                ui.image_bytes(on_card, NAK_MARK, "The nak mark")
            });
            let on_primary = square.bg(palette.primary).id(mark_id(1));
            write_captioned(ui, "bg primary", |ui| {
                ui.image_bytes(on_primary, NAK_MARK, "The nak mark")
            });
            let faded = square.opacity(MARK_OPACITY).id(mark_id(2));
            write_captioned(ui, "opacity 128 on active", |ui| {
                let backdrop = Style::new().bg(palette.surface_active);
                ui.container(backdrop, |ui| ui.image_bytes(faded, NAK_MARK, "The nak mark"));
            });
        });
        ui.text(title, "Fit");
        let fit_box = square.bg(palette.bg).border(palette.border, 1);
        ui.container(row, |ui| {
            let fit_id = |index| item_id(PHOTO_FIT_ID_NAME, index);
            let photo = PHOTOS[FIT_PHOTO].bytes;
            let fits = [
                fit_box.fit_contain(),
                fit_box.fit_cover(),
                fit_box.fit_fill(),
                fit_box.fit_scale_down(),
                fit_box.fit_none(),
            ];
            let captions = ["contain", "cover", "fill", "scale down", "none"];
            for (index, (fit, caption)) in (0..).zip(fits.into_iter().zip(captions)) {
                write_captioned(ui, caption, |ui| ui.image_bytes(fit.id(fit_id(index)), photo, ""));
            }
        });
        ui.text(Style::new().wrap().expand_w(), FIT_NOTE);
        ui.container(row, |ui| {
            let small_mark_id = |index| item_id(SMALL_MARK_ID_NAME, index);
            let small_marks = [fit_box.fit_contain(), fit_box.fit_scale_down(), fit_box.fit_none()];
            let captions = ["contain", "scale down", "none"];
            for (index, (mark, caption)) in (0..).zip(small_marks.into_iter().zip(captions)) {
                let mark = mark.id(small_mark_id(index));
                write_captioned(ui, caption, |ui| ui.image_bytes(mark, SMALL_MARK, ""));
            }
        });
        ui.container(row, |ui| {
            let [w, h] = [SAMPLING_PICTURE_WIDTH, SAMPLING_PICTURE_HEIGHT];
            let sampling_box = fit_box.w(w * SAMPLING_SCALE).h(h * SAMPLING_SCALE);
            let samplings = [sampling_box.to_ext(), sampling_box.pixelated()];
            let captions = ["linear", "pixelated"];
            for (index, (sampling, caption)) in (0..).zip(samplings.into_iter().zip(captions)) {
                let sampling = sampling.id(item_id(SAMPLING_ID_NAME, index));
                write_captioned(ui, caption, |ui| ui.pixels(sampling, &SAMPLING_PICTURE, w, h, ""));
            }
            let framed = square
                .bg(palette.bg)
                .shadow(FRAME_SHADOW)
                .border(palette.accent, FRAME_BORDER);
            let framed = framed.radius(FRAME_RADIUS).fit_cover().id(FRAMED);
            let photo = PHOTOS[FRAMED_PHOTO].bytes;
            write_captioned(ui, "shadow, border, radius", |ui| ui.image_bytes(framed, photo, ""));
        });
        ui.text(title, "Viewer");
        let selected = &PHOTOS[app.photo as usize];
        let viewer = Style::new().expand_w().bg(palette.bg);
        let viewer = viewer
            .h_view_permille(VIEWER_VIEW_PERMILLE)
            .min_h(VIEWER_MIN_HEIGHT)
            .max_h(VIEWER_MAX_HEIGHT);
        let viewer = viewer.border(palette.border, 1).radius(PHOTO_RADIUS).id(VIEWER);
        ui.image_bytes(viewer.fit_contain(), selected.bytes, ("Photo ", app.photo + 1));
        let controls = Style::new().expand_w().center_main().center_cross();
        ui.row(controls.gap(12), |ui| {
            ui.button(PHOTO_PREVIOUS, "Previous", Variant::Secondary);
            let label = Style::new().w(PHOTO_LABEL_WIDTH).center_main().gap(12);
            ui.row(label.center_cross(), |ui| {
                ui.text(Style::new().bold(), (app.photo + 1, " / ", PHOTO_COUNT));
                ui.label(selected.format);
            });
            ui.button(PHOTO_NEXT, "Next", Variant::Secondary);
        });
        ui.text(title, "Thumbnails");
        ui.container(row, |ui| {
            let [w, h] = THUMBNAIL_SIZE;
            let thumbnail = Style::new().w(w).h(h).fit_cover().radius(PHOTO_RADIUS);
            let thumbnail = thumbnail.cursor(Cursor::Pointer).bg(palette.bg);
            for (index, photo) in (0..).zip(&PHOTOS) {
                let thumbnail = thumbnail.id(item_id(THUMBNAIL_ID_NAME, index)).takes_pointer();
                let thumbnail = if index == app.photo {
                    thumbnail.border(palette.accent, SELECTED_BORDER)
                } else {
                    thumbnail
                };
                write_captioned(ui, photo.format, |ui| {
                    ui.image_bytes(thumbnail, photo.bytes, ("Photo ", index + 1))
                });
            }
        });
    });
}

fn write_captioned(ui: &mut Ui, caption: &str, write_picture: impl FnOnce(&mut Ui)) {
    ui.container(Style::new().center_cross().gap(6), |ui| {
        write_picture(ui);
        ui.label(caption);
    });
}

fn write_canvas(frame: &Frame, ui: &mut Ui, app: &mut App) {
    let [view_w, view_h] = [ui.viewport_width().every_px(), ui.viewport_height().every_px()].map(u32::from);
    let size = frame.find_watch(CANVAS).map_or([1, 1], |entry| {
        [
            entry.dev_inner_width.clamp(1, MAX_CANVAS_BUFFER_WIDTH),
            entry.dev_inner_height.clamp(1, MAX_CANVAS_BUFFER_HEIGHT),
        ]
    });
    if size != app.canvas_size {
        app.canvas_size = size;
        paint_canvas(&mut app.canvas, size);
    }
    let [w, h] = size;
    let panel = ui.style_panel().expand_w().pad(12).gap(8);
    ui.container(panel, |ui| {
        ui.label("Canvas");
        ui.label(("View ", view_w, " x ", view_h));
        ui.label((w, " x ", h, " device pixels"));
        let canvas = Style::new()
            .id(CANVAS)
            .watch_size_and_visibility()
            .expand_w()
            .h(CANVAS_HEIGHT);
        let canvas = canvas.max_w(MAX_CANVAS_WIDTH).fit_fill().pixelated();
        ui.pixels(canvas, &app.canvas[..usize::from(w) * usize::from(h)], w, h, "");
    });
}

fn paint_canvas(canvas: &mut [[u8; 4]], [w, h]: [u16; 2]) {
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

const fn paint_picture() -> [[u8; 4]; PICTURE_PIXELS] {
    let width = PICTURE_WIDTH as u32;
    let height = PICTURE_HEIGHT as u32;
    let mut pixels = [[0; 4]; PICTURE_PIXELS];
    let mut index = 0;
    while index < PICTURE_PIXELS {
        let [x, y] = [index as u32 % width, index as u32 / width];
        pixels[index] = calculate_gradient_pixel(x, y, width, height);
        index += 1;
    }
    pixels
}

const fn paint_sampling_picture() -> [[u8; 4]; SAMPLING_PICTURE_PIXELS] {
    let [w, h] = [SAMPLING_PICTURE_WIDTH as i32, SAMPLING_PICTURE_HEIGHT as i32];
    let rim = (w * h) * (w * h);
    let mut pixels = [[0; 4]; SAMPLING_PICTURE_PIXELS];
    let mut index = 0;
    while index < SAMPLING_PICTURE_PIXELS {
        let [x, y] = [index as i32 % w, index as i32 / w];
        let [dx, dy] = [(2 * x + 1 - w) * h, (2 * y + 1 - h) * w];
        let distance = dx * dx + dy * dy;
        let alpha = if distance > rim || 4 * distance < rim {
            0
        } else if 2 * distance < rim {
            SAMPLING_HALF_ALPHA
        } else {
            OPAQUE_ALPHA as u32
        };
        let [red, green, blue, _] = calculate_gradient_pixel(x as u32, y as u32, w as u32, h as u32);
        let color = u32::from_be_bytes([red, green, blue, 0]) | alpha;
        pixels[index] = to_pixel(color);
        index += 1;
    }
    pixels
}

const fn calculate_gradient_pixel(x: u32, y: u32, w: u32, h: u32) -> [u8; 4] {
    let red = x * 255 / if w > 1 { w - 1 } else { 1 };
    let blue = y * 255 / if h > 1 { h - 1 } else { 1 };
    [red as u8, PICTURE_GREEN, blue as u8, OPAQUE_ALPHA]
}

fn write_fluid(ui: &mut Ui) {
    let palette = ui.palette;
    let [pad_floor, pad] = FLUID_PADDING;
    let [gap_floor, gap] = FLUID_GAP;
    let [radius_floor, radius] = FLUID_RADIUS;
    let page = Style::new().expand_w().gap(12).cq_track(FLUID_FLOOR, FLUID_CEIL);
    ui.container(page.cq_name(FLUID_PAGE), |ui| {
        let card = ui.style_panel().id(FLUID_CARD).expand_w();
        let card = card
            .cq_pad(pad_floor, pad)
            .cq_gap(gap_floor, gap)
            .cq_radius(radius_floor, radius);
        ui.container(card, |ui| {
            let heading = Style::new().center_cross();
            ui.row(heading.cq_gap(gap_floor, gap), |ui| {
                let [circle_floor, circle] = FLUID_CIRCLE_PX;
                let fluid = Style::new().bg(palette.primary);
                let fluid = fluid.cq_w(circle_floor, circle).cq_h(circle_floor, circle);
                ui.element(fluid.cq_radius(circle_floor / 2, circle / 2));
                let [title_floor, title] = FLUID_TITLE_PX;
                let title = Style::new().bold().cq_font_size(title_floor, title);
                ui.text(title, "Fluid");
            });
            let [body_floor, body] = FLUID_BODY_PX;
            let text = ui.style_text_muted().wrap().expand_w();
            ui.text(text.cq_font_size(body_floor, body), FLUID_BODY);
            let fluid_box = Style::new().expand_w();
            let fluid_box = fluid_box.bg(palette.bg).border(palette.surface_active, 1);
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

fn write_scroll(ui: &mut Ui, app: &App) {
    let palette = ui.palette;
    let title = Style::new().font_size(SCROLL_TITLE_PX).bold();
    let row = Style::new().pad(SCROLL_ROW_PAD);
    let card = ui.style_panel().pad(12).gap(8);
    let pane = Style::new().expand_h().bg(palette.bg).border(palette.border, 1);
    let pane = pane.scroll_y();
    ui.row(Style::new().wrap().expand_w().gap(12), |ui| {
        ui.container(card.w(MAX_H_CARD_W).max_h(SCROLL_CARD_H), |ui| {
            ui.text(title, "At most 320 px");
            ui.container(pane.expand_w().id(CARD_LIST), |ui| {
                for number in 1..=MAX_H_ROWS {
                    ui.text(row, ("Row ", number));
                }
            });
        });
        ui.container(card.w(VIRTUAL_CARD_W), |ui| {
            ui.text(title, "100,000 rows");
            ui.button(JUMP_TO_ROW, "Go to row 50,000", Variant::Secondary);
            let rows = app.virtual_rows;
            let scroll_box = Style::new().expand_w().h(VIRTUAL_LIST_H).scroll_y();
            let scroll_box = scroll_box.bg(palette.bg).border(palette.border, 1);
            ui.container(scroll_box.id(VIRTUAL_BOX), |ui| {
                let list = Style::new().virtual_list(rows.above_height, rows.below_height);
                ui.container(list.id(VIRTUAL_LIST), |ui| {
                    for number in rows.range() {
                        write_virtual_row(ui, row, number);
                    }
                });
            });
        });
        let card = card.h(SCROLL_CARD_H);
        write_nested_lists(ui, card, title, row);
        ui.container(card.w(CHAT_CARD_W), |ui| {
            ui.text(title, "Chat");
            let message = row.wrap().expand_w();
            ui.container(pane.expand_w().stick_to_bottom().id(CHAT), |ui| {
                for number in (1..=app.older_messages).rev() {
                    let index = number as usize;
                    let text = (
                        SENDERS[index % SENDERS.len()],
                        ", earlier, ",
                        MESSAGES[index % MESSAGES.len()],
                    );
                    ui.text(message.id(item_id(OLDER_CHAT_ID_NAME, number)), text);
                }
                for number in 0..app.chat_messages {
                    let index = number as usize;
                    let text = (SENDERS[index % SENDERS.len()], ", ", MESSAGES[index % MESSAGES.len()]);
                    ui.text(message.id(item_id(CHAT_ID_NAME, number)), text);
                }
            });
            ui.row(Style::new().gap(8), |ui| {
                ui.button(LOAD_OLDER, "Load older", Variant::Secondary);
                ui.button(NEW_MESSAGE, "New message", Variant::Primary);
            });
        });
        write_sideways_scrolls(ui, title, row);
    });
}

fn write_virtual_row(ui: &mut Ui, row: Style, number: u32) {
    let note = ui.style_text_muted();
    let row = row.expand_w().id(LONG_LIST.row_id(number));
    ui.container(row, |ui| {
        ui.text(Style::new().bold(), ("Row ", number + 1));
        for line in 1..=number % 3 {
            ui.text(note, MESSAGES[((number + line) as usize) % MESSAGES.len()]);
        }
    });
}

fn write_nested_lists(ui: &mut Ui, card: Style, title: Style, row: Style) {
    let palette = ui.palette;
    ui.container(card.w(NESTED_CARD_W), |ui| {
        ui.text(title, "A list in a list");
        let outer = Style::new().expand_w().expand_h().bg(palette.bg);
        let outer = outer.border(palette.border, 1).scroll_y();
        ui.container(outer.id(OUTER_LIST), |ui| {
            for number in 1..=OUTER_ROWS {
                ui.text(row, ("Outer row ", number));
                if number == INNER_AT_ROW {
                    let inner = Style::new().expand_w().h(INNER_LIST_H);
                    let inner = inner.bg(palette.surface).border(palette.accent, 1);
                    ui.container(inner.scroll_y().id(INNER_LIST), |ui| {
                        for number in 1..=INNER_ROWS {
                            ui.text(row, ("Inner row ", number));
                        }
                    });
                }
            }
        });
    });
}

fn write_sideways_scrolls(ui: &mut Ui, title: Style, row: Style) {
    let palette = ui.palette;
    let card = ui.style_panel().h(SIDEWAYS_CARD_H).pad(12).gap(8);
    let code = Style::new().mono();
    let frame = Style::new().bg(palette.bg).border(palette.border, 1);
    let cell = row.w(TABLE_CELL_W);
    ui.container(card.w(TABLE_CARD_W), |ui| {
        ui.text(title, "A wide table");
        ui.text(code, "scroll_x(), rows of fixed cells");
        let table = frame.expand_w().expand_h().scroll_x();
        ui.container(table.id(WIDE_TABLE), |ui| {
            let header = Style::new().bg(palette.surface).sticky_y();
            let region_cell = cell.bg(palette.surface).sticky_x();
            ui.row(header.id(TABLE_HEADER), |ui| {
                ui.text(region_cell.bold(), "Region");
                for month in MONTHS {
                    ui.text(cell.bold(), month);
                }
            });
            for (index, region) in REGIONS.iter().enumerate() {
                ui.row(Style::new(), |ui| {
                    let id = item_id(REGION_ID_NAME, index as u32);
                    ui.text(region_cell.id(id), *region);
                    for month in 0..MONTHS.len() {
                        let sales = (index * 37 + month * 11) % 900 + 100;
                        ui.text(cell, sales as u32);
                    }
                });
            }
        });
    });
    ui.container(card.w(CAROUSEL_CARD_W), |ui| {
        ui.text(title, "A row of cards");
        ui.text(code, "row().scroll_x(), cards of w(140)");
        let strip = frame.expand_w().expand_h().pad(8).gap(8).scroll_x();
        ui.row(strip.id(CAROUSEL), |ui| {
            let item = Style::new().w(CAROUSEL_ITEM_W).expand_h().pad(8).radius(6);
            let item = item.bg(palette.surface).border(palette.accent, 1);
            for number in 1..=CAROUSEL_ITEMS {
                ui.container(item, |ui| {
                    ui.text(Style::new().bold(), ("Card ", number));
                });
            }
        });
    });
    ui.container(card.w(MAP_CARD_W), |ui| {
        ui.text(title, "Both axes");
        ui.text(code, "scroll_x().scroll_y()");
        let map = frame.expand_w().expand_h().scroll_x().scroll_y();
        ui.container(map.id(MAP), |ui| {
            let line = Style::new().row();
            let cell = row.w(MAP_CELL_W);
            let head = cell.bold().bg(palette.surface);
            ui.container(line.sticky_y().id(MAP_HEADER), |ui| {
                ui.text(head.sticky_xy().id(MAP_CORNER), "#");
                for column in MAP_COLUMNS {
                    ui.text(head, column);
                }
            });
            for number in 1..=MAP_ROWS {
                ui.container(line, |ui| {
                    let label = head.sticky_x().id(item_id(MAP_ROW_LABEL_ID_NAME, number));
                    ui.text(label, number);
                    for column in 0..MAP_COLUMNS.len() as u32 {
                        ui.text(cell, calculate_map_value(number, column));
                    }
                });
            }
            ui.container(line.sticky_y().anchor_bottom().id(MAP_TOTALS), |ui| {
                ui.text(head.sticky_x(), "Sum");
                for column in 0..MAP_COLUMNS.len() as u32 {
                    let total = (1..=MAP_ROWS).map(|number| calculate_map_value(number, column));
                    ui.text(head, total.sum::<u32>());
                }
            });
        });
    });
}

fn calculate_map_value(number: u32, column: u32) -> u32 {
    (number * 37 + column * 11) % 90 + 10
}

fn write_modal(ui: &mut Ui) {
    ui.modal(MODAL_BACKDROP, MODAL_WIDTH, |ui| {
        ui.text(Style::new().font_size(20), "Modal");
        let body = ui.style_text_muted();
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

struct Photo {
    bytes: &'static [u8],
    format: &'static str,
}

struct ButtonStateChoice {
    label: &'static str,
    state: ButtonState,
}

struct Swatch {
    label: &'static str,
    color: u32,
}

nak_main!(
    render,
    state: App = App {
        section: ALL,
        clicks: 0,
        warning_on: false,
        danger_on: false,
        checked: false,
        size: 0,
        button_state: 0,
        link_presses: 0,
        disclosure_open: false,
        permille: 0,
        slider_permille: 0,
        dragged_slider: 0,
        animate_on: false,
        last_animation_tick: 0,
        modal_open: false,
        menu_open: false,
        view_choice: 0,
        view_select_open: false,
        actions_open: false,
        context_point: None,
        last_action: None,
        sent: TextBuffer::new(),
        fields: [const { TextBuffer::new() }; FIELD_COUNT],
        password: TextBuffer::new(),
        shows_password: false,
        notes: TextBuffer::new(),
        read_only_text: TextBuffer::new(),
        locked_name: TextBuffer::new(),
        locked_note: TextBuffer::new(),
        code: TextBuffer::new(),
        sample_px: 0,
        sample_styles: [false; SAMPLE_STYLES.len()],
        canvas: [[0; 4]; CANVAS_PIXELS],
        canvas_size: [0; 2],
        photo: 0,
        chat_messages: 0,
        older_messages: 0,
        virtual_rows: VirtualRows::new(),
    },
    title = "Showcase"
);
