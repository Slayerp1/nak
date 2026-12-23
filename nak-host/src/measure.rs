use std::env;
use std::hint::black_box;
use std::ops::Range;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use ash::vk;

use crate::encoded_images::EncodedImages;
use crate::glyphs::HostFonts;
use crate::gpu_primitive::{GpuPrimitive, PRIM_KIND_IMAGE};
use crate::input_region::{InputQueue, calculate_max_inserted, write_input_region};
use crate::layout::tests::{HostFrame, TestArena, build_host_frame, scroll_root};
use crate::layout::{AppColors, CapturedFrame, ClipRect, LayoutSolver, SqeList};
use crate::net::RemoteAddress;
use crate::net::test_support::build_idle_client;
use crate::os::startup::StartupTimer;
use crate::pins::KeyStatus;
use crate::pipeline::{GPU_VARIABLE, read_guest_elf};
use crate::renderer::{
    ImageKey, ImageSource, ImageTable, MAX_KEPT_BYTES, NEW_IMAGES_PER_FRAME, RING_SLOT_BYTES, VulkanBase,
};
use crate::sandbox::test_support::{
    TEST_KEY, counted_loop_image, read_doom_image, set_heap_size, signed_image, test_header,
};
use crate::sandbox::{MAX_FRAME_INSTRUCTIONS, NakInstance, verify_nak};
use crate::scroll::{HORIZONTAL, ScrollStates, Scrollbar, VERTICAL};
use crate::text_edit::TextEdit;
use crate::theme::MOCHA;
use crate::view::tests::create_test_instance;
use crate::view::{FrameTimings, GuestAddress, View};
use nak_abi::element::{
    CONTAINER_COL, CONTAINER_ROW, CONTAINER_TABLE, DIR_AUTO, HEADING_LEVEL_SHIFT, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y,
    PLACEMENT_SHIFT, PLACEMENT_STICKY_X, PLACEMENT_STICKY_Y, ROLE_LINK, UiElement,
};
use nak_abi::frame::{FRAME_ELEMENTS_OFFSET, FRAME_INPUT_TEXT_EDITED, FrameContext, TextSplice};
use nak_abi::nak_file::{NakHeader, SectionLayout};
use nak_ui::{ElementSink, Style, TextSpliceInput, Ui, id, item_id};

const SAMPLES_VARIABLE: &str = "NAK_MEASURE_SAMPLES";
const PASTED_LINE: &str = "the quick brown fox jumps over the lazy dog 0123456789\n";
const ROOT_ROUTE: &str = "/";
const DEFAULT_SAMPLES: usize = 10;
const MEASURED_HELLO_VERIFICATIONS: u64 = 100;
const MEASURED_LARGE_VERIFICATIONS: u64 = 10;
const CACHE_ADDRESS: &str = "nak://127.0.0.1:9/";
const MEASURED_CACHE_KEEPS: u64 = 10;
const LARGE_RODATA_BYTES: u32 = 4 * 1024 * 1024;
const LARGE_DATA_BYTES: u32 = 200 * 1024;
const DASHBOARD_CARDS: u64 = 10_000;
const VIEW_W: i32 = 1280;
const NARROW_VIEW_W: i32 = 900;
const VIEW_H: i32 = 800;
const VIEWPORT: [u16; 2] = [VIEW_W as u16, VIEW_H as u16];
const DASHBOARD_SCROLLED_SHARE: i32 = 2;
const POINTERS_OUTSIDE: [[i32; 2]; 2] = [[-1, -1]; 2];
const POINTERS_OVER_TWO_CARDS: [[i32; 2]; 2] = [[126, 100], [358, 100]];
const POINTER_OUTSIDE: [i32; 2] = [-1, -1];
const OPEN_ID_NAME: &str = "open";
const MEASURED_DASHBOARD_FRAMES: u64 = 10;
const MEASURED_SHOWCASE_FRAMES: u64 = 1000;
const PARAGRAPH_PAGE_BYTES: usize = 1 << 20;
const PARAGRAPH_FONT_PX: u16 = 16;
const CODE_BLOCKS: u32 = 200;
const CODE_BLOCK_LINES: usize = 40;
const CODE_BLOCK_W: u16 = 600;
const HIT_TEST_POINTS: u64 = 1000;
const MEASURED_DRAG_MOVES: u64 = 100;
const PARAGRAPH_SENTENCE: &str =
    "A page of words wraps into lines at the window width, and every line gets measured again on resize. ";
const SCROLL_LISTS: u32 = 200;
const ROWS_PER_LIST: usize = 50;
const LIST_ID_NAME: &str = "list";
const LIST_W: u16 = 600;
const LIST_BOX_H: u16 = 300;
const LIST_ROW_H: u16 = 40;
const LIST_ROW_BG: u32 = 0x2020_20FF;
const SCROLLED_LIST_AT: u32 = 1;
const LIST_SCROLL_PX: i32 = 100;
const TABLE_ROWS: usize = 1000;
const TABLE_COLUMNS: usize = 12;
const TABLE_CELL_W: u16 = 160;
const TABLE_CELL_H: u16 = 32;
const TABLE_ID_NAME: &str = "table";
const TABLE_SCROLLS_PX: [[i32; 2]; 2] = [[480, 3200], [520, 3240]];
const LONG_TABLE_ROWS: usize = 10_000;
const LONG_TABLE_COLUMNS: usize = 5;
const TEXT_TABLE_ROWS: usize = PARAGRAPH_PAGE_BYTES / (5 * PARAGRAPH_SENTENCE.len());
const PLAIN_CELL: [&str; LONG_TABLE_COLUMNS] = ["nak_host", "layout.rs", "0.2 ms", "a few words", "ready"];
const LONG_LIST_ROWS: usize = 10_000;
const LONG_LIST_BOX_H: u16 = 600;
const LONG_LIST_ID_NAME: &str = "long_list";
const LONG_LIST_ROW_ID_NAME: &str = "long_list_row";
const LONG_LIST_SCROLL_PX: i32 = 200_000;
const PREPENDED_ROWS: usize = 10;
const PAGE_BLOCK_H: u16 = 2000;
const PAGE_SCROLL_TO_LIST_PX: i32 = 1900;
const PAGE_SCROLLS_PAST_LIST_TOP_PX: [i32; 2] = [2300, 2340];
const VIRTUAL_BOX_ID_NAME: &str = "virtual_box";
const VIRTUAL_LIST_ID_NAME: &str = "virtual_list";
const VIRTUAL_WRITTEN_ROWS: u32 = 60;
const VIRTUAL_FIRST_ROWS: [u32; 2] = [1000, 1010];
const VIRTUAL_ROW_ESTIMATE: u32 = 44;
const VIRTUAL_BELOW_PX: u16 = 40_000;
const VIRTUAL_SCROLLS_PX: [i32; 2] = [44_600, 44_640];
const VIRTUAL_RANGE_SCROLL_PX: i32 = 44_800;
const OTHER_NO_POINTER: i32 = -2;
const VIEW_PRIMITIVES: usize = RING_SLOT_BYTES / size_of::<GpuPrimitive>();
const DRAW_EXTENT: vk::Extent2D = vk::Extent2D {
    width: 2560,
    height: 1440,
};
const DRAW_SLOT: usize = 1;
const MEASURED_IMAGE_SLOTS: u32 = 16_384;
const MEASURED_IMAGE_SIDE: u32 = 16_384;
const MEASURED_STAGING_BYTES: usize = 2 * 1024 * 1024;
const DOOM_FRAME_BYTES: usize = 320 * 200 * 4;
const CANVAS_SCALE_PERMILLE: u16 = 2000;
const CANVAS_VIEWPORT: [u16; 2] = [3200, 1600];
const CANVAS_BYTES: usize = 2560 * 128 * 4;
const CANVAS_ID_NAME: &str = "wave_canvas";
const PICTURES_EXTENT: vk::Extent2D = vk::Extent2D { width: 64, height: 64 };
const ONE_PIXEL_PICTURE: GpuPrimitive = GpuPrimitive {
    pos: [0.0, 0.0],
    size: [1.0, 1.0],
    bg_color: 0,
    border_color: 0,
    radius: 0.0,
    shadow_blur: GpuPrimitive::pack_image_dest([1, 1]),
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(PICTURES_EXTENT.width as u16, PICTURES_EXTENT.height as u16),
    kind_and_offset: 0,
    border_width_and_sides: GpuPrimitive::pack_image_fields([1, 1], u8::MAX, true),
};

/// `run` returns the units of work it did. `NAK_MEASURE_SAMPLES=0` skips every run, so the process
/// does only the setup around the call. That is the floor `scripts/measure-counters.sh` subtracts.
pub(crate) fn measure(name: &str, unit: &str, mut run: impl FnMut() -> u64) -> Option<f64> {
    let samples = prepare_samples(name)?;
    let units = black_box(run());
    let times = (0..samples)
        .map(|_| {
            let started = Instant::now();
            black_box(run());
            started.elapsed()
        })
        .collect();
    Some(report_times(name, unit, units, times))
}

pub(crate) fn measure_timed_batch(
    name: &str,
    unit: &str,
    units: u64,
    run: impl FnOnce(usize) -> Vec<Duration>,
) -> Option<f64> {
    let samples = prepare_samples(name)?;
    let mut times = run(samples + 1);
    times.remove(0);
    Some(report_times(name, unit, units, times))
}

fn prepare_samples(name: &str) -> Option<usize> {
    if cfg!(debug_assertions) {
        panic!("{name} is timing a debug build. Run the measure tests with `cargo test --profile measure`.");
    }
    let samples = read_sample_count();
    (samples > 0).then_some(samples)
}

fn report_times(name: &str, unit: &str, units: u64, mut times: Vec<Duration>) -> f64 {
    let samples = times.len();
    times.sort_unstable();
    let best = times[0].as_secs_f64();
    let median = times[samples / 2].as_secs_f64();
    let rate = units as f64 / best;
    println!(
        "{name}: {:.3} ms best, {:.3} ms median, {:.3} ns per {unit}, {:.1} M {unit}s/s",
        best * 1e3,
        median * 1e3,
        1e9 / rate,
        rate / 1e6
    );
    println!(
        "{name}: {} {unit}s in {} runs",
        units * (samples as u64 + 1),
        samples + 1
    );
    rate
}

fn read_sample_count() -> usize {
    env::var(SAMPLES_VARIABLE).map_or(DEFAULT_SAMPLES, |value| {
        value
            .parse()
            .unwrap_or_else(|_| panic!("{SAMPLES_VARIABLE} must be a count, found {value:?}"))
    })
}

fn load_guest(name: &str) -> NakInstance {
    let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).unwrap();
    println!("{name}.nak: {} bytes", packed.image.len());
    let verified = verify_nak(&packed.image).unwrap();
    NakInstance::new(&verified).unwrap()
}

fn build_view_context() -> FrameContext {
    FrameContext {
        viewport_width: VIEWPORT[0],
        viewport_height: VIEWPORT[1],
        ..FrameContext::default()
    }
}

fn render_guest(instance: &mut NakInstance) -> u32 {
    instance
        .run_render(build_view_context(), &[])
        .expect("the guest renders inside its fuel")
}

// Sends `text` to the text input `id` as the View does, in splices that fit the input region of each frame, the first one
// replacing the whole buffer, with the render and the Pass 0 of every frame
fn send_text_in_splices(instance: &mut NakInstance, solver: &mut LayoutSolver, id: u64, text: &str) {
    let budget = instance.calculate_input_budget();
    let max_inserted = calculate_max_inserted(budget, 0, ROOT_ROUTE.len());
    let mut input = Vec::new();
    let mut sent = 0;
    loop {
        let field = solver.find_text_input(id).unwrap();
        let rest = &text[sent..];
        let cut = rest.floor_char_boundary(max_inserted);
        let splice = TextSpliceInput {
            splice: TextSplice {
                field_id: id,
                base_len: field.guest_len,
                start: sent as u32,
                removed: if sent == 0 { field.guest_len } else { 0 },
                inserted_len: cut as u32,
            },
            inserted: &rest[..cut],
        };
        let mut context = FrameContext {
            input_flags: FRAME_INPUT_TEXT_EDITED,
            focused_id: id,
            ..build_view_context()
        };
        let arena_end = instance.calculate_arena_end();
        let mut queue = InputQueue::default();
        write_input_region(
            Some(&splice),
            &[],
            ROOT_ROUTE,
            None,
            &mut Vec::new(),
            &mut queue,
            budget,
            arena_end,
            &mut context,
            &mut input,
        );
        instance.run_render(context, &input).unwrap();
        solver
            .capture_and_validate_pass0(&instance.view(), VIEWPORT, &mut EncodedImages::default())
            .unwrap();
        sent += cut;
        if sent == text.len() {
            return;
        }
    }
}

fn capture_dashboard() -> CapturedDashboard {
    let mut instance = load_guest("dashboard");
    render_guest(&mut instance);
    let mut solver = LayoutSolver::new();
    solver
        .capture_and_validate_pass0(&instance.view(), VIEWPORT, &mut EncodedImages::default())
        .unwrap();
    CapturedDashboard { instance, solver }
}

fn measure_dashboard_solve(name: &str, view_w: i32, scroll_share: i32, pointer: [i32; 2]) {
    let CapturedDashboard { solver, .. } = capture_dashboard();
    measure_fresh_solve(name, solver, view_w, scroll_share, pointer, MEASURED_DASHBOARD_FRAMES);
}

fn measure_fresh_solve(
    name: &str,
    mut solver: LayoutSolver,
    view_w: i32,
    scroll_share: i32,
    pointer: [i32; 2],
    frames: u64,
) {
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, view_w, VIEW_H);
    let elements = solver.elements().len();
    let [pointer_x, pointer_y] = pointer;
    solver.solve(
        view_rect,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut fonts,
        &mut primitives,
    );
    let content_h = solver.calculate_root_content_h();
    let scroll_y = calculate_scroll_y(content_h, scroll_share);
    let scrolls = scroll_root(&solver, scroll_y);
    let mut solve = || {
        solver.clear_solve();
        solver.solve(
            view_rect,
            &scrolls,
            pointer_x,
            pointer_y,
            0,
            None,
            None,
            &mut fonts,
            &mut primitives,
        )
    };
    let solved = solve();
    println!(
        "{name}: {elements} elements, content_h {content_h} px, scroll_y {scroll_y} px, {} primitives emitted, {} dropped",
        solved.emitted_primitives, solved.dropped_primitives
    );
    measure(name, "element", || {
        for _ in 0..frames {
            solve();
        }
        frames * elements as u64
    });
}

fn measure_dashboard_solve_again(name: &str, view_widths: [i32; 2], scroll_shares: [i32; 2], pointers: [[i32; 2]; 2]) {
    let CapturedDashboard { solver, .. } = capture_dashboard();
    measure_solve_again(name, solver, view_widths, scroll_shares, pointers);
}

fn measure_solve_again(
    name: &str,
    mut solver: LayoutSolver,
    view_widths: [i32; 2],
    scroll_shares: [i32; 2],
    pointers: [[i32; 2]; 2],
) {
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let elements = solver.elements().len();
    let top = ScrollStates::default();
    let mut solve = |solver: &mut LayoutSolver, state: usize, scrolls: &ScrollStates| {
        let view_rect = ClipRect::from_viewport(0, 0, view_widths[state], VIEW_H);
        let [pointer_x, pointer_y] = pointers[state];
        solver.solve(
            view_rect,
            scrolls,
            pointer_x,
            pointer_y,
            0,
            None,
            None,
            &mut fonts,
            &mut primitives,
        )
    };
    solve(&mut solver, 0, &top);
    let content_h = solver.calculate_root_content_h();
    let scroll_ys = scroll_shares.map(|share| calculate_scroll_y(content_h, share));
    // @INVARIANT Two states at one scroll share one `ScrollStates`, so the solve skips the place as it does for a View
    let first = scroll_root(&solver, scroll_ys[0]);
    let second = scroll_root(&solver, scroll_ys[1]);
    let scrolls = if scroll_ys[0] == scroll_ys[1] {
        [&first, &first]
    } else {
        [&first, &second]
    };
    println!(
        "{name}: {elements} elements, widths {view_widths:?} px, scroll_y {scroll_ys:?} px, pointers {pointers:?}"
    );
    measure(name, "element", || {
        for frame in 0..MEASURED_DASHBOARD_FRAMES {
            let state = (frame % 2) as usize;
            solve(&mut solver, state, scrolls[state]);
        }
        MEASURED_DASHBOARD_FRAMES * elements as u64
    });
}

// Builds a 1 MB page styled like a Markdown document, mixing plain paragraphs with inline bold, links, and code chips
fn build_paragraph_page() -> LayoutSolver {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let body = Style::new().font_size(PARAGRAPH_FONT_PX);
    let code = Style::new().font_size(14).mono().pad_xy(5, 2).radius(5).bg(LIST_ROW_BG);
    let block = body.expand_w().gap(4);
    let plain = PARAGRAPH_SENTENCE.repeat(4);
    ui.container(ui.style_page().pad(24).gap(12), |ui| {
        let mut written = 0;
        for index in 0.. {
            if written >= PARAGRAPH_PAGE_BYTES {
                break;
            }
            if index % 3 == 0 {
                ui.paragraph(block, |ui| ui.text(body, &plain));
                written += plain.len();
                continue;
            }
            ui.paragraph(block, |ui| {
                for part in 0..4 {
                    ui.text(body, &PARAGRAPH_SENTENCE[..40]);
                    ui.text(body.bold(), &PARAGRAPH_SENTENCE[40..54]);
                    let link = ui
                        .style_link(item_id(OPEN_ID_NAME, index * 4 + part))
                        .font_size(PARAGRAPH_FONT_PX);
                    ui.paragraph(link, |ui| {
                        ui.text(body.underline(), &PARAGRAPH_SENTENCE[54..70]);
                        ui.text(body.underline().bold(), &PARAGRAPH_SENTENCE[70..76]);
                    });
                    ui.text(code, &PARAGRAPH_SENTENCE[76..88]);
                    ui.text(body, &PARAGRAPH_SENTENCE[88..]);
                    written += PARAGRAPH_SENTENCE.len();
                }
            });
        }
    });
    solver
}

fn build_text_table(rows: usize, cells: [&str; LONG_TABLE_COLUMNS]) -> LayoutSolver {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let body = Style::new().font_size(PARAGRAPH_FONT_PX);
    let cell = body.pad_xy(13, 6);
    ui.container(ui.style_page(), |ui| {
        ui.container(Style::new().expand_w().scroll_x().id(id(TABLE_ID_NAME)), |ui| {
            ui.table(Style::new().expand_w(), |ui| {
                for _ in 0..rows {
                    ui.row(Style::new(), |ui| {
                        ui.paragraph(cell.expand_w(), |ui| ui.text(body, cells[0]));
                        for text in &cells[1..] {
                            ui.paragraph(cell, |ui| ui.text(body, *text));
                        }
                    });
                }
            });
        });
    });
    solver
}

fn solve_at_the_top(solver: &mut LayoutSolver) {
    solver.solve(
        ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H),
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut HostFonts::new(),
        &mut [],
    );
}

// Measures the solver hit tests performed on a single pointer move across points spread over the View.
fn measure_hit_tests(name: &str, mut solver: LayoutSolver) {
    solve_at_the_top(&mut solver);
    let points: Vec<[i32; 2]> = (0..HIT_TEST_POINTS as i32)
        .map(|at| [at * 379 % VIEW_W, at * 211 % VIEW_H])
        .collect();
    measure(name, "point", || {
        for &[x, y] in &points {
            black_box(solver.find_hot_index(x, y));
            black_box(solver.find_topmost_index_at(x, y));
            black_box(solver.find_cursor_at(x, y));
        }
        HIT_TEST_POINTS
    });
}

fn find_open_button_centers() -> [[i32; 2]; 2] {
    let CapturedDashboard { mut solver, .. } = capture_dashboard();
    solve_at_the_top(&mut solver);
    [0, 1].map(|card| {
        let open = item_id(OPEN_ID_NAME, card);
        let index = solver.elements().iter().position(|element| element.id == open);
        let rect = solver.node_rect(index.unwrap());
        [rect.x + rect.w / 2, rect.y + rect.h / 2]
    })
}

fn calculate_scroll_y(content_h: i32, scroll_share: i32) -> i32 {
    if scroll_share == 0 { 0 } else { content_h / scroll_share }
}

fn open_dashboard_view() -> View {
    let image = nak_pack::pack(&read_guest_elf("dashboard"), &TEST_KEY).unwrap().image;
    let created = create_test_instance(&image, None, 0.0);
    let mut view = View::new(
        GuestAddress::file(PathBuf::new()),
        image,
        created,
        None,
        KeyStatus::File,
    );
    view.render(build_view_context(), &mut FrameTimings::default());
    view
}

// A page that scrolls with `SCROLL_LISTS` lists of `ROWS_PER_LIST` rows, each list a scroll container with its own id
fn build_scroll_lists() -> Vec<UiElement> {
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..UiElement::default()
    };
    let mut elements = vec![root];
    for at in 0..SCROLL_LISTS {
        let list_index = elements.len() as u32;
        elements.push(UiElement {
            id: item_id(LIST_ID_NAME, at),
            parent_index: 0,
            layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
            width: LIST_W,
            height: LIST_BOX_H,
            ..UiElement::default()
        });
        let row = UiElement {
            parent_index: list_index,
            width: LIST_W,
            height: LIST_ROW_H,
            bg_color: LIST_ROW_BG,
            ..UiElement::default()
        };
        elements.extend(std::iter::repeat_n(row, ROWS_PER_LIST));
    }
    elements
}

// A page with a table that scrolls on x, of fit rows of fixed cells wider than the View
fn build_scroll_table() -> Vec<UiElement> {
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..UiElement::default()
    };
    let table = UiElement {
        id: item_id(TABLE_ID_NAME, 0),
        parent_index: 0,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_X,
        ..UiElement::default()
    };
    let mut elements = vec![root, table];
    for _ in 0..TABLE_ROWS {
        let row_index = elements.len() as u32;
        elements.push(UiElement {
            parent_index: 1,
            layout_flags: CONTAINER_ROW,
            ..UiElement::default()
        });
        let cell = UiElement {
            parent_index: row_index,
            width: TABLE_CELL_W,
            height: TABLE_CELL_H,
            bg_color: LIST_ROW_BG,
            ..UiElement::default()
        };
        elements.extend(std::iter::repeat_n(cell, TABLE_COLUMNS));
    }
    elements
}

// The table of `build_scroll_table` with its header row sticky on y and the first cell of every row sticky on x
fn build_sticky_scroll_table() -> Vec<UiElement> {
    let mut elements = build_scroll_table();
    elements[2].layout_flags |= PLACEMENT_STICKY_Y << PLACEMENT_SHIFT;
    for row_index in (2..elements.len()).step_by(TABLE_COLUMNS + 1) {
        elements[row_index + 1].layout_flags |= PLACEMENT_STICKY_X << PLACEMENT_SHIFT;
    }
    elements
}

// A page that scrolls with a block above and below a list of `LONG_LIST_ROWS` rows with ids, from the row `first_row` on
fn build_long_list_page(first_row: usize) -> Vec<UiElement> {
    let root = UiElement {
        parent_index: u32::MAX,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        ..UiElement::default()
    };
    let block = UiElement {
        parent_index: 0,
        width: LIST_W,
        height: PAGE_BLOCK_H,
        ..UiElement::default()
    };
    let list = UiElement {
        id: item_id(LONG_LIST_ID_NAME, 0),
        parent_index: 0,
        layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
        width: LIST_W,
        height: LONG_LIST_BOX_H,
        ..UiElement::default()
    };
    let mut elements = vec![root, block, list];
    for row in first_row..LONG_LIST_ROWS {
        elements.push(UiElement {
            id: item_id(LONG_LIST_ROW_ID_NAME, row as u32),
            parent_index: 2,
            width: LIST_W,
            height: LIST_ROW_H,
            bg_color: LIST_ROW_BG,
            ..UiElement::default()
        });
    }
    elements.push(block);
    elements
}

fn build_virtual_list_frame(first_row: u32, is_virtual: bool) -> HostFrame {
    let above_h = first_row * VIRTUAL_ROW_ESTIMATE;
    let rows = first_row..first_row + VIRTUAL_WRITTEN_ROWS;
    build_host_frame(|ui| {
        ui.container(Style::new(), |ui| {
            let scroll_box = Style::new().w(LIST_W).h(LONG_LIST_BOX_H).scroll_y();
            ui.container(scroll_box.id(item_id(VIRTUAL_BOX_ID_NAME, 0)), |ui| {
                if is_virtual {
                    let list = Style::new().virtual_list(above_h, VIRTUAL_BELOW_PX.into());
                    let list = list.id(item_id(VIRTUAL_LIST_ID_NAME, 0));
                    ui.container(list, |ui| write_list_rows(ui, rows));
                } else {
                    ui.container(Style::new().expand_w(), |ui| {
                        ui.element(Style::new().h(above_h as u16));
                        write_list_rows(ui, rows);
                        ui.element(Style::new().h(VIRTUAL_BELOW_PX));
                    });
                }
            });
        });
    })
}

fn write_list_rows(ui: &mut Ui<&mut LayoutSolver>, rows: Range<u32>) {
    for row in rows {
        let style = Style::new().w(LIST_W).h(LIST_ROW_H).bg(LIST_ROW_BG);
        ui.element(style.id(item_id(LONG_LIST_ROW_ID_NAME, row)));
    }
}

fn format_list_kind(is_virtual: bool) -> &'static str {
    if is_virtual {
        "a virtual list"
    } else {
        "a plain list between two spacers"
    }
}

fn measure_list_place_and_emit_at_two_scrolls(is_virtual: bool) {
    let mut frame = build_virtual_list_frame(VIRTUAL_FIRST_ROWS[0], is_virtual);
    let mut solver = LayoutSolver::new();
    frame.capture(&mut solver).unwrap();
    let count = solver.elements().len();
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    let scroll_box = Scrollbar {
        id: item_id(VIRTUAL_BOX_ID_NAME, 0),
        axis: VERTICAL,
    };
    let mut scrolls = ScrollStates::with_offset(scroll_box.id, VERTICAL, VIRTUAL_SCROLLS_PX[0]);
    let mut sent = Vec::new();
    let mut watches = Vec::new();
    let mut solve = |scrolls: &mut ScrollStates| {
        solver.solve(view_rect, scrolls, -1, -1, 0, None, None, &mut fonts, &mut primitives);
        let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
        scrolls.keep_solved(
            records,
            anchors,
            solver.virtual_lists(),
            |record| solver.calculate_max_scroll(record),
            false,
        );
        black_box(solver.build_watch_entries(&sent, &mut watches));
        if sent.is_empty() {
            sent.clone_from(&watches);
        }
    };
    solve(&mut scrolls);
    let kind = format_list_kind(is_virtual);
    let name = format!(
        "{kind} of {VIRTUAL_WRITTEN_ROWS} written rows in a box, place and emit, {VIEW_W} px, two scrolls inside the rows"
    );
    println!("{name}: {count} elements, box at {VIRTUAL_SCROLLS_PX:?} px");
    measure(&name, "element", || {
        for frame in 0..MEASURED_DASHBOARD_FRAMES {
            let offset = VIRTUAL_SCROLLS_PX[((frame + 1) % 2) as usize];
            scrolls.scroll_to(scroll_box, offset);
            solve(&mut scrolls);
        }
        MEASURED_DASHBOARD_FRAMES * count as u64
    });
}

fn measure_list_with_a_new_range_in_every_frame(is_virtual: bool) {
    let mut frames = VIRTUAL_FIRST_ROWS.map(|first_row| build_virtual_list_frame(first_row, is_virtual));
    let mut solver = LayoutSolver::new();
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    let box_id = item_id(VIRTUAL_BOX_ID_NAME, 0);
    let mut scrolls = ScrollStates::with_offset(box_id, VERTICAL, VIRTUAL_RANGE_SCROLL_PX);
    let mut sent = Vec::new();
    let mut watches = Vec::new();
    let mut solve = |frame: &mut HostFrame, scrolls: &mut ScrollStates| {
        frame.capture(&mut solver).unwrap();
        solver.solve(view_rect, scrolls, -1, -1, 0, None, None, &mut fonts, &mut primitives);
        let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
        scrolls.keep_solved(
            records,
            anchors,
            solver.virtual_lists(),
            |record| solver.calculate_max_scroll(record),
            false,
        );
        black_box(solver.build_watch_entries(&sent, &mut watches));
        sent.clone_from(&watches);
        solver.elements().len() as u64
    };
    solve(&mut frames[0], &mut scrolls);
    let kind = format_list_kind(is_virtual);
    let name = format!(
        "{kind} of {VIRTUAL_WRITTEN_ROWS} written rows in a box, a range {} rows on in every frame, Passes 0..4, {VIEW_W} px",
        VIRTUAL_FIRST_ROWS[1] - VIRTUAL_FIRST_ROWS[0]
    );
    println!(
        "{name}: first rows {VIRTUAL_FIRST_ROWS:?}, an estimate of {VIRTUAL_ROW_ESTIMATE} px for rows of {LIST_ROW_H} px"
    );
    measure(&name, "element", || {
        (0..MEASURED_DASHBOARD_FRAMES)
            .map(|frame| solve(&mut frames[((frame + 1) % 2) as usize], &mut scrolls))
            .sum()
    });
}

fn measure_scroll_table_place_and_emit(name: &str, elements: &[UiElement]) {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, elements, 0).unwrap();
    let count = solver.elements().len();
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    let table = item_id(TABLE_ID_NAME, 0);
    let root = elements[0].id;
    // @INVARIANT The two states have two `ScrollStates`, so every solve places the page again at the scroll of the table
    let scrolls = TABLE_SCROLLS_PX.map(|[scroll_x, scroll_y]| {
        ScrollStates::with_offset(root, VERTICAL, scroll_y).add_offset(table, HORIZONTAL, scroll_x)
    });
    let mut solve =
        |scrolls: &ScrollStates| solver.solve(view_rect, scrolls, -1, -1, 0, None, None, &mut fonts, &mut primitives);
    let solved = solve(&scrolls[0]);
    println!(
        "{name}: {count} elements, scrolls {TABLE_SCROLLS_PX:?} px, {} primitives emitted, {} dropped",
        solved.emitted_primitives, solved.dropped_primitives
    );
    measure(name, "element", || {
        for frame in 0..MEASURED_DASHBOARD_FRAMES {
            solve(&scrolls[(frame % 2) as usize]);
        }
        MEASURED_DASHBOARD_FRAMES * count as u64
    });
}

struct CapturedDashboard {
    instance: NakInstance,
    solver: LayoutSolver,
}

fn measure_place_images(name: &str, view: &mut View, primitives: &mut [GpuPrimitive], least_staged_bytes: usize) {
    let mut images = ImageTable::new(MEASURED_IMAGE_SLOTS, MEASURED_IMAGE_SIDE, MAX_KEPT_BYTES);
    let mut staging = vec![0u8; MEASURED_STAGING_BYTES];
    let mut frame = 1;
    images.start_frame(frame);
    let dropped = view.place_images(&mut images, &mut staging, primitives);
    let staged_bytes = images.staged_bytes();
    println!("{name}: {staged_bytes} bytes staged, {dropped} pictures dropped");
    assert!(staged_bytes >= least_staged_bytes && dropped == 0);
    // Every start_frame takes back the uploads of a frame that reached no finish_frame, so each run of this row stages the
    // pixels again, as the first frame after a render of the guest does
    measure(&format!("{name}, a frame the guest rendered"), "byte", || {
        frame += 1;
        images.start_frame(frame);
        view.place_images(&mut images, &mut staging, primitives);
        images.staged_bytes() as u64
    });
    images.finish_frame(Instant::now());
    measure(&format!("{name}, an idle frame"), "frame", || {
        frame += 1;
        images.start_frame(frame);
        view.place_images(&mut images, &mut staging, primitives);
        assert_eq!(images.staged_bytes(), 0);
        1
    });
}

fn draw_one_pixel_pictures(base: &mut VulkanBase, view_serial: u64, content: u64) {
    base.render_offscreen(DRAW_SLOT, PICTURES_EXTENT, |slot| {
        for index in 0..NEW_IMAGES_PER_FRAME {
            let key = ImageKey {
                view_serial,
                width: 1,
                height: 1,
                source: ImageSource::Raw { offset: index * 4 },
            };
            let image_slot = slot
                .images
                .place(slot.staging, key, content, &[0xFF; 4])
                .expect("the frame places every picture");
            slot.primitives[index as usize] = GpuPrimitive {
                kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, image_slot),
                ..ONE_PIXEL_PICTURE
            };
        }
        NEW_IMAGES_PER_FRAME as usize
    })
    .expect("the GPU draws the pictures");
}

#[test]
#[ignore]
fn measure_verify_nak_hello() {
    let image = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap().image;
    let name = format!("verify_nak, hello.nak of {} bytes", image.len());
    measure(&name, "verification", || {
        for _ in 0..MEASURED_HELLO_VERIFICATIONS {
            verify_nak(black_box(&image)).unwrap();
        }
        MEASURED_HELLO_VERIFICATIONS
    });
}

#[test]
#[ignore]
fn measure_verify_nak_4mb() {
    let payload = vec![0; 4 + (LARGE_RODATA_BYTES + LARGE_DATA_BYTES) as usize];
    let image = signed_image(test_header(4, LARGE_RODATA_BYTES, LARGE_DATA_BYTES), &payload);
    let name = format!("verify_nak, synthetic image of {} bytes", image.len());
    measure(&name, "verification", || {
        for _ in 0..MEASURED_LARGE_VERIFICATIONS {
            verify_nak(black_box(&image)).unwrap();
        }
        MEASURED_LARGE_VERIFICATIONS
    });
}

#[test]
#[ignore]
fn measure_verify_nak_doom() {
    let Some(image) = read_doom_image() else {
        return;
    };
    let name = format!("verify_nak, doom.nak of {} bytes", image.len());
    measure(&name, "verification", || {
        for _ in 0..MEASURED_LARGE_VERIFICATIONS {
            verify_nak(black_box(&image)).unwrap();
        }
        MEASURED_LARGE_VERIFICATIONS
    });
}

#[test]
#[ignore]
fn measure_image_cache_keep() {
    let showcase = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap().image;
    let images = [("showcase.nak", Some(showcase)), ("doom.nak", read_doom_image())];
    let net = build_idle_client();
    let remote = RemoteAddress::parse(CACHE_ADDRESS).unwrap();
    for (file, image) in images {
        let Some(image) = image else {
            continue;
        };
        let name = format!("image cache keep, {file} of {} bytes", image.len());
        measure(&name, "keep", || {
            for _ in 0..MEASURED_CACHE_KEEPS {
                net.insert_image(&remote, "", [0; 32], black_box(&image));
            }
            MEASURED_CACHE_KEEPS
        });
    }
}

#[test]
#[ignore]
fn measure_dashboard_render() {
    let mut instance = load_guest("dashboard");
    let instructions = render_guest(&mut instance);
    let frame = instance.view().read_frame_context();
    let element_bytes = frame.element_count * size_of::<UiElement>() as u32;
    let arena_used = FRAME_ELEMENTS_OFFSET + element_bytes + frame.frame_bytes_used;
    println!(
        "dashboard render: {} elements, {:.2} per card, output_flags {:#x}, ext_count {}",
        frame.element_count,
        f64::from(frame.element_count) / DASHBOARD_CARDS as f64,
        frame.output_flags,
        frame.ext_count
    );
    println!(
        "dashboard render: Frame Arena {arena_used} of {} bytes, {element_bytes} element bytes, {} text bytes",
        frame.frame_arena_size, frame.frame_bytes_used
    );
    println!(
        "dashboard render: {instructions} instructions, {:.1} per card, {:.1} % of MAX_FRAME_INSTRUCTIONS",
        f64::from(instructions) / DASHBOARD_CARDS as f64,
        100.0 * f64::from(instructions) / f64::from(MAX_FRAME_INSTRUCTIONS)
    );
    measure("dashboard render()", "instruction", || {
        u64::from(render_guest(&mut instance))
    });
}

#[test]
#[ignore]
fn measure_showcase_render() {
    let mut instance = load_guest("showcase");
    let instructions = render_guest(&mut instance);
    let frame = instance.view().read_frame_context();
    println!(
        "showcase render: {} elements, {} text bytes, {instructions} instructions",
        frame.element_count, frame.frame_bytes_used
    );
    measure("showcase render()", "instruction", || {
        u64::from(render_guest(&mut instance))
    });
}

#[test]
#[ignore]
fn measure_pictures_render_by_bytes_and_by_path() {
    for name in ["pictures_by_bytes", "pictures_by_path", "pictures_by_path_sized"] {
        let mut instance = load_guest(name);
        measure(&format!("{name} render()"), "instruction", || {
            u64::from(render_guest(&mut instance))
        });
    }
}

#[test]
#[ignore]
fn measure_showcase_solve_at_the_top() {
    let mut instance = load_guest("showcase");
    render_guest(&mut instance);
    let mut solver = LayoutSolver::new();
    solver
        .capture_and_validate_pass0(&instance.view(), VIEWPORT, &mut EncodedImages::default())
        .unwrap();
    measure_fresh_solve(
        "showcase Passes 1..4, 1280 px, top",
        solver,
        VIEW_W,
        0,
        POINTER_OUTSIDE,
        MEASURED_SHOWCASE_FRAMES,
    );
}

#[test]
#[ignore]
fn measure_paste_into_a_text_area() {
    let mut instance = load_guest("showcase");
    instance.run_render(build_view_context(), &[]).unwrap();
    let mut solver = LayoutSolver::new();
    solver
        .capture_and_validate_pass0(&instance.view(), VIEWPORT, &mut EncodedImages::default())
        .unwrap();
    let notes = solver.find_text_input(nak_ui::id("notes")).unwrap();
    let text = PASTED_LINE.repeat(notes.capacity as usize / PASTED_LINE.len());
    let bytes = text.len() as u64;
    let mut edit = TextEdit::new("", notes.capacity as usize, true, false);
    measure("paste into a text area", "byte", || {
        edit.select_all();
        edit.paste(&text);
        bytes
    });
    measure("splice of a text area into guest memory", "byte", || {
        send_text_in_splices(&mut instance, &mut solver, notes.id, edit.text());
        bytes
    });
    render_guest(&mut instance);
    measure("Pass 0 with a full text area", "byte", || {
        solver
            .capture_and_validate_pass0(&instance.view(), VIEWPORT, &mut EncodedImages::default())
            .unwrap();
        bytes
    });
    assert_eq!(solver.element_text(notes.index).len(), text.len());
    let focus = Some(edit.to_focused_field(notes.id));
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    measure("Passes 1..4 with a full text area", "byte", || {
        solver.clear_solve();
        solver.solve(
            view_rect,
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            focus,
            &mut fonts,
            &mut primitives,
        );
        bytes
    });
}

#[test]
#[ignore]
fn measure_dashboard_pass0() {
    let CapturedDashboard { instance, mut solver } = capture_dashboard();
    let arena = instance.view();
    let elements = solver.elements().len() as u64;
    measure("dashboard Pass 0", "element", || {
        for _ in 0..MEASURED_DASHBOARD_FRAMES {
            solver
                .capture_and_validate_pass0(&arena, VIEWPORT, &mut EncodedImages::default())
                .unwrap();
        }
        MEASURED_DASHBOARD_FRAMES * elements
    });
}

#[test]
#[ignore]
fn measure_dashboard_pass0_and_conversion_to_1250() {
    let mut instance = load_guest("dashboard");
    render_guest(&mut instance);
    let arena = instance.view();
    let mut frame = CapturedFrame::default();
    frame
        .capture_and_validate_pass0(&arena, VIEWPORT, &mut EncodedImages::default(), &mut SqeList::default())
        .unwrap();
    let elements = frame.elements().len() as u64;
    measure("dashboard Pass 0 and conversion to 1250", "element", || {
        for _ in 0..MEASURED_DASHBOARD_FRAMES {
            frame
                .capture_and_validate_pass0(&arena, VIEWPORT, &mut EncodedImages::default(), &mut SqeList::default())
                .unwrap();
            frame.convert_to_scale(1250);
        }
        MEASURED_DASHBOARD_FRAMES * elements
    });
}

#[test]
#[ignore]
fn measure_dashboard_colors_in_the_theme_for_apps() {
    let mut instance = load_guest("dashboard");
    render_guest(&mut instance);
    let arena = instance.view();
    let mut frame = CapturedFrame::default();
    let mut kept_table = AppColors::default();
    for (name, is_warm) in [("cold", false), ("warm", true)] {
        let name = format!("dashboard colors in a theme, {name} table");
        let elements = instance.view().read_frame_context().element_count.into();
        measure_timed_batch(&name, "element", elements, |runs| {
            (0..runs)
                .map(|_| {
                    let mut new_table = AppColors::default();
                    let colors = if is_warm { &mut kept_table } else { &mut new_table };
                    let (images, submissions) = (&mut EncodedImages::default(), &mut SqeList::default());
                    (frame.capture_and_validate_pass0(&arena, VIEWPORT, images, submissions)).unwrap();
                    let started = Instant::now();
                    frame.translate_colors(&MOCHA.palette, colors);
                    started.elapsed()
                })
                .collect()
        });
    }
}

#[test]
#[ignore]
fn measure_dashboard_solve_at_the_top() {
    measure_dashboard_solve("dashboard Passes 1..4, 1280 px, top", VIEW_W, 0, POINTER_OUTSIDE);
}

#[test]
#[ignore]
fn measure_dashboard_solve_narrow_at_the_top() {
    measure_dashboard_solve("dashboard Passes 1..4, 900 px, top", NARROW_VIEW_W, 0, POINTER_OUTSIDE);
}

#[test]
#[ignore]
fn measure_dashboard_solve_scrolled_to_the_middle() {
    measure_dashboard_solve(
        "dashboard Passes 1..4, 1280 px, middle",
        VIEW_W,
        DASHBOARD_SCROLLED_SHARE,
        POINTER_OUTSIDE,
    );
}

#[test]
#[ignore]
fn measure_dashboard_solve_again_one_pixel_narrower() {
    measure_dashboard_solve_again(
        "dashboard Passes 2..4, 1280 and 1279 px, top",
        [VIEW_W, VIEW_W - 1],
        [0, 0],
        POINTERS_OUTSIDE,
    );
}

#[test]
#[ignore]
fn measure_dashboard_solve_again_at_another_scroll() {
    measure_dashboard_solve_again(
        "dashboard place and emit, 1280 px, top and middle",
        [VIEW_W, VIEW_W],
        [0, DASHBOARD_SCROLLED_SHARE],
        POINTERS_OUTSIDE,
    );
}

#[test]
#[ignore]
fn measure_paragraph_page_solve_at_the_top() {
    measure_fresh_solve(
        "1 MB of paragraphs, Passes 1..4, 1280 px, top",
        build_paragraph_page(),
        VIEW_W,
        0,
        POINTER_OUTSIDE,
        MEASURED_DASHBOARD_FRAMES,
    );
}

#[test]
#[ignore]
fn measure_paragraph_page_pass0() {
    let mut solver = build_paragraph_page();
    let ext_words = ElementSink::ext_table(&&mut solver).to_vec();
    let mut page = solver.elements().to_vec();
    let mut text = Vec::new();
    for (index, element) in page.iter_mut().enumerate() {
        element.text_offset = text.len() as u32;
        text.extend_from_slice(solver.element_text(index).as_bytes());
    }
    let mut arena = TestArena::with_rodata_size(text.len() as u32);
    let rodata = arena.layout.rodata_offset;
    arena.write_bytes(rodata, &text);
    let frame_bytes = arena.write_ext_table(&ext_words);
    let names = [
        "no heading",
        "a heading for every 20 blocks",
        "DIR_AUTO on every element",
    ];
    for (at, name) in names.into_iter().enumerate() {
        let mut blocks = 0;
        let elements: Vec<UiElement> = (page.iter())
            .map(|&element| {
                blocks += usize::from(element.parent_index == 0);
                UiElement {
                    text_offset: element.text_offset + rodata,
                    dir_level_side: match at {
                        0 => 0,
                        1 => u8::from(blocks % 20 == 0) << HEADING_LEVEL_SHIFT,
                        _ => DIR_AUTO,
                    },
                    ..element
                }
            })
            .collect();
        arena.capture(&mut solver, &elements, frame_bytes).unwrap();
        measure(&format!("1 MB of paragraphs with {name}, Pass 0"), "element", || {
            for _ in 0..MEASURED_DASHBOARD_FRAMES {
                (solver.capture_and_validate_pass0(&arena.view(), [0, 0], &mut EncodedImages::default())).unwrap();
            }
            MEASURED_DASHBOARD_FRAMES * elements.len() as u64
        });
    }
}

#[test]
#[ignore]
fn measure_code_blocks_solve_at_the_top() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    let code = Style::new().font_size(14).mono();
    ui.container(ui.style_page().pad(24).gap(12), |ui| {
        for block in 0..CODE_BLOCKS {
            let sideways = Style::new().w(CODE_BLOCK_W).scroll_x().id(item_id(LIST_ID_NAME, block));
            ui.container(sideways.pad(12).bg(LIST_ROW_BG), |ui| {
                ui.paragraph(code, |ui| {
                    for _ in 0..CODE_BLOCK_LINES {
                        ui.text(code.bold(), &PARAGRAPH_SENTENCE[..40]);
                        ui.text(code, &PARAGRAPH_SENTENCE[40..]);
                        ui.text(code, "\n");
                    }
                });
            });
        }
    });
    measure_fresh_solve(
        &format!("{CODE_BLOCKS} code blocks of {CODE_BLOCK_LINES} lines under scroll_x, Passes 1..4, {VIEW_W} px, top"),
        solver,
        VIEW_W,
        0,
        POINTER_OUTSIDE,
        MEASURED_DASHBOARD_FRAMES,
    );
}

#[test]
#[ignore]
fn measure_paragraph_page_solve_again_one_pixel_narrower() {
    measure_solve_again(
        "1 MB of paragraphs, Passes 2..4, 1280 and 1279 px, top",
        build_paragraph_page(),
        [VIEW_W, VIEW_W - 1],
        [0, 0],
        POINTERS_OUTSIDE,
    );
}

#[test]
#[ignore]
fn measure_paragraph_page_solve_again_at_another_scroll() {
    measure_solve_again(
        "1 MB of paragraphs, place and emit, 1280 px, top and middle",
        build_paragraph_page(),
        [VIEW_W, VIEW_W],
        [0, DASHBOARD_SCROLLED_SHARE],
        POINTERS_OUTSIDE,
    );
}

#[test]
#[ignore]
fn measure_paragraph_page_solve_again_between_two_links() {
    let mut solver = build_paragraph_page();
    solve_at_the_top(&mut solver);
    // Single-line links so their bounding-box centers lie on their text.
    let mut centers = (0..solver.elements().len()).filter_map(|index| {
        let rect = solver.node_rect(index);
        let is_one_line = solver.elements()[index].role == ROLE_LINK && rect.h < 2 * i32::from(PARAGRAPH_FONT_PX);
        is_one_line.then_some([rect.x + rect.w / 2, rect.y + rect.h / 2])
    });
    let pointers = [(); 2].map(|()| centers.next().expect("the page shows a link on one line"));
    drop(centers);
    measure_solve_again(
        "1 MB of paragraphs, hit test and emit, 1280 px, top, two links",
        solver,
        [VIEW_W, VIEW_W],
        [0, 0],
        pointers,
    );
}

#[test]
#[ignore]
fn measure_paragraph_page_hit_tests() {
    measure_hit_tests(
        "1 MB of paragraphs, hit tests of one pointer move",
        build_paragraph_page(),
    );
}

#[test]
#[ignore]
fn measure_paragraph_page_moves_of_a_text_drag() {
    let mut solver = build_paragraph_page();
    solve_at_the_top(&mut solver);
    let mut fonts = HostFonts::new();
    measure("1 MB of paragraphs, text position of one drag move", "move", || {
        for at in 0..MEASURED_DRAG_MOVES as i32 {
            let [x, y] = [at * 379 % VIEW_W, at * 211 % VIEW_H];
            black_box(solver.find_text_pos_at(x, y, true, false, &mut fonts.metrics));
        }
        MEASURED_DRAG_MOVES
    });
}

#[test]
#[ignore]
fn measure_dashboard_hit_tests() {
    measure_hit_tests("dashboard hit tests of one pointer move", capture_dashboard().solver);
}

#[test]
#[ignore]
fn measure_scroll_lists_place_and_emit_at_another_list_scroll() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &build_scroll_lists(), 0).unwrap();
    let elements = solver.elements().len();
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    let list = item_id(LIST_ID_NAME, SCROLLED_LIST_AT);
    let offsets = [0, LIST_SCROLL_PX];
    // @INVARIANT The two states have two `ScrollStates`, so every solve places the page again at the offset of the list
    let scrolls = offsets.map(|offset_y| ScrollStates::with_offset(list, VERTICAL, offset_y));
    let mut solve =
        |scrolls: &ScrollStates| solver.solve(view_rect, scrolls, -1, -1, 0, None, None, &mut fonts, &mut primitives);
    solve(&scrolls[0]);
    let name =
        format!("{SCROLL_LISTS} lists of {ROWS_PER_LIST} rows place and emit, {VIEW_W} px, a list at two offsets");
    println!("{name}: {elements} elements, list {SCROLLED_LIST_AT} at {offsets:?} px");
    measure(&name, "element", || {
        for frame in 0..MEASURED_DASHBOARD_FRAMES {
            solve(&scrolls[(frame % 2) as usize]);
        }
        MEASURED_DASHBOARD_FRAMES * elements as u64
    });
}

#[test]
#[ignore]
fn measure_scroll_table_solve() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &build_scroll_table(), 0).unwrap();
    let name =
        format!("a table of {TABLE_ROWS} rows of {TABLE_COLUMNS} cells under scroll_x, Passes 1..4, {VIEW_W} px, top");
    measure_fresh_solve(&name, solver, VIEW_W, 0, POINTER_OUTSIDE, MEASURED_DASHBOARD_FRAMES);
}

#[test]
#[ignore]
fn measure_scroll_table_with_shared_columns_solve() {
    let mut elements = build_scroll_table();
    let table = elements
        .iter()
        .position(|element| element.id == item_id(TABLE_ID_NAME, 0))
        .unwrap();
    elements[table].layout_flags |= CONTAINER_TABLE;
    let mut solver = LayoutSolver::new();
    TestArena::new().capture(&mut solver, &elements, 0).unwrap();
    measure_fresh_solve(
        &format!("{TABLE_ROWS} rows of {TABLE_COLUMNS} set cells as a table, Passes 1..4, {VIEW_W} px, top"),
        solver,
        VIEW_W,
        0,
        POINTER_OUTSIDE,
        MEASURED_DASHBOARD_FRAMES,
    );
}

#[test]
#[ignore]
fn measure_long_table_solve_at_the_top() {
    for view_w in [VIEW_W, NARROW_VIEW_W / 3] {
        measure_fresh_solve(
            &format!("table of {LONG_TABLE_ROWS} rows, Passes 1..4, {view_w} px, top"),
            build_text_table(LONG_TABLE_ROWS, PLAIN_CELL),
            view_w,
            0,
            POINTER_OUTSIDE,
            MEASURED_DASHBOARD_FRAMES,
        );
    }
}

#[test]
#[ignore]
fn measure_long_table_solve_again_one_pixel_narrower() {
    measure_solve_again(
        &format!("table of {LONG_TABLE_ROWS} rows, Passes 2..4, 1280 and 1279 px, top"),
        build_text_table(LONG_TABLE_ROWS, PLAIN_CELL),
        [VIEW_W, VIEW_W - 1],
        [0, 0],
        POINTERS_OUTSIDE,
    );
}

#[test]
#[ignore]
fn measure_long_table_solve_again_at_another_scroll() {
    measure_solve_again(
        &format!("table of {LONG_TABLE_ROWS} rows, place and emit, 1280 px, top and middle"),
        build_text_table(LONG_TABLE_ROWS, PLAIN_CELL),
        [VIEW_W, VIEW_W],
        [0, DASHBOARD_SCROLLED_SHARE],
        POINTERS_OUTSIDE,
    );
}

#[test]
#[ignore]
fn measure_text_table_solve_at_the_top() {
    measure_fresh_solve(
        "1 MB of text in one table, Passes 1..4, 1280 px, top",
        build_text_table(TEXT_TABLE_ROWS, [PARAGRAPH_SENTENCE; LONG_TABLE_COLUMNS]),
        VIEW_W,
        0,
        POINTER_OUTSIDE,
        MEASURED_DASHBOARD_FRAMES,
    );
}

#[test]
#[ignore]
fn measure_scroll_table_place_and_emit_at_two_scrolls() {
    let name = format!(
        "a table of {TABLE_ROWS} rows of {TABLE_COLUMNS} cells under scroll_x, place and emit, {VIEW_W} px, two scrolls"
    );
    measure_scroll_table_place_and_emit(&name, &build_scroll_table());
}

#[test]
#[ignore]
fn measure_sticky_scroll_table_place_and_emit_at_two_scrolls() {
    let name = format!(
        "a table of {TABLE_ROWS} rows of {TABLE_COLUMNS} cells under scroll_x with a sticky header row and first column, place and emit, {VIEW_W} px, two scrolls"
    );
    measure_scroll_table_place_and_emit(&name, &build_sticky_scroll_table());
}

#[test]
#[ignore]
fn measure_long_list_with_rows_prepended_above_its_anchor() {
    let frames = [PREPENDED_ROWS, 0].map(build_long_list_page);
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    let list = item_id(LONG_LIST_ID_NAME, 0);
    let mut scrolls = ScrollStates::with_offset(frames[0][0].id, VERTICAL, PAGE_SCROLL_TO_LIST_PX).add_offset(
        list,
        VERTICAL,
        LONG_LIST_SCROLL_PX,
    );
    let mut solve = |frame: &[UiElement], scrolls: &mut ScrollStates| {
        arena.capture(&mut solver, frame, 0).unwrap();
        solver.solve(view_rect, scrolls, -1, -1, 0, None, None, &mut fonts, &mut primitives);
        let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
        scrolls.keep_solved(
            records,
            anchors,
            solver.virtual_lists(),
            |record| solver.calculate_max_scroll(record),
            false,
        );
        frame.len() as u64
    };
    solve(&frames[0], &mut scrolls);
    let name = format!(
        "a list of {LONG_LIST_ROWS} rows with ids in a page, {PREPENDED_ROWS} rows put above and taken from above the view, Passes 0..4, {VIEW_W} px"
    );
    println!("{name}: list at {LONG_LIST_SCROLL_PX} px, page at {PAGE_SCROLL_TO_LIST_PX} px");
    measure(&name, "element", || {
        (0..MEASURED_DASHBOARD_FRAMES)
            .map(|frame| solve(&frames[((frame + 1) % 2) as usize], &mut scrolls))
            .sum()
    });
}

#[test]
#[ignore]
fn measure_long_list_cut_by_the_window_place_and_emit_at_two_page_scrolls() {
    let elements = build_long_list_page(0);
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, 0).unwrap();
    let count = solver.elements().len();
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    let page = Scrollbar {
        id: elements[0].id,
        axis: VERTICAL,
    };
    let list = item_id(LONG_LIST_ID_NAME, 0);
    let mut scrolls = ScrollStates::with_offset(page.id, VERTICAL, PAGE_SCROLLS_PAST_LIST_TOP_PX[0]).add_offset(
        list,
        VERTICAL,
        LONG_LIST_SCROLL_PX,
    );
    let mut solve = |scrolls: &mut ScrollStates| {
        solver.solve(view_rect, scrolls, -1, -1, 0, None, None, &mut fonts, &mut primitives);
        let (records, anchors) = (solver.scroll_containers(), solver.scroll_anchors());
        scrolls.keep_solved(
            records,
            anchors,
            solver.virtual_lists(),
            |record| solver.calculate_max_scroll(record),
            false,
        );
    };
    solve(&mut scrolls);
    let name = format!(
        "a list of {LONG_LIST_ROWS} rows with ids cut by the top of the window, place and emit, {VIEW_W} px, two page scrolls"
    );
    println!(
        "{name}: {count} elements, list at {LONG_LIST_SCROLL_PX} px, page at {PAGE_SCROLLS_PAST_LIST_TOP_PX:?} px"
    );
    measure(&name, "element", || {
        for frame in 0..MEASURED_DASHBOARD_FRAMES {
            scrolls.scroll_to(page, PAGE_SCROLLS_PAST_LIST_TOP_PX[((frame + 1) % 2) as usize]);
            solve(&mut scrolls);
        }
        MEASURED_DASHBOARD_FRAMES * count as u64
    });
}

#[test]
#[ignore]
fn measure_virtual_list_place_and_emit_at_two_scrolls() {
    measure_list_place_and_emit_at_two_scrolls(true);
}

#[test]
#[ignore]
fn measure_spaced_list_place_and_emit_at_two_scrolls() {
    measure_list_place_and_emit_at_two_scrolls(false);
}

#[test]
#[ignore]
fn measure_virtual_list_with_a_new_range_in_every_frame() {
    measure_list_with_a_new_range_in_every_frame(true);
}

#[test]
#[ignore]
fn measure_spaced_list_with_a_new_range_in_every_frame() {
    measure_list_with_a_new_range_in_every_frame(false);
}

#[test]
#[ignore]
fn measure_scroll_lists_pass0() {
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &build_scroll_lists(), 0).unwrap();
    let view = arena.view();
    let elements = solver.elements().len() as u64;
    let name = format!("{SCROLL_LISTS} lists of {ROWS_PER_LIST} rows Pass 0");
    measure(&name, "element", || {
        for _ in 0..MEASURED_DASHBOARD_FRAMES {
            solver
                .capture_and_validate_pass0(&view, [0, 0], &mut EncodedImages::default())
                .unwrap();
        }
        MEASURED_DASHBOARD_FRAMES * elements
    });
}

#[test]
#[ignore]
fn measure_dashboard_solve_again_at_another_pointer() {
    measure_dashboard_solve_again(
        "dashboard hit test and emit, 1280 px, top, two cards",
        [VIEW_W, VIEW_W],
        [0, 0],
        POINTERS_OVER_TWO_CARDS,
    );
}

#[test]
#[ignore]
fn measure_dashboard_solve_on_an_open_button() {
    let [on_open, _] = find_open_button_centers();
    measure_dashboard_solve(
        "dashboard Passes 1..4 with the owners, 1280 px, top, on an Open button",
        VIEW_W,
        0,
        on_open,
    );
}

#[test]
#[ignore]
fn measure_dashboard_solve_again_between_two_open_buttons() {
    measure_dashboard_solve_again(
        "dashboard hit test and emit with paint, 1280 px, top, two Open buttons",
        [VIEW_W, VIEW_W],
        [0, 0],
        find_open_button_centers(),
    );
}

#[test]
#[ignore]
fn measure_dashboard_draw_on_the_gpu() {
    let name_of_gpu = env::var(GPU_VARIABLE).ok();
    let mut base =
        VulkanBase::create(false, name_of_gpu.as_deref(), &mut StartupTimer::start()).expect("a GPU renders offscreen");
    let CapturedDashboard { mut solver, .. } = capture_dashboard();
    let view_rect = ClipRect::from_viewport(0, 0, DRAW_EXTENT.width as i32, DRAW_EXTENT.height as i32);
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let solved = solver.solve(
        view_rect,
        &ScrollStates::default(),
        -1,
        -1,
        0,
        None,
        None,
        &mut fonts,
        &mut primitives,
    );
    let count = solved.emitted_primitives;
    println!(
        "dashboard draw: {}, {}, {count} primitives, {} dropped",
        base.name_of_gpu(),
        base.driver_info(),
        solved.dropped_primitives
    );
    let name = format!(
        "dashboard draw on the GPU, {}x{}",
        DRAW_EXTENT.width, DRAW_EXTENT.height
    );
    measure_timed_batch(&name, "primitive", count as u64, |draws| {
        let times = base
            .time_offscreen_draws(DRAW_SLOT, DRAW_EXTENT, draws as u32, |slot| {
                slot.primitives[..count].copy_from_slice(&primitives[..count]);
                fonts.glyphs.write_staged(slot.glyph_pages);
                count
            })
            .expect("the GPU draws the dashboard");
        assert_eq!(times.len(), draws, "the GPU writes timestamps");
        times
    });
}

#[test]
#[ignore]
fn measure_dashboard_frame_from_the_bar_and_from_system_memory() {
    let name_of_gpu = env::var(GPU_VARIABLE).ok();
    let mut base =
        VulkanBase::create(false, name_of_gpu.as_deref(), &mut StartupTimer::start()).expect("a GPU renders offscreen");
    let CapturedDashboard { mut solver, .. } = capture_dashboard();
    let view_rect = ClipRect::from_viewport(0, 0, DRAW_EXTENT.width as i32, DRAW_EXTENT.height as i32);
    println!("dashboard frame: {}, {}", base.name_of_gpu(), base.driver_info());
    let Some(samples) = prepare_samples("dashboard frame") else {
        return;
    };
    let mut measure_frame = |memory: &str, base: &mut VulkanBase| {
        let mut fonts = HostFonts::new();
        let mut solve_times = Vec::new();
        let mut count = 0;
        let mut draw_times = base
            .time_offscreen_draws(DRAW_SLOT, DRAW_EXTENT, samples as u32 + 1, |slot| {
                for _ in 0..=samples {
                    solver.clear_solve();
                    let started = Instant::now();
                    let solved = solver.solve(
                        view_rect,
                        &ScrollStates::default(),
                        -1,
                        -1,
                        0,
                        None,
                        None,
                        &mut fonts,
                        &mut *slot.primitives,
                    );
                    solve_times.push(started.elapsed());
                    count = solved.emitted_primitives;
                }
                fonts.glyphs.write_staged(slot.glyph_pages);
                count
            })
            .expect("the GPU draws the dashboard");
        assert_eq!(draw_times.len(), samples + 1, "the GPU writes timestamps");
        solve_times.remove(0);
        draw_times.remove(0);
        let size = format!("{}x{}", DRAW_EXTENT.width, DRAW_EXTENT.height);
        let solve_name = format!("dashboard Passes 1..4 into a slot in {memory}, {size}");
        report_times(&solve_name, "primitive", count as u64, solve_times);
        let draw_name = format!("dashboard draw from {memory}, {size}");
        report_times(&draw_name, "primitive", count as u64, draw_times);
    };
    measure_frame("the BAR", &mut base);
    if base
        .move_buffers_to_system_memory()
        .expect("the ring and the atlas move to system memory")
    {
        measure_frame("system memory", &mut base);
    } else {
        println!("dashboard frame: every host visible type is device local");
    }
}

#[test]
#[ignore]
fn measure_dashboard_solve_cache() {
    let mut view = open_dashboard_view();
    let elements = view.element_count() as u64;
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    let narrower_rect = ClipRect::from_viewport(0, 0, VIEW_W - 1, VIEW_H);
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    let mut solve =
        |view: &mut View, view_rect, pointer_x| view.solve(view_rect, pointer_x, -1, &mut fonts, &mut primitives);
    let solved = solve(&mut view, view_rect, -1);
    println!(
        "dashboard solve cache: {elements} elements, {} primitives kept, {} bytes",
        solved.emitted_primitives,
        solved.emitted_primitives * size_of::<GpuPrimitive>()
    );
    measure("dashboard View::solve, key changes", "element", || {
        for frame in 0..MEASURED_DASHBOARD_FRAMES {
            let rect = if frame % 2 == 0 { narrower_rect } else { view_rect };
            black_box(solve(&mut view, rect, -1));
        }
        MEASURED_DASHBOARD_FRAMES * elements
    });
    solve(&mut view, view_rect, -1);
    solve(&mut view, view_rect, -1);
    measure("dashboard View::solve, second idle frame", "element", || {
        for _ in 0..MEASURED_DASHBOARD_FRAMES {
            view.rewind_solve_cache_to_first_idle_frame();
            black_box(solve(&mut view, view_rect, -1));
        }
        MEASURED_DASHBOARD_FRAMES * elements
    });
    solve(&mut view, view_rect, -1);
    measure("dashboard View::solve, copy", "element", || {
        for _ in 0..MEASURED_DASHBOARD_FRAMES {
            black_box(solve(&mut view, view_rect, -1));
        }
        MEASURED_DASHBOARD_FRAMES * elements
    });
    measure("dashboard View::solve, pointer moves", "element", || {
        for frame in 0..MEASURED_DASHBOARD_FRAMES {
            let pointer_x = if frame % 2 == 0 { OTHER_NO_POINTER } else { -1 };
            black_box(solve(&mut view, view_rect, pointer_x));
        }
        MEASURED_DASHBOARD_FRAMES * elements
    });
}

#[test]
#[ignore]
fn measure_doom_timedemo() {
    let Some(image) = read_doom_image() else {
        return;
    };
    let runs: usize = env::var("NAK_DOOM_RUNS").map_or(3, |value| value.parse().unwrap());
    let timedemo = nak_ui::id("timedemo");
    let click = 301u64;
    let mut times = Vec::new();
    for _ in 0..runs {
        let verified = verify_nak(&image).unwrap();
        let mut instance = NakInstance::new(&verified).unwrap();
        let mut demo = Duration::ZERO;
        let mut instructions = 0u64;
        for call in 0..=click + 5_000 {
            let hover_id = if call == 300 || call == click { timedemo } else { 0 };
            let context = FrameContext {
                viewport_width: 1030,
                viewport_height: 700,
                timestamp_us: 1_000_000 + call * 4_000,
                hover_ids: [hover_id, 0, 0, 0, 0, 0],
                clicked_id: if call == click { timedemo } else { 0 },
                ..FrameContext::default()
            };
            let started = Instant::now();
            let ran = instance.run_render(context, &[]).unwrap();
            if call > click {
                demo += started.elapsed();
                instructions += u64::from(ran);
            }
        }
        let ms = demo.as_secs_f64() * 1e3;
        println!("doom timedemo run: {instructions} instructions in 5000 calls, {ms:.1} ms");
        times.push(ms);
    }
    times.sort_by(f64::total_cmp);
    println!(
        "doom timedemo: {:.3} ms best, {:.3} ms median, {runs} runs",
        times[0],
        times[times.len() / 2]
    );
}

#[test]
#[ignore]
fn measure_doom_place_images() {
    let Some(image) = read_doom_image() else {
        return;
    };
    let created = create_test_instance(&image, None, 0.0);
    let mut view = View::new(
        GuestAddress::file(PathBuf::new()),
        image,
        created,
        None,
        KeyStatus::File,
    );
    view.render(build_view_context(), &mut FrameTimings::default());
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let view_rect = ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H);
    view.solve(view_rect, -1, -1, &mut HostFonts::new(), &mut primitives);
    measure_place_images("doom View::place_images", &mut view, &mut primitives, DOOM_FRAME_BYTES);
}

#[test]
#[ignore]
fn measure_showcase_canvas_place_images() {
    let image = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap().image;
    let created = create_test_instance(&image, None, 0.0);
    let mut view = View::new(
        GuestAddress::file(PathBuf::new()),
        image,
        created,
        None,
        KeyStatus::File,
    );
    view.set_scale(CANVAS_SCALE_PERMILLE);
    let context = FrameContext {
        viewport_width: CANVAS_VIEWPORT[0],
        viewport_height: CANVAS_VIEWPORT[1],
        scale_permille: CANVAS_SCALE_PERMILLE,
        ..FrameContext::default()
    };
    let view_rect = ClipRect::from_viewport(0, 0, CANVAS_VIEWPORT[0].into(), CANVAS_VIEWPORT[1].into());
    let mut primitives = vec![GpuPrimitive::default(); VIEW_PRIMITIVES];
    let mut fonts = HostFonts::new();
    // The guest paints the canvas at the size its watch read in the solve before, so the second render paints 2560x128
    for _ in 0..2 {
        view.render(context, &mut FrameTimings::default());
        view.solve(view_rect, -1, -1, &mut fonts, &mut primitives);
    }
    view.scroll_root_to_element(id(CANVAS_ID_NAME));
    view.solve(view_rect, -1, -1, &mut fonts, &mut primitives);
    measure_place_images(
        "showcase canvas View::place_images, 2560x128",
        &mut view,
        &mut primitives,
        CANVAS_BYTES,
    );
}

#[test]
#[ignore]
fn measure_offscreen_frame_that_creates_its_images() {
    let name_of_gpu = env::var(GPU_VARIABLE).ok();
    let mut base =
        VulkanBase::create(false, name_of_gpu.as_deref(), &mut StartupTimer::start()).expect("a GPU renders offscreen");
    println!("pictures frame: {}, {}", base.name_of_gpu(), base.driver_info());
    let pictures = u64::from(NEW_IMAGES_PER_FRAME);
    let mut view_serial = 0;
    let new_name = format!("offscreen frame with {pictures} new 1x1 pictures");
    measure(&new_name, "picture", || {
        view_serial += 1;
        draw_one_pixel_pictures(&mut base, view_serial, 1);
        pictures
    });
    let mut content = 1;
    let known_name = format!("offscreen frame with {pictures} known 1x1 pictures");
    measure(&known_name, "picture", || {
        content += 1;
        draw_one_pixel_pictures(&mut base, view_serial, content);
        pictures
    });
}

// Copy into a fresh instance on each run so `store_heap_bytes` faults in untouched heap pages like a guest's first response
#[test]
#[ignore]
fn measure_store_heap_bytes_into_fresh_pages() {
    const KIB: u32 = 1024;
    let mut image = counted_loop_image(1);
    set_heap_size(&mut image, 16 * KIB * KIB);
    let header: NakHeader = bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()]);
    let heap_offset = SectionLayout::from_header(&header).unwrap().heap_offset;
    let verified = verify_nak(&image).unwrap();
    for size in [64 * KIB, 256 * KIB, KIB * KIB, 4 * KIB * KIB, 16 * KIB * KIB] {
        let bytes = vec![0x5A; size as usize];
        let name = format!("store_heap_bytes of {} KiB into fresh pages", size / KIB);
        measure_timed_batch(&name, "byte", u64::from(size), |runs| {
            (0..runs)
                .map(|_| {
                    let mut instance = NakInstance::new(&verified).unwrap();
                    let started = Instant::now();
                    instance.store_heap_bytes(heap_offset, black_box(&bytes)).unwrap();
                    started.elapsed()
                })
                .collect()
        });
    }
}
