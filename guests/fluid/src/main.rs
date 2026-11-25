#![no_std]
#![no_main]

use nak_sdk::{
    Frame, POINTER_ACTION_CANCEL, POINTER_ACTION_DOWN, POINTER_ACTION_MOVE, POINTER_ACTION_UP,
    POINTER_BUTTON_PRIMARY, Paint, SUBPX_PER_UNIT, Style, Tone, Ui, Variant, child_id, id,
    nak_main, with_alpha,
};

const PAGE: u8 = 1;
const OUTER: u8 = 2;

const TAB_TWO_WAYS: u32 = 0;
const TAB_PLAYGROUND: u32 = 1;

const CHOOSE_TWO_WAYS: u64 = id("tab_two_ways");
const CHOOSE_PLAYGROUND: u64 = id("tab_playground");
const CHOOSE_CQ: u64 = id("mode_cq");
const CHOOSE_FIXED: u64 = id("mode_fixed");
const OPEN_DRAWER: u64 = id("open_drawer");
const CLOSE_DRAWER: u64 = id("close_drawer");
const DRAWER_BACKDROP: u64 = id("drawer_backdrop");
const SIDEBAR_GRIP: u64 = id("sidebar_grip");
const SQUASH_GRIP: u64 = id("squash_grip");
const CURVES_GRIP: u64 = id("curves_grip");
const DESCENDING_GRIP: u64 = id("descending_grip");
const OUTER_GRIP: u64 = id("outer_grip");
const INNER_GRIP: u64 = id("inner_grip");
const NAV_ITEM_BASE: u64 = id("nav_item");
const RESET_PLAYGROUND: u64 = id("reset_playground");

const SIDEBAR_MIN_W: u16 = 160;
const SIDEBAR_MAX_W: u16 = 416;
const SIDEBAR_DEFAULT_W: u16 = 200;
const FRAME_MIN_W: u16 = 240;
const FRAME_MAX_W: u16 = 920;
const SQUASH_MIN_H: u16 = 150;
const SQUASH_MAX_H: u16 = 380;
const SQUASH_DEFAULT_H: u16 = 190;
const DESCENDING_MIN_W: u16 = 450;
const OUTER_MIN_W: u16 = 340;
const INNER_MIN_W: u16 = 240;
const INNER_MARGIN_W: u16 = 52;
const DEFAULT_FRAME_W: [u16; 4] = [620, 560, 580, 720];
const DEFAULT_INNER_W: u16 = 340;

const PAGE_FLOOR: u16 = 360;
const PAGE_CEIL: u16 = 1400;
const MAIN_FLOOR: u16 = 360;
const MAIN_CEIL: u16 = 1200;
const SLOT_FLOOR: u16 = 240;
const SLOT_CEIL: u16 = 520;
const PLAY_FLOOR: u16 = 240;
const PLAY_CEIL: u16 = 840;
const DESCENDING_FLOOR: u16 = 450;
const DESCENDING_CEIL: u16 = 900;
const OUTER_FLOOR: u16 = 340;
const OUTER_CEIL: u16 = 900;
const INNER_FLOOR: u16 = 240;
const INNER_CEIL: u16 = 560;

const SLOT_WIDTHS: [u16; 3] = [240, 380, 520];
const SIDEBAR_LINKS: [&str; 5] = [
    "Overview",
    "Collections",
    "Recently added",
    "Shared with me",
    "Archive",
];
const BAR_LINKS: [&str; 3] = ["Browse", "Upload", "Settings"];

const SHOT_WIDTH: u16 = 48;
const SHOT_HEIGHT: u16 = 27;
const SHOT_PIXELS_LEN: usize = SHOT_WIDTH as usize * SHOT_HEIGHT as usize;
static SHOT_PIXELS: [[u8; 4]; SHOT_PIXELS_LEN] = paint_shot();

const HERO_LEDE: &str = "Everything on this page scales. The same card function sits inside a \
                         240 px slot, a 380 px slot and a 520 px slot at the same time (each \
                         capped to 100% width), while each PAGE badge binds to the viewport.";
const VERDICT_CQ: &str = "Each card is sized by its own slot track (240..520 px). The narrow \
                          slot gets tighter padding, smaller type and softer corners, and every \
                          slot shrinks smoothly once the column narrows past its width.";
const VERDICT_FIXED: &str = "No cq tracks active. All three cards, the title, the sidebar and \
                             the drawer stay at static desktop pixel sizes regardless of slot \
                             width, sidebar width or window width.";
const DRAWER_COPY: &str = "Resize the window while this drawer is open. Under cq-lerp its width, \
                           padding and spacing follow the named PAGE track with 0 guest cycles.";
const DESCENDING_COPY: &str = "Both bars ask for 416 px when narrow and 32 px when wide. Classic \
                               CSS clamp(416px, ..., 32px) stays stuck at MIN whenever MIN > MAX. \
                               NAK cq_w(416, 32) interpolates cleanly in either direction.";
const CURVES_COPY: &str = "Same bounds (64 px to 520 px), same container track. Linear and \
                           smoothstep meet at floor, midpoint and ceil, and separate at the \
                           quarters.";
const NESTED_COPY: &str = "Drag INNER to move only the unnamed bar. Drag OUTER to move only the \
                           bar bound with cq_of(OUTER).";

const BACKDROP_ALPHA: u8 = 0x99;
const TINT_ALPHA: u8 = 0x26;
const BAR_TINT_ALPHA: u8 = 0x38;

#[rustfmt::skip]
struct App {
    tab           : u32,
    use_cq        : bool,
    drawer_open   : bool,
    active_nav    : u8,
    sidebar_w     : u16,
    frame_w       : [u16; 4],
    squash_h      : u16,
    inner_frame_w : u16,
    drag_handle   : u64,
    drag_start_x  : i32,
    drag_start_y  : i32,
    drag_start_w  : u16,
    drag_start_h  : u16,
}

fn init(app: &mut App) {
    app.tab = TAB_TWO_WAYS;
    app.use_cq = true;
    app.drawer_open = false;
    app.active_nav = 0;
    app.sidebar_w = SIDEBAR_DEFAULT_W;
    app.frame_w = DEFAULT_FRAME_W;
    app.squash_h = SQUASH_DEFAULT_H;
    app.inner_frame_w = DEFAULT_INNER_W;
    app.drag_handle = 0;
    app.drag_start_x = 0;
    app.drag_start_y = 0;
    app.drag_start_w = 0;
    app.drag_start_h = 0;
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    // === Step 0. One-time first-frame setup ===
    if frame.is_first_frame() {
        init(app);
    }

    // === Step 1. Read frame input and update app state ===
    apply_clicks(app, frame.clicked_id());
    apply_drag(frame, app);

    // === Step 2. Emit the UI tree ===
    let track_root = app.tab == TAB_PLAYGROUND || app.use_cq;
    let root_base = Style::new().col().scroll_y().bg(ui.theme.bg);
    let root = if track_root {
        root_base.cq_track(PAGE_FLOOR, PAGE_CEIL).cq_name(PAGE)
    } else {
        root_base.to_ext()
    };
    ui.container(root, |ui| {
        write_mode_bar(ui, app);
        if app.tab == TAB_TWO_WAYS {
            write_two_ways(ui, app);
        } else {
            write_playground(ui, app);
        }
        if app.drawer_open && app.tab == TAB_TWO_WAYS {
            write_drawer(ui);
        }
    });
}

fn apply_clicks(app: &mut App, clicked_id: u64) {
    match clicked_id {
        CHOOSE_TWO_WAYS => {
            app.tab = TAB_TWO_WAYS;
            app.drag_handle = 0;
        }
        CHOOSE_PLAYGROUND => {
            app.tab = TAB_PLAYGROUND;
            app.drawer_open = false;
            app.drag_handle = 0;
        }
        CHOOSE_CQ => app.use_cq = true,
        CHOOSE_FIXED => app.use_cq = false,
        OPEN_DRAWER => app.drawer_open = true,
        CLOSE_DRAWER | DRAWER_BACKDROP => app.drawer_open = false,
        RESET_PLAYGROUND => {
            app.frame_w = DEFAULT_FRAME_W;
            app.squash_h = SQUASH_DEFAULT_H;
            app.inner_frame_w = DEFAULT_INNER_W;
        }
        _ => {
            for index in 0..SIDEBAR_LINKS.len() {
                if clicked_id == child_id(NAV_ITEM_BASE, index as u64) {
                    app.active_nav = index as u8;
                }
            }
        }
    }
}

fn apply_drag(frame: &Frame, app: &mut App) {
    for event in frame.events() {
        let Some(pointer) = event.pointer() else {
            continue;
        };
        let x = pointer.x_subpx / SUBPX_PER_UNIT;
        let y = pointer.y_subpx / SUBPX_PER_UNIT;
        match pointer.action {
            POINTER_ACTION_DOWN => {
                if let Some(start_w) = read_handle_width(app, frame.clicked_id()) {
                    app.drag_handle = frame.clicked_id();
                    app.drag_start_x = x;
                    app.drag_start_y = y;
                    app.drag_start_w = start_w;
                    app.drag_start_h = app.squash_h;
                }
            }
            POINTER_ACTION_MOVE => {
                if app.drag_handle != 0 {
                    if (pointer.buttons & POINTER_BUTTON_PRIMARY) == 0 {
                        app.drag_handle = 0;
                    } else {
                        let target_w = i32::from(app.drag_start_w) + (x - app.drag_start_x);
                        let target_h = i32::from(app.drag_start_h) + (y - app.drag_start_y);
                        write_handle_size(app, app.drag_handle, target_w, target_h);
                    }
                }
            }
            POINTER_ACTION_UP | POINTER_ACTION_CANCEL
                if (pointer.buttons & POINTER_BUTTON_PRIMARY) == 0 =>
            {
                app.drag_handle = 0;
            }
            _ => {}
        }
    }
}

fn read_handle_width(app: &App, handle: u64) -> Option<u16> {
    match handle {
        SIDEBAR_GRIP => Some(app.sidebar_w),
        SQUASH_GRIP => Some(app.frame_w[0]),
        CURVES_GRIP => Some(app.frame_w[1]),
        DESCENDING_GRIP => Some(app.frame_w[2]),
        OUTER_GRIP => Some(app.frame_w[3]),
        INNER_GRIP => Some(app.inner_frame_w),
        _ => None,
    }
}

fn write_handle_size(app: &mut App, handle: u64, width: i32, height: i32) {
    match handle {
        SIDEBAR_GRIP => {
            app.sidebar_w = width.clamp(SIDEBAR_MIN_W.into(), SIDEBAR_MAX_W.into()) as u16;
        }
        SQUASH_GRIP => {
            app.frame_w[0] = width.clamp(FRAME_MIN_W.into(), FRAME_MAX_W.into()) as u16;
            app.squash_h = height.clamp(SQUASH_MIN_H.into(), SQUASH_MAX_H.into()) as u16;
        }
        CURVES_GRIP => {
            app.frame_w[1] = width.clamp(FRAME_MIN_W.into(), FRAME_MAX_W.into()) as u16;
        }
        DESCENDING_GRIP => {
            app.frame_w[2] = width.clamp(DESCENDING_MIN_W.into(), FRAME_MAX_W.into()) as u16;
        }
        OUTER_GRIP => {
            let outer = width.clamp(OUTER_MIN_W.into(), FRAME_MAX_W.into()) as u16;
            app.frame_w[3] = outer;
            let max_inner = outer.saturating_sub(INNER_MARGIN_W).max(INNER_MIN_W);
            app.inner_frame_w = app.inner_frame_w.min(max_inner);
        }
        INNER_GRIP => {
            let max_inner = app.frame_w[3]
                .saturating_sub(INNER_MARGIN_W)
                .max(INNER_MIN_W);
            app.inner_frame_w = width.clamp(INNER_MIN_W.into(), max_inner.into()) as u16;
        }
        _ => {}
    }
}

fn write_mode_bar(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    let bar = Style::new()
        .row()
        .expand_w()
        .h(48)
        .pad_xy(16, 0)
        .center_cross()
        .gap(10)
        .bg(theme.card)
        .border_bottom(theme.border, 1);
    ui.container(bar, |ui| {
        let tabs = ui.style_choice_group().row();
        ui.container(tabs, |ui| {
            ui.choice(CHOOSE_TWO_WAYS, "Two ways", app.tab == TAB_TWO_WAYS);
            ui.choice(CHOOSE_PLAYGROUND, "Playground", app.tab == TAB_PLAYGROUND);
        });
        ui.badge("0 guest cycles on window resize", Tone::Success);
        ui.spacer();
        if app.tab == TAB_TWO_WAYS {
            let modes = ui.style_choice_group().row();
            ui.container(modes, |ui| {
                ui.choice(CHOOSE_CQ, "cq-lerp", app.use_cq);
                ui.choice(CHOOSE_FIXED, "fixed", !app.use_cq);
            });
        } else {
            ui.button(RESET_PLAYGROUND, "Reset sizes", Variant::Secondary);
        }
    });
}

fn write_two_ways(ui: &mut Ui, app: &App) {
    ui.container(Style::new().row().expand_w(), |ui| {
        write_sidebar(ui, app);
        ui.resize_edge_x(SIDEBAR_GRIP, app.drag_handle == SIDEBAR_GRIP);
        write_main_column(ui, app);
    });
}

fn write_sidebar(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    let base = Style::new()
        .col()
        .w(app.sidebar_w)
        .expand_h()
        .min_h(540)
        .bg(theme.card)
        .border_right(theme.border, 1)
        .cq_pad(10, 20)
        .cq_gap(4, 10);
    let side = if app.use_cq {
        base.cq_track(SIDEBAR_MIN_W, SIDEBAR_MAX_W)
    } else {
        base
    };
    ui.container(side, |ui| {
        let heading_row = Style::new()
            .row()
            .expand_w()
            .space_between()
            .center_cross()
            .gap(4);
        ui.container(heading_row, |ui| {
            let heading = Style::new()
                .bold()
                .text_color(theme.text_muted)
                .cq_font_size(14, 18);
            ui.text(heading, "LIBRARY");
            let width_tag = Style::new().mono().font_size(14).text_color(theme.text);
            ui.text(width_tag, (u32::from(app.sidebar_w), " px"));
        });
        for (index, label) in SIDEBAR_LINKS.iter().enumerate() {
            let is_active = app.active_nav == index as u8;
            let bg = if is_active {
                with_alpha(theme.primary, TINT_ALPHA)
            } else {
                0
            };
            let text_color = if is_active { theme.primary } else { theme.text };
            let link = Style::new()
                .expand_w()
                .no_select()
                .id(child_id(NAV_ITEM_BASE, index as u64))
                .bg(bg)
                .text_color(text_color)
                .hover(Paint::new().bg(theme.surface_hover))
                .active(Paint::new().bg(theme.surface_active))
                .cq_pad_xy([6, 14], [5, 10])
                .cq_font_size(14, 18)
                .cq_radius(4, 10);
            let link = if is_active { link.bold() } else { link };
            ui.text(link, *label);
        }
        let footer = Style::new()
            .expand_w()
            .pad_xy(0, 12)
            .font_size(14)
            .bold()
            .text_color(theme.primary);
        ui.text(footer, "Drag right edge ->");
    });
}

fn write_main_column(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    let col_base = Style::new().col().expand_w();
    let col = if app.use_cq {
        col_base.cq_track(MAIN_FLOOR, MAIN_CEIL)
    } else {
        col_base.to_ext()
    };
    ui.container(col, |ui| {
        let header = Style::new()
            .row()
            .wrap()
            .expand_w()
            .space_between()
            .center_cross()
            .bg(theme.card)
            .border_bottom(theme.border, 1)
            .cq_pad_xy([10, 26], [8, 14])
            .cq_gap(8, 18);
        ui.container(header, |ui| {
            let mark = Style::new().bold().cq_font_size(14, 22);
            ui.text(mark, "APERTURE");
            let nav = Style::new().row().center_cross().cq_gap(8, 20);
            ui.container(nav, |ui| {
                for label in BAR_LINKS {
                    let link = Style::new()
                        .text_color(theme.text_muted)
                        .cq_font_size(14, 18);
                    ui.text(link, label);
                }
                ui.button(OPEN_DRAWER, "Details", Variant::Secondary);
            });
        });

        let main_body = Style::new()
            .col()
            .expand_w()
            .cq_pad_xy([12, 26], [12, 20])
            .cq_gap(10, 16);
        ui.container(main_body, |ui| {
            let title = Style::new().bold().wrap().expand_w().cq_font_size(22, 36);
            ui.text(title, "One card, three containers, one viewport.");
            let lede = Style::new()
                .wrap()
                .expand_w()
                .max_w(640)
                .text_color(theme.text_muted)
                .cq_font_size(14, 17);
            ui.text(lede, HERO_LEDE);

            let tri = Style::new().row().wrap().expand_w().cq_gap(12, 20);
            ui.container(tri, |ui| {
                for slot_w in SLOT_WIDTHS {
                    write_card_slot(ui, slot_w, app.use_cq);
                }
            });

            let verdict_box = Style::new()
                .col()
                .expand_w()
                .pad_xy(14, 10)
                .radius(6)
                .bg(theme.card)
                .border(theme.border, 1);
            ui.container(verdict_box, |ui| {
                let text = if app.use_cq {
                    VERDICT_CQ
                } else {
                    VERDICT_FIXED
                };
                let style = Style::new()
                    .wrap()
                    .expand_w()
                    .font_size(14)
                    .text_color(theme.text_muted);
                ui.text(style, text);
            });
        });
    });
}

fn write_card_slot(ui: &mut Ui, slot_w: u16, use_cq: bool) {
    let theme = ui.theme;
    // Matches CSS width slot_w with max-width 100 percent so slots shrink inside narrow panes
    let base = Style::new().col().w_permille(1000).max_w(slot_w).gap(8);
    let slot = if use_cq {
        base.cq_track(SLOT_FLOOR, SLOT_CEIL)
    } else {
        base
    };
    ui.container(slot, |ui| {
        write_card(ui);
        ui.container(Style::new().row().expand_w().center_main(), |ui| {
            let caption = Style::new().mono().font_size(14).text_color(theme.text);
            ui.text(caption, (u32::from(slot_w), " px slot"));
        });
    });
}

fn write_card(ui: &mut Ui) {
    let theme = ui.theme;
    let card = Style::new()
        .col()
        .expand_w()
        .bg(theme.surface)
        .border(theme.border, 1)
        .cq_pad(6, 14)
        .cq_gap(6, 14)
        .cq_radius(6, 18)
        .cq_shadow(3, 14);
    ui.container(card, |ui| {
        let shot = Style::new()
            .expand_w()
            .cq_linear()
            .cq_h(120, 260)
            .cq_radius(4, 12)
            .fit_fill()
            .pixelated();
        ui.pixels(shot, &SHOT_PIXELS, SHOT_WIDTH, SHOT_HEIGHT);
        let body = Style::new()
            .col()
            .expand_w()
            .cq_pad_xy([4, 10], [2, 8])
            .cq_gap(4, 10);
        ui.container(body, |ui| {
            let head = Style::new()
                .row()
                .wrap()
                .expand_w()
                .space_between()
                .center_cross()
                .gap(6);
            ui.container(head, |ui| {
                let heading = Style::new().bold().cq_font_size(14, 24);
                ui.text(heading, "Northern Light");
                // Bound to the named PAGE track so it stays uniform across all three slot widths
                let page_badge = Style::new()
                    .center_main()
                    .center_cross()
                    .no_select()
                    .bg(with_alpha(theme.primary, TINT_ALPHA))
                    .border(theme.primary, 1)
                    .text_color(theme.primary)
                    .cq_of(PAGE)
                    .cq_pad_xy([5, 10], [2, 4])
                    .cq_font_size(14, 16)
                    .cq_radius(5, 10);
                ui.text(page_badge, "PAGE");
            });
            let meta = Style::new()
                .row()
                .wrap()
                .expand_w()
                .space_between()
                .center_cross()
                .gap(6);
            ui.container(meta, |ui| {
                let label = Style::new()
                    .text_color(theme.text_muted)
                    .cq_font_size(14, 18);
                ui.text(label, "Iceland");
                ui.text(label, "34 frames");
            });
        });
    });
}

fn write_drawer(ui: &mut Ui) {
    let theme = ui.theme;
    let backdrop = Style::new()
        .overlay()
        .expand_w()
        .expand_h()
        .no_select()
        .bg(with_alpha(theme.bg, BACKDROP_ALPHA))
        .id(DRAWER_BACKDROP);
    let panel = Style::new()
        .col()
        .overlay()
        .anchor_right()
        .expand_h()
        .bg(theme.surface)
        .border_left(theme.border, 1)
        .shadow(16)
        .id(child_id(DRAWER_BACKDROP, 1))
        .cq_of(PAGE)
        .cq_w(260, 440)
        .cq_pad(16, 32)
        .cq_gap(10, 18);
    ui.container(backdrop, |ui| {
        ui.container(panel, |ui| {
            let head = Style::new()
                .row()
                .expand_w()
                .space_between()
                .center_cross()
                .gap(8);
            ui.container(head, |ui| {
                let title = Style::new().bold().cq_of(PAGE).cq_font_size(16, 22);
                ui.text(title, "Northern Light");
                ui.button(CLOSE_DRAWER, "Close", Variant::Secondary);
            });
            let copy = Style::new()
                .wrap()
                .expand_w()
                .text_color(theme.text_muted)
                .cq_of(PAGE)
                .cq_font_size(14, 16);
            ui.text(copy, DRAWER_COPY);
            let spec = Style::new()
                .col()
                .expand_w()
                .pad(12)
                .gap(6)
                .radius(8)
                .bg(theme.card)
                .border(theme.border, 1);
            ui.container(spec, |ui| {
                let row_style = Style::new().mono().font_size(14).text_color(theme.primary);
                ui.text(row_style, "cq_of(PAGE)");
                ui.text(row_style, "cq_w(260, 440)");
                ui.text(row_style, "cq_pad(16, 32)");
                ui.text(row_style, "cq_gap(10, 18)");
            });
        });
    });
}

fn write_playground(ui: &mut Ui, app: &App) {
    let page = Style::new()
        .col()
        .expand_w()
        .cq_pad_xy([16, 36], [16, 28])
        .cq_gap(18, 28);
    ui.container(page, |ui| {
        write_squash_section(ui, app);
        write_curves_section(ui, app);
        write_descending_section(ui, app);
        write_nested_section(ui, app);
    });
}

fn write_squash_section(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    write_section_heading(
        ui,
        "1. Geometry and squash (corner X+Y resize)",
        "Drag the bottom-right corner grip to resize both width and height. Width shrinks while \
         height, corner radius and shadow grow, beside a circular avatar and a fluid button.",
    );
    write_draggable_frame(
        ui,
        app.frame_w[0],
        Some(app.squash_h),
        SQUASH_GRIP,
        app.drag_handle == SQUASH_GRIP,
        PLAY_FLOOR,
        PLAY_CEIL,
        0,
        |ui| {
            let items = Style::new()
                .row()
                .wrap()
                .expand_w()
                .center_cross()
                .cq_gap(12, 24);
            ui.container(items, |ui| {
                let squash = Style::new()
                    .center_main()
                    .center_cross()
                    .no_select()
                    .bold()
                    .bg(theme.primary)
                    .text_color(theme.on_primary)
                    .cq_w(180, 76)
                    .cq_h(44, 112)
                    .cq_radius(8, 36)
                    .cq_shadow(2, 18)
                    .cq_font_size(14, 19);
                ui.text(squash, "Squash");

                let avatar = Style::new()
                    .center_main()
                    .center_cross()
                    .no_select()
                    .bold()
                    .bg(with_alpha(theme.success, BAR_TINT_ALPHA))
                    .border(theme.success, 2)
                    .text_color(theme.success)
                    .cq_w(38, 82)
                    .cq_h(38, 82)
                    .cq_radius(19, 41)
                    .cq_font_size(14, 26);
                ui.text(avatar, "NK");

                let pill = Style::new()
                    .center_main()
                    .center_cross()
                    .no_select()
                    .bold()
                    .bg(theme.card)
                    .border(theme.border, 1)
                    .text_color(theme.text)
                    .cq_pad_xy([10, 28], [6, 16])
                    .cq_radius(6, 18)
                    .cq_font_size(14, 20);
                ui.text(pill, "Fluid pad + font");
            });
        },
    );
}

fn write_curves_section(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    write_section_heading(ui, "2. Linear against smoothstep", CURVES_COPY);
    write_draggable_frame(
        ui,
        app.frame_w[1],
        None,
        CURVES_GRIP,
        app.drag_handle == CURVES_GRIP,
        PLAY_FLOOR,
        PLAY_CEIL,
        0,
        |ui| {
            let linear_bar = Style::new()
                .center_cross()
                .pad_xy(10, 0)
                .h(30)
                .radius(6)
                .no_select()
                .bold()
                .font_size(14)
                .bg(with_alpha(theme.warning, BAR_TINT_ALPHA))
                .border(theme.warning, 1)
                .text_color(theme.warning)
                .cq_w(64, 520)
                .cq_linear();
            ui.text(linear_bar, "linear");

            let eased_bar = Style::new()
                .center_cross()
                .pad_xy(10, 0)
                .h(30)
                .radius(6)
                .no_select()
                .bold()
                .font_size(14)
                .bg(with_alpha(theme.primary, BAR_TINT_ALPHA))
                .border(theme.primary, 1)
                .text_color(theme.primary)
                .cq_w(64, 520);
            ui.text(eased_bar, "smoothstep");
        },
    );
}

fn write_descending_section(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    write_section_heading(ui, "3. Descending range, before and after", DESCENDING_COPY);
    write_draggable_frame(
        ui,
        app.frame_w[2],
        None,
        DESCENDING_GRIP,
        app.drag_handle == DESCENDING_GRIP,
        DESCENDING_FLOOR,
        DESCENDING_CEIL,
        0,
        |ui| {
            let stuck_bar = Style::new()
                .center_cross()
                .pad_xy(10, 0)
                .w(416)
                .h(30)
                .radius(6)
                .no_select()
                .bold()
                .font_size(14)
                .bg(with_alpha(theme.danger, BAR_TINT_ALPHA))
                .border(theme.danger, 1)
                .text_color(theme.danger);
            ui.text(stuck_bar, "CSS clamp(416, ..., 32) stuck at 416 px");

            let fluid_bar = Style::new()
                .center_cross()
                .pad_xy(10, 0)
                .h(30)
                .radius(6)
                .no_select()
                .bold()
                .font_size(14)
                .bg(with_alpha(theme.success, BAR_TINT_ALPHA))
                .border(theme.success, 1)
                .text_color(theme.success)
                .cq_w(416, 32);
            ui.text(fluid_bar, "cq_w(416, 32)");
        },
    );
}

fn write_nested_section(ui: &mut Ui, app: &App) {
    let theme = ui.theme;
    write_section_heading(ui, "4. Nested vs named track", NESTED_COPY);
    write_draggable_frame(
        ui,
        app.frame_w[3],
        None,
        OUTER_GRIP,
        app.drag_handle == OUTER_GRIP,
        OUTER_FLOOR,
        OUTER_CEIL,
        OUTER,
        |ui| {
            let label = Style::new().mono().font_size(14).text_color(theme.text);
            ui.text(label, ("OUTER track (", u32::from(app.frame_w[3]), " px)"));
            write_draggable_frame(
                ui,
                app.inner_frame_w,
                None,
                INNER_GRIP,
                app.drag_handle == INNER_GRIP,
                INNER_FLOOR,
                INNER_CEIL,
                0,
                |ui| {
                    ui.text(
                        label,
                        ("INNER track (", u32::from(app.inner_frame_w), " px)"),
                    );
                    let inner_bar = Style::new()
                        .center_cross()
                        .pad_xy(10, 0)
                        .h(28)
                        .radius(6)
                        .no_select()
                        .bold()
                        .font_size(14)
                        .bg(with_alpha(theme.success, BAR_TINT_ALPHA))
                        .border(theme.success, 1)
                        .text_color(theme.success)
                        .cq_w(44, 210);
                    ui.text(inner_bar, "nearest (INNER)");

                    let outer_bar = Style::new()
                        .center_cross()
                        .pad_xy(10, 0)
                        .h(28)
                        .radius(6)
                        .no_select()
                        .bold()
                        .font_size(14)
                        .bg(with_alpha(theme.primary, BAR_TINT_ALPHA))
                        .border(theme.primary, 1)
                        .text_color(theme.primary)
                        .cq_of(OUTER)
                        .cq_w(44, 210);
                    ui.text(outer_bar, "cq_of(OUTER)");
                },
            );
        },
    );
}

fn write_section_heading(ui: &mut Ui, title: &str, subtitle: &str) {
    let theme = ui.theme;
    ui.container(Style::new().col().expand_w().gap(4), |ui| {
        ui.text(Style::new().bold().font_size(18), title);
        let desc = Style::new()
            .wrap()
            .expand_w()
            .max_w(680)
            .font_size(14)
            .text_color(theme.text_muted);
        ui.text(desc, subtitle);
    });
}

#[allow(clippy::too_many_arguments)]
fn write_draggable_frame(
    ui: &mut Ui,
    width: u16,
    corner_height: Option<u16>,
    grip_id: u64,
    is_dragging: bool,
    floor: u16,
    ceil: u16,
    track_name: u8,
    children: impl FnOnce(&mut Ui),
) {
    let theme = ui.theme;
    ui.container(Style::new().row(), |ui| {
        let box_style = Style::new()
            .col()
            .w(width)
            .h(corner_height.unwrap_or(0))
            .pad(14)
            .gap(10)
            .radius(8)
            .bg(theme.surface)
            .border(theme.border, 1)
            .cq_track(floor, ceil)
            .cq_name(track_name);
        ui.container(box_style, |ui| {
            let meta = Style::new()
                .row()
                .expand_w()
                .space_between()
                .center_cross()
                .gap(8);
            ui.container(meta, |ui| {
                let tag = Style::new().mono().font_size(14).text_color(theme.text);
                ui.text(tag, ("track ", u32::from(floor), "..", u32::from(ceil)));
                let live = Style::new()
                    .mono()
                    .bold()
                    .font_size(14)
                    .text_color(if is_dragging {
                        theme.primary
                    } else {
                        theme.text
                    });
                if let Some(height) = corner_height {
                    ui.text(live, (u32::from(width), "x", u32::from(height), " px"));
                } else {
                    ui.text(live, (u32::from(width), " px"));
                }
            });
            children(ui);
            if corner_height.is_some() {
                ui.resize_corner(grip_id, is_dragging);
            }
        });
        if corner_height.is_none() {
            ui.resize_edge_x(grip_id, is_dragging);
        }
    });
}

const fn paint_shot() -> [[u8; 4]; SHOT_PIXELS_LEN] {
    let w = SHOT_WIDTH as u32;
    let h = SHOT_HEIGHT as u32;
    let max_t = (w - 1) + (h - 1);
    let mut pixels = [[0; 4]; SHOT_PIXELS_LEN];
    let mut y = 0;
    while y < h {
        let mut x = 0;
        while x < w {
            let t = x + y;
            let r = 0x52 - (t * (0x52 - 0x2A)) / max_t;
            let g = 0x6B + (t * (0xB8 - 0x6B)) / max_t;
            let b = 0xE8 - (t * (0xE8 - 0xC6)) / max_t;
            pixels[(y * w + x) as usize] = [r as u8, g as u8, b as u8, 0xFF];
            x += 1;
        }
        y += 1;
    }
    pixels
}

nak_main!(
    render,
    state: App = App {
        tab: 0,
        use_cq: false,
        drawer_open: false,
        active_nav: 0,
        sidebar_w: 0,
        frame_w: [0; 4],
        squash_h: 0,
        inner_frame_w: 0,
        drag_handle: 0,
        drag_start_x: 0,
        drag_start_y: 0,
        drag_start_w: 0,
        drag_start_h: 0,
    },
    title = "Fluid (cq-lerp)",
    description = "Interactive container-query linear interpolation demo with draggable containers"
);
