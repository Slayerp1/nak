use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::env;
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process;
use std::rc::Rc;
use std::sync::OnceLock;
use std::sync::mpsc::Sender;
use std::thread;

use super::devtools::{DEVTOOLS_CORNER, DEVTOOLS_LEFT_EDGE, DEVTOOLS_PANEL, DEVTOOLS_TOP_EDGE};
use super::ui::{BAR_PADDING_X, CAPTURE_PILL, KEY_PANEL, LOADING_PILL, SPINNER_ID_NAME, VIEW_BAR, format_same_key};
use super::*;
use crate::console::LineKind;
use crate::data_dir::tests::{TempDir, build_named_data_dir};
use crate::data_dir::{DataDirSignals, build_home_data_dir, build_portable_dir, find_data_dir, find_move_target};
use crate::encoded_images::tests::PNG;
use crate::encoded_images::{DecodedLevels, EncodedId, decode_levels, parse_header};
use crate::glyphs::{GLYPH_PAGE_BYTES, GLYPH_PAGE_PAIR_BYTES, HostFonts, KEYBOARD_ICON_TEXT, SystemQuery};
use crate::gpu_primitive::{
    IMAGE_SLOT_NONE, PRIM_KIND_BOX, PRIM_KIND_COLOR_FIELD, PRIM_KIND_GLYPH_GRAY, PRIM_KIND_IMAGE,
};
use crate::input_region::HostEnvironment;
use crate::layout::tests::{
    SCROLLED_LIST, build_image_record, build_list_frame, collect_dot_colors, collect_subtree, collect_thumbs,
    find_anchor, has_cut_line,
};
use crate::layout::{
    LayoutSolver, MASK_CHAR, MAX_DRAWN_VIEW_AREAS, NodeRect, PIXELS_LEAF, TEXT_INPUT_LEAF, count_wrapped_lines,
    measure_text_width,
};
use crate::measure::measure;
use crate::net::test_support::{LocalServer, build_idle_client, build_recording_client, connect_client, create_folder};
use crate::net::{CallResult, Fetched, FetchedApp, LoadError, LoadTimings, PublisherChain, RemoteLoad, Transports};
use crate::os::clipboard::take_copied_text;
use crate::os::files::{FolderOwner, take_opened_urls};
use crate::os::fonts::{FaceStyle, SystemFont};
use crate::pages::{OPEN_KEYBOARD_SHORTCUTS, pick_key_colors};
use crate::pins::tests::{KEY_A, PINNED_SECS, build_memory_pins, build_test_image, open_store, record};
use crate::pins::{KeyStatus, PINS_FILE_NAME, SameKey};
use crate::pipeline::{build_guests, filter_primitives, find_sticky_bar, read_guest_elf};
use crate::renderer::{CLEAR_RGBA, ImageTable, MAX_DRAWN_BYTES, RING_SLOT_BYTES};
use crate::sandbox::test_support::{
    DATA_PICTURE, NOP, TEST_KEY, TITLE_ADDRESS, add_asset_index_record, build_banded_frame_image,
    build_extended_frame_image, build_field_steps_image, build_filled_field_image,
    build_flagged_requesting_frame_image, build_focusing_frame_image, build_holding_frame_image,
    build_hovering_frame_image, build_listed_image, build_navigating_input_image, build_panic_image,
    build_redrawing_picture_frame_image, build_repeated_frame_image, build_request, build_requesting_frame_image,
    build_rotated_key, build_slow_timed_redraw_image, build_static_frame_image, build_timed_redraw_image,
    build_waking_frame_image, counted_loop_image, counted_output_loop_image, rotate_image, sign_code, signed_image,
    test_header,
};
use crate::scale::{DEFAULT_ZOOM_PCT, ZOOM_STEPS, rescale_device_px, to_logical_size};
use crate::screenshot::solve_and_decode_pictures;
use crate::scroll::{
    DEFAULT_WHEEL_LINES, SCROLLBAR_BAND_PX, SCROLLBAR_HOT_THUMB_PX, SCROLLBAR_THUMB_PX, SavedScroll, ScrollPreferences,
    ScrollTarget, ScrollThumb,
};
use crate::settings::tests::read_temp_settings;
use crate::settings::{FirstRun, HeldDataDir, Settings, SettingsAction, SettingsState};
use crate::sim_world::network::{Answer, SimNet};
use crate::theme::{SLATE, Theme};
use crate::tooltip::TOOLTIP_DELAY;
use crate::view::path_images::MAX_PICTURE_FILE_BYTES;
use crate::view::tests::{
    PUBLIC_ADDRESS, SentEvent, build_catalog_apps, build_fetched, build_fetched_app, build_fetched_image,
    build_image_table, build_picture_file, build_rotated_app, count_catalog_links, create_test_instance,
    find_pin_failure_button, open_catalog_view, open_path_picture_view, open_path_picture_view_at, open_picture_view,
    open_rodata_picture_view, parse_public_remote, parse_public_remote_with_key,
};
use crate::view::{
    GuestAddress, HOT_FRAME_INSTRUCTIONS, INDEX_ROW_OP, PIXEL_BUDGET_LINE, SLOW_REDRAW_JOBS, US_PER_SECOND,
};
use decode_threads::{DecodeReply, DecodeResult};
use nak_abi::element::{
    A11Y_DISABLED, A11Y_INVALID, A11Y_MODAL, A11Y_TAKES_POINTER, A11Y_TOGGLED, A11Y_TOOLTIP_WHEN_CUT, ALIGN_SIDE_LEFT,
    ALIGN_SIDE_RIGHT, COLOR_FIELD_ALPHA, CONTAINER_COL, CONTAINER_ROW, EXT_LINK, EXT_MORE, FONT_BOLD, FONT_ELLIPSIS,
    FONT_ITALIC, FONT_MONO, HEADING_LEVEL_SHIFT, LAYER_ALIGN_INSIDE, LAYOUT_EXPAND_H, LAYOUT_EXPAND_W,
    LAYOUT_NO_SELECT, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, LAYOUT_WIDTH_PERMILLE, LEAF_KIND_MASK, PLACEMENT_OVERLAY,
    PLACEMENT_SHIFT, PLACEMENT_TOP_LAYER, ROLE_BUTTON, ROLE_DIALOG, ROLE_HEADER_ROW, ROLE_HEADING, ROLE_NONE,
    ROLE_RADIO, ROLE_RADIO_GROUP, ROLE_SLIDER, ROLE_TABLE, ROLE_TOOLTIP, SLIDER_KEY_NONE, UiElement, WATCH_SHIFT,
    WATCH_SIZE_AND_VISIBILITY,
};
use nak_abi::event::{
    ENV_DARK, ENV_HIGH_CONTRAST, EVENT_KEY_DOWN, EVENT_KEY_UP, EVENT_TEXT_COMMITTED, POINTER_ACTION_DOWN,
    POINTER_ACTION_MOVE, POINTER_BUTTON_MIDDLE, POINTER_BUTTON_PRIMARY, POINTER_BUTTON_SECONDARY, WHEEL_UNIT_LINE,
    WHEEL_UNIT_PIXEL,
};
use nak_abi::frame::{
    FRAME_INPUT_HIDDEN, FRAME_INPUT_SHOWN, FRAME_OUTPUT_HOLD, FRAME_OUTPUT_HOVER_WAKE, FRAME_OUTPUT_REQUEST_CAPTURE,
    FRAME_OUTPUT_REQUEST_REDRAW,
};
use nak_abi::key;
use nak_abi::queue::{CQE_OUTCOME_TRANSPORT_ERROR, OP_QUERY, OP_SCROLL_INTO_VIEW, Sqe};
use nak_abi::rotation::PublisherIdentity;
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_PROTOCOL_ERROR,
    TRANSPORT_ERR_TIMEOUT,
};
use nak_pack::asset_index::encode_asset_index;
use nak_transport::Transport;
use nak_ui::{
    CLOSABLE_TAB_MIN_WIDTH, INACTIVE_TAB_MIN_WIDTH, TAB_FONT_SIZE, calculate_tab_label_width, child_id, option_id,
    select_list_id,
};
use winit::event::MouseButton;
use winit::keyboard::NamedKey::{ArrowDown, ArrowUp, End, Home, PageDown, Space};

const OTHER_SIGNING_KEY: [u8; 32] = [0x2A; 32];
const ANIMATE: u64 = id("animate");
const INPUT_LINE: u64 = id("input_line");
const FIELD_ID_NAME: &str = "field";
const FOCUS_FIELD: u64 = id("focus_field");
const SENT: u64 = id("sent");
const NOTES: u64 = id("notes");
const MESSAGE: u64 = id("message");
const NAME: u64 = id("name");
const READ_ONLY_FIELD: u64 = id("read_only_field");
const SUBMIT: u64 = id("submit");
const CANVAS: u64 = id("wave_canvas");
const OPEN_MODAL: u64 = id("open_modal");
const CLOSE_MODAL: u64 = id("close_modal");
const SHOWCASE_BAR_ONE_ROW_W: u32 = 1000;
const SHOWCASE_THUMBNAIL: u64 = item_id("thumbnail", 0);
const SHOWCASE_PROGRESS: u64 = id("progress");
const SHOWCASE_FLUID_CARD: u64 = id("fluid_card");
const SHOWCASE_SECTION_ID_NAME: &str = "section";
const SHOWCASE_MENU: u64 = id("menu");
const SHOWCASE_MENU_LIST: u64 = id("menu_list");
const SHOWCASE_PRIMARY: u64 = id("primary");
const SHOWCASE_OPEN_GALLERY: u64 = id("open_gallery");
const SHOWCASE_ACTIONS: u64 = id("actions");
const SHOWCASE_ACTIONS_MENU: u64 = id("actions_menu");
const SHOWCASE_ACTION_ID_NAME: &str = "action";
const SHOWCASE_HELP: u64 = id("help");
const SHOWCASE_VIEW_SELECT: u64 = id("view_select");
const SHOWCASE_OPEN_MODAL: u64 = id("open_modal");
const SHOWCASE_MODAL_BACKDROP: u64 = id("modal_backdrop");
const SHOWCASE_CONTEXT_AREA: u64 = id("context_area");
const SHOWCASE_CONTEXT_MENU: u64 = id("context_menu");
const SHOWCASE_SLIDER: u64 = id("slider");
const SHOWCASE_COLOR: u64 = id("color");
const COLOR_HUE_ID_OFFSET: u64 = COLOR_FIELD_HUE as u64;
const COLOR_ALPHA_ID_OFFSET: u64 = COLOR_FIELD_ALPHA as u64;
const COLOR_HEX_ID_OFFSET: u64 = 3;
const SHOWCASE_PASSWORD: u64 = id("password");
const SHOWCASE_SHOW_PASSWORD: u64 = id("show_password");
const SHOWCASE_SIZE_ID_NAME: &str = "size";
const RESPONSIVE_MENU: u64 = id("menu");
const RESPONSIVE_MENU_LIST: u64 = id("menu_list");
const RESPONSIVE_EVERY_PX: u64 = id("every_px");
const RESPONSIVE_NOTES_COLUMN: u64 = id("notes_column");
const ANIMATION_STEP: Duration = Duration::from_millis(20);
const LOAD_POLL_WAIT: Duration = Duration::from_millis(20);
const MAX_STAGED_JOBS: usize = 16;
const REDRAW_AT_US: u64 = 2_500;
const REDRAW_WAKE: Duration = Duration::from_millis(3);
const LATER_REDRAW_AT_US: u64 = 5_500;
// Two instructions an iteration keep the render under HOT_FRAME_INSTRUCTIONS and out on a worker for milliseconds
const SLOW_RENDER_ITERATIONS: u32 = 15_000_000;
const LATER_REDRAW_WAKE: Duration = Duration::from_millis(6);
const CLOCK_MARGIN: Duration = Duration::from_secs(3 * 60 * 60);
// The counted loop runs two instructions per iteration, so a frame of these runs 1.5 times the hot threshold
const HOT_LOOP_ITERATIONS: u32 = HOT_FRAME_INSTRUCTIONS / 4 * 3;
const THUMB_DRAG_PX: i32 = 100;
const OFF_GRID_SCROLL_Y: i32 = 151;
const HOVER_SCROLL_PX: i32 = 60;
const DIVIDER_PAST_EDGE_X: f64 = 1273.0;
const LOAD_WAIT: Duration = Duration::from_secs(10);
// A guard against a hang only, since a file of 64 MiB over loopback took past 10 s on a loaded Windows runner of CI
const LARGE_LOAD_WAIT: Duration = Duration::from_secs(120);
const CACHE_IDLE_FRAMES: usize = 5;
const MAX_FAULT_DRAWS: usize = 4;
const CRASH_PANIC: u64 = id("panic");
const STATIC_PICTURE_SIZE: [u16; 2] = [32, 20];
const STAGING_BYTES: usize = 4096;
const STEP_FIELD: u64 = id("step_field");
const NAVIGATING_FIELD: u64 = id("navigating_field");
const NAVIGATING_BUTTON: u64 = id("navigating_button");
const NEXT_STEP_FIELD: u64 = id("next_step_field");
const CARD: u64 = id("card");
const HELD_FIELD: u64 = id("held_field");
const STATIC_FIELD: u64 = id("static_field");
const FIVE_LINE_TITLE: &str = "iiii\u{E000} SPOOF_WIDE_BAR\nL2\nL3\nL4\nL5";
const CUT_TEXT_PANE_BUTTON: u64 = 42;
const STACKED: u32 = PLACEMENT_OVERLAY << PLACEMENT_SHIFT;
const STACKED_ELEMENTS: usize = 71_000;
const STACKED_BUTTON: u64 = id("stacked_button");
const SCROLLED_HALF_PAGES: usize = 64;
const WORKSPACE_GUESTS: [&str; 14] = [
    "hello",
    "counter",
    "form",
    "animation",
    "clock",
    "responsive",
    "fluid",
    "plain_rust_inline",
    "plain_rust_helpers",
    "dashboard",
    "keys",
    "showcase",
    "stress",
    "pictures_by_bytes",
];
const SMOOTH_SCROLL: ScrollPreferences = ScrollPreferences {
    is_smooth: true,
    wheel_step: WheelStep::Lines(DEFAULT_WHEEL_LINES),
    track_pages: false,
};
const GLIDE_FRAME: Duration = Duration::from_micros(16_667);
const LIST_FIELD: u64 = id("list_field");
const LIST_ROW: u64 = id("list_row");
const LIST_BAR: Scrollbar = Scrollbar::vertical(SCROLLED_LIST);
const LIST_X_BAR: Scrollbar = Scrollbar::horizontal(SCROLLED_LIST);
const WIDE_ROW_W: u16 = 2000;
const LIST_ROWS: usize = 20;
const LIST_ROW_H: u16 = 40;
const LIST_TEXT: &str = "a row of the nested list";
const TARGET_ROW: u64 = id("target_row");
const FIELD_LINES: &str = "a\nb\nc\nd\ne\nf";
const GLIDE_REFRESH_RATES: [u32; 3] = [60, 144, 240];
const SMALL_GLYPH_PAGE_BYTES: u32 = 4096;
const MEASURED_SHELL_FRAMES: u64 = 100;
const SHOWCASE_NEW_MESSAGE: u64 = id("new_message");
const SHOWCASE_LOAD_OLDER: u64 = id("load_older");
const SHOWCASE_CHAT: u64 = id("chat");
const SHOWCASE_CHAT_MESSAGES: usize = 12;
const SHOWCASE_VIRTUAL_BOX: u64 = id("virtual_box");
const SHOWCASE_VIRTUAL_LIST: u64 = id("virtual_list");
const SHOWCASE_VIRTUAL_ROW_ID_NAME: &str = "row";
const SHOWCASE_WHEEL_NOTCHES: usize = 40;
const SHOWCASE_SETTLE_DRAWS: usize = 6;
const DASHBOARD_VIRTUAL_TOGGLE: u64 = id("virtual");
const DASHBOARD_MASONRY_CHOICE: u64 = id("masonry");
const DASHBOARD_OPEN_ID_NAME: &str = "open";
const DASHBOARD_BOARD_GAP: i32 = 12;
const DASHBOARD_CARD_COUNT: u32 = 10_000;
const DASHBOARD_MAX_VIRTUAL_ELEMENTS: usize = 3000;
const DASHBOARD_WHEEL_NOTCHES: usize = 30;
const DASHBOARD_SETTLE_DRAWS: usize = 8;
const DASHBOARD_LIVE_TOGGLE: u64 = id("live");
const DASHBOARD_MEASURED_FRAMES: u64 = 20;
const DASHBOARD_NOTCHES_PER_WAY: u64 = 10;
const DASHBOARD_NOTCH_PX: i32 = 120;
const BANDED_CUTS: [u16; 2] = [900, 600];
const BANDED_WINDOW: [u32; 2] = [1000, 800];
const HOST_LINK: u64 = id("host_link");
const SECOND_LINK: u64 = id("second_link");
const GUEST_LINK: u64 = id("guest_link");
const CARD_LINK: u64 = id("card_link");
const CARD_BUTTON: u64 = id("card_button");
const CARD_LABEL: u64 = id("card_label");
const LINK_TARGET: &str = "/gallery";
const WEB_TARGET: &str = "HTTPS://www.Rust-Lang.org";
const WEB_ADDRESS: &str = "https://www.rust-lang.org/";
const HTTP_TARGET: &str = "http://www.rust-lang.org:80";
const HTTP_ADDRESS: &str = "http://www.rust-lang.org/";
const CATALOG_ROOT: &str = "nak://example.org/";
const CATALOG_FILTER: u64 = id("catalog.filter");
const SEARCH_URL_FIELD: u64 = id("settings_default_search_url");
const SEARCH_ENGINE: &str = "nak://find.example/s";
const SEARCH_URL_KEY: &str = "default_search_url";
const SCRIPT_FIRSTS: [u32; 5] = [0x4E00, 0xAC00, 0x0E01, 0x0628, 0x1F600];
const SCRIPT_CHARS: u32 = 8;
const MACHINE_FONT_COUNT: u32 = 102;
const FONT_BLOCK_SHIFT: u32 = 7;
const FILLER_FIRST: u32 = 0x1_0000;
const FILLER_BLOCKS: u32 = 300;
const SCRIPT_SPACER_HEIGHT: u16 = 4000;
const QUERY_BUDGET_FRAMES: usize = 40;
const GLYPH_OFFSET_MASK: u32 = 0x00FF_FFFF;

static SCRIPT_FONTS: OnceLock<ScriptFonts> = OnceLock::new();

// Catches a tab id built from the index, which sends a click or Ctrl+Shift+W to the wrong tab after a close, an
// active index that stays put when a tab to its left closes, and a close of the last tab that leaves a window with
// no tab or keeps the window open.
#[test]
fn closing_a_tab_keeps_the_active_one_by_serial_and_closing_the_last_requests_the_exit() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    for _ in 0..2 {
        shell.apply_shell_action(NEW_TAB, 1280, 800);
    }
    shell.apply_shell_action(item_id(TAB_ID_NAME, 1), 1280, 800);

    shell.apply_shell_action(item_id(TAB_CLOSE_ID_NAME, 0), 1280, 800);
    assert_eq!(shell.tabs[shell.active].serial, 1);
    shell.apply_shell_action(item_id(TAB_CLOSE_ID_NAME, 1), 1280, 800);
    assert_eq!(shell.tabs[shell.active].serial, 2);
    assert!(!shell.exit_requested);
    shell.apply_shell_action(item_id(TAB_CLOSE_ID_NAME, 2), 1280, 800);
    assert!(shell.exit_requested);
    assert_eq!(shell.tabs.len(), 1);
}

// Catches a frame after a pause that leaves the F12 numbers from before the pause on screen, and a host that keeps
// asking for frames or asks while the Performance rows are hidden.
#[test]
fn a_frame_after_a_pause_asks_for_one_more_frame_only_while_the_performance_rows_show() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let start = Instant::now();
    let record = |shell: &mut Shell, ms: u64| {
        shell.record_renderer_timings(
            0.0,
            0.0,
            0.0,
            0.0,
            "Mailbox",
            0,
            0,
            None,
            0.0,
            start + Duration::from_millis(ms),
        )
    };
    assert!(!record(&mut shell, 0));
    shell.devtools.visible = true;
    shell.devtools.tab = DevToolsTab::Elements;
    assert!(!record(&mut shell, 1000));
    shell.devtools.tab = DevToolsTab::Performance;
    assert!(record(&mut shell, 2000));
    assert!(!record(&mut shell, 2010));
    shell.devtools.visible = false;
    assert!(!record(&mut shell, 3000));
}

// Catches a cause out of its order of precedence, a resize or a scroll compared with a frame other than the one
// before, and a frame log that misses a frame or its guest render and scroll position.
#[test]
fn each_frame_takes_the_first_of_resize_input_guest_render_and_scroll_as_its_cause() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    shell.render_opening_frame(1280, 800);
    FrameBuffers::new().draw(&mut shell);
    shell.start_frame_log();
    let start = Instant::now();
    let frames = [
        (1, Some("move"), true, 10),
        (1, Some("move"), true, 20),
        (1, Some("press"), true, 30),
        (1, Some("release"), true, 40),
        (1, Some("wheel"), true, 50),
        (1, None, true, 60),
        (1, None, false, 70),
        (1, None, false, 70),
    ];
    for (resizes, input, has_adopted_job, scroll_y) in frames {
        shell.has_adopted_job = has_adopted_job;
        shell.view_mut(0).scroll_root_to(scroll_y);
        shell.record_renderer_timings(0.0, 0.0, 0.0, 0.0, "Mailbox", resizes, 0, input, 0.0, start);
    }
    let log = shell.take_frame_log().expect("the log was started");
    let causes: Vec<_> = log.iter().map(|record| record.cause).collect();
    assert_eq!(
        causes,
        [
            "resize", "move", "press", "release", "wheel", "guest", "scroll", "other"
        ]
    );
    let rendered: Vec<_> = log.iter().map(|record| record.has_rendered_guest).collect();
    assert_eq!(rendered, frames.map(|(_, _, has_adopted_job, _)| has_adopted_job));
    let scrolls: Vec<_> = log.iter().map(|record| record.scroll_y).collect();
    assert_eq!(scrolls, frames.map(|(_, _, _, scroll_y)| scroll_y));
}

// Catches a View cursor that advances by the count of the first solve of a View when its second solve
// wrote a different count, or a View slice that runs into the shell reserve, which overlaps or drops
// primitives between panes.
#[test]
fn four_panes_and_the_shell_share_the_ring_slot_and_every_pane_draws_inside_its_rect() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
    let mut primitives = vec![GpuPrimitive::default(); ring_primitives];
    let mut glyph_pages = vec![0u8; GLYPH_PAGE_PAIR_BYTES];
    let mut images = build_image_table();
    let mut staging = vec![0u8; STAGING_BYTES];
    for _ in 0..3 {
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
    }
    let mut frame = 0;
    let mut draw = |shell: &mut Shell| {
        frame += 1;
        let mut slot = FrameSlot {
            primitives: &mut primitives,
            glyph_pages: &mut glyph_pages,
            images: &mut images,
            staging: &mut staging,
            viewport_width: 1280,
            viewport_height: 800,
            image_extent: [1280, 800],
            frame,
        };
        shell.render_frame(&mut slot)
    };
    draw(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(900.0, 600.0));
    let frame = draw(&mut shell);

    let rects = shell.calculate_view_rects();
    let mut view_primitives = 0;
    for (index, rect) in rects.iter().enumerate() {
        let mut scratch = vec![GpuPrimitive::default(); 1024];
        let (view, fonts) = shell.view_with_fonts(index);
        let solved = view.solve(*rect, -1, -1, fonts, &mut scratch);
        assert!(solved.emitted_primitives > 0);
        let pane = &primitives[view_primitives..view_primitives + solved.emitted_primitives];
        assert!(
            pane.iter()
                .all(|primitive| { rect.contains(primitive.pos[0] as i32, primitive.pos[1] as i32) })
        );
        view_primitives += solved.emitted_primitives;
    }
    assert!(view_primitives <= ring_primitives - SHELL_PRIMITIVES);
    let mut shell_scratch = vec![GpuPrimitive::default(); SHELL_PRIMITIVES];
    let shell_primitives = shell.solve_shell(1280, 800, &mut shell_scratch).emitted_primitives;
    assert_eq!(frame.primitive_count, view_primitives + shell_primitives);
}

// Catches a part of the image past the window that does not follow the View or the bar beside it, which flashes in another
// color while the window resizes, and a page without an opaque background that leaves its own there.
#[test]
fn past_the_window_the_image_continues_the_view_or_the_bar_at_that_edge() {
    const COLORS: [u32; MAX_VIEWS] = [0xF973_16FF, 0x0D94_88FF, 0x7E22_CE80, 0xFDE6_8AFF];
    let clear = u32::from_be_bytes(CLEAR_RGBA);
    let files = GuestFiles::write("edges", MAX_VIEWS);
    for (path, bg_color) in files.paths.iter().zip(COLORS) {
        let root = UiElement {
            parent_index: u32::MAX,
            bg_color,
            ..UiElement::default()
        };
        fs::write(path, build_static_frame_image(&[root], "")).unwrap();
    }
    let open = |index: usize| View::open_file(&files.paths[index], ROOT_ROUTE, &build_idle_client()).unwrap();
    let layouts = [(1, 1), (2, 2), (3, 5), (4, 1)];
    let layouts = layouts
        .iter()
        .flat_map(|&(views, splits)| (0..splits).map(move |split| (views, split)));
    for ((view_count, split), shows_bars) in layouts.flat_map(|layout| [(layout, false), (layout, true)]) {
        let case = format!("{view_count} views, split {split}, bars {shows_bars}");
        let mut shell = Shell::new(open(0));
        shell.settings.values.always_shows_address_bar = shows_bars;
        (shell.tab_mut().views).extend((1..view_count).map(open));
        for _ in 0..split {
            shell.tab_mut().cycle_split(false);
        }
        for index in 0..view_count {
            shell.tab_mut().active_view = index;
            shell.render_opening_frame(1280, 800);
        }
        let mut buffers = FrameBuffers::new();
        buffers.image_extent = Some([2560, 1440]);
        let frame = buffers.draw(&mut shell);
        let drawn = &buffers.primitives[..frame.primitive_count];
        let find_color = |x: i32, y: i32| {
            let holds = |primitive: &&GpuPrimitive| {
                let [min, max] = [primitive.clip_min_xy, primitive.clip_max_xy].map(|xy| [xy & 0xFFFF, xy >> 16]);
                let is_inside = |axis: usize, at: i32| (min[axis] as i32..max[axis] as i32).contains(&at);
                is_inside(0, x) && is_inside(1, y)
            };
            drawn
                .iter()
                .rev()
                .find(holds)
                .map_or(clear, |primitive| primitive.bg_color)
        };
        let rects = shell.calculate_view_rects();
        let rects = &rects[..view_count];
        let find_expected = |x: i32, y: i32| {
            let index = rects.iter().position(|rect| rect.contains(x, y)).unwrap();
            let is_opaque = COLORS[index] & 0xFF == 0xFF;
            if is_opaque { COLORS[index] } else { clear }
        };
        for y in [100, 700, 799] {
            assert_eq!(find_color(2000, y), find_expected(1279, y), "right at {y}, {case}");
        }
        for x in [100, 600, 1200, 1279] {
            assert_eq!(find_color(x, 1400), find_expected(x, 799), "below at {x}, {case}");
        }
        assert_eq!(find_color(2500, 1400), find_expected(1279, 799), "the corner, {case}");
        let bar = shell.shell_solver.theme().bar;
        assert_ne!(bar, clear);
        assert_eq!(find_color(2000, 5), bar, "right of the window bar, {case}");
        for rect in rects.iter().filter(|rect| shows_bars && rect.max_x == 1280) {
            assert_eq!(find_color(2000, rect.min_y - 5), bar, "right of a view bar, {case}");
        }
    }
}

// Catches a full staging slot that fails the pane whose picture no longer fits, a picture primitive drawn with no image
// behind it, a picture left for the next frame that asks for no redraw, an upload that waits for the next render of its
// guest, and an idle frame that uploads a picture again.
#[test]
fn a_picture_past_a_full_staging_slot_asks_for_the_next_frame_and_is_drawn_there() {
    let files = GuestFiles::write("full_staging", 1);
    fs::write(&files.paths[0], build_picture_page_image()).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(
        1,
        View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    let mut buffers = FrameBuffers::new();
    let unplaced = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, IMAGE_SLOT_NONE);
    let mut draw_pictures = |shell: &mut Shell| {
        let frame = buffers.draw(shell);
        let drawn = &buffers.primitives[..frame.primitive_count];
        let timings = &shell.devtools.timings;
        let images = filter_primitives(drawn, PRIM_KIND_IMAGE);
        [
            images.iter().filter(|image| image.kind_and_offset != unplaced).count(),
            timings.dropped_primitives,
            timings.uploaded_bytes,
        ]
    };
    let [width, height] = STATIC_PICTURE_SIZE.map(usize::from);
    let picture_bytes = width * height * 4;
    assert!(2 * picture_bytes > STAGING_BYTES);
    assert_eq!(draw_pictures(&mut shell), [1, 1, picture_bytes]);
    assert!(shell.has_redraw_request());
    assert_eq!(draw_pictures(&mut shell), [2, 0, picture_bytes]);
    assert!(!shell.has_redraw_request());
    for _ in 0..CACHE_IDLE_FRAMES {
        assert_eq!(draw_pictures(&mut shell), [2, 0, 0]);
    }
    let view = shell.view(1);
    assert!(view.is_running() && view.is_copying_kept_solve());
}

// Catches a job adopted by the wrong View, a frame sending both panes to workers, an omitted pane, or inline and worker
// execution drawing different primitives for the same guest
#[test]
fn two_panes_that_run_in_one_frame_take_one_worker_and_draw_what_they_draw_one_at_a_time() {
    let files = GuestFiles::write("two_panes", 2);
    let showcase = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
    let open_panes = |files: &GuestFiles| {
        let mut shell = open_workspace_guest(files, "hello");
        fs::write(&files.paths[1], &showcase.image).unwrap();
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        shell.load_into_view(
            1,
            View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
            HistoryWrite::Push,
            1280,
            800,
        );
        shell
    };
    let mut buffers = FrameBuffers::new();
    let mut parallel = open_panes(&files);
    buffers.draw(&mut parallel);
    for index in 0..2 {
        parallel.view_mut(index).input.pending_click = Some(0);
    }
    let frame = buffers.draw(&mut parallel);
    let workers = if cfg!(target_arch = "x86_64") { 1 } else { 2 };
    assert_eq!(parallel.workers.count_workers(), workers);
    assert!((0..2).all(|index| !parallel.view(index).is_in_flight()));
    let drawn = buffers.primitives[..frame.primitive_count].to_vec();

    let mut serial = open_panes(&files);
    buffers.draw(&mut serial);
    let rects = serial.calculate_view_rects();
    for (index, &rect) in rects.iter().enumerate().take(2) {
        serial.render_view(index, rect, false);
    }
    let frame = buffers.draw(&mut serial);
    assert_eq!(
        bytemuck::cast_slice::<GpuPrimitive, u8>(&buffers.primitives[..frame.primitive_count]),
        bytemuck::cast_slice::<GpuPrimitive, u8>(&drawn)
    );
}

// Catches inline-slot selection depending on pane dispatch order or switching away from the current inline pane before
// another pane exceeds 1.5x its average cost
#[test]
#[cfg(target_arch = "x86_64")]
fn the_heavier_pane_keeps_its_job_inline_whichever_pane_sends_first_and_only_past_half_again_the_inline_one() {
    let files = GuestFiles::write("heavier_inline", 2);
    let mut shell = open_two_guests(&files);
    FrameBuffers::new().draw(&mut shell);
    let mut find_inline_index = |order: [usize; 2], avg_job_us: [f64; 2]| {
        let mut awaited = [false; MAX_VIEWS];
        for index in order {
            shell.view_mut(index).set_avg_job_us(avg_job_us[index]);
            let rect = shell.calculate_view_rects()[index];
            let context = shell.build_frame_context(index, rect, false, 0);
            awaited[index] = shell.send_awaited_view_render(index, context);
        }
        let inline_index = shell.inline_job.as_ref().map(|inline| inline.index);
        shell.wait_for_view_jobs(awaited, false);
        inline_index
    };
    assert_eq!(find_inline_index([0, 1], [100.0, 200.0]), Some(1));
    assert_eq!(find_inline_index([1, 0], [100.0, 200.0]), Some(1));
    assert_eq!(find_inline_index([0, 1], [100.0, 130.0]), Some(0));
}

// Catches a lone JIT pane paying worker handoff on every awaited frame, an interpreter job running inline where frame
// deadlines cannot bound the wait, a startup opening frame running on a worker or leaving `awaits_opening_frames` set,
// or a job dropped by either engine
#[test]
#[cfg(target_arch = "x86_64")]
fn a_lone_pane_runs_its_startup_frame_and_jit_jobs_on_the_main_thread_and_interpreter_jobs_on_a_worker() {
    let files = GuestFiles::write("inline_by_engine", 1);
    for uses_interpreter in [false, true] {
        let mut view = View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap();
        if uses_interpreter {
            view.switch_engine();
        }
        assert_eq!(view.guest().unwrap().uses_jit(), !uses_interpreter);
        let mut shell = Shell::new(view);
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        assert_eq!(shell.workers.count_workers(), 0);
        assert!(!shell.awaits_opening_frames && !shell.view(0).is_in_flight());
        shell.view_mut(0).input.pending_click = Some(0);
        shell.devtools.timings.guest_instructions = 0;
        buffers.draw(&mut shell);
        assert_eq!(shell.workers.count_workers(), usize::from(uses_interpreter));
        assert!(!shell.view(0).is_in_flight());
        assert!(shell.devtools.timings.guest_instructions > 0);
    }
}

// Catches a job that copies a large answer into the heap on the main thread, which holds the frame of the window for that copy,
// and a small answer that leaves the main thread for a worker
#[test]
#[cfg(target_arch = "x86_64")]
fn a_job_whose_writeback_passes_the_inline_threshold_runs_on_a_worker() {
    use crate::sandbox::test_support::set_heap_size;

    let recv_len = 2 * MAX_INLINE_WRITEBACK_BYTES as u32;
    let mut image = build_requesting_frame_image(b"/q", |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap,
            recv_len,
            ..build_request(OP_QUERY, 1)
        }]
    });
    set_heap_size(&mut image, 4 * recv_len);
    let directory = env::temp_dir().join(format!("nak-writeback-{}", process::id()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("writeback.nak");
    fs::write(&path, &image).unwrap();
    for (body_len, workers) in [(1024, 0), (MAX_INLINE_WRITEBACK_BYTES + 1, 1)] {
        let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
        let (client, sent) = build_recording_client();
        view.attach_test_origin(client);
        let mut shell = Shell::new(view);
        shell.render_opening_frame(1280, 800);
        assert_eq!(shell.workers.count_workers(), 0);
        let ticket = sent.collect().calls[0].0;
        let answer = CallResult {
            body: vec![7; body_len],
            body_len_hint: body_len as u32,
            ..CallResult::default()
        };
        assert!(shell.view_mut(0).complete_call(ticket, answer));
        shell.view_mut(0).input.pending_click = Some(0);
        FrameBuffers::new().draw(&mut shell);
        assert!(!shell.view(0).has_unsent_completions());
        assert_eq!(shell.workers.count_workers(), workers, "{body_len}");
        assert!(shell.view(0).is_running());
    }
    fs::remove_dir_all(&directory).unwrap();
}

// Catches FIFO calls missing a window wake at their deadline, expiring early, or triggering a redraw while hidden
#[test]
fn a_call_that_waits_in_the_fifo_of_a_view_ends_at_its_deadline_and_wakes_only_a_shown_window() {
    const RECV_BYTES: u32 = 16 * 1024 * 1024;
    let image = build_requesting_frame_image(b"/q", |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap,
            ..build_request(OP_QUERY, 1)
        }]
    });
    let directory = env::temp_dir().join(format!("nak-fifo-deadline-{}", process::id()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("fifo.nak");
    fs::write(&path, &image).unwrap();
    for is_window_hidden in [false, true] {
        let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
        let (client, _sent) = build_recording_client();
        view.attach_test_origin(client);
        let calls: Vec<Sqe> = (11..=13)
            .map(|user_data| Sqe {
                recv_offset: (user_data as u32 - 11) * RECV_BYTES,
                recv_len: RECV_BYTES,
                ..build_request(OP_QUERY, user_data)
            })
            .collect();
        view.apply_test_requests(&calls);
        let mut shell = Shell::new(view);
        shell.is_window_hidden = is_window_hidden;
        shell.update_visibility();
        let deadline = shell.view(0).find_waiting_call_deadline().unwrap();
        assert_eq!(shell.find_next_deadline(), Some(deadline));
        let read_last_code = |shell: &Shell| {
            let rows = shell.view(0).guest().unwrap().requests().rows();
            rows.back().unwrap().code
        };
        shell.advance_deadlines(deadline - Duration::from_millis(1));
        assert_eq!(read_last_code(&shell), 0);
        let has_shown = shell.advance_deadlines(deadline);
        assert_eq!(read_last_code(&shell), TRANSPORT_ERR_TIMEOUT);
        assert_eq!(has_shown, !is_window_hidden);
    }
    fs::remove_dir_all(&directory).unwrap();
}

// Catches a hold-releasing immediate frame deferring an answer past `MAX_INLINE_WRITEBACK_BYTES` to a later frame.
#[test]
fn the_frame_that_releases_a_hold_hands_the_guest_an_answer_past_the_inline_limit() {
    use crate::sandbox::test_support::set_heap_size;
    use nak_abi::nak_file::SectionLayout;
    use nak_abi::queue::OP_CANCEL;

    let body_len = 2 * MAX_INLINE_WRITEBACK_BYTES;
    let mut image = build_requesting_frame_image(b"", |_, _| vec![build_request(OP_CANCEL, 99)]);
    set_heap_size(&mut image, 4 * body_len as u32);
    let directory = env::temp_dir().join(format!("nak-release-answer-{}", process::id()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("release.nak");
    fs::write(&path, &image).unwrap();
    let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    let (client, sent) = build_recording_client();
    view.attach_test_origin(client);
    let header = view.guest().unwrap().read_header();
    let call = Sqe {
        recv_offset: SectionLayout::from_header(&header).unwrap().heap_offset,
        recv_len: body_len as u32,
        ..build_request(OP_QUERY, 1)
    };
    view.apply_test_requests(&[call]);
    let mut shell = Shell::new(view);
    shell.render_opening_frame(1280, 800);
    let ticket = sent.collect().calls[0].0;
    let answer = CallResult {
        body: vec![7; body_len],
        body_len_hint: body_len as u32,
        ..CallResult::default()
    };
    assert!(shell.view_mut(0).complete_call(ticket, answer));
    shell.view_mut(0).hold_until_released();
    assert!(shell.release_view_hold(0));
    assert_eq!(shell.view(0).read_guest_frame_context().cqe_count, 1);
    assert!(!shell.view(0).has_unsent_completions());
    fs::remove_dir_all(&directory).unwrap();
}

// Catches call completions forcing an immediate redraw like a load, or hidden completions requesting a redraw
#[test]
fn the_answer_of_a_call_asks_for_a_paced_draw_and_a_hidden_view_asks_for_none() {
    let image = build_requesting_frame_image(b"/q", |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap,
            ..build_request(OP_QUERY, 1)
        }]
    });
    let directory = env::temp_dir().join(format!("nak-call-answer-{}", process::id()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("answer.nak");
    fs::write(&path, &image).unwrap();
    for (is_window_hidden, applied) in [(false, AppliedLoads::CallAnswers), (true, AppliedLoads::Unchanged)] {
        let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
        let (client, sent) = build_recording_client();
        view.attach_test_origin(client);
        view.apply_test_requests(&[build_request(OP_QUERY, 5)]);
        let mut shell = Shell::new(view);
        let (answers, held) = mpsc::channel();
        shell.loads = held;
        shell.is_window_hidden = is_window_hidden;
        shell.update_visibility();
        let ticket = sent.collect().calls[0].0;
        let kind = NetEventKind::Call(CallResult::default());
        answers.send(NetEvent { ticket, kind }).unwrap();
        assert_eq!(shell.apply_loads(1280, 800), applied);
    }
    fs::remove_dir_all(&directory).unwrap();
}

// Catches an answer to a hidden View that waits for a later pass of the event loop, which Windows does not run while it
// moves or resizes the window
#[test]
fn an_answer_to_a_hidden_view_sends_its_hidden_frame_from_the_loads() {
    let files = GuestFiles::write("hidden_answer", 1);
    let mut shell = open_waking_guest(&files, 600 * US_PER_SECOND);
    let (client, sent) = build_recording_client();
    shell.tabs[0].views[0].attach_test_origin(client);
    shell.tabs[0].views[0].apply_test_requests(&[build_request(OP_QUERY, 5)]);
    let (answers, held) = mpsc::channel();
    shell.loads = held;
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.advance_deadlines(Instant::now());
    wait_for_arrivals(&mut shell);
    assert!(!shell.tabs[0].views[0].is_in_flight());
    let ticket = sent.collect().calls[0].0;
    let kind = NetEventKind::Call(CallResult::default());
    answers.send(NetEvent { ticket, kind }).unwrap();
    shell.apply_loads(1280, 800);
    assert!(shell.tabs[0].views[0].is_in_flight());
}

// Catches a pointer that leaves the window from an element without id while the Elements tab shows its pane, which
// left the inspector boxes painted with no frame to clear them.
#[test]
fn leaving_the_window_from_an_inspected_pane_draws_a_frame() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    shell.apply_shell_action(DevToolsTab::Elements.id(), 1280, 800);
    let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
    let mut primitives = vec![GpuPrimitive::default(); ring_primitives];
    let mut glyph_pages = vec![0u8; GLYPH_PAGE_PAIR_BYTES];
    let mut images = build_image_table();
    let mut staging = vec![0u8; STAGING_BYTES];
    let mut slot = FrameSlot {
        primitives: &mut primitives,
        glyph_pages: &mut glyph_pages,
        images: &mut images,
        staging: &mut staging,
        viewport_width: 1280,
        viewport_height: 800,
        image_extent: [1280, 800],
        frame: 1,
    };
    shell.render_frame(&mut slot);
    shell.apply_pointer_move(PhysicalPosition::new(200.0, 700.0));
    shell.render_frame(&mut slot);
    assert_eq!(shell.view(0).solver().find_hot_id(200, 700), 0);
    assert!(shell.devtools.inspected_element.is_some());
    assert!(shell.record_pointer_left());
}

// Catches a Reload that keeps the inspected element or the text selection of the frame before it, so the Elements
// tab reads that index into the fresh opening frame and Ctrl+C copies text the guest no longer draws.
#[test]
fn a_reload_forgets_the_inspected_element_and_the_selection() {
    let files = GuestFiles::write("reload", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    shell.devtools.inspected_element = Some(InspectedElement {
        serial: 0,
        view_index: 0,
        element_index: 0,
    });
    let start = TextPos {
        element_index: 0,
        byte_offset: 0,
    };
    shell.view_mut(0).input.selection = Some(TextSelection {
        anchor: start,
        focus: TextPos {
            byte_offset: 4,
            ..start
        },
        element_count: 1,
    });
    shell.reload_view(0, 1280, 800);
    assert!(shell.view(0).is_running());
    assert!(shell.devtools.inspected_element.is_none());
    assert!(shell.view(0).input.selection.is_none());
}

#[test]
fn a_long_load_error_wraps_inside_its_pane_and_keeps_the_reload_button_inside() {
    let remote = RemoteAddress::parse("nak://127.0.0.1:1/hello").unwrap();
    let mut view = View::open_remote(remote, &build_idle_client(), &mut build_memory_pins());
    let message = "word ".repeat(40);
    view.complete_load(
        Err(LoadError::Connect(message.trim_end().to_owned())),
        &mut build_memory_pins(),
        false,
    );
    let mut shell = Shell::new(view);
    shell.render_opening_frame(400, 300);
    shell.body_rect = calculate_body_rect(400, 300, BAR_HEIGHT, DEFAULT_SCALE_PERMILLE);
    shell.build_shell_ui(400);
    shell.solve_shell(400, 300, &mut []);
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
    let reload = find_shell_rect(&shell, item_id(RELOAD_VIEW_ID_NAME, 0)).unwrap();
    assert!(
        reload.x >= pane.min_x && reload.x + reload.w <= pane.max_x,
        "the Reload button at x {} w {} leaves the pane from {} to {}",
        reload.x,
        reload.w,
        pane.min_x,
        pane.max_x
    );
}

#[test]
fn a_failed_guest_does_not_run_again_when_its_tab_comes_back() {
    let files = GuestFiles::write("failed_guest", 1);
    fs::write(&files.paths[0], signed_image(test_header(4, 0, 0), &[0; 4])).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    assert!(shell.view(0).build_banner().is_some());
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.devtools.timings.guest_instructions = u32::MAX;
    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    assert_eq!(shell.active, 0);
    assert_eq!(shell.devtools.timings.guest_instructions, u32::MAX);

    let files = GuestFiles::write("failed_reload", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    fs::remove_file(&files.paths[0]).unwrap();
    shell.reload_view(0, 1280, 800);
    assert!(shell.view(0).build_banner().is_some());
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.devtools.timings.guest_instructions = u32::MAX;
    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    assert_eq!(shell.devtools.timings.guest_instructions, u32::MAX);
    assert!(shell.view(0).build_banner().is_some());
}

// Catches a link page that cannot leave its link key behind, and a load without the key that the saved key does not check
#[test]
fn a_press_on_open_without_the_link_key_sends_one_load_that_reads_pinned() {
    let (mut shell, loads) = open_idle_shell(None);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    record(&mut shell.pins, &parse_public_remote(), publisher, 1);
    let link = parse_public_remote_with_key(&KEY_A);
    let view = View::open_remote(link, &shell.net, &mut shell.pins);
    assert!(loads.try_recv().is_err());
    shell.tabs[0].views[0] = view;
    shell.render_opening_frame(1280, 800);
    FrameBuffers::new().draw(&mut shell);
    assert!(find_pin_failure_button(shell.view(0), PinFailureAction::TrustNewKey).is_none());
    press_pin_failure_button(&mut shell, PinFailureAction::OpenWithoutLinkKey);
    assert_eq!(loads.try_iter().count(), 1);
    assert_eq!(shell.view(0).format_address(), PUBLIC_ADDRESS);
    let Shell { tabs, pins, .. } = &mut shell;
    tabs[0].views[0].complete_load(Ok(build_fetched(publisher, "app")), pins, false);
    assert!(shell.view(0).guest().is_some(), "the address loads");
    assert_eq!(shell.view(0).publisher_key().unwrap().status, KeyStatus::Pinned);
}

// Catches a trusted key that loses the floors of the old key, or a reload after it that meets the same page
#[test]
fn trust_new_key_replaces_the_pin_of_the_host_and_keeps_the_floor_of_the_old_key() {
    let dir = TempDir::create("shell-trust-new-key");
    let (mut shell, loads) = open_idle_shell(Some(&dir));
    record(&mut shell.pins, &parse_public_remote(), KEY_A, 4);
    open_failed_load(&mut shell, &loads);
    assert!(matches!(
        shell.view(0).find_pin_failure(),
        Some((
            _,
            LoadError::PinMismatch {
                source: KeySource::Server,
                ..
            }
        ))
    ));
    FrameBuffers::new().draw(&mut shell);
    press_pin_failure_button(&mut shell, PinFailureAction::TrustNewKey);
    assert_eq!(loads.try_iter().count(), 1);
    assert!(shell.view(0).is_loading());
    shell.pins.wait_for_writes();
    let mut store = open_store(&dir);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let saved = store.validate_load(&parse_public_remote()).unwrap().unwrap();
    assert_eq!(saved.host.unwrap().genesis, publisher);
    let page = LoadError::PinMismatch {
        saved: saved.host.unwrap(),
        shown: KEY_A,
        source: KeySource::Server,
    };
    store.trust_key(&parse_public_remote(), &page);
    assert_eq!(
        store.record_load(&parse_public_remote(), &build_test_image(KEY_A, 3)),
        Err(LoadError::Rollback { floor: 4, version: 3 })
    );
}

// Catches a downgrade whose page offers to trust the older key, a fork whose page does not, and a trusted fork whose
// next load meets the same page
#[test]
fn a_fork_offers_to_trust_its_signing_key_and_an_older_signing_key_does_not() {
    let saved = build_rotated_key(1);
    let genesis = build_rotated_key(0);
    let fork = nak_pack::build_rotated_key_file(&genesis, &[0x55; 32]).unwrap();
    let fork = nak_pack::parse_publisher_key_file(&fork).unwrap();
    let rows = [("an older signing key", genesis, true), ("a fork", fork, false)];
    for (name, shown, is_downgrade) in rows {
        let dir = TempDir::create("shell-key-position");
        let (mut shell, loads) = open_idle_shell(Some(&dir));
        let remote = parse_public_remote();
        let saved_image = rotate_image(&counted_loop_image(1), &saved);
        shell.pins.record_load(&remote, &saved_image).unwrap();
        let mut view = View::open_remote(remote.clone(), &shell.net, &mut shell.pins);
        loads.try_recv().expect("the load leaves");
        view.complete_load(Ok(build_rotated_app(&shown)), &mut shell.pins, false);
        shell.tabs[0].views[0] = view;
        shell.render_opening_frame(1280, 800);
        let refused = LoadError::KeyPositionConflict {
            saved_signing_key: saved.identity.active,
            shown: shown.identity,
            is_downgrade,
        };
        assert_eq!(
            shell.view(0).find_pin_failure().map(|(_, error)| error),
            Some(&refused),
            "{name}"
        );
        let trust = find_pin_failure_button(shell.view(0), PinFailureAction::TrustNewKey);
        assert_eq!(trust.is_some(), !is_downgrade, "{name}");
        if is_downgrade {
            continue;
        }
        FrameBuffers::new().draw(&mut shell);
        press_pin_failure_button(&mut shell, PinFailureAction::TrustNewKey);
        assert_eq!(loads.try_iter().count(), 1, "{name}");
        shell.pins.wait_for_writes();
        let mut store = open_store(&dir);
        let position = store.validate_load(&remote).unwrap().and_then(|pin| pin.position);
        assert_eq!(position, Some(shown.identity), "{name}");
        let mut reloaded = View::open_remote(remote, &shell.net, &mut store);
        reloaded.complete_load(Ok(build_rotated_app(&shown)), &mut store, false);
        assert!(reloaded.find_running_guest().is_some(), "{name}");
    }
}

// Catches an open guest whose calls keep the key position of its load after a later load moved it, so a server of the
// retired signing key answers them
#[test]
fn a_position_moved_after_a_load_reaches_the_next_call_of_its_open_guest() {
    let (client, sent) = build_recording_client();
    let (mut shell, _loads) = open_idle_shell(None);
    shell.net = client;
    let once = build_rotated_key(1);
    let twice = build_rotated_key(2);
    let query = |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap,
            ..build_request(OP_QUERY, 1)
        }]
    };
    let image = rotate_image(&build_requesting_frame_image(b"/q", query), &once);
    let mut view = View::open_remote(parse_public_remote(), &shell.net, &mut shell.pins);
    let fetched = build_fetched_image(image, once.identity, "app");
    view.complete_load(Ok(Fetched::App(fetched)), &mut shell.pins, false);
    shell.tabs[0].views[0] = view;
    shell.render_opening_frame(1280, 800);
    let first = sent.collect();
    let retired = PublisherChain::from_chain(once.identity.active, once.key_chain());
    let first_pin = first.call_pins[0].unwrap();
    assert_eq!(first_pin.find_conflict(&retired, KeySource::Server), None);

    let other = RemoteAddress::parse("nak://other.example.org/app").unwrap();
    let moved = PublisherChain::from_chain(twice.identity.active, twice.key_chain());
    shell.pins.record_host(&other, &moved).unwrap();
    shell.apply_loads(1280, 800);
    assert!(shell.view_mut(0).complete_call(first.calls[0].0, CallResult::default()));
    let view_rect = shell.calculate_view_rects()[0];
    let context = shell.build_frame_context(0, view_rect, false, 0);
    let job = shell.dispatch_view_job(0, context, false).unwrap();
    let job = shell.view_mut(0).run_inline_job(job);
    shell.adopt_view_job(0, job);
    let second = sent.collect();
    assert_eq!(second.calls.len(), 1);
    let refused = LoadError::KeyPositionConflict {
        saved_signing_key: twice.identity.active,
        shown: once.identity,
        is_downgrade: true,
    };
    let second_pin = second.call_pins[0].unwrap();
    assert_eq!(second_pin.find_conflict(&retired, KeySource::Server), Some(refused));
}

// Catches a file signed after a rotation that shows the dots of its signing key, or a popover without the rotations or
// with the sentence of a file signed by its genesis key
#[test]
fn a_file_signed_after_two_rotations_shows_the_dots_of_its_genesis_key_and_counts_its_rotations() {
    let files = GuestFiles::write("rotated_file", 1);
    let (mut shell, _loads) = open_idle_shell(None);
    let key = build_rotated_key(2);
    fs::write(&files.paths[0], rotate_image(&counted_loop_image(1), &key)).unwrap();
    shell.tabs[0].views[0] = View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap();
    shell.settings.values.always_shows_address_bar = true;
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let genesis = nak_pack::derive_pubkey(&TEST_KEY);
    assert_eq!(collect_tab_dots(&shell, 0), pick_key_colors(&genesis));
    press_key_dots(&mut shell, &mut buffers, 0);
    buffers.draw(&mut shell);
    let solver = &shell.shell_solver;
    let texts: Vec<&str> = (0..solver.elements().len())
        .map(|index| solver.element_text(index))
        .collect();
    assert!(
        texts.contains(&"This publisher rotated its signing key 2 times."),
        "{texts:?}"
    );
    assert!(
        texts.contains(&"This file is signed by a later key of this publisher."),
        "{texts:?}"
    );
}

// Catches a press that leaves the damaged file in place, a name without the seconds of the press, and a store that
// stays closed after it
#[test]
fn start_a_new_pin_store_sets_the_damaged_file_aside_and_the_next_load_leaves() {
    let dir = TempDir::create("shell-new-pin-store");
    fs::write(dir.path.join(PINS_FILE_NAME), b"damaged").unwrap();
    let (mut shell, loads) = open_idle_shell(Some(&dir));
    let view = View::open_remote(parse_public_remote(), &shell.net, &mut shell.pins);
    assert!(loads.try_recv().is_err());
    shell.tabs[0].views[0] = view;
    shell.render_opening_frame(1280, 800);
    FrameBuffers::new().draw(&mut shell);
    press_pin_failure_button(&mut shell, PinFailureAction::StartNewStore);
    let aside = dir.path.join(format!("known_origins.damaged-{PINNED_SECS}.bin"));
    assert_eq!(fs::read(aside).unwrap(), b"damaged");
    assert!(shell.view(0).is_loading());
    assert_eq!(loads.try_iter().count(), 1);
}

// Catches a first load that leaves before the store of its data folder is read, and a start on the home page or a file
// that reads the file
#[test]
fn a_remote_start_checks_the_store_before_its_load_and_other_starts_leave_it_unread() {
    let dir = TempDir::create("shell-start-pins");
    fs::write(dir.path.join(PINS_FILE_NAME), b"damaged").unwrap();
    let data_dir = DataDir {
        path: dir.path.clone(),
        source: "test",
    };
    let shell = Shell::open_remote(parse_public_remote(), Some(&data_dir));
    let view = shell.view(0);
    assert!(!view.is_loading());
    assert!(matches!(
        view.find_pin_failure(),
        Some((_, LoadError::PinStore(PinStoreError::Damaged(_))))
    ));
    let path = dir.path.join("local.nak");
    fs::write(&path, counted_loop_image(1)).unwrap();
    for view in [
        View::from_page(HostPage::Home),
        View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap(),
    ] {
        let mut shell = Shell::new(view);
        shell.set_settings(read_temp_settings(&dir, Settings::default()));
        assert_eq!(shell.pins.dir(), Some(dir.path.as_path()));
        assert!(shell.pins.is_unread());
    }
}

// Catches a write of the saved keys that fails without a word, whichever call took the answer of the writer
#[test]
fn a_write_of_the_saved_keys_that_the_folder_refuses_reaches_the_banner_of_the_settings() {
    let dir = TempDir::create("shell-pins-write-error");
    fs::create_dir(dir.path.join(format!("{PINS_FILE_NAME}.tmp"))).unwrap();
    let (mut shell, _loads) = open_idle_shell(Some(&dir));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    record(&mut shell.pins, &parse_public_remote(), KEY_A, 1);
    shell.pins.wait_for_writes();
    assert!(shell.pins.validate_load(&parse_public_remote()).unwrap().is_some());
    let error = shell
        .pins
        .write_error()
        .expect("the folder refuses the write")
        .to_owned();
    assert_ne!(shell.apply_loads(1280, 800), AppliedLoads::Unchanged);
    assert_eq!(shell.settings.banner(), Some(error.as_str()));
}

// Catches a failure page whose buttons the keyboard cannot reach, since a failed View does not take the focus
#[test]
fn tab_reaches_leave_on_a_failure_page_and_enter_on_it_loads_the_home_page() {
    let (mut shell, loads) = open_idle_shell(None);
    record(&mut shell.pins, &parse_public_remote(), KEY_A, 1);
    open_failed_load(&mut shell, &loads);
    FrameBuffers::new().draw(&mut shell);
    let leave = find_pin_failure_button(shell.view(0), PinFailureAction::Leave);
    assert!(shell.move_keyboard_focus(false));
    assert_eq!(Some(shell.view(0).input.keyboard_focus), leave);
    assert!(shell.press_keyboard_focus(1280, 800));
    assert!(shell.view(0).is_home_page());
}

// Catches a failure page whose buttons a short View hides below its edge without a way to scroll to them
#[test]
fn the_wheel_scrolls_a_failure_page_in_a_short_view_and_a_press_on_leave_loads_the_home_page() {
    let (mut shell, loads) = open_idle_shell(None);
    shell.settings.values.scroll.is_smooth = false;
    record(&mut shell.pins, &parse_public_remote(), KEY_A, 1);
    open_failed_load(&mut shell, &loads);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let leave = find_pin_failure_button(view, PinFailureAction::Leave).unwrap();
    let solver = view.solver();
    let index = find_view_element(view, leave);
    let column = solver.elements()[solver.elements()[index].parent_index as usize].parent_index;
    let column = solver.node_rect(column as usize);
    let button = solver.node_rect(index);
    let page_y = solver.node_rect(0).y;
    let short_h = (page_y + button.y + button.h - column.y) as u32;
    buffers.draw_at(&mut shell, 1280, short_h);
    let page = shell.view(0).solver().node_rect(0);
    let button = shell.view(0).solver().node_rect(index);
    assert!(
        button.y + button.h > page.y + page.h,
        "Leave sits under the edge of the View"
    );
    let [x, y] = [page.x + page.w / 2, page.y + page.h / 2];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw_at(&mut shell, 1280, short_h);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -3.0), Instant::now()));
    buffers.draw_at(&mut shell, 1280, short_h);
    assert!(shell.view(0).read_root_scroll() > 0);
    click_view_element_at(&mut shell, &mut buffers, leave, [1280, short_h]);
    assert!(shell.view(0).is_home_page());
}

// Catches a load from a page that drops the page before its answer, a load that does not keep an entry, a Back to an entry of
// the running app that loads it again or starts a new instance, a Back to a page that keeps the guest, and a Forward that
// skips the load of the app, a bar that auto-hide keeps hidden while a load is pending, and two disabled buttons that
// share one tooltip.
#[test]
fn back_to_an_entry_of_the_running_app_changes_its_route_and_back_to_a_page_loads_it() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let tooltips: Vec<u64> = shell.bar_tooltips.iter().map(|tooltip| tooltip.id).collect();
    assert!(tooltips.contains(&item_id(BAR_BACK_ID_NAME, 0)));
    assert!(tooltips.contains(&item_id(BAR_FORWARD_ID_NAME, 0)));
    open_through_bar(&mut shell, "nak://example.org/app");
    assert!(shell.view(0).is_home_page() && shell.view(0).has_pending_load());
    assert!(loads.answer(&mut shell, Ok("app")));
    let serial = shell.view(0).serial();

    follow(&mut shell, "nak://example.org/app/level?x=1");
    assert!(shell.view(0).guest().is_some());
    assert!(loads.answer(&mut shell, Ok("app")));
    assert_eq!(shell.view(0).serial(), serial);
    assert_eq!(shell.view(0).format_address(), "nak://example.org/app/level?x=1");
    assert!(shell.view(0).has_unsent_route_change());

    shell.navigate(0, Navigation::Back, 1280, 800);
    assert!(loads.left.try_recv().is_err());
    assert_eq!(shell.view(0).serial(), serial);
    assert_eq!(shell.view(0).format_address(), "nak://example.org/app");

    shell.navigate(0, Navigation::Back, 1280, 800);
    assert!(shell.view(0).is_home_page());
    assert!(!shell.view(0).can_step(-1));
    shell.navigate(0, Navigation::Forward, 1280, 800);
    assert!(shell.view(0).has_pending_load());
    assert!(loads.answer(&mut shell, Ok("app")));
    assert_eq!(shell.view(0).format_address(), "nak://example.org/app");
    assert!(shell.view(0).can_step(1));

    let has_bar = |shell: &Shell| find_shell_rect(shell, item_id(ADDRESS_ID_NAME, 0)).is_some();
    shell.view_mut(0).bar_reveal = BarReveal::None;
    buffers.draw(&mut shell);
    assert!(!has_bar(&shell));
    follow(&mut shell, "nak://example.org/other");
    buffers.draw(&mut shell);
    assert!(shell.view(0).has_pending_load() && has_bar(&shell));
}

// Catches an app behind the page whose asset index fails and that waits for a frame it will not draw, so the page stays
// on screen over it, and a retry of its index that the window does not wake
#[test]
fn an_app_behind_the_page_whose_asset_index_fails_takes_the_screen_with_its_banner() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    FrameBuffers::new().draw(&mut shell);
    open_through_bar(&mut shell, "nak://example.org/app");
    let ticket = loads.left.try_recv().expect("a load left").ticket;
    let index = encode_asset_index(&[]).unwrap();
    let image = add_asset_index_record(&counted_loop_image(1), &index);
    let publisher = PublisherIdentity::unrotated(nak_pack::derive_pubkey(&TEST_KEY));
    let app = Fetched::App(build_fetched_image(image, publisher, "app"));
    let kind = NetEventKind::Load(Ok(app));
    loads.answers.send(NetEvent { ticket, kind }).unwrap();
    shell.apply_loads(1280, 800);
    assert!(shell.view(0).staged().is_some());
    let unreachable = loads
        .left
        .try_recv()
        .expect("the idle client fails the query of the index");
    loads.answers.send(unreachable).unwrap();
    shell.apply_loads(1280, 800);
    assert!(shell.view(0).staged().is_some_and(View::is_running));
    let retry_at = (shell.view(0).find_picture_retry()).expect("the query of the index of the app waits for its retry");
    shell.view_mut(0).wake_picture_retries(retry_at);
    let ticket = loads
        .left
        .try_recv()
        .expect("the query of the index leaves again")
        .ticket;
    let kind = NetEventKind::Call(CallResult::fail(TRANSPORT_ERR_PROTOCOL_ERROR));
    loads.answers.send(NetEvent { ticket, kind }).unwrap();
    shell.apply_loads(1280, 800);
    shell.receive_worker_replies();
    let view = shell.view(0);
    assert!(view.staged().is_none() && view.is_stopped());
    let banner = view.build_banner().expect("the app stopped").text;
    assert!(
        banner.ends_with("the asset index query ended with transport error 12"),
        "{banner}"
    );
    let rows = view.guest().expect("the app is on screen").requests().rows();
    let index_codes: Vec<u32> = (rows.iter().filter(|row| row.op == INDEX_ROW_OP))
        .map(|row| row.code)
        .collect();
    assert_eq!(
        index_codes,
        [TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_PROTOCOL_ERROR]
    );
}

// Catches a second Back while a Back loads that starts the same load again, and Back and Forward buttons that count from
// the entry on screen.
#[test]
fn a_second_back_while_a_back_loads_steps_past_its_target() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    open_through_bar(&mut shell, "nak://example.org/app");
    assert!(loads.answer(&mut shell, Ok("app")));
    open_through_bar(&mut shell, "nak://example.org/other");
    assert!(loads.answer(&mut shell, Ok("other")));
    shell.navigate(0, Navigation::Back, 1280, 800);
    assert!(shell.view(0).has_pending_load());
    assert!(shell.view(0).can_step(-1) && shell.view(0).can_step(1));
    shell.navigate(0, Navigation::Back, 1280, 800);
    let view = shell.view(0);
    assert!(view.is_home_page() && !view.has_pending_load());
    assert_eq!(view.history().peek(2).map(|entry| entry.address.clone()), {
        let other = RemoteAddress::parse("nak://example.org/other").unwrap();
        Some(ViewAddress::Guest(GuestAddress::Remote(other)))
    });
}

// Catches an answer that replaces a View while its button is held or its link is pressed, which leaves the new guest with
// a press it did not see.
#[test]
fn an_answer_that_replaces_a_view_ends_its_press() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    open_through_bar(&mut shell, "nak://example.org/app");
    assert!(loads.answer(&mut shell, Ok("app")));
    open_through_bar(&mut shell, "nak://example.org/other");
    shell.input.pointer_guest_view = Some(0);
    shell.input.pointer_buttons = 1;
    shell.input.pending_link = Some(LinkPress {
        view_index: 0,
        id: HOST_LINK,
        target: Ok(LINK_TARGET.to_owned()),
        button: MouseButton::Left,
    });
    assert!(loads.answer(&mut shell, Ok("other")));
    assert_eq!(shell.input.pointer_guest_view, None);
    assert_eq!(shell.input.pointer_buttons, 0);
    assert!(shell.input.pending_link.is_none());
}

// Catches wheel input or a primary, secondary, or middle click leaving a navigation scroll target armed, or an auxiliary
// mouse button or popover-closing `Escape` clearing it (`ready_view_for_key` is tested directly because winit cannot
// construct `KeyEvent` in unit tests)
#[test]
fn a_wheel_move_a_press_and_a_key_drop_the_scroll_of_a_navigation() {
    let files = GuestFiles::write("target_clears", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let rect = shell.calculate_view_rects()[0];
    move_pointer(&mut shell, &mut buffers, rect.min_x + 50, rect.min_y + 200);
    let has_target = |shell: &Shell| shell.view(0).scroll_target().is_some();
    let aim = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        follow_file_route(shell, "/#missing");
        buffers.draw(shell);
        assert!(has_target(shell));
    };

    aim(&mut shell, &mut buffers);
    shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now());
    assert!(!has_target(&shell));
    for button in [MouseButton::Left, MouseButton::Right, MouseButton::Middle] {
        aim(&mut shell, &mut buffers);
        shell.apply_mouse_button(button, true, Instant::now(), 1280, 800);
        shell.apply_mouse_button(button, false, Instant::now(), 1280, 800);
        shell.close_popover();
        assert!(!has_target(&shell), "{button:?}");
    }
    aim(&mut shell, &mut buffers);
    shell.apply_mouse_button(MouseButton::Other(9), true, Instant::now(), 1280, 800);
    assert!(has_target(&shell));
    shell.open_popover = Some(ShellPopover::Menu);
    shell.ready_view_for_key(0, &Key::Named(NamedKey::Escape));
    assert!(has_target(&shell));
    shell.open_popover = None;
    aim(&mut shell, &mut buffers);
    shell.ready_view_for_key(0, &Key::Named(NamedKey::Control));
    assert!(has_target(&shell));
    shell.ready_view_for_key(0, &Key::Character("x".into()));
    assert!(!has_target(&shell));
}

// Catches a press on a loading page that drops the offsets the page carries for the app its load answers with
#[test]
fn a_press_on_a_loading_page_keeps_the_offsets_it_carries() {
    let mut pins = build_memory_pins();
    let net = build_idle_client();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let app = RemoteAddress::parse("nak://example.org/app").unwrap();
    let mut view = View::open_remote(app.clone(), &net, &mut pins);
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.scroll_page_frame_to(300);
    let other = RemoteAddress::parse("nak://example.org/other").unwrap();
    view.leave_through_failure_page(other, app, &net, &mut pins);
    let mut shell = Shell::new(view);
    shell.render_opening_frame(1280, 800);
    let rect = shell.calculate_view_rects()[0];
    record_pointer_at(&mut shell, [rect.min_x + 100, rect.min_y + 300]);
    press_left(&mut shell);
    release_left(&mut shell);
    let view = shell.view_mut(0);
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let target = view.scroll_target();
    let keeps_page = |saved: &SavedScroll| saved.offsets.iter().any(|pair| pair.offset == [0, 300]);
    assert!(
        matches!(target, Some(ScrollTarget::Offsets(saved)) if keeps_page(saved)),
        "{target:?}"
    );
}

// Catches a Back that scrolls to the fragment of its entry over the offsets the entry saved, a Back to a page left at its
// top that lands elsewhere, and a Back and a Forward before a frame that save the offsets of the entry they step over
#[test]
fn back_and_forward_return_to_the_offsets_each_entry_was_left_at() {
    let files = GuestFiles::write("target_history", 1);
    let mut buffers = FrameBuffers::new();
    let mut elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    elements[3 + 10].id = TARGET_ROW;
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let read_offsets = |shell: &Shell| {
        let scrolls = &shell.view(0).input.scrolls;
        [
            scrolls.find_offset(0)[VERTICAL],
            scrolls.find_offset(SCROLLED_LIST)[VERTICAL],
        ]
    };
    let step = |shell: &mut Shell, navigation: Navigation| {
        shell.navigate(0, navigation, 1280, 800);
    };
    follow_file_route(&mut shell, "/#target_row");
    buffers.draw(&mut shell);
    let [page, list] = read_offsets(&shell);
    assert!(page > 50 && list == 400, "{page} {list}");
    (shell.view_mut(0).input.scrolls).scroll_to(Scrollbar::vertical(0), 50);
    buffers.draw(&mut shell);

    step(&mut shell, Navigation::Back);
    buffers.draw(&mut shell);
    assert_eq!(read_offsets(&shell), [0, 0]);
    step(&mut shell, Navigation::Forward);
    buffers.draw(&mut shell);
    assert_eq!(read_offsets(&shell), [50, 400]);

    step(&mut shell, Navigation::Back);
    step(&mut shell, Navigation::Forward);
    buffers.draw(&mut shell);
    assert_eq!(read_offsets(&shell), [50, 400]);
    step(&mut shell, Navigation::Back);
    buffers.draw(&mut shell);
    assert_eq!(read_offsets(&shell), [0, 0]);
}

// Catches a kept list moving on route changes or Back/Forward, a sticky-bottom kept list being pulled to the end on
// Back, a page or plain list retaining its offset, or a kept list failing to restore after a route omitted it or
// switched apps.
#[test]
fn a_list_that_keeps_its_scroll_moves_neither_with_its_page_nor_with_back_and_returns_once_it_was_gone() {
    const LISTS: [&str; 3] = ["menu", "plain", "log"];
    let files = GuestFiles::write("kept_scroll", 2);
    let mut shell = open_workspace_guest(&files, "menu");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let read_offsets = |shell: &Shell| {
        let scrolls = &shell.view(0).input.scrolls;
        let [menu, plain, log] = LISTS.map(|list| scrolls.find_offset(id(list))[VERTICAL]);
        [shell.view(0).read_root_scroll(), menu, plain, log]
    };
    let scroll_to = |shell: &mut Shell, buffers: &mut FrameBuffers, [page, menu, plain, log]: [i32; 4]| {
        let scrolls = &mut shell.view_mut(0).input.scrolls;
        scrolls.scroll_to(Scrollbar::vertical(0), page);
        for (list, offset) in LISTS.into_iter().zip([menu, plain, log]) {
            scrolls.scroll_to(Scrollbar::vertical(id(list)), offset);
        }
        buffers.draw(shell);
        assert_eq!(read_offsets(shell), [page, menu, plain, log]);
    };
    let step = |shell: &mut Shell, buffers: &mut FrameBuffers, navigation| {
        shell.navigate(0, navigation, 1280, 800);
        buffers.draw(shell);
    };
    let log_end = read_offsets(&shell)[3];
    assert!(log_end > 0);
    scroll_to(&mut shell, &mut buffers, [20, 150, 160, log_end]);

    press_link_element(&mut shell, &mut buffers, item_id("menu_link", 0), MouseButton::Left);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_file_route(&shell), "/second");
    assert_eq!(read_offsets(&shell), [0, 150, 0, log_end]);

    let second = [80, 250, 260, 70];
    scroll_to(&mut shell, &mut buffers, second);
    step(&mut shell, &mut buffers, Navigation::Back);
    assert_eq!(read_offsets(&shell), [20, 250, 160, 70]);
    step(&mut shell, &mut buffers, Navigation::Forward);
    assert_eq!(read_offsets(&shell), second);

    follow_file_route(&mut shell, "/alone");
    buffers.draw(&mut shell);
    assert_eq!(read_offsets(&shell), [0; 4]);
    step(&mut shell, &mut buffers, Navigation::Back);
    assert_eq!(read_offsets(&shell), second);

    let other = ViewAddress::Guest(GuestAddress::file(files.paths[1].clone()));
    step(&mut shell, &mut buffers, Navigation::Open(other.into()));
    assert_eq!(read_offsets(&shell), [0; 4]);
    step(&mut shell, &mut buffers, Navigation::Back);
    assert_eq!(read_offsets(&shell), second);

    follow_file_route(&mut shell, "/alone");
    buffers.draw(&mut shell);
    follow_file_route(&mut shell, "/second");
    buffers.draw(&mut shell);
    assert_eq!(read_offsets(&shell), [0, 0, 0, log_end]);
}

// Catches the flag being read from the frame of the route before, so a list keeps its offset on a page that does not flag
// it or loses it on one that does, and saved offsets left with no container that hold the place of a scroll the guest asks
// for.
#[test]
fn a_kept_scroll_follows_the_flag_of_the_new_route_and_leaves_room_for_a_scroll_of_the_guest() {
    let files = GuestFiles::write("kept_scroll_flag", 1);
    let mut shell = open_guest_at(&files, "menu", "/second", [1280, 800]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let menu = Scrollbar::vertical(id("menu"));
    let read_menu = |shell: &Shell| shell.view(0).input.scrolls.find_offset(menu.id)[VERTICAL];
    let scroll_to = |shell: &mut Shell, buffers: &mut FrameBuffers, offset| {
        shell.view_mut(0).input.scrolls.scroll_to(menu, offset);
        buffers.draw(shell);
        assert_eq!(read_menu(shell), offset);
    };
    let follow = |shell: &mut Shell, buffers: &mut FrameBuffers, route| {
        follow_file_route(shell, route);
        buffers.draw(shell);
    };
    let step = |shell: &mut Shell, buffers: &mut FrameBuffers, navigation| {
        shell.navigate(0, navigation, 1280, 800);
        buffers.draw(shell);
    };

    scroll_to(&mut shell, &mut buffers, 100);
    follow(&mut shell, &mut buffers, "/loose");
    assert_eq!(read_menu(&shell), 0);
    scroll_to(&mut shell, &mut buffers, 200);
    follow(&mut shell, &mut buffers, "/second");
    assert_eq!(read_menu(&shell), 200);
    scroll_to(&mut shell, &mut buffers, 300);
    step(&mut shell, &mut buffers, Navigation::Back);
    assert_eq!(read_menu(&shell), 200);
    scroll_to(&mut shell, &mut buffers, 250);
    step(&mut shell, &mut buffers, Navigation::Back);
    assert_eq!(read_menu(&shell), 250);

    follow(&mut shell, &mut buffers, "/fixed");
    let end = read_menu(&shell);
    assert!(end > 300);
    follow(&mut shell, &mut buffers, "/second");
    scroll_to(&mut shell, &mut buffers, 100);
    step(&mut shell, &mut buffers, Navigation::Back);
    assert_eq!(read_menu(&shell), end);
}

// Catches a link to the address on screen that moves the page before the guest drew the change, a glide toward the top
// that does not start, and a glide whose first vblank finds the clock unset and stays where it began
#[test]
fn a_link_to_the_address_on_screen_glides_to_the_top_from_the_frame_after_the_change() {
    let files = GuestFiles::write("target_same_address", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.settings.values.scroll.is_smooth = true;
    (shell.view_mut(0).input.scrolls).scroll_to(Scrollbar::vertical(0), 300);
    buffers.draw(&mut shell);
    follow_file_route(&mut shell, ROOT_ROUTE);
    assert_eq!(shell.view(0).read_root_scroll(), 300);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).read_root_scroll(), 300);
    assert_eq!(shell.view(0).calculate_root_destination(), 0);
    shell.advance_scroll_glides(Instant::now() + GLIDE_FRAME);
    assert!(shell.view(0).read_root_scroll() < 300);
}

// Catches a glide of a navigation that a hit-test solve outside the frame starts with the clock of the glides unset, so the
// first vblank steps it by zero
#[test]
fn a_glide_started_by_a_hit_test_solve_moves_on_the_first_vblank() {
    let files = GuestFiles::write("target_hit_test_glide", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.settings.values.scroll.is_smooth = true;
    (shell.view_mut(0).input.scrolls).scroll_to(Scrollbar::vertical(0), 300);
    buffers.draw(&mut shell);
    follow_file_route(&mut shell, ROOT_ROUTE);
    let rect = shell.calculate_view_rects()[0];
    let context = shell.build_frame_context(0, rect, true, 0);
    let mut awaited = [false; MAX_VIEWS];
    awaited[0] = shell.send_awaited_view_render(0, context);
    shell.wait_for_view_jobs(awaited, false);
    assert!(shell.view(0).scroll_target().is_some());
    shell.solve_view_hit_test(0);
    assert_eq!(shell.view(0).read_root_scroll(), 300);
    assert_eq!(shell.view(0).calculate_root_destination(), 0);
    shell.advance_scroll_glides(Instant::now() + GLIDE_FRAME);
    assert!(shell.view(0).read_root_scroll() < 300);
}

// Catches a fragment typed in the bar that loads the app again or opens a new instance
#[test]
fn a_fragment_typed_in_the_bar_changes_the_route_without_a_load() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    open_through_bar(&mut shell, "nak://example.org/app");
    assert!(loads.answer(&mut shell, Ok("app")));
    let serial = shell.view(0).serial();
    open_through_bar(&mut shell, "nak://example.org/app#section");
    assert!(loads.left.try_recv().is_err());
    let view = shell.view(0);
    assert_eq!(view.serial(), serial);
    assert_eq!(view.format_address(), "nak://example.org/app#section");
    assert!(view.has_unsent_route_change());
}

// Catches a Back to a local file that no longer opens that stays on the entry it left, and a Reload of that failure page
// that does not open the file once it is back.
#[test]
fn back_to_a_missing_local_file_shows_its_failure_page_and_reload_opens_it_again() {
    let files = GuestFiles::write("missing_back", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    open_through_bar(&mut shell, "about:licenses");
    let image = fs::read(&files.paths[0]).unwrap();
    fs::remove_file(&files.paths[0]).unwrap();
    shell.navigate(0, Navigation::Back, 1280, 800);
    let view = shell.view(0);
    assert!(view.guest().is_none() && view.can_step(1));
    assert_eq!(view.format_address(), files.paths[0].to_string_lossy());
    fs::write(&files.paths[0], image).unwrap();
    shell.reload_view(0, 1280, 800);
    assert!(shell.view(0).guest().is_some());
}

// Catches a plain failure that drops the guest or draws its banner over another pane of a split, a pin failure that keeps
// the page, and a Leave that keeps the refused entry for Forward.
#[test]
fn a_plain_failure_keeps_the_page_with_a_banner_and_a_pin_failure_replaces_it_until_leave() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    let second = shell.add_view(1280, 800).expect("a second pane");
    let address = TypedAddress::from(ViewAddress::Guest(GuestAddress::Remote(parse_public_remote())));
    shell.navigate(second, Navigation::Open(address.clone()), 1280, 800);
    let refused = Err(LoadError::Connect("refused".to_owned()));
    assert!(loads.answer(&mut shell, refused));
    let view = shell.view(second);
    assert!(view.is_home_page() && view.load_banner().is_some());
    shell.body_rect = calculate_body_rect(1280, 800, BAR_HEIGHT, DEFAULT_SCALE_PERMILLE);
    shell.build_shell_ui(1280);
    shell.solve_shell(1280, 800, &mut []);
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[second];
    let retry = find_shell_rect(&shell, item_id(RETRY_LOAD_ID_NAME, second as u32)).unwrap();
    assert!(retry.x >= pane.min_x && retry.x + retry.w <= pane.max_x);
    assert!(find_shell_rect(&shell, item_id(RETRY_LOAD_ID_NAME, 0)).is_none());

    shell.navigate(second, Navigation::Open(address), 1280, 800);
    let rollback = Err(LoadError::Rollback { floor: 2, version: 1 });
    assert!(loads.answer(&mut shell, rollback));
    assert!(shell.view(second).find_pin_failure().is_some());
    shell.navigate(second, Navigation::Leave, 1280, 800);
    let view = shell.view(second);
    assert!(view.is_home_page());
    assert!(!view.can_step(1) && !view.can_step(-1));
}

// Catches a refusal without a way to set a search app, a Settings button or menu item that does not open the settings, a
// Settings button that leaves the row of the search app below the fold, a button that keeps the refusal or drops the text of
// the bar, and Alt+Enter that opens a tab for a search it cannot run
#[test]
fn a_search_without_a_search_app_offers_the_settings_without_opening_a_tab() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    type_into_bar(&mut shell, "?rust");
    shell.open_address(1280, 800);
    assert_eq!(shell.tab().open_error, Some(OpenError::SearchEngineUnset));
    assert!(loads.left.try_recv().is_err());
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let settings = find_shell_rect(&shell, OPEN_SEARCH_SETTINGS).unwrap();
    let [x, y] = [settings.x + settings.w / 2, settings.y + settings.h / 2];
    click_at(&mut shell, &mut buffers, x, y);
    assert_eq!(shell.tabs.len(), 2);
    assert!(shell.active_view().is_settings_page());
    assert!(shell.tabs[0].open_error.is_none());
    buffers.draw(&mut shell);
    let page = shell.active_view();
    let row = (page.solver()).node_rect(find_view_element(page, SEARCH_ENGINE_ROW));
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
    let top_half = pane.min_y..pane.min_y + i32::from(pane.height()) / 2;
    assert!(top_half.contains(&row.y), "row at {}", row.y);
    shell.select_tab(0);
    assert_eq!(shell.address_edit().map(TextEdit::text), Some("?rust"));

    shell.apply_shell_action(OPEN_IN_NEW_TAB, 1280, 800);
    assert_eq!(shell.tabs.len(), 2);
    assert_eq!(shell.tab().open_error, Some(OpenError::SearchEngineUnset));
    assert!(loads.left.try_recv().is_err());
    shell.apply_shell_action(OPEN_SETTINGS, 1280, 800);
    assert!(shell.tabs[0].open_error.is_none());
}

// Catches a home page that loads anything before a click, and a card of an app that opens its app without the key of the
// link or at another address
#[test]
fn the_home_page_does_not_load_until_a_card_opens_its_app_with_the_key_of_the_link() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert!(loads.left.try_recv().is_err());
    click_view_element(&mut shell, &mut buffers, id("studio"));
    loads.answer(&mut shell, Err(LoadError::Connect(String::new())));
    let remote = &shell
        .view(0)
        .load_banner()
        .expect("the load of the card failed")
        .request
        .remote;
    assert_eq!(remote.format_without_key(), "nak://nak-labs.org/studio");
    assert!(remote.key().is_some());
}

// Catches a move that leaves behind the keys the store still had to write, a store that keeps writing into the old
// folder, and a nak-data folder that a late write of the old store makes again beside the program
#[test]
fn a_move_of_the_data_folder_from_settings_takes_the_keys_the_store_still_had_to_write() {
    let root = TempDir::create("shell-move-data");
    let program = root.path.join("program");
    let home = root.path.join("home");
    let portable = build_portable_dir(&program);
    fs::create_dir_all(&portable).unwrap();
    let find = || find_data_dir(None, None, Some(&program), Some(&home)).unwrap();
    let mut settings = SettingsState::read(Settings::default(), Some(find()));
    settings.move_target = find_move_target(&find(), Some(&program), Some(&home));
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    let (results, _) = mpsc::channel();
    shell.net = NetClient::idle(results, shell.clone_wake());
    shell.set_settings(settings);
    let remotes = ["nak://example.org/", "nak://example.com/"].map(|text| RemoteAddress::parse(text).unwrap());
    for remote in &remotes {
        let identity = PublisherChain::from_chain(KEY_A, None);
        assert_eq!(shell.pins.record_host(remote, &identity), Ok(KeyStatus::FirstVisit));
    }
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, id("settings_move_data_dir"));
    let home_data = build_home_data_dir(&home);
    assert!(!portable.exists());
    assert_eq!(shell.pins.dir(), Some(home_data.as_path()));
    let mut moved = PinStore::new(Some(build_named_data_dir(&home_data)), shell.clone_wake());
    for remote in &remotes {
        assert_eq!(moved.read_key_status(remote), KeyStatus::Pinned);
    }
}

// Catches a backdrop press or an Esc that changes the question, and a store of saved keys left on the old folder
#[test]
fn a_click_on_use_portable_closes_the_question_and_the_window_follows_the_nak_data_folder() {
    let root = TempDir::create("shell-first-run");
    let program = root.path.join("program");
    let mut shell = open_first_run(&program, &root.path.join("home"));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let backdrop = id("first_run");
    let view = shell.view(0);
    let rect = view.solver().node_rect(find_view_element(view, backdrop));
    let [x, y] = [rect.x + 4, rect.y + 4];
    assert_eq!(view.solver().find_hot_id(x, y), backdrop);
    click_at(&mut shell, &mut buffers, x, y);
    buffers.draw(&mut shell);
    assert!(shell.settings.first_run.is_some());
    assert!(has_view_element(shell.view(0), backdrop));
    let switch = id("first_run_portable_registers");
    shell.view_mut(0).set_keyboard_focus(switch);
    buffers.draw(&mut shell);
    assert!(!shell.apply_escape());
    assert_eq!(shell.view(0).focused_id(), switch);
    assert!(shell.press_keyboard_focus(1280, 800));
    assert!(
        shell
            .settings
            .first_run
            .as_ref()
            .is_some_and(|first_run| first_run.registers_portable)
    );
    assert!(shell.press_keyboard_focus(1280, 800));
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, id("first_run_portable"));
    buffers.draw(&mut shell);
    assert!(shell.settings.first_run.is_none());
    assert!(!has_view_element(shell.view(0), backdrop));
    assert_eq!(shell.pins.dir(), Some(build_portable_dir(&program).as_path()));
}

// Catches a held address that loads before the answer or not after it, and a Start clean that takes the folder
#[test]
fn the_address_of_the_command_line_waits_for_the_answer_about_a_held_nak_data_folder() {
    let root = TempDir::create("shell-held");
    let program = root.path.join("program");
    let portable = build_portable_dir(&program);
    fs::create_dir_all(&portable).unwrap();
    let planted = "default_search_url=nak://find.example/s\n";
    fs::write(portable.join("settings.cfg"), planted).unwrap();
    for (answer, folder) in [
        ("held_data_dir_use", Some(portable.as_path())),
        ("held_data_dir_start_clean", None),
    ] {
        let mut shell = open_held_data_dir(&program, &root.path.join("home"));
        shell.render_opening_frame(1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        assert!(!shell.view(0).has_pending_load(), "{answer}");
        click_view_element(&mut shell, &mut buffers, id(answer));
        buffers.draw(&mut shell);
        assert!(shell.settings.held_data_dir.is_none(), "{answer}");
        assert!(!has_view_element(shell.view(0), id("held_data_dir")), "{answer}");
        assert_eq!(shell.pins.dir(), folder, "{answer}");
        let data_dir = shell.settings.data_dir.as_ref().map(|data_dir| data_dir.path.as_path());
        assert_eq!(data_dir, folder, "{answer}");
        assert!(shell.view(0).has_pending_load(), "{answer}");
        assert_eq!(shell.resolve_bar_text("?rust").is_ok(), folder.is_some(), "{answer}");
    }
    assert_eq!(fs::read_to_string(portable.join("settings.cfg")).unwrap(), planted);
}

// Catches a question whose buttons a short View hides below its edge, and a wheel that scrolls the home page under it
#[test]
fn the_wheel_scrolls_the_question_in_a_short_view_and_its_button_takes_the_press() {
    let root = TempDir::create("shell-first-run-short");
    let mut shell = open_first_run(&root.path.join("program"), &root.path.join("home"));
    shell.settings.values.scroll.is_smooth = false;
    let short_h = 360;
    shell.render_opening_frame(1280, short_h);
    let mut buffers = FrameBuffers::new();
    buffers.draw_at(&mut shell, 1280, short_h);
    let button = id("first_run_portable");
    let view = shell.view(0);
    let page = view.solver().node_rect(0);
    let rect = view.solver().node_rect(find_view_element(view, button));
    assert!(
        rect.y + rect.h > page.y + page.h,
        "Use portable sits under the edge of the View"
    );
    let panel = view
        .solver()
        .node_rect(find_view_element(view, child_id(id("first_run"), 1)));
    let [x, y] = [panel.x + panel.w / 2, page.y + page.h / 2];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw_at(&mut shell, 1280, short_h);
    for _ in 0..10 {
        shell.scroll(MouseScrollDelta::LineDelta(0.0, -3.0), Instant::now());
        buffers.draw_at(&mut shell, 1280, short_h);
    }
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    click_view_element_at(&mut shell, &mut buffers, button, [1280, short_h]);
    assert!(shell.settings.first_run.is_none());
}

// Catches a link of the home page, a button of the settings or an item of the menu that loads the shortcuts over the page
// it sits on, opens another page, or does nothing on Enter, and a menu item that loses its icon
#[test]
fn the_home_page_the_settings_and_the_menu_open_the_keyboard_shortcuts_in_a_new_tab() {
    let ways = [
        (HostPage::Home, false),
        (HostPage::Home, true),
        (HostPage::Settings, false),
        (HostPage::Settings, true),
        (HostPage::Licenses, false),
    ];
    for (page, uses_keyboard) in ways {
        let mut shell = Shell::new(View::from_page(page));
        shell.render_opening_frame(1280, 800);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        if page == HostPage::Licenses {
            shell.apply_shell_action(MENU, 1280, 800);
            buffers.draw(&mut shell);
            let item = find_shell_index(&shell, OPEN_SHORTCUTS).unwrap();
            assert_eq!(shell.shell_solver.element_text(item + 1), KEYBOARD_ICON_TEXT);
            let rect = find_shell_rect(&shell, OPEN_SHORTCUTS).unwrap();
            click_at(&mut shell, &mut buffers, rect.x + rect.w / 2, rect.y + rect.h / 2);
        } else if uses_keyboard {
            shell.view_mut(0).set_keyboard_focus(OPEN_KEYBOARD_SHORTCUTS);
            assert!(shell.press_keyboard_focus(1280, 800));
        } else {
            click_view_element(&mut shell, &mut buffers, OPEN_KEYBOARD_SHORTCUTS);
        }
        buffers.draw(&mut shell);
        let way = format!("{page:?}, keyboard {uses_keyboard}");
        assert_eq!(shell.tabs.len(), 2, "{way}");
        assert_eq!(shell.tabs[0].views[0].to_entry().address, ViewAddress::Page(page));
        let opened = shell.view(0).to_entry().address;
        assert_eq!(opened, ViewAddress::Page(HostPage::Shortcuts), "{way}");
    }
}

// Catches a search that drops the key of the search app or sends its text unescaped, an empty text that loads a file named
// .nak, and a local file that Enter on its own address loads at another place or refuses
#[test]
fn a_search_loads_the_search_app_once_and_the_shown_address_of_a_file_reloads_it() {
    let dir = TempDir::create("shell-search");
    let key = "ab".repeat(32);
    let engine = format!("nak://find.example/s?nak-key={key}");
    fs::write(dir.path.join("settings.cfg"), format!("default_search_url={engine}\n")).unwrap();
    let (mut shell, loads) = open_answered_shell();
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    for text in ["", "  ", "?"] {
        type_into_bar(&mut shell, text);
        shell.open_address(1280, 800);
        assert!(shell.address_edit().is_some(), "{text:?}");
        assert!(shell.tab().open_error.is_none(), "{text:?}");
    }
    type_into_bar(&mut shell, "?rust lifetimes");
    shell.open_address(1280, 800);
    loads.answer(&mut shell, Err(LoadError::Connect(String::new())));
    assert!(loads.left.try_recv().is_err());
    let banner = shell.view(0).load_banner().expect("the search failed");
    assert_eq!(
        banner.request.remote.to_string(),
        format!("nak://find.example/s?q=rust%20lifetimes&nak-key={key}")
    );

    let files = GuestFiles::write("shown_file_address", 1);
    let shown_paths = [files.paths[0].clone(), build_refused_path(&files.paths[0])];
    for path in shown_paths {
        let mut shell = Shell::new(View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap());
        shell.render_opening_frame(1280, 800);
        let serial = shell.view(0).serial();
        shell.focus_address();
        shell.open_address(1280, 800);
        assert!(shell.tab().open_error.is_none(), "{}", path.display());
        assert_ne!(shell.view(0).serial(), serial, "{}", path.display());
        assert_eq!(shell.view(0).to_entry().address, {
            ViewAddress::Guest(GuestAddress::file(path))
        });
    }
}

// Catches a failed lookup of a typed host that does not offer a search, an offer for a text that names a path, a port, a
// fragment or a scheme, or for another failure, an offer that Retry drops, and an offer left on the guest under it
#[test]
fn a_failed_lookup_of_a_typed_host_offers_to_search_its_text_in_the_load_banner() {
    let dir = TempDir::create("shell-search-offer");
    let engine = "nak://find.example/s";
    fs::write(dir.path.join("settings.cfg"), format!("default_search_url={engine}\n")).unwrap();
    let (mut shell, loads) = open_answered_shell();
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    let lookup_failed = || Err(LoadError::Resolve("unknown host".to_owned()));
    let search = item_id(SEARCH_ID_NAME, 0);
    open_through_bar(&mut shell, "main.rs");
    loads.answer(&mut shell, lookup_failed());
    assert_eq!(shell.view(0).find_search_offer(), Some("main.rs"));
    FrameBuffers::new().draw(&mut shell);
    assert!(find_shell_rect(&shell, search).is_some());
    shell.apply_shell_action(item_id(RETRY_LOAD_ID_NAME, 0), 1280, 800);
    loads.answer(&mut shell, lookup_failed());
    assert_eq!(shell.view(0).find_search_offer(), Some("main.rs"));
    shell.apply_shell_action(search, 1280, 800);
    loads.answer(&mut shell, Err(LoadError::Connect(String::new())));
    let banner = shell.view(0).load_banner().expect("the search failed");
    assert_eq!(banner.request.remote.to_string(), format!("{engine}?q=main.rs"));
    assert_eq!(shell.view(0).find_search_offer(), None);

    for text in ["main.rs/", "main.rs:9000", "main.rs#x", "nak://main.rs"] {
        open_through_bar(&mut shell, text);
        loads.answer(&mut shell, lookup_failed());
        assert_eq!(shell.view(0).find_search_offer(), None, "{text}");
    }
    open_through_bar(&mut shell, "main.rs");
    loads.answer(&mut shell, Err(LoadError::Connect(String::new())));
    assert_eq!(shell.view(0).find_search_offer(), None);

    open_through_bar(&mut shell, PUBLIC_ADDRESS);
    loads.answer(&mut shell, Ok("app"));
    open_through_bar(&mut shell, "main.rs");
    loads.answer(&mut shell, lookup_failed());
    assert_eq!(shell.view(0).find_search_offer(), Some("main.rs"));
    shell.apply_shell_action(item_id(DISMISS_LOAD_ID_NAME, 0), 1280, 800);
    shell.apply_shell_action(item_id(RELOAD_VIEW_ID_NAME, 0), 1280, 800);
    loads.answer(&mut shell, lookup_failed());
    assert!(shell.view(0).load_banner().is_some());
    assert_eq!(shell.view(0).find_search_offer(), None);
}

// Catches a new tab of a typed host that loses its text, which leaves its failure page without the offer, a Reload of
// that page that drops it, a new tab that leaves the refusal of an earlier Enter on the tab it left, and a Search button
// drawn while no search engine is set
#[test]
fn a_failure_page_of_a_typed_host_offers_to_search_its_text_beside_reload() {
    let dir = TempDir::create("shell-search-offer-page");
    let engine = "nak://find.example/s";
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    type_into_bar(&mut shell, "?rust");
    shell.open_address(1280, 800);
    assert_eq!(shell.tab().open_error, Some(OpenError::SearchEngineUnset));
    type_into_bar(&mut shell, "main.rs");
    shell.apply_shell_action(OPEN_IN_NEW_TAB, 1280, 800);
    assert_eq!(shell.tabs.len(), 2);
    assert!(shell.tabs[0].open_error.is_none());
    let lookup_failed = || Err(LoadError::Resolve("unknown host".to_owned()));
    loads.answer(&mut shell, lookup_failed());
    let view = shell.active_view();
    assert!(view.load_banner().is_none() && view.build_banner().is_some());
    assert_eq!(view.find_search_offer(), Some("main.rs"));
    FrameBuffers::new().draw(&mut shell);
    assert!(find_shell_rect(&shell, item_id(SEARCH_ID_NAME, 0)).is_none());
    assert!(find_shell_rect(&shell, item_id(RELOAD_VIEW_ID_NAME, 0)).is_some());
    fs::write(dir.path.join("settings.cfg"), format!("default_search_url={engine}\n")).unwrap();
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    FrameBuffers::new().draw(&mut shell);
    assert!(find_shell_rect(&shell, item_id(SEARCH_ID_NAME, 0)).is_some());
    shell.apply_shell_action(item_id(RELOAD_VIEW_ID_NAME, 0), 1280, 800);
    loads.answer(&mut shell, lookup_failed());
    assert_eq!(shell.active_view().find_search_offer(), Some("main.rs"));
    shell.apply_shell_action(item_id(SEARCH_ID_NAME, 0), 1280, 800);
    assert!(shell.tab().open_error.is_none());
    assert_eq!(shell.active_view().format_address(), format!("{engine}?q=main.rs"));
}

// Catches an address typed again on its failure page that keeps the typed host of the Enter before it, and a typed address
// that adds an entry to the history over its own failure page
#[test]
fn an_address_typed_again_on_its_failure_page_carries_the_typed_host_of_that_enter() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    type_into_bar(&mut shell, "nak://main.rs");
    shell.apply_shell_action(OPEN_IN_NEW_TAB, 1280, 800);
    let lookup_failed = || Err(LoadError::Resolve("unknown host".to_owned()));
    loads.answer(&mut shell, lookup_failed());
    assert_eq!(shell.active_view().find_search_offer(), None);
    for (text, offer) in [("main.rs", Some("main.rs")), ("nak://main.rs", None)] {
        open_through_bar(&mut shell, text);
        loads.answer(&mut shell, lookup_failed());
        assert_eq!(shell.active_view().find_search_offer(), offer, "{text}");
    }
    let view = shell.active_view();
    assert!(!view.can_step(-1) && !view.can_step(1));
}

// Catches Enter on the address on screen that keeps the instance or leaves the caret in the bar, a link to the address
// on screen that loads it again or leaves the guest untold or without a frame, a change of only the fragment that sends a
// request, and a View that does not run that changes the route of its frozen guest.
#[test]
fn enter_on_the_address_on_screen_restarts_the_app_and_a_link_to_it_tells_the_running_app() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    open_through_bar(&mut shell, PUBLIC_ADDRESS);
    assert!(loads.answer(&mut shell, Ok("app")));
    let serial = shell.view(0).serial();

    follow(&mut shell, PUBLIC_ADDRESS);
    assert!(loads.left.try_recv().is_err());
    assert_eq!(shell.view(0).serial(), serial);
    assert!(shell.view(0).has_unsent_route_change());
    let history = shell.view(0).history();
    assert!(history.peek(1).is_none());
    assert_eq!(
        history.peek(-1).map(|entry| &entry.address),
        Some(&ViewAddress::Page(HostPage::Home))
    );

    assert!(shell.has_unsent_input(0));

    shell.tab_mut().open_error = Some("an earlier address did not parse".to_owned().into());
    shell.focus_address();
    shell.open_address(1280, 800);
    assert!(shell.address_edit().is_none() && shell.tab().open_error.is_none());
    assert!(loads.answer(&mut shell, Ok("app")));
    assert_ne!(shell.view(0).serial(), serial);
    let serial = shell.view(0).serial();
    follow(&mut shell, &format!("{PUBLIC_ADDRESS}#top"));
    assert!(loads.left.try_recv().is_err());
    assert_eq!(shell.view(0).serial(), serial);
    assert_eq!(shell.view(0).format_address(), format!("{PUBLIC_ADDRESS}#top"));

    shell.view_mut(0).throttle();
    follow(&mut shell, &format!("{PUBLIC_ADDRESS}#top"));
    assert!(shell.view(0).has_pending_load());
    assert!(loads.left.try_recv().is_ok());
}

// Catches a reload of a local file that starts it at `/`, a mouse button that steps the history on its release too, and a
// close to the home page that keeps the entries of the closed address.
#[test]
fn a_local_file_reloads_at_its_route_and_back_steps_once_per_click() {
    let files = GuestFiles::write("file_routes", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let at = |route: &str| GuestAddress::File {
        path: files.paths[0].clone(),
        route: route.to_owned(),
    };
    shell.navigate(0, Navigation::Follow(at("/b")), 1280, 800);
    shell.reload_view(0, 1280, 800);
    let read_address = |shell: &Shell| shell.view(0).guest().unwrap().address().clone();
    assert_eq!(read_address(&shell), at("/b"));

    let now = Instant::now();
    assert!(shell.apply_mouse_button(MouseButton::Back, true, now, 1280, 800));
    shell.apply_mouse_button(MouseButton::Back, false, now, 1280, 800);
    assert_eq!(read_address(&shell), at("/"));
    assert!(!shell.view(0).can_step(-1));

    shell.navigate(0, Navigation::Forward, 1280, 800);
    shell.close_view(0, 1280, 800);
    let view = shell.view(0);
    assert!(view.is_home_page());
    assert!(!view.can_step(-1) && !view.can_step(1));
}

// Catches a route change of the same instance whose answer forgets the inspected element, and a load banner that takes the
// place of the banner of a throttled guest.
#[test]
fn a_route_change_keeps_the_inspected_element_and_a_throttled_view_keeps_its_banner_beside_a_load_banner() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    open_through_bar(&mut shell, PUBLIC_ADDRESS);
    assert!(loads.answer(&mut shell, Ok("app")));
    let inspected = InspectedElement {
        serial: 0,
        view_index: 0,
        element_index: 0,
    };
    shell.devtools.inspected_element = Some(inspected);
    follow(&mut shell, &format!("{PUBLIC_ADDRESS}/level"));
    assert!(loads.answer(&mut shell, Ok("app")));
    assert!(shell.devtools.inspected_element == Some(inspected));

    shell.view_mut(0).throttle();
    open_through_bar(&mut shell, "nak://example.org/other");
    let refused = Err(LoadError::Connect("refused".to_owned()));
    assert!(loads.answer(&mut shell, refused));
    shell.body_rect = calculate_body_rect(1280, 800, BAR_HEIGHT, DEFAULT_SCALE_PERMILLE);
    shell.build_shell_ui(1280);
    shell.solve_shell(1280, 800, &mut []);
    assert!(find_shell_rect(&shell, item_id(RESUME_ID_NAME, 0)).is_some());
    assert!(find_shell_rect(&shell, item_id(RETRY_LOAD_ID_NAME, 0)).is_some());
}

// Catches a link of the Host that follows on the press, that gives the guest a `clicked_id`, that follows a release away
// from it, whose press starts a selection or leaves its active paint off, and a link of the guest that loses its `clicked_id` or
// starts a selection.
#[test]
fn a_host_link_follows_on_a_release_over_it_and_a_guest_link_keeps_its_press() {
    let files = GuestFiles::write("links", 1);
    let mut shell = open_link_guest(&files, 0, &[]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);

    press_link_element(&mut shell, &mut buffers, HOST_LINK, MouseButton::Left);
    assert_eq!(shell.view(0).input.pending_click, None);
    assert_eq!(shell.view(0).input.pressed_id, HOST_LINK);
    move_to_view_element(&mut shell, &mut buffers, GUEST_LINK);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    assert_eq!(read_file_route(&shell), "/");
    assert!(shell.view(0).input.selection.is_none());

    press_link_element(&mut shell, &mut buffers, HOST_LINK, MouseButton::Left);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    assert_eq!(read_file_route(&shell), "/gallery");
    assert!(shell.is_link_focused());
    buffers.draw(&mut shell);
    assert_eq!(read_frame_clicked_id(&shell), 0);

    press_link_element(&mut shell, &mut buffers, GUEST_LINK, MouseButton::Left);
    assert_eq!(shell.view(0).input.pending_click, Some(GUEST_LINK));
    move_to_view_element(&mut shell, &mut buffers, HOST_LINK);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    assert!(shell.view(0).input.selection.is_none());
}

// Catches a middle press over a link that starts the autoscroll, a middle release that opens the target in front of
// the tab or in its place, a left release after a middle press that follows the link, and a button inside a card link
// that loses its press to the card.
#[test]
fn a_middle_click_on_a_link_opens_it_in_a_background_tab_and_a_button_inside_a_card_keeps_its_press() {
    let files = GuestFiles::write("middle_links", 1);
    let mut shell = open_link_guest(&files, 0, &[]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);

    press_link_element(&mut shell, &mut buffers, HOST_LINK, MouseButton::Middle);
    assert!(!matches!(shell.mode, Mode::Dragging(Drag::Autoscroll { .. })));
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    assert_eq!(read_file_route(&shell), "/");
    shell.apply_mouse_button(MouseButton::Middle, false, Instant::now(), 1280, 800);
    assert_eq!((shell.tabs.len(), shell.active), (2, 0));
    let opened = shell.tabs[1].views[0].guest().unwrap().address();
    assert!(matches!(opened, GuestAddress::File { route, .. } if route == "/gallery"));
    assert_eq!(read_file_route(&shell), "/");

    press_link_element(&mut shell, &mut buffers, CARD_BUTTON, MouseButton::Left);
    assert_eq!(shell.view(0).input.pending_click, Some(CARD_BUTTON));
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    assert_eq!(read_file_route(&shell), "/");
}

// Catches Esc that gives the focus back to a link anchor the guest focused itself, and an Enter there that follows the
// link or falls through to a press of the guest.
#[test]
fn esc_back_to_a_link_the_guest_focused_keeps_enter_from_following_it() {
    let files = GuestFiles::write("layer_link", 1);
    let layer = UiElement {
        id: id("layer"),
        parent_index: 4,
        layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT | LAYER_ALIGN_INSIDE,
        width: 40,
        height: 40,
        ..UiElement::default()
    };
    let inside = UiElement {
        id: id("inside"),
        parent_index: 6,
        role: ROLE_BUTTON,
        width: 20,
        height: 20,
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    let mut shell = open_link_guest(&files, id("inside"), &[layer, inside]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).input.keyboard_focus, id("inside"));
    assert!(shell.apply_escape());
    assert_eq!(shell.view(0).input.keyboard_focus, CARD_LINK);
    assert!(shell.press_focused_link(1280, 800));
    assert_eq!(read_file_route(&shell), "/");
}

// Catches a middle click that opens a link behind the modal the guest shows.
#[test]
fn a_middle_click_on_a_link_behind_a_modal_opens_nothing() {
    let files = GuestFiles::write("modal_link", 1);
    let modal = UiElement {
        id: id("modal"),
        parent_index: 0,
        layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT | LAYER_ALIGN_INSIDE,
        width: 40,
        height: 40,
        role: ROLE_DIALOG,
        a11y_flags: A11Y_MODAL,
        ..UiElement::default()
    };
    let mut shell = open_link_guest(&files, 0, &[modal]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    press_link_element(&mut shell, &mut buffers, HOST_LINK, MouseButton::Middle);
    shell.apply_mouse_button(MouseButton::Middle, false, Instant::now(), 1280, 800);
    assert_eq!(shell.tabs.len(), 1);
}

// Catches a guest that moves the focus to a link and waits for an Enter, a refusal that fills the Console with one line
// for each frame, Enter on a link the person did not focus that follows it, two links to one target that share one Tab
// stop, and Enter on a link focused with Tab that does not follow it.
#[test]
fn a_focus_request_on_a_link_is_refused_and_tab_and_enter_reach_each_link() {
    let files = GuestFiles::write("focused_links", 1);
    let mut shell = open_link_guest(&files, HOST_LINK, &[]);
    let mut buffers = FrameBuffers::new();
    for _ in 0..3 {
        buffers.draw(&mut shell);
        shell.view_mut(0).input.queue.push_text("x", 0);
    }
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).input.keyboard_focus, 0);
    let lines = shell.view(0).console().lines();
    assert_eq!(lines.len(), 1);
    assert!(lines[0].count > 1 && lines[0].kind == LineKind::Host);
    shell.view_mut(0).set_keyboard_focus(HOST_LINK);
    assert!(shell.press_focused_link(1280, 800));
    assert_eq!(read_file_route(&shell), "/");
    assert_eq!(shell.view(0).console().lines().len(), 2);
    shell.view_mut(0).set_keyboard_focus(0);

    assert!(shell.move_keyboard_focus(false));
    assert_eq!(shell.view(0).input.keyboard_focus, HOST_LINK);
    assert!(shell.move_keyboard_focus(false));
    assert_eq!(shell.view(0).input.keyboard_focus, SECOND_LINK);
    assert!(shell.press_focused_link(1280, 800));
    assert_eq!(read_file_route(&shell), "/gallery");
}

// Catches a link to the web that opens a tab or loads the View, a middle click or Ctrl+Enter that drops the address, and
// a click that opens the address twice or unescaped.
#[test]
fn a_click_a_middle_click_and_ctrl_enter_on_a_web_link_each_open_its_address_once() {
    for (target, address) in [(WEB_TARGET, WEB_ADDRESS), (HTTP_TARGET, HTTP_ADDRESS)] {
        check_web_link(target, address);
    }
}

fn check_web_link(target: &'static str, address: &str) {
    let files = GuestFiles::write("web_links", 1);
    let mut shell = open_link_guest_to(&files, target, target.len(), 0, &[]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    for button in [MouseButton::Left, MouseButton::Middle] {
        press_link_element(&mut shell, &mut buffers, HOST_LINK, button);
        shell.apply_mouse_button(button, false, Instant::now(), 1280, 800);
        open_asked_external(&mut shell);
        assert_eq!(take_opened_urls(), [address]);
    }
    shell.view_mut(0).set_keyboard_focus(0);
    assert!(shell.move_keyboard_focus(false));
    shell.record_modifiers(ModifiersState::CONTROL);
    assert!(shell.press_focused_link(1280, 800));
    open_asked_external(&mut shell);
    assert_eq!(take_opened_urls(), [address]);
    assert_eq!(shell.tabs.len(), 1);
    assert_eq!(read_file_route(&shell), "/");
}

// Catches a second open before the token arrives that keeps the first address or opens both, a token that comes late and
// opens an address again, a refused address or a failure of the handler off the window thread that misses the Console of
// its View, and a line written at once that does not ask the window for a redraw.
#[test]
fn a_pending_web_open_takes_the_last_address_and_its_failure_reaches_the_console() {
    let files = GuestFiles::write("pending_web", 1);
    let mut shell = open_link_guest(&files, 0, &[]);
    shell.follow_link_target(0, Ok("https://a.org".to_owned()), LinkOpening::Here, 1280, 800);
    assert!(shell.mark_pending_external_asked());
    assert!(!shell.mark_pending_external_asked());
    shell.follow_link_target(
        0,
        Ok("mailto:b@c.org".to_owned()),
        LinkOpening::BackgroundTab,
        1280,
        800,
    );
    assert!(shell.mark_pending_external_asked());
    assert!(!shell.open_pending_external(Some("token")));
    assert!(!shell.open_pending_external(None));
    assert_eq!(take_opened_urls(), ["mailto:b@c.org"]);

    let view_serial = shell.view(0).serial();
    shell.pending_external = Some(PendingExternal {
        url: "C:\\x.bat".to_owned(),
        view_serial,
        is_asked: true,
    });
    assert!(shell.open_pending_external(None));
    assert!(take_opened_urls().is_empty());
    let read_last_line = |shell: &Shell| shell.view(0).console().lines().back().unwrap().text.clone();
    assert!(read_last_line(&shell).contains("x.bat"));
    let line = "cannot open https://a.org/, the handler failed".to_owned();
    shell
        .external_sender
        .send(ExternalFailure { view_serial, line })
        .unwrap();
    assert_ne!(shell.apply_loads(1280, 800), AppliedLoads::Unchanged);
    assert!(read_last_line(&shell).ends_with("the handler failed"));
}

// Catches an address preview that shows during a drag or in a View shorter than its box, that misses a link under the
// pointer or under the focus ring or while a popover of the Shell is open, that takes the link of the focus ring while the
// pointer rests on another link, that covers half of the View or more, that stays over the corner the pointer moves into
// or asks for a frame on every move there, that outlives the link, that shows the target of a link a click would not
// follow, and an invalid or refused target shown as a valid one or with its BiDi override.
#[test]
fn the_address_preview_shows_the_target_of_the_link_under_the_pointer_or_the_focus_ring() {
    let files = GuestFiles::write("preview_links", 1);
    let mut shell = open_link_guest_to(&files, LINK_TARGET, 2, 0, &[]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view_rect = shell.calculate_view_rects()[0];
    let read_preview = |shell: &Shell| {
        let preview = shell.shown_address_preview.as_ref().expect("an address preview");
        (preview.text.clone(), preview.is_right, preview.rect, preview.left_rect)
    };
    move_to_view_element(&mut shell, &mut buffers, HOST_LINK);
    let (text, is_right, rect, _) = read_preview(&shell);
    assert!(text.ends_with("/gallery") && !is_right, "{text}");
    assert_eq!([rect.min_x, rect.max_y], [view_rect.min_x, view_rect.max_y]);
    assert!(rect.width() <= view_rect.width() / 2);
    assert!(!shell.shown_address_preview.as_ref().unwrap().is_refused);
    shell.open_popover = Some(ShellPopover::Menu);
    buffers.draw(&mut shell);
    assert!(read_preview(&shell).0.ends_with("/gallery"));
    shell.close_popover();
    shell.mode = Mode::Dragging(Drag::Divider(DIVIDER_X));
    shell.build_shell_ui(1280);
    assert!(shell.shown_address_preview.is_none());
    shell.mode = Mode::Idle;
    let body_rect = shell.body_rect;
    let pointer_y = i32::from(shell.input.pointer_y);
    shell.body_rect = ClipRect {
        min_y: pointer_y - 5,
        max_y: pointer_y + 5,
        ..body_rect
    };
    shell.build_shell_ui(1280);
    assert!(shell.shown_address_preview.is_none());
    shell.body_rect = body_rect;
    shell.build_shell_ui(1280);
    assert!(shell.shown_address_preview.is_some());

    let background = [view_rect.max_x - 100, view_rect.max_y - 100];
    assert!(record_pointer_at(&mut shell, background));
    buffers.draw(&mut shell);
    assert!(shell.shown_address_preview.is_none());

    assert!(shell.move_keyboard_focus(false) && shell.move_keyboard_focus(false));
    assert_eq!(shell.view(0).input.keyboard_focus, SECOND_LINK);
    buffers.draw(&mut shell);
    let (text, _, _, left_rect) = read_preview(&shell);
    assert!(text.ends_with("/g"), "{text}");
    move_to_view_element(&mut shell, &mut buffers, HOST_LINK);
    assert!(read_preview(&shell).0.ends_with("/gallery"));
    assert!(record_pointer_at(
        &mut shell,
        [left_rect.min_x + 2, left_rect.min_y + 2]
    ));
    buffers.draw(&mut shell);
    let (text, is_right, rect, _) = read_preview(&shell);
    assert!(text.ends_with("/g") && is_right, "{text}");
    assert_eq!(rect.max_x, view_rect.max_x);
    assert!(!record_pointer_at(
        &mut shell,
        [left_rect.min_x + 3, left_rect.min_y + 2]
    ));
    move_to_view_element(&mut shell, &mut buffers, CARD_BUTTON);
    let (text, is_right, _, _) = read_preview(&shell);
    assert!(text.ends_with("/g") && !is_right, "{text}");

    let modal = UiElement {
        id: id("modal"),
        parent_index: 0,
        layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT | LAYER_ALIGN_INSIDE,
        width: 40,
        height: 40,
        role: ROLE_DIALOG,
        a11y_flags: A11Y_MODAL,
        ..UiElement::default()
    };
    // An empty target leaves the texts of the links without width, so that row points at a card link of a fixed size
    let sized_card = UiElement {
        id: id("sized_card"),
        parent_index: 0,
        role: ROLE_LINK,
        ext_index: 1,
        width: 120,
        height: 40,
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    let refusals = [
        (LINK_TARGET, &[modal][..], HOST_LINK, None),
        (
            "",
            &[sized_card][..],
            id("sized_card"),
            Some(TargetError::Empty.to_string()),
        ),
        ("/a\u{202E}b", &[], HOST_LINK, Some("/a\u{FFFD}b".to_owned())),
    ];
    for (target, layers, link_id, expected) in refusals {
        let mut shell = open_link_guest_to(&files, target, target.len(), 0, layers);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        move_to_view_element(&mut shell, &mut buffers, link_id);
        let preview = shell.shown_address_preview.as_ref();
        assert_eq!(preview.map(|preview| &preview.text), expected.as_ref());
        assert!(preview.is_none_or(|preview| preview.is_refused));
    }
}

// Catches a size box without DevTools, a size other than the one the app of the active View reads, a box away from the top
// right of that View, a box whose width follows the digits of the size, and a scale of the display left out of it
#[test]
fn devtools_shows_the_size_the_app_reads_with_the_scale_of_the_display_in_a_box_of_one_width() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    let find_size_box = |shell: &Shell| {
        let solver = &shell.shell_solver;
        let index = (0..solver.elements().len()).find(|&index| solver.element_text(index).contains(" × "))?;
        Some((solver.element_text(index).to_owned(), solver.node_rect(index)))
    };
    buffers.draw(&mut shell);
    assert!(find_size_box(&shell).is_none());
    shell.devtools.visible = true;
    let mut widths = HashSet::new();
    for [window_w, window_h] in [[1280, 800], [700, 500], [1919, 1079]] {
        buffers.draw_at(&mut shell, window_w, window_h);
        let (text, rect) = find_size_box(&shell).expect("a size box with DevTools open");
        let view_rect = shell.calculate_view_rects()[0];
        let [w, h] = calculate_logical_viewport(view_rect, shell.view(0).scale_permille());
        assert_eq!(text, format!("{w} × {h}"));
        assert_eq!([rect.x + rect.w, rect.y], [view_rect.max_x, view_rect.min_y]);
        widths.insert(rect.w);
    }
    assert_eq!(widths.len(), 1, "{widths:?}");
    shell.set_scale(1250);
    buffers.draw(&mut shell);
    let (text, _) = find_size_box(&shell).expect("a size box at 125 %");
    assert!(text.ends_with(" (125% screen scaling)"), "{text}");
}

// Catches a named child of a card link that takes the pointer from the card, so the address preview leaves over the child
// and a press and a release there do not open the target of the card.
#[test]
fn a_named_child_of_a_card_link_shows_its_address_and_opens_its_target() {
    let files = GuestFiles::write("named_card_child", 1);
    let label = UiElement {
        id: CARD_LABEL,
        parent_index: 4,
        text_len: LINK_TARGET.len() as u32,
        ..UiElement::default()
    };
    let mut shell = open_link_guest(&files, 0, &[label]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let rect = (view.solver()).node_rect(find_view_element(view, CARD_LABEL));
    let on_label = [rect.x + rect.w / 2, rect.y + rect.h / 2];
    assert_eq!(view.solver().find_hot_id(on_label[0], on_label[1]), CARD_LINK);
    record_pointer_at(&mut shell, on_label);
    buffers.draw(&mut shell);
    let preview = (shell.shown_address_preview.as_ref()).map(|preview| preview.text.as_str());
    assert!(preview.is_some_and(|text| text.ends_with(LINK_TARGET)), "{preview:?}");
    press_left(&mut shell);
    assert_eq!(shell.view(0).input.pressed_id, CARD_LINK);
    release_left(&mut shell);
    assert_eq!(read_file_route(&shell), LINK_TARGET);
}

// Catches a symbol reply that apply_loads drops or hands to no View, so a served crash never names its function.
#[test]
fn the_symbol_table_of_a_served_crash_reaches_the_banner_through_the_load_channel() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("hang"), &TEST_KEY).unwrap();
    let dir = env::temp_dir().join(format!("nak-shell-symbols-{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("hang.nak"), &packed.image).unwrap();
    fs::write(dir.join("hang.sym"), packed.symbol_table.unwrap()).unwrap();
    let server = LocalServer::start(&dir, &TEST_KEY);

    let remote = RemoteAddress::parse(&server.format_link("/hang", None)).unwrap();
    let mut shell = Shell::open_remote(remote, None);
    let mut buffers = FrameBuffers::new();
    let read_banner = |shell: &Shell| shell.view(0).build_banner().map(|banner| banner.text);
    let give_up = Instant::now() + LOAD_WAIT;
    while !read_banner(&shell).is_some_and(|text| text.contains("(nak_render+0x")) {
        assert!(Instant::now() < give_up, "{:?}", read_banner(&shell));
        shell.apply_loads(1280, 800);
        buffers.draw(&mut shell);
        thread::sleep(LOAD_POLL_WAIT);
    }
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn the_symbol_table_comes_with_the_load_under_on_load_and_with_the_fault_under_on_fault() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("hang"), &TEST_KEY).unwrap();
    let dir = TempDir::create("shell-symbol-fetch");
    let table_path = dir.path.join("hang.sym");
    let table = packed.symbol_table.unwrap();
    fs::write(dir.path.join("hang.nak"), &packed.image).unwrap();
    fs::write(&table_path, &table).unwrap();
    let server = LocalServer::start(&dir.path, &TEST_KEY);

    let open = |fetches_symbols_on_load: bool| {
        let remote = RemoteAddress::parse(&server.format_link("/hang", None)).unwrap();
        let mut shell = Shell::open_remote(remote, None);
        shell.settings.values.fetches_symbols_on_load = fetches_symbols_on_load;
        shell
    };
    let read_banner = |shell: &Shell| shell.view(0).build_banner().unwrap().text;
    let mut buffers = FrameBuffers::new();

    let mut before_fault = open(true);
    let loads = HeldLoads::take_from(&mut before_fault);
    assert!(!loads.apply_next_load(&mut before_fault));
    assert!(loads.apply_next_load(&mut before_fault));
    fs::remove_file(&table_path).unwrap();
    buffers.draw(&mut before_fault);
    let banner = read_banner(&before_fault);
    assert!(banner.contains("(nak_render+0x"), "{banner}");

    fs::write(&table_path, &table).unwrap();
    let mut after_fault = open(true);
    let loads = HeldLoads::take_from(&mut after_fault);
    assert!(!loads.apply_next_load(&mut after_fault));
    buffers.draw(&mut after_fault);
    let banner = read_banner(&after_fault);
    assert!(banner.contains("pc 0x") && !banner.contains("+0x"), "{banner}");
    assert!(loads.apply_next_load(&mut after_fault));
    let banner = read_banner(&after_fault);
    assert!(banner.contains("(nak_render+0x"), "{banner}");

    let mut on_fault = open(false);
    let loads = HeldLoads::take_from(&mut on_fault);
    assert!(!loads.apply_next_load(&mut on_fault));
    assert!(!on_fault.view(0).is_fetching_symbol_table());
    buffers.draw(&mut on_fault);
    assert!(on_fault.view(0).is_fetching_symbol_table());
}

// Catches a press on page text or on a DevTools row that starts no selection, a drag that keeps the arrow cursor,
// a press on one surface that leaves the selection of the other in place, a press on a shell button that clears
// the page selection, a press that closes the address edit and so leaves its drag with a selection counted on the
// old shell elements, and a drag that outlives a change of tab.
#[test]
fn a_drag_selects_page_text_or_a_devtools_row_and_each_press_clears_the_other() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
    let mut primitives = vec![GpuPrimitive::default(); ring_primitives];
    let mut glyph_pages = vec![0u8; GLYPH_PAGE_PAIR_BYTES];
    let mut images = build_image_table();
    let mut staging = vec![0u8; STAGING_BYTES];
    let mut slot = FrameSlot {
        primitives: &mut primitives,
        glyph_pages: &mut glyph_pages,
        images: &mut images,
        staging: &mut staging,
        viewport_width: 1280,
        viewport_height: 800,
        image_extent: [1280, 800],
        frame: 1,
    };
    shell.render_frame(&mut slot);
    let find_text_index = |solver: &LayoutSolver, after: usize| {
        let elements = solver.elements();
        (after..elements.len())
            .find(|&index| elements[index].text_len > 0 && elements[index].id == 0)
            .unwrap()
    };
    let find_text_rect = |solver: &LayoutSolver, after: usize| solver.node_rect(find_text_index(solver, after));
    let page_solver = shell.view(0).solver();
    let page_text = find_text_rect(page_solver, 0);
    let page_words = page_solver.element_text(find_text_index(page_solver, 0)).to_owned();
    let network_tab = DevToolsTab::Network.id();
    let elements = shell.shell_solver.elements();
    let after_tabs = elements.iter().position(|element| element.id == network_tab);
    let devtools_row = find_text_rect(&shell.shell_solver, after_tabs.unwrap());
    let drag_across = |shell: &mut Shell, slot: &mut FrameSlot<'_>, rect: NodeRect| {
        let move_to = |shell: &mut Shell, x: i32| {
            let position = PhysicalPosition::new(f64::from(x), f64::from(rect.y + 4));
            shell.apply_pointer_move(position)
        };
        move_to(shell, rect.x);
        press_left(shell);
        shell.render_frame(slot);
        move_to(shell, rect.x + 1);
        move_to(shell, rect.x + rect.w);
        assert_eq!(shell.render_frame(slot).cursor, CursorIcon::Text);
        assert!(release_left(shell));
    };

    drag_across(&mut shell, &mut slot, page_text);
    let view = shell.view(0);
    let page_selection = view.input.selection.unwrap();
    let selected_page_text = view.solver().collect_selected_text(page_selection);
    assert_eq!(selected_page_text.as_deref(), Some(page_words.as_str()));
    let performance_tab = DevToolsTab::Performance.id();
    let elements = shell.shell_solver.elements();
    let tab_button = elements.iter().position(|element| element.id == performance_tab);
    let tab_button = shell.shell_solver.node_rect(tab_button.unwrap());
    let on_tab_button = PhysicalPosition::new(f64::from(tab_button.x + 4), f64::from(tab_button.y + 4));
    shell.apply_pointer_move(on_tab_button);
    press_left(&mut shell);
    shell.render_frame(&mut slot);
    assert!(!matches!(shell.mode, Mode::Dragging(_)));
    assert!(release_left(&mut shell));
    assert!(shell.view(0).input.selection.is_some());

    shell.apply_shell_action(item_id(ADDRESS_ID_NAME, 0), 1280, 800);
    shell.render_frame(&mut slot);
    drag_across(&mut shell, &mut slot, devtools_row);
    assert!(shell.view(0).input.selection.is_none());
    let shell_selection = shell.shell_selection.unwrap();
    let selected_row_text = shell.shell_solver.collect_selected_text(shell_selection);
    assert_eq!(selected_row_text.as_deref(), Some("engine"));

    let on_row = PhysicalPosition::new(f64::from(devtools_row.x), f64::from(devtools_row.y + 4));
    shell.apply_pointer_move(on_row);
    press_left(&mut shell);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    assert!(!matches!(shell.mode, Mode::Dragging(_)));
    assert!(release_left(&mut shell));
}

// Catches a Ctrl+A that leaves a DevTools selection for Ctrl+C to copy first, a select all that takes the button
// labels or misses the first or the last text of the page, and a Ctrl+A that skips the address in edit and
// selects the page.
#[test]
fn ctrl_a_selects_the_whole_page_without_its_button_labels_and_stays_inside_an_edit() {
    let files = GuestFiles::write("select_all", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    FrameBuffers::new().draw(&mut shell);
    shell.shell_selection = build_whole_selection(shell.shell_solver.elements().len());
    shell.select_all_text();
    assert!(shell.shell_selection.is_none());
    let copied = shell.collect_text_to_copy().unwrap();
    let texts = collect_selectable_texts(shell.view(0).solver());
    assert!(texts.len() > 1);
    let mut rest = copied.as_str();
    let mut between = String::new();
    for text in &texts {
        let at = rest.find(text.as_str());
        let at = at.unwrap_or_else(|| panic!("{text:?} is missing from {rest:?}"));
        between.push_str(&rest[..at]);
        rest = &rest[at + text.len()..];
    }
    between.push_str(rest);
    assert!(between.trim().is_empty(), "{between:?}");

    shell.apply_shell_action(item_id(ADDRESS_ID_NAME, 0), 1280, 800);
    shell.address_edit_mut().unwrap().place_caret(0, false);
    shell.select_all_text();
    assert_eq!(shell.collect_text_to_copy().as_deref(), Some(files.address(0)));

    let mut licenses = open_licenses_panes(0);
    FrameBuffers::new().draw(&mut licenses);
    let solver = licenses.view(0).solver();
    let text = solver.element_text(solver.elements().len() - 1);
    let last_line = text.trim_end().lines().last().unwrap().to_owned();
    licenses.select_all_text();
    let copied = licenses.collect_text_to_copy().unwrap();
    assert!(copied.trim_end().ends_with(&last_line), "{copied}");
}

// Catches a second press that selects no word, a double click on the right half of a period between letters that
// selects the word after it, a triple click whose line takes its line break, a drag after a double click that
// drops the first word or extends by characters, and a press 500 ms after the last that still counts
// as a double click.
#[test]
fn double_and_triple_clicks_select_a_word_and_a_line_and_a_drag_extends_by_words() {
    let mut shell = open_licenses_panes(0);
    FrameBuffers::new().draw(&mut shell);
    let solver = shell.view(0).solver();
    let index = (0..solver.elements().len())
        .find(|&index| solver.element_text(index).starts_with("Copyright"))
        .unwrap();
    let text = solver.element_text(index);
    let rect = solver.node_rect(index);
    let font_size = solver.elements()[index].font_size;
    let x_before = |pattern: &str| {
        let byte = text.find(pattern).unwrap();
        rect.x + measure_text_width(&mut HostFonts::new().metrics, &text[..byte], font_size)
    };
    let on_period = x_before("com/") - 1;
    let on_project = x_before("roject") + 1;
    let on_inter = x_before("nter") + 1;
    let first_line = text.lines().next().unwrap().to_owned();
    let y = rect.y + 4;
    let start = Instant::now();
    let press_at = |shell: &mut Shell, x: i32, ms: u64| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        let now = start + Duration::from_millis(ms);
        shell.apply_mouse_button(MouseButton::Left, true, now, 1280, 800);
        shell.collect_text_to_copy()
    };

    press_at(&mut shell, on_period, 0);
    release_left(&mut shell);
    assert_eq!(press_at(&mut shell, on_period, 100).as_deref(), Some("."));
    release_left(&mut shell);
    assert_eq!(press_at(&mut shell, on_period, 200), Some(first_line));
    release_left(&mut shell);
    assert_eq!(press_at(&mut shell, on_period, 700), None);
    release_left(&mut shell);

    press_at(&mut shell, on_project, 800);
    release_left(&mut shell);
    let word = press_at(&mut shell, on_project, 900);
    assert_eq!(word.as_deref(), Some("Project"));
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(on_inter), f64::from(y)));
    let words = shell.collect_text_to_copy();
    assert_eq!(words.as_deref(), Some("Inter Project"));
}

// Catches an address that takes no word on a double click or misses its whole text on a triple click, a double
// click on the right half of the last letter of a word that selects the colon after it, a drag after a double
// click that drops the first word or extends by characters, and a Shift press after a double click
// that extends by characters.
#[test]
fn the_address_selects_by_word_and_line_and_a_drag_or_a_shift_press_extends_by_words() {
    let mut shell = open_licenses_panes(0);
    let address = item_id(ADDRESS_ID_NAME, 0);
    shell.apply_shell_action(address, 1280, 800);
    FrameBuffers::new().draw(&mut shell);
    let solver = &shell.shell_solver;
    let elements = solver.elements();
    let index = elements.iter().position(|element| element.id == address);
    let element = elements[index.unwrap()];
    let text = solver.element_text(index.unwrap());
    let rect = solver.node_rect(index.unwrap());
    let x_before = |pattern: &str| {
        let before = &text[..text.find(pattern).unwrap()];
        let width = measure_text_width(&mut HostFonts::new().metrics, before, element.font_size);
        rect.x + i32::from(element.padding[3]) + width
    };
    let on_about = x_before(":") - 1;
    let in_about = x_before("bout") + 1;
    let on_licenses = x_before("censes") + 1;
    let y = rect.y + rect.h / 2;
    let start = Instant::now();
    let press_at = |shell: &mut Shell, x: i32, ms: u64| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        let now = start + Duration::from_millis(ms);
        shell.apply_mouse_button(MouseButton::Left, true, now, 1280, 800);
        let edit = shell.address_edit().unwrap();
        edit.selected_text().map(str::to_owned)
    };

    for (ms, selected) in [(0, None), (100, Some("licenses")), (200, Some("about:licenses"))] {
        assert_eq!(press_at(&mut shell, on_licenses, ms).as_deref(), selected);
        release_left(&mut shell);
    }
    press_at(&mut shell, on_about, 800);
    release_left(&mut shell);
    assert_eq!(press_at(&mut shell, on_about, 900).as_deref(), Some("about"));
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(on_licenses), f64::from(y)));
    let edit = shell.address_edit().unwrap();
    assert_eq!(edit.selected_text(), Some("about:licenses"));
    release_left(&mut shell);
    shell.record_modifiers(ModifiersState::SHIFT);
    assert_eq!(press_at(&mut shell, in_about, 1600).as_deref(), Some("about"));
}

// Catches a press in the belt that scrolls before the pointer moves, and an edge scroll that fails to start, runs
// on past the end, or stops one frame early and leaves the last lines out of the selection.
#[test]
fn a_text_drag_into_the_bottom_belt_scrolls_to_the_end_and_selects_the_last_line() {
    let mut shell = open_licenses_panes(0);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let pane = shell.calculate_view_rects()[0];
    let solver = shell.view(0).solver();
    let index = (0..solver.elements().len())
        .find(|&index| solver.element_text(index).starts_with("Copyright"))
        .unwrap();
    let rect = solver.node_rect(index);
    let last_text = (0..solver.elements().len())
        .rev()
        .map(|index| solver.element_text(index).trim_end())
        .find(|text| !text.is_empty())
        .unwrap();
    let last_line = last_text.lines().last().unwrap().to_owned();
    let move_to = |shell: &mut Shell, y: i32| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(rect.x + 10), f64::from(y)));
    };
    let mut at = Instant::now();

    move_to(&mut shell, pane.max_y - 10);
    press_left(&mut shell);
    for _ in 0..2 {
        at += MAX_AUTOSCROLL_STEP;
        shell.advance_autoscroll(at);
    }
    assert!(!shell.has_redraw_request());
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    release_left(&mut shell);

    move_to(&mut shell, rect.y + 4);
    press_left(&mut shell);
    move_to(&mut shell, pane.max_y + 4000);
    let mut steps = 0;
    while shell.has_redraw_request() {
        assert!(steps < 100, "the edge scroll never stops");
        steps += 1;
        at += MAX_AUTOSCROLL_STEP;
        shell.advance_autoscroll(at);
        buffers.draw(&mut shell);
    }
    let view = shell.view(0);
    assert_eq!(view.read_root_scroll(), view.calculate_root_max_scroll());
    let copied = shell.collect_text_to_copy().unwrap();
    assert!(copied.trim_end().ends_with(&last_line), "{copied}");
}

// Catches a middle press that starts no autoscroll on a scrollable pane, a release inside the dead zone that ends
// it, a pointer past the dead zone that scrolls nothing or keeps the cursor of the dead zone, a left press that
// ends it and still clicks the page or starts a selection, and a pointer that left the window during a sticky
// autoscroll and still hovers the page once it ends.
#[test]
fn a_middle_press_scrolls_its_pane_past_the_dead_zone_until_the_next_press() {
    let mut shell = open_licenses_panes(0);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let press_middle = |shell: &mut Shell, is_pressed| {
        shell.apply_mouse_button(MouseButton::Middle, is_pressed, Instant::now(), 1280, 800)
    };
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    assert!(press_middle(&mut shell, true));
    assert!(!press_middle(&mut shell, false));
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 500.0));
    let mut at = Instant::now();
    for _ in 0..3 {
        at += MAX_AUTOSCROLL_STEP;
        shell.advance_autoscroll(at);
        assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::SResize);
    }
    let scroll_y = shell.view(0).read_root_scroll();
    assert!(scroll_y > 0);

    press_left(&mut shell);
    at += MAX_AUTOSCROLL_STEP;
    shell.advance_autoscroll(at);
    assert_eq!(shell.view(0).read_root_scroll(), scroll_y);
    assert!(shell.view(0).input.pending_click.is_none());
    assert!(shell.view(0).input.selection.is_none());

    assert!(press_middle(&mut shell, true));
    shell.record_pointer_left();
    shell.apply_focus_loss();
    buffers.draw(&mut shell);
    assert_eq!([shell.input.pointer_x, shell.input.pointer_y], [NO_POINTER; 2]);
}

// Catches a glide that loses or adds pixels against the same notches with no glide, one that jumps a whole notch
// in its first frame, and one that never comes to rest, at three refresh rates.
#[test]
fn wheel_notches_glide_to_the_pixel_the_same_notches_reach_at_once_and_stop() {
    let notches = [(0, -1.0), (20, -1.0), (40, -1.0), (120, 1.0)];
    for hz in GLIDE_REFRESH_RATES {
        let frame = Duration::from_secs(1) / hz;
        let mut buffers = FrameBuffers::new();
        let [mut gliding, mut stepped] = [0, 1].map(|_| open_licenses_under_pointer(&mut buffers));
        gliding.settings.values.scroll = SMOOTH_SCROLL;
        let notch_px = gliding.calculate_wheel_px(0, gliding.view(0).find_root_bar(VERTICAL).unwrap(), 1.0) as i32;
        let start = Instant::now();
        let notch_at = |ms: u64| start + Duration::from_millis(ms);
        for (ms, lines) in notches {
            stepped.scroll(MouseScrollDelta::LineDelta(0.0, lines), notch_at(ms));
        }
        let mut at = start;
        let mut sent = 0;
        let mut frames = 0;
        while sent < notches.len() || gliding.has_active_glide() {
            while let Some(&(ms, lines)) = notches.get(sent).filter(|&&(ms, _)| notch_at(ms) <= at) {
                gliding.scroll(MouseScrollDelta::LineDelta(0.0, lines), notch_at(ms));
                sent += 1;
            }
            step_glide_frame(&mut gliding, &mut buffers, &mut at, frame);
            frames += 1;
            assert!(frames < 1000, "the glide never stops at {hz} Hz");
            if frames == 1 {
                assert!(gliding.view(0).read_root_scroll() < notch_px, "{hz} Hz");
            }
        }
        assert_eq!(
            gliding.view(0).read_root_scroll(),
            stepped.view(0).read_root_scroll(),
            "{hz} Hz"
        );
    }
}

// Catches a glide that keeps pushing into the end of the page once it lands there, so a notch back from the end
// moves less than a notch or nothing, at any distance from the end and any refresh rate, and a notch past the end
// that piles up behind it.
#[test]
fn a_notch_back_from_the_end_glides_one_whole_notch_from_any_distance() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_under_pointer(&mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let max_scroll_y = shell.view(0).calculate_root_max_scroll();
    let notch_px = shell.calculate_wheel_px(0, shell.view(0).find_root_bar(VERTICAL).unwrap(), 1.0) as i32;
    let read_scroll_y = |shell: &Shell| shell.view(0).read_root_scroll();
    let notch = |shell: &mut Shell, lines, at| shell.scroll(MouseScrollDelta::LineDelta(0.0, lines), at);
    for hz in GLIDE_REFRESH_RATES {
        let frame = Duration::from_secs(1) / hz;
        for offset in 1..=notch_px {
            shell.view_mut(0).scroll_root_to(max_scroll_y - offset);
            let mut at = Instant::now();
            let mut frames = 0;
            let mut step = |shell: &mut Shell, at: &mut Instant| {
                assert!(frames < 200, "the glide never stops at {hz} Hz");
                frames += 1;
                *at += frame;
                shell.advance_scroll_glides(*at);
            };
            assert!(notch(&mut shell, -1.0, at));
            assert!(!notch(&mut shell, -1.0, at));
            while read_scroll_y(&shell) < max_scroll_y {
                step(&mut shell, &mut at);
            }
            assert!(notch(&mut shell, 1.0, at));
            while shell.has_active_glide() {
                step(&mut shell, &mut at);
            }
            assert_eq!(
                read_scroll_y(&shell),
                max_scroll_y - notch_px,
                "{hz} Hz, {offset} px from the end"
            );
        }
    }
}

// Catches touchpad packets under a pixel that are each cut to nothing, a whole packet of a touchpad swipe that
// waits for a glide, and a wheel notch past the swipe that moves at once.
#[test]
fn a_whole_line_delta_inside_the_swipe_window_scrolls_at_once_and_one_past_it_glides() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_under_pointer(&mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let notch_px = shell.calculate_wheel_px(0, shell.view(0).find_root_bar(VERTICAL).unwrap(), 1.0) as i32;
    let read_scroll_y = |shell: &Shell| shell.view(0).read_root_scroll();
    let at = Instant::now();
    let packet_lines = 0.55 / notch_px as f32;
    for _ in 0..10 {
        shell.scroll(MouseScrollDelta::LineDelta(0.0, -packet_lines), at);
    }
    assert_eq!(read_scroll_y(&shell), 5);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -0.5), at));
    let after_swipe = read_scroll_y(&shell);
    assert!(after_swipe > 0);
    let inside_swipe = at + SWIPE_WINDOW / 2;
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), inside_swipe));
    assert_eq!(read_scroll_y(&shell), after_swipe + notch_px);
    assert!(!shell.has_active_glide());
    let past_swipe = at + SWIPE_WINDOW * 2;
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), past_swipe));
    assert_eq!(read_scroll_y(&shell), after_swipe + notch_px);
    assert!(shell.has_active_glide());
}

// Catches a notch over a focused text area that glides the page, and a glide of the area that keeps pulling its
// lines once a typed character moves the caret.
#[test]
fn a_notch_glides_a_focused_text_area_until_a_typed_character_moves_the_caret() {
    let files = GuestFiles::write("text_area_glide", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, NOTES);
    shell.apply_ime(&Ime::Commit("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl".to_owned()));
    buffers.draw(&mut shell);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let read_scroll_y = |shell: &Shell| read_field_edit(shell).to_focused_field(NOTES).scroll_y;
    let max_scroll_y = shell.view(0).solver().field_max_scroll()[1];
    assert!(max_scroll_y > 0);
    assert_eq!(read_scroll_y(&shell), max_scroll_y);

    let mut at = Instant::now();
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), at));
    step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
    step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
    assert!(read_scroll_y(&shell) < max_scroll_y);
    assert!(shell.has_active_glide());
    assert_eq!(shell.view(0).read_root_scroll(), 0);

    shell.apply_ime(&Ime::Commit("x".to_owned()));
    assert!(!shell.has_active_glide());
    step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
    let max_scroll_y = shell.view(0).solver().field_max_scroll()[1];
    assert_eq!(read_scroll_y(&shell), max_scroll_y);
}

// Catches a Shift press on the track that jumps or steps more than a page, a repeat that starts before its
// delay, runs past the pointer or never stops, and a release that leaves the repeat running.
#[test]
fn a_shift_press_below_the_thumb_steps_by_pages_until_the_thumb_covers_the_pointer() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_under_pointer(&mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let rect = shell.calculate_view_rects()[0];
    let pointer_y = rect.max_y - 40;
    let band_x = f64::from(rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2));
    shell.apply_pointer_move(PhysicalPosition::new(band_x, f64::from(pointer_y)));
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let page_px = view.calculate_root_page_step();
    assert!(view.calculate_root_max_scroll() > page_px);
    let read_destination = |shell: &Shell| shell.view(0).calculate_root_destination();

    shell.record_modifiers(ModifiersState::SHIFT);
    let pressed_at = Instant::now();
    shell.apply_mouse_button(MouseButton::Left, true, pressed_at, 1280, 800);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert_eq!(read_destination(&shell), page_px);
    assert_eq!(shell.find_next_deadline(), Some(pressed_at + TRACK_REPEAT_DELAY));

    let mut at = pressed_at;
    let mut first_repeat_at = None;
    let mut frames = 0;
    while shell.find_next_deadline().is_some() || shell.has_active_glide() {
        assert!(frames < 200, "the track repeat never stops");
        frames += 1;
        at += GLIDE_FRAME;
        if shell.advance_deadlines(at) && first_repeat_at.is_none() {
            first_repeat_at = Some(at);
            assert!(read_destination(&shell) > page_px);
        }
        shell.advance_scroll_glides(at);
        buffers.draw(&mut shell);
    }
    assert!(first_repeat_at.is_some_and(|repeat_at| repeat_at >= pressed_at + TRACK_REPEAT_DELAY));
    let thumb = read_scroll_thumb(&shell, 0);
    let pointer_in_pane = pointer_y - rect.min_y;
    assert!((thumb.offset..thumb.offset + thumb.length).contains(&pointer_in_pane));
    assert!(release_left(&mut shell));
    assert_eq!(shell.find_next_deadline(), None);
}

#[test]
fn with_track_pages_a_plain_press_steps_a_page_and_a_shift_press_jumps() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_under_pointer(&mut buffers);
    shell.settings.values.scroll.track_pages = true;
    let rect = shell.calculate_view_rects()[0];
    let pointer_y = rect.max_y - 40;
    let pointer_in_pane = pointer_y - rect.min_y;
    let band_x = f64::from(rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2));
    shell.apply_pointer_move(PhysicalPosition::new(band_x, f64::from(pointer_y)));
    buffers.draw(&mut shell);
    let page_px = shell.view(0).calculate_root_page_step();

    press_left(&mut shell);
    assert!(matches!(shell.mode, Mode::Dragging(Drag::ScrollbarTrack { .. })));
    assert_eq!(shell.view(0).read_root_scroll(), page_px);
    release_left(&mut shell);
    buffers.draw(&mut shell);
    let thumb = read_scroll_thumb(&shell, 0);
    assert!(pointer_in_pane >= thumb.offset + thumb.length);

    shell.record_modifiers(ModifiersState::SHIFT);
    press_left(&mut shell);
    assert!(matches!(shell.mode, Mode::Dragging(Drag::Scrollbar { .. })));
    assert!(shell.view(0).read_root_scroll() > page_px);
}

#[test]
fn a_settings_button_writes_the_file_and_rebuilds_the_pages_of_every_tab() {
    let dir = TempDir::create("shell-settings-click");
    let mut shell = Shell::new(View::from_page(HostPage::Shortcuts));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(OPEN_SETTINGS, 1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let scroll_by_page = find_settings_button(shell.view(0), &shell.settings, SettingsAction::ScrollByPage);

    press_view_element(&mut shell, scroll_by_page.unwrap());
    let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
    assert_eq!(written, "scrollbar_track=page\n");
    assert!(shell.settings.values.scroll.track_pages);
    let settings_page = shell.view(0);
    assert!(find_settings_button(settings_page, &shell.settings, SettingsAction::ScrollByPage,).is_none());
    assert!(find_settings_button(settings_page, &shell.settings, SettingsAction::JumpToClickedSpot,).is_some());
    let first = shell.tabs[0].views[0].solver();
    assert!((0..first.elements().len()).any(|index| first.element_text(index) == "Jump to clicked spot"));
}

#[test]
fn a_focus_reads_a_changed_settings_file_and_new_crash_reports_while_the_page_is_open() {
    let dir = TempDir::create("shell-settings-refresh");
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    assert!(!shell.refresh_settings());
    fs::write(dir.path.join("settings.cfg"), "wheel_lines=7\n").unwrap();
    assert!(shell.refresh_settings());
    assert!(matches!(shell.settings.values.scroll.wheel_step, WheelStep::Lines(7)));
    let crashes = dir.path.join("crashes");
    fs::create_dir(&crashes).unwrap();
    fs::write(crashes.join("nak-crash-5-1.txt"), "").unwrap();
    assert!(!shell.refresh_settings());
    assert!(shell.settings.crashes.is_none());

    shell.apply_shell_action(OPEN_SETTINGS, 1280, 800);
    assert_eq!(shell.settings.crashes.as_ref().unwrap().count, 1);
    fs::write(crashes.join("nak-crash-9-1.txt"), "").unwrap();
    assert!(shell.refresh_settings());
    let reports = shell.settings.crashes.as_ref().unwrap();
    assert_eq!(reports.latest, crashes.join("nak-crash-9-1.txt"));
    assert!(!shell.refresh_settings());
}

#[test]
fn a_settings_message_puts_a_warning_dot_on_the_menu_button_and_on_the_settings_item() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let mut buffers = FrameBuffers::new();
    shell.apply_shell_action(MENU, 1280, 800);
    let find_dots = |shell: &Shell| -> Vec<NodeRect> {
        let solver = &shell.shell_solver;
        (0..solver.elements().len())
            .filter(|&index| solver.elements()[index].bg_color == shell.shell_solver.theme().palette.warning)
            .map(|index| solver.node_rect(index))
            .collect()
    };
    buffers.draw(&mut shell);
    assert!(find_dots(&shell).is_empty());

    shell.settings.apply_action(SettingsAction::ScrollByPage);
    assert!(shell.settings.banner().is_some());
    buffers.draw(&mut shell);
    let dots = find_dots(&shell);
    assert_eq!(dots.len(), 2);
    let holders = [MENU, OPEN_SETTINGS].map(|id| find_shell_rect(&shell, id).unwrap());
    for holder in holders {
        let holds = |dot: &NodeRect| {
            holder.x <= dot.x
                && dot.x + dot.w <= holder.x + holder.w
                && holder.y <= dot.y
                && dot.y + dot.h <= holder.y + holder.h
        };
        assert_eq!(dots.iter().filter(|dot| holds(dot)).count(), 1);
    }
}

#[test]
fn each_close_last_view_choice_shows_home_first_or_closes_the_tab_and_the_last_tab_exits() {
    let close_until_exit = |close_last_view: CloseLastView, tab_count: usize| -> Vec<String> {
        let mut shell = Shell::new(View::from_page(HostPage::Licenses));
        shell.settings.values.close_last_view = close_last_view;
        for _ in 1..tab_count {
            shell.apply_shell_action(OPEN_LICENSES, 1280, 800);
        }
        let mut steps = Vec::new();
        while !shell.exit_requested && steps.len() < 5 {
            let close = item_id(VIEW_CLOSE_ID_NAME, shell.tab().active_view as u32);
            shell.apply_shell_action(close, 1280, 800);
            let address = shell.active_view().format_address();
            steps.push(if shell.exit_requested {
                "exit".to_owned()
            } else {
                format!("{} {address}", shell.tabs.len())
            });
        }
        steps
    };
    let on_last_tab = CloseLastView::HomeOnLastTab;
    let on_every_tab = CloseLastView::HomeOnEveryTab;
    let home = "1 about:home";
    let licenses = "1 about:licenses";
    assert_eq!(close_until_exit(on_last_tab, 1), [home, "exit"]);
    assert_eq!(close_until_exit(on_last_tab, 2), [licenses, home, "exit"]);
    assert_eq!(close_until_exit(on_every_tab, 1), [home, "exit"]);
    let every_tab_steps = ["2 about:home", licenses, home, "exit"];
    assert_eq!(close_until_exit(on_every_tab, 2), every_tab_steps);
    let close = CloseLastView::Close;
    assert_eq!(close_until_exit(close, 1), ["exit"]);
    assert_eq!(close_until_exit(close, 2), [licenses, "exit"]);

    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    shell.settings.values.close_last_view = close;
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.apply_shell_action(item_id(VIEW_CLOSE_ID_NAME, 1), 1280, 800);
    assert_eq!(collect_addresses(&shell), ["about:licenses"]);
    assert!(!shell.exit_requested);
}

#[test]
fn an_always_visible_address_bar_moves_every_view_below_it_and_reveals_nothing() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.settings.values.always_shows_address_bar = true;
    frame.draw(&mut shell);
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
    let view_top = shell.view(0).solver().node_rect(0).y;
    assert_eq!(view_top, pane.min_y + i32::from(BAR_HEIGHT));
    let address = find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).unwrap();
    assert!(address.y >= pane.min_y && address.y < pane.min_y + i32::from(BAR_HEIGHT));

    shell.apply_pointer_move(PhysicalPosition::new(300.0, 10.0));
    assert_eq!(shell.revealed_view, None);
    shell.settings.values.always_shows_address_bar = false;
    shell.apply_pointer_move(PhysicalPosition::new(300.0, 12.0));
    assert_eq!(shell.revealed_view, Some(0));
}

#[test]
fn a_click_on_always_visible_moves_the_settings_view_below_its_bar_in_the_same_press() {
    let dir = TempDir::create("shell-settings-address-bar");
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
    assert_eq!(shell.calculate_view_rects()[0].min_y, pane.min_y);
    let settings_page = shell.view(0);
    let always = find_settings_button(settings_page, &shell.settings, SettingsAction::AlwaysShowAddressBar).unwrap();
    let rect = (settings_page.solver()).node_rect(find_view_element(settings_page, always));
    shell
        .view_mut(0)
        .scroll_root_by(pane.min_y + i32::from(pane.height()) / 2 - rect.y);
    buffers.draw(&mut shell);

    press_view_element(&mut shell, always);
    let below_bar = pane.min_y + i32::from(BAR_HEIGHT);
    assert_eq!(shell.calculate_view_rects()[0].min_y, below_bar);
    let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
    assert_eq!(written, "address_bar=always\n");
}

#[test]
fn a_settings_file_that_turns_on_the_address_bar_takes_the_pointer_off_the_view() {
    let dir = TempDir::create("shell-settings-bar-pointer");
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
    let pointer_y = pane.min_y + i32::from(REVEAL_ZONE_PX) + 4;
    shell.apply_pointer_move(PhysicalPosition::new(300.0, f64::from(pointer_y)));
    buffers.draw(&mut shell);
    assert_eq!(shell.pointer_view, Some(0));

    fs::write(dir.path.join("settings.cfg"), "address_bar=always\n").unwrap();
    assert!(shell.refresh_settings());
    buffers.draw(&mut shell);
    assert_eq!(shell.pointer_view, None);
}

// Catches a page key that a focused field loses to the page, and a PageDown, Space or End that leaves the active
// pane where it was.
#[test]
fn page_keys_move_the_active_pane_and_leave_a_focused_field_alone() {
    let files = GuestFiles::write("scroll_keys", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, NOTES);
    let at = Instant::now();
    for key in [PageDown, Space, End] {
        assert!(!shell.apply_scroll_key(&Key::Named(key), at));
    }
    assert!(!shell.has_active_glide());
    assert_eq!(shell.view(0).read_root_scroll(), 0);

    let mut shell = open_licenses_under_pointer(&mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let view = shell.view(0);
    let [page_px, max_scroll_y] = [view.calculate_root_page_step(), view.calculate_root_max_scroll()];
    let mut at = Instant::now();
    let mut press = |shell: &mut Shell, key| {
        assert!(shell.apply_scroll_key(&Key::Named(key), at));
        glide_to_rest(shell, &mut buffers, &mut at);
        shell.view(0).read_root_scroll()
    };
    assert_eq!(press(&mut shell, PageDown), page_px);
    assert_eq!(press(&mut shell, Space), (2 * page_px).min(max_scroll_y));
    assert_eq!(press(&mut shell, Home), 0);
    assert_eq!(press(&mut shell, End), max_scroll_y);
}

// Catches a tab switch that leaves a glide halfway, so the page moves by itself when its tab comes back.
#[test]
fn a_tab_switch_in_the_middle_of_a_glide_brings_the_page_to_its_destination() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_under_pointer(&mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let notch_px = shell.calculate_wheel_px(0, shell.view(0).find_root_bar(VERTICAL).unwrap(), 1.0) as i32;
    let mut at = Instant::now();
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at));
    step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
    step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
    assert!((1..notch_px).contains(&shell.view(0).read_root_scroll()));
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.apply_shell_action(item_id(TAB_ID_NAME, shell.tabs[0].serial), 1280, 800);
    assert!(!shell.has_active_glide());
    assert_eq!(shell.view(0).read_root_scroll(), notch_px);
}

// Catches a drop inside the body that opens a new tab where the pane under the pointer shows the home page.
#[test]
fn a_file_dropped_on_a_home_pane_loads_into_it() {
    let files = GuestFiles::write("home_pane", 1);
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    drop_files(&mut shell, 640.0, 400.0, &files.paths);
    assert_eq!(shell.tabs.len(), 1);
    assert_eq!(collect_addresses(&shell), [files.address(0)]);
}

// Catches a drop on a pane that holds a guest which opens a second tab or a second pane and keeps the old guest.
#[test]
fn a_file_dropped_on_a_guest_replaces_it() {
    let files = GuestFiles::write("guest_pane", 2);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    drop_files(&mut shell, 640.0, 400.0, &files.paths[1..]);
    assert_eq!(shell.tabs.len(), 1);
    assert_eq!(collect_addresses(&shell), [files.address(1)]);
}

// Catches a further file of a drop that replaces the guest the first one loaded, and a drop that opens a home pane no file fills.
#[test]
fn three_files_dropped_on_a_single_guest_open_one_view_each() {
    let files = GuestFiles::write("single_guest", 4);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    drop_files(&mut shell, 640.0, 400.0, &files.paths[1..3]);
    assert_eq!(collect_addresses(&shell), [files.address(1), files.address(2)]);
    shell.open_dropped_file(&files.paths[3], 1280, 800);
    assert_eq!(
        collect_addresses(&shell),
        [files.address(1), files.address(2), files.address(3),]
    );
    assert_eq!(shell.tab().active_view, 0);
}

// Catches a drop that goes into the active pane or the first home pane where the pointer is over the other pane.
#[test]
fn one_file_dropped_on_a_columns_pane_goes_into_the_pane_under_the_pointer() {
    let files = GuestFiles::write("columns_one", 2);
    for (pointer_x, expected, active_view) in [
        (300.0, [files.address(1), HostPage::Home.address()], 0),
        (900.0, [files.address(0), files.address(1)], 1),
    ] {
        let mut shell = open_guest_beside_home(&files);
        drop_files(&mut shell, pointer_x, 400.0, &files.paths[1..]);
        assert_eq!(collect_addresses(&shell), expected);
        assert_eq!(shell.tab().active_view, active_view);
    }
}

// Catches a second file that adds a View while a home pane is still free, and a third that replaces a guest.
#[test]
fn three_files_dropped_on_the_guest_of_columns_fill_the_home_pane_before_a_view_is_added() {
    let files = GuestFiles::write("columns_guest", 4);
    let mut shell = open_guest_beside_home(&files);
    drop_files(&mut shell, 300.0, 400.0, &files.paths[1..]);
    assert_eq!(
        collect_addresses(&shell),
        [files.address(1), files.address(2), files.address(3),]
    );
}

// Catches a further file of a drop that replaces the guest beside the pane the drop landed on.
#[test]
fn three_files_dropped_on_the_home_pane_of_columns_keep_the_guest() {
    let files = GuestFiles::write("columns_home", 4);
    let mut shell = open_guest_beside_home(&files);
    drop_files(&mut shell, 900.0, 400.0, &files.paths[1..]);
    assert_eq!(
        collect_addresses(&shell),
        [files.address(0), files.address(1), files.address(2), files.address(3),]
    );
    assert_eq!(shell.tab().active_view, 1);
}

// Catches a file past four full panes that replaces a guest, opens a tab or shows an error banner.
#[test]
fn a_fourth_file_past_four_full_panes_is_ignored() {
    let files = GuestFiles::write("overflow", 5);
    let mut shell = open_guest_beside_home(&files);
    drop_files(&mut shell, 900.0, 400.0, &files.paths[1..]);
    assert_eq!(shell.tabs.len(), 1);
    assert!(shell.tab().open_error.is_none());
    assert_eq!(
        collect_addresses(&shell),
        [files.address(0), files.address(1), files.address(2), files.address(3),]
    );
}

// Catches a drop on the tab row that loads into a pane of the active tab where every file should open a tab.
#[test]
fn files_dropped_on_the_tab_row_open_one_tab_each() {
    let files = GuestFiles::write("tab_row", 3);
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    drop_files(&mut shell, 300.0, 10.0, &files.paths);
    let addresses: Vec<String> = shell
        .tabs
        .iter()
        .map(|tab| tab.active_view().format_address().into_owned())
        .collect();
    assert_eq!(
        addresses,
        [
            HostPage::Home.address(),
            files.address(0),
            files.address(1),
            files.address(2),
        ]
    );
    assert_eq!(shell.active, 3);
}

// Catches a new View that leaves its pane with no address field on screen, an edit that stays on the first pane,
// and an Enter that loads into a pane other than the one the address was typed in.
#[test]
fn a_new_view_opens_with_its_address_in_edit_and_enter_loads_into_it() {
    let files = GuestFiles::write("split_address", 2);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    frame.draw(&mut shell);
    assert_eq!(shell.tab().active_view, 1);
    assert!(shell.address_edit().is_some());
    assert!(find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 1)).is_some());
    assert!(find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).is_none());

    shell.address_edit_mut().unwrap().insert(files.address(1));
    shell.open_address(1280, 800);
    assert_eq!(collect_addresses(&shell), [files.address(0), files.address(1)]);
    assert!(shell.address_edit().is_none());
}

// Catches a move into the zone that opens no bar or draws no frame, and a revealed bar that closes while the
// pointer is still inside it or stays once the pointer leaves it.
#[test]
fn the_top_of_a_loaded_view_reveals_its_bar_on_entering_the_zone() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    frame.draw(&mut shell);
    let top = f64::from(shell.body_rect.min_y);
    let address = item_id(ADDRESS_ID_NAME, 0);

    shell.apply_pointer_move(PhysicalPosition::new(300.0, top + 30.0));
    assert_eq!(shell.revealed_view, None);
    assert!(shell.apply_pointer_move(PhysicalPosition::new(300.0, top + 10.0)));
    assert_eq!(shell.revealed_view, Some(0));
    frame.draw(&mut shell);
    assert!(find_shell_rect(&shell, address).is_some());

    shell.apply_pointer_move(PhysicalPosition::new(300.0, top + 31.0));
    frame.draw(&mut shell);
    assert!(find_shell_rect(&shell, address).is_some());
    assert!(shell.apply_pointer_move(PhysicalPosition::new(300.0, top + 40.0)));
    frame.draw(&mut shell);
    assert!(find_shell_rect(&shell, address).is_none());
}

// Catches a press on the address of another pane that edits the active pane, carries the text typed there into it,
// leaves the active pane where it was, or drops the text typed in the pane it leaves.
#[test]
fn a_press_on_the_address_of_another_pane_makes_it_active_and_edits_its_address() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.address_edit_mut().unwrap().insert("typed");
    frame.draw(&mut shell);
    let rect = find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).unwrap();
    let on_address = PhysicalPosition::new(f64::from(rect.x + 20), f64::from(rect.y + 4));
    shell.apply_pointer_move(on_address);
    press_left(&mut shell);
    frame.draw(&mut shell);
    assert_eq!(shell.tab().active_view, 0);
    let edit = shell.address_edit().unwrap();
    assert_eq!(edit.text(), HostPage::Home.address());
    let draft = shell.view(1).address_draft.as_ref().map(TextEdit::text);
    assert_eq!(draft, Some("typed"));
}

// Catches a press in the page that drops the text typed in the bar or leaves the focus in the bar, a bar that shows the
// address over the kept text, a focus that comes back without the undo of the typing, an Esc that keeps the typed text,
// and a reload that keeps it.
#[test]
fn a_press_outside_the_bar_keeps_the_typed_text_until_esc_or_a_reload() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    let address = item_id(ADDRESS_ID_NAME, 0);
    let home = HostPage::Home.address();
    let read_bar = |shell: &Shell| {
        let index = find_shell_index(shell, address).unwrap();
        shell.shell_solver.element_text(index).to_owned()
    };
    let press_page = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        let margin = find_view_margin(shell);
        click_at(shell, buffers, margin.x as i32, margin.y as i32);
        buffers.draw(shell);
    };

    shell.apply_shell_action(address, 1280, 800);
    shell.apply_ime(&Ime::Commit("./missing".to_owned()));
    shell.open_address(1280, 800);
    assert!(shell.tab().open_error.is_some());
    press_page(&mut shell, &mut buffers);
    assert!(shell.address_edit().is_none());
    assert_eq!(read_bar(&shell), "./missing");
    assert_eq!(shell.view(0).format_address(), home);

    shell.apply_shell_action(address, 1280, 800);
    assert_eq!(shell.address_edit().map(TextEdit::text), Some("./missing"));
    assert!(shell.edit_focused_text(TextEdit::undo));
    assert_eq!(shell.address_edit().map(TextEdit::text), Some(home));
    assert!(shell.edit_focused_text(TextEdit::redo));
    assert!(shell.apply_escape());
    buffers.draw(&mut shell);
    assert!(shell.address_edit().is_none() && shell.view(0).address_draft.is_none());
    assert_eq!(read_bar(&shell), home);

    shell.apply_shell_action(address, 1280, 800);
    shell.apply_ime(&Ime::Commit("typed".to_owned()));
    press_page(&mut shell, &mut buffers);
    assert_eq!(read_bar(&shell), "typed");
    let reload = find_shell_rect(&shell, item_id(BAR_RELOAD_ID_NAME, 0)).unwrap();
    click_at(
        &mut shell,
        &mut buffers,
        reload.x + reload.w / 2,
        reload.y + reload.h / 2,
    );
    buffers.draw(&mut shell);
    assert_eq!(read_bar(&shell), home);
}

// Catches a press that waits for the next frame to decide what it hit, so a move before that frame collapses
// the selection started in the address field or fires the shell button the pointer reached.
#[test]
fn a_press_acts_where_it_lands_when_the_pointer_moves_before_the_next_frame() {
    let mut buffers = FrameBuffers::new();
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(item_id(ADDRESS_ID_NAME, 0), 1280, 800);
    let edit = shell.address_edit_mut().unwrap();
    edit.insert("nak://example.test/an/address/long/enough/to/drag/across");
    buffers.draw(&mut shell);
    let field = find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).unwrap();
    let field_y = f64::from(field.y + field.h / 2);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(field.x + 40), field_y));
    press_left(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(field.x + 120), field_y));
    buffers.draw(&mut shell);
    release_left(&mut shell);
    let edit = shell.address_edit().unwrap();
    assert!(edit.selected_text().is_some_and(|text| !text.is_empty()));

    let new_tab = find_shell_rect(&shell, NEW_TAB).unwrap();
    let on_new_tab = PhysicalPosition::new(
        f64::from(new_tab.x + new_tab.w / 2),
        f64::from(new_tab.y + new_tab.h / 2),
    );
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    press_left(&mut shell);
    shell.apply_pointer_move(on_new_tab);
    buffers.draw(&mut shell);
    release_left(&mut shell);
    assert_eq!(shell.tabs.len(), 1);
}

// Catches a shell that drops the scroll the solver gave the address, so the field jumps toward its start when
// the caret moves left inside it, and an arrow over the address field or a text cursor away from it.
#[test]
fn the_address_keeps_its_scroll_when_the_caret_moves_inside_it_and_shows_the_text_cursor() {
    let mut buffers = FrameBuffers::new();
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(item_id(ADDRESS_ID_NAME, 0), 1280, 800);
    let segment = "segment/";
    let address = format!("nak://example.test/{}", segment.repeat(40));
    shell.address_edit_mut().unwrap().insert(&address);
    buffers.draw(&mut shell);
    let at_end = shell.build_focused_address().unwrap();
    assert!(at_end.scroll_x > 0);
    let edit = shell.address_edit_mut().unwrap();
    edit.place_caret(at_end.caret - segment.len(), false);
    buffers.draw(&mut shell);
    assert_eq!(shell.build_focused_address().unwrap().scroll_x, at_end.scroll_x);

    let field = find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).unwrap();
    let on_field = [field.x + field.w / 2, field.y + field.h / 2].map(f64::from);
    shell.apply_pointer_move(PhysicalPosition::new(on_field[0], on_field[1]));
    assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::Text);
    shell.apply_pointer_move(find_view_margin(&shell));
    assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::Default);
}

// Catches a composition that misses the field, reaches the guest before its commit or leaves the IME window at
// the old caret, committed text that misses the guest buffer or FRAME_INPUT_TEXT_EDITED, a host copy that keeps
// the text a guest cleared on submit, a key right after Enter that joins the submitted text, a Tab or a blur
// that drops an edit the guest has not seen, a Tab to the wrong field or one that leaves the text of the next
// field unselected, and a focus request the shell ignores or that selects the text so typing replaces it.
#[test]
fn showcase_fields_hand_every_edit_and_enter_to_the_guest_before_the_focus_moves() {
    let files = GuestFiles::write("text_field", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let [first, second] = [0, 1].map(|index| item_id(FIELD_ID_NAME, index));
    click_view_element(&mut shell, &mut buffers, first);
    let empty_caret = shell.find_ime_caret().unwrap();
    shell.apply_ime(&Ime::Preedit("ά".to_owned(), None));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, first), "ά");
    assert!(!shell.view(0).has_unsent_focus_input());
    assert!(shell.find_ime_caret().unwrap().min_x > empty_caret.min_x);
    shell.apply_ime(&Ime::Commit("hé".to_owned()));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, first), "hé");
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(
        (context.focused_id, context.input_flags),
        (first, FRAME_INPUT_TEXT_EDITED)
    );

    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    shell.apply_ime(&Ime::Commit("x".to_owned()));
    buffers.draw(&mut shell);
    assert!(shell.has_redraw_request());
    buffers.draw(&mut shell);
    assert_eq!(
        [read_view_text(&shell, SENT), read_view_text(&shell, first)],
        ["hé", "x"]
    );

    shell.apply_ime(&Ime::Commit("y".to_owned()));
    shell.move_keyboard_focus(false);
    shell.apply_ime(&Ime::Commit("z".to_owned()));
    shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
    let texts = [first, second].map(|field| read_view_text(&shell, field));
    assert_eq!(texts, ["xy", "z"]);
    assert!(shell.view(0).input.field_edit.is_none());

    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, FOCUS_FIELD);
    let focused = shell.view(0).input.field_edit.as_ref();
    assert_eq!(focused.map(|field| field.id), Some(first));
    let edit = read_field_edit(&shell);
    assert_eq!((edit.caret(), edit.selected_text()), (2, None));

    shell.move_keyboard_focus(false);
    assert_eq!(read_field_edit(&shell).selected_text(), Some("z"));
}

// Catches a guest that reads its viewport and renders for a resize a frame late or twice, a canvas painted at another size than
// the device pixels of its box, a watch that keeps running the guest once the boxes it watches stay still, and a window or tab
// that shows the file name over the title of the manifest.
#[test]
fn a_showcase_resize_reaches_the_guest_in_its_frame_and_the_canvas_takes_its_device_pixels() {
    let files = GuestFiles::write("watch", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let section = shell.view(0).find_showcase_section("Canvas");
    click_view_element(&mut shell, &mut buffers, section);
    let has_text = |shell: &Shell, text: String| {
        let solver = shell.view(0).solver();
        (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
    };
    let read_size_text =
        |shell: &Shell, rect: ClipRect| has_text(shell, format!("View {} x {}", rect.width(), rect.height()));
    let read_canvas = |shell: &Shell| {
        let view = shell.view(0);
        let canvas = (view.solver()).node_rect(find_view_element(view, CANVAS));
        has_text(shell, format!("{} x {} device pixels", canvas.w, canvas.h))
    };
    for _ in 0..3 {
        buffers.draw(&mut shell);
    }
    let rect = shell.calculate_view_rects()[0];
    assert!(read_size_text(&shell, rect) && read_canvas(&shell));
    assert!(!shell.has_redraw_request());
    assert!(!buffers.draw_and_detect_render(&mut shell));

    shell.devtools.timings.guest_instructions = 0;
    buffers.draw_at(&mut shell, 1280, 700);
    assert!(shell.devtools.timings.guest_instructions > 0);
    assert!(read_size_text(&shell, shell.calculate_view_rects()[0]));
    assert!(!shell.has_redraw_request());

    shell.devtools.timings.guest_instructions = 0;
    buffers.draw_at(&mut shell, 1000, 700);
    assert!(shell.devtools.timings.guest_instructions > 0);
    let resized = shell.calculate_view_rects()[0];
    assert_ne!(resized, rect);
    assert!(read_size_text(&shell, resized));
    assert!(read_canvas(&shell));
    assert!(!shell.has_redraw_request());

    let mut title = String::new();
    shell.write_window_title(&mut title);
    assert_eq!(title, "Showcase - NAK");
    shell.apply_shell_action(NEW_TAB, 1000, 700);
    shell.write_window_title(&mut title);
    assert_eq!(title, "NAK");
}

// Catches a BiDi override of a file name in the window title, the tab, its tooltip and DevTools, and a title ` - NAK`.
#[test]
fn a_file_name_reaches_the_window_title_the_tab_its_tooltip_and_devtools_without_its_bidi_override() {
    let files = GuestFiles::write("file_title", 1);
    let overridden = files.directory.join("invoice\u{202E}fdp.nak");
    fs::write(&overridden, counted_loop_image(1)).unwrap();
    let mut shell = Shell::new(View::open_file(&overridden, ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let mut title = String::new();
    shell.write_window_title(&mut title);
    assert_eq!(title, "invoicefdp - NAK");

    let find_first_text = |shell: &Shell, root: usize, left_out: &[usize]| {
        let solver = &shell.shell_solver;
        (collect_subtree(solver, root).into_iter())
            .filter(|index| !left_out.contains(index))
            .map(|index| solver.element_text(index).to_owned())
            .find(|text| !text.is_empty())
    };
    let serial = shell.tabs[0].serial;
    let tab = find_shell_index(&shell, item_id(TAB_ID_NAME, serial)).unwrap();
    let close = find_shell_index(&shell, item_id(TAB_CLOSE_ID_NAME, serial)).unwrap();
    let close_part = [vec![close], collect_subtree(&shell.shell_solver, close)].concat();
    assert_eq!(find_first_text(&shell, tab, &close_part).as_deref(), Some("invoicefdp"));

    let tab_rect = shell.shell_solver.node_rect(tab);
    move_pointer(&mut shell, &mut buffers, tab_rect.x + 5, tab_rect.y + tab_rect.h / 2);
    assert!(shell.advance_deadlines(Instant::now() + TOOLTIP_DELAY));
    buffers.draw(&mut shell);
    let solver = &shell.shell_solver;
    let tooltips: Vec<_> = (0..solver.elements().len())
        .filter(|&index| solver.elements()[index].role == ROLE_TOOLTIP)
        .map(|index| solver.element_text(index))
        .collect();
    assert_eq!(tooltips, ["invoicefdp"]);

    shell.devtools.visible = true;
    buffers.draw(&mut shell);
    let panel = find_shell_index(&shell, DEVTOOLS_PANEL).expect("DevTools shows its panel");
    assert_eq!(find_first_text(&shell, panel, &[]).as_deref(), Some("invoicefdp"));

    let broken = files.directory.join("broken\u{202E}fdp.nak");
    fs::write(&broken, b"not an app").unwrap();
    let shell = Shell::new(View::open_file_or_failure(&broken, ROOT_ROUTE, &build_idle_client()));
    shell.write_window_title(&mut title);
    assert_eq!(title, "brokenfdp - NAK");

    let bare = files.directory.join(NAK_FILE_SUFFIX);
    fs::write(&bare, counted_loop_image(1)).unwrap();
    let shell = Shell::new(View::open_file(&bare, ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.write_window_title(&mut title);
    assert_eq!(title, "NAK");
}

// Catches a resize that presents before a guest with time left gets the box it watches, which asks for a second present, a
// guest without time left that holds that present back, and one that runs again while the size holds.
#[test]
fn a_guest_that_watches_its_root_renders_in_the_frame_of_a_resize_or_in_the_next_one_without_time_left() {
    let files = GuestFiles::write("root_watch", 1);
    let mut shell = open_root_watch_guest(&files);
    let mut buffers = FrameBuffers::new();
    for _ in 0..3 {
        buffers.draw(&mut shell);
    }
    assert!(!shell.has_redraw_request());
    let mut renders_at = |shell: &mut Shell, width: u32| {
        shell.devtools.timings.guest_instructions = 0;
        buffers.draw_at(shell, width, 700);
        shell.devtools.timings.guest_instructions > 0
    };

    assert!(renders_at(&mut shell, 1000));
    assert!(!shell.has_redraw_request());
    assert!(!renders_at(&mut shell, 1000));

    shell.render_deadlines = Some(RenderDeadlines {
        frame: Duration::MAX,
        refresh: Duration::ZERO,
    });
    assert!(!renders_at(&mut shell, 900));
    assert!(shell.has_redraw_request());
    assert!(renders_at(&mut shell, 900));
    assert!(!shell.has_redraw_request());
}

// Catches a guest past the deadline that gets the box of a resize only in the next frame, which presents the old box again.
#[test]
fn a_watch_of_a_guest_past_the_deadline_leaves_in_the_frame_of_the_resize_with_no_wait() {
    let files = GuestFiles::write("slow_watch", 1);
    let mut shell = open_root_watch_guest(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    shell.view_mut(0).input.pending_click = Some(0);
    shell.set_render_deadlines(Some(Duration::ZERO));
    buffers.draw_past_deadline(&mut shell);
    assert!(wait_for_arrivals(&mut shell));
    buffers.draw(&mut shell);
    assert!(shell.view(0).renders_past_deadline() && !shell.view(0).is_in_flight());

    buffers.draw_at(&mut shell, 1000, 700);
    assert!(shell.view(0).is_in_flight());
    assert!(!shell.has_redraw_request());
}

fn open_root_watch_guest(files: &GuestFiles) -> Shell {
    let root = UiElement {
        id: 7,
        parent_index: u32::MAX,
        layout_flags: WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT,
        ..UiElement::default()
    };
    fs::write(&files.paths[0], build_static_frame_image(&[root], "Root")).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.fonts = HostFonts::with_empty_system();
    shell.render_opening_frame(1280, 800);
    shell
}

// Catches a bar of the showcase that keeps one row where its sections no longer fit, loses them below the cut of two rows,
// or leaves its menu open once a widening puts the sections back on the bar or a section is picked in it.
#[test]
fn the_showcase_bar_takes_one_row_two_rows_or_a_menu_and_its_menu_closes_on_a_widening() {
    let files = GuestFiles::write("bar", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    let bar_h_at = |shell: &mut Shell, buffers: &mut FrameBuffers, window_w: u32| {
        buffers.draw_at(shell, window_w, 800);
        let solver = shell.view(0).solver();
        solver.node_rect(find_sticky_bar(solver.elements())).h
    };
    let one_row_h = bar_h_at(&mut shell, &mut buffers, 1200);
    shell.view(0).find_showcase_section("Canvas");
    assert!(!has_view_element(shell.view(0), SHOWCASE_MENU));
    let two_rows_h = bar_h_at(&mut shell, &mut buffers, 800);
    shell.view(0).find_showcase_section("Canvas");
    assert!(two_rows_h > one_row_h);
    assert_eq!(
        bar_h_at(&mut shell, &mut buffers, SHOWCASE_BAR_ONE_ROW_W - 1),
        two_rows_h
    );
    assert_eq!(bar_h_at(&mut shell, &mut buffers, SHOWCASE_BAR_ONE_ROW_W), one_row_h);
    bar_h_at(&mut shell, &mut buffers, 500);
    assert!(has_view_element(shell.view(0), SHOWCASE_MENU));
    let has_section = |shell: &Shell| {
        let elements = shell.view(0).solver().elements();
        (elements.iter()).any(|element| item_index(element.id, SHOWCASE_SECTION_ID_NAME).is_some())
    };
    assert!(!has_section(&shell));

    let open_menu = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        click_view_element_at(shell, buffers, SHOWCASE_MENU, [500, 800]);
        buffers.draw_at(shell, 500, 800);
        assert!(has_view_element(shell.view(0), SHOWCASE_MENU_LIST));
    };
    open_menu(&mut shell, &mut buffers);
    assert!(has_section(&shell));
    buffers.draw_at(&mut shell, 800, 800);
    assert!(!has_view_element(shell.view(0), SHOWCASE_MENU_LIST));
    buffers.draw_at(&mut shell, 500, 800);
    assert!(!has_view_element(shell.view(0), SHOWCASE_MENU_LIST));

    open_menu(&mut shell, &mut buffers);
    let canvas = shell.view(0).find_showcase_section("Canvas");
    click_view_element_at(&mut shell, &mut buffers, canvas, [500, 800]);
    buffers.draw_at(&mut shell, 500, 800);
    assert!(!has_view_element(shell.view(0), SHOWCASE_MENU_LIST));
}

// Catches a section in the menu of the showcase that is as wide as its label, so the chosen one lights part of its row.
#[test]
fn every_section_in_the_showcase_menu_is_as_wide_as_the_menu() {
    let files = GuestFiles::write("menu-rows", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw_at(&mut shell, 500, 800);
    buffers.draw_at(&mut shell, 500, 800);
    assert!(has_view_element(shell.view(0), SHOWCASE_MENU));
    click_view_element_at(&mut shell, &mut buffers, SHOWCASE_MENU, [500, 800]);
    buffers.draw_at(&mut shell, 500, 800);
    let solver = shell.view(0).solver();
    let rows: Vec<NodeRect> = (solver.elements().iter().enumerate())
        .filter(|(_, element)| item_index(element.id, SHOWCASE_SECTION_ID_NAME).is_some())
        .map(|(index, _)| solver.node_rect(index))
        .collect();
    assert!(rows.len() > 1);
    let parent = |id: u64| solver.elements()[find_view_element(shell.view(0), id)].parent_index;
    let first = shell.view(0).find_showcase_section("Canvas");
    let column = solver.node_rect(parent(first) as usize);
    for row in rows {
        assert_eq!([row.x, row.w], [column.x, column.w]);
    }
}

// Catches the responsive page running its guest for a resize inside a band of its bar and sidebar, a column of notes whose
// fluid lengths keep their size inside a band, a crossing of 560 or 900 that leaves it unrun, a menu that a widening leaves
// open or that a narrowing opens again, and an Every px toggle that leaves a resize of 1 pixel unrun.
#[test]
fn the_responsive_page_renders_when_the_width_crosses_a_band_and_its_menu_closes_on_a_widening() {
    let files = GuestFiles::write("responsive", 1);
    let mut shell = open_workspace_guest(&files, "responsive");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let renders_at = |shell: &mut Shell, buffers: &mut FrameBuffers, window_w: u32| {
        shell.devtools.timings.guest_instructions = 0;
        buffers.draw_at(shell, window_w, 800);
        shell.devtools.timings.guest_instructions > 0
    };
    let find_progress = |shell: &Shell| {
        let view = shell.view(0);
        (view.solver()).find_cq_progress(find_view_element(view, RESPONSIVE_NOTES_COLUMN))
    };
    let wide = find_progress(&shell).expect("the column of notes follows a track");
    assert!(!renders_at(&mut shell, &mut buffers, 1100));
    assert!(find_progress(&shell).is_some_and(|narrow| narrow < wide));
    let steps = [
        (950, false),
        (800, true),
        (620, false),
        (500, true),
        (320, false),
        (1000, true),
    ];
    for (window_w, renders) in steps {
        assert_eq!(renders_at(&mut shell, &mut buffers, window_w), renders, "{window_w}");
    }

    renders_at(&mut shell, &mut buffers, 500);
    click_view_element_at(&mut shell, &mut buffers, RESPONSIVE_MENU, [500, 800]);
    buffers.draw_at(&mut shell, 500, 800);
    assert!(has_view_element(shell.view(0), RESPONSIVE_MENU_LIST));
    assert!(renders_at(&mut shell, &mut buffers, 700));
    assert!(!has_view_element(shell.view(0), RESPONSIVE_MENU_LIST));
    assert!(renders_at(&mut shell, &mut buffers, 500));
    assert!(!has_view_element(shell.view(0), RESPONSIVE_MENU_LIST));

    assert!(!renders_at(&mut shell, &mut buffers, 499));
    click_view_element_at(&mut shell, &mut buffers, RESPONSIVE_EVERY_PX, [499, 800]);
    buffers.draw_at(&mut shell, 499, 800);
    assert!(renders_at(&mut shell, &mut buffers, 498));
    assert!(renders_at(&mut shell, &mut buffers, 497));
}

// Catches a resize of a guest with a track that runs the guest, and a progress that keeps the width of the pane before the
// resize.
#[test]
fn a_showcase_resize_moves_the_fluid_card_with_no_guest_code() {
    let files = GuestFiles::write("fluid", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let section = shell.view(0).find_showcase_section("Fluid");
    click_view_element(&mut shell, &mut buffers, section);
    buffers.draw(&mut shell);
    let find_progress = |shell: &Shell| {
        let view = shell.view(0);
        (view.solver()).find_cq_progress(find_view_element(view, SHOWCASE_FLUID_CARD))
    };
    let wide = find_progress(&shell).expect("the fluid card follows a track");
    shell.devtools.timings.guest_instructions = 0;
    buffers.draw_at(&mut shell, 1000, 700);
    assert_eq!(shell.devtools.timings.guest_instructions, 0);
    assert!(find_progress(&shell).is_some_and(|narrow| narrow < wide));
}

// Catches a resize inside the ranges of the frame that runs the guest, a crossing of a cut on either axis that renders a
// frame late, keeps the old frame on screen or keeps the guest running, and a zoom across a cut that leaves the guest asleep.
#[test]
fn a_guest_renders_for_a_resize_only_in_the_frame_its_viewport_leaves_the_ranges_of_its_frame() {
    let files = GuestFiles::write("valid_ranges", 1);
    let mut shell = open_banded_guest(&files, BANDED_CUTS);
    let mut buffers = FrameBuffers::new();
    let mut draw_and_detect_render = |shell: &mut Shell, [window_w, window_h]: [u32; 2]| {
        shell.devtools.timings.guest_instructions = 0;
        buffers.draw_at(shell, window_w, window_h);
        shell.devtools.timings.guest_instructions > 0
    };
    let read_ranges = |shell: &Shell| shell.view(0).solver().valid_ranges();
    draw_and_detect_render(&mut shell, BANDED_WINDOW);
    assert_eq!(read_ranges(&shell), [[900, 0], [600, 0]]);

    assert!(!draw_and_detect_render(&mut shell, [950, 800]));
    for (window, ranges) in [
        ([800, 800], [[0, 900], [600, 0]]),
        ([800, 500], [[0, 900], [0, 600]]),
        (BANDED_WINDOW, [[900, 0], [600, 0]]),
    ] {
        assert!(draw_and_detect_render(&mut shell, window), "{window:?}");
        assert_eq!(read_ranges(&shell), ranges, "{window:?}");
        assert!(!shell.view(0).has_unsolved_frame(), "{window:?}");
        assert!(!shell.has_redraw_request(), "{window:?}");
        assert!(!draw_and_detect_render(&mut shell, window), "{window:?}");
    }

    shell.view_mut(0).set_scale(1250);
    assert!(draw_and_detect_render(&mut shell, BANDED_WINDOW));
    assert_eq!(read_ranges(&shell), [[0, 900], [600, 0]]);
    assert!(!draw_and_detect_render(&mut shell, BANDED_WINDOW));
}

// Catches a divider that runs the guest of a pane whose width stays inside the range of its frame, and one that leaves the
// pane it narrows past its cut on its old frame.
#[test]
fn a_divider_moved_across_the_cut_of_one_pane_renders_that_pane_alone() {
    let files = GuestFiles::write("valid_ranges_panes", 2);
    for path in &files.paths {
        fs::write(path, build_banded_frame_image(&[build_root()], [600, 0])).unwrap();
    }
    let mut shell = open_two_guests(&files);
    let mut buffers = FrameBuffers::new();
    for _ in 0..3 {
        buffers.draw(&mut shell);
    }
    let read_sent_widths =
        |shell: &Shell| [0, 1].map(|index| shell.view(index).read_guest_frame_context().viewport_width);
    let [left, right] = read_sent_widths(&shell);
    assert!(left >= 600 && right >= 600, "{left} {right}");

    let body = shell.body_rect;
    let cut = [body.min_x + 500, body.min_y + 100];
    assert!(shell.tab_mut().move_divider(0, body, cut, 1000));
    buffers.draw(&mut shell);
    let [narrowed, widened] = read_sent_widths(&shell);
    assert!(narrowed < 600, "{narrowed}");
    assert_eq!(widened, right);
    let ranges = [0, 1].map(|index| shell.view(index).solver().valid_ranges()[0]);
    assert_eq!(ranges, [[0, 600], [600, 0]]);
}

// Catches a frame built before a resize that runs the guest again before it is solved, and a wake checked only where a
// frame renders, which asks for no next frame and keeps the stale frame on screen until the next input.
#[test]
fn an_opening_frame_built_before_a_resize_is_drawn_once_and_the_next_frame_renders_at_the_new_size() {
    let files = GuestFiles::write("valid_ranges_opening", 1);
    let mut shell = open_banded_guest(&files, BANDED_CUTS);
    let mut buffers = FrameBuffers::new();
    buffers.draw_at(&mut shell, 800, 800);
    let ranges = shell.view(0).solver().valid_ranges();
    assert_eq!(ranges, [[900, 0], [600, 0]]);
    assert!(shell.has_redraw_request());
    shell.set_window_hidden(true);
    assert!(!shell.has_redraw_request());
    shell.set_window_hidden(false);
    assert!(shell.has_redraw_request());

    shell.devtools.timings.guest_instructions = 0;
    buffers.draw_at(&mut shell, 800, 800);
    assert!(shell.devtools.timings.guest_instructions > 0);
    let ranges = shell.view(0).solver().valid_ranges();
    assert_eq!(ranges, [[0, 900], [600, 0]]);
    assert!(!shell.has_redraw_request());
}

// Catches a scroll container of the showcase that loses its id or its scroll on its axis, a card that grows past its `max_h`
// with the list inside it, and a chat whose new messages land below its box.
#[test]
fn the_showcase_scroll_section_holds_eight_containers_that_each_scroll() {
    let files = GuestFiles::write("scroll_section", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let section = shell.view(0).find_showcase_section("Scroll");
    click_view_element(&mut shell, &mut buffers, section);
    buffers.draw(&mut shell);
    for _ in 0..SHOWCASE_CHAT_MESSAGES {
        click_view_element(&mut shell, &mut buffers, SHOWCASE_NEW_MESSAGE);
        buffers.draw(&mut shell);
    }
    let solver = shell.view(0).solver();
    let find_record = |name: &str| {
        (solver.scroll_containers().iter())
            .find(|record| record.id == id(name))
            .unwrap_or_else(|| panic!("the showcase has the scroll container {name}"))
    };
    for name in ["card_list", "virtual_box", "outer_list", "inner_list", "chat"] {
        let record = find_record(name);
        assert!(solver.calculate_max_scroll(record)[1] > 0, "{name} scrolls");
    }
    let chat = find_record("chat");
    assert_eq!(chat.offset[1], solver.calculate_max_scroll(chat)[1]);
    for (name, scrolls) in [
        ("wide_table", [true, false]),
        ("carousel", [true, false]),
        ("map", [true, true]),
    ] {
        let max = solver.calculate_max_scroll(find_record(name));
        assert_eq!(max.map(|max| max > 0), scrolls, "{name} scrolls on x and y");
    }
    let card_list = find_record("card_list").index as usize;
    let card = solver.elements()[card_list].parent_index as usize;
    assert_eq!(solver.node_rect(card).h, 320);
}

// Catches a list of the showcase that shows empty space while the wheel scrolls it from its middle, and a jump of its thumb
// whose rows take more than two guest frames to come.
#[test]
fn the_showcase_list_of_100000_rows_keeps_its_view_full_under_the_wheel_and_after_a_jump() {
    let files = GuestFiles::write("virtual_rows", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let section = shell.view(0).find_showcase_section("Scroll");
    click_view_element(&mut shell, &mut buffers, section);
    buffers.draw(&mut shell);
    let bar = Scrollbar::vertical(SHOWCASE_VIRTUAL_BOX);
    let jump = |shell: &mut Shell, buffers: &mut FrameBuffers, quarters: i32| {
        let max = shell.view(0).calculate_max_scroll(bar);
        assert!(max > 0);
        let view = shell.view_mut(0);
        assert!(view.input.scrolls.scroll_to(bar, max / 4 * quarters));
        let mut guest_frames = 0;
        for _ in 0..SHOWCASE_SETTLE_DRAWS {
            guest_frames += usize::from(buffers.draw_and_detect_render(shell));
            if is_virtual_list_full(shell.view(0)) {
                return guest_frames;
            }
        }
        panic!("the rows of the list come after a jump to {quarters} quarters");
    };
    jump(&mut shell, &mut buffers, 2);
    for notch in 0..SHOWCASE_WHEEL_NOTCHES {
        assert!(shell.view_mut(0).scroll_by(bar, -120));
        buffers.draw(&mut shell);
        assert!(is_virtual_list_full(shell.view(0)), "notch {notch}");
    }
    assert!(jump(&mut shell, &mut buffers, 3) <= 2);
}

// Catches a virtual dashboard that shows empty space under its bar or in one masonry lane while the wheel scrolls it, a card
// that hops while the wheel scrolls past it, a jump of the thumb whose cards take more than two guest frames to come, an End
// that stops short of the last card, and a board that still writes every card.
#[test]
fn the_virtual_dashboard_keeps_its_view_full_in_grid_and_masonry_and_ends_on_its_last_card() {
    for is_masonry in [false, true] {
        let files = GuestFiles::write("virtual_dashboard", 1);
        let mut shell = open_workspace_guest(&files, "dashboard");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        if is_masonry {
            click_view_element(&mut shell, &mut buffers, DASHBOARD_MASONRY_CHOICE);
            buffers.draw(&mut shell);
        }
        click_view_element(&mut shell, &mut buffers, DASHBOARD_VIRTUAL_TOGGLE);
        settle_dashboard(&mut shell, &mut buffers);
        let layout = if is_masonry { "masonry" } else { "grid" };
        assert!(is_dashboard_view_full(shell.view(0), is_masonry), "{layout} at the top");
        let elements = shell.view(0).solver().elements().len();
        assert!(
            elements < DASHBOARD_MAX_VIRTUAL_ELEMENTS,
            "{layout} writes {elements} elements"
        );
        let bar = (shell.view(0).find_root_bar(VERTICAL)).expect("the dashboard page scrolls");
        let jump = |shell: &mut Shell, buffers: &mut FrameBuffers, quarters: i32| {
            let max = shell.view(0).calculate_max_scroll(bar);
            assert!(shell.view_mut(0).input.scrolls.scroll_to(bar, max / 4 * quarters));
            let mut guest_frames = 0;
            for _ in 0..DASHBOARD_SETTLE_DRAWS {
                guest_frames += usize::from(buffers.draw_and_detect_render(shell));
                if is_dashboard_view_full(shell.view(0), is_masonry) {
                    return guest_frames;
                }
            }
            panic!("the cards of the {layout} come after a jump to {quarters} quarters");
        };
        jump(&mut shell, &mut buffers, 2);
        settle_dashboard(&mut shell, &mut buffers);
        for notch in 0..DASHBOARD_WHEEL_NOTCHES {
            let before = read_open_tops(shell.view(0));
            assert!(shell.view_mut(0).scroll_by(bar, -DASHBOARD_NOTCH_PX));
            buffers.draw(&mut shell);
            let view = shell.view(0);
            assert!(is_dashboard_view_full(view, is_masonry), "{layout} notch {notch}");
            let after = read_open_tops(view);
            for (id, top) in before {
                if let Some(&moved) = after.get(&id) {
                    assert_eq!(moved, top - DASHBOARD_NOTCH_PX, "{layout} notch {notch}");
                }
            }
        }
        assert!(jump(&mut shell, &mut buffers, 3) <= 2, "{layout}");
        assert!(shell.view_mut(0).scroll_page_to(bar, i32::MAX, false));
        settle_dashboard(&mut shell, &mut buffers);
        let view = shell.view(0);
        let last = item_id(DASHBOARD_OPEN_ID_NAME, DASHBOARD_CARD_COUNT - 1);
        let last_rect = view.solver().node_rect(find_view_element(view, last));
        let root = view.solver().node_rect(0);
        assert!(
            last_rect.y + last_rect.h <= root.y + root.h,
            "{layout} shows its last card"
        );
        assert_eq!(
            view.input.scrolls.find_offset(bar.id)[VERTICAL],
            view.calculate_max_scroll(bar),
            "{layout} ends at its max"
        );
    }
}

// Catches messages of the chat whose ids count from the top, so the anchor follows another message when older messages
// come above a newer one or above an older one, and a chat that lets the message on screen move down.
#[test]
fn the_showcase_chat_keeps_its_message_on_screen_in_place_when_older_messages_load() {
    let files = GuestFiles::write("chat_anchor", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let section = shell.view(0).find_showcase_section("Scroll");
    click_view_element(&mut shell, &mut buffers, section);
    buffers.draw(&mut shell);
    for _ in 0..SHOWCASE_CHAT_MESSAGES {
        click_view_element(&mut shell, &mut buffers, SHOWCASE_NEW_MESSAGE);
        buffers.draw(&mut shell);
    }
    let read_chat = |shell: &Shell| {
        let solver = shell.view(0).solver();
        let record = (solver.scroll_containers().iter())
            .find(|record| record.id == SHOWCASE_CHAT)
            .copied()
            .expect("the showcase has the chat");
        (record, solver.calculate_max_scroll(&record)[1])
    };
    let (_, max) = read_chat(&shell);
    let chat_bar = Scrollbar::vertical(SHOWCASE_CHAT);
    assert!(shell.view_mut(0).input.scrolls.scroll_to(chat_bar, max / 2));
    buffers.draw(&mut shell);
    let read_anchor = |shell: &Shell| {
        let view = shell.view(0);
        let (record, _) = read_chat(shell);
        let index = find_view_element(view, find_anchor(view.solver(), SHOWCASE_CHAT).id);
        let solver = view.solver();
        let text = solver.element_text(index).to_owned();
        (record.offset[1], text, solver.node_rect(index).y)
    };
    let (offset, text, y) = read_anchor(&shell);
    click_view_element(&mut shell, &mut buffers, SHOWCASE_LOAD_OLDER);
    buffers.draw(&mut shell);
    let (older_offset, older_text, older_y) = read_anchor(&shell);
    assert!(older_offset > offset);
    assert_eq!((older_text, older_y), (text, y));
    assert!(shell.view_mut(0).input.scrolls.scroll_to(chat_bar, 20));
    buffers.draw(&mut shell);
    let (offset, text, y) = read_anchor(&shell);
    assert!(text.contains("earlier"));
    click_view_element(&mut shell, &mut buffers, SHOWCASE_LOAD_OLDER);
    buffers.draw(&mut shell);
    let (older_offset, older_text, older_y) = read_anchor(&shell);
    assert!(older_offset > offset);
    assert_eq!((older_text, older_y), (text, y));
}

// Catches a viewport, a pointer or a pixel wheel that reaches a guest at a scale in device pixels, a pointer whose fraction of
// a logical pixel is lost, a turn of the wheel and its opposite that move by different amounts, a wheel in lines that the
// scale changes, and a pointer a fraction left of the window rounded toward 0 onto its first column.
#[test]
fn a_guest_at_a_scale_reads_its_viewport_its_pointer_and_its_wheel_in_logical_pixels() {
    let files = GuestFiles::write("scaled_input", 1);
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    fs::write(&files.paths[0], build_static_frame_image(&[root], "")).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    shell.view_mut(0).set_scale(1250);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[0];
    let pointer = [rect.min_x + 101, rect.min_y + 203];
    shell.apply_pointer_move(PhysicalPosition::new(pointer[0].into(), pointer[1].into()));
    press_left(&mut shell);
    for delta in [
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, 1.0)),
        MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, -1.0)),
        MouseScrollDelta::LineDelta(0.0, -2.0),
    ] {
        assert!(shell.scroll(delta, Instant::now()));
    }
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let context = view.read_guest_frame_context();
    let viewport = [rect.width(), rect.height()].map(|side| to_logical_size(side.into(), 1250));
    assert_eq!(
        [context.viewport_width, context.viewport_height].map(i64::from),
        viewport
    );
    assert_eq!(context.scale_permille, 1250);
    assert_eq!([context.pointer_x, context.pointer_y], [80, 162]);
    let events = view.read_guest_events();
    let press = (events.iter())
        .find_map(|sent| {
            sent.event
                .pointer()
                .filter(|pointer| pointer.action == POINTER_ACTION_DOWN)
        })
        .expect("the press reaches the guest");
    assert_eq!([press.x_subpx, press.y_subpx], [1292, 2598]);
    let wheels: Vec<_> = (events.iter())
        .filter_map(|sent| sent.event.wheel())
        .map(|wheel| [wheel.delta_y_subpx, i32::from(wheel.unit)])
        .collect();
    let [line, pixel] = [WHEEL_UNIT_LINE, WHEEL_UNIT_PIXEL].map(i32::from);
    assert_eq!(wheels, [[-13, pixel], [13, pixel], [32, line]]);
    shell.apply_pointer_move(PhysicalPosition::new(-0.4, 300.0));
    assert_eq!(shell.input.pointer_x, -1);
}

// Catches a canvas whose buffer stops at the logical height of its box, which the shader then stretches over the device
// pixels of the box at a scale above 1.
#[test]
fn a_showcase_canvas_at_a_scale_paints_the_device_pixels_of_its_box() {
    let files = GuestFiles::write("scaled_canvas", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    shell.view_mut(0).set_scale(1250);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let section = shell.view(0).find_showcase_section("Canvas");
    click_view_element(&mut shell, &mut buffers, section);
    for _ in 0..3 {
        buffers.draw(&mut shell);
    }
    let view = shell.view(0);
    let index = find_view_element(view, CANVAS);
    let canvas = view.solver().node_rect(index);
    assert_eq!(canvas.h, 80);
    let buffer = view.solver().read_pixels_size(index);
    assert_eq!(buffer, [canvas.w, canvas.h].map(|side| side as u32));
}

// Catches a body that starts at the logical 36 px under a window bar 45 px tall at 1250, tabs sized on the device width of the
// window that push the last buttons of the bar out of it, and a menu that opens at the device offset of a box of the Shell
// over the bar.
#[test]
fn the_window_bar_at_1250_ends_where_the_body_starts_and_keeps_its_tabs_and_its_menu_in_place() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    for _ in 0..7 {
        shell.apply_shell_action(NEW_TAB, 1600, 1000);
    }
    shell.close_address_edit();
    assert!(shell.set_scale(1250));
    shell.open_popover = Some(ShellPopover::Menu);
    let mut buffers = FrameBuffers::new();
    buffers.draw_at(&mut shell, 1600, 1000);
    let bar = find_shell_rect(&shell, id("bar")).unwrap();
    assert_eq!([bar.y, bar.h, shell.body_rect.min_y], [0, 40, 40]);
    let devtools = find_shell_rect(&shell, DEVTOOLS).unwrap();
    assert!(devtools.x + devtools.w <= 1600 - 5);
    let button = find_shell_rect(&shell, MENU).unwrap();
    let menu = find_shell_rect(&shell, id("menu_panel")).unwrap();
    assert_eq!([menu.x, menu.y], [button.x, button.y + button.h + 5]);
}

// Catches a box of the Shell taken from a solved rect that the conversion scales again, which at 1250 draws a pane, a divider
// band and a scroll thumb a quarter larger and further than their rects, and a press on the painted thumb that the drag misses.
#[test]
fn the_pane_the_divider_and_the_thumb_at_1250_lie_on_their_device_rects_and_a_press_grabs_the_painted_thumb() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(
        1,
        Ok(View::from_page(HostPage::Licenses)),
        HistoryWrite::Push,
        1280,
        800,
    );
    shell.close_address_edit();
    assert!(shell.set_scale(1250));
    let mut buffers = FrameBuffers::new();
    buffers.draw_at(&mut shell, 1600, 1000);
    shell.view_mut(1).scroll_root_by(-1_000_000);
    let middle_y = shell.view(1).read_root_scroll() / 2;
    shell.view_mut(1).scroll_root_to(middle_y);
    buffers.draw_at(&mut shell, 1600, 1000);

    let solver = &shell.shell_solver;
    let to_clip = |rect: NodeRect| ClipRect::from_viewport(rect.x, rect.y, rect.w, rect.h);
    let find_index = |id: u64| (solver.elements().iter()).position(|element| element.id == id).unwrap();
    let panes = shell.tab().calculate_pane_rects(shell.body_rect);
    let cell = solver.elements()[find_index(VIEW_BAR)].parent_index as usize;
    assert_eq!(to_clip(solver.node_rect(cell)), panes[0]);
    let line = shell.tab().calculate_dividers(shell.body_rect)[0].unwrap();
    let band = ClipRect::from_viewport(line.min_x - 5, line.min_y, 10, line.height().into());
    assert_eq!(to_clip(find_shell_rect(&shell, DIVIDER_X).unwrap()), band);
    let rect = shell.calculate_view_rects()[1];
    let thumb = read_scroll_thumb(&shell, 1);
    let painted = find_painted_thumb(&buffers, rect);
    assert_eq!(
        [painted.pos[1], painted.size[1]].map(|px| px as i32),
        [rect.min_y + thumb.offset, thumb.length]
    );

    let grab = [0, 1].map(|axis| f64::from(painted.pos[axis] + painted.size[axis] / 2.0));
    shell.apply_pointer_move(PhysicalPosition::new(grab[0], grab[1]));
    buffers.draw_at(&mut shell, 1600, 1000);
    press_left(&mut shell);
    assert!(matches!(
        shell.mode,
        Mode::Dragging(Drag::Scrollbar { view_index: 1, .. })
    ));
    assert_eq!(shell.view(1).read_root_scroll(), middle_y);
}

// Catches a scale change that leaves the page, the address or the draft of a hidden tab in the device pixels of the old scale,
// a glide that goes on in the pixels of the old scale, and a View opened later at the default scale.
#[test]
fn a_scale_change_keeps_every_scroll_in_place_ends_the_glides_and_reaches_the_views_opened_later() {
    let read_scroll = |edit: &TextEdit| {
        let field = edit.to_focused_field(0);
        [field.scroll_x, field.scroll_y]
    };
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.focus_address();
    shell.address_edit_mut().unwrap().set_scroll([300, 0]);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.load_into_view(
        0,
        Ok(View::from_page(HostPage::Licenses)),
        HistoryWrite::Push,
        1280,
        800,
    );
    shell.focus_address();
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    shell.view_mut(0).scroll_root_to(OFF_GRID_SCROLL_Y);
    buffers.draw(&mut shell);
    shell.address_edit_mut().unwrap().set_scroll([200, 0]);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -3.0), Instant::now()));
    let destination = shell.view(0).calculate_root_destination();
    assert!(destination > OFF_GRID_SCROLL_Y);

    assert!(shell.set_scale(2000));
    assert!(!shell.has_active_glide());
    assert_eq!(shell.view(0).read_root_scroll(), 2 * destination);
    assert_eq!(read_scroll(shell.address_edit().unwrap()), [400, 0]);
    let draft = shell.tabs[0].views[0].address_draft.as_ref().unwrap();
    assert_eq!(read_scroll(draft), [600, 0]);
    buffers.draw_at(&mut shell, 2560, 1600);
    assert_eq!(shell.view(0).read_root_scroll(), 2 * destination);
    shell.apply_shell_action(NEW_VIEW, 2560, 1600);
    assert_eq!(shell.view(1).scale_permille(), 2000);
}

// Catches a reveal zone of the bar, a bar that holds the pointer, a distance of a double click, a dead zone of the
// middle button or a belt of the edge scroll left in device pixels, which reach half as far at 2000, and an autoscroll
// or an edge scroll that runs faster in logical pixels at a larger scale.
#[test]
fn the_bar_the_double_click_and_the_scroll_speeds_match_in_logical_pixels_at_1000_and_2000() {
    let read_reach = |scale_permille: u16| {
        let mut shell = open_licenses_panes(0);
        assert_eq!(shell.set_scale(scale_permille), scale_permille != 1000);
        let size = [1280, 800].map(|side| to_device_px(side, scale_permille));
        let mut buffers = FrameBuffers::new();
        buffers.draw_at(&mut shell, size[0], size[1]);
        let pane = shell.calculate_view_rects()[0];
        let x = pane.min_x + i32::from(pane.width()) / 2;
        let point_at = |shell: &mut Shell, x: i32, below_top: u32| {
            let y = pane.min_y + to_device_px(below_top, scale_permille) as i32;
            shell.apply_pointer_move(PhysicalPosition::new(x.into(), y.into()));
        };
        point_at(&mut shell, x, 15);
        let reveals = shell.revealed_view == Some(0);
        point_at(&mut shell, x, 31);
        let holds = shell.revealed_view == Some(0);
        point_at(&mut shell, x, 33);
        let closes = shell.revealed_view.is_none();

        let now = Instant::now();
        let units = [0, 3, 8].map(|logical_x| {
            point_at(&mut shell, x + to_device_px(logical_x, scale_permille) as i32, 300);
            shell.record_click(now)
        });
        assert_eq!(
            units,
            [TextUnit::Char, TextUnit::Word, TextUnit::Char],
            "at {scale_permille}"
        );

        point_at(&mut shell, x, 300);
        let press_middle = |shell: &mut Shell, is_pressed| {
            shell.apply_mouse_button(MouseButton::Middle, is_pressed, now, size[0], size[1])
        };
        assert!(press_middle(&mut shell, true));
        point_at(&mut shell, x, 310);
        press_middle(&mut shell, false);
        let keeps_autoscroll = matches!(shell.mode, Mode::Dragging(Drag::Autoscroll { .. }));
        point_at(&mut shell, x, 340);
        let origin = [x as i16, (pane.min_y + to_device_px(300, scale_permille) as i32) as i16];
        let scale = f64::from(scale_permille) / 1000.0;
        let middle_speed = shell.calculate_middle_scroll_speed(origin)[VERTICAL] / scale;
        shell.end_autoscroll();
        shell.input.pointer_y = (pane.max_y - to_device_px(10, scale_permille) as i32) as i16;
        let edge_speed = shell
            .find_edge_scroll(0, 0)
            .and_then(|velocity| velocity.axes[VERTICAL])
            .map_or(0.0, |axis| axis.speed)
            / scale;
        ([reveals, holds, closes, keeps_autoscroll], middle_speed, edge_speed)
    };
    let at_1000 = read_reach(1000);
    assert_eq!(at_1000.0, [true; 4]);
    assert!(at_1000.1 > 0.0 && at_1000.2 > 0.0);
    assert_eq!(read_reach(2000), at_1000);
}

// Catches a call at the scale the window has, or with 0 for the default scale, that ends the drag or the double click or asks
// for a solve, a scroll that creeps a pixel on every round trip between two scales, and a drag of the scroll thumb that goes on
// in the device pixels of the old scale after a change.
#[test]
fn the_scale_the_window_has_changes_nothing_and_a_new_one_ends_the_thumb_drag_and_keeps_the_scroll() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(0);
    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[0];
    let thumb = read_scroll_thumb(&shell, 0);
    let band_x = f64::from(rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2));
    let grab_y = f64::from(rect.min_y + thumb.offset + thumb.length / 2);
    shell.apply_pointer_move(PhysicalPosition::new(band_x, grab_y));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    assert!(!shell.set_scale(DEFAULT_SCALE_PERMILLE));
    assert!(!shell.set_scale(0));
    assert!(matches!(shell.mode, Mode::Dragging(Drag::Scrollbar { .. })));
    assert!(shell.clicks.is_some() && !shell.input.pending_shell_change);

    assert!(shell.set_scale(1250));
    assert!(matches!(shell.mode, Mode::Idle));
    assert!(shell.clicks.is_none() && shell.input.pending_shell_change);
    let scroll_y = shell.view(0).read_root_scroll();
    let dragged_y = grab_y + f64::from(THUMB_DRAG_PX);
    shell.apply_pointer_move(PhysicalPosition::new(band_x, dragged_y));
    assert_eq!(shell.view(0).read_root_scroll(), scroll_y);

    shell.set_scale(DEFAULT_SCALE_PERMILLE);
    shell.view_mut(0).scroll_root_to(999);
    for _ in 0..20 {
        shell.set_scale(1750);
        shell.set_scale(DEFAULT_SCALE_PERMILLE);
    }
    assert!(shell.view(0).read_root_scroll().abs_diff(999) <= 1);
}

// Catches a text area dragged past its edge that scrolls faster in logical pixels at 2000, which a speed converted with the
// scale gives, and the scroll of a focused field left in the device pixels of the old scale.
#[test]
fn a_showcase_text_area_dragged_past_its_edge_scrolls_as_fast_in_logical_pixels_at_2000() {
    let files = GuestFiles::write("scaled_field", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, NOTES);
    let read_speed = |shell: &mut Shell, below: i32| {
        let view = shell.view(0);
        let clip = (view.solver()).node_clip(find_view_element(view, NOTES));
        shell.input.pointer_x = (clip.min_x + 1) as i16;
        shell.input.pointer_y = (clip.max_y - 1 + below) as i16;
        shell.calculate_field_scroll_speed(0)
    };
    shell.apply_ime(&Ime::Commit("line\n".repeat(40)));
    for _ in 0..3 {
        buffers.draw(&mut shell);
    }
    let at_1000 = read_speed(&mut shell, 10);
    assert!(at_1000 > 0.0);
    let scroll_y = read_field_edit(&shell).to_focused_field(0).scroll_y;
    assert!(scroll_y > 0);
    assert!(shell.set_scale(2000));
    let rescaled = read_field_edit(&shell).to_focused_field(0).scroll_y;
    assert_eq!(rescaled, 2 * scroll_y);
    buffers.draw_at(&mut shell, 2560, 1600);
    assert_eq!(read_speed(&mut shell, 20), 2.0 * at_1000);
}

// Catches a scale change at the same size of the window that leaves asleep a guest that watches its box, whose canvas then
// keeps the device pixels of the old scale.
#[test]
fn a_scale_change_at_the_same_window_size_wakes_a_guest_that_watches_its_box() {
    let files = GuestFiles::write("scaled_watch", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let section = shell.view(0).find_showcase_section("Canvas");
    click_view_element(&mut shell, &mut buffers, section);
    for _ in 0..3 {
        buffers.draw(&mut shell);
    }
    assert!(!buffers.draw_and_detect_render(&mut shell));
    assert!(shell.set_scale(1250));
    assert!((0..2).any(|_| buffers.draw_and_detect_render(&mut shell)));
}

// Catches a password field whose View or DevTools show what the user typed, a field that opens the IME, hands its text to a
// copy after Ctrl+A or selects a word on a double click, a text that misses the guest buffer, and a Show that leaves the
// field masked.
#[test]
fn a_showcase_password_draws_bullets_keeps_its_text_from_the_ime_copy_and_devtools_and_shows_it_on_show() {
    let files = GuestFiles::write("password", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, SHOWCASE_PASSWORD);
    shell.apply_ime(&Ime::Commit("my secret".to_owned()));
    buffers.draw(&mut shell);
    let bullets = MASK_CHAR.to_string().repeat("my secret".len());
    assert_eq!(read_view_text(&shell, SHOWCASE_PASSWORD), bullets);
    assert!(shell.find_ime_focus().is_none());
    shell.select_all_text();
    assert_eq!(shell.collect_text_to_copy(), None);

    let [x, y] = bring_view_element_into_view(&mut shell, &mut buffers, SHOWCASE_PASSWORD, [1280, 800]);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    shell.clicks = None;
    let now = Instant::now();
    for _ in 0..2 {
        shell.apply_mouse_button(MouseButton::Left, true, now, 1280, 800);
        buffers.draw(&mut shell);
        shell.apply_mouse_button(MouseButton::Left, false, now, 1280, 800);
    }
    let focus = read_field_edit(&shell).to_focused_field(SHOWCASE_PASSWORD);
    assert_eq!((focus.anchor, focus.caret), (0, bullets.len()));

    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    shell.apply_shell_action(DevToolsTab::Elements.id(), 1280, 800);
    buffers.draw(&mut shell);
    let [x, y] = bring_view_element_into_view(&mut shell, &mut buffers, SHOWCASE_PASSWORD, [1280, 800]);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(&mut shell);
    let solver = &shell.shell_solver;
    let rows: Vec<&str> = (0..solver.elements().len())
        .map(|index| solver.element_text(index))
        .collect();
    assert!(rows.iter().all(|row| !row.contains("secret")));
    let text_row = rows.iter().position(|&row| row == "text").unwrap();
    assert_eq!(rows[text_row + 1], format!("{} B", bullets.len()));

    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    click_view_element(&mut shell, &mut buffers, SHOWCASE_SHOW_PASSWORD);
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, SHOWCASE_PASSWORD), "my secret");
    click_view_element(&mut shell, &mut buffers, SHOWCASE_PASSWORD);
    shell.select_all_text();
    assert_eq!(shell.collect_text_to_copy().as_deref(), Some("my secret"));
    assert!(shell.find_ime_focus().is_some());
}

// Catches an undo or a redo that misses the guest buffer, and an undo after the guest cleared its buffer on Enter that puts
// back the text the guest dropped.
#[test]
fn a_showcase_field_undoes_and_redoes_into_the_guest_buffer_until_the_guest_writes_it() {
    let files = GuestFiles::write("undo", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let first = item_id(FIELD_ID_NAME, 0);
    click_view_element(&mut shell, &mut buffers, first);
    shell.apply_ime(&Ime::Commit("ab".to_owned()));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, first), "ab");
    assert!(shell.edit_focused_text(TextEdit::undo));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, first), "");
    assert!(shell.edit_focused_text(TextEdit::redo));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, first), "ab");

    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    buffers.draw(&mut shell);
    assert_eq!(
        [read_view_text(&shell, SENT), read_view_text(&shell, first)],
        ["ab", ""]
    );
    assert!(!shell.edit_focused_text(TextEdit::undo));
}

// Catches a field that loses its undo when a press moves the focus to another field, in the field the press leaves and in
// the field it comes back to, and a field left without an edit that takes a place of the kept edits.
#[test]
fn a_showcase_field_keeps_its_undo_when_the_focus_leaves_and_comes_back() {
    let files = GuestFiles::write("undo_left", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let first = item_id(FIELD_ID_NAME, 0);
    click_view_element(&mut shell, &mut buffers, NOTES);
    shell.apply_ime(&Ime::Commit("cd".to_owned()));
    click_view_element(&mut shell, &mut buffers, first);
    shell.apply_ime(&Ime::Commit("ab".to_owned()));
    click_view_element(&mut shell, &mut buffers, NOTES);
    buffers.draw(&mut shell);
    assert_eq!(
        [read_view_text(&shell, first), read_view_text(&shell, NOTES)],
        ["ab", "cd"]
    );

    assert!(shell.edit_focused_text(TextEdit::undo));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, NOTES), "");
    click_view_element(&mut shell, &mut buffers, first);
    assert!(shell.edit_focused_text(TextEdit::undo));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, first), "");

    let second = item_id(FIELD_ID_NAME, 1);
    click_view_element(&mut shell, &mut buffers, second);
    click_view_element(&mut shell, &mut buffers, first);
    assert!(shell.view(0).input.left_edits.iter().all(|field| field.id != second));
}

// Catches line breaks that miss the guest buffer of a text area, an Enter that submits in place of a new line,
// moves up and down that drift left over a short line, Home and End that leave the line, and a wheel over an
// overflowing area that scrolls the page.
#[test]
fn a_showcase_text_area_keeps_its_lines_moves_its_caret_by_lines_and_takes_the_wheel() {
    let files = GuestFiles::write("text_area", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, NOTES);
    shell.apply_ime(&Ime::Commit("abcdef\r\nab".to_owned()));
    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    shell.apply_ime(&Ime::Commit("abcdef".to_owned()));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, NOTES), "abcdef\nab\nabcdef");
    let mut press = |shell: &mut Shell, key| {
        shell.apply_field_key(&Key::Named(key), false);
        buffers.draw(shell);
        read_field_edit(shell).caret()
    };
    let keys = [ArrowUp, ArrowUp, ArrowDown, Home, End, ArrowDown];
    assert_eq!(keys.map(|key| press(&mut shell, key)), [9, 6, 9, 7, 9, 12]);

    shell.apply_ime(&Ime::Commit("\n1\n2\n3\n4".to_owned()));
    buffers.draw(&mut shell);
    let read_scroll_y = |shell: &Shell| read_field_edit(shell).to_focused_field(NOTES).scroll_y;
    assert!(read_scroll_y(&shell) > 0);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), Instant::now()));
    buffers.draw(&mut shell);
    assert_eq!(read_scroll_y(&shell), 0);
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), Instant::now()));
}

// Catches spaces typed at the end of a full line of a text area that open a line or push the caret out of the field, an
// End and a press that stop before them, a letter that lands among them, and spaces that do not reach the guest.
#[test]
fn spaces_typed_past_the_edge_of_a_showcase_text_area_stay_on_their_line() {
    let files = GuestFiles::write("text_area_spaces", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, NOTES);
    buffers.draw(&mut shell);
    let solver = shell.view(0).solver();
    let index = find_view_element(shell.view(0), NOTES);
    let font_size = solver.elements()[index].font_size;
    let inner = solver.calculate_content_rect(index);
    let inner_w = inner.max_x - inner.min_x;
    let full_line = (1..)
        .map(|count| "m".repeat(count))
        .take_while(|text| count_wrapped_lines(&mut shell.fonts.metrics, text, font_size, inner_w) == 1)
        .last()
        .unwrap();
    shell.apply_ime(&Ime::Commit(full_line.clone()));
    buffers.draw(&mut shell);
    let read_caret = |shell: &Shell| {
        let caret = shell.view(0).solver().caret_rect().unwrap();
        assert!(caret.min_x >= inner.min_x && caret.max_x <= inner.max_x);
        (caret.min_y, read_field_edit(shell).caret())
    };
    let (line_y, _) = read_caret(&shell);
    for typed in 1..=5 {
        shell.apply_ime(&Ime::Commit(" ".to_owned()));
        buffers.draw(&mut shell);
        assert_eq!(read_caret(&shell), (line_y, full_line.len() + typed));
    }
    let line_end = full_line.len() + 5;
    for (key, caret) in [(NamedKey::Home, 0), (NamedKey::End, line_end), (NamedKey::Home, 0)] {
        shell.apply_field_key(&Key::Named(key), false);
        buffers.draw(&mut shell);
        assert_eq!(read_caret(&shell), (line_y, caret));
    }
    click_at(&mut shell, &mut buffers, inner.max_x - 1, line_y + 2);
    buffers.draw(&mut shell);
    assert_eq!(read_caret(&shell), (line_y, line_end));
    shell.apply_ime(&Ime::Commit("n".to_owned()));
    buffers.draw(&mut shell);
    let (next_y, caret) = read_caret(&shell);
    assert!(next_y > line_y);
    assert_eq!(caret, line_end + 1);
    assert_eq!(read_view_text(&shell, NOTES), format!("{full_line}     n"));
}

// Catches a multi-line link opening only on its first line or across its whole bounding box, a missing address preview on
// later lines, a single focus ring spanning all lines, and a copied paragraph inserting separators between runs.
#[test]
fn a_wrapped_link_opens_on_each_of_its_lines_and_its_paragraph_copies_as_one_sentence() {
    const LINK: u64 = id("link");
    const SENTENCE: &str = "The second paragraph mixes bold words, italic words and a link with bold and code spanning several \
         words that wraps across two lines. It continues with let x = 1;, followed by a comma.";
    let files = GuestFiles::write("wrapped_link", 1);
    let mut shell = open_workspace_guest(&files, "paragraph");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view_rect = shell.calculate_view_rects()[0];
    let solver = shell.view(0).solver();
    let link = find_view_element(shell.view(0), LINK);
    let paragraph = solver.node_rect(solver.elements()[link].parent_index as usize);
    let link_rect = solver.node_rect(link);
    let mut rings = Vec::new();
    solver.for_each_focus_ring(link, view_rect, &mut |ring| rings.push(ring));
    assert!(rings.len() > 1);
    let centers: Vec<[i32; 2]> = (rings.iter())
        .map(|ring| [0, 1].map(|axis| (ring.pos[axis] + ring.size[axis] / 2.0) as i32))
        .collect();
    let move_to = |shell: &mut Shell, [x, y]: [i32; 2]| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)))
    };

    move_to(&mut shell, [paragraph.x, paragraph.y + 4]);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    move_to(&mut shell, [paragraph.x + 40, paragraph.y + 30]);
    move_to(&mut shell, [paragraph.x + paragraph.w, paragraph.y + paragraph.h - 2]);
    buffers.draw(&mut shell);
    release_left(&mut shell);
    assert_eq!(shell.collect_text_to_copy().as_deref(), Some(SENTENCE));

    // Words before the link lie on its first line inside the link's overall bounding box.
    let beside = [link_rect.x + 2, centers[0][1]];
    assert!(beside[0] < rings[0].pos[0] as i32);
    move_to(&mut shell, beside);
    buffers.draw(&mut shell);
    assert!(shell.shown_address_preview.is_none());
    click_at(&mut shell, &mut buffers, beside[0], beside[1]);
    assert_eq!(read_file_route(&shell), "/");

    while shell.view(0).input.keyboard_focus != LINK {
        assert!(shell.move_keyboard_focus(false));
    }
    let frame = buffers.draw(&mut shell);
    let drawn = (buffers.primitives[..frame.primitive_count].iter())
        .filter(|prim| {
            rings
                .iter()
                .any(|ring| ring.pos == prim.pos && ring.border_color == prim.border_color)
        })
        .count();
    assert_eq!(drawn, rings.len());

    for &[x, y] in centers.iter().rev() {
        move_to(&mut shell, [x, y]);
        buffers.draw(&mut shell);
        let preview = shell.shown_address_preview.as_ref().expect("an address preview");
        assert!(preview.text.ends_with("/guide"), "{}", preview.text);
    }
    // Last pixel row of padding below the inline code inside the link (its focus ring sits 4 px outside the box).
    let solver = shell.view(0).solver();
    let is_code = |element: &UiElement| (element.font_size & FONT_MONO) != 0;
    let code = link + solver.elements()[link..].iter().position(is_code).unwrap();
    let mut code_rings = Vec::new();
    solver.for_each_focus_ring(code, view_rect, &mut |ring| code_rings.push(ring));
    let ring = code_rings[0];
    let under_code = [
        (ring.pos[0] + ring.size[0] / 2.0) as i32,
        (ring.pos[1] + ring.size[1] - 5.0) as i32,
    ];
    move_to(&mut shell, under_code);
    buffers.draw(&mut shell);
    assert!(shell.shown_address_preview.is_some());
    click_at(&mut shell, &mut buffers, under_code[0], under_code[1]);
    assert_eq!(read_file_route(&shell), "/guide");
}

// Catches a guest code block wrapping a long line at its box edge, or horizontal wheel scrolling failing to reach its end.
#[test]
fn the_wheel_reaches_the_end_of_a_long_code_line_in_a_sideways_box() {
    const CODE_BOX: u64 = id("code_box");
    let files = GuestFiles::write("sideways_code", 1);
    let mut shell = open_workspace_guest(&files, "paragraph");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let code_box = find_view_element(shell.view(0), CODE_BOX);
    let read_rects = |shell: &Shell| {
        let solver = shell.view(0).solver();
        [code_box, code_box + 1].map(|index| solver.node_rect(index))
    };
    let [block, code] = read_rects(&shell);
    let pad = i32::from(shell.view(0).solver().elements()[code_box].padding[1]);
    assert!(code.w > block.w);
    let pointer = [block.x + block.w - pad - 1, block.y + block.h / 2];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(pointer[0]), f64::from(pointer[1])));
    buffers.draw(&mut shell);
    for _ in 0..40 {
        shell.scroll(MouseScrollDelta::LineDelta(-1.0, 0.0), Instant::now());
    }
    buffers.draw(&mut shell);
    let [block, code] = read_rects(&shell);
    assert_eq!(code.x + code.w, block.x + block.w - pad);

    let mut fonts = HostFonts::with_empty_system();
    let solver = shell.view(0).solver();
    let hit = solver.find_text_pos_at(pointer[0], pointer[1], false, true, &mut fonts.metrics);
    let hit = hit.expect("the end of the long line under the pointer");
    let text = solver.element_text(hit.pos.element_index);
    assert_eq!(Some(hit.pos.byte_offset + 1), text.find('\n'), "{text}");
}

// Catches a guest heading, table role, or direction being rejected or misread by the Host, an `alt` text being
// rejected, a row side failing to align its child, or a `#fragment` failing to scroll to a heading.
#[test]
fn a_guest_shows_its_headings_table_roles_and_sides_and_opens_at_a_heading() {
    const WINDOW: [u32; 2] = [1280, 300];
    let files = GuestFiles::write("headings", 1);
    let mut shell = open_guest_at(&files, "paragraph", "/#table_title", WINDOW);
    let mut buffers = FrameBuffers::new();
    for _ in 0..2 {
        buffers.draw_at(&mut shell, WINDOW[0], WINDOW[1]);
    }
    let view_rect = shell.calculate_view_rects()[0];
    let view = shell.view(0);
    let solver = view.solver();
    let find = |name: &str| find_view_element(view, id(name));
    let read = |index: usize| {
        let UiElement {
            role, dir_level_side, ..
        } = solver.elements()[index];
        (role, dir_level_side)
    };
    assert_eq!(read(find("title")), (ROLE_HEADING, 1 << HEADING_LEVEL_SHIFT));
    let heading = find("table_title");
    assert_eq!(read(heading), (ROLE_HEADING, 2 << HEADING_LEVEL_SHIFT));
    let shown = solver.node_clip(heading);
    assert!(!shown.is_empty() && shown.max_y <= view_rect.max_y);
    assert!(view.read_root_scroll() > 0);

    let table = find("table");
    let [left, right] = [ALIGN_SIDE_LEFT, ALIGN_SIDE_RIGHT];
    let row = |role| [(role, 0), (ROLE_NONE, left), (ROLE_NONE, right)];
    let rows = [ROLE_HEADER_ROW, ROLE_NONE, ROLE_NONE].map(row).concat();
    assert_eq!(read(table), (ROLE_TABLE, 0));
    assert_eq!((table + 1..table + 10).map(read).collect::<Vec<_>>(), rows);

    let tools = find("tools");
    let [row, badge] = [tools, tools + 1].map(|index| solver.node_rect(index));
    assert_eq!(badge.x + badge.w, row.x + row.w);
    assert_eq!(badge.y - row.y, (row.h - badge.h) / 2);
    let icon = solver.node_rect(find("picture"));
    assert!(icon.w > 0 && icon.h > 0);
}

// Catches a guest table whose columns do not line up, whose first column does not take the rest of a wide window, or
// whose box does not scroll to the last column once the widest words do not fit, and a table that a person selects with
// the mouse and pastes as one column or with a cell that misses its tab.
#[test]
fn a_guest_table_fills_a_wide_window_copies_as_tabs_and_lines_and_scrolls_in_a_narrow_one() {
    let files = GuestFiles::write("guest_table", 1);
    let mut shell = open_guest_at(&files, "paragraph", "/#table_title", [1280, 800]);
    let mut buffers = FrameBuffers::new();
    let mut solve = |shell: &mut Shell, width: u32| {
        for _ in 0..2 {
            buffers.draw_at(shell, width, 800);
        }
        let view = shell.view(0);
        let [place, table] = ["table_box", "table"].map(|name| find_view_element(view, id(name)));
        let read = |index: usize| view.solver().node_rect(index);
        let rows = [0, 1, 2].map(|row| [1, 2, 3].map(|at| read(table + 3 * row + at)));
        (read(place), read(table), rows)
    };

    let (place, table, rows) = solve(&mut shell, 1280);
    assert_eq!(table.w, place.w);
    for [row, name, size] in rows {
        assert_eq!([row.w, name.x, size.x + size.w], [table.w, table.x, table.x + table.w]);
        assert_eq!([name.w, size.w], [rows[0][1].w, rows[0][2].w]);
        assert!(name.w > 1000 && size.w < 100);
        assert_eq!(row.h, rows[0][0].h);
    }
    let solver = shell.view(0).solver();
    let table = find_view_element(shell.view(0), id("table"));
    let [from, to] = [table + 2, table + 9].map(|index| solver.calculate_content_rect(index));
    let point = |x: i32, rect: ClipRect| PhysicalPosition::new(f64::from(x), f64::from(rect.min_y + 4));
    shell.apply_pointer_move(point(from.min_x, from));
    press_left(&mut shell);
    solve(&mut shell, 1280);
    shell.apply_pointer_move(point(to.max_x, to));
    solve(&mut shell, 1280);
    assert!(release_left(&mut shell));
    let copied = shell.collect_text_to_copy();
    let lines = "File\tSize\nnak.exe\t9 MB\nThe notes of every meeting.md\t2 KB";
    assert_eq!(copied.as_deref(), Some(lines));

    let (place, table, rows) = solve(&mut shell, 320);
    assert_eq!(table.w, place.w);
    assert!(rows[2][0].h > rows[0][0].h);

    let (place, table, rows) = solve(&mut shell, 120);
    let [_, name, size] = rows[2];
    assert!(table.w > place.w && size.x >= place.x + place.w - size.w);
    assert_eq!([name.x, size.x], [rows[0][1].x, rows[0][2].x]);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(place.x + 5), f64::from(place.y + 5)));
    for _ in 0..40 {
        shell.scroll(MouseScrollDelta::LineDelta(-1.0, 0.0), Instant::now());
    }
    let (place, table, [.., [_, _, size]]) = solve(&mut shell, 120);
    assert_eq!(size.x + size.w, place.x + place.w);
    assert!(table.x < place.x);
}

// Catches a drag past an edge of a field that scrolls nothing once the pointer rests, jumps to the caret on a
// pointer move, keeps asking for frames once the text reaches its end, or stops before the first or last byte
// is selected, for a text area that scrolls its lines and for a field of one line that scrolls sideways.
#[test]
fn a_field_drag_past_an_edge_scrolls_a_text_area_and_a_field_of_one_line_to_both_ends() {
    let lines = "a
b
c
d
e
f
g
h
i
j
k
l";
    let wide_line = "W".repeat(64);
    let one_line_field = item_id(FIELD_ID_NAME, 0);
    for (field, typed, axis) in [(NOTES, lines, 1), (one_line_field, wide_line.as_str(), 0)] {
        let files = GuestFiles::write("field_drag_scroll", 1);
        let mut shell = open_workspace_guest(&files, "showcase");
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        click_view_element(&mut shell, &mut buffers, field);
        shell.apply_ime(&Ime::Commit(typed.to_owned()));
        buffers.draw(&mut shell);
        let text = read_view_text(&shell, field).to_owned();
        let view = shell.view(0);
        let solver = view.solver();
        let rect = solver.node_rect(find_view_element(view, field));
        let max_scroll = solver.field_max_scroll()[axis];
        let read_scroll = |shell: &Shell| {
            let focus = read_field_edit(shell).to_focused_field(field);
            [focus.scroll_x, focus.scroll_y][axis]
        };
        let move_to = |shell: &mut Shell, [x, y]: [i32; 2]| {
            shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        };
        let mut at = Instant::now();
        let step = |shell: &mut Shell, buffers: &mut FrameBuffers, at: &mut Instant| {
            *at += MAX_AUTOSCROLL_STEP;
            shell.advance_autoscroll(*at);
            buffers.draw(shell);
        };
        let scroll_to_rest = |shell: &mut Shell, buffers: &mut FrameBuffers, at: &mut Instant| {
            let mut steps = 0;
            while shell.has_autoscrolled || shell.has_autoscroll_room() {
                assert!(steps < 100, "the field scroll never stops");
                steps += 1;
                step(shell, buffers, at);
            }
        };
        assert!(max_scroll > 0);
        assert_eq!(read_scroll(&shell), max_scroll);

        let past_first_click = 2 * i32::from(MULTI_CLICK_DISTANCE_PX);
        let middle = [rect.x + rect.w / 2 + past_first_click, rect.y + rect.h / 2];
        let mut before_start = middle;
        before_start[axis] = [rect.x, rect.y][axis] - 1;
        move_to(&mut shell, middle);
        press_left(&mut shell);
        move_to(&mut shell, before_start);
        assert!(shell.has_autoscroll_room());
        step(&mut shell, &mut buffers, &mut at);
        step(&mut shell, &mut buffers, &mut at);
        let step_px = (EDGE_SCROLL_SPEED_PER_PX * MAX_AUTOSCROLL_STEP.as_secs_f64()) as i32;
        assert_eq!(read_scroll(&shell), max_scroll - step_px);
        before_start[1 - axis] += 1;
        move_to(&mut shell, before_start);
        buffers.draw(&mut shell);
        assert_eq!(read_scroll(&shell), max_scroll - step_px);

        move_to(&mut shell, [rect.x - 4000, rect.y - 4000]);
        scroll_to_rest(&mut shell, &mut buffers, &mut at);
        let caret = read_field_edit(&shell).caret();
        assert_eq!((read_scroll(&shell), caret), (0, 0));

        move_to(&mut shell, [rect.x + rect.w + 4000, rect.y + rect.h + 4000]);
        scroll_to_rest(&mut shell, &mut buffers, &mut at);
        let edit = read_field_edit(&shell);
        assert_eq!((read_scroll(&shell), edit.caret()), (max_scroll, text.len()));
        let selected = edit.selected_text().unwrap();
        assert!(text.ends_with(selected));
    }
}

// Catches a press on a field while another field holds text the guest has not seen, which hands the text over in
// a render that clears the solve, so the pressed field keeps all of its text selected with no caret, or scrolls
// to the end of its text before the caret lands under the pointer.
#[test]
fn a_press_on_a_field_while_another_holds_unsent_text_places_the_caret_under_the_pointer() {
    let files = GuestFiles::write("press_past_unsent", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let first = item_id(FIELD_ID_NAME, 0);
    click_view_element(&mut shell, &mut buffers, NOTES);
    shell.apply_ime(&Ime::Commit("a\nb\nc\nd\ne\nf\ng\nh\ni\nj\nk\nl".to_owned()));
    click_view_element(&mut shell, &mut buffers, first);
    shell.apply_ime(&Ime::Commit("x".to_owned()));
    let view = shell.view(0);
    let notes = view.solver().node_rect(find_view_element(view, NOTES));
    let [x, y] = [notes.x + notes.w / 2, notes.y + 1];
    assert_eq!(view.solver().find_hot_id(x, y), NOTES);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    press_left(&mut shell);
    release_left(&mut shell);
    let edit = read_field_edit(&shell);
    assert_eq!((edit.caret(), edit.selected_text()), (1, None));
    assert_eq!(edit.to_focused_field(NOTES).scroll_y, 0);
    assert_eq!(read_view_text(&shell, first), "x");
}

// Catches a press right after an Enter handed the text over in a render outside the frame, which hits nothing in
// the frame that render left unsolved, so the guest gets a click on nothing and the pressed field gets no focus.
#[test]
fn a_press_before_the_frame_that_follows_an_enter_reaches_the_field_under_the_pointer() {
    let files = GuestFiles::write("press_after_enter", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let [first, second] = [0, 1].map(|index| item_id(FIELD_ID_NAME, index));
    click_view_element(&mut shell, &mut buffers, first);
    shell.apply_ime(&Ime::Commit("x".to_owned()));
    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let rect = view.solver().node_rect(find_view_element(view, second));
    let [x, y] = [rect.x + rect.w / 2, rect.y + rect.h / 2].map(f64::from);
    shell.apply_ime(&Ime::Commit("y".to_owned()));
    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    shell.apply_pointer_move(PhysicalPosition::new(x, y));
    press_left(&mut shell);
    release_left(&mut shell);
    let focused = shell.view(0).input.field_edit.as_ref();
    assert_eq!(focused.map(|field| field.id), Some(second));
    buffers.draw(&mut shell);
    assert_eq!(read_frame_clicked_id(&shell), second);
}

// Catches a named child of a card that takes the press of the card, and a pointer that moves from the card onto that child
// and asks for a frame after each solve, since the solve of a frame with a scroll container finds the element under the
// pointer in a second walk beside `find_hot_index`.
#[test]
fn a_named_child_of_a_card_in_a_scrolled_page_clicks_the_card_and_keeps_its_hover() {
    let files = GuestFiles::write("named_child_click", 1);
    let frame = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
            padding: [200, 8, 8, 8],
            ..UiElement::default()
        },
        UiElement {
            id: CARD,
            parent_index: 0,
            layout_flags: CONTAINER_COL,
            padding: [20; 4],
            a11y_flags: A11Y_TAKES_POINTER,
            ..UiElement::default()
        },
        UiElement {
            id: CARD_LABEL,
            parent_index: 1,
            width: 100,
            height: 30,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            width: 10,
            height: 2000,
            ..UiElement::default()
        },
    ];
    fs::write(&files.paths[0], build_static_frame_image(&frame, "")).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let solver = shell.view(0).solver();
    let [card, label] = [1, 2].map(|index| solver.node_rect(index));
    move_pointer(&mut shell, &mut buffers, card.x + 5, card.y + 5);
    let on_label = [label.x + label.w / 2, label.y + label.h / 2];
    assert!(!record_pointer_at(&mut shell, on_label));
    buffers.draw(&mut shell);
    assert!(!shell.has_hover_changed(shell.find_shell_hot_id()));
    press_left(&mut shell);
    let input = &shell.view(0).input;
    assert_eq!((input.pending_click, input.pressed_id), (Some(CARD), CARD));
    release_left(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(read_frame_clicked_id(&shell), CARD);
}

// Catches a press on a disabled control that clicks it or the card around it, paints it as pressed or takes the
// focus from a field, a press beside it that stops clicking the card, and a press on a disabled button of the
// bar that clicks it or reaches the View.
#[test]
fn a_press_on_a_disabled_control_clicks_nothing_and_a_press_beside_it_clicks_its_card() {
    let files = GuestFiles::write("disabled_press", 1);
    let mut shell = open_disabled_card(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, STATIC_FIELD);
    let view = shell.view(0);
    let [disabled, beside] = [2, 3].map(|index| view.solver().node_rect(index));
    let [x, y] = [disabled.x + disabled.w / 2, disabled.y + disabled.h / 2];
    assert_eq!(view.solver().find_hot_id(x, y), DISABLED_ID);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    let input = &shell.view(0).input;
    assert_eq!((input.pending_click, input.pressed_id), (None, 0));
    assert_eq!(input.field_edit.as_ref().map(|field| field.id), Some(STATIC_FIELD));
    release_left(&mut shell);
    let [x, y] = [beside.x + beside.w / 2, beside.y + beside.h / 2];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    let input = &shell.view(0).input;
    assert_eq!((input.pending_click, input.pressed_id), (Some(CARD), CARD));
    release_left(&mut shell);
    buffers.draw(&mut shell);
    let split = find_shell_rect(&shell, DISABLED_ID).expect("one pane leaves Split disabled");
    let [x, y] = [split.x + split.w / 2, split.y + split.h / 2];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    assert_eq!(shell.input.pressed_shell_id, 0);
    assert!(!shell.input.pending_shell_change);
    let input = &shell.view(0).input;
    assert_eq!((input.pending_click, input.pressed_id), (None, 0));
}

// Catches an Elements tab that prints the id of a disabled control as a hex number.
#[test]
fn the_elements_tab_reads_disabled_for_the_id_of_a_disabled_control() {
    let files = GuestFiles::write("disabled_inspected", 1);
    let mut shell = open_disabled_card(&files);
    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    shell.apply_shell_action(DevToolsTab::Elements.id(), 1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let disabled = view.solver().node_rect(2);
    let [x, y] = [disabled.x + disabled.w / 2, disabled.y + disabled.h / 2];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(&mut shell);
    let solver = &shell.shell_solver;
    let key = (0..solver.elements().len())
        .position(|index| solver.element_text(index) == "id")
        .expect("the Elements tab shows an id row");
    assert_eq!(solver.element_text(key + 1), "disabled");
}

// Catches an Elements tab that reads only the bit of an element, so the disabled control and a text input without the bit
// read as boxes the pointer passes through, or that reads a box as a target.
#[test]
fn the_elements_tab_reads_whether_the_element_under_the_pointer_takes_it() {
    let files = GuestFiles::write("pointer_inspected", 1);
    let mut shell = open_disabled_card(&files);
    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    shell.apply_shell_action(DevToolsTab::Elements.id(), 1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let solver = shell.view(0).solver();
    let [card, disabled, beside, field] = [1, 2, 3, 4].map(|index| solver.node_rect(index));
    let center = |rect: NodeRect| [rect.x + rect.w / 2, rect.y + rect.h / 2];
    let read_pointer_row = |shell: &mut Shell, buffers: &mut FrameBuffers, [x, y]: [i32; 2]| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(shell);
        let solver = &shell.shell_solver;
        let key = (0..solver.elements().len())
            .position(|index| solver.element_text(index) == "pointer")
            .expect("the Elements tab shows a pointer row");
        solver.element_text(key + 1).to_owned()
    };
    let cases = [
        ([card.x + 2, card.y + 2], "target"),
        (center(disabled), "target"),
        (center(field), "target"),
        (center(beside), "passes through"),
    ];
    for (point, expected) in cases {
        let row = read_pointer_row(&mut shell, &mut buffers, point);
        assert_eq!(row, expected, "{point:?}");
    }
}

// Catches a failed drop on another pane that carries the text typed for the active pane into the bar of the pane
// under the pointer.
#[test]
fn a_failed_drop_on_another_pane_leaves_no_typed_text_in_its_bar() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.address_edit_mut().unwrap().insert("typed");
    let missing = env::temp_dir().join(format!("nak-drop-{}-missing.nak", process::id()));
    drop_files(&mut shell, 300.0, 400.0, &[missing]);
    assert_eq!(shell.tab().active_view, 0);
    assert!(shell.tab().open_error.is_some());
    assert!(shell.address_edit().is_none());
}

// Catches a home page laid out under its bar, and an opened bar that moves the loaded View it covers and so
// hands the guest a new viewport.
#[test]
fn a_home_view_starts_below_its_bar_and_a_loaded_view_keeps_its_rect_when_the_bar_opens() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    frame.draw(&mut shell);
    let panes = shell.tab().calculate_pane_rects(shell.body_rect);
    let bar_h = i32::from(BAR_HEIGHT);
    let find_view_top = |shell: &Shell, index| shell.view(index).solver().node_rect(0).y;
    assert_eq!(find_view_top(&shell, 1), panes[1].min_y + bar_h);
    assert_eq!(find_view_top(&shell, 0), panes[0].min_y);

    shell.apply_shell_action(item_id(ADDRESS_ID_NAME, 0), 1280, 800);
    frame.draw(&mut shell);
    let address = find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).unwrap();
    assert!(address.y >= panes[0].min_y && address.y < panes[0].min_y + bar_h);
    assert_eq!(find_view_top(&shell, 0), panes[0].min_y);
}

// Catches a View with a banner whose bar stays hidden, because the banners cover the reveal zone and so the hover never opens it.
#[test]
fn a_view_with_a_banner_shows_its_bar() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    let missing = env::temp_dir().join(format!("nak-drop-{}-banner.nak", process::id()));
    drop_files(&mut shell, 640.0, 400.0, &[missing]);
    frame.draw(&mut shell);
    assert!(shell.tab().open_error.is_some());
    assert!(shell.address_edit().is_none() && shell.revealed_view.is_none());
    assert!(find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).is_some());
}

// Catches a banner whose 8 px margin takes the hits, so a press beside the banner never reaches the View.
#[test]
fn the_margin_beside_a_banner_belongs_to_the_view() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    let missing = env::temp_dir().join(format!("nak-drop-{}-margin.nak", process::id()));
    drop_files(&mut shell, 640.0, 400.0, &[missing]);
    frame.draw(&mut shell);
    let dismiss = find_shell_rect(&shell, DISMISS_OPEN_ERROR).unwrap();
    let beside_banner = PhysicalPosition::new(4.0, f64::from(dismiss.y + 4));
    shell.apply_pointer_move(beside_banner);
    assert_eq!(shell.find_pointer_view(shell.find_shell_hot_id()), Some(0));
}

// Catches a banner or a bar of a View that lets the pointer through to the View, so the text of the banner or a point of
// the bar between its controls hovers and presses the page beneath it.
#[test]
fn the_text_of_a_banner_and_a_point_of_a_view_bar_between_its_controls_keep_the_pointer_from_the_view() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    let mut frame = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    let missing = env::temp_dir().join(format!("nak-drop-{}-pointer.nak", process::id()));
    drop_files(&mut shell, 640.0, 400.0, &[missing]);
    frame.draw(&mut shell);
    let error = shell.tab().open_error.clone().expect("the drop shows an open error");
    let solver = &shell.shell_solver;
    let message = (0..solver.elements().len())
        .find(|&index| solver.element_text(index) == error.text())
        .map(|index| solver.node_rect(index))
        .expect("the banner shows the open error");
    let bar_index = (solver.elements().iter())
        .position(|element| element.id == VIEW_BAR)
        .expect("a View with a banner shows its bar");
    let bar = solver.node_rect(bar_index);
    let on_bar = (bar.x..bar.x + bar.w)
        .map(|x| [x, bar.y + 1])
        .find(|&[x, y]| solver.find_topmost_index_at(x, y) == Some(bar_index))
        .expect("the bar has a point between its controls");
    for [x, y] in [[message.x + 4, message.y + message.h / 2], on_bar] {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        let shell_hot_id = shell.find_shell_hot_id();
        assert_ne!(shell_hot_id, 0, "{x} {y}");
        assert_eq!(shell.find_pointer_view(shell_hot_id), None, "{x} {y}");
    }
}

// Catches a window bar that opens no pane bar, opens the bar of the pane beside the pointer, or keeps the first
// bar open once the pointer moves over the other pane.
#[test]
fn the_window_bar_reveals_the_bar_of_the_top_pane_under_the_pointer() {
    let mut shell = open_licenses_panes(1);
    let mut frame = FrameBuffers::new();
    frame.draw(&mut shell);

    shell.apply_pointer_move(PhysicalPosition::new(900.0, 10.0));
    assert_eq!(shell.revealed_view, Some(1));
    frame.draw(&mut shell);
    assert!(find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 1)).is_some());

    assert!(shell.apply_pointer_move(PhysicalPosition::new(300.0, 10.0)));
    assert_eq!(shell.revealed_view, Some(0));
    frame.draw(&mut shell);
    assert!(find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).is_some());
    assert!(find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 1)).is_none());
}

// Catches a bar opened from the window bar that closes as the pointer moves down into it, or stays open once the
// pointer is below its 36 px.
#[test]
fn a_bar_opened_from_the_window_bar_stays_while_the_pointer_moves_down_into_it() {
    let mut shell = open_licenses_panes(1);
    let mut frame = FrameBuffers::new();
    frame.draw(&mut shell);
    let top = f64::from(shell.body_rect.min_y);
    shell.apply_pointer_move(PhysicalPosition::new(300.0, 10.0));
    frame.draw(&mut shell);

    shell.apply_pointer_move(PhysicalPosition::new(300.0, top + 30.0));
    assert_eq!(shell.revealed_view, Some(0));
    shell.apply_pointer_move(PhysicalPosition::new(300.0, top + 40.0));
    assert_eq!(shell.revealed_view, None);
}

// Catches a window bar that reveals the bar of a lower pane of the grid, which sits a whole pane away from the pointer.
#[test]
fn the_window_bar_reveals_only_the_top_row_of_a_grid() {
    let mut shell = open_licenses_panes(3);
    let mut frame = FrameBuffers::new();
    frame.draw(&mut shell);
    for (pointer_x, top_pane) in [(300.0, 0), (900.0, 1)] {
        shell.apply_pointer_move(PhysicalPosition::new(pointer_x, 10.0));
        assert_eq!(shell.revealed_view, Some(top_pane));
    }
}

// Catches a reveal that starts under the open menu dropdown.
#[test]
fn the_window_bar_reveals_nothing_while_the_menu_is_open() {
    let mut shell = open_licenses_panes(1);
    let mut frame = FrameBuffers::new();
    shell.apply_shell_action(MENU, 1280, 800);
    frame.draw(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(900.0, 10.0));
    assert_eq!(shell.revealed_view, None);
}

// Catches a middle click that closes the active tab where the pointer is on another tab, moves the active tab off the one in use,
// or closes a tab from a press on a View.
#[test]
fn a_middle_click_on_a_tab_closes_that_tab_and_on_a_view_closes_nothing() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let mut frame = FrameBuffers::new();
    for _ in 0..2 {
        shell.apply_shell_action(NEW_TAB, 1280, 800);
    }
    frame.draw(&mut shell);
    let tab_rect = find_shell_rect(&shell, item_id(TAB_ID_NAME, 0)).unwrap();
    let on_tab = PhysicalPosition::new(f64::from(tab_rect.x + 10), f64::from(tab_rect.y + 10));
    shell.apply_pointer_move(on_tab);
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
    let serials: Vec<u32> = shell.tabs.iter().map(|tab| tab.serial).collect();
    assert_eq!(serials, [1, 2]);
    assert_eq!(shell.tab().serial, 2);

    shell.close_address_edit();
    frame.draw(&mut shell);
    shell.apply_pointer_move(find_view_margin(&shell));
    shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800);
    assert_eq!(shell.tabs.len(), 2);
}

// Catches a previous-tab shortcut that steps forward, or stops at the first tab where it should wrap to the last.
#[test]
fn the_previous_tab_shortcut_steps_back_and_wraps_to_the_last_tab() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    for _ in 0..2 {
        shell.apply_shell_action(NEW_TAB, 1280, 800);
    }
    shell.apply_shell_action(item_id(TAB_ID_NAME, 1), 1280, 800);
    let previous = shell.pick_cycled_tab_id(true);
    shell.apply_shell_action(previous, 1280, 800);
    assert_eq!(shell.active, 0);
    let previous = shell.pick_cycled_tab_id(true);
    shell.apply_shell_action(previous, 1280, 800);
    assert_eq!(shell.active, 2);
}

// Catches a new View, a layout change or a switch that replaces the running guest, a previous layout or View
// that steps forward, a copy that opens a fifth View, changes the View it copies or ignores the typed address,
// and a Ctrl+W that closes a View other than the active one, takes two presses for a tab of one View, or exits
// from a guest before it goes home.
#[test]
fn the_view_keys_leave_the_guest_running_and_ctrl_w_closes_views_then_tabs_then_goes_home() {
    let files = GuestFiles::write("view_keys", 2);
    let [guest, typed] = [files.address(0), files.address(1)];
    let home = HostPage::Home.address();
    let apply = |shell: &mut Shell, id: u64| shell.apply_shell_action(id, 1280, 800);
    let close_active_view = |shell: &mut Shell| {
        let close = item_id(VIEW_CLOSE_ID_NAME, shell.tab().active_view as u32);
        shell.apply_shell_action(close, 1280, 800)
    };
    let read_rects = |shell: &Shell| shell.tab().calculate_pane_rects(shell.body_rect);
    let read_guest_frame = |shell: &Shell| shell.view(0).read_guest_frame_context();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let guest_frame = read_guest_frame(&shell);

    apply(&mut shell, NEW_VIEW);
    apply(&mut shell, NEW_VIEW);
    let left_main = read_rects(&shell);
    apply(&mut shell, SPLIT);
    let right_main = read_rects(&shell);
    apply(&mut shell, PREVIOUS_SPLIT);
    assert_eq!(read_rects(&shell), left_main);
    apply(&mut shell, PREVIOUS_SPLIT);
    assert_ne!(read_rects(&shell), right_main);
    apply(&mut shell, item_id(SELECT_VIEW_ID_NAME, 0));
    let previous = shell.pick_cycled_view_id(true);
    apply(&mut shell, previous);
    assert_eq!(shell.tab().active_view, 2);
    let next = shell.pick_cycled_view_id(false);
    apply(&mut shell, next);
    assert_eq!(shell.tab().active_view, 0);

    apply(&mut shell, OPEN_IN_NEW_VIEW);
    apply(&mut shell, OPEN_IN_NEW_VIEW);
    assert_eq!(collect_addresses(&shell), [guest, home, home, guest]);
    assert_eq!(read_guest_frame(&shell), guest_frame);
    apply(&mut shell, item_id(ADDRESS_ID_NAME, 1));
    shell.address_edit_mut().unwrap().insert(typed);
    apply(&mut shell, OPEN_IN_NEW_TAB);
    assert_eq!(collect_addresses(&shell), [typed]);
    assert_eq!(shell.tabs[0].views[1].format_address(), home);
    assert!(shell.tabs[0].views[1].address_draft.is_none());
    apply(&mut shell, item_id(ADDRESS_ID_NAME, 0));
    shell.address_edit_mut().unwrap().insert(guest);
    apply(&mut shell, OPEN_IN_NEW_VIEW);
    assert_eq!(collect_addresses(&shell), [typed, guest]);
    apply(&mut shell, OPEN_IN_NEW_TAB);
    assert_eq!(collect_addresses(&shell), [guest]);

    close_active_view(&mut shell);
    assert_eq!(collect_addresses(&shell), [typed, guest]);
    close_active_view(&mut shell);
    assert_eq!(collect_addresses(&shell), [typed]);
    close_active_view(&mut shell);
    assert_eq!(shell.tabs.len(), 1);
    for _ in 0..3 {
        close_active_view(&mut shell);
    }
    assert_eq!(collect_addresses(&shell), [guest]);
    close_active_view(&mut shell);
    assert_eq!(collect_addresses(&shell), [home]);
    assert!(!shell.exit_requested);
    close_active_view(&mut shell);
    assert!(shell.exit_requested);
}

// Catches a redraw request that the shell ignores while no input arrives, and a guest that keeps running after it stops asking.
#[test]
fn an_animating_guest_runs_every_frame_without_input_and_sleeps_once_it_stops_asking() {
    let files = GuestFiles::write("animate", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert!(!shell.has_redraw_request());

    click_view_element(&mut shell, &mut buffers, ANIMATE);
    assert!(shell.has_redraw_request());
    let mut permilles = Vec::new();
    for _ in 0..2 {
        advance_shell_clock(&mut shell, ANIMATION_STEP);
        shell.devtools.timings.guest_instructions = 0;
        buffers.draw(&mut shell);
        assert!(shell.devtools.timings.guest_instructions > 0);
        assert!(shell.has_redraw_request());
        permilles.push(read_progress_permille(shell.view(0)));
    }
    assert_ne!(permilles[0], permilles[1]);

    click_view_element(&mut shell, &mut buffers, ANIMATE);
    assert!(!shell.has_redraw_request());
    advance_shell_clock(&mut shell, ANIMATION_STEP);
    shell.devtools.timings.guest_instructions = 0;
    buffers.draw(&mut shell);
    assert_eq!(shell.devtools.timings.guest_instructions, 0);
}

// Catches a redraw request that runs a guest behind another tab, and a guest that stays asleep when its tab comes back.
#[test]
fn an_animating_guest_sleeps_behind_another_tab_and_runs_again_when_its_tab_comes_back() {
    let files = GuestFiles::write("animate_tab", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, ANIMATE);
    assert!(shell.has_redraw_request());

    shell.apply_shell_action(NEW_TAB, 1280, 800);
    assert!(!shell.has_redraw_request());
    let permille = read_progress_permille(&shell.tabs[0].views[0]);
    for _ in 0..2 {
        advance_shell_clock(&mut shell, ANIMATION_STEP);
        buffers.draw(&mut shell);
        wait_for_arrivals(&mut shell);
        assert_eq!(read_progress_permille(&shell.tabs[0].views[0]), permille);
    }

    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    assert!(shell.has_redraw_request());
    advance_shell_clock(&mut shell, ANIMATION_STEP);
    buffers.draw(&mut shell);
    assert_ne!(read_progress_permille(shell.view(0)), permille);
}

// Catches a redraw request from the opening frame that runs the guest again before that frame was ever solved,
// which throws the opening render away and counts it toward the throttle, at startup and on Reload.
#[test]
fn a_guest_that_asks_for_redraw_from_its_first_frame_runs_once_before_its_opening_frame_is_drawn() {
    let files = GuestFiles::write("redraw_opening", 1);
    fs::write(
        &files.paths[0],
        counted_output_loop_image(HOT_LOOP_ITERATIONS, FRAME_OUTPUT_REQUEST_REDRAW),
    )
    .unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.started = Instant::now() + CLOCK_MARGIN;
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    for reload in [false, true] {
        if reload {
            shell.reload_view(0, 1280, 800);
            shell.wait_for_job_out(0);
        }
        shell.devtools.timings.guest_instructions = 0;
        buffers.draw(&mut shell);
        assert_eq!(shell.devtools.timings.guest_instructions, 0);
        for _ in 0..2 {
            buffers.draw(&mut shell);
            assert!(shell.view(0).is_running());
        }
        buffers.draw(&mut shell);
        assert!(!shell.view(0).is_running());
        assert!(!shell.has_redraw_request());
    }
}

// Catches a redraw time that runs the guest before the clock reaches it or never after, a flag that waits for
// the time written beside it, a pane waiting for its time that stops pacing the present or asks for a frame, and
// a guest woken for its time that sees a clock below it.
#[test]
fn a_guest_runs_once_the_clock_reaches_its_redraw_time_or_in_the_next_frame_with_the_flag_beside_it() {
    let files = GuestFiles::write("redraw_time", 1);
    for output_flags in [0, FRAME_OUTPUT_REQUEST_REDRAW] {
        let mut buffers = FrameBuffers::new();
        let mut shell = open_timed_redraw_guest(&files, output_flags, &mut buffers);
        let has_flag = output_flags != 0;
        assert!(shell.paces_redraw());
        assert_eq!(shell.has_redraw_request(), has_flag);
        assert_eq!(buffers.draw_and_detect_render(&mut shell), has_flag);

        shell.started = Instant::now() - REDRAW_WAKE;
        assert!(shell.has_redraw_request());
        assert!(buffers.draw_and_detect_render(&mut shell));
        let context = shell.view(0).read_guest_frame_context();
        assert!(context.timestamp_us >= REDRAW_AT_US);
    }
}

// Catches a redraw time that outlives the frame a guest wrote after an input, so a guest that dropped its time
// still runs at the old one and keeps pacing the present.
#[test]
fn an_input_before_the_redraw_time_runs_the_guest_and_the_time_of_its_new_frame_counts() {
    let files = GuestFiles::write("redraw_input", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_timed_redraw_guest(&files, 0, &mut buffers);
    shell.view_mut(0).replace_guest_instance(&counted_loop_image(1));
    shell.view_mut(0).input.pending_click = Some(0);
    assert!(buffers.draw_and_detect_render(&mut shell));

    shell.started = Instant::now() - REDRAW_WAKE;
    assert!(!shell.paces_redraw() && !shell.has_redraw_request());
    assert!(!buffers.draw_and_detect_render(&mut shell));
}

// Catches a redraw time that wakes the loop on every turn once it has passed, so a minimized window spins, a
// time that never wakes it or wakes it a millisecond before the guest would see its time, and a wake while
// the job of the pane is out.
#[test]
fn a_redraw_time_wakes_the_loop_once_at_its_first_millisecond_and_never_while_the_job_is_out() {
    let files = GuestFiles::write("redraw_wake", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_timed_redraw_guest(&files, 0, &mut buffers);
    let wake = shell.started + REDRAW_WAKE;
    assert_eq!(shell.find_next_deadline(), Some(wake));
    assert!(!shell.advance_deadlines(wake - Duration::from_millis(1)));
    assert!(shell.advance_deadlines(wake));
    assert!(!shell.advance_deadlines(wake));
    assert_eq!(shell.find_next_deadline(), None);

    let later = build_timed_redraw_image(0, LATER_REDRAW_AT_US);
    shell.view_mut(0).replace_guest_instance(&later);
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw(&mut shell);
    let later_wake = shell.started + LATER_REDRAW_WAKE;
    assert_eq!(shell.find_next_deadline(), Some(later_wake));
    let slow = build_slow_timed_redraw_image(SLOW_RENDER_ITERATIONS, LATER_REDRAW_AT_US);
    shell.view_mut(0).replace_guest_instance(&slow);
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    assert!(shell.view(0).is_in_flight());
    assert_eq!(shell.find_next_deadline(), None);
    assert!(!shell.advance_deadlines(later_wake));
}

// Catches a click that gives the keys to a guest that never asked for them, an entering click that reaches the guest as
// clicked_id or starts a text selection, a click inside the capture that reaches the guest as clicked_id, keys that
// reach the pane beside the captured one, a key or a mouse button that never reaches the guest or stays held after its
// release, and an entry that leaves the guest without the capture bit until a key goes down.
#[test]
fn a_click_gives_the_keys_only_to_a_guest_that_asks_and_every_key_and_button_reaches_it() {
    let files = GuestFiles::write("capture_entry", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    click_at(&mut shell, &mut buffers, 640, 400);
    assert!(shell.capture().is_none());

    let mut shell = open_workspace_guest(&files, "keys");
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(
        1,
        View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, INPUT_LINE);
    assert!(shell.capture().is_some());
    assert!(shell.view(0).input.selection.is_none());
    assert_eq!(read_frame_clicked_id(&shell), 0);
    assert_eq!(read_shown_input(shell.view(0)), ShownInput::new_captured(&[], 0));

    press_left(&mut shell);
    apply_key(&mut shell, KeyCode::KeyW, true);
    buffers.draw(&mut shell);
    assert_eq!(
        read_shown_input(shell.view(0)),
        ShownInput::new_captured(&[key::W], POINTER_BUTTON_PRIMARY)
    );
    assert_eq!(read_frame_clicked_id(&shell), 0);
    assert_eq!(read_shown_input(shell.view(1)), ShownInput::default());
    apply_key(&mut shell, KeyCode::Space, true);
    assert!(release_left(&mut shell));
    apply_key(&mut shell, KeyCode::ArrowUp, true);
    apply_key(&mut shell, KeyCode::KeyW, false);
    assert!(shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800));
    buffers.draw(&mut shell);
    assert_eq!(
        read_shown_input(shell.view(0)),
        ShownInput::new_captured(&[key::SPACE, key::ARROW_UP], POINTER_BUTTON_SECONDARY)
    );
    for is_pressed in [true, false] {
        shell.apply_mouse_button(MouseButton::Middle, is_pressed, Instant::now(), 1280, 800);
    }
    buffers.draw(&mut shell);
    let buttons: Vec<u8> = (shell.view(0).read_guest_events().iter())
        .filter_map(|sent| sent.event.pointer())
        .map(|pointer| pointer.button)
        .collect();
    assert_eq!(buttons, [POINTER_BUTTON_MIDDLE; 2]);
    shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
    apply_key(&mut shell, KeyCode::ArrowUp, false);
    assert!(!apply_key(&mut shell, KeyCode::KeyS, false));
    buffers.draw(&mut shell);
    assert_eq!(
        read_shown_input(shell.view(0)),
        ShownInput::new_captured(&[key::SPACE], 0)
    );
}

// Catches an Enter that takes the keys from a pane that never asked for them, from a focused control or under the open
// menu, a repeat of that Enter that reaches the guest with no press, and a lock with no point inside the pane when the
// capture has no pointer, or with one when a click started it.
#[test]
fn enter_captures_a_pane_that_asked_with_nothing_in_focus_and_its_repeat_never_reaches_the_guest() {
    let files = GuestFiles::write("capture_by_enter", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    assert!(!shell.can_capture_by_enter());

    let mut shell = open_workspace_guest(&files, "keys");
    buffers.draw(&mut shell);
    shell.open_popover = Some(ShellPopover::Menu);
    assert!(!shell.can_capture_by_enter());
    shell.open_popover = None;
    shell.view_mut(0).set_keyboard_focus(INPUT_LINE);
    assert!(!shell.can_capture_by_enter());
    shell.view_mut(0).set_keyboard_focus(0);
    assert!(shell.can_capture_by_enter());

    shell.capture_view(0);
    let pointer = shell.find_pointer_for_lock().unwrap();
    assert!(shell.calculate_view_rects()[0].contains(pointer.x, pointer.y));
    let key = PhysicalKey::Code(KeyCode::Enter);
    let logical_key = Key::Named(NamedKey::Enter);
    assert!(!shell.apply_captured_key(key, &logical_key, None, true, true, Instant::now()));
    buffers.draw(&mut shell);
    assert_eq!(read_shown_input(shell.view(0)), ShownInput::new_captured(&[], 0));
    assert!(shell.view(0).read_guest_events().is_empty());

    let shell = open_captured_keys(&files, &mut buffers);
    assert_eq!(shell.find_pointer_for_lock(), None);
}

// Catches a way out of the capture that leaves the keys with the guest or leaves its last keys held in the guest, a
// file drop that keeps the capture or lands away from its drop point, a short Esc that ends the capture or never
// reaches the guest, and a press right after the Esc that finds no pointer.
#[test]
fn every_way_out_of_the_capture_runs_the_guest_once_more_with_no_button_held() {
    let files = GuestFiles::write("capture_exits", 1);
    let mut buffers = FrameBuffers::new();

    let mut shell = open_captured_keys(&files, &mut buffers);
    apply_key(&mut shell, KeyCode::Escape, true);
    let deadline = shell.find_next_deadline().unwrap();
    assert!(!shell.advance_deadlines(deadline - Duration::from_millis(1)));
    buffers.draw(&mut shell);
    assert_eq!(
        read_shown_input(shell.view(0)),
        ShownInput::new_captured(&[key::W, key::ESCAPE], 0)
    );
    apply_key(&mut shell, KeyCode::Escape, false);
    assert!(!shell.advance_deadlines(deadline));
    assert!(shell.capture().is_some());
    apply_key(&mut shell, KeyCode::Escape, true);
    let deadline = shell.find_next_deadline().unwrap();
    assert!(shell.advance_deadlines(deadline));
    assert_keys_released(&mut shell, &mut buffers);

    press_left(&mut shell);
    assert!(shell.capture().is_some());

    let mut shell = open_captured_keys(&files, &mut buffers);
    assert!(shell.apply_focus_loss());
    assert_keys_released(&mut shell, &mut buffers);

    let mut shell = open_captured_keys(&files, &mut buffers);
    drop_files(&mut shell, 640.0, f64::from(BAR_HEIGHT / 2), &files.paths[..1]);
    assert!(shell.capture().is_none());
    assert_eq!(shell.tabs.len(), 3);
    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    assert_keys_released(&mut shell, &mut buffers);

    let mut shell = open_captured_keys(&files, &mut buffers);
    drop_files(&mut shell, 960.0, 400.0, &[files.directory.join("missing.nak")]);
    assert_keys_released(&mut shell, &mut buffers);
}

// Catches a key pressed after the guest dropped the capture that reaches it with the capture bit, because the frame
// that adopts its late job renders it again before the capture ends, a key that the end of the capture loses, and a
// guest that drops the capture and asks for no frame, which never sees the capture end or its keys let go.
#[test]
fn a_guest_that_drops_the_capture_gets_one_frame_that_ends_it_with_its_keys_let_go() {
    let files = GuestFiles::write("capture_dropped", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_captured_keys(&files, &mut buffers);
    let drops_capture = counted_output_loop_image(1, 0);
    shell.view_mut(0).replace_guest_instance(&drops_capture);
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    assert!(wait_for_arrivals(&mut shell));
    assert!(apply_key(&mut shell, KeyCode::KeyS, true));
    buffers.draw(&mut shell);
    assert!(!shell.view(0).is_in_flight());
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.scancodes_down, scancode_bits(&[key::W]));
    assert!(shell.capture().is_none() && shell.has_redraw_request());
    buffers.draw(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.input_flags, 0);
    assert_eq!(context.scancodes_down, [0; 4]);
    let kinds: Vec<_> = (shell.view(0).read_guest_events().iter())
        .map(|sent| sent.event.kind)
        .collect();
    assert_eq!(kinds, [EVENT_KEY_DOWN, EVENT_KEY_UP, EVENT_KEY_UP]);
    assert!(!shell.has_redraw_request());
}

// Catches a press on another pane, on the bar or on a tab that ends the capture or reaches the shell, and a hover that the shell
// lights under the hidden pointer when F12 opens the DevTools over the point of entry.
#[test]
fn presses_and_moves_anywhere_in_the_window_stay_with_the_captured_guest() {
    let files = GuestFiles::write("capture_presses", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_captured_keys(&files, &mut buffers);
    let tab_rect = find_shell_rect(&shell, item_id(TAB_ID_NAME, shell.tabs[1].serial)).unwrap();
    let [x, y] = [tab_rect.x + tab_rect.w / 2, tab_rect.y + tab_rect.h / 2];
    assert!(!shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y))));
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
    assert!(shell.apply_mouse_button(MouseButton::Middle, false, Instant::now(), 1280, 800));
    click_at(&mut shell, &mut buffers, 960, 400);
    click_at(&mut shell, &mut buffers, 640, i32::from(BAR_HEIGHT / 2));
    buffers.draw(&mut shell);
    assert!(shell.capture().is_some());
    assert_eq!(shell.tabs.len(), 2);
    assert_eq!(read_shown_input(shell.view(0)), ShownInput::new_captured(&[key::W], 0));

    let mut shell = open_workspace_guest(&files, "keys");
    buffers.draw(&mut shell);
    click_at(&mut shell, &mut buffers, 1000, 600);
    assert!(shell.capture().is_some());
    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(shell.shell_hot_id, 0);
}

// Catches motion that reaches the guest twice or never, a fraction of a sixteenth of a count that is lost, a frame
// requested for every raw event, motion past the i32 range that wraps, motion that reaches a guest without the capture,
// a pointer that moves away from the point where it was locked, and an exit that gives back no pointer or one that left
// the window.
#[test]
fn the_mouse_motion_reaches_the_captured_guest_once_in_sixteenths_of_a_count() {
    let files = GuestFiles::write("capture_motion", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_captured_keys(&files, &mut buffers);
    let rect = shell.calculate_view_rects()[0];
    let entry = [320 - rect.min_x, 400 - rect.min_y];
    assert!(shell.record_mouse_motion(3.5, -2.0));
    assert!(!shell.record_mouse_motion(1.03125, 0.0));
    buffers.draw(&mut shell);
    assert_eq!(read_frame_motion(&shell), entry.map(|axis| axis as i16));
    let moves = read_pointer_moves(&shell);
    assert_eq!(moves, [[entry[0] * 16, entry[1] * 16, 72, -32]]);
    assert!(shell.record_mouse_motion(0.03125, 0.0));
    apply_key(&mut shell, KeyCode::KeyS, true);
    buffers.draw(&mut shell);
    assert_eq!(read_pointer_moves(&shell), [[entry[0] * 16, entry[1] * 16, 1, 0]]);
    assert!(shell.record_mouse_motion(1.0, 0.0));
    assert!(!shell.record_mouse_motion(1e12, 0.0));
    buffers.draw(&mut shell);
    assert_eq!(read_pointer_moves(&shell)[0][2], i32::MAX);

    assert!(shell.apply_focus_loss());
    assert!(!shell.record_mouse_motion(5.0, 5.0));
    buffers.draw(&mut shell);
    assert_eq!(read_frame_motion(&shell), entry.map(|axis| axis as i16));
    assert!(read_pointer_moves(&shell).is_empty());

    let mut shell = open_captured_keys(&files, &mut buffers);
    assert!(!shell.record_pointer_left());
    assert!(shell.apply_focus_loss());
    buffers.draw(&mut shell);
    assert_eq!(read_frame_motion(&shell), [NO_POINTER, NO_POINTER]);
}

// Catches a press on a draggable handle that starts a text selection, a cursor that changes as the pointer leaves the
// handle, a move that waits for a later render to reach the guest, and a drag that a release or a focus loss leaves
// running or ends with no cancel the guest sees.
#[test]
fn a_drag_of_a_fluid_handle_wakes_the_guest_on_each_move_and_keeps_the_cursor_of_the_handle() {
    let files = GuestFiles::write("guest_drag", 1);
    let mut shell = open_workspace_guest(&files, "fluid");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let find_grip = |shell: &Shell| {
        let view = shell.view(0);
        let grip = find_view_element(view, id("sidebar_grip"));
        view.solver().node_rect(grip)
    };
    let point_at_grip = |shell: &mut Shell| {
        let grip = find_grip(shell);
        let [x, y] = [grip.x + grip.w / 2, grip.y + grip.h / 2];
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        [x, y]
    };
    let grip = find_grip(&shell);
    let [x, y] = point_at_grip(&mut shell);
    assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::ColResize);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    for step in 1..=3 {
        let moved_x = x + 40 * step;
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(moved_x), f64::from(y)));
        assert!(shell.view(0).has_unsent_events());
        assert_eq!(buffers.draw(&mut shell).cursor, CursorIcon::ColResize);
        assert_eq!(find_grip(&shell).x, grip.x + 40 * step);
    }
    assert!(shell.view(0).input.selection.is_none());
    release_left(&mut shell);
    buffers.draw(&mut shell);
    assert!(!matches!(shell.mode, Mode::Dragging(_)));

    point_at_grip(&mut shell);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    assert!(shell.apply_focus_loss());
    assert!(shell.view(0).has_unsent_events());
    assert!(!matches!(shell.mode, Mode::Dragging(_)));
}

// Catches a drawer panel that lets a press between its controls through to its backdrop, whose click closes the drawer.
#[test]
fn a_press_inside_the_drawer_of_fluid_between_its_controls_keeps_the_drawer_open() {
    let files = GuestFiles::write("drawer_press", 1);
    let mut shell = open_workspace_guest(&files, "fluid");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let drawer_backdrop = id("drawer_backdrop");
    click_view_element(&mut shell, &mut buffers, id("open_drawer"));
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let solver = view.solver();
    let panel = find_view_element(view, drawer_backdrop) + 1;
    let rect = solver.node_rect(panel);
    let [x, y] = (rect.y..rect.y + rect.h)
        .rev()
        .step_by(4)
        .flat_map(|y| (rect.x..rect.x + rect.w).step_by(4).map(move |x| [x, y]))
        .find(|&[x, y]| solver.find_topmost_index_at(x, y) == Some(panel))
        .expect("the drawer panel has a point between its controls");
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    assert_eq!(shell.find_pointer_view(shell.find_shell_hot_id()), Some(0));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    release_left(&mut shell);
    buffers.draw(&mut shell);
    let elements = shell.view(0).solver().elements();
    assert!(elements.iter().any(|element| element.id == drawer_backdrop));
}

// Catches a turn of the wheel lost or sent twice, a fraction of a line that is lost, a sign that scrolls the wrong way,
// a touchpad scroll that reaches the guest in lines, and a turn that keeps the frames coming once it was sent.
#[test]
fn every_turn_of_the_wheel_reaches_the_captured_guest_in_sixteenths_of_its_unit() {
    let files = GuestFiles::write("capture_wheel", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_captured_keys(&files, &mut buffers);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -2.0), Instant::now()));
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 0.5), Instant::now()));
    let swipe = PhysicalPosition::new(0.0, 10.5);
    assert!(shell.scroll(MouseScrollDelta::PixelDelta(swipe), Instant::now()));
    assert!(shell.has_redraw_request());
    buffers.draw(&mut shell);
    let wheels: Vec<_> = (shell.view(0).read_guest_events().iter())
        .filter_map(|sent| sent.event.wheel())
        .map(|wheel| [wheel.delta_y_subpx, i32::from(wheel.unit)])
        .collect();
    let [line, pixel] = [WHEEL_UNIT_LINE, WHEEL_UNIT_PIXEL].map(i32::from);
    assert_eq!(wheels, [[32, line], [-8, line], [-168, pixel]]);
    assert!(!shell.has_redraw_request());
}

// Catches typed text cut inside a character, text that waits past the render after it, a key that loses its text or its
// text that loses the key, and a queue that keeps waking the guest once it is empty.
#[test]
fn typed_text_reaches_a_captured_guest_whole_with_its_key() {
    let files = GuestFiles::write("capture_typed", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_captured_keys(&files, &mut buffers);
    let typed = format!("a{}", "αβγδεζηθικλμνξοπρστυ");
    let key = Key::Character("a".into());
    let key_a = PhysicalKey::Code(KeyCode::KeyA);
    assert!(shell.apply_captured_key(key_a, &key, Some(&typed), true, false, Instant::now()));
    assert!(shell.has_redraw_request());
    buffers.draw(&mut shell);
    let events = shell.view(0).read_guest_events();
    let key_down = events[0].event.key().unwrap();
    assert_eq!(events[0].event.kind, EVENT_KEY_DOWN);
    assert_eq!(
        [key_down.scancode, key_down.logical_key as u16],
        [key::A.into(), 'a' as u16]
    );
    assert_eq!(events[1].event.kind, EVENT_TEXT_COMMITTED);
    assert_eq!(events[1].text, typed);
    assert!(!shell.has_redraw_request());
}

// Catches a capture that outlives its guest once the guest stops running, which keeps the hint on the bar and
// the keys away from the shell.
#[test]
fn the_capture_ends_once_its_guest_is_throttled() {
    let files = GuestFiles::write("capture_throttle", 1);
    let output_flags = FRAME_OUTPUT_REQUEST_CAPTURE | FRAME_OUTPUT_REQUEST_REDRAW;
    fs::write(
        &files.paths[0],
        counted_output_loop_image(HOT_LOOP_ITERATIONS, output_flags),
    )
    .unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.started = Instant::now() + CLOCK_MARGIN;
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    click_at(&mut shell, &mut buffers, 640, 400);
    assert!(shell.capture().is_some());
    for _ in 0..2 {
        buffers.draw(&mut shell);
    }
    assert!(!shell.view(0).is_running());
    assert!(shell.capture().is_none());
}

// Catches a click on a View that has stopped which stays on the View and reaches the guest once Resume lets it run again.
#[test]
fn a_click_on_a_throttled_view_does_not_reach_its_guest_after_resume() {
    let files = GuestFiles::write("throttled_click", 1);
    fs::write(&files.paths[0], counted_loop_image(HOT_LOOP_ITERATIONS)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.started = Instant::now() + CLOCK_MARGIN;
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    for _ in 0..3 {
        click_at(&mut shell, &mut buffers, 640, 400);
    }
    assert!(!shell.view(0).is_running());
    click_at(&mut shell, &mut buffers, 640, 400);
    shell.view_mut(0).resume();
    shell.devtools.timings.guest_instructions = 0;
    buffers.draw(&mut shell);
    assert!(shell.view(0).is_running());
    assert_eq!(shell.devtools.timings.guest_instructions, 0);
}

// Catches a stopped View whose hot_id stays where it was when the guest stopped, or that a copy of its kept
// solve takes from an earlier pointer, so every pointer move over another element of its last frame
// asks for a frame.
#[test]
fn a_pointer_that_moves_inside_an_element_of_a_stopped_pane_asks_for_no_frame() {
    let files = GuestFiles::write("stopped_hover", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let solver = view.solver();
    let [x, y] = (0..solver.elements().len())
        .map(|index| solver.node_rect(index))
        .map(|rect| [rect.x + rect.w / 2, rect.y + rect.h / 2])
        .find(|&[x, y]| y > 400 && view.solver().find_hot_id(x, y) != 0)
        .expect("the showcase shows a target with an id below its banner");
    let view = shell.view_mut(0);
    view.replace_guest_instance(&build_panic_image());
    view.input.pending_click = Some(0);
    for _ in 0..CACHE_IDLE_FRAMES {
        buffers.draw(&mut shell);
    }
    assert!(!shell.view(0).is_running());
    let [x, y] = [x, y].map(f64::from);
    assert!(!shell.apply_pointer_move(PhysicalPosition::new(x, y)));
    for _ in 0..CACHE_IDLE_FRAMES {
        buffers.draw(&mut shell);
    }
    assert!(shell.view(0).is_copying_kept_solve());
    assert!(!shell.apply_pointer_move(PhysicalPosition::new(x + 1.0, y)));
}

#[test]
fn a_guest_stopped_under_a_press_draws_no_hover_and_a_press_or_ctrl_a_after_selects_nothing() {
    let files = GuestFiles::write("stopped_input", 1);
    let mut shell = open_workspace_guest(&files, "crash");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let [on_button, _] = find_crash_points(shell.view(0));
    move_pointer_to(&mut shell, on_button);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    let mut stopped = None;
    for _ in 0..MAX_FAULT_DRAWS {
        let drawn = draw_view_frame(&mut shell, &mut buffers);
        if shell.view(0).is_stopped() {
            stopped = Some(drawn);
            break;
        }
        wait_for_arrivals(&mut shell);
    }
    let stopped = stopped.expect("the press on Panic on unwrap stops the crash guest");
    assert_eq!(stopped.cursor, CursorIcon::Default);
    release_left(&mut shell);
    shell.shell_selection = Some(build_first_char_selection());
    press_left(&mut shell);
    assert!(shell.shell_selection.is_none());
    release_left(&mut shell);
    shell.select_all_text();
    assert!(shell.view(0).input.selection.is_none());
}

#[test]
fn a_guest_that_stops_drops_its_selection_and_the_wheel_moves_none_of_its_frame_with_room_to_scroll() {
    let files = GuestFiles::write("stopped_wheel", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    shell.settings.values.scroll.is_smooth = false;
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    shell.select_all_text();
    assert!(shell.view(0).input.selection.is_some());
    let view = shell.view_mut(0);
    view.replace_guest_instance(&build_panic_image());
    view.input.pending_click = Some(0);
    for _ in 0..CACHE_IDLE_FRAMES {
        buffers.draw(&mut shell);
    }
    assert!(shell.view(0).is_stopped());
    assert!(shell.view(0).input.selection.is_none());
    assert!(shell.view(0).calculate_root_max_scroll() > 0);
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
    let center = [(pane.min_x + pane.max_x) / 2, (pane.min_y + pane.max_y) / 2];
    move_pointer_to(&mut shell, center);
    let still = draw_view_frame(&mut shell, &mut buffers);
    let scroll = shell.view(0).read_root_scroll();
    shell.scroll(MouseScrollDelta::LineDelta(0.0, -3.0), Instant::now());
    assert_eq!(draw_view_frame(&mut shell, &mut buffers), still);
    assert_eq!(shell.view(0).read_root_scroll(), scroll);
}

#[test]
fn a_right_press_on_the_stopped_pane_of_a_split_makes_it_active() {
    let files = GuestFiles::write("stopped_right_press", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.close_address_edit();
    buffers.draw(&mut shell);
    assert_eq!(shell.tab().active_view, 1);
    stop_view_with_panic(&mut shell, &mut buffers, 0);
    let rect = shell.calculate_view_rects()[0];
    move_pointer_to(
        &mut shell,
        [(rect.min_x + rect.max_x) / 2, (rect.min_y + rect.max_y) / 2],
    );
    buffers.draw(&mut shell);
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    assert_eq!(shell.tab().active_view, 0);
}

#[test]
fn a_link_pressed_before_its_guest_stops_does_not_open_on_the_release() {
    let files = GuestFiles::write("stopped_link", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let address = shell.view(0).format_address().into_owned();
    press_link_element(&mut shell, &mut buffers, SHOWCASE_OPEN_GALLERY, MouseButton::Left);
    assert!(shell.input.pending_link.is_some());
    stop_view_with_panic(&mut shell, &mut buffers, 0);
    release_left(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.tabs.len(), 1);
    assert!(shell.view(0).is_stopped());
    assert_eq!(shell.view(0).format_address(), address);
}

#[test]
fn the_scrollbar_band_of_a_stopped_pane_stays_narrow_and_takes_no_press() {
    let files = GuestFiles::write("stopped_band", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    stop_view_with_panic(&mut shell, &mut buffers, 0);
    let rect = shell.calculate_view_rects()[0];
    let band = [
        rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2),
        (rect.min_y + rect.max_y) / 2,
    ];
    assert!(shell.view(0).find_scrollbar_at(band[0], band[1]).is_some());
    let scroll = shell.view(0).read_root_scroll();
    move_pointer_to(&mut shell, band);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).input.scrolls.active_bar, None);
    press_left(&mut shell);
    assert!(!shell.is_dragging());
    assert_eq!(shell.view(0).read_root_scroll(), scroll);
}

#[test]
fn a_thumb_drag_running_when_the_guest_stops_ends_before_the_frame_of_the_stop_is_solved() {
    let files = GuestFiles::write("stopped_thumb_drag", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let max_scroll = shell.view(0).calculate_root_max_scroll();
    shell.view_mut(0).scroll_root_to(max_scroll / 2);
    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[0];
    let thumb = read_scroll_thumb(&shell, 0);
    let grab = [
        rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2),
        rect.min_y + thumb.offset + thumb.length / 2,
    ];
    move_pointer_to(&mut shell, grab);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    assert!(matches!(shell.mode, Mode::Dragging(Drag::Scrollbar { .. })));
    stop_view_with_panic(&mut shell, &mut buffers, 0);
    assert!(!shell.is_dragging());
    assert_eq!(shell.view(0).input.scrolls.dragged_bar, None);
}

#[test]
fn a_local_guest_whose_reload_fails_keeps_its_last_frame_still_under_a_hover_a_press_and_ctrl_a() {
    let files = GuestFiles::write("failed_reload_input", 1);
    let mut shell = open_workspace_guest(&files, "crash");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let [on_button, empty] = find_crash_points(shell.view(0));
    move_pointer_to(&mut shell, empty);
    fs::write(&files.paths[0], b"not an image").unwrap();
    shell.reload_view(0, 1280, 800);
    let view = shell.view(0);
    assert!(!view.is_running() && view.build_banner().is_some() && view.element_count() > 0);
    let still = draw_view_frame(&mut shell, &mut buffers);
    move_pointer_to(&mut shell, on_button);
    assert_eq!(draw_view_frame(&mut shell, &mut buffers), still);
    press_left(&mut shell);
    assert_eq!(shell.view(0).input.pressed_id, 0);
    assert_eq!(draw_view_frame(&mut shell, &mut buffers), still);
    release_left(&mut shell);
    shell.select_all_text();
    assert!(shell.view(0).input.selection.is_none());
}

// Catches a press that paints no active state, an active paint kept after a drag off the pressed button, a
// release or a focus loss that keeps the pressed id or asks for no frame, a release that renders the guest
// again, the same on a button of the chrome, a release with nothing pressed that asks for a frame, and a left
// release under a middle autoscroll that keeps the pressed id.
#[test]
fn a_press_paints_its_button_until_the_release_which_repaints_it_with_no_render_of_the_guest() {
    let files = GuestFiles::write("pressed_paint", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let button = view.solver().node_rect(find_view_element(view, id("primary")));
    let elements = shell.shell_solver.elements();
    let menu = elements.iter().position(|element| element.id == MENU).unwrap();
    let menu = shell.shell_solver.node_rect(menu);
    for rect in [button, menu] {
        let on = [rect.x + rect.w / 2, rect.y + rect.h / 2].map(f64::from);
        let on = PhysicalPosition::new(on[0], on[1]);
        let off = PhysicalPosition::new(f64::from(rect.x - 1), on.y);
        let mut draw_box = |shell: &mut Shell| {
            let frame = buffers.draw(shell);
            buffers.primitives[..frame.primitive_count]
                .iter()
                .find(|prim| {
                    prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                        && prim.pos == [rect.x as f32, rect.y as f32]
                        && prim.size == [rect.w as f32, rect.h as f32]
                })
                .map(|prim| [prim.bg_color, prim.border_color, prim.border_width_and_sides])
        };
        shell.apply_pointer_move(off);
        let rest = draw_box(&mut shell);
        shell.apply_pointer_move(on);
        let hovered = draw_box(&mut shell);
        press_left(&mut shell);
        let pressed = draw_box(&mut shell);
        assert!(pressed.is_some() && pressed != hovered && hovered != rest);
        assert!(shell.apply_pointer_move(off));
        assert_eq!(draw_box(&mut shell), rest);
        assert!(shell.apply_pointer_move(on));
        assert_eq!(draw_box(&mut shell), pressed);
        assert!(release_left(&mut shell));
        shell.devtools.timings.guest_instructions = 0;
        assert_eq!(draw_box(&mut shell), hovered);
        assert_eq!(shell.devtools.timings.guest_instructions, 0);
        assert!(!release_left(&mut shell));
        press_left(&mut shell);
        draw_box(&mut shell);
        assert!(shell.apply_focus_loss());
        assert_eq!(draw_box(&mut shell), hovered);
    }
    let on_button = [button.x + button.w / 2, button.y + button.h / 2].map(f64::from);
    shell.apply_pointer_move(PhysicalPosition::new(on_button[0], on_button[1]));
    press_left(&mut shell);
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
    assert!(release_left(&mut shell));
    assert_eq!(shell.view(0).input.pressed_id, 0);
}

// Catches a text drag that leaves a painted element past the end of its text, where the selection stays the
// same, and keeps the element painted with no frame until the release.
#[test]
fn a_text_drag_that_leaves_the_hover_card_past_its_text_repaints_the_card_at_rest() {
    let files = GuestFiles::write("drag_hover", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let button = find_view_element(view, id("card_button"));
    let card = view.solver().elements()[button].parent_index as usize;
    let [card, line] = [card, card + 1].map(|index| view.solver().node_rect(index));
    let y = f64::from(line.y + line.h / 2);
    let mut draw_card = |shell: &mut Shell| {
        let frame = buffers.draw(shell);
        buffers.primitives[..frame.primitive_count]
            .iter()
            .copied()
            .find(|prim| {
                prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                    && prim.pos == [card.x as f32, card.y as f32]
                    && prim.size == [card.w as f32, card.h as f32]
            })
    };
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(card.x - 1), y));
    let rest = draw_card(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(line.x + line.w - 1), y));
    press_left(&mut shell);
    assert!(rest.is_some() && draw_card(&mut shell) != rest);
    let past_card = f64::from(card.x + card.w + 40);
    assert!(shell.apply_pointer_move(PhysicalPosition::new(past_card, y)));
    assert!(matches!(shell.mode, Mode::Dragging(Drag::Text { .. })));
    assert_eq!(draw_card(&mut shell), rest);
}

// Catches a hover that runs a guest whose last frame read no hover, a pointer on another element of such a
// guest that asks for no frame or leaves the old paint, a guest that read a hover and is not rendered when the
// element under the pointer changes, and a frame that hands it another id than the one under the pointer.
#[test]
fn a_hover_renders_only_a_guest_whose_last_frame_read_one() {
    let files = GuestFiles::write("hover_wake", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    for _ in 0..CACHE_IDLE_FRAMES {
        buffers.draw(&mut shell);
    }
    let view = shell.view(0);
    assert!(view.is_running() && view.is_copying_kept_solve() && !view.wants_hover_wake());
    let sent = view.read_guest_frame_context();
    let solver = view.solver();
    let mut hot_points = (0..solver.elements().len())
        .map(|index| solver.node_rect(index))
        .map(|rect| [rect.x + rect.w / 2, rect.y + rect.h / 2])
        .filter(|&[_, y]| y > 400)
        .map(|[x, y]| (view.find_hot_index(x, y), [x, y]))
        .filter(|&(hot_index, _)| hot_index.is_some());
    let first = hot_points
        .next()
        .expect("the showcase shows an element that takes the pointer below its banner");
    let second = hot_points
        .find(|&(hot_index, _)| hot_index != first.0)
        .expect("the showcase shows two elements that take the pointer below its banner");
    for (hot_index, [x, y]) in [first, second] {
        assert!(shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y))));
        assert!(!buffers.draw_and_detect_render(&mut shell));
        let view = shell.view(0);
        assert_eq!(view.solved_hot_index(), hot_index);
        assert_eq!(view.read_guest_frame_context(), sent);
    }

    let mut shell = open_workspace_guest(&files, "keys");
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert!(view.wants_hover_wake());
    let input_line = id("input_line");
    let line = view.solver().node_rect(find_view_element(view, input_line));
    let on_line = [line.x + line.w / 2, line.y + line.h / 2].map(f64::from);
    let off_line = [on_line[0], f64::from(line.y + line.h + 200)];
    let mut expected = [0; FRAME_HOVER_IDS];
    for (point, hot_id) in [(on_line, input_line), (off_line, 0)] {
        assert!(shell.apply_pointer_move(PhysicalPosition::new(point[0], point[1])));
        assert!(buffers.draw_and_detect_render(&mut shell));
        expected[0] = hot_id;
        let context = shell.view(0).read_guest_frame_context();
        assert_eq!(context.hover_ids, expected);
    }
}

// Catches a pane that goes blank or keeps its old scroll while its job is out past the deadline, and a job
// that comes back and is never adopted.
#[test]
fn a_pane_whose_job_misses_the_deadline_draws_its_last_frame_at_the_new_scroll() {
    let files = GuestFiles::write("missed_deadline", 1);
    let mut late = open_workspace_guest(&files, "showcase");
    let mut reference = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    reference.fonts = HostFonts::with_empty_system();
    reference.render_opening_frame(1280, 800);
    let [mut late_buffers, mut reference_buffers] = [FrameBuffers::new(), FrameBuffers::new()];
    late_buffers.draw(&mut late);
    reference_buffers.draw(&mut reference);
    let view = late.view_mut(0);
    view.replace_guest_instance(&counted_loop_image(1));
    view.input.pending_click = Some(0);
    late.workers.force_next_deadline();
    let frames = [(&mut late, &mut late_buffers), (&mut reference, &mut reference_buffers)].map(|(shell, buffers)| {
        shell.view_mut(0).scroll_root_by(-200);
        let frame = buffers.draw(shell);
        buffers.primitives[..frame.primitive_count].to_vec()
    });
    assert!(late.view(0).is_in_flight());
    assert_eq!(
        bytemuck::cast_slice::<GpuPrimitive, u8>(&frames[0]),
        bytemuck::cast_slice::<GpuPrimitive, u8>(&frames[1])
    );
    assert!(wait_for_arrivals(&mut late));
    late_buffers.draw(&mut late);
    assert_eq!(late.view(0).element_count(), 0);
}

// Catches a frame that waits for every View whose job is out, which stalls the shell behind a slow pane and
// keeps a fast pane beside it out of the frame, and a click on the slow pane that a frame takes and drops
// while its job is out.
#[test]
fn a_job_out_since_an_earlier_frame_holds_up_no_frame_and_a_fast_pane_lands_beside_it() {
    let files = GuestFiles::write("stuck_job", 2);
    let mut shell = open_two_guests(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[0];
    let context = shell.build_frame_context(0, rect, false, 0);
    let mut timings = FrameTimings::default();
    let _out_job = shell
        .view_mut(0)
        .dispatch_render(context, false, &SettingsState::default(), &mut timings);
    for index in 0..2 {
        shell.view_mut(index).input.pending_click = Some(0);
    }
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert!(view.is_in_flight());
    assert_eq!(view.input.pending_click, Some(0));
    let view = shell.view(1);
    assert!(!view.is_in_flight() && view.input.pending_click.is_none());
}

// Catches a frame that sends a job to a worker with no deadline armed, which makes every frame of the app
// wait for all of its guests.
#[test]
fn a_frame_that_sends_a_job_arms_its_deadline() {
    let files = GuestFiles::write("armed_deadline", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.view_mut(0).switch_engine();
    shell.set_render_deadlines(Some(Duration::ZERO));
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw(&mut shell);
    assert!(shell.workers.receive_job(true).is_none());
}

// Catches an arrival that swaps the frame in, so a click before the next frame hits nothing and drops the
// field focus, a click or a hover on a View whose job is out that never reaches the guest or reaches it twice,
// and a background click there that never wakes the guest.
#[test]
fn a_click_and_a_hover_on_a_view_whose_job_is_out_reach_its_next_job_once() {
    let files = GuestFiles::write("input_in_flight", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let field = item_id(FIELD_ID_NAME, 0);
    click_view_element(&mut shell, &mut buffers, field);
    buffers.draw(&mut shell);
    shell.record_pointer_left();
    let view = shell.view_mut(0);
    view.replace_guest_instance(&counted_output_loop_image(1, FRAME_OUTPUT_HOVER_WAKE));
    view.input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    assert!(wait_for_arrivals(&mut shell));

    press_view_element(&mut shell, field);
    let input = &shell.view(0).input;
    assert_eq!(input.pending_click, Some(field));
    assert_eq!(input.field_edit.as_ref().map(|field| field.id), Some(field));
    for sent_id in [field, 0] {
        buffers.draw_past_deadline(&mut shell);
        assert!(wait_for_arrivals(&mut shell));
        let context = shell.view(0).read_guest_frame_context();
        assert_eq!([context.clicked_id, context.hover_ids[0]], [sent_id, sent_id]);
    }
    press_left(&mut shell);
    release_left(&mut shell);
    buffers.draw_past_deadline(&mut shell);
    assert!(shell.view(0).is_in_flight());
}

// Catches a job that answers an input of the user and comes back past the deadline but waits for the vertical blank,
// a pane that draws past the vertical blank for every job after one click, and a mark that no job of its frame took
// and that a later job of an animation inherits.
#[test]
fn the_job_out_at_an_input_and_the_job_after_it_come_back_at_once_and_a_mark_no_job_took_expires() {
    let files = GuestFiles::write("immediate_arrival", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.fonts = HostFonts::with_empty_system();
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let send_late_job = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        shell.view_mut(0).input.pending_click = Some(0);
        buffers.draw_past_deadline(shell);
        assert!(shell.view(0).is_in_flight());
        assert!(wait_for_arrivals(shell));
        shell.has_immediate_arrival()
    };

    assert!(!send_late_job(&mut shell, &mut buffers));
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    shell.mark_immediate_input();
    assert!(wait_for_arrivals(&mut shell));
    assert!(shell.has_immediate_arrival());
    assert!(send_late_job(&mut shell, &mut buffers));
    assert!(!send_late_job(&mut shell, &mut buffers));

    buffers.draw(&mut shell);
    assert!(!shell.view(0).is_in_flight());
    shell.mark_immediate_input();
    buffers.draw(&mut shell);
    assert!(!send_late_job(&mut shell, &mut buffers));
}

// Catches a job that a wait for another pane adopts on the spot, after its frame decided what to send, which
// leaves the click that waited for it without a frame until the next event.
#[test]
fn a_job_that_comes_back_inside_the_wait_of_another_pane_sends_its_waiting_click_next_frame() {
    let files = GuestFiles::write("arrival_in_wait", 2);
    let mut shell = open_two_guests(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[0];
    let context = shell.build_frame_context(0, rect, false, 0);
    let mut timings = FrameTimings::default();
    let out_job = shell
        .view_mut(0)
        .dispatch_render(context, false, &SettingsState::default(), &mut timings);
    let mut out_job = out_job.expect("a guest View hands out a job");
    shell.view_mut(0).input.pending_click = Some(0);
    out_job.run();
    shell.workers.return_job(out_job);
    shell.reload_view(1, 1280, 800);
    shell.wait_for_job_out(1);
    let view = shell.view(0);
    assert!(view.has_returned_job());
    assert_eq!(view.input.pending_click, Some(0));
    assert!(shell.has_redraw_request());

    buffers.draw_past_deadline(&mut shell);
    let view = shell.view(0);
    assert!(view.is_in_flight());
    assert_eq!(view.input.pending_click, None);
}

// Catches a View whose job is out that asks for a redraw of its old frame on every vsync or stops pacing the present, a job of
// a hidden tab that asks for a frame or waits for its tab, a hidden frame that never follows it or carries the pointer, a tab
// that shows again with no shown frame, and a guest with no elements that the return to its tab hands an opening frame.
#[test]
fn a_hidden_tab_takes_the_job_of_an_animating_view_on_arrival() {
    let files = GuestFiles::write("redraw_in_flight", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, ANIMATE);
    let redraw = counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_REDRAW);
    shell.view_mut(0).replace_guest_instance(&redraw);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).element_count(), 0);
    buffers.draw_past_deadline(&mut shell);
    assert!(shell.paces_redraw() && !shell.has_redraw_request());

    shell.apply_shell_action(NEW_TAB, 1280, 800);
    assert!(!wait_for_arrivals(&mut shell));
    buffers.draw(&mut shell);
    let hidden = &shell.tabs[0].views[0];
    assert!(!hidden.is_in_flight());
    let context = hidden.read_guest_frame_context();
    assert_ne!(context.input_flags & FRAME_INPUT_HIDDEN, 0);
    assert_eq!([context.pointer_x, context.pointer_y], [-1, -1]);
    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    buffers.draw(&mut shell);
    assert!(shell.has_redraw_request());
    buffers.draw_past_deadline(&mut shell);
    wait_for_arrivals(&mut shell);
    let view = shell.view(0);
    assert!(!view.is_opening());
    let context = view.read_guest_frame_context();
    assert_eq!(
        context.input_flags & (FRAME_INPUT_HIDDEN | FRAME_INPUT_SHOWN),
        FRAME_INPUT_SHOWN
    );
}

// Catches a hide that sends no hidden frame, one a minimize sends again to a tab already hidden, a hidden frame with a key
// still down, with no release of it or without the environment flags, and a hidden timer that runs early or never.
#[test]
fn a_hide_sends_one_hidden_frame_with_the_key_release_and_the_environment_flags_and_a_timer_on_a_whole_second() {
    let files = GuestFiles::write("hidden_frame", 1);
    let mut shell = open_waking_guest(&files, REDRAW_AT_US);
    let mut buffers = FrameBuffers::new();
    shell.update_environment(HostEnvironment {
        env_flags: ENV_HIGH_CONTRAST,
        ..HostEnvironment::default()
    });
    let key = Key::Character("w".into());
    shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, None, false);
    buffers.draw_past_deadline(&mut shell);
    wait_for_arrivals(&mut shell);
    assert!(buffers.draw(&mut shell).primitive_count > 0);
    assert!(shell.view(0).read_guest_frame_context().is_scancode_down(key::W));

    shell.apply_shell_action(NEW_TAB, 1280, 800);
    let now = Instant::now();
    shell.advance_deadlines(now);
    assert!(shell.tabs[0].views[0].is_in_flight());
    wait_for_arrivals(&mut shell);
    let hidden = &shell.tabs[0].views[0];
    let context = hidden.read_guest_frame_context();
    assert_eq!(context.input_flags, FRAME_INPUT_HIDDEN);
    assert_eq!(context.scancodes_down, [0; 4]);
    assert_eq!(context.env_flags & ENV_HIGH_CONTRAST, ENV_HIGH_CONTRAST);
    let kinds: Vec<_> = (hidden.read_guest_events().iter())
        .map(|sent| sent.event.kind)
        .collect();
    assert_eq!(kinds, [EVENT_KEY_UP]);

    shell.set_window_hidden(true);
    shell.advance_deadlines(now);
    assert!(!shell.tabs[0].views[0].is_in_flight());
    let second = shell.started + Duration::from_secs(1);
    assert_eq!(shell.find_next_deadline(), Some(second));
    shell.started = Instant::now() - Duration::from_secs(1);
    shell.advance_deadlines(Instant::now());
    assert!(shell.tabs[0].views[0].is_in_flight());
}

// Catches a clock guest whose hidden tab loses its title, its timer or the hidden frame that names the second.
#[test]
fn the_clock_guest_names_its_hidden_tab_with_the_time_and_keeps_its_timer() {
    let files = GuestFiles::write("clock_guest", 1);
    let mut shell = open_workspace_guest(&files, "clock");
    let is_time = |title: &str| title.len() == 8 && title.as_bytes()[2] == b':' && title.as_bytes()[5] == b':';
    assert!(is_time(&shell.view(0).format_title()));
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.advance_deadlines(Instant::now());
    wait_for_arrivals(&mut shell);
    let hidden = &shell.tabs[0].views[0];
    assert_eq!(hidden.read_guest_frame_context().input_flags, FRAME_INPUT_HIDDEN);
    assert!(is_time(&hidden.format_title()));
    assert!(hidden.calculate_hidden_due_at_us(0).is_some());
    assert!(shell.find_next_deadline().is_some());
}

// Catches a wait for the job of a View that hides while the job is out, which the arrival adopts at once and leaves the wait
// with nothing to receive, and a job stored by an arrival just before the View hid, which no hidden frame then follows.
#[test]
fn a_view_that_hides_with_its_job_out_or_stored_takes_the_job_and_sends_its_hidden_frame() {
    let files = GuestFiles::write("hidden_wait", 1);
    let mut shell = open_waking_guest(&files, 0);
    let rect = shell.calculate_view_rects()[0];
    let send_job = |shell: &mut Shell| {
        let context = shell.build_frame_context(0, rect, false, 0);
        let mut timings = FrameTimings::default();
        let settings = SettingsState::default();
        let view = shell.view_mut(0);
        let job = view.dispatch_render(context, false, &settings, &mut timings);
        shell.workers.send_job(job.expect("a guest View hands out a job"));
    };
    send_job(&mut shell);
    shell.set_window_hidden(true);
    shell.wait_for_job_out(0);
    assert!(!shell.view(0).has_returned_job());

    shell.set_window_hidden(false);
    wait_for_arrivals(&mut shell);
    FrameBuffers::new().draw_past_deadline(&mut shell);
    wait_for_arrivals(&mut shell);
    send_job(&mut shell);
    while !shell.view(0).has_returned_job() {
        shell.receive_worker_replies();
        thread::yield_now();
    }
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.advance_deadlines(Instant::now());
    wait_for_arrivals(&mut shell);
    let hidden = &shell.tabs[0].views[0];
    assert_eq!(hidden.read_guest_frame_context().input_flags, FRAME_INPUT_HIDDEN);
}

// Catches a View loaded into a tab in the background that lets go of the keys the active guest holds, a View opened while the
// window is hidden whose opening frame misses FRAME_INPUT_HIDDEN, and a hover change that runs a guest of a hidden window.
#[test]
fn a_hidden_window_or_tab_leaves_the_keys_of_the_active_guest_and_runs_no_hover() {
    let files = GuestFiles::write("background_load", 2);
    let root = UiElement {
        id: CARD,
        parent_index: u32::MAX,
        layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
        ..UiElement::default()
    };
    fs::write(&files.paths[1], build_waking_frame_image(&[root], "", 0)).unwrap();
    let mut shell = open_waking_guest(&files, 0);
    shell.open_tab(
        View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
        1280,
        800,
    );
    wait_for_arrivals(&mut shell);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let key = Key::Character("w".into());
    shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, None, false);
    shell.tabs[0].views[0] = View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap();
    shell.update_visibility();
    assert!(shell.view_mut(0).input.queue.release_all_keys(0));

    wait_for_arrivals(&mut shell);
    shell.view_mut(0).raise_hover_wake();
    shell.set_window_hidden(true);
    shell.advance_deadlines(Instant::now());
    wait_for_arrivals(&mut shell);
    shell.view_mut(0).raise_hover_wake();
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    buffers.draw(&mut shell);
    wait_for_arrivals(&mut shell);
    assert_eq!(shell.view(0).read_guest_frame_context().hover_ids[0], 0);
    shell.load_into_view(
        0,
        View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    assert!(shell.view(0).is_hidden());
    wait_for_arrivals(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.input_flags & FRAME_INPUT_HIDDEN, FRAME_INPUT_HIDDEN);
}

// Catches a spent budget that drops a hidden wake or runs it early, a waiting completion held to the whole second, a first
// hidden frame that waits for the budget, a hidden frame the budget does not charge, a wake charged under its floor, a debt
// past 30 s that outlasts the idle timeout of a stream, a refill past the whole budget, and a key back from the floor of
// its debt with half a budget after a long rest.
#[test]
fn a_spent_budget_holds_hidden_wakes_back_and_lets_the_first_hidden_frame_through() {
    let mut budget = HiddenBudget::new(0);
    budget.charge(1.0, 0);
    budget.charge(1.0, 240_000_000);
    assert_eq!(budget.budget_us, HIDDEN_BUDGET_US - MIN_HIDDEN_WAKE_CHARGE_US);
    budget.charge(f64::MAX, 240_000_000);
    assert_eq!(budget.calculate_refilled_at_us(), 270_000_000);
    budget.charge(0.0, 270_000_000);
    assert_eq!(budget.budget_us, -MIN_HIDDEN_WAKE_CHARGE_US);
    budget.charge(f64::MAX, 270_000_000);
    budget.charge(0.0, 870_000_000);
    assert_eq!(budget.budget_us, HIDDEN_BUDGET_US - MIN_HIDDEN_WAKE_CHARGE_US);

    let files = GuestFiles::write("hidden_budget", 1);
    let mut shell = open_waking_guest(&files, REDRAW_AT_US);
    let pubkey = shell.view(0).publisher_key().unwrap().genesis;
    let spent = HiddenBudget {
        budget_us: -MAX_HIDDEN_DEBT_US / 2,
        updated_at_us: 0,
    };
    shell.hidden_budgets.insert(pubkey, spent);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.advance_deadlines(Instant::now());
    assert!(shell.tabs[0].views[0].is_in_flight());
    wait_for_arrivals(&mut shell);
    let budget = &shell.hidden_budgets[&pubkey];
    let refilled_at_us = budget.calculate_refilled_at_us();
    let added_wait_us = refilled_at_us - 15_000_000;
    assert!(
        added_wait_us >= 60 * MIN_HIDDEN_WAKE_CHARGE_US as u64,
        "{refilled_at_us}"
    );
    assert!(refilled_at_us <= budget.updated_at_us + 30_000_000, "{refilled_at_us}");
    assert_eq!(
        shell.calculate_hidden_due_at_us(&shell.tabs[0].views[0]),
        Some(refilled_at_us)
    );
    let wake = shell.started + Duration::from_millis(refilled_at_us.div_ceil(1000));
    assert_eq!(shell.find_next_deadline(), Some(wake));
    shell.tabs[0].views[0].apply_test_requests(&[build_request(OP_QUERY, 1)]);
    let due_at_us = shell.calculate_hidden_due_at_us(&shell.tabs[0].views[0]);
    assert_eq!(due_at_us, Some(refilled_at_us));
}

// Catches a hidden tab whose title follows each message of its stream with a frame of the window each time, and a change
// of a title held back past the next second
#[test]
fn a_hidden_title_asks_for_one_frame_of_the_window_a_second() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let now = Instant::now();
    assert!(shell.take_hidden_title_draw(now));
    assert!(!shell.take_hidden_title_draw(now + Duration::from_millis(500)));
    let draw_at = now + HIDDEN_TITLE_DRAW_INTERVAL;
    assert_eq!(shell.find_next_deadline(), Some(draw_at));
    assert!(!shell.advance_deadlines(draw_at - Duration::from_millis(1)));
    assert!(shell.advance_deadlines(draw_at));
    assert_eq!(shell.find_next_deadline(), None);
}

// Catches a hidden wake that falls between two milliseconds of the clock of the Shell, which the event loop reaches before
// that clock does and then repeats without a pause until the next millisecond
#[test]
fn a_hidden_wake_between_two_milliseconds_waits_for_the_later_one() {
    let files = GuestFiles::write("hidden_millisecond", 1);
    let mut shell = open_waking_guest(&files, 600 * US_PER_SECOND);
    let pubkey = shell.view(0).publisher_key().unwrap().genesis;
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.advance_deadlines(Instant::now());
    wait_for_arrivals(&mut shell);
    let spent = HiddenBudget {
        budget_us: -1,
        updated_at_us: 0,
    };
    shell.hidden_budgets.insert(pubkey, spent);
    shell.tabs[0].views[0].apply_test_requests(&[build_request(OP_QUERY, 1)]);
    assert_eq!(shell.calculate_hidden_due_at_us(&shell.tabs[0].views[0]), Some(60));
    assert_eq!(
        shell.find_next_deadline(),
        Some(shell.started + Duration::from_millis(1))
    );
}

// Catches a waiting completion that a shown View does not count as input
#[test]
fn a_waiting_completion_is_input_of_a_shown_view() {
    let files = GuestFiles::write("waiting_completion", 1);
    let mut shell = open_waking_guest(&files, 600 * US_PER_SECOND);
    assert!(!shell.has_unsent_input(0));
    shell.tabs[0].views[0].apply_test_requests(&[build_request(OP_QUERY, 1)]);
    assert!(shell.has_unsent_input(0));
}

// Catches a press, a key or an Enter the guest receives that leaves the activation unset, a shortcut, a key of the address
// bar or a scroll key that sets it, and a link, a Back or a reload that leaves it to the page they open
#[test]
fn input_the_guest_receives_sets_the_push_activation_and_a_navigation_of_the_host_clears_it() {
    let files = GuestFiles::write("push_activation", 1);
    let field = UiElement {
        id: STATIC_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        width: 200,
        height: 32,
        ..UiElement::default()
    };
    let mut shell = open_link_guest(&files, 0, &[field]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let has_activation = |shell: &Shell| shell.view(0).input.has_push_activation;
    let set_activation = |shell: &mut Shell, is_set: bool| shell.view_mut(0).input.has_push_activation = is_set;

    press_view_element(&mut shell, CARD_BUTTON);
    assert!(has_activation(&shell), "a left press");
    set_activation(&mut shell, false);
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
    shell.close_popover();
    assert!(has_activation(&shell), "a right press");
    set_activation(&mut shell, false);
    shell.capture_view(0);
    press_left(&mut shell);
    release_left(&mut shell);
    shell.release_capture();
    assert!(has_activation(&shell), "a press under capture");
    set_activation(&mut shell, false);
    let key = Key::Character("w".into());
    shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, None, false);
    assert!(has_activation(&shell), "a key");
    buffers.draw(&mut shell);
    press_view_element(&mut shell, STATIC_FIELD);
    set_activation(&mut shell, false);
    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    assert!(has_activation(&shell), "Enter in a field");
    shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
    set_activation(&mut shell, false);
    shell.view_mut(0).set_keyboard_focus(CARD_BUTTON);
    shell.press_keyboard_focus(1280, 800);
    assert!(has_activation(&shell), "Enter on a focused control");

    set_activation(&mut shell, false);
    type_into_bar(&mut shell, "a");
    shell.apply_ime(&Ime::Commit("b".to_owned()));
    shell.close_address_edit();
    shell.apply_scroll_key(&Key::Named(PageDown), Instant::now());
    shell.apply_shell_action(ZOOM_IN, 1280, 800);
    assert!(!has_activation(&shell), "a key of the bar, a scroll key or a shortcut");

    buffers.draw(&mut shell);
    set_activation(&mut shell, true);
    press_link_element(&mut shell, &mut buffers, HOST_LINK, MouseButton::Left);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    assert_eq!(read_file_route(&shell), LINK_TARGET);
    assert!(!has_activation(&shell), "a link");
    set_activation(&mut shell, true);
    shell.navigate(0, Navigation::Back, 1280, 800);
    assert_eq!(read_file_route(&shell), "/");
    assert!(!has_activation(&shell), "Back");
    set_activation(&mut shell, true);
    shell.apply_shell_action(item_id(BAR_RELOAD_ID_NAME, 0), 1280, 800);
    assert!(!has_activation(&shell), "a reload");
}

// Catches a Back whose flush of a pending edit renders a frame that pushes, so the Back steps from the pushed entry and
// writes over the entry before it
#[test]
fn a_back_from_a_field_with_a_pending_edit_lands_on_the_entry_before() {
    let files = GuestFiles::write("back_from_edit", 1);
    let mut shell = open_navigating_input_guest(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    follow_file_route(&mut shell, "/b");
    draw_guest_frame(&mut shell, &mut buffers);
    shell.focus_field(0, NAVIGATING_FIELD);
    shell.apply_ime(&Ime::Commit("x".to_owned()));
    shell.view_mut(0).input.has_push_activation = true;
    shell.navigate(0, Navigation::Back, 1280, 800);
    assert_eq!(read_file_route(&shell), ROOT_ROUTE);
    assert_eq!(read_entry_route(&shell, -1), None);
    assert_eq!(read_entry_route(&shell, 1), Some("/edited"));
}

// Catches a press on a button that spends its activation on the frame that flushes the edit of the field it leaves, so the
// edit and the click push two entries
#[test]
fn a_click_that_leaves_a_field_with_a_pending_edit_pushes_once() {
    let files = GuestFiles::write("click_after_edit", 1);
    let mut shell = open_navigating_input_guest(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert!(shell.move_keyboard_focus(false));
    let field = shell.view(0).input.field_edit.as_ref();
    assert_eq!(field.map(|field| field.id), Some(NAVIGATING_FIELD));
    shell.apply_ime(&Ime::Commit("x".to_owned()));
    assert!(!shell.view(0).input.has_push_activation);
    press_view_element(&mut shell, NAVIGATING_BUTTON);
    draw_guest_frame(&mut shell, &mut buffers);
    assert_eq!(read_file_route(&shell), "/clicked");
    assert_eq!(read_entry_route(&shell, -1), Some("/edited"));
    assert_eq!(read_entry_route(&shell, -2), None);
}

// Catches a View that a request of its frame stopped and that still takes the focus the frame asked for
#[test]
fn a_frame_whose_requests_stop_the_view_does_not_move_the_focus() {
    let files = GuestFiles::write("stopped_focus", 1);
    let frame = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            ..UiElement::default()
        },
        UiElement {
            id: NAVIGATING_BUTTON,
            parent_index: 0,
            role: ROLE_BUTTON,
            width: 100,
            height: 32,
            a11y_flags: A11Y_TAKES_POINTER,
            ..UiElement::default()
        },
    ];
    let image = build_focusing_frame_image(&frame, "", &[], NAVIGATING_BUTTON);
    fs::write(&files.paths[0], image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    shell.view_mut(0).set_keyboard_focus(0);
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    let mut job = shell.workers.receive_job(false).unwrap();
    job.replace_test_requests(&[build_request(OP_QUERY, 1), build_request(OP_QUERY, 1)]);
    assert!(shell.deliver_job(job));
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert!(!view.is_running());
    assert_eq!(view.input.keyboard_focus, 0);
}

// Catches a change of the environment that misses a hidden View, reaches it twice or as an older value, or runs a hidden
// guest by itself, and a shown frame that leaves it behind.
#[test]
fn a_change_of_the_environment_waits_in_a_hidden_view_in_the_place_of_the_one_before() {
    let files = GuestFiles::write("hidden_environment", 1);
    let mut shell = open_waking_guest(&files, 0);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.advance_deadlines(Instant::now());
    wait_for_arrivals(&mut shell);
    for utc_offset_minutes in [60, 180] {
        let environment = HostEnvironment {
            utc_offset_minutes,
            ..HostEnvironment::default()
        };
        assert!(shell.update_environment(environment));
    }
    shell.advance_deadlines(Instant::now());
    assert!(!shell.tabs[0].views[0].is_in_flight());

    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    buffers.draw_past_deadline(&mut shell);
    wait_for_arrivals(&mut shell);
    let view = shell.view(0);
    let context = view.read_guest_frame_context();
    assert_eq!(context.input_flags & FRAME_INPUT_SHOWN, FRAME_INPUT_SHOWN);
    let offsets: Vec<_> = (view.read_guest_events().iter())
        .filter_map(|sent| sent.event.environment())
        .map(|environment| environment.utc_offset_minutes)
        .collect();
    assert_eq!(offsets, [180]);
}

// Catches a timer of a View on screen that paces the present or never wakes the loop.
#[test]
fn a_timer_on_screen_wakes_the_loop_and_leaves_the_present_unpaced() {
    let files = GuestFiles::write("shown_timer", 1);
    let mut shell = open_waking_guest(&files, REDRAW_AT_US);
    FrameBuffers::new().draw(&mut shell);
    assert!(!shell.paces_redraw() && !shell.has_redraw_request());
    assert_eq!(shell.find_next_deadline(), Some(shell.started + REDRAW_WAKE));
    shell.started = Instant::now() - REDRAW_WAKE;
    assert!(shell.has_redraw_request() && !shell.paces_redraw());
}

// Catches captured motion and typed text that the adoption of the job that was out consumes before any job
// carries them to the guest.
#[test]
fn the_input_of_a_captured_pane_while_its_job_is_out_reaches_its_next_job() {
    let files = GuestFiles::write("capture_in_flight", 1);
    let wants_capture = counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_CAPTURE);
    fs::write(&files.paths[0], wants_capture).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    click_at(&mut shell, &mut buffers, 640, 400);
    buffers.draw(&mut shell);
    shell.record_mouse_motion(1.0, 0.0);
    buffers.draw_past_deadline(&mut shell);
    shell.record_mouse_motion(5.0, 3.0);
    let key = Key::Character("a".into());
    let key_a = PhysicalKey::Code(KeyCode::KeyA);
    shell.apply_captured_key(key_a, &key, Some("ab"), true, false, Instant::now());
    assert!(wait_for_arrivals(&mut shell));
    buffers.draw(&mut shell);
    let events = shell.view(0).read_guest_events();
    let pointer = events[0].event.pointer().unwrap();
    assert_eq!([pointer.delta_x_subpx, pointer.delta_y_subpx], [80, 48]);
    assert_eq!(events[2].text, "ab");
}

// Catches a job that comes back to a closed or reloaded View and panics the shell, asks for a frame, or lands
// in the View that replaced its own and hands it the frame and the instance of the old guest, and a failed
// reload that keeps the job of the old guest out and adopts it behind the load error.
#[test]
fn a_job_out_during_a_close_or_a_reload_is_dropped_when_it_comes_back() {
    let files = GuestFiles::write("close_reload", 2);
    let wants_capture = counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_CAPTURE);
    for path in &files.paths {
        fs::write(path, &wants_capture).unwrap();
    }
    let mut shell = open_two_guests(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    for index in 0..2 {
        shell.view_mut(index).input.pending_click = Some(0);
    }
    buffers.draw_past_deadline(&mut shell);
    shell.close_view(1, 1280, 800);
    fs::write(&files.paths[0], counted_loop_image(u32::MAX)).unwrap();
    shell.reload_view(0, 1280, 800);
    buffers.draw(&mut shell);
    assert!(!wait_for_arrivals(&mut shell));
    let view = shell.view(0);
    assert!(!view.is_in_flight() && !view.wants_capture());

    let mut shell = open_workspace_guest(&files, "hello");
    buffers.draw(&mut shell);
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    assert!(shell.view(0).is_in_flight());
    fs::remove_file(&files.paths[0]).unwrap();
    shell.reload_view(0, 1280, 800);
    assert!(!shell.view(0).is_in_flight());
    let load_error = shell.view(0).build_banner().map(|banner| banner.text);
    assert!(load_error.is_some());
    assert!(!wait_for_arrivals(&mut shell));
    buffers.draw(&mut shell);
    let banner = shell.view(0).build_banner().map(|banner| banner.text);
    assert_eq!(banner, load_error);
}

// Catches text typed while a job is out that the adoption of that job replaces with the text the job saw, an Enter on a
// View whose job is out that panics the shell or submits without that text, and an EDITED flag that shares a frame with
// SUBMITTED.
#[test]
fn text_typed_and_an_enter_while_a_job_is_out_reach_the_guest_in_order() {
    let files = GuestFiles::write("typing_in_flight", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, item_id(FIELD_ID_NAME, 0));
    shell.apply_ime(&Ime::Commit("a".to_owned()));
    buffers.draw_past_deadline(&mut shell);
    shell.apply_ime(&Ime::Commit("bc".to_owned()));
    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    let text_flags = FRAME_INPUT_TEXT_EDITED | FRAME_INPUT_TEXT_SUBMITTED;
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.input_flags & text_flags, FRAME_INPUT_TEXT_SUBMITTED);
    assert_eq!(read_view_text(&shell, SENT), "abc");
}

// Catches a press leaving an edited text field whose flush frame drains POINTER_ACTION_DOWN with clicked_id 0, splitting
// the pointer press from the clicked_id that drag handles read in the same frame.
#[test]
fn a_press_leaving_an_edited_field_delivers_pointer_down_with_clicked_id() {
    let files = GuestFiles::write("press_after_edit", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let first = item_id(FIELD_ID_NAME, 0);
    let primary = id("primary");
    click_view_element(&mut shell, &mut buffers, first);
    shell.apply_ime(&Ime::Commit("ab".to_owned()));
    let view = shell.view(0);
    let button = view.solver().node_rect(find_view_element(view, primary));
    shell.apply_pointer_move(PhysicalPosition::new(
        f64::from(button.x + button.w / 2),
        f64::from(button.y + button.h / 2),
    ));
    press_left(&mut shell);
    buffers.draw(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    let has_down = (shell.view(0).read_guest_events().iter())
        .filter_map(|sent| sent.event.pointer())
        .any(|pointer| pointer.action == POINTER_ACTION_DOWN);
    assert_eq!(read_view_text(&shell, first), "ab");
    assert_eq!(context.clicked_id, primary);
    assert!(has_down);
}

// Catches text typed while a job is out that keeps its length when that job moves the field to a smaller buffer, so the
// next splice reaches past the buffer the guest holds.
#[test]
fn text_typed_while_a_job_shrinks_its_field_is_cut_to_the_new_capacity() {
    let files = GuestFiles::write("shrinking_field", 1);
    let image = build_field_steps_image([[STEP_FIELD, 8, 0], [STEP_FIELD, 4, 0]]);
    fs::write(&files.paths[0], image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    shell.focus_field(0, STEP_FIELD);
    shell.apply_ime(&Ime::Commit("ab".to_owned()));
    buffers.draw_past_deadline(&mut shell);
    shell.apply_ime(&Ime::Commit("cdefg".to_owned()));
    assert!(wait_for_arrivals(&mut shell));
    buffers.draw(&mut shell);
    assert_eq!(read_field_edit(&shell).text(), "abcd");
    buffers.draw(&mut shell);
    assert!(shell.view(0).is_running());
    let sent = shell.view(0).read_guest_splice().unwrap();
    assert_eq!(
        [sent.splice.base_len, sent.splice.start, sent.splice.removed],
        [0, 0, 0]
    );
    assert_eq!(sent.inserted, "abcd");
}

// Catches a key that reaches a guest only under the capture, a key or text that reaches a page of the Host, a key whose text is
// lost, and a field that takes the focus from the keyboard or from a click while the guest still holds a key it will never
// see go up.
#[test]
fn keys_reach_the_active_guest_without_the_capture_and_let_go_when_a_field_takes_them() {
    let files = GuestFiles::write("keys_without_capture", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    let key = Key::Character("w".into());
    assert!(shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, Some("w"), false));
    assert!(shell.has_redraw_request());
    buffers.draw(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.input_flags & FRAME_INPUT_HAS_CAPTURE, 0);
    assert_eq!(context.scancodes_down, scancode_bits(&[key::W]));
    let events = shell.view(0).read_guest_events();
    let kinds: Vec<_> = events.iter().map(|sent| sent.event.kind).collect();
    assert_eq!(kinds, [EVENT_KEY_DOWN, EVENT_TEXT_COMMITTED]);
    assert_eq!(events[1].text, "w");

    assert!(shell.focus_field(0, item_id(FIELD_ID_NAME, 0)));
    buffers.draw(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.scancodes_down, [0; 4]);
    let kinds: Vec<_> = (shell.view(0).read_guest_events().iter())
        .map(|sent| sent.event.kind)
        .collect();
    assert_eq!(kinds, [EVENT_KEY_UP]);

    shell.focus_field(0, 0);
    assert!(shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, None, false));
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, item_id(FIELD_ID_NAME, 1));
    buffers.draw(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.scancodes_down, [0; 4]);

    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    assert!(!shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, Some("w"), false));
    assert!(!shell.view(0).input.queue.has_waking_events());
}

// Catches an edit the focus leaves behind before a render carried it, which the next field drops, or which reaches the guest
// under the id of the field with the focus.
#[test]
fn an_edit_of_a_field_the_focus_left_reaches_its_guest_in_the_next_render() {
    let files = GuestFiles::write("departed_edit", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    let [first, second] = [0, 1].map(|index| item_id(FIELD_ID_NAME, index));
    assert!(shell.focus_field(0, first));
    shell.apply_ime(&Ime::Commit("ab".to_owned()));
    shell.view_mut(0).focus_field(second);
    shell.apply_ime(&Ime::Commit("c".to_owned()));
    buffers.draw(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.focused_id, second);
    assert_eq!(shell.view(0).read_guest_splice().unwrap().splice.field_id, first);
    assert_eq!(read_view_text(&shell, first), "ab");
    assert!(shell.has_redraw_request());
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, second), "c");
    assert_eq!(read_view_text(&shell, first), "ab");
}

// Catches an opening frame with no environment, an environment that a later frame repeats, and a locale the guest reads from
// the wrong place.
#[test]
fn the_opening_frame_of_a_guest_receives_the_environment_once() {
    let files = GuestFiles::write("environment", 1);
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("keys"), &TEST_KEY).unwrap();
    fs::write(&files.paths[0], packed.image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.update_environment(HostEnvironment {
        locale: "el-GR".to_owned(),
        utc_offset_minutes: 120,
        env_flags: ENV_DARK,
    });
    shell.render_opening_frame(1280, 800);
    let events = shell.view(0).read_guest_events();
    let environment = events[0].event.environment().unwrap();
    assert_eq!(events[0].text, "el-GR");
    let read = [
        environment.utc_offset_minutes as u16,
        environment.env_flags,
        environment.host_abi_version,
    ];
    assert_eq!(read, [120, ENV_DARK, nak_abi::ABI_VERSION]);
    let key = Key::Character("w".into());
    shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, None, false);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let kinds: Vec<_> = (shell.view(0).read_guest_events().iter())
        .map(|sent| sent.event.kind)
        .collect();
    assert_eq!(kinds, [EVENT_KEY_DOWN]);
}

// Catches a wheel over a page that cannot scroll that never reaches its guest, and one that reaches it in place of scrolling
// a page that can.
#[test]
fn a_wheel_reaches_the_guest_only_over_a_page_that_cannot_scroll() {
    let files = GuestFiles::write("wheel_to_guest", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "keys");
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).calculate_root_max_scroll(), 0);
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now()));
    buffers.draw(&mut shell);
    let wheels: Vec<_> = (shell.view(0).read_guest_events().iter())
        .filter_map(|sent| sent.event.wheel())
        .map(|wheel| wheel.delta_y_subpx)
        .collect();
    assert_eq!(wheels, [16]);

    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    assert!(shell.view(0).calculate_root_max_scroll() > 0);
    shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now());
    assert!(!shell.view(0).input.queue.has_waking_events());
}

// Catches a wheel near the top edge of a focused text area that reaches the guest, because the area was looked for at the
// pointer moved up and left by the corner of the View.
#[test]
fn a_wheel_near_the_top_edge_of_a_focused_text_area_stays_out_of_the_guest() {
    let files = GuestFiles::write("wheel_over_area", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "form");
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).calculate_root_max_scroll(), 0);
    click_view_element(&mut shell, &mut buffers, MESSAGE);
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let rect = view.solver().node_rect(find_view_element(view, MESSAGE));
    let [x, y] = [rect.x + rect.w / 2, rect.y + 2];
    assert_eq!(view.solver().find_hot_id(x, y), MESSAGE);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now());
    assert!(!shell.view(0).input.queue.has_waking_events());
}

// Catches a press on a label that leaves the focus where it was, or one that places a caret at the pointer on the label,
// so the letter typed after it does not replace the text of the field the label names.
#[test]
fn a_press_on_the_label_of_a_field_gives_the_field_the_focus() {
    let files = GuestFiles::write("label_focus", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "form");
    buffers.draw(&mut shell);
    click_label(&mut shell, &mut buffers, NAME);
    shell.apply_ime(&Ime::Commit("a".to_owned()));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, NAME), "a");
}

// Catches a press on the label of an open select that opens the list again, since the press reached the select before
// the list closed.
#[test]
fn a_press_on_the_label_of_a_select_opens_and_closes_its_list() {
    let files = GuestFiles::write("select_label", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    let is_open = |shell: &Shell| has_view_element(shell.view(0), select_list_id(SHOWCASE_VIEW_SELECT));
    click_label(&mut shell, &mut buffers, SHOWCASE_VIEW_SELECT);
    buffers.draw(&mut shell);
    assert!(is_open(&shell));
    click_label(&mut shell, &mut buffers, SHOWCASE_VIEW_SELECT);
    buffers.draw(&mut shell);
    assert!(!is_open(&shell));
}

// Catches a read only field whose text a typed letter changes in the guest, or one that takes no focus or that a copy
// leaves out.
#[test]
fn a_read_only_field_keeps_its_text_and_copies_it() {
    let files = GuestFiles::write("read_only_field", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    let text = read_view_text(&shell, READ_ONLY_FIELD).to_owned();
    assert!(shell.focus_field(0, READ_ONLY_FIELD));
    shell.edit_focused_text(|edit| {
        edit.insert("x");
        true
    });
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, READ_ONLY_FIELD), text);
    assert_eq!(shell.collect_text_to_copy(), Some(text));
}

// Catches a field with a wrong value that keeps the border and the flags of a valid one after Submit with the name empty.
#[test]
fn a_field_with_a_wrong_value_has_its_border_in_the_danger_color() {
    let files = GuestFiles::write("invalid_field", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "form");
    buffers.draw(&mut shell);
    let read_name = |shell: &Shell| {
        let view = shell.view(0);
        view.solver().elements()[find_view_element(view, NAME)]
    };
    let valid = read_name(&shell);
    click_view_element(&mut shell, &mut buffers, SUBMIT);
    buffers.draw(&mut shell);
    let wrong = read_name(&shell);
    assert_ne!(wrong.a11y_flags & A11Y_INVALID, 0);
    assert_ne!(wrong.border_color, valid.border_color);
}

// Catches a form that sends an email with characters an address does not hold, and a Submit of a valid form that leaves
// the form as it was until another input reaches the guest. The frame of the press shows the send.
#[test]
fn a_form_refuses_a_wrong_email_and_shows_its_send_in_the_frame_of_the_press() {
    let files = GuestFiles::write("form_send", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "form");
    buffers.draw(&mut shell);
    let email = id("email");
    for (field, text) in [
        (NAME, "Ada"),
        (email, "fdsfd3#@rfds/.fdsfd"),
        (id("password"), "secret123"),
    ] {
        click_view_element(&mut shell, &mut buffers, field);
        shell.apply_ime(&Ime::Commit(text.to_owned()));
        buffers.draw(&mut shell);
    }
    let country = id("country");
    for target in [country, option_id(country, 1), id("terms"), SUBMIT] {
        click_view_element(&mut shell, &mut buffers, target);
        buffers.draw(&mut shell);
    }
    let view = shell.view(0);
    assert!(has_view_element(view, SUBMIT));
    let wrong = view.solver().elements()[find_view_element(view, email)];
    assert_ne!(wrong.a11y_flags & A11Y_INVALID, 0);
    click_label(&mut shell, &mut buffers, email);
    shell.apply_ime(&Ime::Commit("ada@example.com".to_owned()));
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, SUBMIT);
    buffers.draw(&mut shell);
    assert!(!has_view_element(shell.view(0), SUBMIT));
}

// Catches a paste past the room of one input region that is lost, sent once and cut, or that keeps the frames coming once
// the guest holds all of it.
#[test]
fn a_paste_past_the_room_of_one_frame_reaches_the_guest_whole_over_several_frames() {
    let files = GuestFiles::write("long_paste", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    assert!(shell.focus_field(0, NOTES));
    let budget = (nak_abi::nak_file::DEFAULT_FRAME_ARENA_BYTES / nak_abi::frame::MAX_HOST_INPUT_DIVISOR) as usize;
    let pasted = "αβγ 0123456789\n".repeat(budget / 8);
    assert!(shell.edit_focused_text(|edit| {
        edit.paste(&pasted);
        true
    }));
    let mut frames = 0;
    while shell.has_redraw_request() && frames < 8 {
        buffers.draw(&mut shell);
        frames += 1;
    }
    assert!(frames >= 3, "{frames} frames");
    assert_eq!(read_view_text(&shell, NOTES), pasted);
}

// Catches the text typed into a second field while a long paste of the first one still goes to the guest in parts, which
// the next move of the focus drops, and a field the focus comes back to in the middle of its paste, whose next key makes
// the splice cut the rest of the paste away.
#[test]
fn every_edit_the_focus_leaves_during_a_long_paste_reaches_the_guest() {
    let budget = (nak_abi::nak_file::DEFAULT_FRAME_ARENA_BYTES / nak_abi::frame::MAX_HOST_INPUT_DIVISOR) as usize;
    let pasted = "αβγ 0123456789\n".repeat(budget / 8);
    let [first, second] = [0, 1].map(|index| item_id(FIELD_ID_NAME, index));
    let draw_all = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        for _ in 0..12 {
            if !shell.has_redraw_request() {
                break;
            }
            buffers.draw(shell);
        }
    };
    let paste_into_notes = |shell: &mut Shell| {
        assert!(shell.focus_field(0, NOTES));
        assert!(shell.edit_focused_text(|edit| {
            edit.paste(&pasted);
            true
        }));
    };

    let files = GuestFiles::write("departed_paste", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    paste_into_notes(&mut shell);
    assert!(shell.focus_field(0, first));
    assert_eq!(shell.view(0).input.departed_edits.len(), 1);
    shell.apply_ime(&Ime::Commit("ab".to_owned()));
    assert!(shell.focus_field(0, second));
    draw_all(&mut shell, &mut buffers);
    assert_eq!(read_view_text(&shell, first), "ab");
    assert_eq!(read_view_text(&shell, NOTES), pasted);

    let files = GuestFiles::write("revived_paste", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    paste_into_notes(&mut shell);
    assert!(shell.focus_field(0, first));
    assert!(shell.focus_field(0, NOTES));
    assert!(shell.view(0).input.departed_edits.is_empty());
    shell.view_mut(0).place_field_caret_at_end();
    shell.apply_ime(&Ime::Commit("Z".to_owned()));
    draw_all(&mut shell, &mut buffers);
    assert_eq!(read_view_text(&shell, NOTES), pasted + "Z");
}

// Catches a departed field popped when its last paste chunk leaves expected_text None while TEXT_SUBMITTED is still pending,
// silently dropping the Enter the user pressed before focus moved away.
#[test]
fn a_departed_field_with_a_chunked_paste_still_delivers_its_enter() {
    let budget = (nak_abi::nak_file::DEFAULT_FRAME_ARENA_BYTES / nak_abi::frame::MAX_HOST_INPUT_DIVISOR) as usize;
    let pasted = "a".repeat(budget * 3 + budget / 2);
    let first = item_id(FIELD_ID_NAME, 0);
    let text_flags = FRAME_INPUT_TEXT_EDITED | FRAME_INPUT_TEXT_SUBMITTED;
    let files = GuestFiles::write("departed_enter", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    assert!(shell.focus_field(0, NOTES));
    assert!(shell.edit_focused_text(|edit| {
        edit.paste(&pasted);
        true
    }));
    assert!(shell.apply_field_key(&Key::Named(NamedKey::Enter), true));
    assert!(shell.focus_field(0, first));
    assert_eq!(shell.view(0).input.departed_edits.len(), 1);
    let mut submitted_frames = 0u32;
    for _ in 0..12 {
        if !shell.has_redraw_request() {
            break;
        }
        buffers.draw(&mut shell);
        let flags = shell.view(0).read_guest_frame_context().input_flags & text_flags;
        assert_ne!(flags, text_flags);
        if flags == FRAME_INPUT_TEXT_SUBMITTED {
            submitted_frames += 1;
        }
    }
    assert_eq!(read_view_text(&shell, NOTES), pasted);
    assert_eq!(submitted_frames, 1);
    assert!(shell.view(0).input.departed_edits.is_empty());
}

// Catches a control of a page of the Host with the keyboard focus that asks for a frame on every turn of the event loop, as
// a focus a guest has not seen does.
#[test]
fn a_focused_control_of_the_settings_page_asks_for_no_more_frames() {
    let dir = TempDir::create("shell-settings-focus-idle");
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert!(shell.move_keyboard_focus(false));
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert_ne!(shell.view(0).focused_id(), 0);
    assert!(!shell.has_redraw_request());
}

// Catches an engine switch that empties the queue of a guest that goes on in the same memory, so a key it holds never goes
// up, and a reload with a button held that later sends the release to a guest that never saw the press.
#[test]
fn an_engine_switch_keeps_the_held_keys_and_a_reload_cancels_the_held_button() {
    let files = GuestFiles::write("engine_input", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    let key = Key::Character("w".into());
    assert!(shell.send_key_press(0, PhysicalKey::Code(KeyCode::KeyW), &key, Some("w"), false));
    shell.apply_shell_action(ENGINE, 1280, 800);
    shell.wait_for_job_out(0);
    buffers.draw(&mut shell);
    assert_ne!(shell.view(0).read_guest_frame_context().scancodes_down, [0; 4]);

    let rect = shell.calculate_view_rects()[0];
    let [x, y] = [rect.min_x + 40, rect.min_y + 200].map(f64::from);
    shell.apply_pointer_move(PhysicalPosition::new(x, y));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    assert_eq!(shell.input.pointer_guest_view, Some(0));
    shell.reload_view(0, 1280, 800);
    assert_eq!(shell.input.pointer_guest_view, None);
}

// Catches a pane that loses the activation and keeps the keyboard focus and the ring of a control, so its guest still reads
// that control as `focused_id` while Enter goes to the other pane.
#[test]
fn a_pane_that_loses_the_activation_loses_its_keyboard_focus() {
    let files = GuestFiles::write("blur_pane", 2);
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
    for path in &files.paths {
        fs::write(path, &packed.image).unwrap();
    }
    let mut buffers = FrameBuffers::new();
    let mut shell = open_two_guests(&files);
    buffers.draw(&mut shell);
    let active = shell.tab().active_view;
    assert!(shell.move_keyboard_focus(false));
    assert_ne!(shell.view(active).input.focus_ring_id, 0);
    shell.activate_view(1 - active);
    let view = shell.view(active);
    assert_eq!([view.focused_id(), view.input.focus_ring_id], [0, 0]);
}

// Catches a first Tab with no focus that finds nothing or skips the buttons of a guest, a focus above the part of the page in
// sight that the page does not scroll to or leaves under its stuck bar, an Enter or a Space on a focused button that presses
// nothing, a focus that stays on a button behind a modal the guest opened, a Tab that leaves the modal, a ring that is not
// drawn or stays drawn, and a press with the mouse that keeps the ring.
#[test]
fn tab_walks_the_controls_of_a_guest_and_enter_or_space_presses_the_one_with_focus() {
    let files = GuestFiles::write("keyboard_focus", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    assert!(shell.move_keyboard_focus(false));
    let first = shell.view(0).focused_id();
    let solver = shell.view(0).solver();
    assert_eq!(Some(first), solver.find_next_focus(0, false));
    assert!(shell.view(0).input.field_edit.is_none());

    let max_scroll_y = shell.view(0).calculate_root_max_scroll();
    assert!(max_scroll_y > 0);
    shell.view_mut(0).set_keyboard_focus(OPEN_MODAL);
    shell.view_mut(0).scroll_root_to(max_scroll_y);
    buffers.draw(&mut shell);
    assert!(shell.move_keyboard_focus(false));
    assert!(shell.view(0).read_root_scroll() < max_scroll_y);
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let solver = view.solver();
    let index = solver.find_focusable_index(view.focused_id()).unwrap();
    let bar = solver.node_rect(find_sticky_bar(solver.elements()));
    assert_eq!(bar.y, solver.node_rect(0).y);
    assert!(solver.node_rect(index).y >= bar.y + bar.h);

    shell.focus_field(0, 0);
    shell.view_mut(0).show_keyboard_focus(OPEN_MODAL);
    assert_eq!(shell.view(0).input.focus_ring_id, OPEN_MODAL);
    for _ in 0..CACHE_IDLE_FRAMES {
        buffers.draw(&mut shell);
    }
    let with_ring = buffers.draw(&mut shell).primitive_count;
    shell.view_mut(0).set_keyboard_focus(0);
    assert_eq!(buffers.draw(&mut shell).primitive_count + 1, with_ring);
    shell.view_mut(0).show_keyboard_focus(OPEN_MODAL);
    assert!(shell.press_keyboard_focus(1280, 800));
    assert!(!shell.view(0).input.queue.has_waking_events());
    buffers.draw(&mut shell);
    assert_eq!(read_frame_clicked_id(&shell), OPEN_MODAL);
    let view = shell.view(0);
    assert_eq!([view.focused_id(), view.input.focus_ring_id], [0, 0]);
    let mut stops = Vec::new();
    for _ in 0..3 {
        shell.move_keyboard_focus(false);
        stops.push(shell.view(0).focused_id());
    }
    assert_eq!(stops, [CLOSE_MODAL, CLOSE_MODAL, CLOSE_MODAL]);
    assert!(shell.press_keyboard_focus(1280, 800));
    buffers.draw(&mut shell);
    assert_eq!(read_frame_clicked_id(&shell), CLOSE_MODAL);

    buffers.draw(&mut shell);
    shell.move_keyboard_focus(false);
    assert_ne!(shell.view(0).input.focus_ring_id, 0);
    click_view_element(&mut shell, &mut buffers, OPEN_MODAL);
    let view = shell.view(0);
    assert_eq!([view.input.keyboard_focus, view.input.focus_ring_id], [0, 0]);
}

// Catches a control of the settings page that Enter or Space leaves as it was, and one that runs an action other than the one
// its click runs.
#[test]
fn enter_on_a_focused_control_of_the_settings_page_runs_its_action() {
    let dir = TempDir::create("shell-settings-keyboard");
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let always = find_settings_button(shell.view(0), &shell.settings, SettingsAction::AlwaysShowAddressBar);
    shell.view_mut(0).show_keyboard_focus(always.unwrap());
    assert!(shell.press_keyboard_focus(1280, 800));
    let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
    assert_eq!(written, "address_bar=always\n");
}

// Catches a choice group on the settings page that drops keyboard focus when selected via arrows or Space, stops moving on
// the next arrow, reacts to Alt or Ctrl arrows, leaves the newly focused choice off-screen after rescale, fails to exit
// cleanly on Tab, or writes to settings.cfg when activating an already-selected choice.
#[test]
fn about_settings_radio_arrows_keep_focus_and_update_settings() {
    let dir = TempDir::create("shell-settings-radio-arrows");
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 500);
    let mut buffers = FrameBuffers::new();
    buffers.draw_at(&mut shell, 1280, 500);
    let auto_hide = id("settings_auto_hide_address_bar");
    let always = id("settings_always_show_address_bar");
    shell.view_mut(0).show_keyboard_focus(auto_hide);
    // Activating the already-selected choice writes nothing to settings.cfg.
    assert!(shell.press_keyboard_focus(1280, 800));
    assert!(!dir.path.join("settings.cfg").exists());

    // Alt+ArrowRight and Ctrl+ArrowRight do not move the radio or write settings.cfg.
    for modifier in [ModifiersState::ALT, ModifiersState::CONTROL] {
        shell.modifiers = modifier;
        assert_eq!(
            shell.apply_focused_control_key(
                PhysicalKey::Code(KeyCode::ArrowRight),
                &Key::Named(NamedKey::ArrowRight),
                None,
                false,
                [1280, 800],
            ),
            None
        );
    }
    shell.modifiers = ModifiersState::empty();
    assert_eq!(shell.view(0).focused_id(), auto_hide);
    assert!(!dir.path.join("settings.cfg").exists());

    // ArrowRight moves focus to Always, writes settings.cfg, preserves focus across rebuild, and scrolls into the new rect.
    assert_eq!(
        shell.apply_focused_control_key(
            PhysicalKey::Code(KeyCode::ArrowRight),
            &Key::Named(NamedKey::ArrowRight),
            None,
            false,
            [1280, 800],
        ),
        Some(true)
    );
    assert_eq!(
        fs::read_to_string(dir.path.join("settings.cfg")).unwrap(),
        "address_bar=always\n"
    );
    assert_eq!(shell.view(0).focused_id(), always);
    assert_eq!(shell.view(0).input.focus_ring_id, always);
    buffers.draw_at(&mut shell, 1280, 500);
    let view_rect = shell.calculate_view_rects()[0];
    let view = shell.view(0);
    let always_rect = view.solver().node_rect(find_view_element(view, always));
    assert!(always_rect.y >= view_rect.min_y && always_rect.y + always_rect.h <= view_rect.max_y);

    // Shift+ArrowLeft moves back to Auto-hide (Shift stays allowed like scroll) and keeps focus on it.
    shell.modifiers = ModifiersState::SHIFT;
    assert_eq!(
        shell.apply_focused_control_key(
            PhysicalKey::Code(KeyCode::ArrowLeft),
            &Key::Named(NamedKey::ArrowLeft),
            None,
            true,
            [1280, 800],
        ),
        Some(true)
    );
    shell.modifiers = ModifiersState::empty();
    assert_eq!(
        fs::read_to_string(dir.path.join("settings.cfg")).unwrap(),
        "address_bar=auto_hide\n"
    );
    assert_eq!(shell.view(0).focused_id(), auto_hide);
    assert_eq!(shell.view(0).input.focus_ring_id, auto_hide);

    // Tab leaves the radio group for the next control (does not land on Always or wrap to the top of the page).
    assert!(shell.move_keyboard_focus(false));
    let after_group = shell.view(0).focused_id();
    assert_ne!(after_group, 0);
    assert_ne!(after_group, auto_hide);
    assert_ne!(after_group, always);
    assert_ne!(after_group, shell.view(0).solver().find_next_focus(0, false).unwrap());
}

// Catches a zoom slider of the settings page that zooms the page under the pointer during a drag, a thumb that stays at
// the press, a drag that lets another pane or a control take the pointer, a release that keeps the old zoom, a drag that
// a lost focus, the address bar or a new tab leaves on the page or applies, an arrow or End that leaves the zoom or
// writes settings.cfg at the end of the track, a page key that the slider keeps from the page, and a release that
// applies a zoom left behind by a drag that ended another way
#[test]
fn a_zoom_slider_of_the_settings_page_shows_its_drag_and_applies_it_on_release_and_on_each_key() {
    let dir = TempDir::create("shell-settings-zoom-slider");
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    let page_zoom = id("settings_default_zoom");
    let last = ZOOM_STEPS.len() - 1;
    let show_slider = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        buffers.draw(shell);
        shell.view_mut(0).show_keyboard_focus(page_zoom);
        buffers.draw(shell);
        let view = shell.view(0);
        (view.solver()).calculate_content_rect(find_view_element(view, page_zoom))
    };
    let track = show_slider(&mut shell, &mut buffers);
    let middle_y = (track.min_y + track.max_y) / 2;
    let span = i32::from(ZOOM_STEPS[last] - ZOOM_STEPS[0]);
    let find_step_x = |step: usize| {
        let offset = i32::from(ZOOM_STEPS[step] - ZOOM_STEPS[0]);
        track.min_x + (track.max_x - track.min_x) * offset / span
    };
    let move_to =
        |shell: &mut Shell, x: i32| shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(middle_y)));
    let find_thumb_x = |shell: &Shell| {
        let view = shell.view(0);
        let slider = find_view_element(view, page_zoom);
        let elements = view.solver().elements();
        let thumb = (elements.iter())
            .rposition(|element| element.parent_index as usize == slider)
            .unwrap();
        let rect = view.solver().node_rect(thumb);
        rect.x + rect.w / 2
    };
    let read_written = || fs::read_to_string(dir.path.join("settings.cfg")).ok();
    let set_default_zoom = |step: usize| Some(SettingsAction::SetDefaultZoom(ZOOM_STEPS[step]));

    move_to(&mut shell, find_step_x(7));
    press_left(&mut shell);
    assert_eq!(shell.settings.dragged_zoom, set_default_zoom(7));
    assert!(move_to(&mut shell, find_step_x(last) + 40));
    buffers.draw(&mut shell);
    assert!(find_thumb_x(&shell).abs_diff(track.max_x) <= 1);
    assert_eq!(shell.view(0).scale_permille(), 1000);
    let view = shell.view(0);
    let shown_track = (view.solver()).calculate_content_rect(find_view_element(view, page_zoom));
    assert_eq!(shown_track, track);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(track.max_x + 40), 0.0));
    assert_eq!(shell.find_pointer_view(shell.find_shell_hot_id()), Some(0));
    assert_eq!(shell.pick_cursor_icon(false), CursorIcon::Default);
    assert_eq!(read_written(), None);
    assert!(release_left(&mut shell));
    assert_eq!(shell.settings.dragged_zoom, None);
    assert_eq!(shell.settings.values.default_zoom_pct, ZOOM_STEPS[last]);
    let full_zoom = compose_scale(DEFAULT_SCALE_PERMILLE, ZOOM_STEPS[last]);
    assert_eq!(shell.view(0).scale_permille(), full_zoom);
    let written = format!("default_zoom={}\n", ZOOM_STEPS[last]);
    assert_eq!(read_written(), Some(written));

    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).focused_id(), page_zoom);
    assert_eq!(press_control_key(&mut shell, NamedKey::End), Some(false));
    assert_eq!(press_control_key(&mut shell, NamedKey::ArrowLeft), Some(true));
    assert_eq!(shell.settings.values.default_zoom_pct, ZOOM_STEPS[last - 1]);
    assert_eq!(press_control_key(&mut shell, NamedKey::Home), Some(true));
    let written = format!("default_zoom={}\n", ZOOM_STEPS[0]);
    assert_eq!(read_written(), Some(written));
    assert_eq!(press_control_key(&mut shell, NamedKey::PageDown), None);

    let track = show_slider(&mut shell, &mut buffers);
    let at_end = PhysicalPosition::new(f64::from(track.max_x - 1), f64::from(track.min_y + 4));
    let ends: [fn(&mut Shell); 3] = [
        |shell| assert!(shell.apply_focus_loss()),
        |shell| shell.focus_address(),
        |shell| {
            shell.apply_shell_action(NEW_TAB, 1280, 800);
        },
    ];
    for end in ends {
        shell.apply_pointer_move(at_end);
        press_left(&mut shell);
        assert_eq!(shell.settings.dragged_zoom, set_default_zoom(last));
        end(&mut shell);
        assert_eq!(shell.settings.dragged_zoom, None);
        release_left(&mut shell);
        assert_eq!(shell.settings.values.default_zoom_pct, ZOOM_STEPS[0]);
        shell.close_address_edit();
        shell.select_tab(0);
        show_slider(&mut shell, &mut buffers);
    }
    shell.settings.dragged_zoom = set_default_zoom(last);
    release_left(&mut shell);
    assert_eq!(shell.settings.values.default_zoom_pct, ZOOM_STEPS[0]);
}

// Catches a drag that sends an app a value computed over the box of an element that took the id of its slider
#[test]
fn a_drag_whose_id_names_an_element_without_the_slider_block_sends_no_value() {
    let files = GuestFiles::write("slider_gone", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_slider(&files, &mut buffers);
    let track = find_slider_track(&shell, SHOWCASE_SLIDER);
    for (id, takes_value) in [(SHOWCASE_PRIMARY, false), (SHOWCASE_SLIDER, true)] {
        assert!(shell.view(0).solver().find_focusable_index(id).is_some());
        shell.mode = Mode::Dragging(Drag::Value { view_index: 0, id });
        move_across(&mut shell, track, if takes_value { 600 } else { 400 });
        assert_eq!(shell.view(0).has_unsent_events(), takes_value);
        shell.mode = Mode::Idle;
    }
}

// Catches radio group arrow keys that scroll a scrollable page, leak to the guest as key events, fail to deliver
// clicked_id, fail to exit cleanly when Tab follows an arrow before the next frame, or scroll on a single-radio group.
#[test]
fn radio_group_arrows_move_focus_and_click_without_scrolling_the_page() {
    let files = GuestFiles::write("shell_radio_group", 1);
    let mut buffers = FrameBuffers::new();
    let element = |id, parent_index, role, a11y_flags, height| UiElement {
        id,
        parent_index,
        role,
        a11y_flags,
        width: 120,
        height,
        ..Default::default()
    };
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
            width: 800,
            height: 600,
            ..Default::default()
        },
        element(10, 0, ROLE_RADIO_GROUP, 0, 120),
        UiElement {
            parent_index: 1,
            layout_flags: CONTAINER_ROW,
            width: 600,
            height: 40,
            ..Default::default()
        },
        element(11, 2, ROLE_RADIO, A11Y_TOGGLED, 30),
        element(0, 2, 0, 0, 10),
        element(12, 2, ROLE_RADIO, 0, 30),
        element(13, 2, ROLE_RADIO, A11Y_DISABLED, 30),
        element(14, 1, ROLE_RADIO, 0, 30),
        element(20, 0, ROLE_RADIO_GROUP, 0, 40),
        element(21, 8, ROLE_RADIO, A11Y_TOGGLED, 30),
        element(25, 0, ROLE_RADIO_GROUP, 0, 40),
        element(26, 10, ROLE_RADIO, 0, 30),
        element(30, 0, ROLE_BUTTON, 0, 30),
        element(0, 0, 0, 0, 2000),
    ];
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    assert!(shell.view(0).calculate_root_max_scroll() > 0);

    let press_page_key = |shell: &mut Shell, code: KeyCode, key: NamedKey, repeat: bool| {
        let logical = Key::Named(key);
        if key == NamedKey::Tab {
            return shell.move_keyboard_focus(shell.modifiers.shift_key());
        }
        if let Some(handled) =
            shell.apply_focused_control_key(PhysicalKey::Code(code), &logical, None, repeat, [1280, 800])
        {
            return handled;
        }
        if shell.apply_scroll_key(&logical, Instant::now()) {
            return true;
        }
        let index = shell.tab().active_view;
        shell.send_key_press(index, PhysicalKey::Code(code), &logical, None, repeat)
    };

    // Tab enters the first group on radio 11, then stops once on groups 21 and 26, then button 30.
    assert!(press_page_key(&mut shell, KeyCode::Tab, NamedKey::Tab, false));
    assert_eq!(shell.view(0).focused_id(), 11);
    assert!(press_page_key(&mut shell, KeyCode::Tab, NamedKey::Tab, false));
    assert_eq!(shell.view(0).focused_id(), 21);
    assert!(press_page_key(&mut shell, KeyCode::Tab, NamedKey::Tab, false));
    assert_eq!(shell.view(0).focused_id(), 26);
    assert!(press_page_key(&mut shell, KeyCode::Tab, NamedKey::Tab, false));
    assert_eq!(shell.view(0).focused_id(), 30);

    // Back to radio 11, ArrowDown moves to 12, queues clicked_id 12, does not scroll, and does not send a key event.
    shell.view_mut(0).show_keyboard_focus(11);
    assert!(press_page_key(
        &mut shell,
        KeyCode::ArrowDown,
        NamedKey::ArrowDown,
        false,
    ));
    assert_eq!(shell.view(0).focused_id(), 12);
    assert_eq!(shell.view(0).input.pending_click, Some(12));
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert!(!shell.view(0).input.queue.has_waking_events());
    // Immediate Tab before the next frame exits the group to 21 without jumping back to 11.
    assert!(press_page_key(&mut shell, KeyCode::Tab, NamedKey::Tab, false));
    assert_eq!(shell.view(0).focused_id(), 21);

    // ArrowDown on toggled single-radio group 21 consumes the key without scrolling, clicking, or queueing a key event.
    shell.view_mut(0).input.pending_click = None;
    assert!(press_page_key(
        &mut shell,
        KeyCode::ArrowDown,
        NamedKey::ArrowDown,
        false,
    ));
    assert_eq!(shell.view(0).focused_id(), 21);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert_eq!(shell.view(0).input.pending_click, None);
    assert!(!shell.view(0).input.queue.has_waking_events());

    // ArrowDown on untoggled single-radio group 26 consumes the key without scrolling and queues clicked_id 26.
    shell.view_mut(0).show_keyboard_focus(26);
    assert!(press_page_key(
        &mut shell,
        KeyCode::ArrowDown,
        NamedKey::ArrowDown,
        false,
    ));
    assert_eq!(shell.view(0).focused_id(), 26);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert_eq!(shell.view(0).input.pending_click, Some(26));
    assert!(!shell.view(0).input.queue.has_waking_events());

    // Arrow wrap with repeat=true steps 12 to 14 and wraps 14 back to 11, delivering clicked_id on draw.
    shell.view_mut(0).show_keyboard_focus(12);
    assert!(press_page_key(
        &mut shell,
        KeyCode::ArrowRight,
        NamedKey::ArrowRight,
        true,
    ));
    assert_eq!(shell.view(0).focused_id(), 14);
    buffers.draw(&mut shell);
    assert_eq!(read_frame_clicked_id(&shell), 14);
    assert!(press_page_key(
        &mut shell,
        KeyCode::ArrowRight,
        NamedKey::ArrowRight,
        true,
    ));
    assert_eq!(shell.view(0).focused_id(), 11);
    buffers.draw(&mut shell);
    assert_eq!(read_frame_clicked_id(&shell), 11);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
}

// Catches a press with the mouse that leaves its control without the keyboard focus, so the arrows after a click on a
// radio, a slider or a choice of about:settings do not move it and Tab starts again from the top, a focus ring drawn by a
// press, a press on a disabled control or on a field that takes the focus away, and a press on the page that keeps it
#[test]
fn a_press_gives_its_control_the_keyboard_focus_without_a_ring() {
    let files = GuestFiles::write("press_focus", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let press_arrow = |shell: &mut Shell, key: NamedKey, code: KeyCode| {
        shell.apply_focused_control_key(PhysicalKey::Code(code), &Key::Named(key), None, false, [1280, 800])
    };
    let [small, medium] = [0, 1].map(|index| item_id(SHOWCASE_SIZE_ID_NAME, index));
    click_view_element(&mut shell, &mut buffers, small);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).focused_id(), small);
    assert_eq!(shell.view(0).input.focus_ring_id, 0);
    let arrow_down = press_arrow(&mut shell, NamedKey::ArrowDown, KeyCode::ArrowDown);
    assert_eq!(arrow_down, Some(true));
    assert_eq!(shell.view(0).focused_id(), medium);
    click_view_element(&mut shell, &mut buffers, DISABLED_ID);
    assert_eq!(shell.view(0).focused_id(), medium);

    click_view_element(&mut shell, &mut buffers, SHOWCASE_SLIDER);
    buffers.draw(&mut shell);
    let scroll = shell.view(0).read_root_scroll();
    let arrow_right = press_arrow(&mut shell, NamedKey::ArrowRight, KeyCode::ArrowRight);
    assert!(arrow_right.is_some());
    assert_eq!(shell.view(0).read_root_scroll(), scroll);

    click_view_element(&mut shell, &mut buffers, id("primary"));
    assert!(shell.move_keyboard_focus(false));
    assert_eq!(shell.view(0).focused_id(), id("secondary"));

    let field = item_id(FIELD_ID_NAME, 0);
    click_view_element(&mut shell, &mut buffers, field);
    assert_eq!(shell.view(0).input.keyboard_focus, 0);
    assert_eq!(shell.view(0).focused_id(), field);

    click_view_element(&mut shell, &mut buffers, id("primary"));
    let page = shell.view(0).solver().node_rect(0);
    let background = [page.x + 4, page.y + page.h / 2];
    assert_eq!(shell.view(0).solver().find_hot_id(background[0], background[1]), 0);
    shell.apply_pointer_move(PhysicalPosition::new(
        f64::from(background[0]),
        f64::from(background[1]),
    ));
    press_left(&mut shell);
    release_left(&mut shell);
    assert_eq!(shell.view(0).focused_id(), 0);

    let dir = TempDir::create("shell-press-focus-settings");
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    let always = id("settings_always_show_address_bar");
    click_view_element(&mut shell, &mut buffers, always);
    buffers.draw(&mut shell);
    assert!(shell.settings.values.always_shows_address_bar);
    assert_eq!(shell.view(0).focused_id(), always);
    assert_eq!(shell.view(0).input.focus_ring_id, 0);
}

// Catches a Host that does not turn the place of the pointer across a slider into its value, a value that does not reach
// the app, a drag that a right click drops, a release that leaves the app asleep, and a press on another control after
// the drag that moves the slider
#[test]
fn a_slider_of_the_showcase_follows_a_drag_to_its_release() {
    let files = GuestFiles::write("slider_drag", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_slider(&files, &mut buffers);
    let track = find_slider_track(&shell, SHOWCASE_SLIDER);
    move_across(&mut shell, track, 250);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    draw_guest_frame(&mut shell, &mut buffers);
    assert_eq!(shell.view(0).read_guest_frame_context().pressed_id, SHOWCASE_SLIDER);
    assert!(is_near_place(track, read_slider_permille(&shell, SHOWCASE_SLIDER), 250));
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    move_across(&mut shell, track, 750);
    shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
    draw_guest_frame(&mut shell, &mut buffers);
    assert!(is_near_place(track, read_slider_permille(&shell, SHOWCASE_SLIDER), 750));
    move_across(&mut shell, track, 1500);
    draw_guest_frame(&mut shell, &mut buffers);
    assert_eq!(read_slider_permille(&shell, SHOWCASE_SLIDER), 1000);
    release_left(&mut shell);
    draw_guest_frame(&mut shell, &mut buffers);
    assert_eq!(shell.view(0).read_guest_frame_context().pressed_id, 0);
    let [x, y] = bring_view_element_into_view(&mut shell, &mut buffers, id("primary"), [1280, 800]);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    press_left(&mut shell);
    draw_guest_frame(&mut shell, &mut buffers);
    release_left(&mut shell);
    assert_eq!(read_slider_permille(&shell, SHOWCASE_SLIDER), 1000);
}

// Catches a block of the focused slider that the Host does not read, and the places of its keys read in another order
#[test]
fn a_focused_slider_of_the_showcase_steps_by_its_keys() {
    let files = GuestFiles::write("slider_keys", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_slider(&files, &mut buffers);
    shell.view_mut(0).show_keyboard_focus(SHOWCASE_SLIDER);
    let mut press_key = |key: NamedKey| {
        assert_eq!(press_control_key(&mut shell, key), Some(true), "{key:?}");
        draw_guest_frame(&mut shell, &mut buffers);
        read_slider_permille(&shell, SHOWCASE_SLIDER)
    };
    assert_eq!(press_key(NamedKey::End), 1000);
    assert_eq!(
        [press_key(NamedKey::ArrowLeft), press_key(NamedKey::ArrowDown)],
        [990, 980]
    );
    assert_eq!(
        [press_key(NamedKey::ArrowRight), press_key(NamedKey::ArrowUp)],
        [990, 1000]
    );
    assert_eq!(
        [press_key(NamedKey::PageDown), press_key(NamedKey::PageUp)],
        [900, 1000]
    );
    assert_eq!([press_key(NamedKey::Home), press_key(NamedKey::ArrowUp)], [0, 10]);
}

// Catches a queue that keeps every value of a drag, so an app that renders once shows the first place of the pointer
#[test]
fn a_slider_of_an_app_that_did_not_render_takes_the_last_place_of_its_drag() {
    let files = GuestFiles::write("slider_last_value", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_slider(&files, &mut buffers);
    let track = find_slider_track(&shell, SHOWCASE_SLIDER);
    move_across(&mut shell, track, 100);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    for permille in [300, 500, 900] {
        move_across(&mut shell, track, permille);
    }
    draw_guest_frame(&mut shell, &mut buffers);
    assert!(is_near_place(track, read_slider_permille(&shell, SHOWCASE_SLIDER), 900));
    release_left(&mut shell);
    draw_guest_frame(&mut shell, &mut buffers);
    assert!(is_near_place(track, read_slider_permille(&shell, SHOWCASE_SLIDER), 900));
}

// Catches a place of the Host that an app turns into a step other than the nearest, a slider with `.evenly()` that reads
// the places of its values or one without it that reads even places, an arrow that lands past the next step, and a page
// key that a slider with steps keeps from the page
#[test]
fn a_slider_with_steps_of_an_app_takes_the_nearest_step_and_leaves_the_page_keys_to_the_page() {
    const PLACES: [(u64, [i32; 2]); 2] = [(id("by_value"), [286, 1000]), (id("evenly"), [500, 750])];
    let files = GuestFiles::write("slider_steps", 1);
    let mut shell = open_workspace_guest(&files, "steps");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    for (slider, [nearest, next]) in PLACES {
        let track = find_slider_track(&shell, slider);
        move_across(&mut shell, track, 100);
        buffers.draw(&mut shell);
        press_left(&mut shell);
        move_across(&mut shell, track, 560);
        release_left(&mut shell);
        draw_guest_frame(&mut shell, &mut buffers);
        assert_eq!(read_slider_permille(&shell, slider), nearest);
        assert_eq!(press_control_key(&mut shell, NamedKey::ArrowRight), Some(true));
        draw_guest_frame(&mut shell, &mut buffers);
        assert_eq!(read_slider_permille(&shell, slider), next);
        assert_eq!(press_control_key(&mut shell, NamedKey::PageDown), None);
    }
}

// Catches a place past the end of the track that the Host sends to the app as the value of a key
#[test]
fn a_place_of_a_slider_block_past_the_track_reads_as_a_key_left_to_the_page() {
    let block = [5000 | u32::from(SLIDER_KEY_NONE) << 16, 1000 | 1001 << 16];
    let read = |key: NamedKey| find_slider_target(block, &Key::Named(key));
    assert_eq!([read(NamedKey::ArrowLeft), read(NamedKey::ArrowDown)], [None, None]);
    assert_eq!([read(NamedKey::ArrowRight), read(NamedKey::ArrowUp)], [None, None]);
    assert_eq!([read(NamedKey::PageDown), read(NamedKey::PageUp)], [Some(1000), None]);
    assert_eq!([read(NamedKey::Home), read(NamedKey::End)], [Some(0), Some(1000)]);
}

// Catches a place that gives another color, a square whose value grows downward, an event with the id of the part
// where the app reads the id of its picker, an alpha strip that moves the color, and a text of six digits that
// stays after the alpha strip changed the color
#[test]
fn a_press_in_the_square_and_a_drag_of_the_hue_strip_of_a_picker_set_its_color() {
    let files = GuestFiles::write("color_picker", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_color(&files, &mut buffers);
    let alpha_at_start = read_picker_rgba(&shell, SHOWCASE_COLOR) & 0xFF;
    press_part(&mut shell, &mut buffers, SHOWCASE_COLOR, [1000, 0]);
    let rgba = read_picker_rgba(&shell, SHOWCASE_COLOR);
    let [red, green, blue, alpha] = rgba.to_be_bytes();
    let ends = [red.max(green).max(blue), red.min(green).min(blue)];
    assert_eq!((ends, u32::from(alpha)), ([255, 0], alpha_at_start), "{rgba:#010x}");

    let hues = find_slider_track(&shell, SHOWCASE_COLOR + COLOR_HUE_ID_OFFSET);
    move_across(&mut shell, hues, 900);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    move_across(&mut shell, hues, 333);
    release_left(&mut shell);
    draw_guest_frame(&mut shell, &mut buffers);
    let rgba = read_picker_rgba(&shell, SHOWCASE_COLOR);
    let [red, green, blue, _] = rgba.to_be_bytes();
    assert!(red <= 10 && green == 255 && blue <= 10, "{rgba:#010x}");

    press_part(
        &mut shell,
        &mut buffers,
        SHOWCASE_COLOR + COLOR_ALPHA_ID_OFFSET,
        [500, 500],
    );
    let faded = read_picker_rgba(&shell, SHOWCASE_COLOR);
    assert_eq!(faded >> 8, rgba >> 8);
    assert!((faded & 0xFF).abs_diff(128) <= 2, "{faded:#010x}");
    let hex = read_view_text(&shell, SHOWCASE_COLOR + COLOR_HEX_ID_OFFSET);
    assert_eq!(hex, format!("#{faded:08X}"));
}

// Catches a hue over black whose handle stays where the kept solve of the View drew it, since no frame of the app
// follows
#[test]
fn a_black_of_a_picker_moves_the_handle_of_its_hue_by_its_keys() {
    let files = GuestFiles::write("color_black", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_color(&files, &mut buffers);
    press_part(&mut shell, &mut buffers, SHOWCASE_COLOR, [0, 1000]);
    assert_eq!(read_picker_rgba(&shell, SHOWCASE_COLOR), 0x0000_00FF);

    shell
        .view_mut(0)
        .show_keyboard_focus(SHOWCASE_COLOR + COLOR_HUE_ID_OFFSET);
    assert_eq!(press_control_key(&mut shell, NamedKey::Home), Some(true));
    for _ in 0..4 {
        buffers.draw(&mut shell);
    }
    assert_eq!(read_handle_place(&buffers, COLOR_FIELD_HUE)[0], 0);
    assert_eq!(press_control_key(&mut shell, NamedKey::PageUp), Some(true));
    buffers.draw(&mut shell);
    assert!((read_handle_place(&buffers, COLOR_FIELD_HUE)[0] - 100).abs() <= 4);
}

// Catches a hue set on a gray picker that another picker of the page takes or loses, and a picker without `.alpha()`
// that emits an alpha strip
#[test]
fn two_gray_pickers_of_an_app_keep_their_own_hues() {
    const PICKERS: [(u64, i32, usize); 2] = [(id("first"), 333, 1), (id("second"), 667, 2)];
    let files = GuestFiles::write("color_pickers", 1);
    let mut shell = open_workspace_guest(&files, "colors");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let solver = shell.view(0).solver();
    let parts = (0..solver.elements().len()).filter_map(|index| solver.find_color_block(index));
    let parts: Vec<u32> = parts.map(|[_, part]| part).collect();
    assert_eq!(parts, [COLOR_FIELD_SQUARE, COLOR_FIELD_HUE].repeat(2));
    for (picker, hue, _) in PICKERS {
        press_part(&mut shell, &mut buffers, picker + COLOR_HUE_ID_OFFSET, [hue, 500]);
        assert_eq!(read_picker_rgba(&shell, picker), 0x8080_80FF);
    }
    for (picker, _, channel) in PICKERS {
        press_part(&mut shell, &mut buffers, picker, [1000, 0]);
        let rgba = read_picker_rgba(&shell, picker);
        let channels = rgba.to_be_bytes();
        let is_of_its_hue = (0..3).all(|other| {
            if other == channel {
                channels[other] == 255
            } else {
                channels[other] <= 10
            }
        });
        assert!(is_of_its_hue, "{rgba:#010x}");
    }
}

// Catches a typed color that does not reach the app, its blocks or its handles, and a text that is no color that
// changes them or leaves its field unmarked
#[test]
fn a_typed_hex_of_a_picker_moves_its_handles_and_a_text_that_is_no_color_leaves_them() {
    let files = GuestFiles::write("color_hex", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_color(&files, &mut buffers);
    let hex_field = SHOWCASE_COLOR + COLOR_HEX_ID_OFFSET;
    let hex_at_start = format!("#{:06X}", read_picker_rgba(&shell, SHOWCASE_COLOR) >> 8);
    assert_eq!(read_view_text(&shell, hex_field), hex_at_start);
    assert!(shell.focus_field(0, hex_field));
    let mut type_hex = |shell: &mut Shell, text: &str| {
        replace_focused_text(shell, text);
        draw_guest_frame(shell, &mut buffers);
        let view = shell.view(0);
        let field = view.solver().elements()[find_view_element(view, hex_field)];
        let places = [COLOR_FIELD_SQUARE, COLOR_FIELD_HUE].map(|part| read_handle_place(&buffers, part));
        (
            read_picker_rgba(shell, SHOWCASE_COLOR),
            places,
            field.a11y_flags & A11Y_INVALID != 0,
        )
    };
    let (rgba, [square, hues], is_wrong) = type_hex(&mut shell, "#00ff00");
    assert_eq!((rgba, is_wrong), (0x00FF_00FF, false));
    assert!((square[0] - 1000).abs() <= 4 && square[1].abs() <= 6, "{square:?}");
    assert!((hues[0] - 333).abs() <= 4, "{hues:?}");

    let (rgba, [_, kept_hues], is_wrong) = type_hex(&mut shell, "#00ff");
    assert_eq!((rgba, kept_hues, is_wrong), (0x00FF_00FF, hues, true));
    assert_eq!(read_view_text(&shell, hex_field), "#00ff");

    shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
    draw_guest_frame(&mut shell, &mut buffers);
    assert_eq!(read_view_text(&shell, hex_field), "#00FF00");
}

// Catches a color the app sets while its hex field has the focus that the text of the field puts back, and eight
// digits typed into a picker without `.alpha()` that set its color or leave its field unmarked
#[test]
fn a_color_an_app_sets_while_its_hex_field_has_the_focus_stays() {
    const PICKER: u64 = id("first");
    const SET_ON_ENTER: u32 = 0x3366_99FF;
    let files = GuestFiles::write("color_set", 1);
    let mut shell = open_workspace_guest(&files, "colors");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let hex_field = PICKER + COLOR_HEX_ID_OFFSET;
    let gray = read_picker_rgba(&shell, PICKER);
    assert!(shell.focus_field(0, hex_field));
    replace_focused_text(&mut shell, "#00ff0080");
    draw_guest_frame(&mut shell, &mut buffers);
    let view = shell.view(0);
    let field = view.solver().elements()[find_view_element(view, hex_field)];
    assert_eq!(read_picker_rgba(&shell, PICKER), gray);
    assert!(field.a11y_flags & A11Y_INVALID != 0);
    replace_focused_text(&mut shell, "#00ff00");
    draw_guest_frame(&mut shell, &mut buffers);
    assert_eq!(read_picker_rgba(&shell, PICKER), 0x00FF_00FF);
    shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
    buffers.draw(&mut shell);
    assert_eq!(read_picker_rgba(&shell, PICKER), SET_ON_ENTER);
    assert_eq!(read_view_text(&shell, hex_field), "#00ff00");
}

// Catches a second part that starts from the color of the last frame while the value of the first waits for the app
#[test]
fn two_parts_of_a_picker_pressed_before_the_app_draws_both_set_its_color() {
    let files = GuestFiles::write("color_two_parts", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_color(&files, &mut buffers);
    click_part(&mut shell, SHOWCASE_COLOR, [1000, 0]);
    click_part(&mut shell, SHOWCASE_COLOR + COLOR_ALPHA_ID_OFFSET, [500, 500]);
    draw_guest_frame(&mut shell, &mut buffers);
    let rgba = read_picker_rgba(&shell, SHOWCASE_COLOR);
    let [red, green, blue, alpha] = rgba.to_be_bytes();
    let ends = [red.max(green).max(blue), red.min(green).min(blue)];
    assert!(ends == [255, 0] && alpha.abs_diff(128) <= 2, "{rgba:#010x}");
}

// Catches a key that leaves the hue, the saturation and the value of a typed color and sends the color they give,
// which differs from the typed one by a step, and a key that leaves the alpha of a color and draws the frame again
#[test]
fn a_key_that_leaves_the_place_of_a_typed_color_sends_no_value() {
    let files = GuestFiles::write("color_same_place", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_color(&files, &mut buffers);
    assert!(shell.focus_field(0, SHOWCASE_COLOR + COLOR_HEX_ID_OFFSET));
    replace_focused_text(&mut shell, "#004BFA");
    draw_guest_frame(&mut shell, &mut buffers);
    assert_eq!(read_picker_rgba(&shell, SHOWCASE_COLOR), 0x004B_FAFF);
    shell.view_mut(0).show_keyboard_focus(SHOWCASE_COLOR);
    assert!(!shell.view(0).has_unsent_events());
    assert_eq!(press_control_key(&mut shell, NamedKey::End), Some(false));
    assert!(!shell.view(0).has_unsent_events() && shell.view(0).input.color_memory.is_empty());
    shell
        .view_mut(0)
        .show_keyboard_focus(SHOWCASE_COLOR + COLOR_ALPHA_ID_OFFSET);
    assert_eq!(press_control_key(&mut shell, NamedKey::End), Some(false));
    assert!(!shell.view(0).has_unsent_events());
}

// Catches a key of a focused part that moves the other axis, by another step or short of an end
#[test]
fn a_focused_part_of_a_picker_steps_by_its_keys() {
    let files = GuestFiles::write("color_keys", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_showcase_color(&files, &mut buffers);
    press_part(&mut shell, &mut buffers, SHOWCASE_COLOR, [500, 500]);
    let mut press_key = |shell: &mut Shell, part: u32, key: NamedKey| {
        assert_eq!(press_control_key(shell, key), Some(true), "{key:?}");
        draw_guest_frame(shell, &mut buffers);
        let view = shell.view(0);
        let rgba = read_picker_rgba(shell, SHOWCASE_COLOR);
        let color = resolve_hsv(&view.input.color_memory, SHOWCASE_COLOR, rgba);
        find_place(color, rgba, part).map(i32::from)
    };
    let square_steps = [
        (NamedKey::ArrowRight, [10, 0]),
        (NamedKey::ArrowUp, [0, -10]),
        (NamedKey::PageDown, [0, 100]),
        (NamedKey::ArrowLeft, [-10, 0]),
        (NamedKey::ArrowDown, [0, 10]),
        (NamedKey::PageUp, [0, -100]),
        (NamedKey::Home, [-1000, 0]),
        (NamedKey::End, [1000, 0]),
    ];
    let mut before = [500, 500];
    for (key, [across, down]) in square_steps {
        let place = press_key(&mut shell, COLOR_FIELD_SQUARE, key);
        let expected = [(before[0] + across).clamp(0, 1000), before[1] + down];
        assert!(
            place[0] == expected[0] && (place[1] - expected[1]).abs() <= 4,
            "{key:?} gives {place:?} after {before:?}"
        );
        before = place;
    }
    let strip_steps = [
        (NamedKey::Home, 0),
        (NamedKey::ArrowUp, 10),
        (NamedKey::ArrowRight, 20),
        (NamedKey::PageUp, 120),
        (NamedKey::End, 1000),
        (NamedKey::ArrowDown, 990),
        (NamedKey::ArrowLeft, 980),
        (NamedKey::PageDown, 880),
    ];
    shell
        .view_mut(0)
        .show_keyboard_focus(SHOWCASE_COLOR + COLOR_HUE_ID_OFFSET);
    for (key, expected) in strip_steps {
        let [place, _] = press_key(&mut shell, COLOR_FIELD_HUE, key);
        assert_eq!(place, expected, "{key:?}");
    }
}

// Catches a focused ROLE_SLIDER whose ARIA keys (arrows, Home, End, PageUp, PageDown, including repeats) get swallowed
// by page scroll on either axis and fail to reach the guest with focused_id set.
#[test]
fn slider_keys_reach_the_guest_ahead_of_page_scroll() {
    let files = GuestFiles::write("shell_slider_keys", 1);
    let mut buffers = FrameBuffers::new();
    let slider_id = 42;
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL | LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y,
            width: 800,
            height: 600,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            width: 2400,
            height: 400,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: CONTAINER_ROW,
            width: 2400,
            height: 40,
            ..Default::default()
        },
        UiElement {
            parent_index: 2,
            width: 400,
            height: 24,
            ..Default::default()
        },
        UiElement {
            id: slider_id,
            parent_index: 2,
            role: ROLE_SLIDER,
            width: 240,
            height: 24,
            ..Default::default()
        },
        UiElement {
            parent_index: 0,
            width: 2400,
            height: 2000,
            ..Default::default()
        },
    ];
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let root_x = shell.view(0).find_root_bar(HORIZONTAL).unwrap();
    let root_y = shell.view(0).find_root_bar(VERTICAL).unwrap();
    assert!(shell.view(0).calculate_max_scroll(root_x) > 300);
    assert!(shell.view(0).calculate_max_scroll(root_y) > 300);
    shell.view_mut(0).input.scrolls.scroll_to(root_x, 300);
    shell.view_mut(0).input.scrolls.scroll_to(root_y, 300);
    buffers.draw(&mut shell);
    shell.view_mut(0).show_keyboard_focus(slider_id);
    let start_scroll = shell.view(0).input.scrolls.find_offset(0);
    assert!(start_scroll[HORIZONTAL] > 0 && start_scroll[VERTICAL] > 0);

    let keys = [
        (KeyCode::ArrowLeft, NamedKey::ArrowLeft, false, key::ARROW_LEFT),
        (KeyCode::ArrowRight, NamedKey::ArrowRight, false, key::ARROW_RIGHT),
        (KeyCode::ArrowRight, NamedKey::ArrowRight, true, key::ARROW_RIGHT),
        (KeyCode::ArrowUp, NamedKey::ArrowUp, false, key::ARROW_UP),
        (KeyCode::ArrowDown, NamedKey::ArrowDown, false, key::ARROW_DOWN),
        (KeyCode::Home, NamedKey::Home, false, key::HOME),
        (KeyCode::End, NamedKey::End, false, key::END),
        (KeyCode::PageUp, NamedKey::PageUp, false, key::PAGE_UP),
        (KeyCode::PageDown, NamedKey::PageDown, false, key::PAGE_DOWN),
    ];
    for (code, named, repeat, _) in keys {
        let logical = Key::Named(named);
        assert_eq!(
            shell.apply_focused_control_key(PhysicalKey::Code(code), &logical, None, repeat, [1280, 800]),
            Some(true)
        );
    }
    assert_eq!(shell.view(0).input.scrolls.find_offset(0), start_scroll);
    // Ctrl and Alt arrows are not intercepted by apply_focused_control_key.
    for modifier in [ModifiersState::CONTROL, ModifiersState::ALT] {
        shell.modifiers = modifier;
        assert_eq!(
            shell.apply_focused_control_key(
                PhysicalKey::Code(KeyCode::ArrowRight),
                &Key::Named(NamedKey::ArrowRight),
                None,
                false,
                [1280, 800],
            ),
            None
        );
    }
    shell.modifiers = ModifiersState::empty();
    buffers.draw(&mut shell);
    let context = shell.view(0).read_guest_frame_context();
    assert_eq!(context.focused_id, slider_id);
    let received: Vec<(u16, bool)> = shell
        .view(0)
        .read_guest_events()
        .iter()
        .filter(|sent| sent.event.kind == EVENT_KEY_DOWN)
        .filter_map(|sent| sent.event.key())
        .map(|key| (key.scancode, key.repeat != 0))
        .collect();
    let expected: Vec<(u16, bool)> = keys
        .iter()
        .map(|&(_, _, repeat, scancode)| (u16::from(scancode), repeat))
        .collect();
    assert_eq!(received, expected);
}

// Catches a press held in a pane that a close or a tab switch takes away, which a later move or release sends to a View
// that is gone and panics the shell.
#[test]
fn a_pointer_held_in_a_closed_pane_is_cancelled_before_the_pane_goes() {
    let files = GuestFiles::write("held_pointer_close", 2);
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
    for path in &files.paths {
        fs::write(path, &packed.image).unwrap();
    }
    let mut buffers = FrameBuffers::new();
    let mut shell = open_two_guests(&files);
    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[1];
    let [x, y] = [rect.min_x + 40, rect.min_y + 200].map(f64::from);
    shell.apply_pointer_move(PhysicalPosition::new(x, y));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    assert_eq!(shell.input.pointer_guest_view, Some(1));
    shell.close_view(1, 1280, 800);
    assert_eq!(shell.input.pointer_guest_view, None);
    shell.apply_pointer_move(PhysicalPosition::new(x + 5.0, y));
    release_left(&mut shell);
    buffers.draw(&mut shell);
}

// Catches an edit of a field the focus left while a job was out, which the adoption of that job drops before any render
// carried it, and an Escape out of a field the Tab gave the focus to that leaves the ring around it.
#[test]
fn an_edit_left_behind_while_a_job_is_out_waits_for_its_render() {
    let files = GuestFiles::write("departed_in_flight", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_workspace_guest(&files, "showcase");
    buffers.draw(&mut shell);
    let [first, second] = [0, 1].map(|index| item_id(FIELD_ID_NAME, index));
    assert!(shell.focus_field(0, first));
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    assert!(shell.view(0).is_in_flight());
    shell.apply_ime(&Ime::Commit("ab".to_owned()));
    shell.view_mut(0).focus_field(second);
    assert!(wait_for_arrivals(&mut shell));
    for _ in 0..3 {
        buffers.draw(&mut shell);
    }
    assert_eq!(read_view_text(&shell, first), "ab");

    shell.focus_field(0, 0);
    for _ in 0..200 {
        if shell.view(0).input.field_edit.is_some() {
            break;
        }
        shell.move_keyboard_focus(false);
    }
    assert_ne!(shell.view(0).input.focus_ring_id, 0);
    shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
    assert_eq!(shell.view(0).input.focus_ring_id, 0);
}

// Catches a Tab on a View whose job is out that looks for the next field in the frame before that job, so the
// focus lands on a field the job took off the screen.
#[test]
fn a_tab_on_a_view_whose_job_is_out_looks_for_the_next_field_in_the_frame_of_that_job() {
    let files = GuestFiles::write("tab_in_flight", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let telemetry = shell.view(0).find_showcase_section("Telemetry");
    press_view_element(&mut shell, telemetry);
    buffers.draw_past_deadline(&mut shell);
    press_view_element(&mut shell, item_id(FIELD_ID_NAME, 0));
    assert!(shell.move_keyboard_focus(false));
    assert!(shell.view(0).input.field_edit.is_none());
}

// Catches a focus request of a job that drops the field with focus, which the shell refuses because the
// dropped field looks like unsent input, and a request that takes the focus from a user who typed or left the
// field while that job was out.
#[test]
fn a_guest_that_drops_the_field_with_focus_hands_the_focus_to_the_field_it_requests() {
    let files = GuestFiles::write("form_steps", 1);
    let rows = [[STEP_FIELD, 8, 0], [NEXT_STEP_FIELD, 8, NEXT_STEP_FIELD]];
    fs::write(&files.paths[0], build_field_steps_image(rows)).unwrap();
    let type_text: fn(&mut Shell) = |shell| {
        shell.apply_ime(&Ime::Commit("x".to_owned()));
    };
    let leave_field: fn(&mut Shell) = |shell| {
        shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
    };
    for meanwhile in [None, Some(type_text), Some(leave_field)] {
        let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
        let mut buffers = FrameBuffers::new();
        shell.render_opening_frame(1280, 800);
        buffers.draw(&mut shell);
        shell.focus_field(0, STEP_FIELD);
        buffers.draw_past_deadline(&mut shell);
        if let Some(act) = meanwhile {
            act(&mut shell);
        }
        assert!(wait_for_arrivals(&mut shell));
        buffers.draw(&mut shell);
        let focused = shell.view(0).input.field_edit.as_ref().map(|field| field.id);
        assert_eq!(focused, meanwhile.is_none().then_some(NEXT_STEP_FIELD));
    }
}

// Catches an engine switch on a View whose job is out that panics the shell or leaves the guest on the engine it ran on.
#[test]
#[cfg(target_arch = "x86_64")]
fn an_engine_switch_on_a_view_whose_job_is_out_runs_the_next_frame_on_the_other_engine() {
    let files = GuestFiles::write("engine_in_flight", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let read_uses_jit = |shell: &Shell| shell.view(0).guest().unwrap().uses_jit();
    let used_jit = read_uses_jit(&shell);
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    shell.apply_shell_action(ENGINE, 1280, 800);
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert!(!view.is_in_flight() && view.is_running());
    assert_ne!(read_uses_jit(&shell), used_jit);
}

// Catches a View whose last job ran past the deadline that a frame still waits for or whose redraw still waits
// for its frame to be solved, so a slow animating guest costs the shell a deadline in every frame or runs
// every second frame, and a View that stays on that path after its count of fast jobs.
#[test]
fn a_redraw_guest_past_the_deadline_sends_a_job_each_frame_with_no_wait_until_its_jobs_turn_fast() {
    let files = GuestFiles::write("pipelining", 1);
    let redraw = counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_REDRAW);
    fs::write(&files.paths[0], redraw).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    shell.set_render_deadlines(Some(Duration::ZERO));
    buffers.draw_past_deadline(&mut shell);
    assert!(wait_for_arrivals(&mut shell));
    for _ in 0..3 {
        buffers.draw(&mut shell);
        let view = shell.view(0);
        assert!(view.renders_past_deadline() && view.is_in_flight() && !view.has_returned_job());
        let job = shell.workers.receive_job(true);
        assert!(shell.deliver_job(job.expect("a frame that waits for no job arms no deadline")));
    }
    shell.set_render_deadlines(Some(Duration::MAX));
    for _ in 0..SLOW_REDRAW_JOBS {
        assert!(shell.view(0).renders_past_deadline());
        shell.wait_for_job_out(0);
        buffers.draw(&mut shell);
    }
    shell.set_render_deadlines(None);
    assert!(!shell.view(0).renders_past_deadline());
    buffers.draw(&mut shell);
    assert!(!shell.view(0).is_in_flight());
}

// Catches a View past the deadline that sends its redraw or its click before the decodes of the frame are handed, so its
// instance is away at every hand and a picture of an animating guest never decodes.
#[test]
fn an_animating_view_past_the_deadline_hands_the_decodes_of_its_pictures() {
    let files = GuestFiles::write("animated_decode", 1);
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..UiElement::default()
    };
    let picture = UiElement {
        parent_index: 0,
        layout_flags: PIXELS_LEAF,
        text_offset: DATA_PICTURE,
        text_len: PNG.len() as u32,
        ..UiElement::default()
    };
    fs::write(
        &files.paths[0],
        build_redrawing_picture_frame_image(&[root, picture], PNG),
    )
    .unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.set_render_deadlines(Some(Duration::ZERO));
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    assert!(wait_for_arrivals(&mut shell));
    assert_eq!(shell.decoders.count_handed_jobs(), 0);
    for draw in 0..3 {
        shell.view_mut(0).input.pending_click = Some(0);
        buffers.draw(&mut shell);
        if draw == 0 {
            assert_eq!(shell.decoders.count_handed_jobs(), 1);
        }
        let view = shell.view(0);
        assert!(view.renders_past_deadline() && view.is_in_flight());
        let job = shell.workers.receive_job(true);
        assert!(shell.deliver_job(job.expect("the View sent its redraw")));
    }
}

// Catches a hover on a View whose last job ran past the deadline that the frame waits for after the solve, so a
// scroll of a slow guest under a still pointer costs the shell a deadline in every frame.
#[test]
fn a_hover_that_a_scroll_brings_to_a_view_past_the_deadline_leaves_with_no_wait() {
    let files = GuestFiles::write("hover_past_deadline", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert!(view.calculate_root_max_scroll() >= HOVER_SCROLL_PX);
    let [x, y] = find_point_a_scroll_moves_onto_another_element(view);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(&mut shell);
    shell.view_mut(0).input.pending_click = Some(0);
    shell.set_render_deadlines(Some(Duration::ZERO));
    buffers.draw_past_deadline(&mut shell);
    assert!(wait_for_arrivals(&mut shell));
    buffers.draw(&mut shell);
    shell.set_render_deadlines(None);
    assert!(shell.view(0).renders_past_deadline());
    let view = shell.view_mut(0);
    view.raise_hover_wake();
    assert!(view.scroll_root_by(-HOVER_SCROLL_PX));
    buffers.draw(&mut shell);
    assert!(shell.view(0).is_in_flight());
}

// Catches pictures placed before the second solve of a frame, which that solve then overwrites with primitives
// that draw nothing, so every picture of the pane blinks off for one frame.
#[test]
fn a_hover_that_a_scroll_brings_solves_the_pane_twice_and_draws_its_picture_in_that_frame() {
    let files = GuestFiles::write("hover_picture", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let view = shell.view_mut(0);
    let [picture, pane] = [find_thumbnail_rect(view), view.solver().node_rect(0)];
    view.scroll_root_by(pane.y + pane.h - picture.y - picture.h - HOVER_SCROLL_PX);
    assert!(view.scroll_root_by(HOVER_SCROLL_PX));
    buffers.draw(&mut shell);
    let picture = find_thumbnail_rect(shell.view(0));
    let [x, y] = [picture.x + picture.w / 2, picture.y - 1];
    assert_ne!(shell.view(0).solver().find_hot_id(x, y), SHOWCASE_THUMBNAIL);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    shell.view_mut(0).raise_hover_wake();
    buffers.draw(&mut shell);
    let view = shell.view_mut(0);
    view.raise_hover_wake();
    assert!(view.scroll_root_by(-HOVER_SCROLL_PX));
    let frame = buffers.draw(&mut shell);
    let drawn = &buffers.primitives[..frame.primitive_count];
    let picture = find_thumbnail_rect(shell.view(0));
    let at_picture = [picture.x, picture.y].map(|xy| xy as f32);
    let pictures = filter_primitives(drawn, PRIM_KIND_IMAGE);
    assert!(pictures.iter().any(|primitive| primitive.pos == at_picture));
    assert_eq!(
        shell.view(0).read_guest_frame_context().hover_ids[0],
        SHOWCASE_THUMBNAIL
    );
}

// Catches an opening frame whose time marks the View slow, so a guest with a heavy init skips the wait of the
// frame on its first input, and an engine switch that keeps the mark the guest earned on the other engine.
#[test]
fn an_opening_frame_never_marks_a_view_slow_and_an_engine_switch_clears_the_mark() {
    let files = GuestFiles::write("opening_mark", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.set_render_deadlines(Some(Duration::ZERO));
    shell.render_opening_frame(1280, 800);
    assert!(!shell.view(0).renders_past_deadline());
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    shell.wait_for_job_out(0);
    assert!(shell.view(0).renders_past_deadline());
    shell.apply_shell_action(ENGINE, 1280, 800);
    shell.wait_for_job_out(0);
    assert!(!shell.view(0).renders_past_deadline());
}

// Catches an engine switch whose hot opening frame counts toward the throttle or keeps the count before it, so the
// switch itself or the click after it pauses a guest whose clicks are hot.
#[test]
fn an_engine_switch_never_counts_its_opening_frame_toward_the_throttle() {
    let files = GuestFiles::write("engine_throttle", 1);
    fs::write(&files.paths[0], counted_loop_image(HOT_LOOP_ITERATIONS)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.started = Instant::now() + CLOCK_MARGIN;
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.view_mut(0).switch_engine();
    for count in 1..=2 {
        shell.view_mut(0).input.pending_click = Some(0);
        buffers.draw(&mut shell);
        assert_eq!(shell.view(0).count_hot_frames(), Some(count));
    }
    shell.apply_shell_action(ENGINE, 1280, 800);
    buffers.draw(&mut shell);
    assert!(shell.devtools.timings.guest_instructions >= HOT_FRAME_INSTRUCTIONS);
    assert_eq!(shell.view(0).count_hot_frames(), Some(0));
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).count_hot_frames(), Some(1));
}

// Catches a Reload that waits for its opening frame inside the handler, which freezes the shell for the whole
// init of a heavy guest.
#[test]
fn a_reload_leaves_its_handler_at_once_and_the_next_frame_draws_the_new_content() {
    let files = GuestFiles::write("fast_reload", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    shell.reload_view(0, 1280, 800);
    assert!(shell.view(0).is_opening());
    FrameBuffers::new().draw(&mut shell);
    let view = shell.view(0);
    assert!(!view.is_in_flight() && view.element_count() > 0);
}

// Catches a frame after a handler that neither waits for the opening frame the handler sent nor arms the
// deadline for it, which leaves even a fast guest blank for a frame, and a frame with no such handler before
// it that waits for it again, so an init past the deadline costs the shell a deadline in every frame
// until it ends.
#[test]
fn an_opening_frame_out_past_the_deadline_holds_up_one_frame_after_its_handler() {
    let files = GuestFiles::write("opening_once", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    let rect = shell.calculate_view_rects()[0];
    let context = shell.build_frame_context(0, rect, false, 0);
    let mut timings = FrameTimings::default();
    let _out_job = shell
        .view_mut(0)
        .dispatch_render(context, true, &SettingsState::default(), &mut timings);
    shell.awaits_opening_frames = true;
    shell.set_render_deadlines(Some(Duration::ZERO));
    buffers.draw(&mut shell);
    assert!(shell.workers.receive_job(true).is_none());
    shell.set_render_deadlines(None);
    buffers.draw(&mut shell);
    assert!(shell.view(0).is_opening());
}

// Catches a startup measure that stops before the frame of a remote guest is drawn, because the View left
// Loading while its opening frame is still out, and one that never stops for a guest whose frame
// has no elements.
#[test]
fn a_remote_guest_counts_as_loading_until_its_opening_frame_is_adopted_even_with_no_elements() {
    let files = GuestFiles::write("remote_opening", 1);
    let server = LocalServer::start(&files.directory, &TEST_KEY);
    let mut shell = Shell::open_remote(server.parse_link("/0"), None);
    let give_up = Instant::now() + LOAD_WAIT;
    while shell.apply_loads(1280, 800) == AppliedLoads::Unchanged {
        assert!(Instant::now() < give_up);
        thread::sleep(LOAD_POLL_WAIT);
    }
    assert!(shell.has_loading_view());
    FrameBuffers::new().draw(&mut shell);
    assert!(!shell.has_loading_view());
    assert_eq!(shell.view(0).element_count(), 0);
}

// Catches a deadline taken from a frame that adopted no job, which hands a guest with a heavy solve the long
// deadline of the cheap frame between its adoptions so that it runs every second frame, a rest of the frame
// that leaves out the time of the GPU, a rest that fits the period with a deadline short of the end of the
// period, a rest that leaves the guest less than the floor before the next refresh or runs past a whole
// period with a deadline that ends before a refresh the guest can reach, and a deadline of an animating View
// that reaches past the next refresh, which keeps its job in front of the solve at half the rate
// of the screen.
#[test]
fn the_deadlines_come_from_the_last_frame_that_adopted_a_job_and_end_at_the_first_refresh_past_the_floor_and_at_the_next_refresh()
 {
    let files = GuestFiles::write("deadline_rule", 1);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    let mut buffers = FrameBuffers::new();
    shell.render_opening_frame(1280, 800);
    shell.set_render_deadlines(Some(MIN_RENDER_DEADLINE));
    let mut finish_frame = |shell: &mut Shell, adopts: bool, frame_us: f64, gpu_us: f64, period_us: u64| {
        if adopts {
            shell.view_mut(0).input.pending_click = Some(0);
            buffers.draw_past_deadline(shell);
            assert!(wait_for_arrivals(shell));
        }
        buffers.draw(shell);
        shell.deadline_wait_us = 0.0;
        let refresh_period = Duration::from_micros(period_us);
        shell.update_render_deadlines(frame_us, gpu_us, refresh_period);
        shell.render_deadlines
    };
    let deadlines = |frame_us: u64, refresh_us: u64| {
        Some(RenderDeadlines {
            frame: Duration::from_micros(frame_us),
            refresh: Duration::from_micros(refresh_us),
        })
    };
    let with_gpu_time = finish_frame(&mut shell, true, 1_000.0, 2_000.0, 16_667);
    let rest_us = 16_667 - 3_000 - 1_000;
    assert_eq!(with_gpu_time, deadlines(rest_us, rest_us));
    let adopted = finish_frame(&mut shell, true, 1_000.0, 0.0, 16_667);
    let rest_us = 16_667 - 1_000 - 1_000;
    assert_eq!(adopted, deadlines(rest_us, rest_us));
    assert_eq!(finish_frame(&mut shell, false, 100.0, 0.0, 16_667), adopted);
    let next_refresh = finish_frame(&mut shell, true, 5_000.0, 0.0, 6_944);
    assert_eq!(
        next_refresh,
        deadlines(2 * 6_944 - 5_000 - 1_000, 6_944 - 5_000 - 1_000)
    );
    let past_period = finish_frame(&mut shell, true, 20_000.0, 0.0, 6_944);
    assert_eq!(past_period, deadlines(4 * 6_944 - 20_000 - 1_000, 0));
}

// Catches a rest of the frame that keeps the time the frame waited for jobs, so a frame that waited to its
// deadline hands the next frame a deadline shortened by that wait.
#[test]
fn a_frame_that_waits_to_its_deadline_leaves_the_wait_out_of_the_next_deadline() {
    let files = GuestFiles::write("deadline_wait", 2);
    let mut shell = open_two_guests(&files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    shell.view_mut(0).input.pending_click = Some(0);
    buffers.draw_past_deadline(&mut shell);
    assert!(wait_for_arrivals(&mut shell));
    let rect = shell.calculate_view_rects()[1];
    let context = shell.build_frame_context(1, rect, false, 0);
    let mut timings = FrameTimings::default();
    let _out_job = shell
        .view_mut(1)
        .dispatch_render(context, true, &SettingsState::default(), &mut timings);
    shell.awaits_opening_frames = true;
    let [waited, frame, period] = [5_000, 6_000, 16_667].map(Duration::from_micros);
    shell.set_render_deadlines(Some(waited));
    buffers.draw(&mut shell);
    shell.update_render_deadlines(frame.as_secs_f64() * 1e6, 0.0, period);
    let whole_frame_deadline = period - frame - RENDER_DEADLINE_MARGIN;
    assert!(shell.render_deadlines.map(|deadlines| deadlines.frame) > Some(whole_frame_deadline));
}

// Catches a capture hint that the tab strip makes no room for, which pushes the window buttons past the right edge once the tabs
// fill the bar.
#[test]
fn the_capture_hint_takes_its_room_from_the_tabs() {
    let files = GuestFiles::write("capture_hint", 1);
    let mut shell = open_workspace_guest(&files, "keys");
    for _ in 0..7 {
        shell.apply_shell_action(NEW_TAB, 1280, 800);
    }
    shell.apply_shell_action(item_id(TAB_ID_NAME, 0), 1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let tab_id = item_id(TAB_ID_NAME, 0);
    let tab_w = find_shell_rect(&shell, tab_id).unwrap().w;
    click_at(&mut shell, &mut buffers, 640, 400);
    assert!(shell.capture().is_some());
    assert!(find_shell_rect(&shell, tab_id).unwrap().w < tab_w);
    let devtools = find_shell_rect(&shell, DEVTOOLS).unwrap();
    assert!(devtools.x + devtools.w <= 1280 - i32::from(BAR_PADDING_X));
}

// Catches a split tab that names only the active View, and a title whose glyphs run past the label of the tab.
#[test]
fn a_split_tab_lists_every_view_inside_its_label() {
    let open_remote_guest = |link: &str| {
        let image = counted_loop_image(1);
        let remote = RemoteAddress::parse(link).unwrap();
        let key_status = if remote.key().is_some() {
            KeyStatus::Verified
        } else {
            KeyStatus::Unsaved
        };
        let address = GuestAddress::Remote(remote);
        let created = create_test_instance(&image, None, 0.0);
        View::new(address, image, created, None, key_status)
    };
    let key = "8f".repeat(32);
    let verified = format!("nak://127.0.0.1:65535/verified_guest_with_a_long_name?nak-key={key}");
    let unverified = "nak://127.0.0.1:65535/unverified_guest_with_a_long_name";
    let mut shell = Shell::new(open_remote_guest(&verified));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(1, Ok(open_remote_guest(unverified)), HistoryWrite::Push, 1280, 800);
    let mut buffers = FrameBuffers::new();
    let frame = buffers.draw(&mut shell);
    let serial = shell.tabs[0].serial;
    let tab_index = find_shell_index(&shell, item_id(TAB_ID_NAME, serial)).unwrap();
    let close = find_shell_index(&shell, item_id(TAB_CLOSE_ID_NAME, serial)).unwrap();
    let solver = &shell.shell_solver;
    let elements = solver.elements();
    let close_part = [vec![close], collect_subtree(solver, close)].concat();
    let label = (collect_subtree(solver, tab_index).into_iter())
        .filter(|index| !close_part.contains(index))
        .find(|&index| !solver.element_text(index).is_empty())
        .expect("the tab shows its title");
    let title = solver.element_text(label);
    assert!(
        title.starts_with("(2) verified_") && title.contains(" | unverified_"),
        "{title}"
    );
    assert_ne!(elements[label].font_size & FONT_ELLIPSIS, 0);
    let rect = solver.node_rect(label);
    let [left, right] = [rect.x, rect.x + rect.w].map(|x| x as f32);
    let [top, bottom] = [rect.y, rect.y + rect.h].map(|y| y as f32);
    let glyphs = filter_primitives(&buffers.primitives[..frame.primitive_count], PRIM_KIND_GLYPH_GRAY);
    let label_glyphs: Vec<_> = (glyphs.into_iter())
        .filter(|glyph| (left..right).contains(&glyph.pos[0]))
        .filter(|glyph| (top..bottom).contains(&glyph.pos[1]))
        .collect();
    assert!(!label_glyphs.is_empty());
    for glyph in label_glyphs {
        assert!(glyph.pos[0] + glyph.size[0] <= right, "{glyph:?}");
    }
}

// Catches a tab or a bar that shows the dots of another key, two apps of one key with other dots, and dots on a page of
// the Host
#[test]
fn the_tab_and_the_bar_of_a_file_and_of_a_remote_app_show_the_dots_of_their_key_and_a_host_page_none() {
    let files = GuestFiles::write("key_dots", 1);
    let (mut shell, _loads) = open_idle_shell(None);
    shell.settings.values.always_shows_address_bar = true;
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert!(collect_tab_dots(&shell, 0).is_empty());
    assert!(find_shell_rect(&shell, item_id(KEY_ID_NAME, 0)).is_none());

    fs::write(&files.paths[0], pack_guest("hello", &OTHER_SIGNING_KEY)).unwrap();
    shell.open_tab(
        View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()),
        1280,
        800,
    );
    let first_app = open_remote_app(&mut shell, pack_guest("counter", &TEST_KEY), &TEST_KEY);
    shell.open_tab(Ok(first_app), 1280, 800);
    let second_app = open_remote_app(&mut shell, pack_guest("hello", &TEST_KEY), &TEST_KEY);
    shell.open_tab(Ok(second_app), 1280, 800);
    let file_colors = pick_key_colors(&nak_pack::derive_pubkey(&OTHER_SIGNING_KEY));
    let app_colors = pick_key_colors(&nak_pack::derive_pubkey(&TEST_KEY));
    assert_ne!(file_colors, app_colors);
    for (index, colors) in [(1, file_colors), (2, app_colors), (3, app_colors)] {
        shell.select_tab(index);
        buffers.draw(&mut shell);
        assert_eq!(collect_tab_dots(&shell, index), colors, "tab {index}");
        let target = item_id(KEY_ID_NAME, 0);
        assert_eq!(collect_shell_dots(&shell, target), colors, "tab {index}");
    }
}

// Catches an inactive tab at its minimum width whose label beside its dots cannot hold every capital letter of the font
// of a tab
#[test]
fn an_inactive_tab_at_its_minimum_holds_the_widest_capital_beside_its_dots() {
    let label_w = i32::from(calculate_tab_label_width(INACTIVE_TAB_MIN_WIDTH, false, true));
    let mut fonts = HostFonts::new();
    let advances: Vec<(char, i32)> = ('A'..='Z')
        .map(|letter| {
            let text = letter.to_string();
            (letter, measure_text_width(&mut fonts.metrics, &text, TAB_FONT_SIZE))
        })
        .collect();
    let widest = advances.iter().map(|&(_, width)| width).max().unwrap();
    assert!(widest <= label_w, "label {label_w}, advances {advances:?}");
}

// Catches an active tab under the width of its close button, an inactive tab under its minimum, inactive tabs of
// widths more than 1 px apart, a strip whose width differs from its tabs and their gaps, and a strip under the room of the
// bar while its tabs are under their widest
#[test]
fn the_active_tab_keeps_its_close_button_width_and_the_others_their_minimum() {
    let focused_min = i32::from(CLOSABLE_TAB_MIN_WIDTH);
    let other_min = i32::from(INACTIVE_TAB_MIN_WIDTH);
    for tab_count in [3, 16, 60] {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        for _ in 1..tab_count {
            shell.apply_shell_action(NEW_TAB, 1280, 800);
        }
        let active = tab_count / 2;
        shell.select_tab(active);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let rects: Vec<NodeRect> = (shell.tabs.iter())
            .map(|tab| find_shell_rect(&shell, item_id(TAB_ID_NAME, tab.serial)).unwrap())
            .collect();
        let tab = find_shell_index(&shell, item_id(TAB_ID_NAME, shell.tabs[0].serial)).unwrap();
        let strip_index = shell.shell_solver.elements()[tab].parent_index as usize;
        let strip = shell.shell_solver.node_rect(strip_index);
        let others: Vec<i32> = (rects.iter().enumerate())
            .filter(|&(index, _)| index != active)
            .map(|(_, rect)| rect.w)
            .collect();
        let least = *others.iter().min().unwrap();
        let most = *others.iter().max().unwrap();
        let focused = rects[active].w;
        let at = format!("{tab_count} tabs, widths {others:?}, focused {focused}");
        assert!(focused >= focused_min && least >= other_min, "{at}");
        assert!(most - least <= 1, "{at}");
        let tabs_w: i32 = rects.iter().map(|rect| rect.w).sum();
        let gaps_w = (rects[1].x - rects[0].x - rects[0].w) * (tab_count as i32 - 1);
        match tab_count {
            3 => {
                assert!(focused - least <= 1, "{at}");
                assert_eq!(strip.w, tabs_w + gaps_w, "{at}");
            }
            16 => {
                assert_eq!(focused, focused_min, "{at}");
                assert!(least > other_min && most < focused_min, "{at}");
                assert_eq!(strip.w, tabs_w + gaps_w, "{at}");
                let new_tab = find_shell_rect(&shell, NEW_TAB).unwrap();
                let new_view = find_shell_rect(&shell, NEW_VIEW).unwrap();
                let gap = rects[1].x - rects[0].x - rects[0].w;
                assert_eq!(new_view.x - (new_tab.x + new_tab.w), 2 * gap, "{at}");
            }
            _ => {
                assert_eq!(focused, focused_min, "{at}");
                assert_eq!(most, other_min, "{at}");
                assert!(strip.w < tabs_w + gaps_w, "{at}");
            }
        }
    }
}

// Catches a tab that keeps its dots with the setting off, and a bar that loses its dots with it
#[test]
fn a_tab_without_dots_by_the_setting_keeps_the_dots_on_the_bar_of_its_view() {
    let files = GuestFiles::write("tab_dots_off", 1);
    let (mut shell, mut buffers) = open_file_shell(&files, true);
    let colors = pick_key_colors(&shell.view(0).publisher_key().unwrap().genesis);
    assert_eq!(collect_tab_dots(&shell, 0), colors);
    shell.settings.values.shows_tab_dots = false;
    shell.input.pending_shell_change = true;
    buffers.draw(&mut shell);
    assert!(collect_tab_dots(&shell, 0).is_empty());
    assert_eq!(collect_shell_dots(&shell, item_id(KEY_ID_NAME, 0)), colors);
}

// Catches a tab that shows the dots of a View out of focus
#[test]
fn a_tab_of_two_keys_shows_the_dots_of_the_view_in_focus() {
    let files = GuestFiles::write("key_dots_focus", 2);
    fs::write(&files.paths[0], pack_guest("hello", &TEST_KEY)).unwrap();
    fs::write(&files.paths[1], pack_guest("hello", &OTHER_SIGNING_KEY)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(
        1,
        View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    let mut buffers = FrameBuffers::new();
    for (index, key) in [(0, TEST_KEY), (1, OTHER_SIGNING_KEY)] {
        shell.tab_mut().active_view = index;
        buffers.draw(&mut shell);
        let colors = pick_key_colors(&nak_pack::derive_pubkey(&key));
        assert_eq!(collect_tab_dots(&shell, 0), colors, "view {index}");
    }
}

// Catches a popover of a local file that leaves out a host saved with its key, or that writes the store it reads
#[test]
fn a_press_on_the_dots_of_a_file_opens_its_popover_with_the_same_key_and_leaves_the_store_file_as_it_was() {
    let dir = TempDir::create("shell-same-key");
    let files = GuestFiles::write("key_popover_store", 1);
    let (mut shell, _loads) = open_idle_shell(Some(&dir));
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    record(&mut shell.pins, &parse_public_remote(), publisher, 1);
    shell.pins.wait_for_writes();
    let before = fs::read(dir.path.join(PINS_FILE_NAME)).unwrap();
    fs::write(&files.paths[0], counted_loop_image(1)).unwrap();
    shell.tabs[0].views[0] = View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap();
    shell.settings.values.always_shows_address_bar = true;
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    press_key_dots(&mut shell, &mut buffers, 0);
    let Some(ShellPopover::Key { same_key, .. }) = &shell.open_popover else {
        panic!("the press opens the key popover");
    };
    let expected = SameKey {
        first_host: Some("example.org".to_owned()),
        more_hosts: 0,
        other_apps: 1,
    };
    assert_eq!(same_key.as_ref(), Some(&expected));
    assert!(!shell.pins.has_changes_to_write());
    assert_eq!(fs::read(dir.path.join(PINS_FILE_NAME)).unwrap(), before);
}

// Catches a line of the same key that reads 0 hosts or apps, or that takes the plural for one
#[test]
fn the_lines_of_the_same_key_take_the_singular_for_one_and_the_plural_for_more() {
    let cases = [
        (None, 0, 0, [None, None]),
        (
            Some("nak-labs.org"),
            0,
            1,
            [
                Some("Also saved for nak-labs.org"),
                Some("Also signed 1 other app opened on this computer"),
            ],
        ),
        (
            Some("nak-labs.org"),
            1,
            3,
            [
                Some("Also saved for nak-labs.org and 1 more host"),
                Some("Also signed 3 other apps opened on this computer"),
            ],
        ),
        (
            Some("nak-labs.org"),
            2,
            0,
            [Some("Also saved for nak-labs.org and 2 more hosts"), None],
        ),
    ];
    for (first_host, more_hosts, other_apps, expected) in cases {
        let same_key = SameKey {
            first_host: first_host.map(str::to_owned),
            more_hosts,
            other_apps,
        };
        let lines = format_same_key(&same_key);
        assert_eq!(lines.each_ref().map(Option::as_deref), expected, "{same_key:?}");
    }
}

// Catches an auto-hide bar that goes away under its open popover, an Esc that leaves the popover open, and a bar that
// stays after the popover closed away from it
#[test]
fn the_bar_of_a_key_popover_stays_shown_until_esc_and_the_next_move_hides_it() {
    let files = GuestFiles::write("key_popover_bar", 1);
    let (mut shell, mut buffers) = open_file_shell(&files, false);
    let top = shell.body_rect.min_y;
    move_pointer(&mut shell, &mut buffers, 300, top + 10);
    assert_eq!(shell.revealed_view, Some(0));
    press_key_dots(&mut shell, &mut buffers, 0);
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, KEY_PANEL).is_some());
    move_pointer(&mut shell, &mut buffers, 640, 500);
    move_pointer(&mut shell, &mut buffers, 640, 520);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_some());
    assert!(find_shell_rect(&shell, KEY_PANEL).is_some());
    assert!(shell.apply_escape());
    assert!(shell.open_popover.is_none());
    move_pointer(&mut shell, &mut buffers, 640, 540);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_none());
}

// Catches a bar that goes away under the pointer when Esc closes its popover
#[test]
fn esc_with_the_pointer_back_in_the_bar_closes_the_popover_and_keeps_the_bar() {
    let files = GuestFiles::write("key_popover_back", 1);
    let (mut shell, mut buffers) = open_file_shell(&files, false);
    let top = shell.body_rect.min_y;
    move_pointer(&mut shell, &mut buffers, 300, top + 10);
    press_key_dots(&mut shell, &mut buffers, 0);
    buffers.draw(&mut shell);
    let panel = find_shell_rect(&shell, KEY_PANEL).expect("the popover is open");
    move_pointer(&mut shell, &mut buffers, panel.x + 10, panel.y + panel.h / 2);
    move_pointer(&mut shell, &mut buffers, 300, top + 10);
    assert!(shell.apply_escape());
    assert!(shell.open_popover.is_none());
    move_pointer(&mut shell, &mut buffers, 302, top + 10);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_some());
    assert!(find_shell_rect(&shell, KEY_PANEL).is_none());
}

// Catches a key popover and a menu open at once, a way out of the popover that leaves it open on another View or page
// or does not ask for a frame, a tab switch whose action leaves it open before the switch, and a fault that closes it
#[test]
fn the_menu_and_the_key_popover_share_one_state_and_every_way_out_closes_it() {
    let files = GuestFiles::write("key_popover_exits", 2);
    fs::write(&files.paths[1], build_panic_image()).unwrap();
    let (mut shell, mut buffers) = open_file_shell(&files, true);
    let is_key_open = |shell: &Shell| matches!(shell.open_popover, Some(ShellPopover::Key { .. }));
    let menu = find_shell_rect(&shell, MENU).unwrap();
    press_key_dots(&mut shell, &mut buffers, 0);
    click_at(&mut shell, &mut buffers, menu.x + 4, menu.y + 4);
    assert!(matches!(shell.open_popover, Some(ShellPopover::Menu)));
    press_key_dots(&mut shell, &mut buffers, 0);
    assert!(is_key_open(&shell));
    press_key_dots(&mut shell, &mut buffers, 0);
    assert!(shell.open_popover.is_none());

    press_key_dots(&mut shell, &mut buffers, 0);
    click_at(&mut shell, &mut buffers, 640, 500);
    assert!(shell.open_popover.is_none());
    press_key_dots(&mut shell, &mut buffers, 0);
    move_pointer(&mut shell, &mut buffers, 640, 500);
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
    assert!(!is_key_open(&shell));
    shell.close_popover();
    let tab = find_shell_rect(&shell, item_id(TAB_ID_NAME, shell.tabs[0].serial)).unwrap();
    let bare_bar = [tab.x + tab.w + 300, tab.y + tab.h / 2];
    for button in [MouseButton::Right, MouseButton::Middle] {
        press_key_dots(&mut shell, &mut buffers, 0);
        move_pointer(&mut shell, &mut buffers, bare_bar[0], bare_bar[1]);
        let asks_frame = shell.apply_mouse_button(button, true, Instant::now(), 1280, 800);
        assert!(asks_frame, "{button:?}");
        assert!(shell.open_popover.is_none(), "{button:?}");
        shell.apply_mouse_button(button, false, Instant::now(), 1280, 800);
    }

    press_key_dots(&mut shell, &mut buffers, 0);
    shell.load_into_view(
        0,
        View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    buffers.draw(&mut shell);
    assert!(shell.open_popover.is_none());
    press_key_dots(&mut shell, &mut buffers, 0);
    drop_files(&mut shell, 640.0, 500.0, &files.paths[..1]);
    assert!(shell.open_popover.is_none());

    buffers.draw(&mut shell);
    press_key_dots(&mut shell, &mut buffers, 0);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.select_tab(0);
    buffers.draw(&mut shell);
    assert!(shell.open_popover.is_none());

    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(
        1,
        View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert!(shell.view(1).guest().is_some());
    assert!(!shell.view(1).is_running());
    press_key_dots(&mut shell, &mut buffers, 1);
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert!(is_key_open(&shell));
    shell.close_view(1, 1280, 800);
    buffers.draw(&mut shell);
    assert!(shell.open_popover.is_none());
}

// Catches a press on the copy button that closes the popover or copies another text than the key, a done button that the
// next frame leaves out, a press inside the panel that closes it, and a popover opened again with its button still done
#[test]
fn copy_key_returns_the_key_and_a_press_on_its_button_or_the_panel_keeps_the_popover() {
    let files = GuestFiles::write("key_popover_copy", 1);
    let (mut shell, mut buffers) = open_file_shell(&files, true);
    press_key_dots(&mut shell, &mut buffers, 0);
    buffers.draw(&mut shell);
    let button = find_shell_rect(&shell, COPY_KEY).expect("the popover holds the copy button");
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    click_at(
        &mut shell,
        &mut buffers,
        button.x + button.w / 2,
        button.y + button.h / 2,
    );
    assert_eq!(take_copied_text(), Some(nak_pack::format_pubkey_hex(&publisher)));
    assert!(matches!(
        shell.open_popover,
        Some(ShellPopover::Key { is_copied: true, .. })
    ));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, COPY_KEY).is_none());
    click_at(
        &mut shell,
        &mut buffers,
        button.x + button.w / 2,
        button.y + button.h / 2,
    );
    assert!(shell.open_popover.is_some());
    let panel = find_shell_rect(&shell, KEY_PANEL).unwrap();
    click_at(&mut shell, &mut buffers, panel.x + 6, panel.y + 6);
    assert!(shell.open_popover.is_some());
    press_key_dots(&mut shell, &mut buffers, 0);
    press_key_dots(&mut shell, &mut buffers, 0);
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, COPY_KEY).is_some());
}

// Catches a key popover that reaches past a narrow window or past the window from the View at its lower right, or
// cuts one of its texts at its edge
#[test]
fn the_key_popover_stays_inside_a_narrow_window_and_inside_the_window_from_the_lower_right_view() {
    let files = GuestFiles::write("key_popover_edges", 1);
    let assert_inside = |shell: &mut Shell, [window_w, window_h]: [i32; 2]| {
        let panel = find_shell_index(shell, KEY_PANEL).expect("the popover is open");
        let solver = &shell.shell_solver;
        let metrics = &mut shell.fonts.metrics;
        for index in [panel].into_iter().chain(collect_subtree(solver, panel)) {
            let rect = solver.node_rect(index);
            let is_inside = rect.x >= 0 && rect.y >= 0;
            let is_inside = is_inside && rect.x + rect.w <= window_w && rect.y + rect.h <= window_h;
            assert!(is_inside, "{rect:?}");
            let is_text = !solver.element_text(index).is_empty();
            assert!(!is_text || !has_cut_line(solver, index, metrics), "{rect:?}");
        }
    };
    let (mut shell, _loads) = open_idle_shell(None);
    shell.settings.values.always_shows_address_bar = true;
    shell.render_opening_frame(300, 800);
    let app = open_remote_app(&mut shell, pack_guest("hello", &TEST_KEY), &TEST_KEY);
    shell.open_tab(Ok(app), 300, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw_at(&mut shell, 300, 800);
    let target = find_shell_rect(&shell, item_id(KEY_ID_NAME, 0)).unwrap();
    shell.apply_pointer_move(PhysicalPosition::new(
        f64::from(target.x + target.w / 2),
        f64::from(target.y + target.h / 2),
    ));
    buffers.draw_at(&mut shell, 300, 800);
    shell.apply_mouse_button(MouseButton::Left, true, Instant::now(), 300, 800);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 300, 800);
    buffers.draw_at(&mut shell, 300, 800);
    assert_inside(&mut shell, [300, 800]);

    let (mut shell, mut buffers) = open_file_shell(&files, true);
    for _ in 0..3 {
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
        let index = shell.tab().views.len() - 1;
        shell.load_into_view(
            index,
            View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()),
            HistoryWrite::Push,
            1280,
            800,
        );
    }
    buffers.draw(&mut shell);
    let lower_right = (0..4)
        .max_by_key(|&index| {
            let rect = find_shell_rect(&shell, item_id(KEY_ID_NAME, index as u32)).unwrap();
            (rect.y, rect.x)
        })
        .unwrap();
    press_key_dots(&mut shell, &mut buffers, lower_right);
    buffers.draw(&mut shell);
    assert_inside(&mut shell, [1280, 800]);
}

// Catches a nak load that opens no bar, a bar that stays past its deadline or after a click in its pane, a bar
// that closes under the pointer, and a Reload with the same key that opens the bar again.
#[test]
fn the_bar_of_a_nak_load_closes_at_its_deadline_or_on_a_click_in_its_pane_and_stays_under_the_pointer() {
    let t0 = Instant::now();
    let t1 = t0 + BAR_REVEAL_DURATION;
    let fetch_body = || FetchedApp {
        body: counted_loop_image(1),
        publisher: PublisherIdentity::unrotated(nak_pack::derive_pubkey(&TEST_KEY)),
        sent_early: false,
        has_route_payload: false,
        was_tcp: false,
        load: RemoteLoad {
            slug: "bar".to_owned(),
            tx_bytes: 0,
            rx_bytes: 0,
            timings: LoadTimings {
                connect_us: 0.0,
                first_byte_us: 0.0,
                total_us: 0.0,
            },
            rtt_us: 0,
            is_cached: false,
        },
    };
    let open_loaded_remote = || {
        let remote = RemoteAddress::parse("nak://127.0.0.1:1/bar").unwrap();
        let mut view = View::open_remote(remote, &build_idle_client(), &mut build_memory_pins());
        view.complete_load(Ok(Fetched::App(fetch_body())), &mut build_memory_pins(), false);
        view
    };
    let wait_for_opening_frame = |shell: &mut Shell| {
        let mut awaited = [false; MAX_VIEWS];
        awaited[0] = true;
        shell.wait_for_view_jobs(awaited, false);
    };
    let mut buffers = FrameBuffers::new();
    let mut shell = Shell::new(open_loaded_remote());
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_some());
    assert!(!shell.advance_deadlines(t0));
    assert_eq!(shell.find_next_deadline(), Some(t1));
    assert!(shell.advance_deadlines(t1));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_none());

    shell.load_into_view(0, Ok(open_loaded_remote()), HistoryWrite::Push, 1280, 800);
    wait_for_opening_frame(&mut shell);
    shell.advance_deadlines(t1);
    click_at(&mut shell, &mut buffers, 640, 400);
    assert_eq!(shell.find_next_deadline(), None);
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_none());

    shell.load_into_view(0, Ok(open_loaded_remote()), HistoryWrite::Push, 1280, 800);
    wait_for_opening_frame(&mut shell);
    shell.advance_deadlines(t1);
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 60.0));
    assert!(!shell.advance_deadlines(t1 + BAR_REVEAL_DURATION));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_some());

    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    shell.reload_view(0, 1280, 800);
    shell
        .view_mut(0)
        .complete_load(Ok(Fetched::App(fetch_body())), &mut build_memory_pins(), false);
    shell.advance_deadlines(t1);
    assert_eq!(shell.find_next_deadline(), None);
}

#[test]
fn dragging_the_scroll_thumb_scrolls_its_pane_a_press_below_it_centers_it_and_the_wheel_scrolls_over_it() {
    let mut buffers = FrameBuffers::new();
    let mut home = Shell::new(View::from_page(HostPage::Home));
    home.render_opening_frame(1280, 800);
    buffers.draw(&mut home);
    let content_h = home.view(0).solver().calculate_root_content_h();
    let fitting_h = u32::try_from(content_h).unwrap() + 800;
    buffers.draw_at(&mut home, 1280, fitting_h);
    let home_rect = home.calculate_view_rects()[0];
    let home_band = [home_rect.max_x - 2, home_rect.min_y + 200].map(f64::from);
    home.apply_pointer_move(PhysicalPosition::new(home_band[0], home_band[1]));
    assert_eq!(home.find_pointer_bar(home.find_shell_hot_id()), None);

    let mut shell = open_licenses_panes(0);
    buffers.draw(&mut shell);
    shell.view_mut(0).scroll_root_by(-1_000_000);
    let range = shell.view(0).read_root_scroll();
    shell.view_mut(0).scroll_root_to(OFF_GRID_SCROLL_Y);
    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[0];
    let band_x = f64::from(rect.max_x - i32::from(SCROLLBAR_BAND_PX / 2));
    let thumb = read_scroll_thumb(&shell, 0);
    let track = i32::from(rect.height()) - thumb.length;
    let grab_y = f64::from(rect.min_y + thumb.offset + thumb.length / 2);
    shell.apply_pointer_move(PhysicalPosition::new(band_x, grab_y));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    assert_eq!(shell.view(0).read_root_scroll(), OFF_GRID_SCROLL_Y);
    shell.apply_pointer_move(PhysicalPosition::new(band_x - 1.0, grab_y));
    assert_eq!(shell.view(0).read_root_scroll(), OFF_GRID_SCROLL_Y);
    let off_band_x = band_x - f64::from(THUMB_DRAG_PX);
    let dragged_y = grab_y + f64::from(THUMB_DRAG_PX);
    assert!(shell.apply_pointer_move(PhysicalPosition::new(off_band_x, dragged_y)));
    assert_eq!(
        shell.view(0).read_root_scroll(),
        OFF_GRID_SCROLL_Y + THUMB_DRAG_PX * range / track
    );
    buffers.draw(&mut shell);
    assert_eq!(shell.pointer_view, None);
    assert!(release_left(&mut shell));

    shell.view_mut(0).scroll_root_to(0);
    buffers.draw(&mut shell);
    let press_y = rect.min_y + i32::from(rect.height()) / 2;
    shell.apply_pointer_move(PhysicalPosition::new(band_x, f64::from(press_y)));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    let centered = read_scroll_thumb(&shell, 0);
    let center_y = rect.min_y + centered.offset + centered.length / 2;
    assert!((center_y - press_y).abs() <= 1, "{center_y} against {press_y}");
    assert!(release_left(&mut shell));

    let scroll_y = shell.view(0).read_root_scroll();
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now()));
    assert!(shell.view(0).read_root_scroll() > scroll_y);
}

#[test]
fn the_divider_wins_where_it_meets_a_scrollbar_and_each_scrollbar_scrolls_its_own_pane() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(1);
    buffers.draw(&mut shell);
    let left = shell.calculate_view_rects()[0];
    assert_eq!(
        shell.shell_solver.find_hot_id(left.max_x - 2, left.min_y + 200),
        DIVIDER_X
    );

    let band_x = f64::from(left.max_x - i32::from(SCROLLBAR_BAND_PX) + 2);
    let thumb = read_scroll_thumb(&shell, 0);
    let grab_y = left.min_y + thumb.offset + thumb.length / 2;
    shell.apply_pointer_move(PhysicalPosition::new(band_x, f64::from(grab_y)));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(band_x, f64::from(grab_y + THUMB_DRAG_PX)));
    assert!(shell.view(0).read_root_scroll() > 0);
    assert_eq!(shell.view(1).read_root_scroll(), 0);
}

#[test]
fn a_running_drag_leaves_the_divider_and_the_scroll_thumbs_it_crosses_at_rest() {
    let read_thumb_width = |shell: &Shell, buffers: &FrameBuffers, index: usize| {
        let rect = shell.calculate_view_rects()[index];
        find_painted_thumb(buffers, rect).size[0] as u16
    };
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(1);
    buffers.draw(&mut shell);
    let left = shell.calculate_view_rects()[0];
    let thumb = read_scroll_thumb(&shell, 0);
    let grab_y = f64::from(left.min_y + thumb.offset + thumb.length / 2);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(left.max_x - 10), grab_y));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(left.max_x - 2), grab_y));
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.shell_hot_id, DIVIDER_X);
    assert_eq!(
        read_divider_color(&shell, DIVIDER_X),
        shell.shell_solver.theme().palette.border
    );
    assert_eq!(read_thumb_width(&shell, &buffers, 0), SCROLLBAR_HOT_THUMB_PX);
    assert!(release_left(&mut shell));

    shell.apply_pointer_move(PhysicalPosition::new(f64::from(left.max_x), grab_y));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(DIVIDER_PAST_EDGE_X, grab_y));
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.find_view_under_pointer(), Some(1));
    assert_eq!(read_thumb_width(&shell, &buffers, 1), SCROLLBAR_THUMB_PX);
}

// Catches an edge of DevTools that a press does not drag, a drag that loses its cursor or its lit line once the pointer
// leaves the strip, a panel past the window under the bar, a corner that moves one edge, a panel that keeps its
// dragged size in a window too small for it, a drag in a small window that drops the dragged size of the other axis,
// and a drag that outlives the panel F12 hides.
#[test]
fn a_drag_of_an_edge_of_devtools_sizes_the_panel_inside_the_window_and_keeps_the_edge_lit() {
    let count_lit_lines = |shell: &Shell| {
        let elements = shell.shell_solver.elements();
        let strip = elements
            .iter()
            .position(|element| element.id == DEVTOOLS_LEFT_EDGE)
            .unwrap();
        let panel = elements[strip].parent_index;
        (elements.iter())
            .filter(|element| {
                element.parent_index == panel && element.bg_color == shell.shell_solver.theme().palette.accent
            })
            .count()
    };
    let move_pointer = |shell: &mut Shell, buffers: &mut FrameBuffers, [x, y]: [i32; 2]| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(shell);
        buffers.draw(shell);
    };
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(0);
    shell.devtools.visible = true;
    buffers.draw(&mut shell);
    let least = shell.devtools.size;
    let calculate_room =
        |[window_w, window_h]: [u16; 2]| [window_w - 2 * BODY_PADDING, window_h - BAR_HEIGHT - 2 * BODY_PADDING];
    let most = calculate_room([1280, 800]);
    let edges = [
        (DEVTOOLS_LEFT_EDGE, CursorIcon::ColResize, [true, false], 1),
        (DEVTOOLS_TOP_EDGE, CursorIcon::RowResize, [false, true], 1),
        (DEVTOOLS_CORNER, CursorIcon::NwseResize, [true, true], 2),
    ];
    for (id, cursor, moves, lit_lines) in edges {
        shell.devtools.size = least;
        buffers.draw(&mut shell);
        let strip = find_shell_rect(&shell, id).unwrap();
        let grab = [strip.x + strip.w / 2, strip.y + strip.h / 2];
        move_pointer(&mut shell, &mut buffers, grab);
        assert_eq!(shell.shell_hot_id, id);
        assert_eq!(shell.pick_cursor_icon(false), cursor);
        assert_eq!(count_lit_lines(&shell), lit_lines);
        press_left(&mut shell);
        let step = moves.map(|moved| if moved { 50 } else { 0 });
        move_pointer(&mut shell, &mut buffers, [grab[0] - step[0], grab[1] - step[1]]);
        let grown: [i32; 2] = array::from_fn(|axis| i32::from(least[axis]) + step[axis]);
        assert_eq!(shell.devtools.size.map(i32::from), grown);
        move_pointer(&mut shell, &mut buffers, [grab[0] + 200, grab[1] + 200]);
        assert_eq!(shell.pick_cursor_icon(false), cursor);
        assert_eq!(count_lit_lines(&shell), lit_lines);
        assert_eq!(shell.devtools.size, least);
        move_pointer(&mut shell, &mut buffers, [-2000, -2000]);
        let widest: [u16; 2] = array::from_fn(|axis| if moves[axis] { most[axis] } else { least[axis] });
        assert_eq!(shell.devtools.size, widest);
        assert!(release_left(&mut shell));
    }
    buffers.draw_at(&mut shell, 800, 600);
    let top = find_shell_rect(&shell, DEVTOOLS_TOP_EDGE).unwrap();
    let left = find_shell_rect(&shell, DEVTOOLS_LEFT_EDGE).unwrap();
    assert_eq!([top.w, left.h], calculate_room([800, 600]).map(i32::from));
    assert_eq!(shell.devtools.size, most);

    shell.devtools.size = [most[0], least[1]];
    buffers.draw_at(&mut shell, 800, 600);
    let strip = find_shell_rect(&shell, DEVTOOLS_TOP_EDGE).unwrap();
    let grab = [strip.x + strip.w / 2, strip.y + strip.h / 2];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(grab[0]), f64::from(grab[1])));
    buffers.draw_at(&mut shell, 800, 600);
    shell.apply_mouse_button(MouseButton::Left, true, Instant::now(), 800, 600);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(grab[0]), f64::from(grab[1] - 3)));
    assert_eq!(shell.devtools.size, [most[0], least[1] + 3]);

    shell.apply_shell_action(DEVTOOLS, 800, 600);
    assert!(!shell.devtools.visible);
    assert!(matches!(shell.mode, Mode::Idle));
    buffers.draw_at(&mut shell, 800, 600);
    assert_ne!(shell.pick_cursor_icon(false), CursorIcon::RowResize);
}

// Catches the point of three views where the shorter divider ends on the longer one, which a drag would move by one cut.
#[test]
fn the_point_where_two_dividers_of_three_views_meet_moves_both_cuts() {
    let read_cut = |shell: &Shell| {
        let lines = shell.tab().calculate_dividers(shell.body_rect);
        [lines[0].unwrap().min_x, lines[1].unwrap().min_y]
    };
    let move_pointer = |shell: &mut Shell, buffers: &mut FrameBuffers, [x, y]: [i32; 2]| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(shell);
        buffers.draw(shell);
    };
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(2);
    for _ in 0..4 {
        buffers.draw(&mut shell);
        let [cut_x, cut_y] = read_cut(&shell);
        assert_eq!(shell.shell_solver.find_hot_id(cut_x, cut_y), DIVIDER_CROSS);
        move_pointer(&mut shell, &mut buffers, [cut_x, cut_y]);
        assert_eq!(shell.pick_cursor_icon(false), CursorIcon::Move);
        press_left(&mut shell);
        let pointer = [cut_x + 60, cut_y + 40];
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(pointer[0]), f64::from(pointer[1])));
        assert_eq!(read_cut(&shell), pointer);
        assert!(release_left(&mut shell));
        shell.clicks = None;
        shell.tab_mut().reset_dividers();
        shell.tab_mut().cycle_split(false);
    }
}

// Catches a cross that loses the hit test to a band, a cross that highlights one line, a drag that moves one
// cut, and a clamped axis that stops the other.
#[test]
fn the_cross_where_the_dividers_meet_moves_both_cuts() {
    let read_line_colors = |shell: &Shell| [DIVIDER_X, DIVIDER_Y].map(|band_id| read_divider_color(shell, band_id));
    let read_cut = |shell: &Shell| {
        let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
        [pane.max_x, pane.max_y]
    };
    let move_pointer = |shell: &mut Shell, buffers: &mut FrameBuffers, [x, y]: [i32; 2]| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(shell);
        buffers.draw(shell);
    };
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(3);
    buffers.draw(&mut shell);
    let [cut_x, cut_y] = read_cut(&shell);
    let hit = |shell: &Shell, x, y| shell.shell_solver.find_hot_id(x, y);
    assert_eq!(hit(&shell, cut_x, cut_y), DIVIDER_CROSS);
    assert_eq!(hit(&shell, cut_x, cut_y + 40), DIVIDER_X);
    assert_eq!(hit(&shell, cut_x + 40, cut_y), DIVIDER_Y);

    move_pointer(&mut shell, &mut buffers, [cut_x, cut_y]);
    assert_eq!(shell.pick_cursor_icon(false), CursorIcon::Move);
    assert_eq!(read_line_colors(&shell), [shell.shell_solver.theme().palette.accent; 2]);

    press_left(&mut shell);
    let pointer = [cut_x + 100, cut_y + 50];
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(pointer[0]), f64::from(pointer[1])));
    assert_eq!(read_cut(&shell), pointer);
    let body = shell.body_rect;
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(body.max_x), f64::from(cut_y + 60)));
    let [clamped_x, moved_y] = read_cut(&shell);
    assert!(clamped_x < body.max_x, "{clamped_x}");
    assert_eq!(moved_y, cut_y + 60);
    assert!(release_left(&mut shell));

    let inside_last_pane = [(clamped_x + body.max_x) / 2, moved_y + 100];
    move_pointer(&mut shell, &mut buffers, inside_last_pane);
    assert_eq!(read_line_colors(&shell), [shell.shell_solver.theme().palette.border; 2]);
}

// Catches a held resize key that walks the divider at the 30 Hz of the OS repeat, a filter that drops a
// quick second press, a letter key that steps against its arrow, and an Alt+Shift+0 or a double click on
// the band that leaves the cut where the keys moved it.
#[test]
fn a_held_resize_key_steps_once_per_120_ms_every_press_steps_and_a_reset_centers_the_cut() {
    let start = Instant::now();
    let apply_keys = |shell: &mut Shell, keys: &[(KeyCode, bool, u64)]| -> Vec<Option<bool>> {
        keys.iter()
            .map(|&(code, is_repeat, ms)| {
                let now = start + Duration::from_millis(ms);
                shell.apply_divider_key(PhysicalKey::Code(code), is_repeat, now)
            })
            .collect()
    };
    let read_cut = |shell: &Shell| shell.tab().calculate_pane_rects(shell.body_rect)[0].max_x;
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(1);
    buffers.draw(&mut shell);
    let centered = read_cut(&shell);
    shell.modifiers = ModifiersState::ALT | ModifiersState::SHIFT;

    let moved = apply_keys(
        &mut shell,
        &[
            (KeyCode::ArrowRight, false, 0),
            (KeyCode::KeyD, false, 10),
            (KeyCode::KeyD, true, 40),
            (KeyCode::KeyD, true, 70),
            (KeyCode::KeyD, true, 100),
            (KeyCode::KeyD, true, 210),
            (KeyCode::KeyD, true, 240),
        ],
    );
    assert_eq!(moved, [true, true, false, false, false, true, false].map(Some));
    let stepped = read_cut(&shell);
    assert!(stepped > centered);
    apply_keys(&mut shell, &[(KeyCode::KeyA, false, 300)]);
    assert!((centered..stepped).contains(&read_cut(&shell)));
    assert_eq!(apply_keys(&mut shell, &[(KeyCode::Digit0, false, 400)]), [Some(true)]);
    assert_eq!(read_cut(&shell), centered);

    apply_keys(&mut shell, &[(KeyCode::ArrowRight, false, 500)]);
    shell.modifiers = ModifiersState::empty();
    buffers.draw(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(read_cut(&shell)), 400.0));
    for _ in 0..2 {
        press_left(&mut shell);
        release_left(&mut shell);
    }
    assert_eq!(read_cut(&shell), centered);
}

// Catches a zoom of one pane that reaches the chrome or the other pane, a step that moves the top of the page off its place,
// a scroll that creeps a pixel on every round trip between two zooms, and a step to the zoom the pane already has that drops
// the clicks of a double click.
#[test]
fn a_zoom_step_scales_its_pane_alone_and_keeps_the_top_of_the_page_in_place() {
    let mut shell = open_licenses_panes(1);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let bar = find_shell_rect(&shell, id("bar")).unwrap();
    let body_top = shell.body_rect.min_y;
    shell.view_mut(0).scroll_root_to(OFF_GRID_SCROLL_Y);
    assert!(shell.zoom_view(0, 175));
    let is_on_top = |shell: &Shell| {
        let scroll_y = f64::from(shell.view(0).read_root_scroll());
        (scroll_y - f64::from(OFF_GRID_SCROLL_Y) * 1.75).abs() <= 1.0
    };
    assert!(is_on_top(&shell));
    buffers.draw(&mut shell);
    assert!(is_on_top(&shell));
    let scales = [0, 1].map(|index| shell.view(index).scale_permille());
    assert_eq!(scales, [1750, DEFAULT_SCALE_PERMILLE]);
    assert_eq!(shell.scale_permille(), DEFAULT_SCALE_PERMILLE);
    let bar_now = find_shell_rect(&shell, id("bar")).unwrap();
    assert_eq!([bar_now.y, bar_now.h], [bar.y, bar.h]);
    assert_eq!(shell.body_rect.min_y, body_top);

    shell.view_mut(0).scroll_root_to(999);
    for _ in 0..20 {
        shell.zoom_view(0, DEFAULT_ZOOM_PCT);
        shell.zoom_view(0, 175);
    }
    assert!(shell.view(0).read_root_scroll().abs_diff(999) <= 1);

    shell.apply_pointer_move(PhysicalPosition::new(300.0, 400.0));
    buffers.draw(&mut shell);
    press_left(&mut shell);
    release_left(&mut shell);
    shell.zoom_view(0, 175);
    assert!(shell.clicks.is_some());
    shell.zoom_view(0, 150);
    assert!(shell.clicks.is_none());
}

// Catches a change of the display scale that drops the zoom of a View or gives the chrome the zoom of a View.
#[test]
fn a_new_display_scale_reaches_the_chrome_and_every_view_at_its_zoom() {
    let mut shell = open_licenses_panes(1);
    assert!(shell.zoom_view(0, 150));
    assert!(shell.set_scale(1250));
    let scales = [0, 1].map(|index| shell.view(index).scale_permille());
    assert_eq!([scales[0], scales[1], shell.scale_permille()], [1875, 1250, 1250]);
}

// Catches a zoom that a reload, an address opened in the pane or a file dropped on it drops, and a new tab or pane that opens
// at the zoom of another pane.
#[test]
fn a_pane_keeps_its_zoom_through_a_reload_an_address_and_a_dropped_file_and_new_panes_open_at_the_default() {
    let files = GuestFiles::write("zoom_kept", 2);
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let read_zoom = |view: &View| (view.zoom_pct(), view.scale_permille());
    let zoomed = (Some(150), 1500);
    assert!(shell.zoom_view(0, 150));
    shell.apply_shell_action(item_id(BAR_RELOAD_ID_NAME, 0), 1280, 800);
    assert_eq!(read_zoom(shell.view(0)), zoomed);

    let edit = TextEdit::new(HostPage::Licenses.address(), usize::MAX, false, false);
    shell.mode = Mode::EditingAddress {
        edit,
        is_dragging: false,
    };
    shell.open_address(1280, 800);
    assert_eq!(shell.view(0).format_address(), HostPage::Licenses.address());
    assert_eq!(read_zoom(shell.view(0)), zoomed);

    buffers.draw(&mut shell);
    let pane = shell.calculate_view_rects()[0];
    let middle = [
        pane.min_x + i32::from(pane.width()) / 2,
        pane.min_y + i32::from(pane.height()) / 2,
    ];
    let [x, y] = middle.map(f64::from);
    drop_files(&mut shell, x, y, &files.paths[1..]);
    assert_eq!(shell.view(0).format_address(), files.address(1));
    assert_eq!(read_zoom(shell.view(0)), zoomed);

    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    assert_eq!(read_zoom(shell.view(1)), (None, DEFAULT_SCALE_PERMILLE));
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    assert_eq!(read_zoom(shell.active_view()), (None, DEFAULT_SCALE_PERMILLE));
}

// Catches a default zoom of the settings file that the first View misses until the settings page changes it, and a View at
// the default zoom that shows a badge.
#[test]
fn the_first_view_opens_at_the_default_zoom_of_the_settings_file_with_no_badge() {
    let dir = TempDir::create("shell-default-zoom");
    fs::write(dir.path.join("settings.cfg"), "default_zoom=150\n").unwrap();
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.set_scale(DEFAULT_SCALE_PERMILLE);
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).scale_permille(), 1500);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_some());
    assert!(find_shell_rect(&shell, item_id(ZOOM_RESET_ID_NAME, 0)).is_none());
}

// Catches a zoom key that only one layout or only the main block of keys reaches, a = that zooms out from the
// key of a Czech layout it sits on, an Insert of the numpad that resets the zoom, a key that steps another
// pane than the active one, a Ctrl wheel that zooms the active pane in place of the pane under the pointer or
// scrolls it as well, fractions of a touchpad that are lost, and a fraction that stays after Ctrl goes up.
#[test]
fn ctrl_with_the_zoom_keys_steps_the_active_pane_and_ctrl_with_the_wheel_the_pane_under_the_pointer() {
    let mut shell = open_licenses_panes(1);
    shell.activate_view(1);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let press = |shell: &mut Shell, text: &str, code: KeyCode| {
        let key = Key::Character(text.into());
        let active_view = shell.tab().active_view as u32;
        let id = find_zoom_shortcut_id(&key, PhysicalKey::Code(code), active_view).unwrap();
        shell.apply_shell_action(id, 1280, 800);
        shell.view(1).zoom_pct()
    };
    let [one_up, two_up] = [1, 2].map(|steps| Some(calculate_zoom_step(DEFAULT_ZOOM_PCT, steps)));
    assert_eq!(press(&mut shell, "=", KeyCode::Equal), one_up);
    assert_eq!(press(&mut shell, "+", KeyCode::NumpadAdd), two_up);
    assert_eq!(press(&mut shell, "-", KeyCode::Minus), one_up);
    assert_eq!(press(&mut shell, "0", KeyCode::Digit0), None);
    assert_eq!(press(&mut shell, "+", KeyCode::BracketRight), one_up);
    assert_eq!(press(&mut shell, "à", KeyCode::Digit0), None);
    assert_eq!(press(&mut shell, "´", KeyCode::Equal), one_up);
    assert_eq!(press(&mut shell, "=", KeyCode::Minus), two_up);
    assert_eq!(press(&mut shell, "-", KeyCode::Slash), one_up);
    assert_eq!(press(&mut shell, "0", KeyCode::Digit0), None);
    let insert = Key::Named(NamedKey::Insert);
    let numpad_0 = PhysicalKey::Code(KeyCode::Numpad0);
    assert_eq!(find_zoom_shortcut_id(&insert, numpad_0, 1), None);
    assert_eq!(shell.view(0).zoom_pct(), None);

    let pane = shell.calculate_view_rects()[0];
    let x = pane.min_x + i32::from(pane.width()) / 2;
    let y = pane.min_y + i32::from(pane.height()) / 2;
    shell.apply_pointer_move(PhysicalPosition::new(x.into(), y.into()));
    buffers.draw(&mut shell);
    shell.record_modifiers(ModifiersState::CONTROL);
    let now = Instant::now();
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), now));
    let zooms = [0, 1].map(|index| shell.view(index).zoom_pct());
    assert_eq!(zooms, [one_up, None]);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    let fraction = MouseScrollDelta::LineDelta(0.0, 0.4);
    assert!(!shell.scroll(fraction, now));
    assert!(!shell.scroll(fraction, now));
    assert!(shell.scroll(fraction, now));
    assert_eq!(shell.view(0).zoom_pct(), two_up);
    assert!(!shell.scroll(fraction, now));
    shell.record_modifiers(ModifiersState::empty());
    shell.record_modifiers(ModifiersState::CONTROL);
    assert!(!shell.scroll(fraction, now));
    assert_eq!(shell.view(0).zoom_pct(), two_up);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
}

// Catches a Ctrl wheel that zooms while the setting is off, and zoom keys that the setting turns off.
#[test]
fn with_the_wheel_zoom_off_ctrl_with_the_wheel_scrolls_and_the_keys_still_zoom() {
    let mut shell = open_licenses_panes(0);
    shell.settings.values.zooms_with_wheel = false;
    let mut buffers = FrameBuffers::new();
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    buffers.draw(&mut shell);
    shell.record_modifiers(ModifiersState::CONTROL);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now()));
    assert!(shell.view(0).read_root_scroll() > 0);
    assert_eq!(shell.view(0).zoom_pct(), None);
    assert!(shell.apply_shell_action(ZOOM_IN, 1280, 800));
    let one_up = calculate_zoom_step(DEFAULT_ZOOM_PCT, 1);
    assert_eq!(shell.view(0).zoom_pct(), Some(one_up));
}

// Catches a captured guest that loses the Ctrl wheel to a zoom of its pane.
#[test]
fn a_captured_guest_takes_the_ctrl_wheel_and_its_pane_keeps_its_zoom() {
    let files = GuestFiles::write("capture_ctrl_wheel", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_captured_keys(&files, &mut buffers);
    shell.record_modifiers(ModifiersState::CONTROL);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), Instant::now()));
    buffers.draw(&mut shell);
    let wheels: Vec<i32> = (shell.view(0).read_guest_events().iter())
        .filter_map(|sent| sent.event.wheel())
        .map(|wheel| wheel.delta_y_subpx)
        .collect();
    assert_eq!(wheels, [-16]);
    assert_eq!(shell.view(0).zoom_pct(), None);
}

// Catches a badge on a pane that follows the default zoom, a badge that resets the active pane in place of the pane it sits on,
// and a step back to the default zoom that keeps the badge.
#[test]
fn the_badge_shows_only_on_a_zoomed_pane_and_its_click_resets_that_pane() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.close_address_edit();
    shell.activate_view(0);
    assert!(shell.zoom_view(1, 125));
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let reset_ids = [0, 1].map(|index| item_id(ZOOM_RESET_ID_NAME, index));
    assert!(find_shell_rect(&shell, reset_ids[0]).is_none());
    let badge = find_shell_rect(&shell, reset_ids[1]).unwrap();
    let elements = shell.shell_solver.elements();
    let index = (elements.iter())
        .position(|element| element.id == reset_ids[1])
        .unwrap();
    assert_eq!(shell.shell_solver.element_text(index), "125%");

    click_at(&mut shell, &mut buffers, badge.x + badge.w / 2, badge.y + badge.h / 2);
    let view = shell.view(1);
    assert_eq!((view.zoom_pct(), view.scale_permille()), (None, DEFAULT_SCALE_PERMILLE));
    assert_eq!(shell.tab().active_view, 0);
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, reset_ids[1]).is_none());

    shell.apply_shell_action(ZOOM_IN, 1280, 800);
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, reset_ids[0]).is_some());
    shell.apply_shell_action(ZOOM_OUT, 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).zoom_pct(), None);
    assert!(find_shell_rect(&shell, reset_ids[0]).is_none());
}

// Catches a zoom step on a pane with its bar hidden that keeps the new zoom out of sight, a bar shown by the step that its
// deadline leaves on screen, and a Ctrl wheel that stops after one step once that bar comes up under the pointer.
#[test]
fn a_zoom_step_shows_a_hidden_bar_until_its_deadline_and_the_wheel_over_that_bar_steps_on() {
    let mut shell = open_licenses_panes(0);
    let mut buffers = FrameBuffers::new();
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_none());
    assert!(shell.zoom_view(0, 110));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, item_id(ZOOM_RESET_ID_NAME, 0)).is_some());
    let now = Instant::now();
    shell.advance_deadlines(now);
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_some());
    assert!(shell.advance_deadlines(now + BAR_REVEAL_DURATION));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_none());

    let below_reveal_zone = shell.body_rect.min_y + i32::from(REVEAL_ZONE_PX + BAR_HEIGHT) / 2;
    shell.apply_pointer_move(PhysicalPosition::new(640.0, below_reveal_zone.into()));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_none());
    shell.record_modifiers(ModifiersState::CONTROL);
    let notch = MouseScrollDelta::LineDelta(0.0, 1.0);
    assert!(shell.scroll(notch, now));
    buffers.draw(&mut shell);
    assert!(find_shell_rect(&shell, VIEW_BAR).is_some());
    assert!(shell.scroll(notch, now));
    assert_eq!(shell.view(0).zoom_pct(), Some(calculate_zoom_step(110, 2)));
}

// Catches a default zoom that moves a pane zoomed with Ctrl or leaves the other panes behind, an interface zoom that reaches the
// pages, and a bar that keeps its height or a body that keeps its top at another interface zoom.
#[test]
fn the_default_zoom_moves_every_pane_but_a_zoomed_one_and_the_interface_zoom_moves_the_chrome_alone() {
    let dir = TempDir::create("shell-zoom-settings");
    let mut shell = open_licenses_panes(2);
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    assert!(shell.zoom_view(1, 125));
    let mut buffers = FrameBuffers::new();
    let read_scales = |shell: &Shell| [0, 1, 2].map(|index| shell.view(index).scale_permille());
    for default_zoom_pct in [100, 200, 150] {
        let action = SettingsAction::SetDefaultZoom(default_zoom_pct);
        shell.settings.apply_action(action);
        shell.rebuild_from_settings();
        buffers.draw(&mut shell);
        let default_scale = compose_scale(DEFAULT_SCALE_PERMILLE, default_zoom_pct);
        let at = format!("default zoom {default_zoom_pct}");
        assert_eq!(read_scales(&shell), [default_scale, 1250, default_scale], "{at}");
        assert_eq!(shell.view(1).zoom_pct(), Some(125), "{at}");
        let badge = find_shell_rect(&shell, item_id(ZOOM_RESET_ID_NAME, 1));
        assert!(badge.is_some(), "{at}");
    }

    shell.settings.apply_action(SettingsAction::SetUiZoom(120));
    shell.rebuild_from_settings();
    buffers.draw(&mut shell);
    assert_eq!(shell.scale_permille(), 1200);
    let bar = find_shell_rect(&shell, id("bar")).unwrap();
    let bar_h = to_device_px(BAR_HEIGHT.into(), 1200) as i32;
    assert_eq!([bar.h, shell.body_rect.min_y], [bar_h, bar_h]);
    assert_eq!(read_scales(&shell), [1500, 1250, 1500]);
}

// Catches a wheel notch, an arrow step, an autoscroll or the scroll of a selection at the edge of its pane that moves
// the page by the interface zoom, which at 200 % doubles every turn of the wheel on the page.
#[test]
fn the_wheel_the_arrows_and_the_autoscroll_move_the_page_alike_at_every_interface_zoom() {
    #[derive(Debug, PartialEq)]
    struct PageMoves {
        notch_px: f64,
        arrow_px: i32,
        autoscroll_speed: f64,
        edge_scroll_speed: f64,
    }
    let read_moves = |ui_zoom_pct: u16| {
        let mut shell = open_licenses_panes(0);
        shell.settings.values.ui_zoom_pct = ui_zoom_pct;
        shell.rebuild_from_settings();
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let notch_px = shell.calculate_wheel_px(0, shell.view(0).find_root_bar(VERTICAL).unwrap(), 1.0);
        assert!(shell.apply_scroll_key(&Key::Named(ArrowDown), Instant::now()));
        let arrow_px = shell.view(0).read_root_scroll();
        let origin = [640, 400];
        let past_deadzone = 400 + shell.to_device(AUTOSCROLL_DEADZONE_PX) + 40;
        shell.input.pointer_y = past_deadzone as i16;
        let autoscroll_speed = shell.calculate_middle_scroll_speed(origin)[VERTICAL];
        shell.input.pointer_y = (shell.calculate_view_rects()[0].max_y - 10) as i16;
        PageMoves {
            notch_px,
            arrow_px,
            autoscroll_speed,
            edge_scroll_speed: shell
                .find_edge_scroll(0, 0)
                .and_then(|velocity| velocity.axes[VERTICAL])
                .map_or(0.0, |axis| axis.speed),
        }
    };
    let at_100 = read_moves(100);
    assert!(at_100.notch_px > 0.0 && at_100.arrow_px > 0);
    assert!(at_100.autoscroll_speed > 0.0 && at_100.edge_scroll_speed > 0.0);
    assert_eq!(read_moves(200), at_100);
}

// Catches a least length of the thumb taken at the scale of the View, which halves the thumb at 50 % beside a scrollbar band
// that keeps its width.
#[test]
fn the_thumb_keeps_its_least_length_at_every_zoom_of_its_view() {
    let files = GuestFiles::write("zoom_thumb", 1);
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..UiElement::default()
    };
    let tall = UiElement {
        parent_index: 0,
        height: 60_000,
        ..UiElement::default()
    };
    fs::write(&files.paths[0], build_static_frame_image(&[root, tall], "")).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    let mut read_thumb_h = |shell: &mut Shell| {
        buffers.draw(shell);
        let rect = shell.calculate_view_rects()[0];
        find_painted_thumb(&buffers, rect).size[1]
    };
    let at_100 = read_thumb_h(&mut shell);
    assert!(shell.zoom_view(0, 50));
    assert_eq!(shell.view(0).scale_permille(), 500);
    assert_eq!(read_thumb_h(&mut shell), at_100);
}

// Catches a wheel that leaves a list under the pointer for the page, an end of the list that moves the page inside the
// same gesture, a latch that never runs out, and a latch that holds a list the pointer left.
#[test]
fn a_wheel_over_a_list_scrolls_it_and_its_end_holds_the_page_until_the_latch_runs_out() {
    let files = GuestFiles::write("list_latch", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let notch = MouseScrollDelta::LineDelta(0.0, -1.0);
    assert!(shell.scroll(notch, at(0)));
    assert!(read_list_offset(&shell) > 0);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    scroll_list_to(&mut shell, &mut buffers, i32::MAX);
    assert!(!shell.scroll(notch, at(100)));
    assert!(!shell.scroll(notch, at(240)));
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert!(shell.scroll(notch, at(391)));
    assert!(shell.view(0).read_root_scroll() > 0);

    shell.view_mut(0).scroll_root_to(0);
    scroll_list_to(&mut shell, &mut buffers, 0);
    assert!(shell.scroll(notch, at(1000)));
    scroll_list_to(&mut shell, &mut buffers, i32::MAX);
    assert!(!shell.scroll(notch, at(1100)));
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y - 50);
    assert!(shell.scroll(notch, at(1200)));
    assert!(shell.view(0).read_root_scroll() > 0);
}

// Catches a list that takes the wheel ahead of the text area with focus under the pointer inside it.
#[test]
fn a_focused_text_area_inside_a_list_takes_the_wheel_first() {
    let files = GuestFiles::write("list_text_area", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_focused_text_area(&files, &mut buffers, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    scroll_list_to(&mut shell, &mut buffers, 4);
    let field_scroll = |shell: &Shell| read_field_edit(shell).to_focused_field(LIST_FIELD).scroll_y;
    let scrolled = field_scroll(&shell);
    assert!(scrolled > 0);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), Instant::now()));
    assert!(field_scroll(&shell) < scrolled);
    assert_eq!(read_list_offset(&shell), 4);
}

// Catches a page step of the wheel taken from the first target, which leaves a focused text area with no step at all and
// moves the page by the box of a list at its end.
#[test]
fn a_page_step_of_the_wheel_moves_each_target_by_seven_eighths_of_its_own_box() {
    let files = GuestFiles::write("list_page_step", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_focused_text_area(&files, &mut buffers, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    shell.settings.values.scroll.wheel_step = WheelStep::Page;
    let field_scroll = |shell: &Shell| read_field_edit(shell).to_focused_field(LIST_FIELD).scroll_y;
    let scrolled = field_scroll(&shell);
    let field_step = shell.view(0).solver().node_rect(3).h * 7 / 8;
    assert!(scrolled >= field_step && field_step > 0);
    let start = Instant::now();
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), start));
    assert_eq!(scrolled - field_scroll(&shell), field_step);

    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.settings.values.scroll.wheel_step = WheelStep::Page;
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    scroll_list_to(&mut shell, &mut buffers, i32::MAX);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), start));
    let page_step = shell.view(0).solver().node_rect(0).h * 7 / 8;
    assert_eq!(shell.view(0).read_root_scroll(), page_step);
}

// Catches a glide of a list or of the page that loses or adds pixels against the same notches with no glide, at three
// refresh rates.
#[test]
fn notches_on_a_list_and_on_the_page_glide_to_the_pixel_the_same_notches_reach_at_once() {
    let files = GuestFiles::write("list_glide", 1);
    for hz in GLIDE_REFRESH_RATES {
        let frame = Duration::from_secs(1) / hz;
        let mut buffers = FrameBuffers::new();
        let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
        let [mut gliding, mut stepped] = [0, 1].map(|_| open_list_page(&files, &elements, &mut buffers));
        gliding.settings.values.scroll = SMOOTH_SCROLL;
        let list = find_list_rect(&gliding);
        let mut at = Instant::now();
        for [x, y] in [[list.x + 100, list.y + 150], [list.x + 100, list.y - 50]] {
            for shell in [&mut gliding, &mut stepped] {
                move_pointer(shell, &mut buffers, x, y);
            }
            for lines in [-1.0, -1.0, 1.0] {
                at += Duration::from_millis(400);
                let notch = MouseScrollDelta::LineDelta(0.0, lines);
                stepped.scroll(notch, at);
                assert!(gliding.scroll(notch, at), "{hz} Hz");
                let mut frames = 0;
                while gliding.has_active_glide() {
                    frames += 1;
                    assert!(frames < 1000, "the glide never stops at {hz} Hz");
                    step_glide_frame(&mut gliding, &mut buffers, &mut at, frame);
                }
            }
        }
        let read = |shell: &Shell| [read_list_offset(shell), shell.view(0).read_root_scroll()];
        assert!(read(&stepped).iter().all(|&offset| offset > 0), "{hz} Hz");
        assert_eq!(read(&gliding), read(&stepped), "{hz} Hz");
    }
}

// Catches on each axis a thumb of a list that drags the page, drags the list by another ratio or on the other axis, a press
// on its track that jumps the page or leaves the thumb away from the pointer, and Shift presses on its track that step
// another container, step by the length of the other axis or ignore the deadlines of the track.
#[test]
fn the_thumb_and_the_track_of_a_list_drag_jump_and_step_it_on_each_axis() {
    let files = GuestFiles::write("list_thumb", 1);
    let mut buffers = FrameBuffers::new();
    for axis in [HORIZONTAL, VERTICAL] {
        let name = ["x", "y"][axis];
        let bar = Scrollbar {
            id: SCROLLED_LIST,
            axis,
        };
        let elements = if axis == HORIZONTAL {
            build_wide_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X)
        } else {
            build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y)
        };
        let mut shell = open_list_page(&files, &elements, &mut buffers);
        let list = find_list_rect(&shell);
        let [start, length] = [[list.x, list.w], [list.y, list.h]][axis];
        let band_middle = [list.y + list.h, list.x + list.w][axis] - i32::from(SCROLLBAR_BAND_PX / 2);
        let point_at = |shell: &mut Shell, buffers: &mut FrameBuffers, along: i32| {
            let [x, y] = if axis == HORIZONTAL {
                [along, band_middle]
            } else {
                [band_middle, along]
            };
            move_pointer(shell, buffers, x, y);
        };
        let on_axis = |offset: i32| {
            let mut offsets = [0; 2];
            offsets[axis] = offset;
            offsets
        };
        let thumb = shell.view(0).calculate_scroll_thumb(bar).unwrap();
        point_at(&mut shell, &mut buffers, start + thumb.length / 2);
        assert_eq!(shell.find_pointer_bar(0), Some(bar), "{name}");
        press_left(&mut shell);
        point_at(&mut shell, &mut buffers, start + thumb.length / 2 + THUMB_DRAG_PX);
        let max = shell.view(0).calculate_max_scroll(bar);
        let track = length - thumb.length;
        let dragged = on_axis(THUMB_DRAG_PX * max / track);
        assert_eq!(read_list_offsets(&shell), dragged, "{name}");
        assert_eq!(shell.view(0).read_root_scroll(), 0, "{name}");
        assert!(release_left(&mut shell), "{name}");

        shell.view_mut(0).input.scrolls.scroll_to(bar, 0);
        let press_at = start + length * 2 / 3;
        point_at(&mut shell, &mut buffers, press_at);
        press_left(&mut shell);
        let centered = shell.view(0).calculate_scroll_thumb(bar).unwrap();
        let thumb_center = start + centered.offset + centered.length / 2;
        assert!((thumb_center - press_at).abs() <= 1, "{name}");
        assert!(release_left(&mut shell), "{name}");

        shell.view_mut(0).input.scrolls.scroll_to(bar, 0);
        point_at(&mut shell, &mut buffers, start + length - 5);
        shell.record_modifiers(ModifiersState::SHIFT);
        let pressed_at = Instant::now();
        shell.apply_mouse_button(MouseButton::Left, true, pressed_at, 1280, 800);
        let page_px = shell.view(0).calculate_page_step_px(bar);
        assert_eq!(page_px, length * 7 / 8, "{name}");
        assert_eq!(read_list_offsets(&shell), on_axis(page_px), "{name}");
        let repeat_at = pressed_at + TRACK_REPEAT_DELAY;
        assert_eq!(shell.find_next_deadline(), Some(repeat_at), "{name}");
        assert!(
            !shell.advance_scrollbar_track(pressed_at + TRACK_REPEAT_DELAY / 2),
            "{name}"
        );
        assert!(shell.advance_scrollbar_track(repeat_at), "{name}");
        let stepped = on_axis((2 * page_px).min(max));
        assert_eq!(read_list_offsets(&shell), stepped, "{name}");
        assert_eq!(shell.view(0).read_root_scroll(), 0, "{name}");
        release_left(&mut shell);
        shell.record_modifiers(ModifiersState::empty());
    }
}

// Catches a band of a list that wins where it lies under the band of the page, which the page paints over it.
#[test]
fn where_the_band_of_a_list_meets_the_band_of_the_page_the_page_wins() {
    let files = GuestFiles::write("list_bands", 1);
    let mut buffers = FrameBuffers::new();
    let mut elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    elements[2].layout_flags |= LAYOUT_EXPAND_W;
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    let rect = shell.calculate_view_rects()[0];
    assert_eq!(list.x + list.w, rect.max_x);
    move_pointer(&mut shell, &mut buffers, rect.max_x - 3, list.y + list.h / 2);
    let root = shell.view(0).find_root_bar(VERTICAL);
    assert_eq!(shell.find_pointer_bar(0), root);
}

// Catches a band that keeps the thumb thin under the pointer, and a page that keeps the hover of the element under the band.
#[test]
fn the_pointer_on_the_band_of_a_list_widens_its_thumb_and_takes_the_hover_from_the_page() {
    let files = GuestFiles::write("list_hover", 1);
    let mut buffers = FrameBuffers::new();
    let mut elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    elements[3].id = LIST_ROW;
    elements[3].a11y_flags = A11Y_TAKES_POINTER;
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + list.w - 20, list.y + 10);
    assert_eq!(shell.view(0).solved_hot_index(), Some(3));
    let thin = find_painted_thumb(&buffers, ClipRect::from_viewport(list.x, list.y, list.w, list.h));
    assert_eq!(thin.size[0] as u16, SCROLLBAR_THUMB_PX);
    assert!(shell.apply_pointer_move(PhysicalPosition::new(
        f64::from(list.x + list.w - 3),
        f64::from(list.y + 10)
    )));
    buffers.draw(&mut shell);
    let wide = find_painted_thumb(&buffers, ClipRect::from_viewport(list.x, list.y, list.w, list.h));
    assert_eq!(wide.size[0] as u16, SCROLLBAR_HOT_THUMB_PX);
    assert_eq!(shell.view(0).solved_hot_index(), None);
    assert_eq!(
        shell.find_view_hover_ids(0, shell.pointer_view == Some(0)),
        [0; FRAME_HOVER_IDS]
    );
}

// Catches a band whose thumb stays thin under the pointer while the guest sends a new frame every refresh, since the bar was
// looked for on a frame with no solve yet.
#[test]
fn the_band_of_a_guest_that_sends_a_frame_every_refresh_widens_under_the_pointer() {
    let files = GuestFiles::write("list_band_live", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let image = build_waking_frame_image(&elements, LIST_TEXT, 1);
    fs::write(&files.paths[0], image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + list.w - 3, list.y + 10);
    for _ in 0..3 {
        buffers.draw(&mut shell);
        assert_eq!(shell.view(0).input.scrolls.active_bar, Some(LIST_BAR));
        let thumbs = collect_thumbs(&buffers.primitives, list);
        assert_eq!(thumbs[0].size[0] as u16, SCROLLBAR_HOT_THUMB_PX);
    }
}

// Catches a page of the Host rebuilt with the pointer on its band whose solve hovers the element under the band and draws
// the thumb thin, since the bar was looked for on a page with no solve yet.
#[test]
fn a_page_of_the_host_rebuilt_with_the_pointer_on_its_band_hovers_nothing_under_the_band() {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let root_bar = shell.view(0).find_root_bar(VERTICAL).unwrap();
    let band = shell.view(0).calculate_scroll_band(root_bar).unwrap();
    move_pointer(&mut shell, &mut buffers, band.max_x - 3, band.min_y + 40);
    assert_eq!(shell.view(0).input.scrolls.active_bar, Some(root_bar));
    shell.rebuild_from_settings();
    assert_eq!(shell.find_pointer_view(0), None);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).solved_hot_index(), None);
    assert_eq!(shell.view(0).input.scrolls.active_bar, Some(root_bar));
}

// Catches a key that scrolls the band of a list away from a still pointer while the list keeps its thumb wide in that frame,
// since the bar was looked for on the boxes of the frame before, and a frame after it that sees a change of the hover.
#[test]
fn a_key_that_scrolls_the_band_of_a_list_away_from_the_pointer_narrows_its_thumb_in_that_frame() {
    let files = GuestFiles::write("list_band_key", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + list.w - 3, list.y + list.h - 5);
    assert_eq!(shell.view(0).input.scrolls.active_bar, Some(LIST_BAR));
    assert!(shell.apply_scroll_key(&Key::Named(PageDown), Instant::now()));
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).input.scrolls.active_bar, None);
    let thumbs = collect_thumbs(&buffers.primitives, find_list_rect(&shell));
    assert!(thumbs.iter().all(|thumb| thumb.size[0] as u16 == SCROLLBAR_THUMB_PX));
    assert!(!shell.has_hover_changed(shell.find_shell_hot_id()));
}

// Catches a guest that reads the hover and gets the ids of the row under the band of a list that a key brought under a still
// pointer, since the hover after the solve was read on the boxes of the frame before.
#[test]
fn a_band_that_a_key_brings_under_the_pointer_hovers_no_row_under_it() {
    let files = GuestFiles::write("list_band_hover", 1);
    let mut buffers = FrameBuffers::new();
    let mut elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    for row in &mut elements[3..3 + LIST_ROWS] {
        row.id = LIST_ROW;
    }
    fs::write(&files.paths[0], build_hovering_frame_image(&elements, LIST_TEXT)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    let list = find_list_rect(&shell);
    shell.view_mut(0).scroll_root_to(400);
    move_pointer(&mut shell, &mut buffers, list.x + list.w - 3, list.y + 10);
    assert_ne!(shell.view(0).input.hover_ids[0], LIST_ROW);
    assert!(shell.apply_scroll_key(&Key::Named(Home), Instant::now()));
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).input.scrolls.active_bar, Some(LIST_BAR));
    assert_eq!(shell.view(0).input.hover_ids, [0; FRAME_HOVER_IDS]);
}

// Catches keys that scroll the page after a press in a list, a list at its end that holds the keys, and `Home` and `End`
// that go to the page.
#[test]
fn after_a_press_in_a_list_the_keys_scroll_the_list_and_at_its_end_the_page() {
    let files = GuestFiles::write("list_keys", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    click_at(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let now = Instant::now();
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::PageDown), now));
    let page_px = shell.view(0).calculate_page_step_px(LIST_BAR);
    assert_eq!(read_list_offset(&shell), page_px);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::End), now));
    let max = shell.view(0).calculate_max_scroll(LIST_BAR);
    assert_eq!(read_list_offset(&shell), max);
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::PageDown), now));
    assert_eq!(read_list_offset(&shell), max);
    assert!(shell.view(0).read_root_scroll() > 0);
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::Home), now));
    assert_eq!(read_list_offset(&shell), 0);
    assert!(shell.view(0).read_root_scroll() > 0);
}

// Catches a PageDown held near the end of a gliding list that reaches the guest, since the room left on the offset says the
// list still moves while its glide already reaches the end.
#[test]
fn a_page_down_held_near_the_end_of_a_gliding_list_passes_to_the_page() {
    let files = GuestFiles::write("list_glide_keys", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let list = find_list_rect(&shell);
    click_at(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let max = shell.view(0).calculate_max_scroll(LIST_BAR);
    scroll_list_to(&mut shell, &mut buffers, max - 10);
    let now = Instant::now();
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::PageDown), now));
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::PageDown), now));
    let page_destination = shell.view(0).calculate_root_destination();
    assert!(page_destination > 0);
    let mut at = now;
    glide_to_rest(&mut shell, &mut buffers, &mut at);
    assert_eq!(read_list_offset(&shell), max);
    assert_eq!(shell.view(0).read_root_scroll(), page_destination);
}

// Catches a middle press that scrolls the page over a list with room, and an autoscroll that runs on once the list
// left the frame.
#[test]
fn the_middle_autoscroll_moves_the_list_under_the_pointer_and_ends_once_the_list_goes() {
    let files = GuestFiles::write("list_autoscroll", 2);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 50);
    let now = Instant::now();
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, now, 1280, 800));
    shell.input.pointer_y += 100;
    shell.advance_autoscroll(now);
    shell.advance_autoscroll(now + MAX_AUTOSCROLL_STEP);
    assert!(read_list_offset(&shell) > 0);
    assert_eq!(shell.view(0).read_root_scroll(), 0);

    let without_list = build_list_frame(LIST_ROWS, false, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    fs::write(&files.paths[1], build_static_frame_image(&without_list, LIST_TEXT)).unwrap();
    shell.load_into_view(
        0,
        View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert!(view.calculate_max_scroll(view.find_root_bar(VERTICAL).unwrap()) > 0);
    assert!(!matches!(shell.mode, Mode::Dragging(Drag::Autoscroll { .. })));
}

// Catches a selection past the bottom edge of a list that scrolls the page and leaves the list where it was.
#[test]
fn a_selection_past_the_bottom_edge_of_a_list_scrolls_the_list() {
    let files = GuestFiles::write("list_selection", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 4, list.y + 10);
    press_left(&mut shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + list.h + 30);
    let mut at = Instant::now();
    for _ in 0..3 {
        at += MAX_AUTOSCROLL_STEP;
        shell.advance_autoscroll(at);
        buffers.draw(&mut shell);
    }
    assert!(read_list_offset(&shell) > 0);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    release_left(&mut shell);
}

// Catches a tab that hides while a list glides and finds the list moving by itself when it comes back.
#[test]
fn a_tab_that_hides_takes_the_glides_of_a_list_and_of_the_page_to_their_destinations() {
    let files = GuestFiles::write("list_tab_glides", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let list = find_list_rect(&shell);
    let now = Instant::now();
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), now));
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y - 50);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), now + WHEEL_LATCH * 2));
    let view = shell.view(0);
    let destinations = [
        view.input.scrolls.calculate_glide_destination(LIST_BAR),
        view.calculate_root_destination(),
    ];
    assert!(destinations.iter().all(|&destination| destination > 0));
    shell.apply_shell_action(OPEN_LICENSES, 1280, 800);
    shell.select_tab(0);
    assert!(!shell.has_active_glide());
    let view = shell.view(0);
    assert_eq!([read_list_offset(&shell), view.read_root_scroll()], destinations);
}

// Catches a root with no `scroll_y` that scrolls a tall content, and a guest that loses the wheel to a page that cannot move.
#[test]
fn a_root_with_no_scroll_keeps_a_tall_content_still_and_hands_the_wheel_to_the_guest() {
    let files = GuestFiles::write("root_no_scroll", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(0, 0);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    assert_eq!(shell.view(0).find_root_bar(VERTICAL), None);
    assert!(
        shell
            .view(0)
            .passes_wheel_to_guest(list.x + 100, list.y + 150, VERTICAL)
    );
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now()));
    assert!(shell.view(0).has_unsent_events());
    assert_eq!(shell.view(0).solver().node_rect(2).y, list.y);
}

// Catches a press and a toggle on a page of the Host that send it back to its top, since each one builds the page again.
#[test]
fn a_press_in_about_licenses_and_a_toggle_in_about_settings_keep_the_scroll() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_under_pointer(&mut buffers);
    shell.view_mut(0).scroll_root_to(300);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    release_left(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).read_root_scroll(), 300);

    let dir = TempDir::create("shell-settings-scroll");
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 600);
    buffers.draw_at(&mut shell, 1280, 600);
    let view = shell.view(0);
    let toggle = find_settings_button(view, &shell.settings, SettingsAction::ToggleWheelZoom).unwrap();
    let rect = view.solver().node_rect(find_view_element(view, toggle));
    let offset = rect.y - shell.calculate_view_rects()[0].min_y - 100;
    shell.view_mut(0).scroll_root_to(offset);
    buffers.draw_at(&mut shell, 1280, 600);
    let scrolled = shell.view(0).read_root_scroll();
    assert!(scrolled > 0);
    click_view_element(&mut shell, &mut buffers, toggle);
    buffers.draw_at(&mut shell, 1280, 600);
    assert_eq!(shell.view(0).read_root_scroll(), scrolled);
}

// Catches a click on a setting in the middle of a glide of the page that clamps the glide against the empty record of the
// frame built for the click and sends the page to its top.
#[test]
fn a_click_on_a_setting_in_the_middle_of_a_glide_keeps_the_page_where_the_glide_goes() {
    let dir = TempDir::create("shell-settings-glide");
    let mut buffers = FrameBuffers::new();
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    shell.render_opening_frame(1280, 600);
    buffers.draw_at(&mut shell, 1280, 600);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let toggle = find_settings_button(shell.view(0), &shell.settings, SettingsAction::ToggleWheelZoom);
    let toggle = toggle.unwrap();
    let mut at = Instant::now();
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 300.0));
    buffers.draw_at(&mut shell, 1280, 600);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -2.0), at));
    step_glide_frame(&mut shell, &mut buffers, &mut at, GLIDE_FRAME);
    let destination = shell.view(0).calculate_root_destination();
    let gliding = shell.view(0).read_root_scroll();
    assert!(gliding > 0 && destination > gliding);
    shell.view_mut(0).input.pressed_id = 0;
    let action = find_settings_action(toggle, &shell.settings).unwrap();
    shell.settings.apply_action(action);
    shell.rebuild_from_settings();
    shell.advance_scroll_glides(at + GLIDE_FRAME);
    assert!(shell.view(0).read_root_scroll() >= gliding);
    glide_to_rest(&mut shell, &mut buffers, &mut at);
    assert_eq!(shell.view(0).read_root_scroll(), destination);
}

// Catches a band of a pane that takes the press of the close button of a bar shown over it, and a guest that keeps a hover
// while the pointer rests on a band.
#[test]
fn the_close_button_over_a_scrolled_pane_closes_it_and_a_band_clears_the_hover() {
    let files = GuestFiles::write("bar_over_band", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(
        1,
        View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    shell.settings.values.always_shows_address_bar = true;
    shell.rebuild_from_settings();
    buffers.draw(&mut shell);
    let close = item_id(VIEW_CLOSE_ID_NAME, 0);
    let rect = find_shell_rect(&shell, close).unwrap();
    move_pointer(&mut shell, &mut buffers, rect.x + rect.w / 2, rect.y + rect.h / 2);
    press_left(&mut shell);
    release_left(&mut shell);
    assert_eq!(shell.tab().views.len(), 1);

    buffers.draw(&mut shell);
    let rect = shell.calculate_view_rects()[0];
    move_pointer(&mut shell, &mut buffers, rect.max_x - 3, rect.min_y + 200);
    assert!(shell.find_pointer_bar(0).is_some());
    assert_eq!(
        shell.find_view_hover_ids(0, shell.pointer_view == Some(0)),
        [0; FRAME_HOVER_IDS]
    );
}

// Catches a frame log that calls a frame which moved only a nested list anything but a scroll.
#[test]
fn the_frame_log_calls_a_frame_that_moved_only_a_list_a_scroll() {
    let files = GuestFiles::write("list_frame_log", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.start_frame_log();
    let start = Instant::now();
    shell.record_renderer_timings(0.0, 0.0, 0.0, 0.0, "Mailbox", 0, 0, None, 0.0, start);
    scroll_list_to(&mut shell, &mut buffers, 40);
    shell.has_adopted_job = false;
    shell.record_renderer_timings(0.0, 0.0, 0.0, 0.0, "Mailbox", 0, 0, None, 0.0, start);
    let log = shell.take_frame_log().expect("the log was started");
    assert_eq!(log[1].cause, "scroll");
    assert_eq!(log[1].scroll_y, 0);
}

// Catches a wheel on x that misses a list that scrolls only on x or moves the page, a wheel on y over that list that moves the
// page inside the latch of the list or stays with the list once the latch ran out, a Shift that keeps a vertical wheel on y,
// a guest of a page that cannot scroll that gets the wheel turned sideways or with no `key::MOD_SHIFT`, and a Ctrl with Shift
// that scrolls.
#[test]
fn a_wheel_on_x_moves_a_list_that_scrolls_on_x_and_shift_turns_a_vertical_wheel_sideways() {
    let files = GuestFiles::write("list_wheel_x", 2);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(-1.0, 0.0), at(0)));
    let notch = read_list_offsets(&shell)[HORIZONTAL];
    assert!(notch > 0);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(10)));
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(161)));
    assert_eq!(read_list_offsets(&shell), [notch, 0]);
    assert!(shell.view(0).read_root_scroll() > 0);
    buffers.draw(&mut shell);
    shell.record_modifiers(ModifiersState::SHIFT);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(600)));
    assert_eq!(read_list_offsets(&shell)[HORIZONTAL], 2 * notch);
    shell.record_modifiers(ModifiersState::SHIFT | ModifiersState::CONTROL);
    let scale_permille = shell.view(0).scale_permille();
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, 1.0), at(1000)));
    let zoomed_permille = shell.view(0).scale_permille();
    assert_ne!(zoomed_permille, scale_permille);
    let zoomed = rescale_device_px(2 * notch, scale_permille, zoomed_permille);
    assert_eq!(read_list_offsets(&shell)[HORIZONTAL], zoomed);

    let still = build_list_page(0, 0);
    fs::write(&files.paths[1], build_static_frame_image(&still, LIST_TEXT)).unwrap();
    shell.load_into_view(
        0,
        View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    buffers.draw(&mut shell);
    shell.record_modifiers(ModifiersState::empty());
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    shell.record_modifiers(ModifiersState::SHIFT);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(1400)));
    buffers.draw(&mut shell);
    let wheels: Vec<[i32; 3]> = (shell.view(0).read_guest_events().iter())
        .filter_map(|sent| {
            let modifiers = i32::from(sent.event.modifiers);
            sent.event
                .wheel()
                .map(|wheel| [wheel.delta_x_subpx, wheel.delta_y_subpx, modifiers])
        })
        .collect();
    assert_eq!(wheels, [[0, 16, i32::from(key::MOD_SHIFT)]]);
    shell.record_modifiers(ModifiersState::empty());
}

// Catches a sideways swipe whose fractions glide like notches, and a whole line on x inside the swipe window of a fraction
// on x that glides.
#[test]
fn the_fractions_of_a_sideways_swipe_and_a_whole_line_inside_it_move_the_list_at_once() {
    let files = GuestFiles::write("list_swipe_x", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    let mut offset = 0;
    for ms in [0, 10, 20] {
        assert!(shell.scroll(MouseScrollDelta::LineDelta(-0.3, 0.0), at(ms)));
        assert!(!shell.has_active_glide());
        assert!(read_list_offsets(&shell)[HORIZONTAL] > offset);
        offset = read_list_offsets(&shell)[HORIZONTAL];
    }
    assert!(shell.scroll(MouseScrollDelta::LineDelta(-1.0, 0.0), at(70)));
    assert!(!shell.has_active_glide());
    assert!(read_list_offsets(&shell)[HORIZONTAL] > offset);
}

// Catches a wheel on x over a focused text area that scrolls the text area, which scrolls only on y, ahead of its list.
#[test]
fn a_wheel_on_x_over_a_focused_text_area_moves_its_list_and_leaves_the_text_area() {
    let files = GuestFiles::write("list_text_area_x", 1);
    let mut buffers = FrameBuffers::new();
    let list_flags = LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y;
    let mut shell = open_focused_text_area(&files, &mut buffers, LAYOUT_SCROLL_Y, list_flags);
    (shell.view_mut(0).input.scrolls).scroll_to(LIST_X_BAR, 50);
    buffers.draw(&mut shell);
    let field_scroll = |shell: &Shell| read_field_edit(shell).to_focused_field(LIST_FIELD).scroll_y;
    let scrolled = field_scroll(&shell);
    assert!(scrolled > 0);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(1.0, 0.0), Instant::now()));
    assert!(read_list_offsets(&shell)[HORIZONTAL] < 50);
    assert_eq!(field_scroll(&shell), scrolled);
}

// Catches page keys and arrows up and down that move a list that scrolls only on x after a press in it, side arrows that move
// the page or step by another length, and a side arrow at the end of the list that a key of the guest never gets.
#[test]
fn after_a_press_in_a_list_that_scrolls_on_x_the_page_keys_move_the_page_and_the_side_arrows_the_list() {
    let files = GuestFiles::write("list_keys_x", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    click_at(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let now = Instant::now();
    let mut root_scroll = 0;
    for key in [NamedKey::ArrowDown, NamedKey::PageDown, NamedKey::End] {
        assert!(shell.apply_scroll_key(&Key::Named(key), now));
        assert!(shell.view(0).read_root_scroll() > root_scroll);
        root_scroll = shell.view(0).read_root_scroll();
        assert_eq!(read_list_offsets(&shell), [0, 0]);
    }
    let line_px = shell.measure_scroll_line_px();
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::ArrowRight), now));
    assert_eq!(read_list_offsets(&shell)[HORIZONTAL], line_px);
    let max = shell.view(0).calculate_max_scroll(LIST_X_BAR);
    (shell.view_mut(0).input.scrolls).scroll_to(LIST_X_BAR, max);
    assert!(!shell.apply_scroll_key(&Key::Named(NamedKey::ArrowRight), now));
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::ArrowLeft), now));
    assert_eq!(read_list_offsets(&shell)[HORIZONTAL], max - line_px);
    assert_eq!(shell.view(0).read_root_scroll(), root_scroll);
}

// Catches an arrow to the right held near the end of a gliding list that stays with the list, since the room left on its
// offset lets the list move while its glide already reaches the end.
#[test]
fn an_arrow_right_held_near_the_end_of_a_gliding_list_passes_to_the_page() {
    let files = GuestFiles::write("list_glide_keys_x", 1);
    let mut buffers = FrameBuffers::new();
    let mut elements = build_list_page(LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X);
    let last = elements.len() - 1;
    elements[last].width = 3000;
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.settings.values.scroll = SMOOTH_SCROLL;
    let list = find_list_rect(&shell);
    click_at(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let max = shell.view(0).calculate_max_scroll(LIST_X_BAR);
    (shell.view_mut(0).input.scrolls).scroll_to(LIST_X_BAR, max - 10);
    buffers.draw(&mut shell);
    let now = Instant::now();
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::ArrowRight), now));
    assert!(shell.apply_scroll_key(&Key::Named(NamedKey::ArrowRight), now));
    let root_bar = shell.view(0).find_root_bar(HORIZONTAL).unwrap();
    let page_destination = (shell.view(0).input.scrolls).calculate_glide_destination(root_bar);
    assert!(page_destination > 0);
    let mut at = now;
    glide_to_rest(&mut shell, &mut buffers, &mut at);
    assert_eq!(read_list_offsets(&shell)[HORIZONTAL], max);
    let page = shell.view(0).input.scrolls.find_offset(root_bar.id);
    assert_eq!(page[HORIZONTAL], page_destination);
}

// Catches a hover on the bottom band that widens no thumb or both, a move from one band to the other that asks for no frame,
// and a press in the corner where the two bands meet that a band takes from the page.
#[test]
fn the_bottom_band_widens_its_own_thumb_and_the_corner_belongs_to_the_page() {
    let files = GuestFiles::write("list_bands_x", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_wide_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 20, list.y + list.h - 3);
    assert_eq!(shell.find_pointer_bar(0), Some(LIST_X_BAR));
    let thumbs = collect_thumbs(&buffers.primitives, list);
    let read_thickness = |thumb: &GpuPrimitive| thumb.size[0].min(thumb.size[1]) as u16;
    let [bottom, right] = [true, false].map(|is_bottom| {
        let thumb = (thumbs.iter()).find(|thumb| (thumb.size[0] > thumb.size[1]) == is_bottom);
        read_thickness(thumb.expect("both thumbs are drawn"))
    });
    assert_eq!([bottom, right], [SCROLLBAR_HOT_THUMB_PX, SCROLLBAR_THUMB_PX]);
    assert!(shell.apply_pointer_move(PhysicalPosition::new(
        f64::from(list.x + list.w - 3),
        f64::from(list.y + 20)
    )));
    assert_eq!(shell.find_pointer_bar(0), Some(LIST_BAR));
    buffers.draw(&mut shell);
    move_pointer(&mut shell, &mut buffers, list.x + list.w - 3, list.y + list.h - 3);
    assert_eq!(shell.find_pointer_bar(0), None);
    assert_eq!(shell.find_pointer_view(0), Some(0));
}

// Catches a bottom band of a pane that takes the pointer from the divider below the pane.
#[test]
fn the_divider_wins_over_the_bottom_band_of_the_pane_above_it() {
    let files = GuestFiles::write("divider_band_x", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(3);
    let mut elements = build_list_page(LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let last = elements.len() - 1;
    elements[last].width = 3000;
    fs::write(&files.paths[0], build_static_frame_image(&elements, LIST_TEXT)).unwrap();
    shell.load_into_view(
        0,
        View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    buffers.draw(&mut shell);
    let pane = shell.calculate_view_rects()[0];
    let root_bar = shell.view(0).find_root_bar(HORIZONTAL);
    assert!(root_bar.is_some());
    move_pointer(&mut shell, &mut buffers, pane.min_x + 100, pane.max_y - 10);
    assert_eq!(shell.find_shell_hot_id(), 0);
    assert_eq!(shell.find_pointer_bar(0), root_bar);
    move_pointer(&mut shell, &mut buffers, pane.min_x + 100, pane.max_y - 1);
    assert_eq!(shell.find_shell_hot_id(), DIVIDER_Y);
    assert_eq!(shell.find_pointer_bar(DIVIDER_Y), None);
}

// Catches a selection past the bottom right of a list that scrolls only on x inside a page that scrolls only on y that moves
// only one of the two or moves the list on y.
#[test]
fn a_selection_past_the_bottom_right_of_a_wide_list_moves_the_list_on_x_and_the_page_on_y() {
    let files = GuestFiles::write("list_selection_x", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    let rect = shell.calculate_view_rects()[0];
    move_pointer(&mut shell, &mut buffers, list.x + 4, list.y + 10);
    press_left(&mut shell);
    move_pointer(&mut shell, &mut buffers, list.x + list.w + 30, rect.max_y + 30);
    let mut at = Instant::now();
    for _ in 0..3 {
        at += MAX_AUTOSCROLL_STEP;
        shell.advance_autoscroll(at);
        buffers.draw(&mut shell);
    }
    let [list_x, list_y] = read_list_offsets(&shell);
    assert!(list_x > 0 && list_y == 0);
    assert!(shell.view(0).read_root_scroll() > 0);
    release_left(&mut shell);
}

// Catches a list that scrolls only on y with rows wider than its box that a wheel on x, a middle press moved sideways or a
// selection past its right edge moves sideways.
#[test]
fn a_list_that_scrolls_only_on_y_stays_at_0_on_x_under_a_wheel_an_autoscroll_and_a_selection_on_x() {
    let files = GuestFiles::write("list_y_only", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    shell.scroll(MouseScrollDelta::LineDelta(-1.0, 0.0), Instant::now());
    assert_eq!(read_list_offsets(&shell), [0, 0]);
    let now = Instant::now();
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, now, 1280, 800));
    shell.input.pointer_x += 100;
    shell.advance_autoscroll(now);
    shell.advance_autoscroll(now + MAX_AUTOSCROLL_STEP);
    assert_eq!(read_list_offsets(&shell), [0, 0]);
    shell.end_autoscroll();
    move_pointer(&mut shell, &mut buffers, list.x + 4, list.y + 10);
    press_left(&mut shell);
    move_pointer(&mut shell, &mut buffers, list.x + list.w + 30, list.y + 150);
    let mut at = Instant::now();
    for _ in 0..3 {
        at += MAX_AUTOSCROLL_STEP;
        shell.advance_autoscroll(at);
        buffers.draw(&mut shell);
    }
    assert_eq!(read_list_offsets(&shell)[HORIZONTAL], 0);
    release_left(&mut shell);
}

// Catches a latch that holds a list that scrolls on both axes for one of its axes, and a latch on a list that scrolls only on
// x that lets a wheel on y move the page inside the gesture.
#[test]
fn a_latched_list_takes_both_axes_of_every_event_and_a_latched_carousel_holds_the_page() {
    let files = GuestFiles::write("list_latch_xy", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_wide_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    for (step, ms) in [0, 20, 40, 60].into_iter().enumerate() {
        let delta = if step % 2 == 0 { [0.0, -0.5] } else { [-0.5, 0.0] };
        shell.scroll(MouseScrollDelta::LineDelta(delta[0], delta[1]), at(ms));
    }
    let [list_x, list_y] = read_list_offsets(&shell);
    assert!(list_x > 0 && list_y > 0);
    assert_eq!(shell.view(0).read_root_scroll(), 0);

    let elements = build_wide_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(-1.0, 0.0), at(1000)));
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(1100)));
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(1200)));
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(1351)));
    assert!(shell.view(0).read_root_scroll() > 0);
}

// Catches a stray x packet of a vertical swipe that wakes the guest while the page holds the latch, a swipe that starts with
// the page at its end and lets its stray x packets through, and a wheel on x over a page with nothing to scroll on x that
// never reaches the guest.
#[test]
fn a_wheel_on_x_reaches_the_guest_only_out_of_the_latch_of_a_page_that_scrolls_on_y() {
    let files = GuestFiles::write("guest_wheel_x", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, 0);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -0.5), at(0)));
    assert!(shell.view(0).read_root_scroll() > 0);
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(-0.2, 0.0), at(10)));
    assert!(!shell.view(0).has_unsent_events());
    assert!(shell.scroll(MouseScrollDelta::LineDelta(-0.2, 0.0), at(200)));
    assert!(shell.view(0).has_unsent_events());

    let mut shell = open_list_page(&files, &elements, &mut buffers);
    shell.view_mut(0).scroll_root_to(i32::MAX);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), at(300)));
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(-0.2, 0.0), at(310)));
    assert!(!shell.view(0).has_unsent_events());
}

// Catches a first packet of a swipe under a pixel that latches a list at its end so the page never moves in that swipe, a
// list in the middle of its range that loses the swipe to a page that kept a fraction of a swipe before, and an event of no
// length that latches a target.
#[test]
fn a_swipe_goes_to_the_first_target_with_room_the_way_it_points() {
    let files = GuestFiles::write("list_swipe_room", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let pixels = |x: f64, y: f64| MouseScrollDelta::PixelDelta(PhysicalPosition::new(x, y));
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    for first in [pixels(0.0, -0.4), MouseScrollDelta::LineDelta(0.0, -0.01)] {
        let mut shell = open_list_page(&files, &elements, &mut buffers);
        let list = find_list_rect(&shell);
        move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
        scroll_list_to(&mut shell, &mut buffers, i32::MAX);
        let list_end = read_list_offset(&shell);
        shell.scroll(first, at(0));
        assert!(shell.scroll(pixels(0.0, -20.0), at(10)));
        assert!(shell.view(0).read_root_scroll() > 0);
        assert_eq!(read_list_offset(&shell), list_end);
    }

    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    scroll_list_to(&mut shell, &mut buffers, 100);
    move_pointer(&mut shell, &mut buffers, list.x + 700, list.y + 150);
    assert!(!shell.scroll(pixels(0.0, -0.7), at(1000)));
    let over_list = PhysicalPosition::new(f64::from(list.x + 100), f64::from(list.y + 150));
    shell.apply_pointer_move(over_list);
    assert!(!shell.scroll(pixels(0.0, -0.4), at(1200)));
    assert!(shell.scroll(pixels(0.0, -0.8), at(1210)));
    assert_eq!(read_list_offset(&shell), 101);
    assert_eq!(shell.view(0).read_root_scroll(), 0);

    let mut shell = open_list_page(&files, &elements, &mut buffers);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    assert!(!shell.scroll(pixels(0.0, 0.0), at(2000)));
    assert!(shell.wheel_latch.is_none());
}

// Catches a focused text area at its end that keeps no swipe on y when nothing else around it scrolls, so the stray x of that
// swipe reaches the guest.
#[test]
fn a_swipe_over_a_focused_text_area_at_its_end_keeps_its_stray_x_away_from_the_guest() {
    let files = GuestFiles::write("text_area_swipe", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_focused_text_area(&files, &mut buffers, 0, 0);
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(0.0, -0.4), at(0)));
    assert!(!shell.scroll(MouseScrollDelta::LineDelta(-0.2, 0.0), at(10)));
    assert!(!shell.view(0).has_unsent_events());
}

// Catches a diagonal swipe in pixels whose other axis leaves the list, a sideways swipe in pixels that moves nothing, and a
// swipe in pixels with Shift that moves the list down.
#[test]
fn a_swipe_in_pixels_moves_a_list_on_both_axes_sideways_and_sideways_with_shift() {
    let files = GuestFiles::write("list_pixel_swipe", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_wide_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 150);
    let pixels = |x: f64, y: f64| MouseScrollDelta::PixelDelta(PhysicalPosition::new(x, y));
    let start = Instant::now();
    let at = |ms: u64| start + Duration::from_millis(ms);
    assert!(shell.scroll(pixels(-20.0, -30.0), at(0)));
    assert_eq!(read_list_offsets(&shell), [20, 30]);
    assert!(shell.scroll(pixels(-16.0, 0.0), at(200)));
    assert_eq!(read_list_offsets(&shell), [36, 30]);
    shell.record_modifiers(ModifiersState::SHIFT);
    assert!(shell.scroll(pixels(0.0, -16.0), at(400)));
    shell.record_modifiers(ModifiersState::empty());
    assert_eq!(read_list_offsets(&shell), [52, 30]);
}

// Catches an autoscroll that goes on in the page a reload brings, and a drag of a thumb that goes on in the page a
// load brings.
#[test]
fn a_reload_or_a_load_ends_the_drag_in_the_page_it_replaces() {
    let files = GuestFiles::write("list_drag_reload", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 100);
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, Instant::now(), 1280, 800));
    assert!(matches!(shell.mode, Mode::Dragging(Drag::Autoscroll { .. })));
    shell.reload_view(0, 1280, 800);
    assert!(matches!(shell.mode, Mode::Idle));

    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let band_x = list.x + list.w - i32::from(SCROLLBAR_BAND_PX / 2);
    move_pointer(&mut shell, &mut buffers, band_x, list.y + 10);
    press_left(&mut shell);
    assert!(matches!(shell.mode, Mode::Dragging(Drag::Scrollbar { .. })));
    shell.load_into_view(0, Ok(View::from_page(HostPage::Home)), HistoryWrite::Push, 1280, 800);
    assert!(matches!(shell.mode, Mode::Idle));
}

// Catches a latch of the wheel on a View that a new tab opened inside its time takes over.
#[test]
fn a_new_tab_drops_the_latch_of_the_wheel() {
    let files = GuestFiles::write("list_latch_tab", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 100);
    assert!(shell.scroll(MouseScrollDelta::LineDelta(0.0, -1.0), Instant::now()));
    assert!(shell.wheel_latch.is_some());
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    assert!(shell.wheel_latch.is_none());
}

// Catches a middle press over a list that scrolls on both axes that moves it on one axis, a cursor that shows one axis, a
// middle press over a list that scrolls only on x whose cursor shows the vertical move it cannot make, and a list that
// scrolls on both axes with content that fits on x whose cursor shows a move on x.
#[test]
fn a_middle_press_moves_one_list_on_every_axis_with_room_and_its_cursor_points_that_way() {
    let files = GuestFiles::write("list_autoscroll_xy", 1);
    let mut buffers = FrameBuffers::new();
    let elements = build_wide_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    let list = find_list_rect(&shell);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 100);
    let now = Instant::now();
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, now, 1280, 800));
    assert_eq!(shell.pick_cursor_icon(false), CursorIcon::AllScroll);
    shell.input.pointer_x += 100;
    shell.input.pointer_y += 100;
    assert_eq!(shell.pick_cursor_icon(false), CursorIcon::SeResize);
    shell.advance_autoscroll(now);
    shell.advance_autoscroll(now + MAX_AUTOSCROLL_STEP);
    let [list_x, list_y] = read_list_offsets(&shell);
    assert!(list_x > 0 && list_y > 0);
    assert_eq!(shell.view(0).read_root_scroll(), 0);
    shell.end_autoscroll();

    let elements = build_wide_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X);
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 100);
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, now, 1280, 800));
    shell.input.pointer_y += 100;
    assert_eq!(shell.pick_cursor_icon(false), CursorIcon::EwResize);
    shell.end_autoscroll();

    let mut elements = build_list_page(LAYOUT_SCROLL_Y, LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y);
    for row in &mut elements[3..3 + LIST_ROWS] {
        row.width = 400;
    }
    let mut shell = open_list_page(&files, &elements, &mut buffers);
    move_pointer(&mut shell, &mut buffers, list.x + 100, list.y + 100);
    assert!(shell.apply_mouse_button(MouseButton::Middle, true, now, 1280, 800));
    assert_eq!(shell.pick_cursor_icon(false), CursorIcon::NsResize);
    shell.input.pointer_x += 100;
    shell.input.pointer_y += 100;
    assert_eq!(shell.pick_cursor_icon(false), CursorIcon::SResize);
    shell.advance_autoscroll(now);
    shell.advance_autoscroll(now + MAX_AUTOSCROLL_STEP);
    let [list_x, list_y] = read_list_offsets(&shell);
    assert!(list_x == 0 && list_y > 0);
}

// Catches a press outside a dropdown that leaves it open or that the button under it never gets, a press on its trigger
// that opens it again, an Esc that leaves it open or the focus off its trigger, and an arrow that leaves its items.
#[test]
fn a_dropdown_of_the_showcase_closes_on_a_press_outside_and_on_esc_and_its_trigger_toggles_it() {
    let files = GuestFiles::write("dropdown", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let size = [1280, 800];
    let is_open = |shell: &Shell| has_view_element(shell.view(0), SHOWCASE_ACTIONS_MENU);
    let open = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        click_view_element_at(shell, buffers, SHOWCASE_ACTIONS, size);
        buffers.draw(shell);
        assert!(is_open(shell));
    };
    open(&mut shell, &mut buffers);
    click_view_element_at(&mut shell, &mut buffers, SHOWCASE_PRIMARY, size);
    buffers.draw(&mut shell);
    assert!(!is_open(&shell));
    assert!(has_view_text(shell.view(0), "clicks: 1"));

    open(&mut shell, &mut buffers);
    click_view_element_at(&mut shell, &mut buffers, SHOWCASE_ACTIONS, size);
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert!(!is_open(&shell));

    open(&mut shell, &mut buffers);
    let item = |index| item_id(SHOWCASE_ACTION_ID_NAME, index);
    shell.view_mut(0).set_keyboard_focus(item(0));
    let arrow = shell.apply_focused_control_key(
        PhysicalKey::Code(KeyCode::ArrowDown),
        &Key::Named(ArrowDown),
        None,
        false,
        [1280, 800],
    );
    assert_eq!(arrow, Some(true));
    assert_eq!(shell.view(0).input.keyboard_focus, item(1));
    assert!(shell.dismiss_innermost_layer());
    buffers.draw(&mut shell);
    assert!(!is_open(&shell));
    assert_eq!(shell.view(0).input.keyboard_focus, SHOWCASE_ACTIONS);
}

// Catches a press on the backdrop that leaves a modal open, a press in its panel or on a scrollbar of the backdrop that
// closes it, an Esc that no longer does, and a right press on the backdrop that opens the context menu under it
#[test]
fn a_modal_of_the_showcase_closes_on_its_backdrop_and_on_esc_and_stays_under_its_panel_and_its_scrollbar() {
    const SIZE: [u32; 2] = [1280, 800];
    // The backdrop scrolls in a window this short
    const SHORT: [u32; 2] = [1280, 160];
    let files = GuestFiles::write("modal", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let is_open = |shell: &Shell| has_view_element(shell.view(0), SHOWCASE_MODAL_BACKDROP);
    let open = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        click_view_element_at(shell, buffers, SHOWCASE_OPEN_MODAL, SIZE);
        buffers.draw(shell);
        assert!(is_open(shell));
    };
    let press =
        |shell: &mut Shell, buffers: &mut FrameBuffers, button: MouseButton, [x, y]: [i32; 2], size: [u32; 2]| {
            shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
            buffers.draw_at(shell, size[0], size[1]);
            shell.apply_mouse_button(button, true, Instant::now(), size[0], size[1]);
            buffers.draw_at(shell, size[0], size[1]);
            shell.apply_mouse_button(button, false, Instant::now(), size[0], size[1]);
            buffers.draw_at(shell, size[0], size[1]);
            is_open(shell)
        };
    open(&mut shell, &mut buffers);
    let view = shell.view(0);
    let panel = (view.solver()).node_rect(find_view_element(view, child_id(SHOWCASE_MODAL_BACKDROP, 1)));
    let backdrop = [panel.x - 20, panel.y - 20];
    for button in [MouseButton::Left, MouseButton::Right] {
        assert!(press(
            &mut shell,
            &mut buffers,
            button,
            [panel.x + 3, panel.y + 3],
            SIZE
        ));
    }
    assert!(!press(&mut shell, &mut buffers, MouseButton::Left, backdrop, SIZE));
    bring_view_element_into_view(&mut shell, &mut buffers, SHOWCASE_CONTEXT_AREA, SIZE);
    open(&mut shell, &mut buffers);
    let view = shell.view(0);
    let area = (view.solver()).node_rect(find_view_element(view, SHOWCASE_CONTEXT_AREA));
    let y = area.y + area.h / 2;
    let x = (area.x..area.x + area.w)
        .find(|&x| view.solver().find_hot_id(x, y) == SHOWCASE_MODAL_BACKDROP)
        .expect("a part of the area lies beside the panel");
    let over_area = [x, y];
    assert!(!press(&mut shell, &mut buffers, MouseButton::Right, over_area, SIZE));
    assert!(!has_view_element(shell.view(0), SHOWCASE_CONTEXT_MENU));

    open(&mut shell, &mut buffers);
    buffers.draw_at(&mut shell, SHORT[0], SHORT[1]);
    let view_rect = shell.calculate_view_rects()[0];
    let y = (view_rect.min_y + view_rect.max_y) / 2;
    let x = (view_rect.max_x - 20..view_rect.max_x)
        .find(|&x| shell.view(0).find_scrollbar_at(x, y).is_some())
        .expect("the backdrop scrolls");
    for button in [MouseButton::Left, MouseButton::Right] {
        assert!(press(&mut shell, &mut buffers, button, [x, y], SHORT));
    }
    assert!(shell.dismiss_innermost_layer());
    buffers.draw_at(&mut shell, SHORT[0], SHORT[1]);
    assert!(!is_open(&shell));
}

// Catches a field in a modal that keeps the caret and its unsent edit once a press on the backdrop closes the modal
#[test]
fn a_press_on_the_backdrop_takes_the_caret_out_of_a_field_in_the_modal() {
    let files = GuestFiles::write("modal_field", 1);
    let layers = [
        UiElement {
            id: id("backdrop"),
            parent_index: 0,
            layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT
                | LAYER_ALIGN_INSIDE
                | LAYOUT_EXPAND_W
                | LAYOUT_EXPAND_H,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 6,
            width: 300,
            height: 100,
            role: ROLE_DIALOG,
            a11y_flags: A11Y_MODAL | A11Y_TAKES_POINTER,
            ..UiElement::default()
        },
        UiElement {
            id: STATIC_FIELD,
            parent_index: 7,
            layout_flags: TEXT_INPUT_LEAF,
            width: 200,
            height: 32,
            ..UiElement::default()
        },
    ];
    let mut shell = open_link_guest(&files, 0, &layers);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    for button in [MouseButton::Left, MouseButton::Right] {
        press_view_element(&mut shell, STATIC_FIELD);
        shell.apply_ime(&Ime::Commit("x".to_owned()));
        assert_eq!(read_field_edit_id(&shell), Some(STATIC_FIELD));
        shell.apply_pointer_move(PhysicalPosition::new(800.0, 600.0));
        shell.apply_mouse_button(button, true, Instant::now(), 1280, 800);
        assert_eq!(read_field_edit_id(&shell), None, "{button:?}");
        shell.apply_mouse_button(button, false, Instant::now(), 1280, 800);
        buffers.draw(&mut shell);
    }
}

// Catches a select that stays open after a pick, an outside press or a press on it, or shows the choice before the pick
#[test]
fn a_select_of_the_showcase_opens_picks_and_closes_through_one_call_of_the_guest() {
    let files = GuestFiles::write("select", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let size = [1280, 800];
    let is_open = |shell: &Shell| has_view_element(shell.view(0), select_list_id(SHOWCASE_VIEW_SELECT));
    let click = |shell: &mut Shell, buffers: &mut FrameBuffers, id: u64| {
        click_view_element_at(shell, buffers, id, size);
        buffers.draw(shell);
        is_open(shell)
    };
    let read_choice = |shell: &Shell| {
        let view = shell.view(0);
        let trigger = find_view_element(view, SHOWCASE_VIEW_SELECT);
        let solver = view.solver();
        let elements = solver.elements();
        let label = (trigger..elements.len())
            .find(|&index| (elements[index].text_color & 0xFF) != 0 && !solver.element_text(index).is_empty())
            .expect("the select shows its choice");
        solver.element_text(label).to_owned()
    };
    assert_eq!(read_choice(&shell), "Cards");
    assert!(click(&mut shell, &mut buffers, SHOWCASE_VIEW_SELECT));
    assert!(!click(&mut shell, &mut buffers, option_id(SHOWCASE_VIEW_SELECT, 1)));
    assert_eq!(read_choice(&shell), "List");
    assert!(click(&mut shell, &mut buffers, SHOWCASE_VIEW_SELECT));
    assert!(!click(&mut shell, &mut buffers, SHOWCASE_VIEW_SELECT));
    assert!(click(&mut shell, &mut buffers, SHOWCASE_VIEW_SELECT));
    assert!(!click(&mut shell, &mut buffers, SHOWCASE_PRIMARY));
    assert_eq!(read_choice(&shell), "List");
}

// Catches a pick in a dropdown that leaves the page with no focus or the trigger with no ring after a pick by the keys, and
// an Esc that moves a focus from outside the dropdown to its trigger.
#[test]
fn a_pick_in_a_dropdown_gives_the_focus_back_to_its_trigger_and_esc_keeps_a_focus_outside_it() {
    let files = GuestFiles::write("dropdown_focus", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let size = [1280, 800];
    let is_open = |shell: &Shell| has_view_element(shell.view(0), SHOWCASE_ACTIONS_MENU);
    click_view_element_at(&mut shell, &mut buffers, SHOWCASE_ACTIONS, size);
    buffers.draw(&mut shell);
    assert!(is_open(&shell));
    (shell.view_mut(0)).show_keyboard_focus(item_id(SHOWCASE_ACTION_ID_NAME, 1));
    assert!(shell.press_keyboard_focus(1280, 800));
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    assert!(!is_open(&shell));
    let input = &shell.view(0).input;
    assert_eq!([input.keyboard_focus, input.focus_ring_id], [SHOWCASE_ACTIONS; 2]);

    click_view_element_at(&mut shell, &mut buffers, SHOWCASE_ACTIONS, size);
    buffers.draw(&mut shell);
    assert!(is_open(&shell));
    shell.view_mut(0).set_keyboard_focus(SHOWCASE_PRIMARY);
    assert!(shell.dismiss_innermost_layer());
    buffers.draw(&mut shell);
    assert!(!is_open(&shell));
    assert_eq!(shell.view(0).input.keyboard_focus, SHOWCASE_PRIMARY);
}

// Catches an Enter that clicks an item of a dropdown a scroll took out of sight with its trigger.
#[test]
fn enter_presses_no_item_of_a_dropdown_that_a_scroll_hid() {
    let files = GuestFiles::write("hidden_dropdown", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element_at(&mut shell, &mut buffers, SHOWCASE_ACTIONS, [1280, 800]);
    buffers.draw(&mut shell);
    (shell.view_mut(0)).show_keyboard_focus(item_id(SHOWCASE_ACTION_ID_NAME, 0));
    let is_trigger_hidden = |shell: &Shell| {
        let view = shell.view(0);
        let trigger = find_view_element(view, SHOWCASE_ACTIONS);
        view.solver().node_clip(trigger).is_empty()
    };
    let bar = (shell.view(0).find_root_bar(VERTICAL)).expect("the page scrolls");
    for delta in [1_000_000, -2_000_000] {
        if !is_trigger_hidden(&shell) {
            shell.view_mut(0).scroll_by(bar, delta);
            buffers.draw(&mut shell);
        }
    }
    assert!(is_trigger_hidden(&shell));
    assert!(!shell.press_keyboard_focus(1280, 800));
    assert_eq!(shell.view(0).input.pending_click, None);
}

// Catches a right press on an item of an open dropdown that opens the context menu of the area under the dropdown.
#[test]
fn a_right_press_on_an_item_of_an_open_dropdown_opens_no_context_menu() {
    let files = GuestFiles::write("dropdown_right_press", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_view_element_at(&mut shell, &mut buffers, SHOWCASE_ACTIONS, [1280, 800]);
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let item = item_id(SHOWCASE_ACTION_ID_NAME, 0);
    let rect = view.solver().node_rect(find_view_element(view, item));
    move_pointer(&mut shell, &mut buffers, rect.x + 5, rect.y + rect.h / 2);
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert!(has_view_element(view, SHOWCASE_ACTIONS_MENU));
    assert!(!has_view_element(view, SHOWCASE_CONTEXT_MENU));
}

// Catches a right press that leaves its View inactive, so Esc and the keys of its context menu reach another View.
#[test]
fn a_right_press_makes_its_view_active() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(1);
    buffers.draw(&mut shell);
    let other = 1 - shell.tab().active_view;
    let rect = shell.calculate_view_rects()[other];
    let center = [rect.min_x + rect.max_x, rect.min_y + rect.max_y].map(|sum| sum / 2);
    move_pointer(&mut shell, &mut buffers, center[0], center[1]);
    assert!(shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800));
    assert_eq!(shell.tab().active_view, other);
}

// Catches a press that switches the tabs and lets the tooltip of the pressed tab show under the pointer that pressed it.
#[test]
fn a_press_that_switches_the_tabs_keeps_the_tooltip_of_the_pressed_tab_quiet() {
    let mut buffers = FrameBuffers::new();
    let mut shell = open_licenses_panes(0);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    shell.close_address_edit();
    buffers.draw(&mut shell);
    let first = find_shell_rect(&shell, item_id(TAB_ID_NAME, shell.tabs[0].serial)).unwrap();
    let [x, y] = [first.x + first.w / 2, first.y + first.h / 2];
    move_pointer(&mut shell, &mut buffers, x, y);
    shell.apply_mouse_button(MouseButton::Left, true, Instant::now(), 1280, 800);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(shell.active, 0);
    move_pointer(&mut shell, &mut buffers, x + 1, y);
    shell.advance_deadlines(Instant::now() + TOOLTIP_DELAY);
    buffers.draw(&mut shell);
    assert_eq!(shell.shell_tooltips.shown(), None);
}

// Catches a tooltip that runs the guest, shows before its delay or never, waits again for the next trigger while one shows,
// or stays after a press.
#[test]
fn a_tooltip_of_the_showcase_shows_after_its_delay_switches_at_once_and_hides_on_a_press_with_no_render() {
    let files = GuestFiles::write("tooltip", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let size = [1280, 800];
    let [x, y] = bring_view_element_into_view(&mut shell, &mut buffers, SHOWCASE_HELP, size);
    move_pointer(&mut shell, &mut buffers, x, y);
    assert_eq!(find_shown_view_tooltip(&shell), None);
    shell.devtools.timings.guest_instructions = 0;
    assert!(shell.advance_deadlines(Instant::now() + TOOLTIP_DELAY));
    buffers.draw(&mut shell);
    let help_tooltip = "Appears after a brief hover delay with zero guest renders";
    assert_eq!(find_shown_view_tooltip(&shell).as_deref(), Some(help_tooltip));
    let view = shell.view(0);
    let select = view.solver().node_rect(find_view_element(view, SHOWCASE_VIEW_SELECT));
    move_pointer(&mut shell, &mut buffers, select.x + 5, select.y + 5);
    assert_eq!(find_shown_view_tooltip(&shell).as_deref(), Some("List layout"));
    assert_eq!(shell.devtools.timings.guest_instructions, 0);
    let still = winit::event::MouseScrollDelta::LineDelta(0.0, 0.0);
    assert!(shell.scroll(still, Instant::now()));
    buffers.draw(&mut shell);
    assert_eq!(find_shown_view_tooltip(&shell), None);
    move_pointer(&mut shell, &mut buffers, x, y);
    assert!(shell.advance_deadlines(Instant::now() + TOOLTIP_DELAY));
    buffers.draw(&mut shell);
    assert_eq!(find_shown_view_tooltip(&shell).as_deref(), Some(help_tooltip));
    shell.apply_mouse_button(MouseButton::Left, true, Instant::now(), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(find_shown_view_tooltip(&shell), None);
}

// Catches a right press that hands the guest the hover of no solve after a new frame, and a context menu away from the
// pointer.
#[test]
fn a_right_press_on_the_showcase_opens_its_context_menu_at_the_pointer_with_the_hover_of_the_new_frame() {
    let files = GuestFiles::write("context_menu", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let [x, y] = bring_view_element_into_view(&mut shell, &mut buffers, SHOWCASE_ACTIONS, [1280, 800]);
    move_pointer(&mut shell, &mut buffers, x, y);
    let view_rect = shell.calculate_view_rects()[0];
    shell.render_view(0, view_rect, true);
    assert_eq!(shell.view(0).solver().count_solved_nodes(), 0);
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    shell.close_popover();
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).input.hover_ids[0], SHOWCASE_ACTIONS);
    shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
    let [x, y] = bring_view_element_into_view(&mut shell, &mut buffers, SHOWCASE_CONTEXT_AREA, [1280, 800]);
    move_pointer(&mut shell, &mut buffers, x, y);
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    let view = shell.view(0);
    let menu = view.solver().node_rect(find_view_element(view, SHOWCASE_CONTEXT_MENU));
    assert_eq!([menu.x, menu.y], [x, y]);
}

// Catches a shell frame that writes its tooltips while none shows, a button of the window bar whose tooltip names another
// key than its shortcut, and an in-place tooltip of a cut text that does not show or leaves out a part of the text.
#[test]
fn the_new_view_button_names_its_shortcut_and_a_cut_title_shows_its_whole_text_in_place() {
    let files = GuestFiles::write("cut_title", 1);
    let mut shell = open_workspace_guest(&files, "showcase");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let collect_tooltips = |shell: &Shell| -> Vec<String> {
        let solver = &shell.shell_solver;
        (0..solver.elements().len())
            .filter(|&index| solver.elements()[index].role == ROLE_TOOLTIP)
            .map(|index| solver.element_text(index).to_owned())
            .collect()
    };
    assert!(collect_tooltips(&shell).is_empty());
    let new_view = find_shell_rect(&shell, NEW_VIEW).unwrap();
    move_pointer(&mut shell, &mut buffers, new_view.x + 2, new_view.y + 2);
    assert!(shell.advance_deadlines(Instant::now() + TOOLTIP_DELAY));
    buffers.draw(&mut shell);
    let keys = find_shortcut_label(ShellAction::NewView).unwrap();
    assert!(collect_tooltips(&shell).contains(&format!("New view ({keys})")));
    move_pointer(&mut shell, &mut buffers, 1, 1);

    let title = "A title longer than its card";
    let find_title = |shell: &Shell| {
        let solver = shell.view(0).solver();
        (0..solver.elements().len())
            .find(|&index| solver.element_text(index) == title)
            .unwrap()
    };
    let rect = shell.view(0).solver().node_rect(find_title(&shell));
    let page = shell.view(0).solver().node_rect(0);
    let bar = shell.view(0).find_root_bar(VERTICAL).expect("the page scrolls");
    shell.view_mut(0).scroll_by(bar, page.y + page.h / 2 - rect.y);
    buffers.draw(&mut shell);
    let rect = shell.view(0).solver().node_rect(find_title(&shell));
    move_pointer(&mut shell, &mut buffers, rect.x + 5, rect.y + 5);
    assert!(shell.advance_deadlines(Instant::now() + TOOLTIP_DELAY));
    buffers.draw(&mut shell);
    let (tooltip, _) = find_cut_tooltip_panel(&shell, title).expect("the shell shows the whole title");
    assert_eq!(tooltip.y + 4, rect.y);
    let overhang = [tooltip.x + tooltip.w - 3, tooltip.y + tooltip.h / 2];
    assert!(overhang[0] > rect.x + rect.w);
    move_pointer(&mut shell, &mut buffers, overhang[0], overhang[1]);
    assert!(find_cut_tooltip_panel(&shell, title).is_some());
}

// Catches an in-place tooltip of a cut text that covers the window bar or the pane beside its own, where a click reaches a
// button the tooltip hides, and a tooltip that the pointer on the next pane keeps open
#[test]
fn a_cut_tooltip_stays_inside_its_pane_and_the_pointer_on_the_next_pane_closes_it() {
    let files = GuestFiles::write("cut_tooltip_pane", 2);
    let (mut shell, mut buffers) = open_cut_text_panes(&files, FIVE_LINE_TITLE, 250, [0, 500, 400]);
    let pane = shell.calculate_view_rects()[0];
    let text = shell.view(0).solver().node_rect(2);
    let point = [text.x + 10, text.y + 60];
    click_at(&mut shell, &mut buffers, point[0], point[1]);
    let (_, clip) = show_cut_tooltip(&mut shell, &mut buffers, point, FIVE_LINE_TITLE);
    assert!(
        clip.min_x >= pane.min_x && clip.min_y >= pane.min_y && clip.max_x <= pane.max_x && clip.max_y <= pane.max_y
    );
    let new_tab = find_shell_rect(&shell, NEW_TAB).unwrap();
    let on_new_tab = [new_tab.x + new_tab.w / 2, new_tab.y + new_tab.h / 2];
    let button = shell.view(1).solver().node_rect(2);
    let on_button = [button.x + 10, button.y + 10];
    assert!(!clip.contains(on_new_tab[0], on_new_tab[1]) && !clip.contains(on_button[0], on_button[1]));

    move_pointer(&mut shell, &mut buffers, clip.max_x - 20, clip.max_y - 20);
    assert!(find_cut_tooltip_panel(&shell, FIVE_LINE_TITLE).is_some());
    move_pointer(&mut shell, &mut buffers, on_button[0], on_button[1]);
    assert!(find_cut_tooltip_panel(&shell, FIVE_LINE_TITLE).is_none());
    press_left(&mut shell);
    assert_eq!(shell.view(1).input.pressed_id, CUT_TEXT_PANE_BUTTON);
    release_left(&mut shell);
    let tabs = shell.tabs.len();
    click_at(&mut shell, &mut buffers, on_new_tab[0], on_new_tab[1]);
    assert_eq!(shell.tabs.len(), tabs + 1);
}

// Catches a tooltip of a small cut text at the right edge of a pane that reaches into the next pane, a tooltip at the top
// of a View that reaches into the window bar, and a whole text wider than the pane that the pane cuts
#[test]
fn a_cut_text_at_the_edge_of_its_pane_shows_its_whole_tooltip_inside_the_pane() {
    let text = "A title that is much longer than its narrow box near the edge";
    for font_px in [16, 32] {
        let files = GuestFiles::write(&format!("cut_tooltip_edge_{font_px}"), 2);
        let (mut shell, mut buffers) = open_cut_text_panes(&files, text, font_px, [480, 120, 30]);
        let pane = shell.calculate_view_rects()[0];
        let whole_w = measure_text_width(&mut shell.fonts.metrics, text, font_px);
        assert!(whole_w > 120);
        let lines = if whole_w > i32::from(pane.width()) { 2 } else { 1 };
        let cut = shell.view(0).solver().node_rect(2);
        let (rect, clip) = show_cut_tooltip(&mut shell, &mut buffers, [cut.x + 5, cut.y + 20], text);
        assert!(
            rect.x >= pane.min_x && rect.y >= pane.min_y,
            "{font_px} px: {rect:?} in {pane:?}"
        );
        assert!(
            rect.x + rect.w <= pane.max_x && rect.y + rect.h <= pane.max_y,
            "{font_px} px: {rect:?} in {pane:?}"
        );
        assert_eq!(clip, ClipRect::from_viewport(rect.x, rect.y, rect.w, rect.h));
        assert!(
            rect.h >= lines * i32::from(font_px),
            "{font_px} px: {rect:?} holds {lines} lines"
        );
    }
}

// Catches an in-place tooltip of a cut text painted over the chrome, the revealed address bar of its View included
#[test]
fn the_revealed_address_bar_paints_over_a_cut_tooltip() {
    let text = "A title that is much longer than its narrow box near the edge";
    let files = GuestFiles::write("cut_tooltip_order", 2);
    let (mut shell, mut buffers) = open_cut_text_panes(&files, text, 16, [480, 120, 30]);
    let cut = shell.view(0).solver().node_rect(2);
    let (panel, _) = show_cut_tooltip(&mut shell, &mut buffers, [cut.x + 5, cut.y + 20], text);
    shell.revealed_view = Some(0);
    let frame = buffers.draw(&mut shell);
    assert!(find_cut_tooltip_panel(&shell, text).is_some());
    let bar = find_shell_rect(&shell, VIEW_BAR).unwrap();
    let find_box = |rect: NodeRect| {
        (buffers.primitives[..frame.primitive_count].iter())
            .position(|prim| {
                prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                    && prim.pos == [rect.x as f32, rect.y as f32]
                    && prim.size == [rect.w as f32, rect.h as f32]
            })
            .unwrap()
    };
    assert!(find_box(panel) < find_box(bar));
}

// Catches an in-place tooltip of a cut text that rasterizes its glyphs past the bake budget of the Views
#[test]
fn a_cut_tooltip_bakes_its_glyphs_under_the_budget_of_the_views() {
    let text = "A title that is much longer than its narrow box near the edge";
    let files = GuestFiles::write("cut_tooltip_budget", 2);
    let (mut shell, mut buffers) = open_cut_text_panes(&files, text, 16, [480, 120, 30]);
    let cut = shell.view(0).solver().node_rect(2);
    move_pointer(&mut shell, &mut buffers, 900, 600);
    assert!(!shell.fonts.glyphs.has_missing_glyphs());
    shell.set_view_bake_budget(Some(Duration::ZERO));
    show_cut_tooltip(&mut shell, &mut buffers, [cut.x + 5, cut.y + 20], text);
    assert!(shell.fonts.glyphs.has_missing_glyphs());
}

// Catches a View that draws every box of the frame of the red team, 71,000 blurred boxes of the size of the View stacked on
// one spot, a box or a focus ring drawn past the pixel budget, a line in the Console on every frame, and a budget that
// drops the chrome
#[test]
fn stacked_blurred_boxes_stop_at_the_pixel_budget_and_write_one_console_line() {
    let blurred = UiElement {
        parent_index: u32::MAX,
        layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
        bg_color: 0x1020_30FF,
        border_color: 0x4050_60FF,
        corner_radius: 16,
        border_width: 255,
        shadow_blur: 255,
        ..UiElement::default()
    };
    let button = UiElement {
        id: STACKED_BUTTON,
        role: ROLE_BUTTON,
        a11y_flags: A11Y_TAKES_POINTER,
        ..blurred
    };
    let stacked = UiElement {
        parent_index: 0,
        layout_flags: STACKED | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
        ..blurred
    };
    let files = GuestFiles::write("pixel_budget_boxes", 1);
    let mut shell = open_repeated_frame(&files, button, stacked, STACKED_ELEMENTS, "");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    read_pixel_charge(&shell, &buffers).assert_stops_at_the_budget(STACKED_ELEMENTS);
    shell.view_mut(0).show_keyboard_focus(STACKED_BUTTON);
    buffers.draw(&mut shell);
    read_pixel_charge(&shell, &buffers).assert_stops_at_the_budget(STACKED_ELEMENTS + 1);
    let drawn = &buffers.primitives[..shell.devtools.timings.primitives];
    assert!(
        !drawn
            .iter()
            .any(|primitive| primitive.border_color == shell.view(0).solver().theme().focus_ring)
    );
    let lines = shell.view(0).console().lines();
    let budget_lines = lines.iter().filter(|line| line.text == PIXEL_BUDGET_LINE);
    assert_eq!(budget_lines.map(|line| line.count).sum::<u32>(), 1);
}

// Catches glyphs left out of the pixel budget, across lines and inside one line. Glyphs of Inter at 1023 px stack on one
// spot, one in each of 2,000 texts, then 2,000 accents of zero advance after one letter in one text. A glyph charges the
// square of its font size, so both frames draw the glyphs that fit the budget at that charge
#[test]
fn stacked_glyphs_stop_at_the_pixel_budget() {
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
        ..UiElement::default()
    };
    // The text spans the View, since an accent of zero advance draws right of its letter and the box of a text holds only
    // its advances
    let text = UiElement {
        parent_index: 0,
        layout_flags: STACKED | LAYOUT_EXPAND_W,
        font_size: 1023,
        text_color: 0xFFFF_FFFF,
        ..UiElement::default()
    };
    let accents = format!("a{}", "\u{0301}".repeat(2_000));
    for (count, text_of_each) in [(2_001, "W"), (2, accents.as_str())] {
        let files = GuestFiles::write(&format!("pixel_budget_glyphs_{count}"), 1);
        let repeated = UiElement {
            text_len: text_of_each.len() as u32,
            ..text
        };
        let mut shell = open_repeated_frame(&files, root, repeated, count, text_of_each);
        let mut buffers = FrameBuffers::new();
        buffers.draw(&mut shell);
        let charge = read_pixel_charge(&shell, &buffers);
        let budget = MAX_DRAWN_VIEW_AREAS * charge.view_area;
        assert_eq!(charge.drawn as u64, budget.div_ceil(1023 * 1023));
        assert!(charge.charged <= budget + charge.largest);
        assert_eq!(charge.drawn + charge.dropped, 2_000 + usize::from(count == 2));
    }
}

// Catches the borders of scroll containers left out of the pixel budget, written at the close of each container
#[test]
fn stacked_scroll_containers_stop_at_the_pixel_budget() {
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
        ..UiElement::default()
    };
    let scroller = UiElement {
        id: 1,
        parent_index: 0,
        layout_flags: STACKED | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H | LAYOUT_SCROLL_Y,
        border_color: 0x4050_60FF,
        border_width: 4,
        ..UiElement::default()
    };
    let files = GuestFiles::write("pixel_budget_scrollers", 1);
    let mut shell = open_repeated_frame(&files, root, scroller, STACKED_ELEMENTS, "");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    read_pixel_charge(&shell, &buffers).assert_stops_at_the_budget(STACKED_ELEMENTS - 1);
}

// Catches a pixel budget too small for the guests of the workspace, each scrolled by half pages at three sizes. The first
// `SCROLLED_HALF_PAGES` hold every section of the showcase, and the dashboard repeats its rows of cards past them
#[test]
fn the_guests_of_the_workspace_draw_inside_the_pixel_budget() {
    for name in WORKSPACE_GUESTS {
        for [width, height, scale] in [[1280, 800, 1000], [1920, 1080, 1000], [1280, 720, 2000]] {
            let files = GuestFiles::write(&format!("pixel_budget_{name}_{width}_{scale}"), 1);
            let mut shell = open_workspace_guest(&files, name);
            shell.set_scale(scale);
            let mut buffers = FrameBuffers::new();
            for _ in 0..SCROLLED_HALF_PAGES {
                buffers.draw_at(&mut shell, width.into(), height.into());
                let view = shell.view(0);
                let offset = view.read_root_scroll();
                let lines = view.console().lines();
                assert!(
                    !lines.iter().any(|line| line.text == PIXEL_BUDGET_LINE),
                    "{name} at {width}x{height} and {scale} scrolled {offset}"
                );
                let Some(bar) = view.find_root_bar(VERTICAL) else {
                    break;
                };
                let max = view.input.scrolls.find_max(bar);
                if offset >= max {
                    break;
                }
                let page = i32::from(shell.calculate_view_rects()[0].height());
                shell.view_mut(0).scroll_root_to((offset + page / 2).min(max));
            }
        }
    }
}

struct GuestFiles {
    directory: PathBuf,
    paths: Vec<PathBuf>,
}

impl GuestFiles {
    fn write(test_name: &str, count: usize) -> Self {
        let directory = env::temp_dir().join(format!("nak-drop-{}-{test_name}", process::id()));
        fs::create_dir_all(&directory).unwrap();
        let paths = (0..count)
            .map(|index| {
                let path = directory.join(format!("{index}.nak"));
                fs::write(&path, counted_loop_image(1)).unwrap();
                path
            })
            .collect();
        Self { directory, paths }
    }

    fn address(&self, index: usize) -> &str {
        self.paths[index].to_str().unwrap()
    }
}

impl Drop for GuestFiles {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.directory);
    }
}

struct ScriptFonts {
    scripts: Vec<SystemFont>,
    other: SystemFont,
}

#[derive(Debug, PartialEq)]
struct DrawnGlyph {
    place: [f32; 2],
    size: [f32; 2],
    coverage: Vec<u8>,
}

#[rustfmt::skip]
struct PixelCharge {
    charged   : u64,
    largest   : u64,
    view_area : u64,
    drawn     : usize,
    dropped   : usize,
}

impl PixelCharge {
    fn assert_stops_at_the_budget(&self, primitives: usize) {
        let budget = MAX_DRAWN_VIEW_AREAS * self.view_area;
        assert!(
            self.charged >= budget && self.charged <= budget + self.largest,
            "{} of {budget}",
            self.charged
        );
        assert_eq!(self.drawn + self.dropped, primitives);
    }
}

// Catches glyphs left out of a full atlas with no redraw after the frame, which leaves the text missing until an
// unrelated input draws again
#[test]
fn a_frame_with_glyphs_left_out_of_the_atlas_asks_for_a_redraw() {
    let has_redraw_request = |page_bytes| {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.fonts = HostFonts::with_page_bytes(page_bytes);
        shell.render_opening_frame(1280, 800);
        FrameBuffers::new().draw(&mut shell);
        shell.has_redraw_request()
    };
    assert!(!has_redraw_request(GLYPH_PAGE_BYTES));
    assert!(has_redraw_request(SMALL_GLYPH_PAGE_BYTES));
}

// Catches an opening bake that solves another frame than the first draw, which leaves the first draw to rasterize its
// glyphs after the wait for the GPU
#[test]
fn the_glyphs_baked_before_the_window_opens_leave_the_first_draw_nothing_to_rasterize() {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    shell.bake_opening_glyphs(1280, 800);
    let baked = shell.fonts.glyphs.cursor();
    assert!(baked > 0);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert_eq!(shell.fonts.glyphs.cursor(), baked.next_multiple_of(64));
    assert!(
        buffers.glyph_pages[..baked as usize]
            .iter()
            .any(|&coverage| coverage != 0)
    );
}

// Catches Views that rasterize every new glyph of a frame, which lets a guest that asks for new glyphs in every frame hold
// the window, a budget that reaches the Shell, which leaves the chrome without its text, and glyphs past the budget that
// never arrive
#[test]
fn views_past_the_bake_budget_take_one_glyph_a_frame_and_the_shell_takes_all_of_its_own() {
    let draw_glyphs = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        let frame = buffers.draw(shell);
        let glyphs = filter_primitives(&buffers.primitives[..frame.primitive_count], PRIM_KIND_GLYPH_GRAY);
        let view_rect = shell.calculate_view_rects()[0];
        let (view, chrome): (Vec<&GpuPrimitive>, Vec<_>) = glyphs
            .into_iter()
            .partition(|glyph| view_rect.contains(glyph.pos[0] as i32, glyph.pos[1] as i32));
        let offsets: HashSet<u32> = (view.iter()).map(|glyph| glyph.kind_and_offset & 0x00FF_FFFF).collect();
        (offsets.len(), chrome.len())
    };
    let open_home = |budget| {
        let mut shell = Shell::new(View::from_page(HostPage::Home));
        shell.set_view_bake_budget(budget);
        shell.render_opening_frame(1280, 800);
        shell
    };
    let mut reference = open_home(None);
    let (view_glyphs, chrome_glyphs) = draw_glyphs(&mut reference, &mut FrameBuffers::new());
    assert!(!reference.fonts.glyphs.has_missing_glyphs());
    let baked = reference.fonts.glyphs.count_baked_glyphs();
    let mut shell = open_home(Some(Duration::ZERO));
    let mut buffers = FrameBuffers::new();
    let (first_view_glyphs, first_chrome_glyphs) = draw_glyphs(&mut shell, &mut buffers);
    assert!(
        first_view_glyphs <= 1,
        "the first frame drew {first_view_glyphs} glyphs of the View"
    );
    assert_eq!(first_chrome_glyphs, chrome_glyphs);
    let mut frames = 1;
    while shell.fonts.glyphs.has_missing_glyphs() {
        assert!(shell.has_redraw_request());
        assert!(frames < baked, "the glyphs of the View take more than {baked} frames");
        let (_, frame_chrome_glyphs) = draw_glyphs(&mut shell, &mut buffers);
        assert_eq!(frame_chrome_glyphs, chrome_glyphs);
        frames += 1;
    }
    assert_eq!(draw_glyphs(&mut shell, &mut buffers), (view_glyphs, chrome_glyphs));
}

// Catches an opening bake that asks the system for a font, which costs the first frame of a window with Greek or Latin text
// the time of the query
#[test]
fn the_opening_bake_of_about_home_and_of_the_dashboard_asks_the_system_nothing() {
    let files = GuestFiles::write("opening_fallback", 1);
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("dashboard"), &TEST_KEY).unwrap();
    fs::write(&files.paths[0], packed.image).unwrap();
    for view in [
        View::from_page(HostPage::Home),
        View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap(),
    ] {
        let queries = Rc::new(Cell::new(0));
        let counted = Rc::clone(&queries);
        let mut shell = Shell::new(view);
        shell.fonts = HostFonts::with_system(
            GLYPH_PAGE_BYTES,
            Box::new(move |_, _| {
                counted.set(counted.get() + 1);
                None
            }),
        );
        shell.render_opening_frame(1280, 800);
        shell.bake_opening_glyphs(1280, 800);
        assert!(shell.fonts.glyphs.cursor() > 0);
        assert_eq!(queries.get(), 0);
    }
}

// Catches a process kept at 64 fonts of the system, which left the scripts of every View `.notdef` after one guest
#[test]
fn a_guest_that_names_every_font_of_the_machine_leaves_another_view_its_cjk_hangul_thai_arabic_and_emoji() {
    let scripts = build_script_text(SCRIPT_CHARS);
    let draw_scripts = |test_name: &str, filler: &str| {
        let files = GuestFiles::write(test_name, 2);
        let root = UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            ..UiElement::default()
        };
        let text = UiElement {
            parent_index: 0,
            font_size: 16,
            text_color: 0xFFFF_FFFF,
            ..UiElement::default()
        };
        let faces = [
            FONT_MONO | FONT_BOLD | FONT_ITALIC,
            FONT_MONO | FONT_ITALIC,
            FONT_MONO | FONT_BOLD,
        ];
        let filler_texts = faces.map(|face| UiElement {
            font_size: face | 16,
            text_len: filler.len() as u32,
            ..text
        });
        let script_text = UiElement {
            text_len: scripts.len() as u32,
            ..text
        };
        let filler_frame = [&[root][..], &filler_texts].concat();
        fs::write(&files.paths[0], build_static_frame_image(&filler_frame, filler)).unwrap();
        fs::write(
            &files.paths[1],
            build_static_frame_image(&[root, script_text], &scripts),
        )
        .unwrap();
        let system = create_machine_system(SCRIPT_FIRSTS.len(), &Rc::default());
        let mut shell = open_two_guests_with_fonts(&files, HostFonts::with_system(GLYPH_PAGE_BYTES, system));
        let mut buffers = FrameBuffers::new();
        let frame = buffers.draw(&mut shell);
        let view_rect = shell.calculate_view_rects()[1];
        let glyphs = collect_glyphs_inside(&buffers, frame.primitive_count, view_rect);
        (shell.view(1).solver().node_rect(1), glyphs)
    };
    let filler: String = (0..FILLER_BLOCKS)
        .filter_map(|block| char::from_u32(FILLER_FIRST + (block << FONT_BLOCK_SHIFT)))
        .collect();
    let (text_rect, glyphs) = draw_scripts("machine_fonts_filled", &filler);
    let (fresh_rect, fresh_glyphs) = draw_scripts("machine_fonts_fresh", "");
    assert_eq!(text_rect, fresh_rect);
    assert_eq!(glyphs, fresh_glyphs);
    let notdef_width = measure_text_width(&mut HostFonts::with_empty_system().metrics, &scripts, 16);
    assert_ne!(text_rect.w, notdef_width);
}

// Catches queries past the budget of a frame, a chrome without a budget, and a View that keeps a solve of `.notdef` widths
#[test]
fn queries_past_the_budget_wait_for_later_frames_and_every_view_solves_again_until_it_draws_like_a_frame_without_one() {
    let files = [
        GuestFiles::write("query_budget_fresh", 2),
        GuestFiles::write("query_budget_lacking", 2),
        GuestFiles::write("query_budget_zero", 2),
    ];
    let queries = Rc::new(RefCell::new(Vec::new()));
    let mut fresh = open_script_panes(&files[0], SCRIPT_FIRSTS.len(), &queries);
    let mut fresh_buffers = FrameBuffers::new();
    let fresh_frame = fresh_buffers.draw(&mut fresh);
    let mut lacking = open_script_panes(&files[1], 1, &queries);
    FrameBuffers::new().draw(&mut lacking);
    let mut shell = open_script_panes(&files[2], SCRIPT_FIRSTS.len(), &queries);
    shell.set_view_bake_budget(Some(Duration::ZERO));
    queries.borrow_mut().clear();
    let mut buffers = FrameBuffers::new();
    let mut frame = buffers.draw(&mut shell);
    let first_text = shell.view(0).solver().node_rect(1);
    assert_eq!(first_text, lacking.view(0).solver().node_rect(1));
    let mut asked = Vec::new();
    loop {
        let styles: Vec<FaceStyle> = queries.borrow_mut().drain(..).collect();
        let views = styles.iter().filter(|style| style.is_italic).count();
        asked.push([views, styles.len() - views]);
        if !shell.has_redraw_request() {
            break;
        }
        assert!(asked.len() < QUERY_BUDGET_FRAMES, "the queries took {asked:?}");
        frame = buffers.draw(&mut shell);
    }
    assert_eq!(asked[0], [1, 1]);
    assert!(
        asked.iter().all(|&[views, chrome]| views <= 1 && chrome <= 1),
        "{asked:?}"
    );
    assert_eq!(
        asked.iter().map(|[views, _]| views).sum::<usize>(),
        2 * SCRIPT_FIRSTS.len()
    );
    for (index, text) in [(0, 1), (1, 2)] {
        let rect = shell.view(index).solver().node_rect(text);
        assert_eq!(rect, fresh.view(index).solver().node_rect(text), "View {index}");
    }
    assert_ne!(first_text, shell.view(0).solver().node_rect(1));
    let window = ClipRect::from_viewport(0, 0, 1280, 800);
    assert_eq!(
        collect_glyphs_inside(&buffers, frame.primitive_count, window),
        collect_glyphs_inside(&fresh_buffers, fresh_frame.primitive_count, window)
    );
}

// Catches an opening frame that asks the system with no budget, and an opening solve whose `.notdef` widths stay
#[test]
fn a_local_file_opens_under_the_query_budget_and_draws_its_fonts_on_later_frames() {
    let scripts: String = build_script_text(1).chars().take(2).collect();
    let queries = Rc::new(RefCell::new(Vec::new()));
    let open_scripts = |files: &GuestFiles, budget| {
        let root = UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
            ..UiElement::default()
        };
        let text = UiElement {
            parent_index: 0,
            font_size: 16,
            text_color: 0xFFFF_FFFF,
            text_len: scripts.len() as u32,
            ..UiElement::default()
        };
        fs::write(&files.paths[0], build_static_frame_image(&[root, text], &scripts)).unwrap();
        let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
        let system = create_machine_system(SCRIPT_FIRSTS.len(), &queries);
        shell.fonts = HostFonts::with_system(GLYPH_PAGE_BYTES, system);
        shell.set_view_bake_budget(budget);
        shell.render_opening_frame(1280, 800);
        shell.bake_opening_glyphs(1280, 800);
        shell
    };
    let files = [
        GuestFiles::write("opening_query_budget_fresh", 1),
        GuestFiles::write("opening_query_budget_zero", 1),
    ];
    let mut fresh = open_scripts(&files[0], None);
    let mut fresh_buffers = FrameBuffers::new();
    let fresh_frame = fresh_buffers.draw(&mut fresh);
    queries.borrow_mut().clear();
    let mut shell = open_scripts(&files[1], Some(Duration::ZERO));
    assert_eq!(queries.borrow().len(), 1);
    assert!(shell.has_redraw_request());
    let mut buffers = FrameBuffers::new();
    let mut frame = buffers.draw(&mut shell);
    let mut frames = 1;
    while shell.has_redraw_request() {
        assert!(frames < QUERY_BUDGET_FRAMES, "the opening took {frames} frames");
        frame = buffers.draw(&mut shell);
        frames += 1;
    }
    assert_eq!(shell.view(0).solver().node_rect(1), fresh.view(0).solver().node_rect(1));
    let window = ClipRect::from_viewport(0, 0, 1280, 800);
    assert_eq!(
        collect_glyphs_inside(&buffers, frame.primitive_count, window),
        collect_glyphs_inside(&fresh_buffers, fresh_frame.primitive_count, window)
    );
}

#[test]
#[ignore]
fn measure_shell_frame_with_eight_tabs_and_four_panes() {
    measure_shell_frame(
        "shell frame, 8 tabs and 4 panes, 1280x800",
        DEFAULT_SCALE_PERMILLE,
        [1280, 800],
    );
}

#[test]
#[ignore]
fn measure_shell_frame_with_eight_tabs_and_four_panes_at_1250() {
    measure_shell_frame("shell frame at 1250, 8 tabs and 4 panes, 1600x1000", 1250, [1600, 1000]);
}

#[test]
#[ignore]
fn measure_dashboard_wheel_frames_in_grid() {
    measure_dashboard_frames(false, false, false);
}

#[test]
#[ignore]
fn measure_dashboard_wheel_frames_in_virtual_grid() {
    measure_dashboard_frames(false, true, false);
}

#[test]
#[ignore]
fn measure_dashboard_wheel_frames_in_masonry() {
    measure_dashboard_frames(true, false, false);
}

#[test]
#[ignore]
fn measure_dashboard_wheel_frames_in_virtual_masonry() {
    measure_dashboard_frames(true, true, false);
}

#[test]
#[ignore]
fn measure_dashboard_live_frames_in_grid() {
    measure_dashboard_frames(false, false, true);
}

#[test]
#[ignore]
fn measure_dashboard_live_frames_in_virtual_grid() {
    measure_dashboard_frames(false, true, true);
}

#[test]
#[ignore]
fn measure_dashboard_live_frames_in_masonry() {
    measure_dashboard_frames(true, false, true);
}

#[test]
#[ignore]
fn measure_dashboard_live_frames_in_virtual_masonry() {
    measure_dashboard_frames(true, true, true);
}

// Catches a catalog without apps that leaves its host unpinned on a first visit, or that raises a floor
#[test]
fn a_catalog_of_0_apps_pins_its_host_on_a_first_visit_without_a_floor() {
    let dir = TempDir::create("shell-empty-catalog");
    let (mut shell, _) = open_idle_shell(Some(&dir));
    let view = open_catalog_view(CATALOG_ROOT, Vec::new(), &mut shell.pins);
    let key = *view.publisher_key().unwrap();
    assert_eq!(key.status, KeyStatus::FirstVisit);
    let (mut shell, _) = open_catalog_shell(shell, view);
    let remote = RemoteAddress::parse(CATALOG_ROOT).unwrap();
    shell.pins.wait_for_writes();
    let mut reread = open_store(&dir);
    let pin = reread.validate_load(&remote).unwrap();
    assert_eq!(pin.and_then(|pin| pin.host).map(|pin| pin.genesis), Some(key.genesis));
    assert_eq!(reread.find_same_key(&key.genesis, Some(&remote), None), None);
    assert_eq!(count_catalog_links(shell.view(0)), 0);
}

// Catches a catalog whose bar, tab or popover reads the key of a guest it does not have, or whose popover leaves out the
// apps of its key
#[test]
fn a_catalog_shows_the_key_of_its_connection_and_its_popover_counts_every_app_of_the_key() {
    let (mut shell, _) = open_idle_shell(None);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let hosts = ["nak://other.example/chat", "nak://other.example/notes"];
    for (app_id, host) in (0u8..).zip(hosts) {
        let image = build_listed_image(&TEST_KEY, app_id, "App", "");
        let remote = RemoteAddress::parse(host).unwrap();
        shell.pins.record_load(&remote, &image).unwrap();
    }
    let view = open_catalog_view(CATALOG_ROOT, build_catalog_apps(3), &mut shell.pins);
    let (mut shell, mut buffers) = open_catalog_shell(shell, view);
    let colors = pick_key_colors(&publisher);
    assert_eq!(collect_tab_dots(&shell, 0), colors);
    assert_eq!(collect_shell_dots(&shell, item_id(KEY_ID_NAME, 0)), colors);
    press_key_dots(&mut shell, &mut buffers, 0);
    let Some(ShellPopover::Key { same_key, .. }) = &shell.open_popover else {
        panic!("the dots of a catalog open the key popover");
    };
    assert_eq!(same_key.as_ref().map(|same| same.other_apps), Some(2));
}

// Catches a row that opens another address than its app with the link key, or whose address preview shows another
#[test]
fn a_press_and_release_on_a_row_loads_its_app_with_the_link_key_and_its_preview_shows_that_address() {
    let (shell, answered) = open_answered_shell();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let hex = nak_pack::format_pubkey_hex(&publisher);
    let mut pins = build_memory_pins();
    let root = format!("{CATALOG_ROOT}?nak-key={hex}");
    let view = open_catalog_view(&root, build_catalog_apps(3), &mut pins);
    let (mut shell, mut buffers) = open_catalog_shell(shell, view);
    let row = id("app00001");
    move_to_view_element(&mut shell, &mut buffers, row);
    let expected = format!("nak://example.org/app00001?nak-key={hex}");
    let preview = (shell.shown_address_preview.as_ref()).map(|preview| preview.text.as_str());
    assert!(
        preview.is_some_and(|text| text.starts_with("nak://example.org/app00001?")),
        "{preview:?}"
    );
    press_left(&mut shell);
    release_left(&mut shell);
    assert!(answered.answer(&mut shell, Ok("app00001")));
    assert_eq!(shell.view(0).format_address(), expected);
}

// Catches a field of a page of the Host that Tab misses, that keeps its placeholder with the focus, whose clipboard and undo
// keys miss the page, that loses its text on Tab, whose Enter or blur reaches a guest frame
#[test]
fn the_filter_of_a_catalog_takes_the_keys_of_a_field_and_filters_its_rows() {
    let (mut shell, _) = open_idle_shell(None);
    let view = open_catalog_view(CATALOG_ROOT, build_catalog_apps(50), &mut shell.pins);
    let (mut shell, mut buffers) = open_catalog_shell(shell, view);
    assert!(shows_placeholder(shell.view(0), CATALOG_FILTER));
    shell.move_keyboard_focus(false);
    assert_eq!(read_field_edit_id(&shell), Some(CATALOG_FILTER));
    assert!(!shows_placeholder(shell.view(0), CATALOG_FILTER));
    shell.apply_ime(&Ime::Commit("app0001".to_owned()));
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, CATALOG_FILTER), "app0001");
    assert_eq!(count_catalog_links(shell.view(0)), 10);

    shell.select_all_text();
    assert_eq!(shell.collect_text_to_copy().as_deref(), Some("app0001"));
    assert!(shell.edit_focused_text(|edit| {
        edit.delete_selection();
        true
    }));
    assert_eq!(read_view_text(&shell, CATALOG_FILTER), "");
    assert!(shell.edit_focused_text(|edit| {
        edit.paste("app0004");
        true
    }));
    assert_eq!(read_view_text(&shell, CATALOG_FILTER), "app0004");
    assert!(shell.edit_focused_text(TextEdit::undo));
    assert_eq!(read_view_text(&shell, CATALOG_FILTER), "");
    assert!(!shows_placeholder(shell.view(0), CATALOG_FILTER));

    shell.apply_ime(&Ime::Commit("app0002".to_owned()));
    assert!(shell.apply_field_key(&Key::Named(NamedKey::Enter), false));
    let field = shell.view(0).input.field_edit.as_ref().unwrap();
    assert_eq!(field.pending_flags, 0, "Enter in the filter does not submit");
    shell.move_keyboard_focus(false);
    let view = shell.view(0);
    assert!(view.input.field_edit.is_none() && view.input.departed_edits.is_empty());
    assert_eq!(read_view_text(&shell, CATALOG_FILTER), "app0002");
    assert!(!shows_placeholder(shell.view(0), CATALOG_FILTER));
    shell.focus_field(0, 0);
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, CATALOG_FILTER), "app0002");
}

// Catches a scroll to the end of a long catalog whose rows arrive a frame late, which shows the spacer of the list
#[test]
fn end_in_a_long_catalog_draws_its_last_rows_in_the_frame_of_the_key() {
    let (mut shell, _) = open_idle_shell(None);
    let view = open_catalog_view(CATALOG_ROOT, build_catalog_apps(20_000), &mut shell.pins);
    let (mut shell, mut buffers) = open_catalog_shell(shell, view);
    shell.settings.values.scroll.is_smooth = false;
    assert!(shell.apply_scroll_key(&Key::Named(End), Instant::now()));
    buffers.draw(&mut shell);
    let view = shell.view(0);
    assert_eq!(view.solver().count_solved_nodes(), view.element_count());
    let last = find_view_element(view, id("app19999"));
    let rect = view.solver().node_rect(last);
    let view_rect = shell.calculate_view_rects()[0];
    assert!(rect.y >= view_rect.min_y && rect.y + rect.h <= view_rect.max_y);
}

// Catches a page drawn without a window that leaves out the row its fragment names, past the rows of the first build
#[test]
fn a_catalog_drawn_without_a_window_draws_the_row_of_its_fragment() {
    let address = format!("{CATALOG_ROOT}#app00900");
    let mut view = open_catalog_view(&address, build_catalog_apps(1000), &mut build_memory_pins());
    let mut buffers = FrameBuffers::new();
    let mut fonts = HostFonts::new();
    let page = ClipRect::from_viewport(0, 0, 1280, 800);
    let solved = solve_and_decode_pictures(
        &mut view,
        page,
        &mut fonts,
        &mut buffers.images,
        &mut buffers.staging,
        &mut buffers.primitives,
    );
    assert!(solved.emitted_primitives > 0);
    let row = find_view_element(&view, id("app00900"));
    assert_eq!(view.solver().node_rect(row).y, page.min_y);
}

// Catches a field of the search app whose draft is lost on a press, a key or a switch, a toggle that keeps the focus in the
// field, and a refused address that is saved or that leaves the field without its reason
#[test]
fn the_search_app_field_saves_its_text_when_it_loses_the_focus_and_keeps_a_refused_one() {
    let dir = TempDir::create("shell-search-url-press");
    let (mut shell, mut buffers) = open_settings_shell(&dir);
    type_search_url(&mut shell, &mut buffers, SEARCH_ENGINE);
    buffers.draw(&mut shell);
    let scroll_by_page = find_settings_button(shell.view(0), &shell.settings, SettingsAction::ScrollByPage);
    press_view_element(&mut shell, scroll_by_page.unwrap());
    assert!(shell.view(0).input.field_edit.is_none());
    let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
    assert!(written.contains("scrollbar_track=page"), "{written}");
    assert!(
        written.contains(&format!("{SEARCH_URL_KEY}={SEARCH_ENGINE}")),
        "{written}"
    );

    type Leave = fn(&mut Shell, &mut FrameBuffers);
    let leaves: [(&str, Leave); 5] = [
        ("Enter", |shell, _| {
            shell.apply_field_key(&Key::Named(NamedKey::Enter), false);
        }),
        ("Tab", |shell, _| {
            shell.move_keyboard_focus(false);
        }),
        ("a switch of pane", |shell, buffers| {
            shell.apply_shell_action(NEW_VIEW, 1280, 800);
            buffers.draw(shell);
        }),
        ("a switch of tab", |shell, buffers| {
            shell.apply_shell_action(NEW_TAB, 1280, 800);
            buffers.draw(shell);
        }),
        ("Ctrl+L", |shell, _| shell.focus_address()),
    ];
    for (name, leave) in leaves {
        let dir = TempDir::create("shell-search-url-leave");
        let (mut shell, mut buffers) = open_settings_shell(&dir);
        type_search_url(&mut shell, &mut buffers, SEARCH_ENGINE);
        leave(&mut shell, &mut buffers);
        assert!(shell.settings.search_draft.is_none(), "{name}");
        let saved = shell.settings.values.search_url.as_ref().map(ToString::to_string);
        assert_eq!(saved.as_deref(), Some(SEARCH_ENGINE), "{name}");
    }

    let dir = TempDir::create("shell-search-url-refused");
    let (mut shell, mut buffers) = open_settings_shell(&dir);
    type_search_url(&mut shell, &mut buffers, "https://find.example/s");
    shell.move_keyboard_focus(false);
    buffers.draw(&mut shell);
    let refusal = shell
        .settings
        .search_draft
        .as_ref()
        .and_then(|draft| draft.refusal.clone());
    let refusal = refusal.expect("an address of the web is refused");
    assert!(has_view_text(shell.view(0), &refusal));
    assert_eq!(read_view_text(&shell, SEARCH_URL_FIELD), "https://find.example/s");
    assert!(!dir.path.join("settings.cfg").exists());
}

// Catches a draft lost when the window or its last tab closes with the focus in the field, a search that misses the engine
// typed beside it, a refused draft that outlives its page, and a reset that leaves the draft in the field
#[test]
fn a_draft_of_the_search_app_survives_a_close_and_a_search_and_goes_with_its_page_or_a_reset() {
    let closes: [fn(&mut Shell, &mut FrameBuffers); 2] = [
        |shell, _| shell.commit_search_draft(),
        |shell, buffers| {
            shell.close_tab_at(0);
            buffers.draw(shell);
            assert!(shell.exit_requested);
        },
    ];
    for close in closes {
        let dir = TempDir::create("shell-search-url-close");
        let (mut shell, mut buffers) = open_settings_shell(&dir);
        type_search_url(&mut shell, &mut buffers, SEARCH_ENGINE);
        close(&mut shell, &mut buffers);
        let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
        assert_eq!(written, format!("{SEARCH_URL_KEY}={SEARCH_ENGINE}\n"));
    }

    let dir = TempDir::create("shell-search-url-search");
    let (mut shell, mut buffers) = open_settings_shell(&dir);
    type_search_url(&mut shell, &mut buffers, SEARCH_ENGINE);
    shell.open_search(0, "cats", 1280, 800);
    assert!(shell.tab().open_error.is_none());
    assert!(shell.view(0).has_pending_load());

    let dir = TempDir::create("shell-search-url-gone");
    let (mut shell, mut buffers) = open_settings_shell(&dir);
    type_search_url(&mut shell, &mut buffers, "chat");
    shell.move_keyboard_focus(false);
    assert!(shell.settings.search_draft.is_some());
    open_through_bar(&mut shell, "about:home");
    buffers.draw(&mut shell);
    assert!(shell.settings.search_draft.is_none());
    open_through_bar(&mut shell, "about:settings");
    buffers.draw(&mut shell);
    assert_eq!(read_view_text(&shell, SEARCH_URL_FIELD), "");

    let dir = TempDir::create("shell-search-url-reset");
    fs::write(dir.path.join("settings.cfg"), "").unwrap();
    let (mut shell, mut buffers) = open_settings_shell(&dir);
    type_search_url(&mut shell, &mut buffers, SEARCH_ENGINE);
    let reset = find_settings_button(shell.view(0), &shell.settings, SettingsAction::ResetToDefaults);
    click_view_element(&mut shell, &mut buffers, reset.unwrap());
    assert!(shell.settings.search_draft.is_none());
    assert!(shell.settings.values.search_url.is_none());
    assert_eq!(read_view_text(&shell, SEARCH_URL_FIELD), "");
}

// Catches a search from the bar that reads the saved engine while a valid draft waits in the field of another tab
#[test]
fn a_search_from_the_bar_in_the_frame_of_a_draft_uses_the_engine_of_the_draft() {
    let dir = TempDir::create("shell-search-url-bar");
    let (mut shell, mut buffers) = open_settings_shell(&dir);
    type_search_url(&mut shell, &mut buffers, SEARCH_ENGINE);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    assert!(shell.settings.search_draft.is_some());
    type_into_bar(&mut shell, "cats");
    shell.open_address(1280, 800);
    assert!(shell.tab().open_error.is_none());
    assert!(shell.active_view().has_pending_load());
}

// Catches a Network panel that reads a catalog as a page of the Host, or that shows the key of its address
#[test]
fn the_network_panel_of_a_catalog_shows_its_address_without_the_key_and_the_status_of_its_key() {
    let (mut shell, _) = open_idle_shell(None);
    let hex = nak_pack::format_pubkey_hex(&nak_pack::derive_pubkey(&TEST_KEY));
    let root = format!("{CATALOG_ROOT}?nak-key={hex}");
    let view = open_catalog_view(&root, build_catalog_apps(3), &mut shell.pins);
    let status = view.publisher_key().unwrap().format_status().unwrap();
    let (mut shell, mut buffers) = open_catalog_shell(shell, view);
    shell.apply_shell_action(DEVTOOLS, 1280, 800);
    shell.apply_shell_action(DevToolsTab::Network.id(), 1280, 800);
    buffers.draw(&mut shell);
    let solver = &shell.shell_solver;
    let texts: Vec<&str> = (0..solver.elements().len())
        .map(|index| solver.element_text(index))
        .filter(|text| !text.is_empty())
        .collect();
    let network = texts.iter().position(|&text| text == "Network").unwrap();
    let rows = &texts[network..];
    let address = rows.iter().position(|&text| text == "address");
    let without_key = RemoteAddress::parse(&root).unwrap().format_without_key();
    assert_eq!(address.map(|at| rows[at + 1]), Some(&*without_key), "{rows:?}");
    assert!(!rows.iter().any(|text| text.contains(&hex)), "{rows:?}");
    let key = rows.iter().position(|&text| text == "key");
    assert_eq!(key.map(|at| rows[at + 1]), Some(&*status), "{rows:?}");
}

// Catches a draft settled after the Views solved, which leaves a page of the Host unsolved until the next event
#[test]
fn a_draft_settled_in_a_frame_leaves_the_pages_of_the_host_solved_in_that_frame() {
    let dir = TempDir::create("shell-search-url-settle");
    let (mut shell, mut buffers) = open_settings_shell(&dir);
    type_search_url(&mut shell, &mut buffers, SEARCH_ENGINE);
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    buffers.draw(&mut shell);
    assert!(shell.settings.search_draft.is_none());
    let view = shell.active_view();
    assert_eq!(view.solver().count_solved_nodes(), view.element_count());
}

// Catches a change of a setting that builds an open catalog again, which does not read a setting and loses its solve
#[test]
fn a_change_of_a_setting_leaves_an_open_catalog_solved() {
    let (mut shell, _) = open_idle_shell(None);
    let view = open_catalog_view(CATALOG_ROOT, build_catalog_apps(3), &mut shell.pins);
    let (mut shell, _) = open_catalog_shell(shell, view);
    let solved = shell.view(0).solver().count_solved_nodes();
    assert!(solved > 0);
    shell.rebuild_from_settings();
    assert_eq!(shell.view(0).solver().count_solved_nodes(), solved);
}

#[rustfmt::skip]
struct FrameBuffers {
    primitives   : Vec<GpuPrimitive>,
    glyph_pages  : Vec<u8>,
    images       : ImageTable,
    staging      : Vec<u8>,
    image_extent : Option<[u32; 2]>,
    frame        : u64,
    started      : Instant,
}

impl FrameBuffers {
    fn new() -> Self {
        let ring_primitives = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
        Self {
            primitives: vec![GpuPrimitive::default(); ring_primitives],
            glyph_pages: vec![0u8; GLYPH_PAGE_PAIR_BYTES],
            images: build_image_table(),
            staging: vec![0u8; STAGING_BYTES],
            image_extent: None,
            frame: 0,
            started: Instant::now(),
        }
    }

    fn draw(&mut self, shell: &mut Shell) -> ShellFrame {
        self.draw_at(shell, 1280, 800)
    }

    fn draw_at(&mut self, shell: &mut Shell, viewport_width: u32, viewport_height: u32) -> ShellFrame {
        self.frame += 1;
        if let Some(slot_bytes) = self.images.calculate_staging_growth(self.staging.len()) {
            self.staging = vec![0u8; slot_bytes];
        }
        self.images.start_frame(self.frame);
        let mut slot = FrameSlot {
            primitives: &mut self.primitives,
            glyph_pages: &mut self.glyph_pages,
            images: &mut self.images,
            staging: &mut self.staging,
            viewport_width,
            viewport_height,
            image_extent: self.image_extent.unwrap_or([viewport_width, viewport_height]),
            frame: self.frame,
        };
        let frame = shell.render_frame(&mut slot);
        self.images.finish_frame(self.started);
        frame
    }

    fn draw_past_deadline(&mut self, shell: &mut Shell) -> ShellFrame {
        shell.workers.force_next_deadline();
        self.draw(shell)
    }

    fn draw_and_detect_render(&mut self, shell: &mut Shell) -> bool {
        shell.devtools.timings.guest_instructions = 0;
        self.draw(shell);
        shell.devtools.timings.guest_instructions > 0
    }
}

#[derive(Debug, Default, PartialEq)]
struct ShownInput {
    input_flags: u32,
    scancodes: [u64; 2],
    buttons: u8,
}

impl ShownInput {
    fn new_captured(scancodes: &[u8], buttons: u8) -> Self {
        let [low, high, ..] = scancode_bits(scancodes);
        Self {
            input_flags: FRAME_INPUT_HAS_CAPTURE,
            scancodes: [low, high],
            buttons,
        }
    }
}

struct HeldLoads {
    fetched: Receiver<NetEvent>,
    handed: Sender<NetEvent>,
}

impl HeldLoads {
    fn take_from(shell: &mut Shell) -> Self {
        let (handed, held) = mpsc::channel();
        let fetched = mem::replace(&mut shell.loads, held);
        Self { fetched, handed }
    }

    fn apply_next_load(&self, shell: &mut Shell) -> bool {
        let result = self.fetched.recv_timeout(LOAD_WAIT).unwrap();
        let is_table = matches!(result.kind, NetEventKind::Symbols(_));
        self.handed.send(result).unwrap();
        assert_ne!(shell.apply_loads(1280, 800), AppliedLoads::Unchanged);
        is_table
    }
}

fn open_guest_beside_home(files: &GuestFiles) -> Shell {
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell
}

fn open_two_guests(files: &GuestFiles) -> Shell {
    open_two_guests_with_fonts(files, HostFonts::with_empty_system())
}

fn open_two_guests_with_fonts(files: &GuestFiles, fonts: HostFonts) -> Shell {
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.fonts = fonts;
    shell.render_opening_frame(1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.load_into_view(
        1,
        View::open_file(&files.paths[1], ROOT_ROUTE, &build_idle_client()),
        HistoryWrite::Push,
        1280,
        800,
    );
    shell
}

fn open_script_panes(files: &GuestFiles, answered_scripts: usize, queries: &Rc<RefCell<Vec<FaceStyle>>>) -> Shell {
    let scripts = build_script_text(1);
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y | LAYOUT_EXPAND_W | LAYOUT_EXPAND_H,
        ..UiElement::default()
    };
    let text = UiElement {
        parent_index: 0,
        font_size: FONT_ITALIC | 16,
        text_color: 0xFFFF_FFFF,
        text_len: scripts.len() as u32,
        ..UiElement::default()
    };
    let spacer = UiElement {
        parent_index: 0,
        height: SCRIPT_SPACER_HEIGHT,
        ..UiElement::default()
    };
    let below = UiElement {
        font_size: FONT_BOLD | FONT_ITALIC | 16,
        ..text
    };
    fs::write(&files.paths[0], build_static_frame_image(&[root, text], &scripts)).unwrap();
    fs::write(
        &files.paths[1],
        build_static_frame_image(&[root, spacer, below], &scripts),
    )
    .unwrap();
    let system = create_machine_system(answered_scripts, queries);
    open_two_guests_with_fonts(files, HostFonts::with_system(GLYPH_PAGE_BYTES, system))
}

fn create_machine_system(answered_scripts: usize, queries: &Rc<RefCell<Vec<FaceStyle>>>) -> SystemQuery {
    let fonts = SCRIPT_FONTS.get_or_init(|| ScriptFonts {
        scripts: (SCRIPT_FIRSTS.iter())
            .map(|&first| SystemFont::map_to_inter_capitals(&(first..first + SCRIPT_CHARS).collect::<Vec<_>>()))
            .collect(),
        other: SystemFont::map_to_inter_capitals(&[]),
    });
    let queries = Rc::clone(queries);
    let other_count = MACHINE_FONT_COUNT - SCRIPT_FIRSTS.len() as u32;
    Box::new(move |codepoint, style| {
        queries.borrow_mut().push(style);
        let script = (SCRIPT_FIRSTS.iter()).position(|&first| (first..first + SCRIPT_CHARS).contains(&codepoint));
        match script {
            Some(script) if script < answered_scripts => Some(fonts.scripts[script]),
            Some(_) => None,
            None => {
                let other = (codepoint >> FONT_BLOCK_SHIFT) % other_count;
                Some(SystemFont {
                    skew: (other + 1) as f32 / 1000.0,
                    ..fonts.other
                })
            }
        }
    })
}

fn build_script_text(chars_per_script: u32) -> String {
    (SCRIPT_FIRSTS.iter())
        .flat_map(|&first| (first..first + chars_per_script).filter_map(char::from_u32))
        .collect()
}

fn collect_glyphs_inside(buffers: &FrameBuffers, primitive_count: usize, rect: ClipRect) -> Vec<DrawnGlyph> {
    let glyphs = filter_primitives(&buffers.primitives[..primitive_count], PRIM_KIND_GLYPH_GRAY);
    (glyphs.into_iter())
        .filter(|glyph| rect.contains(glyph.pos[0] as i32, glyph.pos[1] as i32))
        .map(|glyph| {
            let start = (glyph.kind_and_offset & GLYPH_OFFSET_MASK) as usize;
            let len = (glyph.size[0] * glyph.size[1]) as usize;
            DrawnGlyph {
                place: [glyph.pos[0] - rect.min_x as f32, glyph.pos[1] - rect.min_y as f32],
                size: glyph.size,
                coverage: buffers.glyph_pages[start..start + len].to_vec(),
            }
        })
        .collect()
}

fn open_cut_text_panes(
    files: &GuestFiles,
    text: &str,
    font_px: u16,
    [box_x, box_w, box_h]: [u16; 3],
) -> (Shell, FrameBuffers) {
    let left_elements = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_ROW,
            width: 640,
            height: 700,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            width: box_x,
            height: box_h,
            ..UiElement::default()
        },
        UiElement {
            id: 1,
            parent_index: 0,
            width: box_w,
            height: box_h,
            font_size: font_px | FONT_ELLIPSIS,
            text_color: u32::MAX,
            a11y_flags: A11Y_TOOLTIP_WHEN_CUT,
            text_len: text.len() as u32,
            ..UiElement::default()
        },
    ];
    let right_elements = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            width: 600,
            height: 700,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            height: 40,
            ..UiElement::default()
        },
        UiElement {
            id: CUT_TEXT_PANE_BUTTON,
            parent_index: 0,
            width: 300,
            height: 200,
            role: ROLE_BUTTON,
            a11y_flags: A11Y_TAKES_POINTER,
            ..UiElement::default()
        },
    ];
    fs::write(&files.paths[0], build_static_frame_image(&left_elements, text)).unwrap();
    fs::write(&files.paths[1], build_static_frame_image(&right_elements, "Right")).unwrap();
    let mut shell = open_two_guests(files);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    (shell, buffers)
}

// A tooltip starts its delay at a move onto its trigger, so the pointer comes from the right pane
fn show_cut_tooltip(
    shell: &mut Shell,
    buffers: &mut FrameBuffers,
    point: [i32; 2],
    text: &str,
) -> (NodeRect, ClipRect) {
    move_pointer(shell, buffers, 900, 600);
    move_pointer(shell, buffers, point[0], point[1]);
    assert!(shell.advance_deadlines(Instant::now() + TOOLTIP_DELAY));
    buffers.draw(shell);
    find_cut_tooltip_panel(shell, text).expect("the tooltip of the cut text shows")
}

// The solver of the tooltip keeps its last solve after the tooltip closes
fn find_cut_tooltip_panel(shell: &Shell, text: &str) -> Option<(NodeRect, ClipRect)> {
    shell.shown_cut_tooltip?;
    let solver = &shell.cut_tooltip_solver;
    (0..solver.count_solved_nodes())
        .find(|&index| solver.element_text(index) == text && !solver.node_clip(index).is_empty())
        .map(|index| (solver.node_rect(index), solver.node_clip(index)))
}

fn open_repeated_frame(files: &GuestFiles, root: UiElement, repeated: UiElement, count: usize, text: &str) -> Shell {
    fs::write(&files.paths[0], build_repeated_frame_image(root, repeated, count, text)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.fonts = HostFonts::with_empty_system();
    shell.render_opening_frame(1280, 800);
    shell
}

fn read_pixel_charge(shell: &Shell, buffers: &FrameBuffers) -> PixelCharge {
    let view_rect = shell.calculate_view_rects()[0];
    let drawn = &buffers.primitives[..shell.devtools.timings.primitives];
    let charges = drawn.iter().map(GpuPrimitive::calculate_drawn_area);
    PixelCharge {
        charged: charges.clone().sum(),
        largest: charges.max().unwrap_or(0),
        view_area: u64::from(view_rect.width()) * u64::from(view_rect.height()),
        drawn: drawn.len(),
        dropped: shell.devtools.timings.dropped_primitives,
    }
}

fn open_licenses_panes(added_views: usize) -> Shell {
    let mut shell = Shell::new(View::from_page(HostPage::Licenses));
    shell.render_opening_frame(1280, 800);
    for _ in 0..added_views {
        shell.apply_shell_action(NEW_VIEW, 1280, 800);
    }
    for index in 0..shell.tab().views.len() {
        let licenses = View::from_page(HostPage::Licenses);
        shell.load_into_view(index, Ok(licenses), HistoryWrite::Push, 1280, 800);
    }
    shell.close_address_edit();
    shell
}

fn open_licenses_under_pointer(buffers: &mut FrameBuffers) -> Shell {
    let mut shell = open_licenses_panes(0);
    buffers.draw(&mut shell);
    shell.apply_pointer_move(PhysicalPosition::new(640.0, 400.0));
    buffers.draw(&mut shell);
    shell
}

fn step_glide_frame(shell: &mut Shell, buffers: &mut FrameBuffers, at: &mut Instant, frame: Duration) {
    *at += frame;
    shell.advance_scroll_glides(*at);
    buffers.draw(shell);
}

fn glide_to_rest(shell: &mut Shell, buffers: &mut FrameBuffers, at: &mut Instant) {
    let mut frames = 0;
    while shell.has_active_glide() {
        assert!(frames < 100, "the glide never stops");
        frames += 1;
        step_glide_frame(shell, buffers, at, GLIDE_FRAME);
    }
}

fn drop_files(shell: &mut Shell, pointer_x: f64, pointer_y: f64, paths: &[PathBuf]) {
    shell.apply_pointer_move(PhysicalPosition::new(pointer_x, pointer_y));
    for path in paths {
        shell.open_dropped_file(path, 1280, 800);
    }
}

fn collect_addresses(shell: &Shell) -> Vec<String> {
    shell
        .tab()
        .views
        .iter()
        .map(|view| view.format_address().into_owned())
        .collect()
}

fn open_workspace_guest(files: &GuestFiles, name: &str) -> Shell {
    open_guest_at(files, name, ROOT_ROUTE, [1280, 800])
}

fn open_guest_at(files: &GuestFiles, name: &str, route: &str, [window_w, window_h]: [u32; 2]) -> Shell {
    fs::write(&files.paths[0], pack_guest(name, &TEST_KEY)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], route, &build_idle_client()).unwrap());
    shell.fonts = HostFonts::with_empty_system();
    shell.render_opening_frame(window_w, window_h);
    shell
}

fn open_banded_guest(files: &GuestFiles, cuts: [u16; 2]) -> Shell {
    fs::write(&files.paths[0], build_banded_frame_image(&[build_root()], cuts)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.fonts = HostFonts::with_empty_system();
    let [window_w, window_h] = BANDED_WINDOW;
    shell.render_opening_frame(window_w, window_h);
    shell
}

fn build_root() -> UiElement {
    UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    }
}

fn build_picture_page_image() -> Vec<u8> {
    let [width, height] = STATIC_PICTURE_SIZE;
    let bytes = u32::from(width) * u32::from(height) * 4;
    let frame = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: PIXELS_LEAF,
            width,
            height,
            text_len: bytes,
            ext_index: 1,
            ..UiElement::default()
        },
    ];
    let title_as_pixels = "A".repeat(bytes as usize);
    let record = build_image_record(width.into(), height.into(), 0);
    build_extended_frame_image(&frame, &title_as_pixels, &record)
}

fn open_waking_guest(files: &GuestFiles, wake_at_us: u64) -> Shell {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let image = build_waking_frame_image(&[root], "Clock", wake_at_us);
    fs::write(&files.paths[0], image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.started = Instant::now() + CLOCK_MARGIN;
    shell.render_opening_frame(1280, 800);
    shell
}

fn open_timed_redraw_guest(files: &GuestFiles, output_flags: u32, buffers: &mut FrameBuffers) -> Shell {
    let image = build_timed_redraw_image(output_flags, REDRAW_AT_US);
    fs::write(&files.paths[0], image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.started = Instant::now() + CLOCK_MARGIN;
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    shell
}

fn open_disabled_card(files: &GuestFiles) -> Shell {
    let block = UiElement {
        parent_index: 1,
        width: 80,
        height: 32,
        ..UiElement::default()
    };
    let frame = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            padding: [100, 8, 8, 8],
            gap: 8,
            ..UiElement::default()
        },
        UiElement {
            id: CARD,
            parent_index: 0,
            layout_flags: CONTAINER_ROW,
            padding: [8; 4],
            gap: 8,
            a11y_flags: A11Y_TAKES_POINTER,
            ..UiElement::default()
        },
        UiElement {
            id: DISABLED_ID,
            ..block
        },
        block,
        UiElement {
            id: STATIC_FIELD,
            parent_index: 0,
            layout_flags: TEXT_INPUT_LEAF,
            width: 200,
            ..block
        },
    ];
    fs::write(&files.paths[0], build_static_frame_image(&frame, "")).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.fonts = HostFonts::with_empty_system();
    shell.render_opening_frame(1280, 800);
    shell
}

fn open_captured_keys(files: &GuestFiles, buffers: &mut FrameBuffers) -> Shell {
    let mut shell = open_workspace_guest(files, "keys");
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    let first_tab = item_id(TAB_ID_NAME, shell.tabs[0].serial);
    shell.apply_shell_action(first_tab, 1280, 800);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    buffers.draw(&mut shell);
    click_at(&mut shell, buffers, 320, 400);
    apply_key(&mut shell, KeyCode::KeyW, true);
    buffers.draw(&mut shell);
    assert_eq!(read_shown_input(shell.view(0)), ShownInput::new_captured(&[key::W], 0));
    shell
}

fn click_at(shell: &mut Shell, buffers: &mut FrameBuffers, x: i32, y: i32) {
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(shell);
    press_left(shell);
    buffers.draw(shell);
    release_left(shell);
}

fn wait_for_arrivals(shell: &mut Shell) -> bool {
    while shell.workers.has_jobs_in_flight() {
        if shell.receive_worker_replies() {
            return true;
        }
        thread::yield_now();
    }
    false
}

// Moves the clock the guests read forward by `step` at once, as the time between two frames of an animation
fn advance_shell_clock(shell: &mut Shell, step: Duration) {
    shell.started = shell
        .started
        .checked_sub(step)
        .expect("the clock of the shell started past `step`");
}

// The texts a selection of the whole page holds, in the order of the page. A text takes no selection inside an element
// with `no_select` or inside a text input
fn collect_selectable_texts(solver: &LayoutSolver) -> Vec<String> {
    let elements = solver.elements();
    let mut skips = vec![false; elements.len()];
    let mut texts = Vec::new();
    for (index, element) in elements.iter().enumerate() {
        let flags = element.layout_flags;
        let leaf = flags & LEAF_KIND_MASK;
        let in_skipped = skips.get(element.parent_index as usize) == Some(&true);
        skips[index] = in_skipped || (flags & LAYOUT_NO_SELECT) != 0 || leaf == TEXT_INPUT_LEAF;
        if !skips[index] && leaf != PIXELS_LEAF && element.text_len > 0 {
            texts.push(solver.element_text(index).to_owned());
        }
    }
    texts
}

fn find_point_a_scroll_moves_onto_another_element(view: &View) -> [i32; 2] {
    let solver = view.solver();
    let below_bar_y = solver.node_rect(0).y + i32::from(BAR_HEIGHT);
    (0..solver.elements().len())
        .map(|index| solver.node_rect(index))
        .flat_map(|rect| (rect.y..rect.y + rect.h).map(move |y| [rect.x + rect.w / 2, y]))
        .filter(|&[_, y]| y >= below_bar_y)
        .find_map(|[x, y]| {
            let [here, below] = [y, y + HOVER_SCROLL_PX].map(|y| view.solver().find_hot_id(x, y));
            (here != 0 && below != 0 && here != below).then_some([x, y])
        })
        .expect("the showcase shows two targets with an id one scroll apart below its bar")
}

fn find_thumbnail_rect(view: &View) -> NodeRect {
    view.solver().node_rect(find_view_element(view, SHOWCASE_THUMBNAIL))
}

fn press_view_element(shell: &mut Shell, id: u64) {
    let view = shell.view(0);
    let rect = view.solver().node_rect(find_view_element(view, id));
    let [x, y] = [rect.x + rect.w / 2, rect.y + rect.h / 2];
    assert_eq!(view.solver().find_hot_id(x, y), id);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    press_left(shell);
    release_left(shell);
}

fn draw_guest_frame(shell: &mut Shell, buffers: &mut FrameBuffers) {
    buffers.draw_past_deadline(shell);
    assert!(wait_for_arrivals(shell));
    buffers.draw(shell);
}

#[derive(Debug, PartialEq)]
struct DrawnView {
    primitives: Vec<GpuPrimitive>,
    cursor: CursorIcon,
}

fn draw_view_frame(shell: &mut Shell, buffers: &mut FrameBuffers) -> DrawnView {
    let frame = buffers.draw(shell);
    let view_primitives = shell.devtools.timings.primitives;
    DrawnView {
        primitives: buffers.primitives[..view_primitives].to_vec(),
        cursor: frame.cursor,
    }
}

fn find_crash_points(view: &View) -> [[i32; 2]; 2] {
    let solver = view.solver();
    let button = solver.node_rect(find_view_element(view, CRASH_PANIC));
    let on_button = [button.x + button.w / 2, button.y + button.h / 2];
    assert_eq!(view.solver().find_hot_id(on_button[0], on_button[1]), CRASH_PANIC);
    let empty = (0..solver.elements().len())
        .map(|index| solver.node_rect(index))
        .map(|rect| [rect.x + rect.w / 2, rect.y + rect.h / 2])
        .find(|&[x, y]| view.solver().find_hot_id(x, y) == 0)
        .expect("the crash page has an element that takes no pointer");
    [on_button, empty]
}

fn stop_view_with_panic(shell: &mut Shell, buffers: &mut FrameBuffers, index: usize) {
    let view = shell.view_mut(index);
    view.replace_guest_instance(&build_panic_image());
    view.input.pending_click = Some(0);
    for _ in 0..MAX_FAULT_DRAWS {
        buffers.draw(shell);
        if shell.view(index).is_stopped() {
            return;
        }
        wait_for_arrivals(shell);
    }
    panic!("the panic image stops the guest of View {index}");
}

fn move_pointer_to(shell: &mut Shell, [x, y]: [i32; 2]) {
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
}

fn navigate(shell: &mut Shell, remote: RemoteAddress) {
    let typed = TypedAddress {
        address: ViewAddress::Guest(GuestAddress::Remote(remote)),
        typed_host: None,
    };
    shell.navigate(0, Navigation::Open(typed), 1280, 800);
}

fn build_first_char_selection() -> TextSelection {
    let start = TextPos {
        element_index: 0,
        byte_offset: 0,
    };
    TextSelection {
        anchor: start,
        focus: TextPos {
            byte_offset: 1,
            ..start
        },
        element_count: 1,
    }
}

fn open_showcase_slider(files: &GuestFiles, buffers: &mut FrameBuffers) -> Shell {
    let mut shell = open_workspace_guest(files, "showcase");
    buffers.draw(&mut shell);
    bring_view_element_into_view(&mut shell, buffers, SHOWCASE_SLIDER, [1280, 800]);
    shell
}

fn open_showcase_color(files: &GuestFiles, buffers: &mut FrameBuffers) -> Shell {
    let mut shell = open_workspace_guest(files, "showcase");
    buffers.draw(&mut shell);
    bring_view_element_into_view(&mut shell, buffers, SHOWCASE_COLOR, [1280, 800]);
    shell
}

fn replace_focused_text(shell: &mut Shell, text: &str) {
    shell.edit_focused_text(|edit| {
        edit.select_all();
        edit.insert(text);
        true
    });
}

fn click_part(shell: &mut Shell, id: u64, place: [i32; 2]) {
    move_into_part(shell, id, place);
    press_left(shell);
    release_left(shell);
}

fn move_into_part(shell: &mut Shell, id: u64, [across, down]: [i32; 2]) {
    let field = find_slider_track(shell, id);
    let x = field.min_x + (field.max_x - field.min_x) * across / 1000;
    let y = field.min_y + (field.max_y - field.min_y) * down / 1000;
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
}

fn press_part(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64, place: [i32; 2]) {
    click_part(shell, id, place);
    draw_guest_frame(shell, buffers);
}

fn read_picker_rgba(shell: &Shell, id: u64) -> u32 {
    let view = shell.view(0);
    let block = view.solver().find_color_block(find_view_element(view, id));
    block.expect("the square of the picker holds its block")[0]
}

fn read_handle_place(buffers: &FrameBuffers, part: u32) -> [i32; 2] {
    let kind = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_COLOR_FIELD, part);
    let drawn = &buffers.primitives;
    let at = (drawn.iter())
        .position(|primitive| primitive.kind_and_offset == kind)
        .expect("the frame draws the part");
    let [field, handle] = [drawn[at], drawn[at + 1]];
    [0, 1].map(|axis| {
        let center = handle.pos[axis] + handle.size[axis] / 2.0 - field.pos[axis];
        (center * 1000.0 / field.size[axis]).round() as i32
    })
}

fn find_slider_track(shell: &Shell, id: u64) -> ClipRect {
    let view = shell.view(0);
    (view.solver()).calculate_content_rect(find_view_element(view, id))
}

fn move_across(shell: &mut Shell, track: ClipRect, permille: i32) {
    let x = track.min_x + (track.max_x - track.min_x) * permille / 1000;
    let y = (track.min_y + track.max_y) / 2;
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
}

// The value an app drew its slider at is the share of the track its fill takes, whatever else the app writes
fn read_slider_permille(shell: &Shell, id: u64) -> i32 {
    let view = shell.view(0);
    let slider = find_view_element(view, id) as u32;
    let fill = (view.solver().elements().iter())
        .find(|element| element.parent_index == slider && (element.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0)
        .expect("the slider has its fill");
    i32::from(fill.width)
}

// A place from a pointer lies within a pixel of the track of the place asked for, at any width of the track
fn is_near_place(track: ClipRect, read: i32, permille: i32) -> bool {
    (read - permille).abs() <= 1000 / (track.max_x - track.min_x).max(1) + 1
}

fn press_control_key(shell: &mut Shell, key: NamedKey) -> Option<bool> {
    shell.apply_focused_control_key(
        PhysicalKey::Code(KeyCode::Fn),
        &Key::Named(key),
        None,
        false,
        [1280, 800],
    )
}

fn press_left(shell: &mut Shell) {
    shell.apply_mouse_button(MouseButton::Left, true, Instant::now(), 1280, 800);
}

fn release_left(shell: &mut Shell) -> bool {
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), 1280, 800)
}

fn click_view_element(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64) {
    click_view_element_at(shell, buffers, id, [1280, 800]);
}

fn click_view_element_at(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64, [window_w, window_h]: [u32; 2]) {
    let [x, y] = bring_view_element_into_view(shell, buffers, id, [window_w, window_h]);
    let view = shell.view(0);
    assert_eq!(view.solver().find_hot_id(x, y), id);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw_at(shell, window_w, window_h);
    shell.apply_mouse_button(MouseButton::Left, true, Instant::now(), window_w, window_h);
    buffers.draw_at(shell, window_w, window_h);
    shell.apply_mouse_button(MouseButton::Left, false, Instant::now(), window_w, window_h);
}

fn click_label(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64) {
    bring_view_element_into_view(shell, buffers, id, [1280, 800]);
    let view = shell.view(0);
    let target = find_view_element(view, id);
    let solver = view.solver();
    let label = (0..solver.elements().len())
        .find(|&index| solver.find_label_target(index) == Some(target))
        .expect("the control has a label");
    let rect = solver.node_rect(label);
    click_at(shell, buffers, rect.x + rect.w / 2, rect.y + rect.h / 2);
}

fn bring_view_element_into_view(
    shell: &mut Shell,
    buffers: &mut FrameBuffers,
    id: u64,
    [window_w, window_h]: [u32; 2],
) -> [i32; 2] {
    let find_center = |shell: &Shell| {
        let view = shell.view(0);
        let rect = view.solver().node_rect(find_view_element(view, id));
        [rect.x + rect.w / 2, rect.y + rect.h / 2]
    };
    let [x, y] = find_center(shell);
    let view = shell.view(0);
    if view.solver().find_hot_id(x, y) == id {
        return [x, y];
    }
    let page = view.solver().node_rect(0);
    let bar = view.find_root_bar(VERTICAL).expect("the page scrolls");
    shell.view_mut(0).scroll_by(bar, page.y + page.h / 2 - y);
    buffers.draw_at(shell, window_w, window_h);
    find_center(shell)
}

fn apply_key(shell: &mut Shell, code: KeyCode, is_pressed: bool) -> bool {
    apply_key_at(shell, code, is_pressed, Instant::now())
}

fn apply_key_at(shell: &mut Shell, code: KeyCode, is_pressed: bool, now: Instant) -> bool {
    shell.apply_captured_key(PhysicalKey::Code(code), &Key::Dead(None), None, is_pressed, false, now)
}

fn scancode_bits(scancodes: &[u8]) -> [u64; 4] {
    let mut bits = [0; 4];
    for &scancode in scancodes {
        bits[usize::from(scancode / 64)] |= 1 << (scancode % 64);
    }
    bits
}

fn read_pointer_moves(shell: &Shell) -> Vec<[i32; 4]> {
    (shell.view(0).read_guest_events().iter())
        .filter_map(|sent: &SentEvent| sent.event.pointer())
        .filter(|pointer| pointer.action == POINTER_ACTION_MOVE)
        .map(|pointer| {
            [
                pointer.x_subpx,
                pointer.y_subpx,
                pointer.delta_x_subpx,
                pointer.delta_y_subpx,
            ]
        })
        .collect()
}

fn assert_keys_released(shell: &mut Shell, buffers: &mut FrameBuffers) {
    buffers.draw(shell);
    assert!(shell.capture().is_none());
    assert_eq!(read_shown_input(shell.view(0)), ShownInput::default());
}

fn read_frame_clicked_id(shell: &Shell) -> u64 {
    shell.view(0).read_guest_frame_context().clicked_id
}

fn read_field_edit(shell: &Shell) -> &TextEdit {
    &shell.view(0).input.field_edit.as_ref().unwrap().edit
}

fn read_view_text(shell: &Shell, id: u64) -> &str {
    let view = shell.view(0);
    view.solver().element_text(find_view_element(view, id))
}

fn read_frame_motion(shell: &Shell) -> [i16; 2] {
    let context = shell.view(0).read_guest_frame_context();
    [context.pointer_x, context.pointer_y]
}

fn read_shown_input(view: &View) -> ShownInput {
    let solver = view.solver();
    let element_index = find_view_element(view, INPUT_LINE);
    let selection = TextSelection {
        anchor: TextPos {
            element_index,
            byte_offset: 0,
        },
        focus: TextPos {
            element_index,
            byte_offset: usize::MAX,
        },
        element_count: solver.elements().len(),
    };
    let text = solver.collect_selected_text(selection).unwrap();
    let words: Vec<&str> = text.split(' ').collect();
    let read_hex = |word: &str| u64::from_str_radix(word.trim_start_matches("0x"), 16).unwrap();
    assert_eq!([words[0], words[2], words[5]], ["input_flags", "scancodes", "buttons"]);
    ShownInput {
        input_flags: read_hex(words[1]) as u32,
        scancodes: [read_hex(words[3]), read_hex(words[4])],
        buttons: read_hex(words[6]) as u8,
    }
}

fn settle_dashboard(shell: &mut Shell, buffers: &mut FrameBuffers) {
    for _ in 0..DASHBOARD_SETTLE_DRAWS {
        buffers.draw(shell);
    }
}

// The cards of the dashboard cover the view from the bottom of its bar to the bottom of the window, with no hole taller
// than the gap between two cards, in every lane of a masonry board
fn is_dashboard_view_full(view: &View, is_masonry: bool) -> bool {
    let solver = view.solver();
    let elements = solver.elements();
    let bar = solver.node_rect(find_sticky_bar(solver.elements()));
    let root = solver.node_rect(0);
    let [top, bottom] = [bar.y + bar.h, root.y + root.h];
    let parent_of = |index: usize| elements[index].parent_index as usize;
    let mut spans: Vec<(usize, [i32; 2])> = (elements.iter().enumerate())
        .filter(|(_, element)| item_index(element.id, DASHBOARD_OPEN_ID_NAME).is_some())
        .map(|(index, _)| {
            let panel = parent_of(parent_of(index));
            let lane = if is_masonry { parent_of(parent_of(panel)) } else { 0 };
            let rect = solver.node_rect(panel);
            (lane, [rect.y, rect.y + rect.h])
        })
        .filter(|&(_, [start, end])| end > top && start < bottom)
        .collect();
    spans.sort_unstable();
    let lanes: Vec<usize> = spans.iter().map(|&(lane, _)| lane).collect();
    let is_lane_full = |lane: usize| {
        let mut covered = top;
        for &(_, [start, end]) in spans.iter().filter(|&&(at, _)| at == lane) {
            if start > covered + DASHBOARD_BOARD_GAP {
                return false;
            }
            covered = covered.max(end);
        }
        covered + DASHBOARD_BOARD_GAP >= bottom
    };
    !lanes.is_empty() && lanes.iter().all(|&lane| is_lane_full(lane))
}

// The tops of the Open buttons inside the window, by id
fn read_open_tops(view: &View) -> HashMap<u64, i32> {
    let solver = view.solver();
    let root = solver.node_rect(0);
    (solver.elements().iter().enumerate())
        .filter(|(_, element)| item_index(element.id, DASHBOARD_OPEN_ID_NAME).is_some())
        .map(|(index, element)| (element.id, solver.node_rect(index).y))
        .filter(|&(_, top)| top >= root.y && top < root.y + root.h)
        .collect()
}

fn is_virtual_list_full(view: &View) -> bool {
    let solver = view.solver();
    let list = find_view_element(view, SHOWCASE_VIRTUAL_LIST);
    let rows: Vec<NodeRect> = (solver.elements().iter().enumerate())
        .filter(|(_, element)| {
            element.parent_index as usize == list && item_index(element.id, SHOWCASE_VIRTUAL_ROW_ID_NAME).is_some()
        })
        .map(|(index, _)| solver.node_rect(index))
        .collect();
    let scroll_box = find_view_element(view, SHOWCASE_VIRTUAL_BOX);
    let rect = solver.node_rect(scroll_box);
    let border = i32::from(solver.elements()[scroll_box].border_width);
    let (Some(first), Some(last)) = (rows.first(), rows.last()) else {
        return false;
    };
    first.y <= rect.y + border && last.y + last.h >= rect.y + rect.h - border
}

// A point in the left padding of the home page, which stays clear of text and controls at every width of the pane
fn find_view_margin(shell: &Shell) -> PhysicalPosition<f64> {
    let rect = shell.calculate_view_rects()[0];
    let y = rect.min_y + i32::from(rect.height()) / 2;
    PhysicalPosition::new(f64::from(rect.min_x + 2), f64::from(y))
}

fn find_view_element(view: &View, id: u64) -> usize {
    view.solver()
        .elements()
        .iter()
        .position(|element| element.id == id)
        .expect("the view shows the element")
}

fn has_view_text(view: &View, text: &str) -> bool {
    let solver = view.solver();
    (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
}

// The text of the tooltip of the View the last solve shows
fn find_shown_view_tooltip(shell: &Shell) -> Option<String> {
    let solver = shell.view(0).solver();
    (0..solver.elements().len().min(solver.count_solved_nodes()))
        .find(|&index| solver.elements()[index].role == ROLE_TOOLTIP && !solver.node_clip(index).is_empty())
        .map(|index| solver.element_text(index).to_owned())
}

fn has_view_element(view: &View, id: u64) -> bool {
    view.solver().elements().iter().any(|element| element.id == id)
}

fn read_progress_permille(view: &View) -> u16 {
    let elements = view.solver().elements();
    let progress = find_view_element(view, SHOWCASE_PROGRESS);
    let parent_of = |element: &UiElement| elements[element.parent_index as usize].parent_index as usize;
    (elements.iter())
        .find(|&element| (element.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0 && parent_of(element) == progress)
        .expect("the showcase shows its progress bar")
        .width
}

fn find_settings_button(view: &View, settings: &SettingsState, action: SettingsAction) -> Option<u64> {
    (view.solver().elements().iter())
        .map(|element| element.id)
        .find(|&id| find_settings_action(id, settings) == Some(action))
}

// The thumb a View of an app or of a page under Slate drew inside `rect`
fn find_painted_thumb(buffers: &FrameBuffers, rect: ClipRect) -> GpuPrimitive {
    find_thumb_under(&SLATE, buffers, rect).expect("the View draws a thumb")
}

// The thumb a View drew inside `rect`, found by the colors of a thumb under `theme` at rest and in the hover
fn find_thumb_under(theme: &Theme, buffers: &FrameBuffers, rect: ClipRect) -> Option<GpuPrimitive> {
    let fills = [false, true].map(|is_hot| theme.thumb_fill(is_hot));
    (buffers.primitives.iter().copied()).find(|primitive| {
        let x = primitive.pos[0] as i32;
        primitive.kind_and_offset >> 24 == PRIM_KIND_BOX
            && fills.contains(&primitive.bg_color)
            && (rect.min_x..rect.max_x).contains(&x)
    })
}

fn read_scroll_thumb(shell: &Shell, index: usize) -> ScrollThumb {
    let view = shell.view(index);
    view.calculate_scroll_thumb(view.find_root_bar(VERTICAL).unwrap())
        .unwrap()
}

fn collect_shell_dots(shell: &Shell, id: u64) -> Vec<u32> {
    let index = find_shell_index(shell, id);
    index.map_or_else(Vec::new, |index| collect_dot_colors(&shell.shell_solver, index))
}

fn collect_tab_dots(shell: &Shell, index: usize) -> Vec<u32> {
    collect_shell_dots(shell, item_id(TAB_ID_NAME, shell.tabs[index].serial))
}

fn pack_guest(name: &str, signing_key: &[u8; 32]) -> Vec<u8> {
    build_guests();
    nak_pack::pack(&read_guest_elf(name), signing_key).unwrap().image
}

fn open_remote_app(shell: &mut Shell, image: Vec<u8>, signing_key: &[u8; 32]) -> View {
    let mut view = View::open_remote(parse_public_remote(), &shell.net, &mut shell.pins);
    let publisher = nak_pack::derive_pubkey(signing_key);
    let fetched = FetchedApp {
        body: image,
        ..build_fetched_app(publisher, "app")
    };
    view.complete_load(Ok(Fetched::App(fetched)), &mut shell.pins, false);
    view
}

fn open_file_shell(files: &GuestFiles, always_shows_bar: bool) -> (Shell, FrameBuffers) {
    fs::write(&files.paths[0], counted_loop_image(1)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.settings.values.always_shows_address_bar = always_shows_bar;
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    (shell, buffers)
}

fn press_key_dots(shell: &mut Shell, buffers: &mut FrameBuffers, index: usize) {
    let target = item_id(KEY_ID_NAME, index as u32);
    let rect = find_shell_rect(shell, target).expect("the bar shows the dots of the key");
    click_at(shell, buffers, rect.x + rect.w / 2, rect.y + rect.h / 2);
}

fn find_shell_index(shell: &Shell, id: u64) -> Option<usize> {
    let elements = shell.shell_solver.elements();
    elements.iter().position(|element| element.id == id)
}

fn find_shell_rect(shell: &Shell, id: u64) -> Option<NodeRect> {
    let index = find_shell_index(shell, id)?;
    Some(shell.shell_solver.node_rect(index))
}

// The color of the line of the divider `band_id`, which the shell writes right after the band
fn read_divider_color(shell: &Shell, band_id: u64) -> u32 {
    let band = find_shell_index(shell, band_id).unwrap();
    shell.shell_solver.elements()[band + 1].bg_color
}

fn measure_dashboard_frames(is_masonry: bool, is_virtual: bool, is_live: bool) {
    let files = GuestFiles::write("measured_dashboard", 1);
    let mut shell = open_workspace_guest(&files, "dashboard");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let toggles = [
        (is_masonry, DASHBOARD_MASONRY_CHOICE),
        (is_virtual, DASHBOARD_VIRTUAL_TOGGLE),
        (is_live, DASHBOARD_LIVE_TOGGLE),
    ];
    for (is_on, id) in toggles {
        if is_on {
            click_view_element(&mut shell, &mut buffers, id);
            settle_dashboard(&mut shell, &mut buffers);
        }
    }
    let bar = (shell.view(0).find_root_bar(VERTICAL)).expect("the dashboard page scrolls");
    let elements = shell.view(0).solver().elements().len();
    let layout = if is_masonry { "masonry" } else { "grid" };
    let mode = if is_virtual { ", virtual" } else { "" };
    let name = if is_live {
        format!("dashboard {layout}{mode}, a frame of Live at rest, 1280x800")
    } else {
        format!("dashboard {layout}{mode}, a wheel notch and its frame, 1280x800")
    };
    println!("{name}: {elements} elements after the first frames");
    let mut notch = 0;
    measure(&name, "frame", || {
        for _ in 0..DASHBOARD_MEASURED_FRAMES {
            if !is_live {
                let is_down = (notch / DASHBOARD_NOTCHES_PER_WAY).is_multiple_of(2);
                let delta = if is_down {
                    DASHBOARD_NOTCH_PX
                } else {
                    -DASHBOARD_NOTCH_PX
                };
                shell.view_mut(0).scroll_by(bar, delta);
                notch += 1;
            }
            buffers.draw(&mut shell);
        }
        DASHBOARD_MEASURED_FRAMES
    });
}

// Every frame moves the pointer to another place on the tab row, so the Shell writes and solves its elements again and the four
// panes draw what they solved
fn measure_shell_frame(name: &str, scale_permille: u16, [window_w, window_h]: [u32; 2]) {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.set_scale(scale_permille);
    shell.render_opening_frame(window_w, window_h);
    for _ in 0..7 {
        shell.apply_shell_action(NEW_TAB, window_w, window_h);
    }
    for _ in 0..3 {
        shell.apply_shell_action(NEW_VIEW, window_w, window_h);
    }
    for index in 0..4 {
        let licenses = View::from_page(HostPage::Licenses);
        shell.load_into_view(index, Ok(licenses), HistoryWrite::Push, window_w, window_h);
    }
    shell.close_address_edit();
    let mut buffers = FrameBuffers::new();
    let pointer_y = f64::from(window_h) / 50.0;
    let mut frames = 0;
    measure(name, "frame", || {
        for _ in 0..MEASURED_SHELL_FRAMES {
            frames += 1;
            let pointer_x = f64::from(window_w) * f64::from(1 + frames % 2) / 4.0;
            shell.apply_pointer_move(PhysicalPosition::new(pointer_x, pointer_y));
            buffers.draw_at(&mut shell, window_w, window_h);
        }
        MEASURED_SHELL_FRAMES
    });
}

// The list page of the layout tests with a list of `list_flags` and a line of text in every row
fn build_list_page(root_flags: u32, list_flags: u32) -> Vec<UiElement> {
    let mut elements = build_list_frame(LIST_ROWS, true, root_flags, list_flags);
    for row in &mut elements[3..3 + LIST_ROWS] {
        *row = UiElement {
            text_len: LIST_TEXT.len() as u32,
            text_color: 0xFFFF_FFFF,
            font_size: 16,
            ..*row
        };
    }
    elements
}

// Opens the list page with a root of `root_flags`, a list of `list_flags` and a text area of `FIELD_LINES` in its first row,
// focused with the caret at its end
fn open_focused_text_area(files: &GuestFiles, buffers: &mut FrameBuffers, root_flags: u32, list_flags: u32) -> Shell {
    let mut elements = build_list_page(root_flags, list_flags);
    elements[3] = UiElement {
        id: LIST_FIELD,
        layout_flags: TEXT_INPUT_LEAF | nak_abi::element::LAYOUT_TEXT_WRAP,
        height: LIST_ROW_H,
        text_len: 0,
        ..elements[3]
    };
    fs::write(
        &files.paths[0],
        build_filled_field_image(&elements, LIST_TEXT, FIELD_LINES),
    )
    .unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    click_view_element(&mut shell, buffers, LIST_FIELD);
    shell.view_mut(0).place_field_caret_at_end();
    buffers.draw(&mut shell);
    shell
}

fn open_list_page(files: &GuestFiles, elements: &[UiElement], buffers: &mut FrameBuffers) -> Shell {
    fs::write(&files.paths[0], build_static_frame_image(elements, LIST_TEXT)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    shell
}

fn find_list_rect(shell: &Shell) -> NodeRect {
    shell.view(0).solver().node_rect(2)
}

fn move_pointer(shell: &mut Shell, buffers: &mut FrameBuffers, x: i32, y: i32) {
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(shell);
}

fn read_list_offset(shell: &Shell) -> i32 {
    shell.view(0).input.scrolls.find_offset(SCROLLED_LIST)[VERTICAL]
}

fn read_list_offsets(shell: &Shell) -> [i32; 2] {
    shell.view(0).input.scrolls.find_offset(SCROLLED_LIST)
}

// The list page with a list of `list_flags` whose rows are `WIDE_ROW_W` wide
fn build_wide_list_page(root_flags: u32, list_flags: u32) -> Vec<UiElement> {
    let mut elements = build_list_page(root_flags, list_flags);
    for row in &mut elements[3..3 + LIST_ROWS] {
        row.width = WIDE_ROW_W;
    }
    elements
}

fn scroll_list_to(shell: &mut Shell, buffers: &mut FrameBuffers, offset: i32) {
    shell.view_mut(0).input.scrolls.scroll_to(LIST_BAR, offset);
    buffers.draw(shell);
}

// Catches the whole margin of the first View entering before the nearest margin picture of the next one, which under the
// limit leaves the margin of every other View out, and turns that start at the first View whichever View is active.
#[test]
fn the_margin_pictures_of_the_views_enter_one_of_each_view_in_turn_from_the_active_view() {
    let counts = [3, 1, 2];
    let read_turns = |first| {
        let mut placed = Vec::new();
        place_margin_turns(counts.len(), first, |index, turn| {
            let has_picture = turn < counts[index];
            if has_picture {
                placed.push([index, turn]);
            }
            has_picture
        });
        placed
    };
    assert_eq!(read_turns(0), [[0, 0], [1, 0], [2, 0], [0, 1], [2, 1], [0, 2]]);
    assert_eq!(read_turns(1), [[1, 0], [2, 0], [0, 0], [2, 1], [0, 1], [0, 2]]);
}

// Catches a Shell that leaves the count of its Views out of the table, so two panes each draw the whole drawn limit.
#[test]
fn two_views_of_a_tab_each_draw_half_the_drawn_limit() {
    let mut shell = Shell::new(open_picture_view(PNG));
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert_eq!(buffers.images.calculate_drawn_share(), MAX_DRAWN_BYTES);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(buffers.images.calculate_drawn_share(), MAX_DRAWN_BYTES / 2);
}

// Catches the images of a View that ended that stay in the table, where a frame never places them again and nothing
// frees their slots or their memory.
#[test]
fn the_images_of_a_view_that_ends_leave_the_table_at_the_next_frame() {
    let view = open_rodata_picture_view(PNG);
    let serial = view.serial();
    let mut shell = Shell::new(view);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert_eq!(buffers.images.count_view_images(serial), 1);
    shell.tabs[0].views[0] = open_rodata_picture_view(PNG);
    buffers.draw(&mut shell);
    assert_eq!(buffers.images.count_view_images(serial), 0);
    let serial = shell.view(0).serial();
    assert_eq!(buffers.images.count_view_images(serial), 1);
}

// Catches a due retry of a picture by path that the frame does not start, whose deadline stays in the past and spins
// the main thread, on a shown View and on a hidden one, and a retry that runs the fetches of a View between a bind and
// its solve, which stops every fetch in flight.
#[test]
fn a_due_picture_retry_leaves_no_past_deadline_and_stops_no_fetch() {
    let (view, sent) = open_path_picture_view(&["/a.png", "/b.png"]);
    let tickets: Vec<u64> = (sent.collect().pictures.iter()).map(|&(ticket, _)| ticket).collect();
    let mut shell = Shell::new(view);
    let view = shell.view_mut(0);
    assert!(view.complete_picture_prefix(tickets[1], PNG));
    view.complete_call(tickets[1], CallResult::fail(TRANSPORT_ERR_BUSY));
    assert!(shell.advance_deadlines(Instant::now() + Duration::from_secs(2)));
    assert!(sent.collect().cancels.is_empty());
    assert_eq!(shell.view(0).find_picture_retry(), None);
    shell.set_window_hidden(true);
    let view = shell.view_mut(0);
    view.complete_call(tickets[0], CallResult::fail(TRANSPORT_ERR_BUSY));
    shell.advance_deadlines(Instant::now() + Duration::from_secs(2));
    assert_eq!(shell.view(0).find_picture_retry(), None);
}

// Catches a queue of headers without a bound, which keeps the body of every fetched file while the threads run decodes,
// and a header past the bound that its View loses, whose picture then waits for its header for good. The headers that
// fill the queue ahead of the View are handed by hand.
#[test]
fn a_view_keeps_the_headers_past_the_bound_of_the_queue_and_hands_them_once_it_has_room() {
    let (view, sent) = open_path_picture_view(&["/a.png", "/b.png", "/c.png"]);
    let tickets: Vec<u64> = (sent.collect().pictures.iter()).map(|&(ticket, _)| ticket).collect();
    assert_eq!(tickets.len(), 3);
    let serial = view.serial();
    let mut shell = Shell::new(view);
    shell.decoders.hold_headers();
    let filler = EncodedId {
        entry: [0; 2],
        generation: 0,
    };
    while shell.decoders.drop_closed_headers(|_| true) >= tickets.len() {
        shell.decoders.hand_header(serial, filler, 0, Arc::default());
    }
    for &ticket in &tickets {
        shell
            .view_mut(0)
            .complete_call(ticket, build_picture_file(PNG.to_vec()));
    }
    shell.hand_path_headers();
    assert_eq!(shell.decoders.drop_closed_headers(|_| true), 0);
    shell.decoders.drop_closed_headers(|_| false);
    shell.hand_path_headers();
    assert_eq!(shell.decoders.count_waiting_headers(), 1);
}

// Catches headers handed from the first tab on, so the files a tab behind the active one fetched take the room of the
// queue ahead of the pictures on screen.
#[test]
fn the_headers_of_the_active_tab_take_the_room_of_the_queue_ahead_of_a_tab_behind_it() {
    let (behind, sent_behind) = open_path_picture_view(&["/a.png"]);
    let (active, sent_active) = open_path_picture_view(&["/b.png"]);
    let mut shell = Shell::new(behind);
    shell.open_tab(Ok(active), 1280, 800);
    shell.decoders.hold_headers();
    let serial = shell.view(0).serial();
    let filler = EncodedId {
        entry: [0; 2],
        generation: 0,
    };
    while shell.decoders.drop_closed_headers(|_| true) > 1 {
        shell.decoders.hand_header(serial, filler, 0, Arc::default());
    }
    for (tab, sent) in [(0, &sent_behind), (1, &sent_active)] {
        let ticket = sent.collect().pictures[0].0;
        let file = build_picture_file(PNG.to_vec());
        assert!(shell.tabs[tab].views[0].complete_call(ticket, file));
    }
    shell.hand_path_headers();
    assert!(shell.tabs[1].views[0].take_path_headers(usize::MAX).is_empty());
    assert_eq!(shell.tabs[0].views[0].take_path_headers(usize::MAX).len(), 1);
}

// Catches fetches of the tab on screen that the copy of a hidden tab stopped and that wait for an input of the user once
// the header of that copy lets them start again, since a reply for a hidden View asks for no frame.
#[test]
fn the_header_of_a_hidden_tab_that_frees_the_limit_asks_for_the_frame_that_starts_the_stopped_fetches() {
    let (behind, sent_behind) = open_path_picture_view(&["/a.png"]);
    let (active, sent_active) = open_path_picture_view(&["/b.png"]);
    let mut shell = Shell::new(behind);
    shell.open_tab(Ok(active), 1280, 800);
    shell.settings.values.picture_memory_bytes = PNG.len();
    let (_answers, held) = mpsc::channel();
    shell.loads = held;
    let ticket = sent_behind.collect().pictures[0].0;
    let active_ticket = sent_active.collect().pictures[0].0;
    assert!(shell.tabs[0].views[0].complete_call(ticket, build_picture_file(PNG.to_vec())));
    assert_eq!(shell.apply_loads(1280, 800), AppliedLoads::Unchanged);
    assert_eq!(sent_active.collect().cancels, [active_ticket]);
    let give_up = Instant::now() + LOAD_WAIT;
    while shell.tabs[0].views[0].count_pinned_path_bytes() > 0 {
        assert!(
            Instant::now() < give_up,
            "the thread reads the header of the hidden tab"
        );
        shell.receive_worker_replies();
        thread::sleep(LOAD_POLL_WAIT);
    }
    assert_eq!(shell.apply_loads(1280, 800), AppliedLoads::CallAnswers);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let again = sent_active.collect().pictures;
    assert_eq!(again.len(), 1);
    assert_eq!(&again[0].1.path[..], b"/b.png");
}

// Catches copies of pictures by path that each tab keeps up to the whole limit, so ten tabs hold ten times the limit,
// and copies that leave from the tab on screen or from the tab hidden last while a tab hidden longer holds its copy. The
// files come from `nakd` over the network thread, and the threads read their headers and decode them.
#[test]
fn the_copies_of_pictures_by_path_of_every_tab_share_one_limit_and_leave_from_the_tab_hidden_longest() {
    let app = sign_code(&[NOP]);
    let files = [("index.nak", &app[..]), ("a.png", PNG), ("b.png", PNG), ("c.png", PNG)];
    let folder = create_folder("path-copies", &files);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let remote = RemoteAddress::parse(&server.format_link("/", None)).unwrap();
    let (net, loads) = connect_client(Transports::BOTH);
    let open = |path: &str| open_path_picture_view_at(&[path], net.clone(), remote.clone());
    let mut shell = Shell::new(open("/a.png"));
    shell.loads = loads;
    shell.settings.values.picture_memory_bytes = 2 * PNG.len();
    let mut buffers = FrameBuffers::new();
    let mut show_pictures = |shell: &mut Shell| {
        let give_up = Instant::now() + LOAD_WAIT;
        loop {
            shell.apply_loads(1280, 800);
            shell.receive_worker_replies();
            buffers.draw(shell);
            let view = shell.view(0);
            if view.copied_path_bytes() == PNG.len() && view.count_pinned_path_bytes() == 0 {
                return;
            }
            assert!(Instant::now() < give_up, "the picture of the tab on screen arrives");
            thread::sleep(LOAD_POLL_WAIT);
        }
    };
    let collect_copies = |shell: &Shell| -> Vec<usize> {
        (shell.tabs.iter())
            .map(|tab| tab.views[0].copied_path_bytes())
            .collect()
    };
    show_pictures(&mut shell);
    shell.open_tab(Ok(open("/b.png")), 1280, 800);
    show_pictures(&mut shell);
    assert_eq!(collect_copies(&shell), [PNG.len(); 2]);
    shell.open_tab(Ok(open("/c.png")), 1280, 800);
    show_pictures(&mut shell);
    assert_eq!(collect_copies(&shell), [0, PNG.len(), PNG.len()]);
}

// Catches a choice of memory for pictures on the settings page that the copies of pictures by path do not follow, so a
// copy past the chosen size stays in a hidden tab. The file comes from `nakd` and the choice goes through `settings.cfg`.
#[test]
fn a_picture_memory_chosen_on_the_settings_page_drops_a_hidden_copy_past_it() {
    let dir = TempDir::create("shell-picture-memory");
    let app = sign_code(&[NOP]);
    let folder = create_folder("path-memory", &[("index.nak", &app[..])]);
    let file_len: usize = (64 << 20) + 1;
    let mut large = File::create(folder.path.join("large.png")).unwrap();
    large.write_all(PNG).unwrap();
    large.set_len(file_len as u64).unwrap();
    drop(large);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let remote = RemoteAddress::parse(&server.format_link("/", None)).unwrap();
    let (net, loads) = connect_client(Transports::BOTH);
    let mut shell = Shell::new(open_path_picture_view_at(&["/large.png"], net, remote));
    shell.loads = loads;
    shell.set_settings(read_temp_settings(&dir, Settings::default()));
    let mut buffers = FrameBuffers::new();
    let give_up = Instant::now() + LARGE_LOAD_WAIT;
    while shell.view(0).copied_path_bytes() != file_len || shell.view(0).count_pinned_path_bytes() > 0 {
        assert!(
            Instant::now() < give_up,
            "the large picture arrives and its header lands"
        );
        shell.apply_loads(1280, 800);
        shell.receive_worker_replies();
        buffers.draw(&mut shell);
        thread::sleep(LOAD_POLL_WAIT);
    }
    shell.open_tab(Ok(View::from_page(HostPage::Settings)), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(shell.tabs[0].views[0].copied_path_bytes(), file_len);
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[0];
    let settings_page = shell.view(0);
    let action = SettingsAction::SetPictureMemory(64 << 20);
    let choice = find_settings_button(settings_page, &shell.settings, action).unwrap();
    let rect = (settings_page.solver()).node_rect(find_view_element(settings_page, choice));
    shell
        .view_mut(0)
        .scroll_root_by(pane.min_y + i32::from(pane.height()) / 2 - rect.y);
    buffers.draw(&mut shell);

    press_view_element(&mut shell, choice);
    let written = fs::read_to_string(dir.path.join("settings.cfg")).unwrap();
    assert_eq!(written, "picture_memory=64\n");
    buffers.draw(&mut shell);
    assert_eq!(shell.tabs[0].views[0].copied_path_bytes(), 0);
}

// Catches a picture file past `MAX_PICTURE_FILE_BYTES` that `nakd` serves whole and the Host keeps as a copy, which
// the length in the head of its answer refuses before the body moves.
#[test]
fn a_picture_file_one_byte_past_the_file_limit_breaks_at_the_head_of_its_answer_with_a_row() {
    let app = sign_code(&[NOP]);
    let folder = create_folder("path-file-limit", &[("index.nak", &app[..])]);
    let mut large = File::create(folder.path.join("large.png")).unwrap();
    large.write_all(PNG).unwrap();
    large.set_len(u64::from(MAX_PICTURE_FILE_BYTES) + 1).unwrap();
    drop(large);
    let server = LocalServer::start(&folder.path, &TEST_KEY);
    let remote = RemoteAddress::parse(&server.format_link("/", None)).unwrap();
    let (net, loads) = connect_client(Transports::BOTH);
    let mut shell = Shell::new(open_path_picture_view_at(&["/large.png"], net, remote));
    shell.loads = loads;
    let give_up = Instant::now() + LOAD_WAIT;
    while shell.view(0).waits_for_network() {
        assert!(Instant::now() < give_up, "the fetch of the large file ends");
        shell.apply_loads(1280, 800);
        thread::sleep(LOAD_POLL_WAIT);
    }
    let view = shell.view(0);
    let rows = view.guest().unwrap().requests().rows();
    let row = rows.iter().find(|row| row.path == "/large.png").unwrap();
    assert_eq!(
        (row.outcome, row.code),
        (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_OVERSIZED)
    );
    assert_eq!(view.collect_picture_sizes(), [0]);
    assert_eq!(view.copied_path_bytes(), 0);
}

// Catches fetches that go on once the copies that cannot leave fill the limit, so every file on its way lands on top of
// it, fetches that the full limit stops for good, and a limit full of copies that can leave that starts no fetch. The
// copy of the first picture waits for its header, then for its decode, and the other two wait in their handlers.
#[test]
fn copies_that_cannot_leave_and_fill_the_limit_stop_the_fetches_in_flight_until_one_can_leave() {
    let mut sim = SimNet::new(43, Transport::Quic);
    sim.server().script("/a.png", [Answer::ok(PNG)]);
    for path in ["/b.png", "/c.png"] {
        sim.server().script(path, [Answer::Hold, Answer::ok(PNG)]);
    }
    let paths = ["/a.png", "/b.png", "/c.png"];
    let view = open_path_picture_view_at(&paths, sim.client().clone(), sim.remote().clone());
    let mut shell = Shell::new(view);
    let (answers, held) = mpsc::channel();
    shell.loads = held;
    shell.settings.values.picture_memory_bytes = PNG.len();
    let deliver = |shell: &mut Shell, sim: &mut SimNet| {
        sim.settle();
        for event in sim.take_events() {
            answers.send(event).unwrap();
        }
        shell.apply_loads(1280, 800);
    };
    deliver(&mut shell, &mut sim);
    assert_eq!(sim.server().count_held("/b.png"), 1);
    assert!(!shell.view(0).waits_for_network());
    let mut buffers = FrameBuffers::new();
    let give_up = Instant::now() + LOAD_WAIT;
    loop {
        shell.receive_worker_replies();
        buffers.draw(&mut shell);
        deliver(&mut shell, &mut sim);
        let view = shell.view(0);
        if view.collect_picture_sizes().iter().all(|&size| size != 0) && view.count_pinned_path_bytes() == 0 {
            break;
        }
        assert!(Instant::now() < give_up, "every picture arrives");
        thread::sleep(LOAD_POLL_WAIT);
    }
    buffers.draw(&mut shell);
    assert!(shell.view(0).copied_path_bytes() <= PNG.len());
    assert_eq!(sim.server().count_handler_runs("/b.png"), 2);
    assert_eq!(sim.server().count_handler_runs("/c.png"), 2);
}

// Catches a decode delivered by its entry without a check of its View, which lands on another View that shows the same
// bytes, a decode of a View that ended that asks for a frame, and a reply that a View does not take whose levels stay
// counted.
#[test]
fn a_decode_reaches_only_the_view_of_its_serial() {
    let view = open_picture_view(PNG);
    let picture = view.find_encoded_picture();
    let serial = view.serial();
    let mut shell = Shell::new(view);
    let counted = Arc::new(());
    let reply = |view_serial, generation| DecodeReply {
        view_serial,
        id: EncodedId {
            generation,
            ..picture.id
        },
        result: DecodeResult::Levels(
            (decode_levels(PNG, parse_header(PNG).unwrap(), 0)).map(|levels| DecodedLevels {
                budget_guard: Some(Box::new(Arc::clone(&counted))),
                ..levels
            }),
        ),
    };
    let generation = picture.id.generation;
    assert!(!shell.deliver_decode(reply(serial + 1, generation)));
    assert!(!shell.deliver_decode(reply(serial, generation + 1)));
    assert_eq!(Arc::strong_count(&counted), 1);
    assert!(shell.deliver_decode(reply(serial, generation)));
    assert_eq!(Arc::strong_count(&counted), 2);
}

// Catches a character key or IME commit acting on the old frame before releasing a hold that focuses a text field, or bare
// `Shift`, address-bar input, popover-closing `Escape`, or `Ime::Disabled` releasing the hold prematurely
#[test]
fn a_letter_or_a_commit_of_the_ime_puts_a_held_frame_on_screen_and_lands_in_the_field_it_focuses() {
    let files = GuestFiles::write("held_release", 1);
    let mut shell = open_holding_shell(&files);
    shell.open_popover = Some(ShellPopover::Menu);
    assert!(!shell.ready_view_for_key(0, &Key::Named(NamedKey::Escape)));
    shell.open_popover = None;
    assert!(!shell.ready_view_for_key(0, &Key::Named(NamedKey::Shift)));
    shell.apply_ime(&Ime::Disabled);
    shell.focus_address();
    assert!(!shell.ready_view_for_key(0, &Key::Character("x".into())));
    shell.apply_ime(&Ime::Commit("x".to_owned()));
    shell.close_address_edit();
    assert!(shell.view(0).find_hold_until_us().is_some());
    assert_eq!(shell.view(0).format_title(), "Shown");
    let read_field = |shell: &Shell| {
        let field = shell.view(0).input.field_edit.as_ref();
        field.map(|field| (field.id, field.edit.text().to_owned()))
    };
    assert_eq!(read_field(&shell), None);
    let asks_no_focus = build_holding_frame_image(&build_held_field_frame(), "Held", 0, 0);
    shell.view_mut(0).replace_guest_instance(&asks_no_focus);

    assert!(shell.ready_view_for_key(0, &Key::Character("x".into())));
    assert_eq!(shell.view(0).find_hold_until_us(), None);
    assert_eq!(shell.view(0).format_title(), "Held");
    assert_eq!(read_field(&shell), Some((HELD_FIELD, String::new())));

    let mut shell = open_holding_shell(&files);
    shell.view_mut(0).replace_guest_instance(&asks_no_focus);
    assert!(shell.apply_ime(&Ime::Commit("x".to_owned())));
    assert_eq!(shell.view(0).find_hold_until_us(), None);
    assert_eq!(read_field(&shell), Some((HELD_FIELD, "x".to_owned())));
}

// Catches `collect_redraw_times` omitting the expiration deadline of an active frame hold
#[test]
fn the_redraw_times_of_the_tab_hold_the_end_of_a_hold() {
    let files = GuestFiles::write("held_wake", 1);
    let shell = open_holding_shell(&files);
    let until_us = shell.view(0).find_hold_until_us().unwrap();
    assert!(shell.collect_redraw_times().any(|at_us| at_us == until_us));
}

// Catches a key press re-running a faulted held guest or dispatching against a dropped instance after a failed reload
#[test]
fn a_key_after_a_stop_or_a_failed_reload_leaves_the_held_guest_alone() {
    let files = GuestFiles::write("held_stop", 1);
    let mut shell = open_holding_shell(&files);
    shell.view_mut(0).replace_guest_instance(&build_panic_image());
    let view_rect = shell.calculate_view_rects()[0];
    shell.render_view(0, view_rect, false);
    assert!(!shell.view(0).is_running());
    assert!(!shell.ready_view_for_key(0, &Key::Character("x".into())));
    assert_eq!(shell.view(0).element_count(), 2);

    let mut shell = open_holding_shell(&files);
    fs::write(&files.paths[0], b"not a nak").unwrap();
    let active = shell.active;
    let view = &mut shell.tabs[active].views[0];
    assert!(!view.reload(&shell.net, &mut shell.pins));
    assert!(!shell.ready_view_for_key(0, &Key::Character("x".into())));
}

// Catches `ready_view_for_key` adopting an in-flight response that ends a hold without solving the new frame for hit tests
#[test]
fn a_key_that_waits_for_the_answer_of_a_hold_acts_on_the_solved_new_frame() {
    let files = GuestFiles::write("held_answer", 1);
    let mut shell = open_holding_shell(&files);
    let answered = build_static_frame_image(&build_held_field_frame(), "Answered");
    shell.view_mut(0).replace_guest_instance(&answered);
    let view_rect = shell.calculate_view_rects()[0];
    let context = shell.build_frame_context(0, view_rect, false, 0);
    let job = shell.dispatch_view_job(0, context, false);
    shell.workers.send_job(job.expect("a guest View hands out a job"));
    assert!(shell.ready_view_for_key(0, &Key::Named(NamedKey::ArrowRight)));
    let view = shell.view(0);
    assert_eq!(view.format_title(), "Answered");
    assert_eq!(view.solver().count_solved_nodes(), view.element_count());
}

// Catches adopting a held frame setting `has_adopted_job` when the on-screen frame stayed unchanged
#[test]
fn a_held_adoption_leaves_the_render_deadline_as_it_was() {
    let files = GuestFiles::write("held_deadline", 1);
    let mut shell = open_holding_shell(&files);
    shell.has_adopted_job = false;
    let view_rect = shell.calculate_view_rects()[0];
    shell.render_view(0, view_rect, false);
    assert!(shell.view(0).find_hold_until_us().is_some());
    assert!(!shell.has_adopted_job);
}

// Catches a hide and a show before a hidden frame that arm the hold again, so the next press starts a second hold and the
// frame from before the first one stays on screen past its end
#[test]
fn a_hide_and_a_show_before_a_hidden_frame_keep_the_hold_that_runs() {
    let files = GuestFiles::write("held_hide", 1);
    let mut shell = open_holding_shell(&files);
    let until_us = shell.view(0).find_hold_until_us().unwrap();
    shell.is_window_hidden = true;
    shell.update_visibility();
    assert_eq!(shell.view(0).find_hold_until_us(), None);
    shell.is_window_hidden = false;
    shell.update_visibility();
    shell.view_mut(0).input.pending_click = Some(HELD_FIELD);
    FrameBuffers::new().draw(&mut shell);
    wait_for_arrivals(&mut shell);
    assert_eq!(shell.view(0).find_hold_until_us(), Some(until_us));
    assert_eq!(shell.view(0).format_title(), "Shown");
}

// Catches a held frame that asks to scroll an element into sight and skips Pass 0, so the walk reads the watches and boxes
// of an older frame, and a frame whose requests reach the network twice
#[test]
fn a_frame_that_scrolls_an_element_into_sight_reaches_the_screen_with_its_requests_once() {
    const ROW: u64 = 77;
    let sqes = |path, heap| {
        vec![
            Sqe {
                path_offset: path,
                path_len: 2,
                recv_offset: heap,
                ..build_request(OP_QUERY, 1)
            },
            Sqe {
                user_data: ROW,
                op: OP_SCROLL_INTO_VIEW,
                ..Sqe::default()
            },
        ]
    };
    let shown = build_flagged_requesting_frame_image(b"/q", 0, sqes);
    let held = build_flagged_requesting_frame_image(b"/q", FRAME_OUTPUT_HOLD, sqes);
    let directory = env::temp_dir().join(format!("nak-held-scroll-{}", process::id()));
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("scroll.nak");
    fs::write(&path, &shown).unwrap();
    let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    let (client, sent) = build_recording_client();
    view.attach_test_origin(client);
    let mut shell = Shell::new(view);
    shell.render_opening_frame(1280, 800);
    let ticket = sent.collect().calls[0].0;
    assert!(shell.view_mut(0).complete_call(ticket, CallResult::default()));
    shell.view_mut(0).replace_guest_instance(&held);
    shell.view_mut(0).input.scrolls.clear_target();
    let view_rect = shell.calculate_view_rects()[0];
    let context = shell.build_frame_context(0, view_rect, false, ROW);
    let job = shell.dispatch_view_job(0, context, false).unwrap();
    let job = shell.view_mut(0).run_inline_job(job);
    shell.adopt_view_job(0, job);
    let view = shell.view(0);
    assert!(view.is_running());
    assert_eq!(view.find_hold_until_us(), None);
    let scroll = view.scroll_target();
    assert!(
        matches!(scroll, Some(ScrollTarget::Element { id: ROW, .. })),
        "{scroll:?}"
    );
    assert_eq!(sent.collect().calls.len(), 1);
    assert_eq!(view.guest().unwrap().requests().rows().len(), 2);
    fs::remove_dir_all(&directory).unwrap();
}

// Catches a frame of a timer or an answer that starts a hold while the person did nothing, a key the input region took
// that does not let its frame and the next one hold, and a window of frames that outlives the frame after the input
#[test]
fn only_a_frame_with_an_input_of_the_person_and_the_frame_after_it_start_a_hold() {
    let files = GuestFiles::write("hold_trigger", 1);
    let frame = build_held_field_frame();
    fs::write(&files.paths[0], build_static_frame_image(&frame, "Shown")).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let shown = build_static_frame_image(&frame, "Shown");
    let held = build_holding_frame_image(&frame, "Held", 0, 0);
    let render = |shell: &mut Shell, image: &[u8]| {
        shell.view_mut(0).replace_guest_instance(image);
        let view_rect = shell.calculate_view_rects()[0];
        shell.render_view(0, view_rect, false);
        shell.view(0).find_hold_until_us().is_some()
    };
    assert!(!render(&mut shell, &held));
    assert_eq!(shell.view(0).format_title(), "Held");
    for frames_after_key in [1, 2] {
        assert!(!render(&mut shell, &shown));
        let queue = &mut shell.view_mut(0).input.queue;
        assert!(queue.press_key(0x04, 'a'.into(), false, 0));
        assert!(!render(&mut shell, &shown));
        for _ in 1..frames_after_key {
            assert!(!render(&mut shell, &shown));
        }
        assert_eq!(render(&mut shell, &held), frames_after_key == 1);
        shell.view_mut(0).release_hold();
    }
}

/// A shell whose loads go to an idle client, so a command that leaves comes back on the returned channel as an error.
// Catches app mode that keeps a shortcut of the shell, the keys of the dividers, the window bar, a View bar that the
// setting to always show it or a zoom step brings up, the name of nak in the title, and a View that leaves part of the
// window
#[test]
fn app_mode_draws_the_app_over_the_whole_window_and_leaves_the_keys_of_the_shell_to_it() {
    let dir = TempDir::create("shell-app-mode-window");
    let path = dir.path.join("hello.nak");
    fs::write(&path, pack_guest("hello", &TEST_KEY)).unwrap();
    let mut shell = Shell::new(View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.lock_to_app();
    shell.settings.values.always_shows_address_bar = true;
    shell.render_opening_frame(1280, 800);
    shell.zoom_view(0, 150);
    assert!(shell.view(0).bar_reveal == BarReveal::None);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert_eq!(
        shell.calculate_view_rects()[0],
        ClipRect::from_viewport(0, 0, 1280, 800)
    );
    assert!(find_shell_index(&shell, NEW_TAB).is_none());
    assert!(find_shell_index(&shell, VIEW_BAR).is_none());
    let mut title = String::new();
    shell.write_window_title(&mut title);
    assert_eq!(title, shell.active_view().format_title());
    let off = [
        ShellAction::Reload,
        ShellAction::CycleTab { is_backward: false },
        ShellAction::OpenInNewTab,
        ShellAction::OpenInNewView,
        ShellAction::Split,
        ShellAction::PreviousSplit,
        ShellAction::SelectView(1),
        ShellAction::NewView,
        ShellAction::CycleView { is_backward: false },
        ShellAction::NewTab,
        ShellAction::CloseTab,
        ShellAction::CloseView,
        ShellAction::FocusAddress,
    ];
    assert!(off.into_iter().all(|action| shell.find_action_id(action).is_none()));
    let kept = [ShellAction::Back, ShellAction::Forward, ShellAction::DevTools];
    assert!(kept.into_iter().all(|action| shell.find_action_id(action).is_some()));
    shell.record_modifiers(ModifiersState::ALT | ModifiersState::SHIFT);
    let left = PhysicalKey::Code(KeyCode::ArrowLeft);
    assert_eq!(shell.apply_divider_key(left, false, Instant::now()), None);
}

// Catches app mode that refuses a link inside its app, follows a link to another app of its folder, opens a link in a
// background tab or a dropped file, a Leave that closes the window over an earlier page of the app, and a Leave that
// opens the home page of nak in the window of the app
#[test]
fn app_mode_keeps_the_window_on_its_app_and_writes_why_a_link_stayed() {
    let dir = TempDir::create("shell-app-mode-lock");
    let hello = pack_guest("hello", &TEST_KEY);
    fs::write(dir.path.join("index.nak"), &hello).unwrap();
    fs::write(dir.path.join("blog.nak"), &hello).unwrap();
    let mut shell = Shell::open_local(|net| View::open_folder(&dir.path, ROOT_ROUTE, net)).unwrap();
    shell.lock_to_app();
    shell.render_opening_frame(1280, 800);
    let serial = shell.view(0).serial();
    shell.follow_link_target(0, Ok("/about".to_owned()), LinkOpening::Here, 1280, 800);
    assert_eq!(read_folder_route(&shell), "/about");
    shell.follow_link_target(0, Ok("/blog".to_owned()), LinkOpening::Here, 1280, 800);
    shell.follow_link_target(0, Ok("/".to_owned()), LinkOpening::BackgroundTab, 1280, 800);
    shell.open_dropped_file(&dir.path.join("blog.nak"), 1280, 800);
    assert_eq!(shell.view(0).serial(), serial);
    assert_eq!(shell.view(0).guest().map(Guest::slug), Some(""));
    assert_eq!(read_folder_route(&shell), "/about");
    assert_eq!((shell.tabs.len(), shell.tab().views.len()), (1, 1));
    let lines = shell.view(0).console().lines();
    let refused = (lines.iter())
        .filter(|line| line.text == APP_MODE_REFUSAL_LINE)
        .map(|line| u64::from(line.count))
        .sum::<u64>();
    assert_eq!(refused, 2, "{lines:?}");
    shell.navigate(0, Navigation::Leave, 1280, 800);
    assert!(!shell.exit_requested);
    assert_eq!(read_folder_route(&shell), ROOT_ROUTE);
    let serial = shell.view(0).serial();
    shell.navigate(0, Navigation::Leave, 1280, 800);
    assert!(shell.exit_requested);
    assert_eq!(shell.view(0).serial(), serial);
}

// Catches `--app` on a folder without a root app, which would lock the window on a list of apps whose rows all fail
#[test]
fn app_mode_on_a_folder_without_a_root_app_fails_as_a_load() {
    let dir = TempDir::create("shell-app-mode-catalog");
    fs::write(dir.path.join("chat.nak"), pack_guest("hello", &TEST_KEY)).unwrap();
    let mut shell = Shell::open_local(|net| View::open_folder(&dir.path, ROOT_ROUTE, net)).unwrap();
    assert!(shell.view(0).catalog().is_some());
    shell.lock_to_app();
    assert!(shell.view(0).catalog().is_none());
    assert!(shell.view(0).is_status_page());
}

// Catches a declaration of app mode in the manifest that the View of the file does not read, and a taskbar id that
// differs between two copies of one app or matches the same app signed by another publisher
#[test]
fn a_file_reads_its_declaration_of_app_mode_and_one_app_keeps_one_taskbar_id() {
    let dir = TempDir::create("shell-app-mode-declaration");
    let net = build_idle_client();
    let open = |name: &str, image: Vec<u8>| {
        let path = dir.path.join(name);
        fs::write(&path, image).unwrap();
        let mut view = View::open_file(&path, ROOT_ROUTE, &net).unwrap();
        view.lock_to_app();
        view
    };
    let find_id = |view: &View| view.find_taskbar_app().map(|app| app.id);
    let declared = open("declared.nak", pack_guest("app_mode", &TEST_KEY));
    let copy = open("copy.nak", pack_guest("app_mode", &TEST_KEY));
    let other = open("other.nak", pack_guest("app_mode", &OTHER_SIGNING_KEY));
    let plain = open("plain.nak", pack_guest("hello", &TEST_KEY));
    assert!(declared.prefers_app_mode());
    assert!(!plain.prefers_app_mode());
    assert!(find_id(&declared).is_some());
    assert_eq!(find_id(&declared), find_id(&copy));
    assert_ne!(find_id(&declared), find_id(&other));
}

// Catches a load without a spinner in the View bar of a tab, a spinner of a window in app mode before its delay, one
// that the clock of the Host does not step or wake for its next step, and one that stays once the load ends
#[test]
fn a_load_shows_a_spinner_that_steps_on_the_clock_and_app_mode_shows_it_after_a_delay() {
    let (mut shell, loads) = open_answered_shell();
    shell.render_opening_frame(1280, 800);
    open_through_bar(&mut shell, "nak://example.org/app");
    assert!(loads.answer(&mut shell, Ok("app")));
    follow(&mut shell, "nak://example.org/app/next");
    let started_at = shell.view(0).find_load_started_at().expect("the link loads");
    let mut buffers = FrameBuffers::new();
    shell.advance_deadlines(started_at);
    buffers.draw(&mut shell);
    assert!(find_shell_index(&shell, item_id(SPINNER_ID_NAME, 0)).is_some());

    shell.lock_to_app();
    shell.advance_deadlines(started_at + Duration::from_millis(150));
    buffers.draw(&mut shell);
    assert!(find_shell_index(&shell, LOADING_PILL).is_none());
    assert!(shell.advance_deadlines(started_at + Duration::from_millis(250)));
    buffers.draw(&mut shell);
    assert!(find_shell_index(&shell, LOADING_PILL).is_some());
    let next_step = started_at + Duration::from_millis(300);
    assert!(shell.find_next_deadline().is_some_and(|deadline| deadline <= next_step));
    assert!(shell.advance_deadlines(next_step));
    assert!(!shell.advance_deadlines(next_step + Duration::from_millis(50)));

    assert!(loads.answer(&mut shell, Ok("app")));
    buffers.draw(&mut shell);
    assert!(find_shell_index(&shell, LOADING_PILL).is_none());
}

// Catches a hint of the capture in app mode that stays past its opening seconds or opens again at a later capture, one
// that a short press of Esc brings up, one that a hold past the floor leaves hidden or that goes with the release of
// the key, a change of the hint that the clock does not wake for, and a wake for the hint in a window with its bars
#[test]
fn the_capture_hint_of_app_mode_shows_at_the_first_capture_and_on_a_held_escape() {
    let files = GuestFiles::write("capture_pill", 1);
    let mut shell = open_workspace_guest(&files, "keys");
    shell.lock_to_app();
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    click_at(&mut shell, &mut buffers, 640, 400);
    let has_pill = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        buffers.draw(shell);
        find_shell_index(shell, CAPTURE_PILL).is_some()
    };
    let opening_end = shell.capture().unwrap().hint_until.unwrap();
    shell.advance_deadlines(opening_end - Duration::from_millis(1));
    assert!(has_pill(&mut shell, &mut buffers));
    assert_eq!(shell.find_next_deadline(), Some(opening_end));
    assert!(shell.advance_deadlines(opening_end));
    assert!(!has_pill(&mut shell, &mut buffers));

    let tap = opening_end + Duration::from_secs(1);
    apply_key_at(&mut shell, KeyCode::Escape, true, tap);
    let tap_end = tap + Duration::from_millis(199);
    shell.advance_deadlines(tap_end);
    assert!(!has_pill(&mut shell, &mut buffers));
    apply_key_at(&mut shell, KeyCode::Escape, false, tap_end);
    assert!(!has_pill(&mut shell, &mut buffers));

    let hold = tap + Duration::from_secs(1);
    apply_key_at(&mut shell, KeyCode::Escape, true, hold);
    let floor = hold + Duration::from_millis(200);
    assert_eq!(shell.find_next_deadline(), Some(floor));
    assert!(shell.advance_deadlines(floor));
    assert!(has_pill(&mut shell, &mut buffers));
    let release = hold + Duration::from_millis(300);
    apply_key_at(&mut shell, KeyCode::Escape, false, release);
    let linger_end = release + Duration::from_secs(2);
    shell.advance_deadlines(linger_end - Duration::from_millis(1));
    assert!(has_pill(&mut shell, &mut buffers));
    assert_eq!(shell.find_next_deadline(), Some(linger_end));
    assert!(shell.advance_deadlines(linger_end));
    assert!(!has_pill(&mut shell, &mut buffers));
    assert!(shell.capture().is_some());

    assert!(shell.apply_focus_loss());
    buffers.draw(&mut shell);
    click_at(&mut shell, &mut buffers, 640, 400);
    assert_eq!(shell.capture().unwrap().hint_until, None);
    assert!(!has_pill(&mut shell, &mut buffers));

    let shell = open_captured_keys(&files, &mut buffers);
    assert!(shell.collect_capture_hint_changes().next().is_none());
}

fn open_idle_shell(dir: Option<&TempDir>) -> (Shell, Receiver<NetEvent>) {
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let (results, loads) = mpsc::channel();
    shell.net = NetClient::idle(results, shell.clone_wake());
    shell.pins = dir.map_or_else(build_memory_pins, open_store);
    (shell, loads)
}

fn open_failed_load(shell: &mut Shell, loads: &Receiver<NetEvent>) {
    let mut view = View::open_remote(parse_public_remote(), &shell.net, &mut shell.pins);
    loads.try_recv().expect("the load leaves");
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut shell.pins, false);
    shell.tabs[0].views[0] = view;
    shell.render_opening_frame(1280, 800);
}

fn press_pin_failure_button(shell: &mut Shell, action: PinFailureAction) {
    let id = find_pin_failure_button(shell.view(0), action).expect("the page shows the button");
    shell.view_mut(0).show_keyboard_focus(id);
    assert!(shell.press_keyboard_focus(1280, 800));
}

/// The loads that left an idle client, and the channel `apply_loads` reads the answers from.
struct AnsweredLoads {
    left: Receiver<NetEvent>,
    answers: Sender<NetEvent>,
}

impl AnsweredLoads {
    /// Answers the oldest load that left with the app `slug` or with an error, puts an app that runs behind the page on
    /// screen at its first frame, and returns what `apply_loads` returns.
    fn answer(&self, shell: &mut Shell, outcome: Result<&str, LoadError>) -> bool {
        let ticket = self.left.try_recv().expect("a load left").ticket;
        let publisher = nak_pack::derive_pubkey(&TEST_KEY);
        let outcome = outcome.map(|slug| build_fetched(publisher, slug));
        let kind = NetEventKind::Load(outcome);
        self.answers.send(NetEvent { ticket, kind }).unwrap();
        let mut applied = shell.apply_loads(1280, 800) != AppliedLoads::Unchanged;
        for _ in 0..MAX_STAGED_JOBS {
            let views = &shell.tab().views;
            if views.iter().all(|view| view.staged().is_none()) {
                return applied;
            }
            if views.iter().any(View::is_staged_commit_due) {
                applied |= shell.receive_worker_replies();
            } else {
                let job = (shell.workers)
                    .receive_job(false)
                    .expect("a worker returns the frame of the app");
                shell.deliver_job(job);
            }
        }
        panic!("the app behind the page reaches the screen");
    }
}

fn open_answered_shell() -> (Shell, AnsweredLoads) {
    let (mut shell, left) = open_idle_shell(None);
    let (answers, held) = mpsc::channel();
    shell.loads = held;
    (shell, AnsweredLoads { left, answers })
}

fn open_through_bar(shell: &mut Shell, text: &str) {
    let address = shell.resolve_bar_text(text).unwrap().unwrap();
    shell.navigate(0, Navigation::Open(address), 1280, 800);
}

fn type_into_bar(shell: &mut Shell, text: &str) {
    shell.mode = Mode::EditingAddress {
        edit: TextEdit::new(text, usize::MAX, false, false),
        is_dragging: false,
    };
}

fn follow(shell: &mut Shell, text: &str) {
    let address = GuestAddress::Remote(RemoteAddress::parse(text).unwrap());
    shell.navigate(0, Navigation::Follow(address), 1280, 800);
}

/// The path of the same file in a form the rules of the bar refuse, as a share is, without a test that reaches a share.
fn build_refused_path(path: &Path) -> PathBuf {
    if cfg!(windows) {
        fs::canonicalize(path).unwrap()
    } else {
        PathBuf::from(format!("/{}", path.display()))
    }
}

/// A local guest with two links of the Host to `/gallery`, a link of the guest, a card link with a button inside it and
/// `layers` after them, which asks for the focus of `focus_id` in every frame.
fn open_link_guest(files: &GuestFiles, focus_id: u64, layers: &[UiElement]) -> Shell {
    open_link_guest_to(files, LINK_TARGET, LINK_TARGET.len(), focus_id, layers)
}

fn open_link_guest_to(
    files: &GuestFiles,
    target: &str,
    second_target_len: usize,
    focus_id: u64,
    layers: &[UiElement],
) -> Shell {
    let text = |id, role, parent_index, ext_index| UiElement {
        id,
        parent_index,
        role,
        text_len: target.len() as u32,
        ext_index,
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    // The padding keeps the links below the zone at the top of the View that reveals its bar
    let frame = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            padding: [200, 0, 0, 200],
            ..UiElement::default()
        },
        text(HOST_LINK, ROLE_LINK, 0, 1),
        text(SECOND_LINK, ROLE_LINK, 0, 5),
        text(GUEST_LINK, ROLE_LINK, 0, 0),
        UiElement {
            id: CARD_LINK,
            parent_index: 0,
            layout_flags: CONTAINER_COL,
            role: ROLE_LINK,
            ext_index: 1,
            a11y_flags: A11Y_TAKES_POINTER,
            ..UiElement::default()
        },
        text(CARD_BUTTON, ROLE_BUTTON, 4, 0),
    ];
    let frame = [&frame[..], layers].concat();
    let records = [
        [EXT_MORE, EXT_LINK, TITLE_ADDRESS, target.len() as u32],
        [EXT_MORE, EXT_LINK, TITLE_ADDRESS, second_target_len as u32],
    ];
    let image = build_focusing_frame_image(&frame, target, records.as_flattened(), focus_id);
    fs::write(&files.paths[0], image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    shell
}

// The step of the window loop that opens the address a link asked for, without a token of xdg-activation
fn open_asked_external(shell: &mut Shell) {
    if shell.mark_pending_external_asked() {
        shell.open_pending_external(None);
    }
}

fn record_pointer_at(shell: &mut Shell, [x, y]: [i32; 2]) -> bool {
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)))
}

fn move_to_view_element(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64) {
    let [x, y] = bring_view_element_into_view(shell, buffers, id, [1280, 800]);
    shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
    buffers.draw(shell);
}

fn press_link_element(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64, button: MouseButton) {
    move_to_view_element(shell, buffers, id);
    shell.apply_mouse_button(button, true, Instant::now(), 1280, 800);
}

fn open_navigating_input_guest(files: &GuestFiles) -> Shell {
    let frame = [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            padding: [200, 0, 0, 200],
            ..UiElement::default()
        },
        UiElement {
            id: NAVIGATING_FIELD,
            parent_index: 0,
            layout_flags: TEXT_INPUT_LEAF,
            width: 200,
            height: 32,
            ..UiElement::default()
        },
        UiElement {
            id: NAVIGATING_BUTTON,
            parent_index: 0,
            role: ROLE_BUTTON,
            width: 100,
            height: 32,
            a11y_flags: A11Y_TAKES_POINTER,
            ..UiElement::default()
        },
    ];
    let image = build_navigating_input_image(&frame, b"/edited", b"/clicked");
    fs::write(&files.paths[0], image).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    shell
}

fn read_entry_route(shell: &Shell, delta: isize) -> Option<&str> {
    match &shell.view(0).history().peek(delta)?.address {
        ViewAddress::Guest(GuestAddress::File { route, .. }) => Some(route),
        _ => None,
    }
}

fn read_folder_route(shell: &Shell) -> &str {
    match shell.view(0).guest().map(Guest::address) {
        Some(GuestAddress::Folder { route, .. }) => route,
        address => panic!("a folder app runs, and the View holds {address:?}"),
    }
}

fn read_file_route(shell: &Shell) -> &str {
    match shell.view(0).guest().unwrap().address() {
        GuestAddress::File { route, .. } => route,
        address => panic!("the guest is a local file, and its address is {address:?}"),
    }
}

fn follow_file_route(shell: &mut Shell, route: &str) {
    let GuestAddress::File { path, .. } = shell.view(0).guest().unwrap().address().clone() else {
        panic!("the guest is a local file");
    };
    let route = route.to_owned();
    shell.navigate(0, Navigation::Follow(GuestAddress::File { path, route }), 1280, 800);
}

fn open_catalog_shell(mut shell: Shell, view: View) -> (Shell, FrameBuffers) {
    shell.tabs[0].views[0] = view;
    shell.settings.values.always_shows_address_bar = true;
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    (shell, buffers)
}

/// A settings page over the data folder `dir`, whose loads go to an idle client, so a search does not leave the machine.
fn open_settings_shell(dir: &TempDir) -> (Shell, FrameBuffers) {
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    let (results, _) = mpsc::channel();
    shell.net = NetClient::idle(results, shell.clone_wake());
    shell.set_settings(read_temp_settings(dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    (shell, buffers)
}

fn type_search_url(shell: &mut Shell, buffers: &mut FrameBuffers, text: &str) {
    shell.focus_field(0, SEARCH_URL_FIELD);
    assert_eq!(read_field_edit_id(shell), Some(SEARCH_URL_FIELD));
    shell.apply_ime(&Ime::Commit(text.to_owned()));
    buffers.draw(shell);
    assert_eq!(read_field_edit_id(shell), Some(SEARCH_URL_FIELD));
    assert!(shell.settings.search_draft.is_some());
}

fn read_field_edit_id(shell: &Shell) -> Option<u64> {
    let field = shell.view(0).input.field_edit.as_ref();
    field.map(|field| field.id)
}

// The placeholder of a field is the one child it has
fn shows_placeholder(view: &View, id: u64) -> bool {
    let index = find_view_element(view, id);
    let elements = view.solver().elements();
    (elements.get(index + 1)).is_some_and(|next| next.parent_index == index as u32)
}

// Opens a Shell with a visible text-field frame and an active hold whose held frame requests focus on that field
fn open_holding_shell(files: &GuestFiles) -> Shell {
    let frame = build_held_field_frame();
    fs::write(&files.paths[0], build_waking_frame_image(&frame, "Shown", 1)).unwrap();
    let mut shell = Shell::new(View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let held = build_holding_frame_image(&frame, "Held", 0, HELD_FIELD);
    shell.view_mut(0).replace_guest_instance(&held);
    shell.view_mut(0).input.pending_click = Some(HELD_FIELD);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    buffers.draw(&mut shell);
    wait_for_arrivals(&mut shell);
    assert!(shell.view(0).find_hold_until_us().is_some());
    shell.view_mut(0).hold_until_released();
    shell
}

fn build_held_field_frame() -> [UiElement; 2] {
    let root = UiElement {
        parent_index: u32::MAX,
        width: 400,
        height: 300,
        ..UiElement::default()
    };
    let field = UiElement {
        id: HELD_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        width: 200,
        height: 30,
        ..UiElement::default()
    };
    [root, field]
}

fn open_first_run(program: &Path, home: &Path) -> Shell {
    let find = || find_data_dir(None, None, Some(program), Some(home)).unwrap();
    let mut settings = SettingsState::read(Settings::default(), Some(find()));
    settings.move_target = find_move_target(&find(), Some(program), Some(home));
    let install_dir = PathBuf::from("programs").join("nak");
    settings.first_run = Some(FirstRun::new(install_dir, build_home_data_dir(home), false));
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let (results, _) = mpsc::channel();
    shell.net = NetClient::idle(results, shell.clone_wake());
    shell.set_settings(settings);
    shell
}

fn open_held_data_dir(program: &Path, home: &Path) -> Shell {
    let data_dir = find_data_dir(None, None, Some(program), Some(home)).unwrap();
    let mut settings = SettingsState::read(Settings::default(), None);
    settings.held_data_dir = Some(HeldDataDir {
        move_target: find_move_target(&data_dir, Some(program), Some(home)),
        data_dir,
        signals: DataDirSignals {
            owner: FolderOwner::Person,
            has_mark_of_web: true,
            place: None,
        },
        first_run: None,
    });
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    let (results, _) = mpsc::channel();
    shell.net = NetClient::idle(results, shell.clone_wake());
    shell.set_settings(settings);
    let remote = RemoteAddress::parse("nak://127.0.0.1:1/hello").unwrap();
    shell.hold_address(remote);
    shell
}

// Catches a short path typed again over its open `.nak` that pushes a second history entry, and one that reloads the
// `.nak` while a file of the typed name sits beside it
#[test]
fn a_short_path_names_the_open_nak_only_while_no_file_of_that_name_exists() {
    let dir = env::temp_dir().join(format!("nak-same-entry-{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    let file = |name: &str| ViewAddress::Guest(GuestAddress::file(dir.join(name)));
    assert!(names_same_entry(&file("app"), &file("app.nak")));
    assert!(names_same_entry(&file("app.nak"), &file("app.nak")));
    fs::write(dir.join("app"), b"").unwrap();
    assert!(!names_same_entry(&file("app"), &file("app.nak")));
    fs::create_dir_all(dir.join("site")).unwrap();
    let folder = ViewAddress::Guest(GuestAddress::folder(dir.join("site")));
    assert!(!names_same_entry(&file("site"), &file("site.nak")));
    assert!(names_same_entry(&file("site"), &folder));
    fs::remove_dir_all(&dir).unwrap();
}

// Catches a link to a path of a folder that does not open and replaces the running app with a failure page, where the
// open of a local path keeps the View and shows the error above it
#[test]
fn a_folder_path_that_does_not_open_keeps_the_running_app_and_shows_its_error() {
    build_guests();
    let dir = TempDir::create("shell-folder-missing");
    let hello = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap();
    fs::write(dir.path.join("hello.nak"), &hello.image).unwrap();
    let mut shell = Shell::new(View::open_file(&dir.path.join("hello.nak"), ROOT_ROUTE, &build_idle_client()).unwrap());
    shell.render_opening_frame(1280, 800);
    let serial = shell.view(0).serial();
    let missing = GuestAddress::Folder {
        folder: dir.path.clone(),
        route: "/missing".to_owned(),
    };
    shell.navigate(0, Navigation::Follow(missing), 1280, 800);
    assert_eq!(shell.view(0).serial(), serial);
    assert!(shell.view(0).is_running());
    let error = shell.tab().open_error.as_ref().map_or("", OpenError::text);
    let expected = format!("{}: app was not found at this path", dir.path.display());
    assert!(error.contains(&expected), "{error}");
}

// Catches Enter on the address of a folder View that opens the root of the folder, where the bar of a local file
// restarts the app it runs
#[test]
fn enter_on_the_bar_of_a_folder_view_restarts_the_app_it_runs() {
    build_guests();
    let dir = TempDir::create("shell-folder-enter");
    let hello = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap();
    let requests = nak_pack::pack(&read_guest_elf("folder_requests"), &TEST_KEY).unwrap();
    fs::write(dir.path.join("index.nak"), &hello.image).unwrap();
    fs::write(dir.path.join("requests.nak"), &requests.image).unwrap();
    let mut shell = Shell::open_local(|net| View::open_folder(&dir.path, "/requests/items/7", net)).unwrap();
    shell.render_opening_frame(1280, 800);
    let serial = shell.view(0).serial();
    shell.focus_address();
    assert_eq!(shell.view(0).format_address(), dir.path.to_string_lossy());
    shell.open_address(1280, 800);
    assert!(shell.tab().open_error.is_none());
    assert_ne!(shell.view(0).serial(), serial);
    let guest = shell.view(0).guest().expect("the app runs again");
    assert_eq!(guest.slug(), "requests");
    assert_eq!(
        guest.address(),
        &GuestAddress::folder(dir.path.clone())
            .with_folder_route("requests", ROOT_ROUTE)
            .unwrap()
    );
}

// Catches a link inside a folder that verifies the app file of its path to decide whether the running app takes it,
// where the names of the files decide and the load that follows skips a file that does not verify
#[test]
fn a_link_to_an_app_file_of_a_folder_loads_by_its_name_and_the_load_skips_a_file_that_does_not_verify() {
    build_guests();
    let dir = TempDir::create("shell-folder-link");
    let hello = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap();
    fs::write(dir.path.join("index.nak"), &hello.image).unwrap();
    fs::write(dir.path.join("blog.nak"), b"not a nak").unwrap();
    let mut shell = Shell::open_local(|net| View::open_folder(&dir.path, ROOT_ROUTE, net)).unwrap();
    shell.render_opening_frame(1280, 800);
    let serial = shell.view(0).serial();
    let blog = GuestAddress::Folder {
        folder: dir.path.clone(),
        route: "/blog".to_owned(),
    };
    shell.navigate(0, Navigation::Follow(blog), 1280, 800);
    assert_ne!(shell.view(0).serial(), serial, "a file of the name of the path loads");
    assert_eq!(shell.view(0).guest().map(Guest::slug), Some(""));
    let lines = shell.view(0).console().lines();
    assert!(
        lines.iter().any(|line| line.text.starts_with("Skipped blog.nak (")),
        "{lines:?}"
    );
}

mod bundle_app;
mod context_menu;
mod documents;
mod folders;
mod pages;
mod publisher_lifecycle;
mod route_prefetch;
mod server_reload;
mod sites;
mod tags;
mod themes;
mod update_lifecycle;
