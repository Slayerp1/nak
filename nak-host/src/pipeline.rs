use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::mem::offset_of;
use std::path::Path;
use std::process::{self, Command};
use std::sync::mpsc;
use std::sync::{Arc, Mutex, Once};
use std::thread;
use std::time::Duration;

use ash::vk;
use nakd::{IO_TIMEOUT, MAX_ACTIVE_CONNECTIONS, Server};

use crate::atlas::{Atlas, BakedAtlas, PIXELS};
use crate::fetch::tests::parse_link;
use crate::fetch::{LoadPayload, LoadResult, RemoteAddress};
use crate::layout::tests::PRIMITIVE_CAPACITY;
use crate::layout::{ClipRect, FontAtlas, LayoutSolveResult, LayoutSolver};
use crate::os_startup::StartupTimer;
use crate::renderer::{CLEAR_RGBA, RendererError, VulkanBase, read_validation_message_count};
use crate::sandbox::test_support::TEST_KEY;
use crate::sandbox::{MAX_FRAME_INSTRUCTIONS, NakInstance, NakVerifyError, verify_nak};
use crate::view::{FrameTimings, View, calculate_hot_frame_instructions};
use nak_abi::{
    ARENA_CODE_OFFSET, DEFAULT_FRAME_ARENA_SIZE, EXT_ACTIVE_PAINT, EXT_HOVER_PAINT, EXT_IDX_SHIFT,
    FRAME_ELEMENTS_OFFSET, FRAME_OUTPUT_ARENA_OVERFLOW, FRAME_OUTPUT_REQUEST_REDRAW, FrameContext,
    GpuPrimitive, LAYOUT_OVERLAY, LAYOUT_RGBA_BUFFER, LAYOUT_ROW, LAYOUT_TEXT_INPUT, LAYOUT_WRAP,
    NAK_SIGNED_HEADER_BYTES, NakHeader, NakManifestSection, OS_PAGE_BYTES, PRIM_KIND_BOX,
    PRIM_KIND_GLYPH_GRAY, PRIM_KIND_ICON_RGBA, PRIM_KIND_SHADOW, SectionLayout,
    TEXT_INPUT_HEADER_BYTES, UiElement, WireRequest, WireResponse, count_ext_record_words,
};
use nak_ui::U32_DIGITS;

pub(crate) const GPU_VARIABLE: &str = "NAK_GPU";
const REQUIRE_GPU_VARIABLE: &str = "NAK_REQUIRE_GPU";
const GUESTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../guests");
const GUEST_BIN_DIR: &str = "target/riscv32im-unknown-none-elf/release";
const HEADER_BYTES: usize = size_of::<NakHeader>();
const E_SHOFF: usize = 32;
const E_SHNUM: usize = 48;
const E_SHSTRNDX: usize = 50;
const SECTION_HEADER_BYTES: usize = 40;
const SH_OFFSET: usize = 16;
const SH_SIZE: usize = 20;
const GREETING_ORIGIN_PX: i32 = 16;
const GREETING_FONT_PX: u16 = 20;
const OFFSCREEN_EXTENT: vk::Extent2D = vk::Extent2D {
    width: 800,
    height: 600,
};
const VIEW_W: u16 = 640;
const VIEW_H: u16 = 480;
const OFFSCREEN_SLOT: usize = 1;
const OUTSIDE_VIEW_PROBE: [i32; 2] = [720, 540];
const TRANSLUCENT_BOX: GpuPrimitive = GpuPrimitive {
    pos: [360.0, 260.0],
    size: [120.0, 60.0],
    bg_color: 0xF38B_A880,
    border_color: 0,
    radius: 0.0,
    shadow_blur: 0.0,
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0),
    border_width: 0.0,
};
const TRANSLUCENT_PROBE: [i32; 2] = [420, 290];
const CLIPPED_BOX: GpuPrimitive = GpuPrimitive {
    pos: [360.0, 360.0],
    size: [120.0, 60.0],
    bg_color: 0xA6E3_A1FF,
    border_color: 0,
    radius: 0.0,
    shadow_blur: 0.0,
    clip_min_xy: GpuPrimitive::pack_xy(420, 0),
    clip_max_xy: GpuPrimitive::pack_xy(470, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0),
    border_width: 0.0,
};
const CLIPPED_OUTSIDE_PROBE: [i32; 2] = [380, 390];
const CLIPPED_INSIDE_PROBE: [i32; 2] = [445, 390];
const BORDERED_BOX: GpuPrimitive = GpuPrimitive {
    pos: [500.0, 40.0],
    size: [120.0, 80.0],
    bg_color: 0xF9E2_AFFF,
    border_color: 0xCBA6_F7FF,
    radius: 20.0,
    shadow_blur: 0.0,
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0),
    border_width: 6.0,
};
const BORDERED_FILL_PROBE: [i32; 2] = [560, 80];
const BORDERED_BORDER_PROBE: [i32; 2] = [502, 80];
const BORDERED_CORNER_PROBE: [i32; 2] = [502, 42];
const PICTURE: GpuPrimitive = GpuPrimitive {
    pos: [500.0, 160.0],
    size: [80.0, 80.0],
    bg_color: GpuPrimitive::pack_xy(2, 2),
    border_color: 0,
    radius: 0.0,
    shadow_blur: 0.0,
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_ICON_RGBA, 0),
    border_width: 0.0,
};
const PICTURE_TEXELS: [u32; 4] = [0xF38B_A8FF, 0xA6E3_A1FF, 0x89B4_FAFF, 0xFAB3_87FF];
const PICTURE_PROBES: [[i32; 2]; 4] = [[520, 180], [560, 180], [520, 220], [560, 220]];
const SHADOW: GpuPrimitive = GpuPrimitive {
    pos: [500.0, 300.0],
    size: [100.0, 60.0],
    bg_color: 0x94E2_D5FF,
    border_color: 0,
    radius: 0.0,
    shadow_blur: 12.0,
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_SHADOW, 0),
    border_width: 0.0,
};
const SHADOW_CORE_PROBE: [i32; 2] = [550, 330];
const SHADOW_BLUR_PROBE: [i32; 2] = [604, 330];
const CHANNEL_TOLERANCE: u8 = 1;
const BLEND_TOLERANCE: f64 = 2.0;
const SHOWCASE_VIEW_W: u16 = 800;
const SHOWCASE_VIEW_H: u16 = 300;
const SHOWCASE_SCROLL_Y: i32 = 10_000;
const SHOWCASE_TALL_VIEW_H: u16 = 800;
const SHOWCASE_ANIMATION_STEP_US: u64 = 2_000;
const SHOWCASE_START_US: u64 = 1_000_000;
const SHOWCASE_FRAME_STEPS: u64 = 20;
const SHOWCASE_GAP_US: u64 = 10_000_000;
const SERVED_NAME: &str = "hello.nak";
const STRESS_PAINTS: usize = 30;
const STRESS_LARGEST_EXT_WORDS: usize = 256;
const DASHBOARD_VIEW_W: u16 = 1280;
const DASHBOARD_VIEW_H: u16 = 800;
const DASHBOARD_CARDS: usize = 10_000;
const DASHBOARD_CARD_ELEMENTS: usize = 10;
const DASHBOARD_CARDS_WITH_NOTE: usize = DASHBOARD_CARDS / 8 * 5;
const DASHBOARD_PAGE_ELEMENTS: usize = 19;
const DASHBOARD_SCROLL_Y: i32 = 500;
const DASHBOARD_VALUE_OFFSET: usize = 4;
const DASHBOARD_VALUE_DIGITS: [usize; 3] = [1, 2, 5];
const LOAD_WAIT: Duration = Duration::from_secs(5);

pub(crate) fn build_guests() {
    static BUILD_GUESTS: Once = Once::new();
    BUILD_GUESTS.call_once(|| {
        let output = Command::new(env!("CARGO"))
            .current_dir(GUESTS_DIR)
            .args(["build", "--release", "--offline"])
            .env("CARGO_INCREMENTAL", "0")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("spawn cargo for the guests workspace");
        assert!(
            output.status.success(),
            "guest build failed\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    });
}

pub(crate) fn read_guest_elf(name: &str) -> Vec<u8> {
    fs::read(Path::new(GUESTS_DIR).join(GUEST_BIN_DIR).join(name))
        .expect("read the guest ELF, build guests/ first")
}

pub(crate) fn filter_primitives(primitives: &[GpuPrimitive], kind: u32) -> Vec<&GpuPrimitive> {
    primitives
        .iter()
        .filter(|primitive| primitive.kind_and_offset >> 24 == kind)
        .collect()
}

fn create_guest_instance(name: &str) -> NakInstance {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).expect("pack the guest ELF");
    let verified = verify_nak(&packed.image).expect("the packed image verifies");
    NakInstance::new(&verified).expect("create the sandbox")
}

fn render_frame(
    instance: &mut NakInstance,
    solver: &mut LayoutSolver,
    ctx: FrameContext,
) -> FrameContext {
    instance.run_render(ctx).expect("the frame renders");
    let view = instance.view();
    solver
        .capture_and_validate_pass0(&view)
        .expect("the frame passes Pass 0");
    view.read_frame_context()
}

fn read_element_text(instance: &NakInstance, solver: &LayoutSolver, index: usize) -> String {
    let view = instance.view();
    let element = solver.elements()[index];
    let frame_bytes_used = view.read_frame_context().frame_bytes_used;
    let bytes = view
        .slice(element.text_offset, element.text_len, frame_bytes_used)
        .expect("the text slice is readable");
    String::from_utf8(bytes.to_vec()).unwrap()
}

fn find_section_header(elf: &[u8], name: &str) -> usize {
    let shoff = read_u32(elf, E_SHOFF) as usize;
    let shnum = usize::from(read_u16(elf, E_SHNUM));
    let shstrndx = usize::from(read_u16(elf, E_SHSTRNDX));
    let header_at = |i: usize| shoff + i * SECTION_HEADER_BYTES;
    let names = read_u32(elf, header_at(shstrndx) + SH_OFFSET) as usize;
    (0..shnum)
        .map(header_at)
        .find(|&at| {
            let start = names + read_u32(elf, at) as usize;
            elf[start..].starts_with(name.as_bytes()) && elf[start + name.len()] == 0
        })
        .unwrap_or_else(|| panic!("the ELF has no {name} section"))
}

fn read_section_size(elf: &[u8], name: &str) -> u32 {
    read_u32(elf, find_section_header(elf, name) + SH_SIZE)
}

fn read_section_bytes<'a>(elf: &'a [u8], name: &str) -> &'a [u8] {
    let at = find_section_header(elf, name);
    let offset = read_u32(elf, at + SH_OFFSET) as usize;
    &elf[offset..offset + read_u32(elf, at + SH_SIZE) as usize]
}

fn read_u32(elf: &[u8], at: usize) -> u32 {
    u32::from_le_bytes(elf[at..at + 4].try_into().unwrap())
}

fn read_u16(elf: &[u8], at: usize) -> u16 {
    u16::from_le_bytes(elf[at..at + 2].try_into().unwrap())
}

fn round_to_page(size: u32) -> u32 {
    size.next_multiple_of(OS_PAGE_BYTES)
}

struct InkPixel {
    x: i32,
    y: i32,
    coverage: u8,
}

fn rasterize_glyph(glyph: &GpuPrimitive) -> Vec<InkPixel> {
    let [x, y] = glyph.pos.map(|coordinate| coordinate as i32);
    let [width, height] = glyph.size.map(|extent| extent as usize);
    let offset = (glyph.kind_and_offset & 0x00FF_FFFF) as usize;
    assert!(
        offset + width * height <= PIXELS.len(),
        "{glyph:?} reads past the baked pixels"
    );
    let clip = ClipRect {
        min_x: (glyph.clip_min_xy & 0xFFFF) as i32,
        min_y: (glyph.clip_min_xy >> 16) as i32,
        max_x: (glyph.clip_max_xy & 0xFFFF) as i32,
        max_y: (glyph.clip_max_xy >> 16) as i32,
    };
    PIXELS[offset..offset + width * height]
        .iter()
        .enumerate()
        .filter(|&(_, &coverage)| coverage != 0)
        .map(|(index, &coverage)| InkPixel {
            x: x + (index % width) as i32,
            y: y + (index / width) as i32,
            coverage,
        })
        .filter(|pixel| clip.contains(pixel.x, pixel.y))
        .collect()
}

fn unpack_rgba(color: u32) -> [u8; 4] {
    color.to_be_bytes()
}

fn solve_view(solver: &mut LayoutSolver, view_rect: ClipRect, scroll_y: i32) -> LayoutSolveResult {
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    solver.solve(
        view_rect,
        scroll_y,
        0,
        0,
        0,
        None,
        None,
        &BakedAtlas,
        &mut primitives,
    )
}

fn calculate_text_bytes(solver: &LayoutSolver) -> u32 {
    solver
        .elements()
        .iter()
        .map(|element| element.text_len)
        .sum()
}

fn find_element_by_text(instance: &NakInstance, solver: &LayoutSolver, text: &str) -> usize {
    (0..solver.elements().len())
        .find(|&index| {
            let element = solver.elements()[index];
            element.text_len > 0
                && element.layout_flags & LAYOUT_RGBA_BUFFER == 0
                && read_element_text(instance, solver, index) == text
        })
        .unwrap_or_else(|| panic!("no element shows {text:?}"))
}

fn find_modal_backdrop(solver: &LayoutSolver) -> Option<usize> {
    let elements = solver.elements();
    (1..elements.len())
        .filter(|&index| elements[index].parent_idx == 0)
        .nth(1)
}

fn calculate_node_center(solver: &LayoutSolver, index: usize) -> [i32; 2] {
    let rect = solver.get_node_rect(index);
    [rect.x + rect.w / 2, rect.y + rect.h / 2]
}

#[test]
fn pipeline_a_real_guest_packs_verifies_renders_three_frames_and_lays_out_with_zero_copy_text() {
    build_guests();
    let elf = read_guest_elf("hello");
    let packed = nak_pack::pack(&elf, &TEST_KEY).expect("pack the hello ELF");
    let image = &packed.image;

    let verified = verify_nak(image).expect("the packed image verifies");
    let header: NakHeader = bytemuck::pod_read_unaligned(&image[..HEADER_BYTES]);
    let manifest: NakManifestSection =
        bytemuck::pod_read_unaligned(read_section_bytes(&elf, ".nak_manifest"));
    assert_eq!(
        (header.app_id, header.app_version, header.permissions),
        (manifest.app_id, manifest.app_version, manifest.permissions)
    );
    assert_eq!(
        (header.stack_size, header.frame_arena_size, header.heap_size),
        (
            round_to_page(manifest.stack_size),
            round_to_page(manifest.frame_arena_size),
            round_to_page(manifest.heap_size)
        )
    );
    assert_eq!(
        (header.code_size, header.rodata_size, header.bss_size),
        (
            read_section_size(&elf, ".text"),
            read_section_size(&elf, ".rodata"),
            read_section_size(&elf, ".bss")
        )
    );
    let layout = SectionLayout::from_header(&header).unwrap();
    let mut instance = NakInstance::new(&verified).expect("create the sandbox");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_w: 800,
        viewport_h: 600,
        ..FrameContext::default()
    };

    let frame = render_frame(&mut instance, &mut solver, viewport);
    assert_eq!(frame.output_flags, 0);
    let atlas = BakedAtlas;
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut primitives,
    );
    assert!(solved.emitted_primitives > 0);
    let elements = solver.elements();
    assert_eq!(elements.len(), 5);
    let (greeting, clicks, letter) = (elements[1], elements[3], elements[4]);
    let button_id = elements[2].id;
    assert_ne!(button_id, 0);
    let tail_offset = frame.frame_arena_offset + frame.frame_arena_size - frame.frame_bytes_used;
    assert!(
        (layout.rodata_offset..layout.rodata_offset + layout.rodata_size)
            .contains(&greeting.text_offset)
    );
    assert_eq!(frame.frame_bytes_used, clicks.text_len + letter.text_len);
    assert!(clicks.text_offset >= tail_offset);
    assert!(letter.text_offset >= tail_offset);
    assert_eq!(read_element_text(&instance, &solver, 1), "hello from nak");
    assert_eq!(read_element_text(&instance, &solver, 3), "clicks: 0");
    assert_eq!(read_element_text(&instance, &solver, 4), "A");

    let click = FrameContext {
        clicked_id: button_id,
        ..viewport
    };
    render_frame(&mut instance, &mut solver, click);
    assert_eq!(read_element_text(&instance, &solver, 3), "clicks: 1");
    assert_eq!(read_element_text(&instance, &solver, 4), "B");
    render_frame(&mut instance, &mut solver, viewport);
    assert_eq!(read_element_text(&instance, &solver, 3), "clicks: 1");

    let mut tampered = image.clone();
    let code_size = offset_of!(NakHeader, code_size);
    tampered[code_size..code_size + 4].copy_from_slice(&(header.code_size + 4).to_le_bytes());
    assert_eq!(
        verify_nak(&tampered).err(),
        Some(NakVerifyError::LengthMismatch {
            expected: image.len() as u64 + 4,
            actual: image.len() as u64,
        })
    );

    let entry = packed
        .symbols
        .iter()
        .find(|s| s.name == "nak_render")
        .expect("nak_render is in the symbols");
    assert_eq!(entry.addr, ARENA_CODE_OFFSET + header.entry_offset);
}

#[test]
fn flipping_one_bit_in_any_byte_of_the_packed_hello_image_fails_verification() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack the hello ELF");
    let mut tampered = packed.image;
    verify_nak(&tampered).expect("the untouched image verifies");
    let mut misjudged = Vec::new();
    for offset in 0..tampered.len() {
        let mask = 1 << (offset % 8);
        tampered[offset] ^= mask;
        let rejection = verify_nak(&tampered).err();
        let is_expected = match rejection {
            None => false,
            Some(NakVerifyError::BadSignature) => true,
            Some(_) => offset < NAK_SIGNED_HEADER_BYTES,
        };
        if !is_expected {
            misjudged.push(format!("{offset} {rejection:?}"));
        }
        tampered[offset] ^= mask;
    }
    assert!(
        misjudged.is_empty(),
        "bit flips at {misjudged:?} of {} bytes verify or fail without BadSignature",
        tampered.len()
    );
}

#[test]
fn hello_served_by_nakd_loads_verified_over_nak_and_lays_out_its_frame() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack the hello ELF");
    let dir = env::temp_dir().join(format!("nak-pipeline-nakd-{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the served directory");
    fs::write(dir.join(SERVED_NAME), &packed.image).expect("write hello.nak");
    let bind = "127.0.0.1:0".parse().expect("a loopback address");
    let server = Server::bind(&dir, bind, MAX_ACTIVE_CONNECTIONS, IO_TIMEOUT).expect("bind nakd");
    let addr = server.read_local_addr().expect("read the nakd address");
    thread::spawn(move || server.serve());

    let header: NakHeader = bytemuck::pod_read_unaligned(&packed.image[..HEADER_BYTES]);
    let remote = parse_link(addr, Some(&header.pubkey));
    let link = remote.to_string();
    let (load_sender, loads) = mpsc::channel::<LoadResult>();
    let mut view = View::open_remote(remote, &load_sender, &Arc::new(Mutex::new(None)));
    let result = loads
        .recv_timeout(LOAD_WAIT)
        .expect("the fetch thread reports");
    assert!(view.holds_load_ticket(result.ticket));
    let LoadPayload::Image(outcome) = result.payload else {
        panic!("the fetch thread reports an image");
    };
    view.finish_load(outcome);
    fs::remove_dir_all(&dir).expect("remove the served directory");

    let guest = view.get_guest().expect("the image loads");
    assert_eq!(view.get_address(), link);
    assert_eq!(guest.format_key_status().as_deref(), Some("Verified"));
    assert_eq!(guest.get_image_len(), packed.image.len());
    assert_eq!(
        guest.calculate_tx_bytes(),
        Some(size_of::<WireRequest>() + SERVED_NAME.len())
    );
    assert_eq!(
        guest.calculate_rx_bytes(),
        Some(size_of::<WireResponse>() + packed.image.len())
    );
    let timings = guest
        .get_timings()
        .expect("a remote load keeps its timings");
    assert!(timings.connect_us <= timings.first_byte_us);
    assert!(timings.first_byte_us <= timings.total_us);

    let viewport = FrameContext {
        viewport_w: 800,
        viewport_h: 600,
        ..FrameContext::default()
    };
    view.render(viewport, &mut FrameTimings::default());
    assert!(view.is_running());
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = view.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        -1,
        -1,
        &mut primitives,
    );
    assert!(solved.emitted_primitives > 0);
    assert_eq!(view.count_elements(), 5);
}

// Catches a crash banner that never names the faulting function, a table of another build or with a control character in a name that reaches the banner, and a late table taken by the View a Reload replaced.
#[test]
fn a_crashed_guest_names_its_function_from_the_symbol_table_of_its_own_build() {
    build_guests();
    let hang = nak_pack::pack(&read_guest_elf("hang"), &TEST_KEY).expect("pack the hang ELF");
    let hello = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack the hello ELF");
    let named = hang.format_symbols();
    let tables = [
        ("named", named.clone()),
        (
            "flipped",
            named.replacen("nak_render", "nak_\u{7}render", 1),
        ),
        ("foreign", hello.format_symbols()),
    ];
    let dir = env::temp_dir().join(format!("nak-pipeline-symbols-{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the served directory");
    for (stem, table) in &tables {
        fs::write(dir.join(format!("{stem}.nak")), &hang.image).expect("write the image");
        fs::write(dir.join(format!("{stem}.sym")), table).expect("write the symbol table");
    }
    let bind = "127.0.0.1:0".parse().expect("a loopback address");
    let server = Server::bind(&dir, bind, MAX_ACTIVE_CONNECTIONS, IO_TIMEOUT).expect("bind nakd");
    let addr = server.read_local_addr().expect("read the nakd address");
    thread::spawn(move || server.serve());

    let (load_sender, loads) = mpsc::channel::<LoadResult>();
    let wake = Arc::new(Mutex::new(None));
    let crash = |view: &mut View| {
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.request_fault_symbol(&load_sender, &wake);
    };
    let deliver = |view: &mut View| {
        let result = loads
            .recv_timeout(LOAD_WAIT)
            .expect("the fetch thread reports");
        let is_held = view.holds_load_ticket(result.ticket);
        if is_held {
            match result.payload {
                LoadPayload::Image(outcome) => view.finish_load(outcome),
                LoadPayload::Symbol(symbol) => view.finish_fault_symbol(symbol),
            }
        }
        is_held
    };
    let open = |stem: &str| {
        let remote = RemoteAddress::parse(&format!("nak://{addr}/{stem}")).expect("a test link");
        let mut view = View::open_remote(remote, &load_sender, &wake);
        assert!(deliver(&mut view));
        crash(&mut view);
        view
    };
    let read_banner = |view: &View| view.get_banner().expect("the guest stopped").text;
    let names_render = |view: &View| read_banner(view).contains("(nak_render+0x");

    let mut local = View::open_file(&dir.join("named.nak")).expect("open the local guest");
    crash(&mut local);
    assert!(names_render(&local), "{}", read_banner(&local));

    let mut served = open("named");
    assert!(!names_render(&served), "{}", read_banner(&served));
    assert!(deliver(&mut served));
    assert!(names_render(&served), "{}", read_banner(&served));

    let mut local_foreign =
        View::open_file(&dir.join("foreign.nak")).expect("open the local guest");
    crash(&mut local_foreign);
    let mut bare_views = vec![("local foreign", local_foreign)];
    for stem in ["flipped", "foreign"] {
        let mut view = open(stem);
        assert!(deliver(&mut view));
        bare_views.push((stem, view));
    }
    for (label, view) in &bare_views {
        let banner = read_banner(view);
        assert!(
            banner.contains("pc 0x") && !banner.contains("+0x"),
            "{label}: {banner}"
        );
    }

    let mut reloaded = open("named");
    assert!(reloaded.reload(&load_sender, &wake));
    let mut stale_ticket = None;
    for _ in 0..2 {
        let result = loads
            .recv_timeout(LOAD_WAIT)
            .expect("the fetch thread reports");
        match result.payload {
            LoadPayload::Image(outcome) => reloaded.finish_load(outcome),
            LoadPayload::Symbol(_) => stale_ticket = Some(result.ticket),
        }
    }
    let stale_ticket = stale_ticket.expect("the table asked for before the Reload arrives");
    crash(&mut reloaded);
    assert!(!reloaded.holds_load_ticket(stale_ticket));
    assert!(deliver(&mut reloaded));
    assert!(names_render(&reloaded), "{}", read_banner(&reloaded));
    fs::remove_dir_all(&dir).expect("remove the served directory");
}

// Catches an overflow that leaves half an element or text behind, a heap counter that starts again between frames, a paint with no room in the ext table that drops the elements after it or raises the overflow flag, and a table that loses or moves its records when it grows.
#[test]
fn stress_guest_overflows_cleanly_keeps_its_heap_counter_and_its_elements_when_paints_lack_room() {
    build_guests();
    let elf = read_guest_elf("stress");
    let packed = nak_pack::pack(&elf, &TEST_KEY).expect("pack the stress ELF");
    let verified = verify_nak(&packed.image).expect("the packed image verifies");
    let header: NakHeader = bytemuck::pod_read_unaligned(&packed.image[..HEADER_BYTES]);
    let manifest: NakManifestSection =
        bytemuck::pod_read_unaligned(read_section_bytes(&elf, ".nak_manifest"));
    assert_eq!(
        header.frame_arena_size,
        round_to_page(manifest.frame_arena_size)
    );
    assert_ne!(header.frame_arena_size, DEFAULT_FRAME_ARENA_SIZE);
    let layout = SectionLayout::from_header(&header).unwrap();
    let mut instance = NakInstance::new(&verified).expect("create the sandbox");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_w: 800,
        viewport_h: 600,
        ..FrameContext::default()
    };

    let frame = render_frame(&mut instance, &mut solver, viewport);
    assert_ne!(frame.output_flags & FRAME_OUTPUT_ARENA_OVERFLOW, 0);
    assert_eq!(
        frame.element_count,
        (frame.frame_arena_size - FRAME_ELEMENTS_OFFSET - frame.frame_bytes_used)
            / size_of::<UiElement>() as u32
    );
    assert_eq!(calculate_text_bytes(&solver), frame.frame_bytes_used);
    let text = read_element_text(&instance, &solver, 0);
    let addr = text
        .strip_prefix("frames: 1 at 0x")
        .and_then(|hex| u32::from_str_radix(hex, 16).ok())
        .unwrap_or_else(|| panic!("unexpected first frame text {text:?}"));
    assert!((layout.heap_offset..layout.heap_offset + layout.heap_size).contains(&addr));

    let frame = render_frame(&mut instance, &mut solver, viewport);
    assert_eq!(
        read_element_text(&instance, &solver, 0),
        format!("frames: 2 at {addr:#x}")
    );
    assert_ne!(frame.output_flags & FRAME_OUTPUT_ARENA_OVERFLOW, 0);
    let element_bytes = frame.element_count * size_of::<UiElement>() as u32;
    let free_bytes =
        frame.frame_arena_size - FRAME_ELEMENTS_OFFSET - element_bytes - frame.frame_bytes_used;
    assert!(free_bytes < (size_of::<UiElement>() + U32_DIGITS) as u32);
    assert_eq!(calculate_text_bytes(&solver), frame.frame_bytes_used);
    let arena_end = frame.frame_arena_offset + frame.frame_arena_size;
    let numbers: Vec<usize> = (1..solver.elements().len())
        .filter(|&index| solver.elements()[index].text_len > 0)
        .collect();
    assert!(!numbers.is_empty());
    for (offset, &index) in numbers.iter().enumerate() {
        let element = solver.elements()[index];
        assert!(element.text_offset >= arena_end - frame.frame_bytes_used);
        assert!(element.text_offset + element.text_len <= arena_end);
        assert_eq!(
            read_element_text(&instance, &solver, index),
            (u32::MAX - offset as u32).to_string()
        );
    }

    let frame = render_frame(&mut instance, &mut solver, viewport);
    assert_ne!(frame.output_flags & FRAME_OUTPUT_ARENA_OVERFLOW, 0);
    assert_eq!(frame.element_count, 1);
    assert_eq!(
        read_element_text(&instance, &solver, 0),
        format!("frames: 3 at {addr:#x}")
    );
    assert_eq!(calculate_text_bytes(&solver), frame.frame_bytes_used);

    let frame = render_frame(&mut instance, &mut solver, viewport);
    assert_eq!(frame.output_flags & FRAME_OUTPUT_ARENA_OVERFLOW, 0);
    assert_eq!(frame.element_count as usize, 1 + STRESS_PAINTS);
    let record_words = count_ext_record_words(EXT_HOVER_PAINT | EXT_ACTIVE_PAINT);
    let painted = STRESS_LARGEST_EXT_WORDS / record_words;
    assert_eq!(frame.ext_count as usize, painted * record_words);
    let view = instance.view();
    let table = view
        .slice(
            frame.ext_offset,
            frame.ext_count * 4,
            frame.frame_bytes_used,
        )
        .expect("the ext table is readable");
    let words: Vec<u32> = table
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    let colors: Vec<[u32; 2]> = solver.elements()[1..]
        .iter()
        .map(
            |element| match (element.layout_flags >> EXT_IDX_SHIFT) as usize {
                0 => [0; 2],
                ext_idx => {
                    let record = &words[ext_idx - 1..][..record_words];
                    [record[1], record[record_words - 1]]
                }
            },
        )
        .collect();
    let expected: Vec<[u32; 2]> = (1..=STRESS_PAINTS as u32)
        .map(|color| {
            if color as usize <= painted {
                [color; 2]
            } else {
                [0; 2]
            }
        })
        .collect();
    assert_eq!(colors, expected);
}

// Catches card values with their digits in the wrong order, a wrong text length, a number that overwrites the one before it, a dashboard frame that crosses the hot mark, a sink that writes the record of every button again where 10,000 buttons share one, an ext table that starts unaligned after the odd digits of the first value, a count field or clicks label with the wrong text, a bar that scrolls away with the cards, and a card whose height leaves out a line of its title or note.
#[test]
fn dashboard_renders_ten_thousand_cards_under_the_hot_mark_with_every_value_in_decimal() {
    let mut instance = create_guest_instance("dashboard");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_w: DASHBOARD_VIEW_W,
        viewport_h: DASHBOARD_VIEW_H,
        ..FrameContext::default()
    };

    let instructions = instance
        .run_render(viewport)
        .expect("the dashboard renders inside its fuel")
        .instructions;
    assert!(
        instructions < calculate_hot_frame_instructions(MAX_FRAME_INSTRUCTIONS),
        "the dashboard ran {instructions} instructions"
    );
    solver
        .capture_and_validate_pass0(&instance.view())
        .expect("the frame passes Pass 0");
    let count_idx = solver
        .elements()
        .iter()
        .position(|element| element.layout_flags & LAYOUT_TEXT_INPUT != 0)
        .expect("the dashboard bar has a count field");
    let count_elem = solver.elements()[count_idx];
    let count_text_offset = count_elem.text_offset + TEXT_INPUT_HEADER_BYTES as u32;
    let count_bytes = instance
        .view()
        .slice(count_text_offset, count_elem.text_len, 0)
        .expect("the count field slice is readable");
    assert_eq!(count_bytes, b"10000");
    assert_eq!(
        read_element_text(&instance, &solver, count_idx + 1),
        "cards"
    );
    let last_text_idx = solver.elements().len() - 2;
    assert_eq!(
        read_element_text(&instance, &solver, last_text_idx),
        "clicks: 0"
    );
    let elements = solver.elements();
    assert_eq!(
        elements.len(),
        DASHBOARD_CARD_ELEMENTS * DASHBOARD_CARDS
            + DASHBOARD_CARDS_WITH_NOTE
            + DASHBOARD_PAGE_ELEMENTS
    );
    let records: BTreeSet<u32> = elements
        .iter()
        .map(|element| element.layout_flags >> EXT_IDX_SHIFT)
        .filter(|&ext_idx| ext_idx != 0)
        .collect();
    let ext_count = instance.view().read_frame_context().ext_count;
    assert_eq!((records.len(), ext_count), (2, 14));
    let grid = elements
        .iter()
        .position(|element| {
            element.layout_flags & (LAYOUT_ROW | LAYOUT_WRAP) == (LAYOUT_ROW | LAYOUT_WRAP)
        })
        .expect("the dashboard lays its cards out in a wrapping grid");
    let panels: Vec<usize> = (grid + 1..elements.len())
        .filter(|&index| elements[index].parent_idx as usize == grid)
        .collect();
    assert_eq!(panels.len(), DASHBOARD_CARDS);
    let mut digit_counts = BTreeSet::new();
    for (card, &panel) in panels.iter().enumerate() {
        let expected = (card as u32 * 7919 % 100_000).to_string();
        let value = read_element_text(&instance, &solver, panel + DASHBOARD_VALUE_OFFSET);
        assert_eq!(value, expected, "the value of card {card}");
        digit_counts.insert(expected.len());
    }
    assert!(
        DASHBOARD_VALUE_DIGITS
            .iter()
            .all(|digits| digit_counts.contains(digits))
    );
    let view_rect = ClipRect::from_viewport(
        0,
        0,
        i32::from(DASHBOARD_VIEW_W),
        i32::from(DASHBOARD_VIEW_H),
    );
    solve_view(&mut solver, view_rect, 0);
    let pinned_bar = solver
        .elements()
        .iter()
        .position(|element| element.parent_idx == 0 && element.layout_flags & LAYOUT_OVERLAY != 0)
        .expect("the dashboard pins its bar over the cards");
    let bar_rect = solver.get_node_rect(pinned_bar);
    assert_eq!(
        [bar_rect.x, bar_rect.y, bar_rect.w, bar_rect.h],
        [0, 0, 1280, 52]
    );
    assert_eq!(solver.get_node_rect(pinned_bar + 2).h, 24);
    let card0_rect = solver.get_node_rect(panels[0]);
    assert_eq!([card0_rect.x, card0_rect.y, card0_rect.w], [16, 52, 220]);
    let card_heights: Vec<i32> = panels[..8]
        .iter()
        .map(|&panel| solver.get_node_rect(panel).h)
        .collect();
    assert_eq!(card_heights, [166, 259, 225, 180, 256, 180, 309, 258]);

    solve_view(&mut solver, view_rect, DASHBOARD_SCROLL_Y);
    let scrolled_bar = solver.get_node_rect(pinned_bar);
    assert_eq!([scrolled_bar.y, scrolled_bar.h], [0, 52]);
    assert_eq!(solver.get_node_rect(panels[0]).y, 52 - DASHBOARD_SCROLL_Y);
}

// Catches a guest that emits the modal anywhere but last under the root, and a solver that scrolls an overlay child of the root or lets a click inside the panel reach the backdrop
#[test]
fn showcase_modal_keeps_panel_clicks_closes_on_the_backdrop_and_covers_the_viewport_at_any_scroll()
{
    let mut instance = create_guest_instance("showcase");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_w: SHOWCASE_VIEW_W,
        viewport_h: SHOWCASE_VIEW_H,
        ..FrameContext::default()
    };
    let [view_w, view_h] = [SHOWCASE_VIEW_W, SHOWCASE_VIEW_H].map(i32::from);
    let view_rect = ClipRect::from_viewport(0, 0, view_w, view_h);

    render_frame(&mut instance, &mut solver, viewport);
    solve_view(&mut solver, view_rect, 0);
    assert_eq!(find_modal_backdrop(&solver), None);
    let open_button = find_element_by_text(&instance, &solver, "Open Modal");
    let [x, y] = calculate_node_center(&solver, open_button);
    let open_modal = solver.hit_test(x, y);
    assert_ne!(open_modal, 0);

    let open = FrameContext {
        clicked_id: open_modal,
        ..viewport
    };
    render_frame(&mut instance, &mut solver, open);
    solve_view(&mut solver, view_rect, 0);
    let backdrop = find_modal_backdrop(&solver).expect("Open Modal opens the modal");
    let backdrop_id = solver.elements()[backdrop].id;
    let panel_id = solver.elements()[backdrop + 1].id;
    assert_ne!(panel_id, backdrop_id);
    let title = find_element_by_text(&instance, &solver, "Modal");
    assert_eq!(solver.elements()[title].id, 0);
    let [x, y] = calculate_node_center(&solver, title);
    let panel_click = solver.hit_test(x, y);
    assert_eq!(panel_click, panel_id);

    let click_panel = FrameContext {
        clicked_id: panel_click,
        ..viewport
    };
    render_frame(&mut instance, &mut solver, click_panel);
    solve_view(&mut solver, view_rect, 0);
    assert_eq!(find_modal_backdrop(&solver), Some(backdrop));

    let backdrop_click = solver.hit_test(4, 4);
    assert_eq!(backdrop_click, backdrop_id);
    let click_backdrop = FrameContext {
        clicked_id: backdrop_click,
        ..viewport
    };
    render_frame(&mut instance, &mut solver, click_backdrop);
    solve_view(&mut solver, view_rect, 0);
    assert_eq!(find_modal_backdrop(&solver), None);

    render_frame(&mut instance, &mut solver, open);
    let solved = solve_view(&mut solver, view_rect, SHOWCASE_SCROLL_Y);
    assert!(solved.content_h > view_h);
    assert!(solver.get_node_rect(1).y < 0);
    let backdrop = find_modal_backdrop(&solver).expect("Open Modal opens the modal again");
    let rect = solver.get_node_rect(backdrop);
    assert_eq!([rect.x, rect.y, rect.w, rect.h], [0, 0, view_w, view_h]);
    for [x, y] in [
        [0, 0],
        [view_w - 1, 0],
        [0, view_h - 1],
        [view_w - 1, view_h - 1],
    ] {
        assert_eq!(solver.hit_test(x, y), backdrop_id);
    }
}

// Catches an animation that adds the time before its press, jumps after a long gap or keeps moving once closed, and a value text whose parts come out of order.
#[test]
fn showcase_animation_steps_with_the_clock_caps_a_long_gap_and_stops_where_it_was_closed() {
    let mut instance = create_guest_instance("showcase");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_w: SHOWCASE_VIEW_W,
        viewport_h: SHOWCASE_TALL_VIEW_H,
        timestamp_us: SHOWCASE_START_US,
        ..FrameContext::default()
    };
    let view_rect = ClipRect::from_viewport(
        0,
        0,
        i32::from(SHOWCASE_VIEW_W),
        i32::from(SHOWCASE_TALL_VIEW_H),
    );

    render_frame(&mut instance, &mut solver, viewport);
    solve_view(&mut solver, view_rect, 0);
    find_element_by_text(&instance, &solver, "400 / 1000");
    let label = find_element_by_text(&instance, &solver, "Animate");
    let [x, y] = calculate_node_center(&solver, label);
    let animate = solver.hit_test(x, y);
    assert_ne!(animate, 0);

    let mut timestamp_us = SHOWCASE_START_US + SHOWCASE_GAP_US;
    let press = FrameContext {
        clicked_id: animate,
        timestamp_us,
        ..viewport
    };
    let frame = render_frame(&mut instance, &mut solver, press);
    assert_ne!(frame.output_flags & FRAME_OUTPUT_REQUEST_REDRAW, 0);
    find_element_by_text(&instance, &solver, "400 / 1000");

    timestamp_us += SHOWCASE_FRAME_STEPS * SHOWCASE_ANIMATION_STEP_US;
    let step = FrameContext {
        timestamp_us,
        ..viewport
    };
    render_frame(&mut instance, &mut solver, step);
    find_element_by_text(&instance, &solver, "420 / 1000");

    timestamp_us += SHOWCASE_GAP_US;
    let gap = FrameContext {
        timestamp_us,
        ..viewport
    };
    render_frame(&mut instance, &mut solver, gap);
    find_element_by_text(&instance, &solver, "470 / 1000");

    timestamp_us += SHOWCASE_FRAME_STEPS * SHOWCASE_ANIMATION_STEP_US;
    let close = FrameContext {
        clicked_id: animate,
        timestamp_us,
        ..viewport
    };
    let frame = render_frame(&mut instance, &mut solver, close);
    assert_eq!(frame.output_flags & FRAME_OUTPUT_REQUEST_REDRAW, 0);
    find_element_by_text(&instance, &solver, "470 / 1000");
}

#[test]
fn hello_text_rasterized_from_the_baked_atlas_sits_on_its_baseline_and_inks_every_glyph() {
    let mut instance = create_guest_instance("hello");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_w: 800,
        viewport_h: 600,
        ..FrameContext::default()
    };
    render_frame(&mut instance, &mut solver, viewport);
    let atlas = BakedAtlas;
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        0,
        0,
        0,
        0,
        None,
        None,
        &atlas,
        &mut primitives,
    );

    let first_line_bottom = GREETING_ORIGIN_PX + atlas.line_height(GREETING_FONT_PX);
    let baseline = GREETING_ORIGIN_PX + atlas.ascent(GREETING_FONT_PX);
    let mut first_line_ink: Option<[i32; 4]> = None;
    let mut first_line_last_glyph = None;
    for glyph in filter_primitives(
        &primitives[..solved.emitted_primitives],
        PRIM_KIND_GLYPH_GRAY,
    ) {
        let ink = rasterize_glyph(glyph);
        assert!(!ink.is_empty(), "{glyph:?} lands no ink inside its clip");
        if glyph.pos[1] >= first_line_bottom as f32 {
            continue;
        }
        first_line_last_glyph = Some(glyph);
        for InkPixel { x, y, .. } in ink {
            let [min_x, min_y, max_x, max_y] = first_line_ink.unwrap_or([x, y, x, y]);
            first_line_ink = Some([min_x.min(x), min_y.min(y), max_x.max(x), max_y.max(y)]);
        }
    }
    let [ink_min_x, ink_min_y, ink_max_x, ink_max_y] =
        first_line_ink.expect("the greeting has ink");
    let last_glyph = first_line_last_glyph.expect("the greeting has glyphs");
    assert!(
        ink_min_x >= GREETING_ORIGIN_PX - 1
            && ink_min_y >= GREETING_ORIGIN_PX - 1
            && ink_max_y <= first_line_bottom + 1,
        "the greeting ink spans x from {ink_min_x} and y {ink_min_y}..={ink_max_y}"
    );
    assert_eq!(ink_max_y, baseline - 1);
    assert_eq!(
        ink_min_x,
        GREETING_ORIGIN_PX + i32::from(atlas.glyph_metrics('h', GREETING_FONT_PX, 0).bearing_x)
    );
    assert_eq!(
        ink_max_x,
        last_glyph.pos[0] as i32 + last_glyph.size[0] as i32 - 1
    );
}

// Catches a wrong channel order in the shader output, a wrong blend factor for premultiplied alpha, a wrong clip packing, a wrong ring slot address and a primitive field read from the wrong word, all in one GPU frame.
#[test]
fn pipeline_c_the_gpu_draws_the_hello_frame_offscreen_where_the_software_raster_puts_it() {
    let name_of_gpu = env::var(GPU_VARIABLE).ok();
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let mut base =
        match VulkanBase::create(true, name_of_gpu.as_deref(), &mut StartupTimer::start()) {
            Ok(base) => base,
            Err(RendererError::Load(_) | RendererError::NoSuitableGpu { .. }) if !requires_gpu => {
                eprintln!("skipped");
                return;
            }
            Err(error) => panic!("{error}"),
        };
    eprintln!(
        "gpu\t{}, {}",
        base.get_name_of_gpu(),
        base.get_driver_info()
    );
    let mut instance = create_guest_instance("hello");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_w: VIEW_W,
        viewport_h: VIEW_H,
        ..FrameContext::default()
    };
    render_frame(&mut instance, &mut solver, viewport);
    let mut primitives = Vec::new();
    let mut render = |base: &mut VulkanBase| {
        primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
            let mut atlas = Atlas::new(slot.atlas_dynamic, slot.atlas_dynamic_base);
            let solved = solver.solve(
                ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
                0,
                0,
                0,
                0,
                None,
                None,
                &BakedAtlas,
                &mut primitives,
            );
            let texel_bytes: Vec<u8> = PICTURE_TEXELS
                .iter()
                .flat_map(|texel| texel.to_le_bytes())
                .collect();
            let picture_offset = atlas
                .alloc_rgba_aligned(&texel_bytes)
                .expect("the picture fits the dynamic region");
            let picture = GpuPrimitive {
                kind_and_offset: GpuPrimitive::pack_kind_and_offset(
                    PRIM_KIND_ICON_RGBA,
                    picture_offset,
                ),
                ..PICTURE
            };
            let probed_primitives = [TRANSLUCENT_BOX, CLIPPED_BOX, BORDERED_BOX, picture, SHADOW];
            let count = solved.emitted_primitives;
            primitives.truncate(count);
            slot.primitives[..count].copy_from_slice(&primitives);
            slot.primitives[count..count + probed_primitives.len()]
                .copy_from_slice(&probed_primitives);
            count + probed_primitives.len()
        })
        .expect("the GPU renders the frame")
    };
    let pixels = render(&mut base);
    if base
        .move_buffers_to_system_memory()
        .expect("the ring and the atlas move to system memory")
    {
        assert!(
            render(&mut base) == pixels,
            "the frame drawn from system memory matches the frame drawn from the BAR"
        );
    } else {
        eprintln!("system memory skipped");
    }
    let validated = base.has_validation();
    drop(base);
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }

    let read_rgba = |[x, y]: [i32; 2]| {
        let index = (y as usize * OFFSCREEN_EXTENT.width as usize + x as usize) * 4;
        let [blue, green, red, alpha]: [u8; 4] = pixels[index..index + 4].try_into().unwrap();
        [red, green, blue, alpha]
    };
    let is_within = |actual: [u8; 4], expected: [u8; 4]| {
        actual
            .iter()
            .zip(expected)
            .all(|(&channel, wanted)| channel.abs_diff(wanted) <= CHANNEL_TOLERANCE)
    };

    let boxes = filter_primitives(&primitives, PRIM_KIND_BOX);
    assert_eq!(
        boxes.len(),
        2,
        "the hello frame paints the root and the button"
    );
    let root_rgba = unpack_rgba(boxes[0].bg_color);
    let button = boxes[1];
    let at_button = read_rgba([
        (button.pos[0] + button.size[0] / 2.0) as i32,
        (button.pos[1] + button.size[1] / 2.0) as i32,
    ]);
    assert!(
        is_within(at_button, unpack_rgba(button.bg_color)),
        "the button center is {at_button:?}"
    );
    let outside = read_rgba(OUTSIDE_VIEW_PROBE);
    assert!(
        is_within(outside, CLEAR_RGBA),
        "a pixel outside the view is {outside:?}"
    );

    let translucent_rgba = unpack_rgba(TRANSLUCENT_BOX.bg_color);
    let alpha = f64::from(translucent_rgba[3]) / 255.0;
    let mut blended = root_rgba;
    for channel in 0..3 {
        blended[channel] = (f64::from(translucent_rgba[channel]) * alpha
            + f64::from(root_rgba[channel]) * (1.0 - alpha))
            .round() as u8;
    }
    let at_translucent = read_rgba(TRANSLUCENT_PROBE);
    assert!(
        is_within(at_translucent, blended),
        "the translucent box is {at_translucent:?} where the premultiplied blend gives {blended:?}"
    );
    let cut = read_rgba(CLIPPED_OUTSIDE_PROBE);
    assert!(
        is_within(cut, root_rgba),
        "the clipped box shows {cut:?} where its clip cuts it"
    );
    let kept = read_rgba(CLIPPED_INSIDE_PROBE);
    assert!(
        is_within(kept, unpack_rgba(CLIPPED_BOX.bg_color)),
        "the clipped box shows {kept:?} inside its clip"
    );

    let expect_rgba = |probe: [i32; 2], expected: [u8; 4], what: &str| {
        let actual = read_rgba(probe);
        assert!(
            is_within(actual, expected),
            "{what} at {probe:?} is {actual:?} where {expected:?} belongs"
        );
    };
    expect_rgba(
        BORDERED_FILL_PROBE,
        unpack_rgba(BORDERED_BOX.bg_color),
        "the bordered box fill",
    );
    expect_rgba(
        BORDERED_BORDER_PROBE,
        unpack_rgba(BORDERED_BOX.border_color),
        "the bordered box border",
    );
    expect_rgba(
        BORDERED_CORNER_PROBE,
        root_rgba,
        "the rounded corner of the bordered box",
    );
    for (probe, texel) in PICTURE_PROBES.into_iter().zip(PICTURE_TEXELS) {
        expect_rgba(probe, unpack_rgba(texel), "the picture");
    }
    let shadow_rgba = unpack_rgba(SHADOW.bg_color);
    expect_rgba(SHADOW_CORE_PROBE, shadow_rgba, "the shadow core");
    let blur = f64::from(SHADOW.shadow_blur);
    let past_edge =
        f64::from(SHADOW_BLUR_PROBE[0]) + 0.5 - f64::from(SHADOW.pos[0] + SHADOW.size[0]);
    let ramp = ((past_edge + blur) / (2.0 * blur)).clamp(0.0, 1.0);
    let shadow_mask = 1.0 - ramp * ramp * (3.0 - 2.0 * ramp);
    let at_blur = read_rgba(SHADOW_BLUR_PROBE);
    for channel in 0..3 {
        let expected = f64::from(shadow_rgba[channel]) * shadow_mask
            + f64::from(root_rgba[channel]) * (1.0 - shadow_mask);
        assert!(
            (f64::from(at_blur[channel]) - expected).abs() <= BLEND_TOLERANCE,
            "the shadow {past_edge} px past its edge is {at_blur:?} where the blur gives {expected:.1} in channel {channel}"
        );
    }

    let glyphs = filter_primitives(&primitives, PRIM_KIND_GLYPH_GRAY);
    let rasters: Vec<Vec<InkPixel>> = glyphs.iter().map(|glyph| rasterize_glyph(glyph)).collect();
    let mut glyphs_per_pixel: HashMap<[i32; 2], u32> = HashMap::new();
    for pixel in rasters.iter().flatten() {
        *glyphs_per_pixel.entry([pixel.x, pixel.y]).or_default() += 1;
    }
    let mut blended_pixels = 0;
    for (glyph, raster) in glyphs.iter().zip(&rasters) {
        let text_rgba = unpack_rgba(glyph.bg_color);
        for pixel in raster {
            let actual = read_rgba([pixel.x, pixel.y]);
            for channel in 0..3 {
                let low = root_rgba[channel].min(text_rgba[channel]);
                let high = root_rgba[channel].max(text_rgba[channel]);
                assert!(
                    (low.saturating_sub(CHANNEL_TOLERANCE)
                        ..=high.saturating_add(CHANNEL_TOLERANCE))
                        .contains(&actual[channel]),
                    "the ink pixel ({}, {}) is {actual:?}, outside the background and the text color",
                    pixel.x,
                    pixel.y
                );
            }
            if glyphs_per_pixel[&[pixel.x, pixel.y]] != 1 {
                continue;
            }
            let ink = f64::from(text_rgba[3]) / 255.0 * f64::from(pixel.coverage) / 255.0;
            for channel in 0..3 {
                let expected = f64::from(text_rgba[channel]) * ink
                    + f64::from(root_rgba[channel]) * (1.0 - ink);
                assert!(
                    (f64::from(actual[channel]) - expected).abs() <= BLEND_TOLERANCE,
                    "the ink pixel ({}, {}) is {actual:?} where the premultiplied blend gives {expected:.1} in channel {channel}",
                    pixel.x,
                    pixel.y
                );
            }
            blended_pixels += 1;
        }
    }
    assert!(
        blended_pixels > 0,
        "no ink pixel is covered by a single glyph"
    );
}
