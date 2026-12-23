use std::collections::{BTreeSet, HashMap};
use std::env;
use std::fs;
use std::io::Cursor;
use std::iter;
use std::mem::offset_of;
use std::ops::Range;
use std::path::{Path, PathBuf};
use std::process::{self, Command};
use std::sync::{Once, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use ash::vk;
use sha2::{Digest, Sha256};

use crate::data_dir::tests::TempDir;
use crate::encoded_images::tests::{FILES, PNG, build_dnl_jpeg, encode_png};
use crate::encoded_images::{EncodedImages, MAX_ENCODED_BYTES, calculate_level_bytes, decode_levels, parse_header};
use crate::glyphs::{GLYPH_PAGE_PAIR_BYTES, HostFonts};
use crate::gpu_primitive::{GpuPrimitive, PRIM_KIND_BOX, PRIM_KIND_GLYPH_GRAY, PRIM_KIND_IMAGE, PRIM_KIND_SHADOW};
use crate::input_region::{InputQueue, write_input_region};
use crate::layout::tests::{
    PRIMITIVE_CAPACITY, TestArena, build_column_root, build_encoded_picture, build_image_record, capture_color_picker,
    find_element, scroll_root,
};
use crate::layout::{
    ClipRect, ExtRefusal, FontMetrics, GlyphBitmaps, IdRefusal, LayoutError, LayoutSolveResult, LayoutSolver, NodeRect,
    OVERLAY, PIXELS_LEAF, SizeMetrics, TEXT_INPUT_LEAF, TextInputRefusal, takes_pointer,
};
use crate::link::{ResolvedTarget, resolve_target};
use crate::net::test_support::{
    LOAD_WAIT, LocalServer, build_idle_client, build_recording_client, connect_client, wait_for_event,
};
use crate::net::{
    CallResult, Fetched, LoadError, MAX_INDEX_ATTEMPTS, NetClient, NetEvent, NetEventKind, RemoteAddress, Transports,
    WakeProxy,
};
use crate::os::startup::StartupTimer;
use crate::pins::tests::build_memory_pins;
use crate::pins::{KeyStatus, PinStore};
use crate::renderer::{CLEAR_RGBA, ImageKey, ImageSource, RendererError, VulkanBase, read_validation_message_count};
use crate::sandbox::test_support::{
    A0, A7, ADDI, BEQ, BNE, DATA_PICTURE, EBREAK, ECALL, FLW_FT0_A0, JALR, LUI, LW, NOP, RODATA_PICTURE, SLLI, SW, T0,
    T1, T2, TEST_KEY, UNIMP, ZERO, b, build_listed_image, build_panic_image, build_picture_frame_image, i, j, li,
    resign, ret, s, set_heap_size, sign_code, signed_image, test_header, u,
};
use crate::sandbox::{GuestFault, MAX_FRAME_INSTRUCTIONS, NakInstance, NakVerifyError, SandboxTrap, verify_nak};
use crate::screenshot::{PageSize, wait_for_load, write_screenshot, write_window_screenshot};
use crate::scroll::{HORIZONTAL, ScrollStates, VERTICAL};
use crate::settings::SettingsState;
use crate::shell::{HiddenBudget, Shell};
use crate::view::RequestRow;
use crate::view::history::{HistoryWrite, ViewAddress};
use crate::view::image_decodes::ImageDecodes;
use crate::view::path_images::CopyHeader;
use crate::view::tests::{build_image_table, build_picture_file, create_test_instance, open_path_picture_view};
use crate::view::{
    FrameTimings, GuestAddress, HOT_FRAME_INSTRUCTIONS, INDEX_ROW_OP, LoadRequest, PICTURE_ROW_OP, ROOT_ROUTE, View,
    ViewError, create_instance,
};
use nak_abi::element::{
    A11Y_KNOWN_BITS, A11Y_PASSWORD, A11Y_TOGGLED, ALIGN_CENTER, ALIGN_SIDE_LEFT, ALIGN_SIDE_RIGHT, ANCHOR_CENTER_BLOCK,
    BORDER_BOTTOM, BORDER_LEFT, COLOR_FIELD_ALPHA, COLOR_FIELD_HUE, COLOR_FIELD_SQUARE, CONTAINER_MODE_MASK,
    CONTAINER_ROW, CONTAINER_TABLE, CONTAINER_WRAP_GREEDY, CONTAINER_WRAP_MASONRY, CQ_LERP_FLAGS_SHIFT,
    CQ_LERP_FONT_SIZE, CQ_LERP_HEIGHT, CQ_LERP_LINEAR, CQ_LERP_PADDING, CQ_LERP_WIDTH, DIR_LEVEL_SIDE_RESERVED_BITS,
    DIR_RTL, DISABLED_ID, EXT_ACTIVE_PAINT, EXT_COLOR_FIELD, EXT_CQ_LERP, EXT_CQ_TRACK, EXT_CURSOR_SHIFT,
    EXT_HOVER_FIELDS_SHIFT, EXT_HOVER_PAINT, EXT_IMAGE, EXT_KEEPS_SCROLL, EXT_LABEL_FOR, EXT_LINK, EXT_MORE,
    EXT_MORE_BITS, EXT_OFFSET, EXT_OFFSET_X_PERMILLE, EXT_OFFSET_Y_PERMILLE, EXT_PAINT_BG, EXT_SIZING,
    EXT_SIZING_W_WEIGHT_SHIFT, EXT_VIRTUAL_LIST, FONT_PX_MASK, HEADING_LEVEL_MASK, HEADING_LEVEL_SHIFT, IMAGE_FIT_FILL,
    IMAGE_FIT_NONE, IMAGE_PIXELATED, IMAGE_SOURCE_PATH, IMAGE_SOURCE_SHIFT, IMAGE_TRANSPARENCY_SHIFT,
    LAYER_ALIGN_INSIDE, LAYER_AT_CONTEXT_POINT, LAYER_SIDE_INLINE_START, LAYOUT_EXPAND_H, LAYOUT_HEIGHT_PERMILLE,
    LAYOUT_HOST_SIZED, LAYOUT_HOST_VIRTUAL, LAYOUT_OPTIONAL, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, LAYOUT_STICK_TO_BOTTOM,
    LAYOUT_TEXT_WRAP, LEAF_KIND_MASK, LEAF_KIND_SHIFT, MAIN_ALIGN_SHIFT, MAX_CURSOR, MAX_EXT_RECORD_WORDS,
    MAX_EXT_WORDS, MAX_OFFSET_PX, MAX_ROLE, MAX_VIEW_PERMILLE, MAX_VIRTUAL_PX, PLACEMENT_MASK, PLACEMENT_OVERLAY,
    PLACEMENT_SHIFT, PLACEMENT_STICKY_XY, PLACEMENT_STICKY_Y, PLACEMENT_TOP_LAYER, PLACEMENT_TOP_LAYER_HOVER,
    TEXT_INPUT_HEADER_BYTES, UiElement, WATCH_MASK, WATCH_SHIFT, WATCH_SIZE_AND_VISIBILITY, count_first_mask_words,
};
use nak_abi::frame::{
    DEFAULT_SCALE_PERMILLE, FRAME_ELEMENTS_OFFSET, FRAME_INPUT_TEXT_EDITED, FRAME_OUTPUT_ARENA_OVERFLOW,
    FRAME_OUTPUT_REQUEST_REDRAW, FrameContext, TextSplice,
};
use nak_abi::nak_file::{
    ARENA_CODE_OFFSET, DEFAULT_FRAME_ARENA_BYTES, EnvelopeError, HeaderError, MAX_DESCRIPTION_BYTES,
    MAX_FRAME_ARENA_BYTES, MAX_HEAP_BYTES, MAX_TITLE_BYTES, MAX_TRAILING_TLV_BYTES, MIN_FRAME_ARENA_BYTES,
    MetadataTextError, NakHeader, NakManifestSection, OS_PAGE_BYTES, SYM_HASH_BYTES, SectionLayout, TLV_HEADER_BYTES,
    TLV_TAG_DESCRIPTION, TLV_TAG_SYM_HASH, TLV_TAG_TITLE, parse_nak_envelope,
};
use nak_abi::queue::{
    CQE_OUTCOME_CANCELLED, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, OP_ACTION, OP_QUERY, OP_STREAM_OPEN,
};
use nak_abi::wire::{
    CONTENT_UTF8, Flight1RequestHeader, Flight1ResponseHeader, MAX_SQE_RECV_BYTES, TRANSPORT_ERR_INTEGRITY,
    TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_PROTOCOL_ERROR,
    TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
};
use nak_abi::{ABI_VERSION, MIN_ABI_VERSION};
use nak_pack::PackOptions;
use nak_pack::asset_index::{AssetEntry, AssetIndex, build_folder_index, encode_asset_index};
use nak_ui::{TextSpliceInput, U32_DIGITS};

pub(crate) const GPU_VARIABLE: &str = "NAK_GPU";
const REQUIRE_GPU_VARIABLE: &str = "NAK_REQUIRE_GPU";
const GUESTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../guests");
const GUEST_BIN_DIR: &str = "target/riscv32im-unknown-none-elf/release";
const GUEST_ELF_DIR_VARIABLE: &str = "NAK_GUEST_ELF_DIR";
const BIG_ANSWER_BYTES: usize = 40_000;
const STATIC_STREAM_BYTES: usize = (3 << 19) + 123;
const INDEXED_NOTE: &str = "the note that the index lists";
// The note, the changed note and the heads of the two streams that the first frame of `indexed_assets` asks for
const INDEXED_FIRST_ANSWERS: usize = 4;
// The `len` field of the first entry of an index, behind the head and the end, the width and the height of its path
const INDEXED_FLIPPED_BYTE: usize = 16;
const INDEXED_VIEW: [u16; 2] = [640, 480];
// Entries of 64 bytes past the 16 MiB of a guest `Query`
const INDEXED_LARGE_FILLERS: usize = 270_000;
const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;
const FOLDER_HELLO: &str = "hello from the folder";
const FOLDER_DAY: &str = "a day in the notes";
const FOLDER_APP_HELLO: &str = "hello from the folder of the app";
const FOLDER_FEED_BYTES: usize = 200_000;
const FOLDER_PICTURE_RGBA: [u8; 4] = [23, 201, 119, 255];
const FOLDER_PICTURE_SIDE: u16 = 96;
const HIDDEN_STREAM_VIEWS: usize = 3;
const HIDDEN_STREAM_SECONDS: u32 = 8;
const HIDDEN_STREAM_MESSAGES: u32 = 500;
const HIDDEN_STREAM_PERIOD: Duration = Duration::from_millis(20);
const HIDDEN_STREAM_LINK_VARIABLE: &str = "NAK_HIDDEN_STREAM_LINK";
const HEADER_BYTES: usize = size_of::<NakHeader>();
const E_SHOFF: usize = 32;
const E_SHNUM: usize = 48;
const E_SHSTRNDX: usize = 50;
const SECTION_HEADER_BYTES: usize = 40;
const SH_OFFSET: usize = 16;
const SH_BYTES: usize = 20;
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
    shadow_blur: 0,
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0),
    border_width_and_sides: 0,
};
const TRANSLUCENT_PROBE: [i32; 2] = [420, 290];
const CLIPPED_BOX: GpuPrimitive = GpuPrimitive {
    pos: [360.0, 360.0],
    size: [120.0, 60.0],
    bg_color: 0xA6E3_A1FF,
    border_color: 0,
    radius: 0.0,
    shadow_blur: 0,
    clip_min_xy: GpuPrimitive::pack_xy(420, 0),
    clip_max_xy: GpuPrimitive::pack_xy(470, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0),
    border_width_and_sides: 0,
};
const CLIPPED_OUTSIDE_PROBE: [i32; 2] = [380, 390];
const CLIPPED_INSIDE_PROBE: [i32; 2] = [445, 390];
const BORDERED_BOX: GpuPrimitive = GpuPrimitive {
    pos: [500.0, 40.0],
    size: [120.0, 80.0],
    bg_color: 0xF9E2_AFFF,
    border_color: 0xCBA6_F7FF,
    radius: 20.0,
    shadow_blur: 0,
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0),
    border_width_and_sides: GpuPrimitive::pack_border_width_and_sides(6, 0),
};
const BORDERED_FILL_PROBE: [i32; 2] = [560, 80];
const BORDERED_BORDER_PROBE: [i32; 2] = [502, 80];
const BORDERED_CORNER_PROBE: [i32; 2] = [502, 42];
const SIDE_BORDERED_BOX: GpuPrimitive = GpuPrimitive {
    pos: [40.0, 360.0],
    size: [120.0, 80.0],
    radius: 999.0,
    border_width_and_sides: GpuPrimitive::pack_border_width_and_sides(6, BORDER_BOTTOM | BORDER_LEFT),
    ..BORDERED_BOX
};
const SIDE_BORDER_PROBES: [[i32; 2]; 3] = [[42, 400], [100, 437], [55, 370]];
const SIDE_FILL_PROBES: [[i32; 2]; 2] = [[100, 360], [159, 400]];
const PICTURE: GpuPrimitive = GpuPrimitive {
    pos: [500.0, 160.0],
    size: [80.0, 80.0],
    bg_color: 0,
    border_color: 0,
    radius: 0.0,
    shadow_blur: GpuPrimitive::pack_image_dest([80, 80]),
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, 0),
    border_width_and_sides: GpuPrimitive::pack_image_fields([80, 80], u8::MAX, true),
};
const PICTURE_KEY: ImageKey = ImageKey {
    view_serial: 0,
    width: 2,
    height: 2,
    source: ImageSource::Raw { offset: 0 },
};
const PICTURE_TEXELS: [[u8; 4]; 4] = [
    [0xF3, 0x8B, 0xA8, 0xFF],
    [0xA6, 0xE3, 0xA1, 0xFF],
    [0x89, 0xB4, 0xFA, 0xFF],
    [0xFA, 0xB3, 0x87, 0xFF],
];
const PICTURE_PROBES: [[i32; 2]; 4] = [[520, 180], [560, 180], [520, 220], [560, 220]];
const LARGE_PICTURE_SIDE: u16 = 600;
const LARGE_PICTURE_TEXEL: [u8; 4] = [0x89, 0xB4, 0xFA, 0xFF];
const LARGE_PICTURE_KEY: ImageKey = ImageKey {
    view_serial: 0,
    width: LARGE_PICTURE_SIDE,
    height: LARGE_PICTURE_SIDE,
    source: ImageSource::Raw { offset: 0 },
};
const LARGE_PICTURE: GpuPrimitive = GpuPrimitive {
    pos: [100.0, 100.0],
    size: [200.0, 200.0],
    bg_color: 0,
    border_color: 0,
    radius: 0.0,
    shadow_blur: GpuPrimitive::pack_image_dest([200, 200]),
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, 0),
    border_width_and_sides: GpuPrimitive::pack_image_fields([200, 200], u8::MAX, true),
};
const LARGE_PICTURE_PROBE: [usize; 2] = [200, 200];
const SHADOW: GpuPrimitive = GpuPrimitive {
    pos: [500.0, 300.0],
    size: [100.0, 60.0],
    bg_color: 0x94E2_D5FF,
    border_color: 0,
    radius: 0.0,
    shadow_blur: 12.0f32.to_bits(),
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(VIEW_W, VIEW_H),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_SHADOW, 0),
    border_width_and_sides: 0,
};
const FIT_ROOT_BG: u32 = 0x1E1E_2EFF;
const FIT_LETTERBOX_BG: u32 = 0x3132_44FF;
const FIT_TRANSPARENT_BG: u32 = 0xA6E3_A1FF;
const FIT_DEFERRED_BG: u32 = 0x89B4_FAFF;
const FIT_TEXEL: [u8; 4] = [0xF3, 0x8B, 0xA8, 0xFF];
const FIT_OPACITY: u8 = 128;
const FIT_SHADOW_BLUR: u8 = 6;
const FIT_SHADOW_ALPHA: f64 = 102.0 / 255.0;
const SHADOW_INSIDE_PROBE: [i32; 2] = [550, 330];
const SHADOW_BLUR_PROBE: [i32; 2] = [604, 330];
const CHANNEL_TOLERANCE: u8 = 1;
const BLEND_TOLERANCE: f64 = 2.0;
const ENCODED_BG: u32 = 0x2040_60FF;
const ENCODED_SIZE: [u16; 2] = [66, 44];
const ENCODED_SMALL_SIZE: [u16; 2] = [3, 2];
// An odd scale puts a pixel center on the center of each texel, so the linear filter does not read a neighbour of it
const ENCODED_SCALE: i32 = 11;
const ENCODED_PAGE: PageSize = PageSize {
    width: 200,
    height: 120,
};
const TEXT_INVERSE_GAMMA: f64 = 1.0 / 1.45;
const SHOWCASE_VIEW_W: u16 = 800;
const SHOWCASE_VIEW_H: u16 = 300;
const SHOWCASE_SCROLL_Y: i32 = 10_000;
const SHOWCASE_GALLERY: u64 = nak_ui::id("gallery");
const SHOWCASE_MAP: u64 = nak_ui::id("map");
const SHOWCASE_MAP_HEADER: u64 = nak_ui::id("map_header");
const SHOWCASE_MAP_CORNER: u64 = nak_ui::id("map_corner");
const SHOWCASE_MAP_TOTALS: u64 = nak_ui::id("map_totals");
const SHOWCASE_MAP_ROWS: u32 = 30;
const SHOWCASE_MAP_ROW_LABEL_ID_NAME: &str = "map_row_label";
const SHOWCASE_REGION_ID_NAME: &str = "region";
const SHOWCASE_TABLE: u64 = nak_ui::id("wide_table");
const SHOWCASE_TABLE_HEADER: u64 = nak_ui::id("table_header");
const SHOWCASE_TALL_VIEW_H: u16 = 800;
const SHOWCASE_ANIMATION_STEP_US: u64 = 2_000;
const SHOWCASE_START_US: u64 = 1_000_000;
const SHOWCASE_FRAME_STEPS: u64 = 20;
const SHOWCASE_GAP_US: u64 = 10_000_000;
const STRESS_PAINT_FILLER_NODES: usize = 300;
const STRESS_PAINTS: usize = 200;
const STRESS_PAINT_MIN_W: u32 = 8;
// The ext table of the SDK starts at the longest record and grows four times over, and the stress guest fills its
// third growth
const STRESS_LARGEST_EXT_WORDS: usize = MAX_EXT_RECORD_WORDS * 64;
const DASHBOARD_VIEW_W: u16 = 1280;
const DASHBOARD_VIEW_H: u16 = 800;
const DASHBOARD_CARDS: usize = 10_000;
const DASHBOARD_MAX_CARDS: usize = 20_000;
const DASHBOARD_CARD_ELEMENTS: usize = 10;
const DASHBOARD_CARDS_WITH_NOTE: usize = DASHBOARD_CARDS / 8 * 5;
const DASHBOARD_SCROLL_Y: i32 = 500;
const DASHBOARD_NARROW_VIEW_W: u16 = 480;
const DASHBOARD_VALUE_OFFSET: usize = 4;
const DASHBOARD_VALUE_DIGITS: [usize; 3] = [1, 2, 5];
const OFF_CURVE_PUBKEY: [u8; 32] = [0x02; 32];
const UNKNOWN_CRITICAL_TAG: u16 = 0x8001;
const UNKNOWN_INFORMATIONAL_TAG: u16 = 0x007F;
const PASS0_FRAME_ARENA_BYTES: u32 = 256 * 1024;
const PASS0_DATA_BYTES: usize = 64;
const SCREENSHOT_SIZE: PageSize = PageSize {
    width: 640,
    height: 400,
};
const HELLO_GAP_PX: i32 = 8;
const HELLO_BUTTON_SIZE: [i32; 2] = [120, 32];
const HELLO_BUTTON_RGB: [u8; 3] = [0x89, 0xB4, 0xFA];
const RGB_BYTES: usize = 3;
const DASHBOARD_INSTRUCTION_CEILING: u32 = 4_330_000;
const VIRTUAL_GRID_INSTRUCTION_CEILING: u32 = 14_200;
const VIRTUAL_MASONRY_INSTRUCTION_CEILING: u32 = 95_500;
const SHOWCASE_ELEMENT_INSTRUCTION_CEILING: u32 = 113;
const HELPERS_OVERHEAD_PERCENT: u64 = 5;
const OPAQUE_SIDE: [u16; 2] = [1024, 768];
const BLOCK_PICTURE_SIDE: [u16; 2] = [800, 600];
const BLOCK_PICTURE_BOX: [u16; 2] = [401, 301];
const DEDICATED_SIDE: [u16; 2] = [2048, 2048];
const SETTLE_FRAMES: usize = 64;
const SHOWCASE_BANNER_ID: u64 = nak_ui::id("nak_ui::banner");
const STACKED_BOXES: usize = 100;
const BLURRED_BOX: GpuPrimitive = GpuPrimitive {
    pos: [100.0, 100.0],
    size: [300.0, 200.0],
    bg_color: 0x4060_A0C0,
    border_color: 0xF0E0_D0FF,
    radius: 16.0,
    shadow_blur: 40.0f32.to_bits(),
    clip_min_xy: GpuPrimitive::pack_xy(150, 150),
    clip_max_xy: GpuPrimitive::pack_xy(500, 260),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_BOX, 0),
    border_width_and_sides: GpuPrimitive::pack_border_width_and_sides(3, 0),
};
const BOX_IN_ONE_PIXEL: GpuPrimitive = GpuPrimitive {
    pos: [0.0, 0.0],
    size: [OFFSCREEN_EXTENT.width as f32, OFFSCREEN_EXTENT.height as f32],
    shadow_blur: 255.0f32.to_bits(),
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(1, 1),
    border_width_and_sides: GpuPrimitive::pack_border_width_and_sides(255, 0),
    ..BLURRED_BOX
};
const CLIPPED_SHADOW: GpuPrimitive = GpuPrimitive {
    pos: [60.0, 320.0],
    size: [200.0, 100.0],
    bg_color: 0x0000_0080,
    radius: 12.0,
    shadow_blur: 30.0f32.to_bits(),
    clip_min_xy: GpuPrimitive::pack_xy(0, 0),
    clip_max_xy: GpuPrimitive::pack_xy(250, 430),
    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_SHADOW, 0),
    border_width_and_sides: 0,
    ..BLURRED_BOX
};
const RADIUS_PAST_HALF_BOX: GpuPrimitive = GpuPrimitive {
    pos: [10.0, 10.0],
    size: [100.0, 60.0],
    radius: 400.0,
    shadow_blur: 8.0f32.to_bits(),
    clip_min_xy: GpuPrimitive::pack_xy(40, 0),
    clip_max_xy: GpuPrimitive::pack_xy(800, 50),
    border_width_and_sides: GpuPrimitive::pack_border_width_and_sides(4, 0),
    ..BLURRED_BOX
};
const FAR_SCROLLED_BOX: GpuPrimitive = GpuPrimitive {
    pos: [-100_000.0, -100_000.0],
    size: [100_500.0, 100_500.0],
    radius: 40.0,
    shadow_blur: 6.0f32.to_bits(),
    clip_min_xy: GpuPrimitive::pack_xy(300, 300),
    clip_max_xy: GpuPrimitive::pack_xy(600, 600),
    ..BLURRED_BOX
};
const LINK_CODE_COLOR: [u8; 3] = [0x2A, 0x4E, 0x6E];
const INLINE_PICTURE_COLOR: [u8; 3] = [0xFA, 0xB3, 0x87];
const CLIPPED_SCENES: [GpuPrimitive; 4] = [BLURRED_BOX, CLIPPED_SHADOW, RADIUS_PAST_HALF_BOX, FAR_SCROLLED_BOX];

pub(crate) fn build_guests() {
    static BUILD_GUESTS: Once = Once::new();
    if env::var_os(GUEST_ELF_DIR_VARIABLE).is_some() {
        return;
    }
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
    let dir =
        env::var_os(GUEST_ELF_DIR_VARIABLE).map_or_else(|| Path::new(GUESTS_DIR).join(GUEST_BIN_DIR), PathBuf::from);
    fs::read(dir.join(name)).expect("read the guest ELF, build guests/ first")
}

pub(crate) fn find_section_offset(elf: &[u8], name: &str) -> usize {
    read_u32(elf, find_section_header(elf, name) + SH_OFFSET) as usize
}

fn build_column(pictures: &[UiElement]) -> Vec<UiElement> {
    iter::once(build_column_root())
        .chain(pictures.iter().copied())
        .collect()
}

fn finish_gpu_test(base: VulkanBase, requires_gpu: bool) {
    let validated = base.has_validation();
    drop(base);
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
}

// Frames of opaque PNG pictures in .rodata, drawn at their own size through the decodes, the placement and the strips
#[rustfmt::skip]
struct GpuPictureFrames {
    arena         : TestArena,
    files         : Vec<Vec<u8>>,
    starts        : Vec<u32>,
    images        : EncodedImages,
    solver        : LayoutSolver,
    image_decodes : ImageDecodes,
    primitives    : Vec<GpuPrimitive>,
}

impl GpuPictureFrames {
    fn new(sides: &[[u16; 2]]) -> Self {
        let files: Vec<_> = (sides.iter())
            .map(|&[w, h]| encode_png([w, h], &[u8::MAX; 4].repeat(usize::from(w) * usize::from(h))))
            .collect();
        let rodata_size = files.iter().map(|file| file.len() as u32).sum();
        let mut arena = TestArena::with_rodata_size(rodata_size);
        let mut start = arena.layout.rodata_offset;
        let mut starts = Vec::new();
        for file in &files {
            arena.write_bytes(start, file);
            starts.push(start);
            start += file.len() as u32;
        }
        Self {
            arena,
            files,
            starts,
            images: EncodedImages::default(),
            solver: LayoutSolver::new(),
            image_decodes: ImageDecodes::default(),
            primitives: vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY],
        }
    }

    fn build_picture(&self, index: usize) -> UiElement {
        build_encoded_picture(self.starts[index], &self.files[index])
    }

    // Returns whether a picture waits for a later frame
    fn draw(&mut self, base: &mut VulkanBase, elements: &[UiElement]) -> bool {
        (self.arena)
            .capture_with_images(&mut self.solver, elements, 0, &mut self.images)
            .unwrap();
        for decoded in self.images.take_inline_levels() {
            (self.image_decodes).keep_levels(decoded.id, decoded.levels);
        }
        let mut has_deferred = false;
        (base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
            let solved = self.solver.solve(
                ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
                &ScrollStates::default(),
                -1,
                -1,
                0,
                None,
                None,
                &mut HostFonts::with_empty_system(),
                &mut self.primitives,
            );
            let decodes = &mut self.image_decodes;
            decodes.place(&self.solver, 0, &mut *slot.images, &mut self.primitives);
            for request in decodes.take_requests() {
                let arena = self.arena.view();
                let source = (self.images).find_source(&arena, request.id);
                let source = source.expect("the header table holds the bytes of the picture");
                let levels = decode_levels(&source.bytes, source.header, request.level).unwrap();
                decodes.keep_levels(request.id, levels);
            }
            decodes.place(&self.solver, 0, &mut *slot.images, &mut self.primitives);
            decodes.stage(&self.solver, slot.images, slot.staging, &mut self.primitives);
            has_deferred = slot.images.has_deferred_pictures();
            let count = solved.emitted_primitives;
            slot.primitives[..count].copy_from_slice(&self.primitives[..count]);
            count
        }))
        .expect("the GPU renders the pictures");
        has_deferred
    }

    fn settle(&mut self, base: &mut VulkanBase, elements: &[UiElement]) {
        let is_settled = (0..SETTLE_FRAMES).any(|_| !self.draw(base, elements));
        assert!(is_settled, "the pictures settle in {SETTLE_FRAMES} frames");
    }

    fn retire_every_image(&mut self, base: &mut VulkanBase) {
        for _ in 0..2 {
            (base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
                slot.images.retire_ended_views(|_| false);
                0
            }))
            .expect("the GPU renders an empty frame");
        }
    }
}

pub(crate) fn filter_primitives(primitives: &[GpuPrimitive], kind: u32) -> Vec<&GpuPrimitive> {
    primitives
        .iter()
        .filter(|primitive| primitive.kind_and_offset >> 24 == kind)
        .collect()
}

pub(crate) fn find_sticky_bar(elements: &[UiElement]) -> usize {
    (elements.iter())
        .position(|element| (element.layout_flags & PLACEMENT_MASK) >> PLACEMENT_SHIFT == PLACEMENT_STICKY_Y)
        .expect("the page has a bar that sticks to the top")
}

pub(crate) fn open_test_gpu() -> Option<VulkanBase> {
    let name_of_gpu = env::var(GPU_VARIABLE).ok();
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    match VulkanBase::create(true, name_of_gpu.as_deref(), &mut StartupTimer::start()) {
        Ok(base) => Some(base),
        Err(RendererError::Load(_) | RendererError::NoSuitableGpu { .. }) if !requires_gpu => {
            eprintln!("skipped");
            None
        }
        Err(error) => panic!("{error}"),
    }
}

fn open_every_test_gpu() -> Vec<VulkanBase> {
    let Some(first) = open_test_gpu() else {
        return Vec::new();
    };
    let names_of_others = match env::var_os(GPU_VARIABLE) {
        Some(_) => Vec::new(),
        None => first.find_names_of_other_gpus(),
    };
    let others = (names_of_others.iter())
        .map(|name| VulkanBase::create(true, Some(name), &mut StartupTimer::start()).expect("the GPU opens"));
    [first].into_iter().chain(others).collect()
}

fn create_guest_instance(name: &str) -> NakInstance {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).expect("pack the guest ELF");
    let verified = verify_nak(&packed.image).expect("the packed image verifies");
    NakInstance::new(&verified).expect("create the sandbox")
}

fn create_interpreted_instance(name: &str) -> NakInstance {
    let mut instance = create_guest_instance(name);
    if instance.uses_jit() {
        instance.switch_engine();
    }
    instance
}

fn count_instructions(instance: &mut NakInstance, context: FrameContext) -> u32 {
    instance.run_render(context, &[]).expect("the frame renders")
}

fn render_frame(instance: &mut NakInstance, solver: &mut LayoutSolver, context: FrameContext) -> FrameContext {
    instance.run_render(context, &[]).expect("the frame renders");
    let view = instance.view();
    solver
        .capture_and_validate_pass0(
            &view,
            [context.viewport_width, context.viewport_height],
            &mut EncodedImages::default(),
        )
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
    read_u32(elf, find_section_header(elf, name) + SH_BYTES)
}

fn read_section_bytes<'a>(elf: &'a [u8], name: &str) -> &'a [u8] {
    let at = find_section_header(elf, name);
    let offset = read_u32(elf, at + SH_OFFSET) as usize;
    &elf[offset..offset + read_u32(elf, at + SH_BYTES) as usize]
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

struct HiddenRender {
    cost_us: f64,
    charged_us: i64,
    instructions: u32,
}

fn rasterize_glyph(glyph: &GpuPrimitive, glyph_pages: &[u8]) -> Vec<InkPixel> {
    let [x, y] = glyph.pos.map(|coordinate| coordinate as i32);
    let [width, height] = glyph.size.map(|extent| extent as usize);
    let offset = (glyph.kind_and_offset & 0x00FF_FFFF) as usize;
    assert!(
        offset + width * height <= glyph_pages.len(),
        "{glyph:?} reads past the glyph pages"
    );
    let clip = ClipRect {
        min_x: (glyph.clip_min_xy & 0xFFFF) as i32,
        min_y: (glyph.clip_min_xy >> 16) as i32,
        max_x: (glyph.clip_max_xy & 0xFFFF) as i32,
        max_y: (glyph.clip_max_xy >> 16) as i32,
    };
    glyph_pages[offset..offset + width * height]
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

fn read_glyph_pages(fonts: &mut HostFonts) -> Vec<u8> {
    let mut glyph_pages = vec![0; GLYPH_PAGE_PAIR_BYTES];
    fonts.glyphs.write_staged(&mut glyph_pages);
    glyph_pages
}

fn solve_view(solver: &mut LayoutSolver, view_rect: ClipRect, scroll_y: i32) -> LayoutSolveResult {
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    solver.solve(
        view_rect,
        &scroll_root(solver, scroll_y),
        0,
        0,
        0,
        None,
        None,
        &mut HostFonts::with_empty_system(),
        &mut primitives,
    )
}

fn calculate_text_bytes(solver: &LayoutSolver) -> u32 {
    solver.elements().iter().map(|element| element.text_len).sum()
}

fn find_element_by_text(instance: &NakInstance, solver: &LayoutSolver, text: &str) -> usize {
    (0..solver.elements().len())
        .find(|&index| {
            let element = solver.elements()[index];
            element.text_len > 0
                && element.layout_flags & LEAF_KIND_MASK != PIXELS_LEAF
                && read_element_text(instance, solver, index) == text
        })
        .unwrap_or_else(|| panic!("no element shows {text:?}"))
}

fn find_modal_backdrop(solver: &LayoutSolver) -> Option<usize> {
    let elements = solver.elements();
    (1..elements.len())
        .filter(|&index| elements[index].parent_index == 0)
        .nth(1)
}

fn calculate_node_center(solver: &LayoutSolver, index: usize) -> [i32; 2] {
    let rect = solver.node_rect(index);
    [rect.x + rect.w / 2, rect.y + rect.h / 2]
}

struct HostileImage {
    name: String,
    image: Vec<u8>,
    expected: ViewError,
}

impl HostileImage {
    fn new(name: &str, image: Vec<u8>, expected: ViewError) -> Self {
        Self {
            name: name.to_owned(),
            image,
            expected,
        }
    }
}

fn build_verify_rows() -> Vec<HostileImage> {
    let code = [NOP, ret()].map(u32::to_le_bytes);
    let payload = [code.as_flattened(), b"hello", &[1, 2, 3, 4]].concat();
    let base = test_header(8, 5, 4);
    let title = build_tlv_record(TLV_TAG_TITLE, b"hello");
    let image = signed_image(base, &[&payload[..], &title].concat());
    let resigned = |mutate: fn(&mut NakHeader)| {
        let mut header = base;
        mutate(&mut header);
        signed_image(header, &payload)
    };
    let mut trailing = signed_image(base, &payload);
    trailing.push(0);
    resign(&mut trailing);
    let rejected = |error| ViewError::Load(LoadError::Verify(error));
    let unwrapped = |error| rejected(NakVerifyError::Envelope(error));
    let capped = |error| unwrapped(EnvelopeError::Header(error));
    let mut rows = vec![
        HostileImage::new(
            "truncated header",
            image[..HEADER_BYTES - 1].to_vec(),
            unwrapped(EnvelopeError::TooShort { len: HEADER_BYTES - 1 }),
        ),
        HostileImage::new(
            "bad magic",
            resigned(|h| h.magic = [0; 4]),
            capped(HeaderError::BadMagic),
        ),
        HostileImage::new(
            "next ABI version",
            resigned(|h| h.abi_version = ABI_VERSION + 1),
            capped(HeaderError::UnsupportedAbiVersion(ABI_VERSION + 1)),
        ),
        HostileImage::new(
            "ABI version before the oldest one",
            resigned(|h| h.abi_version = MIN_ABI_VERSION - 1),
            capped(HeaderError::UnsupportedAbiVersion(MIN_ABI_VERSION - 1)),
        ),
        HostileImage::new(
            "signed nonzero flags",
            resigned(|h| h.flags = 1),
            capped(HeaderError::UnsupportedFlags(1)),
        ),
        HostileImage::new(
            "app version at u32::MAX",
            resigned(|h| h.app_version = u32::MAX),
            capped(HeaderError::InvalidAppVersion(u32::MAX)),
        ),
        HostileImage::new(
            "u32 wrap of code + rodata",
            resigned(|h| (h.code_size, h.rodata_size) = (0xFFFF_F000, 0x2000)),
            capped(HeaderError::CodeRodataTooLarge),
        ),
        HostileImage::new(
            "u32 wrap of data + bss",
            resigned(|h| h.bss_size = u32::MAX),
            capped(HeaderError::DataBssTooLarge),
        ),
        HostileImage::new(
            "empty code",
            resigned(|h| h.code_size = 0),
            capped(HeaderError::InvalidCodeSize(0)),
        ),
        HostileImage::new(
            "misaligned entry",
            resigned(|h| h.entry_offset = 2),
            capped(HeaderError::InvalidEntryOffset(2)),
        ),
        HostileImage::new(
            "entry at the end of the code",
            resigned(|h| h.entry_offset = 8),
            capped(HeaderError::InvalidEntryOffset(8)),
        ),
        HostileImage::new(
            "stack below one page",
            resigned(|h| h.stack_size = 0),
            capped(HeaderError::InvalidStackSize(0)),
        ),
        HostileImage::new(
            "empty Frame Arena",
            resigned(|h| h.frame_arena_size = 0),
            capped(HeaderError::InvalidFrameArenaSize(0)),
        ),
        HostileImage::new(
            "Frame Arena under 64 KB",
            resigned(|h| h.frame_arena_size = MIN_FRAME_ARENA_BYTES - OS_PAGE_BYTES),
            capped(HeaderError::InvalidFrameArenaSize(
                MIN_FRAME_ARENA_BYTES - OS_PAGE_BYTES,
            )),
        ),
        HostileImage::new(
            "heap off a page multiple",
            resigned(|h| h.heap_size = 4097),
            capped(HeaderError::InvalidHeapSize(4097)),
        ),
        HostileImage::new("signed trailing byte", trailing, unwrapped(EnvelopeError::MalformedTlv)),
        HostileImage::new(
            "pubkey off the curve",
            resigned(|h| h.pubkey = OFF_CURVE_PUBKEY),
            rejected(NakVerifyError::InvalidPubkey),
        ),
    ];
    rows.extend(build_tlv_rows(base, &payload));
    rows.extend(build_bit_flip_rows(&image));
    rows
}

fn build_tlv_rows(header: NakHeader, payload: &[u8]) -> Vec<HostileImage> {
    let trailed = |name: &str, records: &[&[u8]], error| {
        let image = signed_image(header, &[payload, &records.concat()].concat());
        HostileImage::new(
            name,
            image,
            ViewError::Load(LoadError::Verify(NakVerifyError::Envelope(error))),
        )
    };
    let title = |text: &[u8]| build_tlv_record(TLV_TAG_TITLE, text);
    let bad_title = |name: &str, text: &[u8], error| trailed(name, &[&title(text)], EnvelopeError::InvalidTitle(error));
    let oversized_len = MAX_TRAILING_TLV_BYTES + 1 - TLV_HEADER_BYTES;
    let oversized = build_tlv_record(UNKNOWN_INFORMATIONAL_TAG, &vec![b'a'; oversized_len]);
    let mut cut = title(b"hello");
    cut.truncate(cut.len() - 1);
    let description = build_tlv_record(TLV_TAG_DESCRIPTION, b"words");
    let long_description = vec![b'a'; MAX_DESCRIPTION_BYTES + 1];
    let filler_len = MAX_TRAILING_TLV_BYTES - title(b"hello").len() - TLV_HEADER_BYTES;
    let filler = build_tlv_record(UNKNOWN_INFORMATIONAL_TAG, &vec![b'l'; filler_len]);
    vec![
        trailed(
            "trailing TLV past the cap",
            &[&oversized],
            EnvelopeError::TrailingTlvTooLarge(MAX_TRAILING_TLV_BYTES + 1),
        ),
        trailed("TLV record cut short", &[&cut], EnvelopeError::MalformedTlv),
        trailed(
            "TLV tag 0",
            &[&build_tlv_record(0, b"x")],
            EnvelopeError::ReservedTlvTag(0),
        ),
        trailed(
            "TLV tag 0 with the critical bit",
            &[&build_tlv_record(0x8000, b"x")],
            EnvelopeError::ReservedTlvTag(0x8000),
        ),
        trailed(
            "title twice",
            &[&title(b"one"), &title(b"two")],
            EnvelopeError::NonAscendingTlvTag(TLV_TAG_TITLE),
        ),
        trailed(
            "description before the title",
            &[&description, &title(b"hello")],
            EnvelopeError::NonAscendingTlvTag(TLV_TAG_TITLE),
        ),
        trailed(
            "unknown critical TLV tag",
            &[&build_tlv_record(UNKNOWN_CRITICAL_TAG, b"x")],
            EnvelopeError::UnsupportedCriticalTag(UNKNOWN_CRITICAL_TAG),
        ),
        bad_title("empty title", b"", MetadataTextError::Empty),
        bad_title("title of invalid UTF-8", &[b'a', 0xFF], MetadataTextError::InvalidUtf8),
        bad_title(
            "title with a C0 control",
            b"a\x07b",
            MetadataTextError::ForbiddenChar('\u{7}'),
        ),
        bad_title(
            "title with a C1 control",
            "a\u{85}b".as_bytes(),
            MetadataTextError::ForbiddenChar('\u{85}'),
        ),
        bad_title(
            "title with a BiDi override",
            "a\u{202E}b".as_bytes(),
            MetadataTextError::ForbiddenChar('\u{202E}'),
        ),
        bad_title(
            "title with an icon of the Host",
            "a\u{E00B}b".as_bytes(),
            MetadataTextError::ForbiddenChar('\u{E00B}'),
        ),
        trailed(
            "description past 512 bytes",
            &[&build_tlv_record(TLV_TAG_DESCRIPTION, &long_description)],
            EnvelopeError::InvalidDescription(MetadataTextError::TooLong(MAX_DESCRIPTION_BYTES + 1)),
        ),
        trailed(
            "symbol table hash one byte short",
            &[&build_tlv_record(TLV_TAG_SYM_HASH, &[0; SYM_HASH_BYTES - 1])],
            EnvelopeError::InvalidSymHashSize(SYM_HASH_BYTES - 1),
        ),
        HostileImage::new(
            "unknown informational TLV tag that fills the cap, skipped",
            signed_image(
                test_header(4, 0, 0),
                &[&UNIMP.to_le_bytes()[..], &title(b"hello"), &filler].concat(),
            ),
            ViewError::Guest(GuestFault {
                pc: ARENA_CODE_OFFSET,
                trap: SandboxTrap::GuestPanic,
            }),
        ),
    ]
}

fn build_tlv_record(tag: u16, value: &[u8]) -> Vec<u8> {
    let len = u32::try_from(value.len()).expect("a test TLV value fits u32");
    [&tag.to_le_bytes()[..], &len.to_le_bytes(), value].concat()
}

fn build_bit_flip_rows(image: &[u8]) -> Vec<HostileImage> {
    (0..image.len())
        .map(|offset| {
            let mut flipped = image.to_vec();
            flipped[offset] ^= 1 << (offset % 8);
            let mut signed = flipped.clone();
            resign(&mut signed);
            let error = verify_nak(&signed).err().unwrap_or(NakVerifyError::BadSignature);
            HostileImage::new(
                &format!("bit {} of byte {offset}", offset % 8),
                flipped,
                ViewError::Load(LoadError::Verify(error)),
            )
        })
        .collect()
}

fn build_execution_rows() -> Vec<HostileImage> {
    use SandboxTrap::*;
    let stop = |index: u32, trap| {
        ViewError::Guest(GuestFault {
            pc: ARENA_CODE_OFFSET + 4 * index,
            trap,
        })
    };
    let run = |name: &str, code: &[u32], expected| HostileImage::new(name, sign_code(code), expected);
    let slli_rv64 = i(SLLI, A0, A0, 32);
    let fuel = OutOfFuel {
        instruction_limit: MAX_FRAME_INSTRUCTIONS,
    };
    let mut rows = vec![
        run(
            "JALR outside .text",
            &[u(LUI, T0, 0x80001), i(JALR, ZERO, T0, 0)],
            stop(1, InvalidCodeTarget(0x8000_1000)),
        ),
        run(
            "misaligned JALR",
            &[
                u(LUI, T0, ARENA_CODE_OFFSET >> 12),
                i(ADDI, T0, T0, 2),
                i(JALR, ZERO, T0, 0),
            ],
            stop(2, InvalidCodeTarget(ARENA_CODE_OFFSET + 2)),
        ),
        run(
            "branch below .text",
            &[b(BEQ, ZERO, ZERO, -8)],
            stop(0, InvalidCodeTarget(ARENA_CODE_OFFSET - 8)),
        ),
        run(
            "JAL into the padding",
            &[j(ZERO, 4)],
            stop(0, InvalidCodeTarget(ARENA_CODE_OFFSET + 4)),
        ),
        run("UNIMP", &[UNIMP], stop(0, GuestPanic)),
        run("EBREAK", &[EBREAK], stop(0, GuestPanic)),
        run("zero word", &[0], stop(0, GuestPanic)),
        run("fall-through past the code", &[NOP; 4], stop(4, GuestPanic)),
        run("ECALL", &[i(ADDI, A7, ZERO, 7), ECALL], stop(1, UnsupportedSyscall(7))),
        run("F extension", &[FLW_FT0_A0], stop(0, IllegalInstruction(FLW_FT0_A0))),
        run("RV64 shamt[5]", &[slli_rv64], stop(0, IllegalInstruction(slli_rv64))),
        run("endless loop", &[j(ZERO, 0)], stop(0, fuel)),
    ];
    let mut header = test_header(12, 4, 4);
    header.heap_size = OS_PAGE_BYTES;
    let l = SectionLayout::from_header(&header).expect("a valid layout");
    let access = |name: &str, address: u32, word: u32, is_write: bool| {
        let [upper, lower] = li(T0, address);
        let code = [upper, lower, word].map(u32::to_le_bytes);
        let image = signed_image(header, &[code.as_flattened(), &[0; 8]].concat());
        let trap = MemoryAccessViolation {
            address,
            size: 4,
            is_write,
        };
        HostileImage::new(name, image, stop(2, trap))
    };
    let load = |place: &str, addr: u32| access(&format!("load from the {place}"), addr, i(LW, T1, T0, 0), false);
    let frame_end = l.frame_arena_offset + l.frame_arena_size;
    let bss_end = l.data_offset + l.data_bss_size.next_multiple_of(OS_PAGE_BYTES);
    rows.extend([
        access("store to .rodata", l.rodata_offset, s(SW, T0, ZERO, 0), true),
        load("Null Page", 0),
        load("guard page after .rodata", l.data_offset - OS_PAGE_BYTES),
        load("guard page after .bss", bss_end),
        load("guard page after the Frame Arena", frame_end),
        load("end of the heap", l.heap_offset + l.heap_size),
        load("guard page below the stack", l.stack_offset - 4),
        load("guard page above the stack", l.stack_top),
    ]);
    rows
}

fn build_pass0_rows() -> Vec<HostileImage> {
    let mut header = test_header(0, PASS0_FRAME_ARENA_BYTES, PASS0_DATA_BYTES as u32);
    header.frame_arena_size = PASS0_FRAME_ARENA_BYTES;
    let assemble = |rodata_offset: u32| {
        let [rodata_upper, rodata_lower] = li(T0, rodata_offset);
        let [words_upper, words_lower] = li(T1, PASS0_FRAME_ARENA_BYTES / 4);
        [
            rodata_upper,
            rodata_lower,
            words_upper,
            words_lower,
            i(LW, T2, T0, 0),
            s(SW, A0, T2, 0),
            i(ADDI, T0, T0, 4),
            i(ADDI, A0, A0, 4),
            i(ADDI, T1, T1, -1),
            b(BNE, T1, ZERO, -20),
            ret(),
        ]
    };
    header.code_size = (assemble(0).len() * 4) as u32;
    let l = SectionLayout::from_header(&header).expect("a valid layout");
    let code = assemble(l.rodata_offset).map(u32::to_le_bytes);
    let image = |frame: &[u8], data: [u8; PASS0_DATA_BYTES]| {
        signed_image(header, &[code.as_flattened(), frame, &data].concat())
    };
    let frame = |elements: &[UiElement], frame_bytes_used: u32| {
        let context = FrameContext {
            element_count: elements.len() as u32,
            frame_bytes_used,
            ..FrameContext::default()
        };
        build_frame(context, elements)
    };
    let row = |name: &str, elements: &[UiElement], frame_bytes_used: u32, error| {
        let image = image(&frame(elements, frame_bytes_used), [0; PASS0_DATA_BYTES]);
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let frame_end = l.frame_arena_offset + l.frame_arena_size;
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let child = UiElement {
        parent_index: 0,
        ..UiElement::default()
    };
    let text = |text_offset: u32, text_len: u32| UiElement {
        text_offset,
        text_len,
        ..root
    };
    let slice = |name: &str, offset: u32, len: u32, frame_bytes_used: u32| {
        let error = LayoutError::TextSliceOutOfBounds { index: 0, offset, len };
        row(name, &[text(offset, len)], frame_bytes_used, error)
    };
    let rgba = |text_offset: u32, text_len: u32| UiElement {
        layout_flags: PIXELS_LEAF,
        ..text(text_offset, text_len)
    };
    let invalid_pixels = |offset: u32, len: u32, src_w: u32, src_h: u32| LayoutError::InvalidPixels {
        index: 0,
        src_w,
        src_h,
        offset,
        len,
    };
    let invalid_field = |reason| LayoutError::InvalidTextInput { index: 0, reason };
    let input = |text_offset: u32, capacity: u32| UiElement {
        id: 1,
        layout_flags: TEXT_INPUT_LEAF,
        ..text(text_offset, capacity)
    };
    let field = |name: &str, offset: u32, capacity: u32, frame_bytes_used: u32, reason| {
        let elements = [input(offset, capacity)];
        row(name, &elements, frame_bytes_used, invalid_field(reason))
    };
    let scroll_list = |id: u64| UiElement {
        id,
        layout_flags: LAYOUT_SCROLL_Y,
        ..child
    };
    let scroll_refusal = |name: &str, elements: &[UiElement], index: usize, reason: IdRefusal| {
        row(name, elements, 0, LayoutError::InvalidScroll { index, reason })
    };
    let refused_element = |name: &str, element: UiElement| {
        let error = LayoutError::UnsupportedLayoutFlags {
            index: 0,
            flags: element.layout_flags,
        };
        row(name, &[element], 0, error)
    };
    let flags = |name: &str, layout_flags: u32| refused_element(name, UiElement { layout_flags, ..root });
    let semantics = |name: &str, role: u8, dir_level_side: u8, a11y_flags: u16| {
        let element = UiElement {
            role,
            dir_level_side,
            a11y_flags,
            ..root
        };
        let error = LayoutError::UnsupportedSemantics {
            index: 0,
            role,
            dir_level_side,
            a11y_flags,
        };
        row(name, &[element], 0, error)
    };
    let titled = |name: &str, title_offset: u32, title_len: u16, data, error| {
        let context = FrameContext {
            element_count: 1,
            title_offset,
            title_len,
            ..FrameContext::default()
        };
        let image = image(&build_frame(context, &[root]), data);
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let ranged = |name: &str, viewport_width: u16, [valid_w_min, valid_w_end]: [u16; 2]| {
        let context = FrameContext {
            element_count: 1,
            viewport_width,
            valid_w_min,
            valid_w_end,
            ..FrameContext::default()
        };
        let image = image(&build_frame(context, &[root]), [0; PASS0_DATA_BYTES]);
        let error = LayoutError::ViewportOutsideValidRange {
            axis: 0,
            min: valid_w_min,
            end: valid_w_end,
            viewport: 0,
        };
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let overlap = |name: &str, element_count: u32| {
        let context = FrameContext {
            element_count,
            ..FrameContext::default()
        };
        let image = image(&build_frame(context, &[]), [0; PASS0_DATA_BYTES]);
        let error = LayoutError::FrameArenaOverlap {
            element_count,
            frame_bytes_used: 0,
        };
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let tail = l.frame_arena_size / 2;
    let mut aliases = vec![text(frame_end - tail, tail); (MAX_FRAME_ARENA_BYTES / tail + 1) as usize];
    aliases[1..].iter_mut().for_each(|alias| alias.parent_index = 0);
    let pixel_bytes = 64 * 64 * 4;
    let mut pictures = vec![
        UiElement {
            ext_index: 1,
            ..rgba(l.rodata_offset, pixel_bytes)
        };
        (MAX_FRAME_ARENA_BYTES / pixel_bytes + 1) as usize
    ];
    pictures[1..].iter_mut().for_each(|picture| picture.parent_index = 0);
    let encoded_bytes = 64 * 1024;
    let encoded_pictures: Vec<_> = (0..MAX_ENCODED_BYTES as u32 / encoded_bytes + 2)
        .map(|index| UiElement {
            parent_index: index.checked_sub(1).map_or(u32::MAX, |_| 0),
            ..rgba(frame_end - encoded_bytes, encoded_bytes - index)
        })
        .collect();
    let mut bad_utf8 = [0; PASS0_DATA_BYTES];
    bad_utf8[32..36].fill(0xFF);
    let mut split_char = [0; PASS0_DATA_BYTES];
    split_char[32..34].copy_from_slice("é".as_bytes());
    let split_texts = [
        text(l.data_offset + 32, 1),
        UiElement {
            parent_index: 0,
            ..text(l.data_offset + 33, 1)
        },
    ];
    let mut long_text = [0; PASS0_DATA_BYTES];
    long_text[16..20].copy_from_slice(&9u32.to_le_bytes());
    let mut rows = vec![
        row("root with a parent", &[child], 0, LayoutError::InvalidRootParent(0)),
        row(
            "child that names itself as parent",
            &[
                root,
                UiElement {
                    parent_index: 1,
                    ..child
                },
            ],
            0,
            LayoutError::InvalidParentIdx {
                index: 1,
                parent_index: 1,
            },
        ),
        flags("container mode the Host does not lay out", CONTAINER_TABLE + 1),
        flags("top layer at the root", PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT),
        flags(
            "overlay with a sticky bit",
            (PLACEMENT_OVERLAY | PLACEMENT_STICKY_Y) << PLACEMENT_SHIFT,
        ),
        flags(
            "hover layer at the root",
            (PLACEMENT_OVERLAY | PLACEMENT_STICKY_XY) << PLACEMENT_SHIFT,
        ),
        row(
            "top layer inside its anchor with a side",
            &[
                root,
                UiElement {
                    id: 1,
                    layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT | LAYER_ALIGN_INSIDE | LAYER_SIDE_INLINE_START,
                    ..child
                },
            ],
            0,
            LayoutError::UnsupportedLayoutFlags {
                index: 1,
                flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT | LAYER_ALIGN_INSIDE | LAYER_SIDE_INLINE_START,
            },
        ),
        row(
            "tooltip at the point of the context menu",
            &[
                root,
                UiElement {
                    layout_flags: PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT | LAYER_AT_CONTEXT_POINT,
                    ..child
                },
            ],
            0,
            LayoutError::UnsupportedLayoutFlags {
                index: 1,
                flags: PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT | LAYER_AT_CONTEXT_POINT,
            },
        ),
        row(
            "top layer with the id 0",
            &[
                root,
                UiElement {
                    layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT,
                    ..child
                },
            ],
            0,
            LayoutError::InvalidTopLayer {
                index: 1,
                reason: IdRefusal::Zero,
            },
        ),
        row(
            "top layer with DISABLED_ID",
            &[
                root,
                UiElement {
                    id: DISABLED_ID,
                    layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT,
                    ..child
                },
            ],
            0,
            LayoutError::InvalidTopLayer {
                index: 1,
                reason: IdRefusal::Disabled,
            },
        ),
        flags(
            "sticky centered by an anchor",
            PLACEMENT_STICKY_Y << PLACEMENT_SHIFT | ANCHOR_CENTER_BLOCK,
        ),
        flags("stick to bottom with no vertical scroll", LAYOUT_STICK_TO_BOTTOM),
        flags(
            "stick to bottom on a container that scrolls on x",
            LAYOUT_SCROLL_X | LAYOUT_STICK_TO_BOTTOM,
        ),
        scroll_refusal(
            "scroll container with no id",
            &[root, scroll_list(0)],
            1,
            IdRefusal::Zero,
        ),
        scroll_refusal(
            "scroll container with the disabled id",
            &[root, scroll_list(DISABLED_ID)],
            1,
            IdRefusal::Disabled,
        ),
        scroll_refusal(
            "two scroll containers with one id",
            &[root, scroll_list(1), scroll_list(1)],
            2,
            IdRefusal::Repeated,
        ),
        scroll_refusal(
            "a list with the id of the root",
            &[
                UiElement {
                    id: 1,
                    layout_flags: LAYOUT_SCROLL_Y,
                    ..root
                },
                scroll_list(1),
            ],
            1,
            IdRefusal::Repeated,
        ),
        refused_element(
            "text input that scrolls",
            UiElement {
                layout_flags: TEXT_INPUT_LEAF | LAYOUT_SCROLL_Y,
                ..input(l.rodata_offset, 4)
            },
        ),
        refused_element(
            "pixels that scroll",
            UiElement {
                id: 1,
                layout_flags: PIXELS_LEAF | LAYOUT_SCROLL_Y,
                ..rgba(l.rodata_offset, 4)
            },
        ),
        refused_element(
            "text input that scrolls sideways",
            UiElement {
                layout_flags: TEXT_INPUT_LEAF | LAYOUT_SCROLL_X,
                ..input(l.rodata_offset, 4)
            },
        ),
        refused_element(
            "pixels that scroll sideways",
            UiElement {
                id: 1,
                layout_flags: PIXELS_LEAF | LAYOUT_SCROLL_X,
                ..rgba(l.rodata_offset, 4)
            },
        ),
        scroll_refusal(
            "horizontal list with no id",
            &[
                root,
                UiElement {
                    layout_flags: LAYOUT_SCROLL_X,
                    ..child
                },
            ],
            1,
            IdRefusal::Zero,
        ),
        flags("height in thousandths", LAYOUT_HEIGHT_PERMILLE),
        flags("watch past the highest", WATCH_MASK),
        row(
            "watched element with no id",
            &[UiElement {
                layout_flags: WATCH_SIZE_AND_VISIBILITY << WATCH_SHIFT,
                ..root
            }],
            0,
            LayoutError::InvalidWatch {
                index: 0,
                reason: IdRefusal::Zero,
            },
        ),
        flags("leaf kind 3", 3 << LEAF_KIND_SHIFT),
        flags("optional root", LAYOUT_OPTIONAL),
        flags("virtual bit of the Host", LAYOUT_HOST_VIRTUAL),
        flags("sizing bit of the Host", LAYOUT_HOST_SIZED),
        refused_element(
            "sizing bit of the Host on a picture without a record",
            UiElement {
                layout_flags: PIXELS_LEAF | LAYOUT_HOST_SIZED,
                ..rgba(l.rodata_offset, 4)
            },
        ),
        semantics("role past the last", MAX_ROLE + 1, 0, 0),
        semantics("text read right to left", 0, DIR_RTL, 0),
        semantics(
            "right to left heading on the right",
            0,
            DIR_RTL | 1 << HEADING_LEVEL_SHIFT | ALIGN_SIDE_RIGHT,
            0,
        ),
        semantics("heading level 7", 0, HEADING_LEVEL_MASK, 0),
        semantics(
            "heading level 7 on the left",
            0,
            HEADING_LEVEL_MASK | ALIGN_SIDE_LEFT,
            0,
        ),
        semantics(
            "heading level 7 on the right",
            0,
            HEADING_LEVEL_MASK | ALIGN_SIDE_RIGHT,
            0,
        ),
        row(
            "right to left element before a text outside the memory",
            &[
                UiElement {
                    dir_level_side: DIR_RTL,
                    ..root
                },
                UiElement {
                    text_offset: l.stack_offset,
                    text_len: 4,
                    ..child
                },
            ],
            0,
            LayoutError::UnsupportedSemantics {
                index: 0,
                role: 0,
                dir_level_side: DIR_RTL,
                a11y_flags: 0,
            },
        ),
        row(
            "right to left element before an unsupported role",
            &[
                UiElement {
                    dir_level_side: DIR_RTL,
                    ..root
                },
                UiElement {
                    role: MAX_ROLE + 1,
                    ..child
                },
            ],
            0,
            LayoutError::UnsupportedSemantics {
                index: 0,
                role: 0,
                dir_level_side: DIR_RTL,
                a11y_flags: 0,
            },
        ),
        semantics("reserved bit of the direction", 0, DIR_LEVEL_SIDE_RESERVED_BITS, 0),
        semantics("unknown accessibility bit", 0, 0, A11Y_KNOWN_BITS + 1),
        row(
            "frame tail over the elements",
            &[root],
            l.frame_arena_size,
            LayoutError::FrameArenaOverlap {
                element_count: 1,
                frame_bytes_used: l.frame_arena_size,
            },
        ),
        overlap(
            "elements past the Frame Arena",
            l.frame_arena_size / size_of::<UiElement>() as u32,
        ),
        overlap("element count whose size wraps u32", 0x0492_4925),
        slice("u32 wrap of a text slice", 0xFFFF_FFF0, 0x20, 0),
        slice("text in the Call Stack", l.stack_offset, 4, 0),
        slice("text in the guard below .data", l.data_offset - 4, 4, 0),
        slice("text past .rodata", l.rodata_offset, l.rodata_size + 1, 0),
        slice("text one byte below the frame tail", frame_end - 17, 16, 16),
        HostileImage::new(
            "invalid UTF-8",
            image(&frame(&[text(l.data_offset + 32, 4)], 0), bad_utf8),
            ViewError::Layout(LayoutError::InvalidUtf8 { index: 0 }),
        ),
        HostileImage::new(
            "two texts that are UTF-8 only together",
            image(&frame(&split_texts, 0), split_char),
            ViewError::Layout(LayoutError::InvalidUtf8 { index: 0 }),
        ),
        titled(
            "title past .rodata",
            l.rodata_offset + l.rodata_size - MAX_TITLE_BYTES as u32,
            MAX_TITLE_BYTES as u16 + 1,
            [0; PASS0_DATA_BYTES],
            LayoutError::TitleOutOfBounds {
                offset: l.rodata_offset + l.rodata_size - MAX_TITLE_BYTES as u32,
                len: MAX_TITLE_BYTES as u32 + 1,
            },
        ),
        titled(
            "title of invalid UTF-8",
            l.data_offset + 32,
            4,
            bad_utf8,
            LayoutError::InvalidTitleUtf8,
        ),
        titled(
            "empty title at an offset",
            l.data_offset + 32,
            0,
            [0; PASS0_DATA_BYTES],
            LayoutError::TitleOutOfBounds {
                offset: l.data_offset + 32,
                len: 0,
            },
        ),
        ranged("viewport range that leaves out the viewport", 0, [1, 0]),
        ranged("viewport range around a false viewport in the arena", 700, [600, 900]),
        row(
            "elements that alias the frame tail past the text snapshot",
            &aliases,
            tail,
            LayoutError::TextScratchOverflow,
        ),
        row(
            "encoded picture outside the readable sections",
            &[rgba(l.stack_offset, 4)],
            0,
            LayoutError::EncodedImageOutOfBounds {
                index: 0,
                offset: l.stack_offset,
                len: 4,
            },
        ),
        row(
            "encoded pictures outside .rodata past the bytes a View holds",
            &encoded_pictures,
            encoded_bytes,
            LayoutError::EncodedImageOverflow,
        ),
        field(
            "text input in .rodata",
            l.rodata_offset,
            8,
            0,
            TextInputRefusal::InRodata {
                address: l.rodata_offset,
            },
        ),
        field(
            "text input in the frame tail",
            frame_end - 16,
            8,
            16,
            TextInputRefusal::OutsideMemory {
                address: frame_end - 16,
                capacity: 8,
            },
        ),
        field(
            "text input past .data and .bss",
            l.data_offset + 48,
            16,
            0,
            TextInputRefusal::OutsideMemory {
                address: l.data_offset + 48,
                capacity: 16,
            },
        ),
        field(
            "text input that wraps u32",
            l.data_offset,
            u32::MAX - 3,
            0,
            TextInputRefusal::OutsideMemory {
                address: l.data_offset,
                capacity: u32::MAX - 3,
            },
        ),
        field(
            "text input at an odd address",
            l.data_offset + 2,
            8,
            0,
            TextInputRefusal::Unaligned {
                address: l.data_offset + 2,
            },
        ),
        field(
            "text input with a capacity of 0",
            l.data_offset,
            0,
            0,
            TextInputRefusal::CapacityZero,
        ),
        row(
            "text input with the id 0",
            &[UiElement {
                id: 0,
                ..input(l.data_offset, 8)
            }],
            0,
            invalid_field(TextInputRefusal::IdZero),
        ),
        row(
            "password field that wraps",
            &[UiElement {
                layout_flags: TEXT_INPUT_LEAF | LAYOUT_TEXT_WRAP,
                a11y_flags: A11Y_PASSWORD,
                ..input(l.data_offset, 8)
            }],
            0,
            invalid_field(TextInputRefusal::PasswordWraps),
        ),
        HostileImage::new(
            "text input longer than its capacity",
            image(&frame(&[input(l.data_offset + 16, 8)], 0), long_text),
            ViewError::Layout(invalid_field(TextInputRefusal::LengthPastCapacity {
                len: 9,
                capacity: 8,
            })),
        ),
    ];
    let ext_bytes = (MAX_EXT_RECORD_WORDS * size_of::<u32>()) as u32;
    let table = frame_end - ext_bytes;
    let ext_image_with = |ext_offset: u32, ext_count: u32, record: &[u32], elements: &[UiElement], data| {
        let context = FrameContext {
            element_count: elements.len() as u32,
            frame_bytes_used: ext_bytes,
            ext_offset,
            ext_count,
            ..FrameContext::default()
        };
        let mut frame = build_frame(context, elements);
        let start = (table - l.frame_arena_offset) as usize;
        let record: &[u8] = bytemuck::cast_slice(record);
        frame[start..start + record.len()].copy_from_slice(record);
        image(&frame, data)
    };
    let ext_image = |ext_offset: u32, ext_count: u32, record: &[u32], elements: &[UiElement]| {
        ext_image_with(ext_offset, ext_count, record, elements, [0; PASS0_DATA_BYTES])
    };
    let ext = |name: &str, ext_offset: u32, ext_count: u32, record: &[u32], ext_index: u32, reason| {
        let error = LayoutError::InvalidElementExt { index: 2, reason };
        let painted = UiElement { ext_index, ..child };
        let image = ext_image(ext_offset, ext_count, record, &[root, child, painted]);
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let offset = |name: &str, record: &[u32], reason| {
        let error = LayoutError::InvalidElementExt { index: 2, reason };
        let overlay = UiElement {
            layout_flags: OVERLAY,
            ext_index: 1,
            ..child
        };
        let image = ext_image(table, record.len() as u32, record, &[root, child, overlay]);
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let bg = EXT_PAINT_BG << EXT_HOVER_FIELDS_SHIFT;
    let hover = EXT_HOVER_PAINT | bg;
    let unknown_more = (EXT_MORE_BITS + 1) & !EXT_MORE_BITS;
    let active = hover | EXT_ACTIVE_PAINT;
    let sized = [EXT_SIZING, 120 | 720 << 16, 68, 0, 0];
    let view_past = u32::from(MAX_VIEW_PERMILLE) + 1;
    let view_w_past = [EXT_SIZING, 120 | 720 << 16, 68, 0, view_past];
    let view_h_past = [EXT_SIZING, 120 | 720 << 16, 68, 0, view_past << 16];
    let weight_without_expand = [EXT_SIZING, 120 | 720 << 16, 68, 2 << EXT_SIZING_W_WEIGHT_SHIFT, 0];
    let shifted = [EXT_OFFSET, 0, 0];
    let px_past = (MAX_OFFSET_PX + 1) as u32;
    let permille_past = [EXT_OFFSET | EXT_OFFSET_Y_PERMILLE, 0, 10_001];
    let track = |bounds: u32, name: u32| [EXT_CQ_TRACK, bounds, name];
    let lengths = |font: u32, flags: u8, name: u32| {
        let flags = u32::from(flags) << CQ_LERP_FLAGS_SHIFT;
        [EXT_CQ_LERP, 0, 0, font << 16, flags, 0, name]
    };
    let valid_track = 100 | 300 << 16;
    let hover_and_track = [hover | EXT_CQ_TRACK, valid_track, 0, 0, 0, 300 | 100 << 16, 0];
    let padding_flag = u32::from(CQ_LERP_PADDING) << CQ_LERP_FLAGS_SHIFT;
    let linear_flag = u32::from(CQ_LERP_LINEAR) << CQ_LERP_FLAGS_SHIFT;
    let hover_and_lengths = [hover | EXT_CQ_LERP, 0, 0, 0, padding_flag, 0, 0, 0, linear_flag, 0, 0];
    let offset_and_track = [EXT_OFFSET | EXT_CQ_TRACK, valid_track, 0, 300 | 100 << 16, 0];
    let font_past = u32::from(FONT_PX_MASK) + 1;
    let cursor_past = (u32::from(MAX_CURSOR) + 1) << EXT_CURSOR_SHIFT;
    let virtual_frame = |name: &str, elements: &[UiElement], record: &[u32], error| {
        let image = ext_image(table, record.len() as u32, record, elements);
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let column = UiElement {
        id: 7,
        text_offset: l.data_offset,
        ext_index: 1,
        ..child
    };
    let virtual_block = |words: [u32; 2]| [EXT_VIRTUAL_LIST, words[0], words[1]];
    let virtual_list = |name: &str, list: UiElement, record: &[u32], reason| {
        let error = LayoutError::InvalidElementExt { index: 2, reason };
        virtual_frame(name, &[root, child, list], record, error)
    };
    let refused_list = |name: &str, layout_flags: u32, text_len: u32, reason| {
        let list = UiElement {
            layout_flags,
            text_len,
            ..column
        };
        virtual_list(name, list, &virtual_block([0; 2]), reason)
    };
    let virtual_px_past = MAX_VIRTUAL_PX + 1;
    let picture = |name: &str, len: u32, src_w: u32, src_h: u32| {
        let element = UiElement {
            ext_index: 1,
            ..rgba(l.rodata_offset, len)
        };
        let image = ext_image(table, 5, &build_image_record(src_w, src_h, 0), &[element]);
        let error = invalid_pixels(l.rodata_offset, len, src_w, src_h);
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let picture_ext = |name: &str, record: &[u32], text_len: u32, reason| {
        let element = UiElement {
            ext_index: 1,
            ..rgba(l.rodata_offset, text_len)
        };
        let image = ext_image(table, record.len() as u32, record, &[element]);
        let error = LayoutError::InvalidElementExt { index: 0, reason };
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let alt = |name: &str, [offset, len]: [u32; 2], data, error| {
        let record = [EXT_IMAGE, 1 | 1 << 16, 0, offset, len];
        let element = UiElement {
            ext_index: 1,
            ..rgba(l.rodata_offset, 4)
        };
        let image = ext_image_with(table, record.len() as u32, &record, &[element], data);
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    let stack = l.stack_offset;
    let ext_table = |name: &str, ext_offset: u32, ext_count: u32| {
        let error = LayoutError::InvalidExtTable { ext_offset, ext_count };
        let image = ext_image(
            ext_offset,
            ext_count,
            &[hover],
            &[root, child, UiElement { ext_index: 1, ..child }],
        );
        HostileImage::new(name, image, ViewError::Layout(error))
    };
    rows.extend([
        picture("pixels of zero width", 8, 0, 2),
        picture("pixels of zero height", 8, 2, 0),
        picture("RGBA length off its size", 8, 2, 2),
        HostileImage::new(
            "pictures that alias one buffer past the pixel snapshot",
            ext_image(table, 5, &build_image_record(64, 64, 0), &pictures),
            ViewError::Layout(LayoutError::PixelScratchOverflow),
        ),
        picture_ext(
            "picture with a fit past IMAGE_FIT_NONE",
            &build_image_record(1, 1, IMAGE_FIT_NONE + 1),
            4,
            ExtRefusal::ImageFit(IMAGE_FIT_NONE + 1),
        ),
        picture_ext(
            "picture with a free bit in its mode",
            &build_image_record(1, 1, IMAGE_PIXELATED << 3),
            4,
            ExtRefusal::ImageModeBits(IMAGE_PIXELATED << 3),
        ),
        picture_ext(
            "picture with the source 2",
            &build_image_record(0, 0, 2 << IMAGE_SOURCE_SHIFT),
            4,
            ExtRefusal::ImageSource(2),
        ),
        picture_ext(
            "picture with the source 3",
            &build_image_record(0, 0, 3 << IMAGE_SOURCE_SHIFT),
            4,
            ExtRefusal::ImageSource(3),
        ),
        picture_ext(
            "picture by path with a width and no height",
            &build_image_record(1, 0, IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT),
            4,
            ExtRefusal::ImagePathSize(1),
        ),
        picture_ext(
            "picture by path with a height and no width",
            &build_image_record(0, 1, IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT),
            4,
            ExtRefusal::ImagePathSize(1 << 16),
        ),
        HostileImage::new(
            "picture path outside the readable sections",
            ext_image(
                table,
                5,
                &build_image_record(0, 0, IMAGE_SOURCE_PATH << IMAGE_SOURCE_SHIFT),
                &[UiElement {
                    ext_index: 1,
                    ..rgba(l.stack_offset, 4)
                }],
            ),
            ViewError::Layout(LayoutError::EncodedImageOutOfBounds {
                index: 0,
                offset: l.stack_offset,
                len: 4,
            }),
        ),
        alt(
            "picture with an alt text in the Call Stack",
            [l.stack_offset, 4],
            [0; PASS0_DATA_BYTES],
            LayoutError::AltSliceOutOfBounds {
                index: 0,
                offset: l.stack_offset,
                len: 4,
            },
        ),
        alt(
            "picture with an alt text of a length that wraps u32",
            [l.rodata_offset, u32::MAX],
            [0; PASS0_DATA_BYTES],
            LayoutError::AltSliceOutOfBounds {
                index: 0,
                offset: l.rodata_offset,
                len: u32::MAX,
            },
        ),
        alt(
            "picture with an alt text that is no UTF-8",
            [l.data_offset, 4],
            [0xFF; PASS0_DATA_BYTES],
            LayoutError::InvalidAltUtf8 { index: 0 },
        ),
        ext(
            "image block on an element that is no picture",
            table,
            5,
            &build_image_record(1, 1, 0),
            1,
            ExtRefusal::ImageOnOtherElement,
        ),
        ext(
            "color block on an element that is no picture",
            table,
            4,
            &[EXT_MORE, EXT_COLOR_FIELD, 0, COLOR_FIELD_SQUARE],
            1,
            ExtRefusal::ColorField {
                part: COLOR_FIELD_SQUARE,
            },
        ),
        picture_ext(
            "color block with a part past the alpha strip",
            &[EXT_MORE, EXT_COLOR_FIELD, 0, COLOR_FIELD_ALPHA + 1],
            0,
            ExtRefusal::ColorField {
                part: COLOR_FIELD_ALPHA + 1,
            },
        ),
        picture_ext(
            "color block beside an image block",
            &[
                EXT_IMAGE | EXT_MORE,
                1 | 1 << 16,
                0,
                0,
                0,
                EXT_COLOR_FIELD,
                0,
                COLOR_FIELD_HUE,
            ],
            0,
            ExtRefusal::ColorField { part: COLOR_FIELD_HUE },
        ),
        picture_ext(
            "color block on a picture with bytes",
            &[EXT_MORE, EXT_COLOR_FIELD, 0, COLOR_FIELD_ALPHA],
            4,
            ExtRefusal::ColorField {
                part: COLOR_FIELD_ALPHA,
            },
        ),
        ext(
            "ext_index past the table",
            table,
            5,
            &[hover],
            6,
            ExtRefusal::StartsPastTable { ext_index: 6, words: 5 },
        ),
        ext(
            "unknown bit in an ext mask2",
            table,
            2,
            &[EXT_MORE, unknown_more],
            1,
            ExtRefusal::UnknownMask2(unknown_more),
        ),
        ext("ext mask2 of 0", table, 2, &[EXT_MORE, 0], 1, ExtRefusal::EmptyMask2),
        ext(
            "label of the id 0",
            table,
            4,
            &[EXT_MORE, EXT_LABEL_FOR, 0, 0],
            1,
            ExtRefusal::LabelTargetZero,
        ),
        ext(
            "kept scroll on an element that does not scroll",
            table,
            2,
            &[EXT_MORE, EXT_KEEPS_SCROLL],
            1,
            ExtRefusal::KeepsScrollOnOtherElement,
        ),
        HostileImage::new(
            "kept scroll on the root",
            ext_image(
                table,
                2,
                &[EXT_MORE, EXT_KEEPS_SCROLL],
                &[UiElement {
                    layout_flags: root.layout_flags | LAYOUT_SCROLL_Y,
                    ext_index: 1,
                    ..root
                }],
            ),
            ViewError::Layout(LayoutError::InvalidElementExt {
                index: 0,
                reason: ExtRefusal::KeepsScrollOnRoot,
            }),
        ),
        ext(
            "link block with a flag bit",
            table,
            4,
            &[EXT_MORE, EXT_LINK, l.data_offset, 1 | 1 << 16],
            1,
            ExtRefusal::LinkFlags(1),
        ),
        HostileImage::new(
            "link target outside the readable sections",
            ext_image(
                table,
                4,
                &[EXT_MORE, EXT_LINK, l.stack_offset, 4],
                &[root, child, UiElement { ext_index: 1, ..child }],
            ),
            ViewError::Layout(LayoutError::LinkSliceOutOfBounds {
                index: 2,
                offset: l.stack_offset,
                len: 4,
            }),
        ),
        ext(
            "ext mask with no component",
            table,
            5,
            &[bg],
            1,
            ExtRefusal::WithoutBlock { mask: bg },
        ),
        ext(
            "ext record past the table",
            table,
            5,
            &[active],
            1,
            ExtRefusal::EndsPastTable { ext_index: 1, words: 5 },
        ),
        ext_table("unaligned ext table", table + 1, 5),
        ext_table("ext table too long", table, MAX_EXT_WORDS + 1),
        ext_table("ext table in the Call Stack", stack, 5),
        ext_table("ext offset with no table", table, 0),
        ext(
            "Sizing record past the table",
            table,
            4,
            &sized,
            1,
            ExtRefusal::EndsPastTable { ext_index: 1, words: 4 },
        ),
        ext(
            "Sizing record with a width of the View past 1000",
            table,
            5,
            &view_w_past,
            1,
            ExtRefusal::ViewLength {
                is_height: false,
                permille: view_past,
            },
        ),
        ext(
            "Sizing record with a height of the View past 1000",
            table,
            5,
            &view_h_past,
            1,
            ExtRefusal::ViewLength {
                is_height: true,
                permille: view_past,
            },
        ),
        ext(
            "Sizing record with a width weight on an element that does not expand",
            table,
            5,
            &weight_without_expand,
            1,
            ExtRefusal::WeightWithoutExpand {
                is_height: false,
                weight: 2,
            },
        ),
        HostileImage::new(
            "text input with bounds that scrolls",
            ext_image(
                table,
                5,
                &sized,
                &[
                    root,
                    child,
                    UiElement {
                        layout_flags: TEXT_INPUT_LEAF | LAYOUT_SCROLL_Y,
                        ext_index: 1,
                        ..child
                    },
                ],
            ),
            ViewError::Layout(LayoutError::UnsupportedLayoutFlags {
                index: 2,
                flags: TEXT_INPUT_LEAF | LAYOUT_SCROLL_Y,
            }),
        ),
        HostileImage::new(
            "offset on the root",
            ext_image(table, 3, &shifted, &[UiElement { ext_index: 1, ..root }]),
            ViewError::Layout(LayoutError::InvalidElementExt {
                index: 0,
                reason: ExtRefusal::RootOffset,
            }),
        ),
        ext(
            "thousandths with no offset",
            table,
            5,
            &[hover | EXT_OFFSET_X_PERMILLE],
            1,
            ExtRefusal::PermilleWithoutOffset { is_y: false },
        ),
        offset(
            "offset past the bounds of a position",
            &[EXT_OFFSET, px_past, 0],
            ExtRefusal::OffsetRange {
                is_y: false,
                is_permille: false,
                value: px_past as i32,
            },
        ),
        offset(
            "offset past -(1 << 29) pixels",
            &[EXT_OFFSET, 0, px_past.wrapping_neg()],
            ExtRefusal::OffsetRange {
                is_y: true,
                is_permille: false,
                value: -(px_past as i32),
            },
        ),
        offset(
            "offset past 10,000 thousandths",
            &permille_past,
            ExtRefusal::OffsetRange {
                is_y: true,
                is_permille: true,
                value: 10_001,
            },
        ),
        ext(
            "track with its floor at its ceil",
            table,
            3,
            &track(300 | 300 << 16, 0),
            1,
            ExtRefusal::TrackBounds { floor: 300, ceil: 300 },
        ),
        ext(
            "track with a high bit in its name",
            table,
            3,
            &track(100 | 300 << 16, 1 << 8),
            1,
            ExtRefusal::TrackHighBits(1 << 8),
        ),
        ext(
            "track record past the table",
            table,
            2,
            &track(100 | 300 << 16, 0),
            1,
            ExtRefusal::EndsPastTable { ext_index: 1, words: 2 },
        ),
        ext(
            "hover and a track with its floor above its ceil",
            table,
            7,
            &hover_and_track,
            1,
            ExtRefusal::TrackBounds { floor: 300, ceil: 100 },
        ),
        ext(
            "hover and lengths with no flag of a length",
            table,
            11,
            &hover_and_lengths,
            1,
            ExtRefusal::LengthsWithoutFlag,
        ),
        offset(
            "offset and a track with its floor above its ceil",
            &offset_and_track,
            ExtRefusal::TrackBounds { floor: 300, ceil: 100 },
        ),
        ext(
            "lengths with a width of 0",
            table,
            7,
            &lengths(0, CQ_LERP_WIDTH, 0),
            1,
            ExtRefusal::LengthsSizeZero { is_height: false },
        ),
        ext(
            "lengths with a height of 0",
            table,
            7,
            &lengths(0, CQ_LERP_HEIGHT, 0),
            1,
            ExtRefusal::LengthsSizeZero { is_height: true },
        ),
        ext(
            "lengths with no flag of a length",
            table,
            7,
            &lengths(0, CQ_LERP_LINEAR, 0),
            1,
            ExtRefusal::LengthsWithoutFlag,
        ),
        ext(
            "lengths with a high bit in the name of their track",
            table,
            7,
            &lengths(0, CQ_LERP_PADDING, 1 << 8),
            1,
            ExtRefusal::LengthsHighBits(1 << 8),
        ),
        ext(
            "lengths with a font of 0",
            table,
            7,
            &lengths(0, CQ_LERP_FONT_SIZE, 0),
            1,
            ExtRefusal::LengthsFontSize(0),
        ),
        ext(
            "lengths with a font past FONT_PX_MASK",
            table,
            7,
            &lengths(font_past, CQ_LERP_FONT_SIZE, 0),
            1,
            ExtRefusal::LengthsFontSize(font_past),
        ),
        ext(
            "lengths record past the table",
            table,
            6,
            &lengths(0, CQ_LERP_PADDING, 0),
            1,
            ExtRefusal::EndsPastTable { ext_index: 1, words: 6 },
        ),
        ext(
            "cursor hint past MAX_CURSOR",
            table,
            1,
            &[cursor_past],
            1,
            ExtRefusal::Cursor(u32::from(MAX_CURSOR) + 1),
        ),
        virtual_list(
            "virtual list with above_h past MAX_VIRTUAL_PX",
            column,
            &virtual_block([virtual_px_past, 0]),
            ExtRefusal::VirtualLength {
                is_below: false,
                px: virtual_px_past,
            },
        ),
        virtual_list(
            "virtual list with below_h past MAX_VIRTUAL_PX",
            column,
            &virtual_block([0, virtual_px_past]),
            ExtRefusal::VirtualLength {
                is_below: true,
                px: virtual_px_past,
            },
        ),
        virtual_frame(
            "virtual list on the root",
            &[UiElement { ext_index: 1, ..root }, child, child],
            &virtual_block([0; 2]),
            LayoutError::InvalidElementExt {
                index: 0,
                reason: ExtRefusal::VirtualOnRoot,
            },
        ),
        refused_list(
            "virtual list on a column that scrolls",
            LAYOUT_SCROLL_Y,
            0,
            ExtRefusal::VirtualScrolls,
        ),
        refused_list(
            "virtual list on a row",
            CONTAINER_ROW,
            0,
            ExtRefusal::VirtualOnOtherContainer,
        ),
        refused_list(
            "virtual list on a text that scrolls",
            LAYOUT_SCROLL_Y,
            4,
            ExtRefusal::VirtualScrolls,
        ),
        refused_list("virtual list on a leaf", TEXT_INPUT_LEAF, 0, ExtRefusal::VirtualOnLeaf),
        refused_list(
            "virtual list on a centered column",
            ALIGN_CENTER << MAIN_ALIGN_SHIFT,
            0,
            ExtRefusal::VirtualMainAlign,
        ),
        refused_list("virtual list with text", 0, 4, ExtRefusal::VirtualWithText),
        refused_list(
            "virtual list with expand_h",
            LAYOUT_EXPAND_H,
            0,
            ExtRefusal::VirtualExpandH,
        ),
        virtual_list(
            "virtual list with a height",
            UiElement { height: 300, ..column },
            &virtual_block([0; 2]),
            ExtRefusal::VirtualHeight(300),
        ),
        virtual_list(
            "virtual list with max_h",
            column,
            &[EXT_SIZING | EXT_VIRTUAL_LIST, 0, 300 << 16, 0, 0, 0, 0],
            ExtRefusal::VirtualMinMaxH { min_h: 0, max_h: 300 },
        ),
        virtual_list(
            "virtual list with a height of the View",
            column,
            &[EXT_SIZING | EXT_VIRTUAL_LIST, 0, 0, 0, 500 << 16, 0, 0],
            ExtRefusal::VirtualViewH(500),
        ),
        virtual_frame(
            "virtual list with a height in thousandths",
            &[
                root,
                child,
                UiElement {
                    layout_flags: LAYOUT_HEIGHT_PERMILLE,
                    ..column
                },
            ],
            &virtual_block([0; 2]),
            LayoutError::UnsupportedLayoutFlags {
                index: 2,
                flags: LAYOUT_HEIGHT_PERMILLE,
            },
        ),
        virtual_frame(
            "virtual list with the virtual bit of the Host",
            &[
                root,
                child,
                UiElement {
                    layout_flags: LAYOUT_HOST_VIRTUAL,
                    ..column
                },
            ],
            &virtual_block([0; 2]),
            LayoutError::UnsupportedLayoutFlags {
                index: 2,
                flags: LAYOUT_HOST_VIRTUAL,
            },
        ),
    ]);
    rows
}

fn build_frame(context: FrameContext, elements: &[UiElement]) -> Vec<u8> {
    let mut frame = vec![0; PASS0_FRAME_ARENA_BYTES as usize];
    let elements: &[u8] = bytemuck::cast_slice(elements);
    frame[..FRAME_ELEMENTS_OFFSET as usize].copy_from_slice(bytemuck::bytes_of(&context));
    frame[FRAME_ELEMENTS_OFFSET as usize..][..elements.len()].copy_from_slice(elements);
    frame
}

fn run_through_guards(image: &[u8]) -> Vec<Result<(), ViewError>> {
    let mut unaligned = vec![0];
    unaligned.extend_from_slice(image);
    let create = || create_instance(&unaligned[1..], None).map(|created| created.instance);
    let jit = match create() {
        Ok(instance) => instance,
        Err(error) => return vec![Err(ViewError::Load(error))],
    };
    assert_eq!(
        jit.uses_jit(),
        cfg!(target_arch = "x86_64"),
        "the JIT translates every image that verifies"
    );
    let mut instances = vec![jit];
    if cfg!(target_arch = "x86_64") {
        let mut interpreter = create().expect("an image that verified once verifies again");
        interpreter.switch_engine();
        instances.push(interpreter);
    }
    instances.into_iter().map(render_first_frame).collect()
}

fn render_first_frame(mut instance: NakInstance) -> Result<(), ViewError> {
    instance
        .run_render(FrameContext::default(), &[])
        .map_err(ViewError::Guest)?;
    LayoutSolver::new()
        .capture_and_validate_pass0(&instance.view(), [0, 0], &mut EncodedImages::default())
        .map_err(ViewError::Layout)
}

#[test]
fn pipeline_a_real_guest_packs_verifies_renders_three_frames_and_lays_out_with_zero_copy_text() {
    build_guests();
    let elf = read_guest_elf("hello");
    let packed = nak_pack::pack(&elf, &TEST_KEY).expect("pack the hello ELF");
    let image = &packed.image;

    let verified = verify_nak(image).expect("the packed image verifies");
    let header: NakHeader = bytemuck::pod_read_unaligned(&image[..HEADER_BYTES]);
    let manifest: NakManifestSection = bytemuck::pod_read_unaligned(read_section_bytes(&elf, ".nak_manifest"));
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
        viewport_width: 800,
        viewport_height: 600,
        ..FrameContext::default()
    };

    let frame = render_frame(&mut instance, &mut solver, viewport);
    assert_eq!(frame.output_flags, 0);
    let mut fonts = HostFonts::new();
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut fonts,
        &mut primitives,
    );
    assert!(solved.emitted_primitives > 0);
    let elements = solver.elements();
    assert_eq!(elements.len(), 5);
    let (greeting, clicks, letter) = (elements[1], elements[3], elements[4]);
    let button_id = elements[2].id;
    assert_ne!(button_id, 0);
    let tail_offset = frame.frame_arena_offset + frame.frame_arena_size - frame.frame_bytes_used;
    assert!((layout.rodata_offset..layout.rodata_offset + layout.rodata_size).contains(&greeting.text_offset));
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
    let trailing_tlv_len = parse_nak_envelope(image).unwrap().trailing_tlv.len() as u64;
    let growth = (trailing_tlv_len + 4).next_multiple_of(4);
    let grown_code_size = header.code_size + growth as u32;
    tampered[code_size..code_size + 4].copy_from_slice(&grown_code_size.to_le_bytes());
    assert_eq!(
        verify_nak(&tampered).err(),
        Some(NakVerifyError::Envelope(EnvelopeError::TruncatedPayload {
            expected: image.len() as u64 - trailing_tlv_len + growth,
            actual: image.len() as u64,
        }))
    );

    let table = packed.symbol_table.as_deref().expect("hello has functions");
    let entry = table
        .lines()
        .find_map(|line| line.strip_suffix(" nak_render"))
        .and_then(|fields| fields.split(' ').next())
        .expect("nak_render is in the symbols");
    assert_eq!(
        u32::from_str_radix(entry, 16),
        Ok(ARENA_CODE_OFFSET + header.entry_offset)
    );
}

// Catches a hostile .nak that verifies, runs or passes Pass 0, or that stops at another guard or
// with another error than its row names, an image at an odd address that fails to verify, and
// a JIT that stops where the interpreter does not.
#[test]
fn every_hostile_image_stops_at_its_guard_on_both_engines() {
    let rows = [build_verify_rows(), build_execution_rows(), build_pass0_rows()];
    let misjudged: Vec<String> = rows
        .iter()
        .flatten()
        .filter_map(|row| {
            let stops = run_through_guards(&row.image);
            let is_stopped = stops.iter().all(|stop| stop.as_ref().err() == Some(&row.expected));
            (!is_stopped).then(|| format!("{}: {stops:?}", row.name))
        })
        .collect();
    assert!(
        misjudged.is_empty(),
        "rows that miss their guard, with the stop on each engine:\n{}",
        misjudged.join("\n")
    );
}

// Catches a Host that refuses an image asking for a permission a newer nak-pack allows
#[test]
fn an_image_that_asks_for_a_permission_the_host_does_not_know_loads_and_renders() {
    let code = [NOP, ret()].map(u32::to_le_bytes);
    let payload = [code.as_flattened(), b"hello", &[1, 2, 3, 4]].concat();
    let mut header = test_header(8, 5, 4);
    header.permissions = 1;
    let stops = run_through_guards(&signed_image(header, &payload));
    assert!(stops.iter().all(Result::is_ok), "{stops:?}");
}

#[test]
fn hello_served_by_nakd_loads_verified_over_quic_and_tcp_and_lays_out_its_frame() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack the hello ELF");
    let dir = env::temp_dir().join(format!("nak-pipeline-nakd-{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the served directory");
    fs::write(dir.join("hello.nak"), &packed.image).expect("write hello.nak");
    let server = LocalServer::start(&dir, &TEST_KEY);

    let mut loaded = None;
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let remote = server.parse_link("/hello");
        let link = remote.to_string();
        let route_len = remote.route().len();
        let (net, loads) = connect_client(transports);
        let mut view = View::open_remote(remote, &net, &mut build_memory_pins());
        assert_eq!(view.format_title(), "hello");
        let (ticket, kind) = wait_for_event(&loads);
        assert!(view.holds_load_ticket(ticket));
        let NetEventKind::Load(outcome) = kind else {
            panic!("the network thread reports an image");
        };
        view.complete_load(outcome, &mut build_memory_pins(), false);

        let guest = view.guest().expect("the image loads");
        assert_eq!(view.format_address(), link);
        assert_eq!(
            view.publisher_key().unwrap().format_status().as_deref(),
            Some("Verified")
        );
        assert_eq!(guest.image_len(), packed.image.len());
        assert_eq!(guest.tx_bytes(), Some(size_of::<Flight1RequestHeader>() + route_len));
        assert_eq!(
            guest.rx_bytes(),
            Some(size_of::<Flight1ResponseHeader>() + "hello".len() + packed.image.len())
        );
        let timings = guest.timings().expect("a remote load keeps its timings");
        assert!(timings.connect_us <= timings.first_byte_us);
        assert!(timings.first_byte_us <= timings.total_us);
        loaded = Some(view);
    }
    let mut view = loaded.expect("each transport loads hello");
    let viewport = FrameContext {
        viewport_width: 800,
        viewport_height: 600,
        ..FrameContext::default()
    };
    view.render(viewport, &mut FrameTimings::default());
    assert!(view.is_running());
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = view.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        -1,
        -1,
        &mut HostFonts::new(),
        &mut primitives,
    );
    assert!(solved.emitted_primitives > 0);
    assert_eq!(view.element_count(), 5);
    drop(server);
    fs::remove_dir_all(&dir).expect("remove the served directory");
}

// Catches end-to-end Query fetch, request cancellation, Oversized retry with its Console hint, one-shot Action delivery,
// the messages of a stream lost or out of order, a stream without its one `STREAM` row, and the bytes of a chunk counted
// in the unary budget of the View
#[test]
fn a_served_guest_reads_its_queries_its_stream_and_sends_its_action_through_nakd() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("requests"), &TEST_KEY).expect("pack requests");
    let dir = TempDir::create("pipeline-requests");
    fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
    let saved = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let router = nakd::Router::new()
        .query("/items/1", |_| Ok(nakd::Reply::text("page 1")))
        .query("/items/2", |_| Ok(nakd::Reply::text("page 2")))
        .query("/big", |_| Ok(nakd::Reply::bytes(vec![b'x'; BIG_ANSWER_BYTES])))
        .action("/save", {
            let saved = std::sync::Arc::clone(&saved);
            move |request| {
                saved.lock().unwrap().push(request.body().clone());
                Ok(nakd::Reply::bytes(request.body().clone()))
            }
        })
        .stream("/feed", CONTENT_UTF8, |_, writer| {
            for at in 1..=5 {
                writer.try_send_message(format!("m{at}")).unwrap();
            }
            Ok(())
        });
    let limits = nakd::ServerLimits::default();
    let server = LocalServer::start_with_router(&dir.path, &TEST_KEY, limits, router);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
    let (ticket, kind) = wait_for_event(&loads);
    assert!(view.holds_load_ticket(ticket));
    let NetEventKind::Load(outcome) = kind else {
        panic!("the network thread reports an image");
    };
    assert!(view.complete_load(outcome, &mut pins, false));
    let viewport = FrameContext {
        viewport_width: 640,
        viewport_height: 480,
        ..FrameContext::default()
    };
    let has_text = |view: &View, text: &str| {
        let solver = view.solver();
        (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
    };
    view.render(viewport, &mut FrameTimings::default());
    view.render(viewport, &mut FrameTimings::default());
    let big = format!("big {BIG_ANSWER_BYTES}");
    let wanted = ["page 2", big.as_str(), "hello", "taken 1", "m1m2m3m4m5", "msgs 5"];
    while !wanted.iter().all(|text| has_text(&view, text)) {
        let result = (loads.recv_timeout(LOAD_WAIT)).expect("the network thread answers a call");
        let NetEventKind::Call(call) = result.kind else {
            panic!("a call ends with the result of a call");
        };
        view.complete_call(result.ticket, call);
        view.render(viewport, &mut FrameTimings::default());
    }
    view.render(viewport, &mut FrameTimings::default());
    assert!(has_text(&view, "taken 1"));
    let rows = view.guest().expect("a guest runs").requests().rows();
    let paths: Vec<&str> = rows.iter().map(|row| row.path.as_str()).collect();
    let streams: Vec<_> = (rows.iter())
        .filter(|row| row.op == OP_STREAM_OPEN)
        .map(|row| (row.path.as_str(), row.outcome))
        .collect();
    assert_eq!(streams, [("/feed", CQE_OUTCOME_OK)]);
    assert_eq!(rows.iter().filter(|row| row.path == "/big").count(), 2, "{paths:?}");
    let first = rows
        .iter()
        .find(|row| row.path == "/items/1")
        .expect("the first query is logged");
    assert_eq!(first.outcome, CQE_OUTCOME_CANCELLED);
    let told = (view.console().lines().iter()).any(|line| line.text.contains("Query::set_buffer_bytes(40000)"));
    assert!(told);
    assert_eq!(*saved.lock().unwrap(), [bytes::Bytes::from_static(b"hello")]);
    drop(server);
}

// Catches a `STREAM` of a file of the served folder that nakd answers `NotFound`, the bytes of a file past one chunk lost,
// doubled or out of order, a stream of a file that does not end after its last byte, a missing file, a forbidden name or
// a path through `..` that a stream reads or refuses otherwise than a `QUERY`, and a refusal that leaves the connection
// unusable for the next stream
#[test]
fn a_served_guest_streams_a_file_of_the_folder_and_its_refused_paths_fail_as_a_query_does() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("static_stream"), &TEST_KEY).expect("pack static_stream");
    let dir = TempDir::create("pipeline-static-stream");
    fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
    fs::create_dir_all(dir.path.join("data")).expect("create the data folder");
    let file: Vec<u8> = (0..STATIC_STREAM_BYTES).map(|at| (at * 7 + at / 251) as u8).collect();
    let after = b"the stream after the refusals";
    fs::write(dir.path.join("data/world.bin"), &file).expect("write world.bin");
    fs::write(dir.path.join("data/world.key"), b"secret").expect("write world.key");
    fs::write(dir.path.join("data/after.bin"), after).expect("write after.bin");
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let sum =
        |bytes: &[u8]| (bytes.iter()).fold(FNV_OFFSET, |sum, &byte| (sum ^ u32::from(byte)).wrapping_mul(FNV_PRIME));
    let wanted = [
        format!("file {} {}", file.len(), sum(&file)),
        "file end 1".to_owned(),
        format!("after {} {}", after.len(), sum(after)),
        "after end 1".to_owned(),
    ];
    let refused = [
        ("/data/absent.bin", TRANSPORT_ERR_NOT_FOUND),
        ("/data/world.key", TRANSPORT_ERR_NOT_FOUND),
        ("/index.nak", TRANSPORT_ERR_NOT_FOUND),
        ("/data/../world.bin", TRANSPORT_ERR_INVALID_ARG),
    ];
    let viewport = FrameContext {
        viewport_width: 640,
        viewport_height: 480,
        ..FrameContext::default()
    };
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        let mut pins = build_memory_pins();
        let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
        let (_, kind) = wait_for_event(&loads);
        let NetEventKind::Load(outcome) = kind else {
            panic!("the network thread reports an image");
        };
        assert!(view.complete_load(outcome, &mut pins, false));
        let has_text = |view: &View, text: &str| {
            let solver = view.solver();
            (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
        };
        view.render(viewport, &mut FrameTimings::default());
        while !wanted.iter().all(|text| has_text(&view, text)) {
            let result = (loads.recv_timeout(LOAD_WAIT)).expect("the network thread answers a call");
            let NetEventKind::Call(call) = result.kind else {
                panic!("a call ends with the result of a call");
            };
            view.complete_call(result.ticket, call);
            view.render(viewport, &mut FrameTimings::default());
        }
        let rows = view.guest().expect("a guest runs").requests().rows();
        let find_rows = |path: &str| {
            (rows.iter().filter(|row| row.path == path))
                .map(|row| (row.op, row.outcome, row.code))
                .collect::<Vec<_>>()
        };
        for (path, code) in refused {
            assert_eq!(
                find_rows(path),
                [
                    (OP_STREAM_OPEN, CQE_OUTCOME_TRANSPORT_ERROR, code),
                    (OP_QUERY, CQE_OUTCOME_TRANSPORT_ERROR, code)
                ],
                "{transports:?} {path}"
            );
        }
        let file_row =
            (rows.iter().find(|row| row.path == "/data/world.bin")).expect("the stream of the file is logged");
        assert_eq!(
            (file_row.op, file_row.outcome, file_row.bytes),
            (OP_STREAM_OPEN, CQE_OUTCOME_OK, file.len() as u64),
            "{transports:?}"
        );
    }
    drop(server);
}

// Catches a served app with the record whose first frame sends its query of the route again where the reply came with
// the app, a handler of the route that runs twice for one load, and a load that does not carry the reply on a transport
#[test]
fn a_served_guest_with_the_record_takes_the_reply_of_its_route_that_came_with_the_app() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("requests"), &TEST_KEY).expect("pack requests");
    let dir = TempDir::create("pipeline-prefetch");
    fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let router = nakd::Router::new().query("/items/7", {
        let calls = std::sync::Arc::clone(&calls);
        move |_| {
            calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(nakd::Reply::text("page 7"))
        }
    });
    let limits = nakd::ServerLimits::default();
    let server = LocalServer::start_with_router(&dir.path, &TEST_KEY, limits, router);
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        calls.store(0, std::sync::atomic::Ordering::SeqCst);
        let (net, loads) = connect_client(transports);
        let mut pins = build_memory_pins();
        let mut view = View::open_remote(server.parse_link("/items/7"), &net, &mut pins);
        let (ticket, kind) = wait_for_event(&loads);
        let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
            panic!("{transports:?} the network thread reports an image");
        };
        assert!(fetched.has_route_payload, "{transports:?}");
        assert!(view.complete_load(Ok(Fetched::App(fetched)), &mut pins, false));
        let viewport = FrameContext {
            viewport_width: 640,
            viewport_height: 480,
            ..FrameContext::default()
        };
        let has_text = |view: &View, text: &str| {
            let solver = view.solver();
            (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
        };
        view.render(viewport, &mut FrameTimings::default());
        assert!(has_text(&view, "loading"), "{transports:?}");
        let mut has_claimed = false;
        while !has_text(&view, "page 7") {
            let result = loads
                .recv_timeout(LOAD_WAIT)
                .expect("the network thread answers a call");
            let NetEventKind::Call(call) = result.kind else {
                panic!("{transports:?} a call ends with the result of a call");
            };
            has_claimed |= result.ticket == ticket;
            view.complete_call(result.ticket, call);
            view.render(viewport, &mut FrameTimings::default());
        }
        assert!(
            has_claimed,
            "{transports:?} the query of the route holds the ticket of the load"
        );
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1, "{transports:?}");
    }
}

// Catches a served picture by path with the size of the guest that lays out at another size while its file is on the way,
// keeps the size of the guest once the header of its file arrives, or keeps it after its pixels fail to decode
#[test]
fn a_served_guest_lays_out_its_sized_pictures_by_path_at_the_guest_size_until_the_file_arrives() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("pictures_sized"), &TEST_KEY).expect("pack pictures_sized");
    let dir = TempDir::create("pipeline-sized-paths");
    fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
    let mut broken = PNG.to_vec();
    let data_at = (broken.windows(4).position(|chunk| chunk == b"IDAT")).expect("the PNG holds IDAT") + 6;
    broken[data_at] ^= 0xFF;
    let header_size = parse_header(PNG).unwrap().to_size_word();
    assert_eq!(parse_header(&broken).unwrap().to_size_word(), header_size);
    let router = nakd::Router::new()
        .query("/held.png", |_| Ok(nakd::Reply::bytes(PNG.to_vec())))
        .query("/broken.png", {
            let broken = broken.clone();
            move |_| Ok(nakd::Reply::bytes(broken.clone()))
        });
    let limits = nakd::ServerLimits::default();
    let server = LocalServer::start_with_router(&dir.path, &TEST_KEY, limits, router);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(outcome) = kind else {
        panic!("the network thread reports an image");
    };
    assert!(view.complete_load(outcome, &mut pins, false));
    let viewport = FrameContext {
        viewport_width: 640,
        viewport_height: 480,
        ..FrameContext::default()
    };
    view.render(viewport, &mut FrameTimings::default());
    let solve = |view: &mut View| {
        let view_rect = ClipRect::from_viewport(0, 0, 640, 480);
        let mut primitives = [GpuPrimitive::default(); 32];
        view.solve(view_rect, -1, -1, &mut HostFonts::new(), &mut primitives);
        let solver = view.solver();
        let pictures = (0..solver.elements().len())
            .filter(|&index| solver.elements()[index].layout_flags & LEAF_KIND_MASK == PIXELS_LEAF);
        let boxes = pictures.map(|index| solver.node_rect(index));
        boxes.map(|rect| [rect.w, rect.h]).collect::<Vec<_>>()
    };
    let header = [header_size & 0xFFFF, header_size >> 16].map(|side| side as i32);
    assert_eq!(solve(&mut view), [[120, 80], [60, 40]]);
    view.start_picture_fetches(Instant::now(), true);
    let mut arrived = Vec::new();
    while arrived.len() < 2 {
        let result = (loads.recv_timeout(LOAD_WAIT)).expect("the network thread answers a picture");
        let NetEventKind::Call(call) = result.kind else {
            panic!("a picture ends with the result of a call");
        };
        arrived.push((result.ticket, call));
    }
    assert_eq!(solve(&mut view), [[120, 80], [60, 40]]);
    for (ticket, call) in arrived {
        assert!(view.complete_call(ticket, call));
    }
    for job in view.take_path_headers(usize::MAX) {
        view.accept_path_header(job.id, CopyHeader::read(job.copy_serial, &job.bytes));
    }
    assert_eq!(solve(&mut view), [header, header]);
    let broken_id = (view.solver().encoded_pictures().iter())
        .map(|picture| picture.id)
        .nth(1)
        .expect("the second picture holds a slot");
    let decoded = decode_levels(&broken, parse_header(&broken).unwrap(), 0);
    assert!(decoded.is_err());
    assert!(view.accept_decode(broken_id, decoded));
    assert_eq!(solve(&mut view), [header, [0, 0]]);
    drop(server);
}

// Catches an indexed picture that waits for its bytes to get its size, a picture fetch that leaves before the index, a
// `Query` or a `Stream` answered to the guest ahead of the index that checks it, a lookup that misses a path with a
// `?query`, and a file changed on disk after the pack that reaches the guest or draws, or that stops the View
#[test]
fn a_served_guest_with_an_asset_index_sizes_its_pictures_from_the_index_and_refuses_files_changed_after_the_pack() {
    build_guests();
    let site = IndexedSite::create("pipeline-asset-index", 0);
    let server = LocalServer::start(&site.dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
    let (_, kind) = wait_for_event(&loads);
    let NetEventKind::Load(outcome) = kind else {
        panic!("the network thread reports an image");
    };
    assert!(view.complete_load(outcome, &mut pins, false));
    view.render(build_indexed_viewport(), &mut FrameTimings::default());
    assert_eq!(solve_and_place_pictures(&mut view), [[0, 0], [0, 0]]);
    view.start_picture_fetches(Instant::now(), true);
    assert!(!view.has_picture_fetches());
    let (index_ticket, index_answer, answers) = site.collect_index_and_answers(&view, &loads, INDEXED_FIRST_ANSWERS);
    for (ticket, answer) in answers {
        assert!(view.complete_call(ticket, answer));
    }
    view.render(build_indexed_viewport(), &mut FrameTimings::default());
    assert!(has_element_text(&view, "note pending"));
    assert!(has_element_text(&view, "stale note pending"));
    assert!(view.complete_call(index_ticket, index_answer));
    assert!(!view.has_picture_fetches());
    let rows = view.guest().expect("a guest runs").requests().rows();
    let index_rows: Vec<_> = (rows.iter().filter(|row| row.op == INDEX_ROW_OP))
        .map(|row| (row.path.as_str(), row.outcome, row.bytes))
        .collect();
    assert_eq!(index_rows, [("/.nakidx", CQE_OUTCOME_OK, site.index.len() as u64)]);
    let size = site.picture_size;
    assert_eq!(solve_and_place_pictures(&mut view), [size, size]);
    view.render(build_indexed_viewport(), &mut FrameTimings::default());
    assert!(has_element_text(&view, INDEXED_NOTE));
    assert!(has_element_text(&view, "stale note file differs from its signed hash"));
    check_changed_files(&mut view, &loads, &site);
    drop(server);
}

// Catches a reply of the route that came with the app and reaches the guest ahead of the asset index that checks it
#[test]
fn a_served_guest_with_an_asset_index_takes_the_reply_of_its_route_after_the_index() {
    build_guests();
    let dir = TempDir::create("pipeline-asset-index-route");
    fs::create_dir_all(dir.path.join("data")).expect("create the data folder");
    fs::write(dir.path.join("data/note.txt"), INDEXED_NOTE).expect("write note.txt");
    let index = build_folder_index(&dir.path).expect("index the folder");
    let options = PackOptions {
        asset_index: Some(&index),
        ..PackOptions::default()
    };
    let packed = nak_pack::pack_with_options(&read_guest_elf("requests"), &TEST_KEY, options).expect("pack requests");
    fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
    fs::write(dir.path.join("index.nakidx"), &index).expect("write index.nakidx");
    let router = nakd::Router::new().query("/items/7", |_| Ok(nakd::Reply::text("page 7")));
    let limits = nakd::ServerLimits::default();
    let server = LocalServer::start_with_router(&dir.path, &TEST_KEY, limits, router);
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        let mut pins = build_memory_pins();
        let mut view = View::open_remote(server.parse_link("/items/7"), &net, &mut pins);
        let (load_ticket, kind) = wait_for_event(&loads);
        let NetEventKind::Load(Ok(Fetched::App(fetched))) = kind else {
            panic!("{transports:?} the network thread reports an image");
        };
        assert!(fetched.has_route_payload, "{transports:?}");
        assert!(view.complete_load(Ok(Fetched::App(fetched)), &mut pins, false));
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
        let mut index_answer = None;
        let mut has_route_reply = false;
        while index_answer.is_none() || !has_route_reply {
            let result = (loads.recv_timeout(LOAD_WAIT)).expect("the network thread answers a call");
            let NetEventKind::Call(call) = result.kind else {
                panic!("{transports:?} a call ends with the result of a call");
            };
            if call.body == index {
                index_answer = Some((result.ticket, call));
                continue;
            }
            has_route_reply |= result.ticket == load_ticket;
            assert!(view.complete_call(result.ticket, call), "{transports:?}");
            view.render(build_indexed_viewport(), &mut FrameTimings::default());
        }
        assert!(has_element_text(&view, "loading"), "{transports:?}");
        assert!(!has_element_text(&view, "page 7"), "{transports:?}");
        let (ticket, answer) = index_answer.expect("the index arrived");
        assert!(view.complete_call(ticket, answer));
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
        assert!(has_element_text(&view, "page 7"), "{transports:?}");
    }
    drop(server);
}

// Catches a folder app whose index waits for a fetch, or whose pictures wait for their bytes to get their size, a file of
// the folder changed after the pack that reaches the guest or draws, and an app whose index is missing or of another
// build that opens or that the list of the folder shows, where nakd serving the folder skips it
#[test]
fn a_folder_with_an_asset_index_sizes_its_pictures_at_once_and_refuses_files_changed_after_the_pack() {
    build_guests();
    let site = IndexedSite::create("pipeline-asset-index-folder", 0);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut view = View::open_local(&site.dir.path, ROOT_ROUTE, &net).expect("the folder opens");
    assert!(view.guest().is_some());
    view.render(build_indexed_viewport(), &mut FrameTimings::default());
    check_changed_files(&mut view, &loads, &site);
    let index_path = site.dir.path.join("index.nakidx");
    fs::copy(site.dir.path.join("index.nak"), site.dir.path.join("shop.nak")).expect("copy the app");
    fs::write(&index_path, encode_asset_index(&[]).expect("encode an empty index")).expect("write another index");
    let reasons = [
        "index.nakidx does not match its .nak, it comes from another build or is damaged",
        "its .nak signs an asset index and index.nakidx is missing beside it",
    ];
    for (at, reason) in reasons.into_iter().enumerate() {
        if at == 1 {
            fs::remove_file(&index_path).expect("remove the index");
        }
        let opened = View::open_local(&site.dir.path, ROOT_ROUTE, &net).expect("the folder opens its list");
        assert!(opened.catalog().is_some(), "{reason}");
        let lines: Vec<&str> = opened.console().lines().iter().map(|line| line.text.as_str()).collect();
        let skipped = [
            format!("Skipped index.nak ({reason})"),
            "Skipped shop.nak (its .nak signs an asset index and shop.nakidx is missing beside it)".to_owned(),
        ];
        for line in &skipped {
            assert!(lines.contains(&line.as_str()), "{lines:?}");
        }
    }
}

// Catches an index past the 16 MiB of a guest `Query` that the query of the Host, the network thread or nakd cuts at
// that limit, which would fail the View of a large site
#[test]
fn a_served_guest_takes_an_asset_index_past_the_limit_of_a_query() {
    build_guests();
    let site = IndexedSite::create("pipeline-asset-index-large", INDEXED_LARGE_FILLERS);
    assert!(site.index.len() > MAX_SQE_RECV_BYTES as usize);
    let server = LocalServer::start(&site.dir.path, &TEST_KEY);
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        let mut pins = build_memory_pins();
        let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
        let (_, kind) = wait_for_event(&loads);
        let NetEventKind::Load(outcome) = kind else {
            panic!("the network thread reports an image");
        };
        assert!(view.complete_load(outcome, &mut pins, false));
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
        let (ticket, index, answers) = site.collect_index_and_answers(&view, &loads, INDEXED_FIRST_ANSWERS);
        for (ticket, answer) in answers {
            assert!(view.complete_call(ticket, answer));
        }
        assert!(view.complete_call(ticket, index), "{transports:?}");
        assert!(view.is_running(), "{transports:?}");
        assert_eq!(
            solve_and_place_pictures(&mut view),
            [site.picture_size; 2],
            "{transports:?}"
        );
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
        assert!(has_element_text(&view, INDEXED_NOTE), "{transports:?}");
    }
    drop(server);
}

// Catches an index that a server or a path between answers with other bytes, or does not serve, which leaves the View
// running with the answers it held, a Reload that does not run the app again, a network error that fails the View or
// does not send the query again, and a server that stays away that keeps the View waiting
#[test]
fn a_served_guest_whose_asset_index_arrives_wrong_fails_with_the_reason_and_a_network_error_asks_again() {
    build_guests();
    let site = IndexedSite::create("pipeline-asset-index-wrong", 0);
    let server = LocalServer::start(&site.dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    // The answers of the instance a failure stopped that were on the way when it stopped come ahead of the next image
    let take_load = |view: &mut View, pins: &mut PinStore| {
        let outcome = loop {
            if let (_, NetEventKind::Load(outcome)) = wait_for_event(&loads) {
                break outcome;
            }
        };
        view.complete_load(outcome, pins, false);
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
        let (ticket, index, answers) = site.collect_index_and_answers(view, &loads, INDEXED_FIRST_ANSWERS);
        for (ticket, answer) in answers {
            assert!(view.complete_call(ticket, answer));
        }
        (ticket, index)
    };
    let mut pins = build_memory_pins();
    let mut flipped = site.index.clone();
    flipped[INDEXED_FLIPPED_BYTE] ^= 1;
    let truncated = site.index[..site.index.len() - 1].to_vec();
    let not_of_image =
        "the server sent a malformed asset index (does not match its .nak, it comes from another build or is damaged)";
    let wrong_answers = [
        (build_hashed_answer(flipped), not_of_image),
        (build_hashed_answer(truncated), not_of_image),
        (
            CallResult::fail(TRANSPORT_ERR_NOT_FOUND),
            "the server does not serve the asset index that the app signs",
        ),
        (
            CallResult::fail(TRANSPORT_ERR_PROTOCOL_ERROR),
            "the asset index query ended with transport error 12",
        ),
    ];
    for (answer, reason) in wrong_answers {
        let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
        view.skip_index_retry();
        let (ticket, _) = take_load(&mut view, &mut pins);
        let code = if answer.outcome == CQE_OUTCOME_OK {
            TRANSPORT_ERR_INTEGRITY
        } else {
            answer.code
        };
        assert!(view.complete_call(ticket, answer));
        assert!(view.is_stopped());
        let rows = view.guest().expect("the guest of the View stays").requests().rows();
        let index_row = (rows.iter().find(|row| row.op == INDEX_ROW_OP)).expect("the query of the index is logged");
        assert_eq!(
            (index_row.outcome, index_row.code),
            (CQE_OUTCOME_TRANSPORT_ERROR, code),
            "{reason}"
        );
        let banner = view.build_banner().expect("the View stopped").text;
        assert!(banner.ends_with(reason), "{banner}");
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
        assert!(!has_element_text(&view, INDEXED_NOTE));
        view.reload(&net, &mut pins);
        let (ticket, index) = take_load(&mut view, &mut pins);
        assert!(view.complete_call(ticket, index));
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
        assert!(view.is_running(), "{reason}");
        assert!(has_element_text(&view, INDEXED_NOTE), "{reason}");
    }
    let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
    let (mut ticket, index) = take_load(&mut view, &mut pins);
    let failed_at = Instant::now();
    assert!(view.complete_call(ticket, CallResult::fail(TRANSPORT_ERR_TIMEOUT)));
    assert!(view.is_running());
    let retry_at = (view.find_picture_retry()).expect("the query of the index waits for its retry");
    assert!(retry_at > failed_at);
    view.wake_picture_retries(retry_at);
    assert_eq!(view.find_picture_retry(), None);
    let result = (loads.recv_timeout(LOAD_WAIT)).expect("the query of the index leaves again");
    let NetEventKind::Call(answer) = result.kind else {
        panic!("the index ends with the result of a call");
    };
    assert_eq!(answer.body, index.body);
    assert!(view.complete_call(result.ticket, answer));
    view.render(build_indexed_viewport(), &mut FrameTimings::default());
    assert!(view.is_running());
    assert!(has_element_text(&view, INDEXED_NOTE));
    let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
    (ticket, _) = take_load(&mut view, &mut pins);
    for attempt in 1..=MAX_INDEX_ATTEMPTS {
        assert!(view.complete_call(ticket, CallResult::fail(TRANSPORT_ERR_RESET_OR_TRUNCATED)));
        if attempt == MAX_INDEX_ATTEMPTS {
            break;
        }
        assert!(view.is_running(), "{attempt}");
        let retry_at = (view.find_picture_retry()).expect("the query of the index waits for its retry");
        view.wake_picture_retries(retry_at);
        let result = (loads.recv_timeout(LOAD_WAIT)).expect("the query of the index leaves again");
        ticket = result.ticket;
    }
    assert!(view.is_stopped());
    let banner = view.build_banner().expect("the View stopped").text;
    let unreachable = format!("the server did not answer the asset index query in {MAX_INDEX_ATTEMPTS} attempts");
    assert!(banner.ends_with(&unreachable), "{banner}");
    drop(server);
}

// Catches a second load of a served app that does not send the hash of the first, a `NakUpToDate` that reaches the View
// without the image, and a first frame of the cached image that differs from the first frame of the full one
#[test]
fn a_second_load_of_a_served_app_takes_its_image_from_the_cache_and_draws_the_same_first_frame() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("requests"), &TEST_KEY).expect("pack requests");
    let dir = TempDir::create("pipeline-cached");
    fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let viewport = FrameContext {
        viewport_width: 640,
        viewport_height: 480,
        ..FrameContext::default()
    };
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        let mut pins = build_memory_pins();
        let mut frames = Vec::new();
        for is_second in [false, true] {
            let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
            // @ORDERING The calls of the first View can answer after its drop, ahead of the second load
            let outcome = loop {
                if let (_, NetEventKind::Load(outcome)) = wait_for_event(&loads) {
                    break outcome;
                }
            };
            view.complete_load(outcome, &mut pins, false);
            let guest = view.guest().expect("the image loads");
            assert_eq!(guest.is_image_cached(), is_second, "{transports:?}");
            assert_eq!(guest.image_len(), packed.image.len(), "{transports:?}");
            let rx_bytes = guest.rx_bytes().unwrap();
            assert_eq!(rx_bytes < packed.image.len(), is_second, "{transports:?}");
            view.render(viewport, &mut FrameTimings::default());
            let solver = view.solver();
            let texts: Vec<String> = (0..solver.elements().len())
                .map(|index| solver.element_text(index).to_owned())
                .collect();
            frames.push(texts);
        }
        assert!(!frames[0].is_empty(), "{transports:?}");
        assert_eq!(frames[0], frames[1], "{transports:?}");
    }
}

// Catches a screenshot of an app with the record that draws its page before the reply of its route that came with it
#[test]
fn pipeline_c_a_screenshot_of_a_served_app_with_the_record_draws_the_reply_of_its_route() {
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("requests"), &TEST_KEY).expect("pack requests");
    let dir = TempDir::create("pipeline-prefetch-screenshot");
    fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
    let router = nakd::Router::new().query("/items/7", |_| Ok(nakd::Reply::text("page 7")));
    let limits = nakd::ServerLimits::default();
    let server = LocalServer::start_with_router(&dir.path, &TEST_KEY, limits, router);
    let (net, loads) = connect_client(Transports::BOTH);
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(server.parse_link("/items/7"), &net, &mut pins);
    wait_for_load(&mut view, &loads, &mut pins);
    let settings = SettingsState::default();
    write_screenshot(
        &mut view,
        &mut base,
        &settings,
        &loads,
        ENCODED_PAGE,
        DEFAULT_SCALE_PERMILLE,
        &dir.path.join("prefetch.png"),
    )
    .expect("the screenshot of the app is written");
    drop(base);
    let solver = view.solver();
    let texts: Vec<_> = (0..solver.elements().len())
        .map(|index| solver.element_text(index))
        .collect();
    assert!(texts.contains(&"page 7"), "{texts:?}");
}

// Runs three hidden Views of one key, the requests guest against a router that sends a message every 20 ms or the app at
// the link in NAK_HIDDEN_STREAM_LINK, renders a View when its wake rule and the budget of the key make it due, and prints
// the wakes a second with the microseconds and the instructions of one hidden render
#[test]
#[ignore]
fn measure_hidden_views_with_a_stream() {
    let served_link = env::var(HIDDEN_STREAM_LINK_VARIABLE).ok();
    let dir = TempDir::create("measure-hidden-streams");
    let server = served_link.is_none().then(|| {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf("requests"), &TEST_KEY).expect("pack requests");
        fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
        let router = nakd::Router::new()
            .query("/items/1", |_| Ok(nakd::Reply::text("page 1")))
            .query("/items/2", |_| Ok(nakd::Reply::text("page 2")))
            .query("/big", |_| Ok(nakd::Reply::text("big")))
            .action("/save", |request| Ok(nakd::Reply::bytes(request.body().clone())))
            .stream("/feed", CONTENT_UTF8, |_, writer| {
                thread::spawn(move || {
                    for at in 0..HIDDEN_STREAM_MESSAGES {
                        if writer.is_closed() {
                            return;
                        }
                        let _ = writer.try_send_message(format!("tick {at:05}"));
                        thread::sleep(HIDDEN_STREAM_PERIOD);
                    }
                });
                Ok(())
            });
        let limits = nakd::ServerLimits::default();
        LocalServer::start_with_router(&dir.path, &TEST_KEY, limits, router)
    });
    let link = match (&server, &served_link) {
        (Some(server), _) => server.parse_link("/"),
        (None, Some(link)) => RemoteAddress::parse(link).expect("a nak link in NAK_HIDDEN_STREAM_LINK"),
        (None, None) => panic!("a served link or a local server"),
    };
    let (net, loads) = connect_client(Transports::QUIC_ONLY);
    let mut pins = build_memory_pins();
    let viewport = FrameContext {
        viewport_width: 640,
        viewport_height: 480,
        ..FrameContext::default()
    };
    let mut views: Vec<View> = (0..HIDDEN_STREAM_VIEWS)
        .map(|_| View::open_remote(link.clone(), &net, &mut pins))
        .collect();
    let mut loaded = 0;
    while loaded < views.len() {
        let (ticket, kind) = wait_for_event(&loads);
        let Some(view) = views.iter_mut().find(|view| view.holds_load_ticket(ticket)) else {
            continue;
        };
        match kind {
            NetEventKind::Load(outcome) => {
                assert!(view.complete_load(outcome, &mut pins, false));
                loaded += 1;
            }
            NetEventKind::Call(call) => {
                view.complete_call(ticket, call);
            }
            _ => {}
        }
    }
    for view in &mut views {
        view.render(viewport, &mut FrameTimings::default());
        view.set_hidden(true);
    }
    let started = Instant::now();
    let end_at_us = u64::from(HIDDEN_STREAM_SECONDS) * 1_000_000;
    let mut budget = HiddenBudget::new(0);
    let mut renders: Vec<Vec<HiddenRender>> = (0..views.len()).map(|_| Vec::new()).collect();
    loop {
        let now_us = started.elapsed().as_micros() as u64;
        if now_us >= end_at_us {
            break;
        }
        let refilled_at_us = budget.calculate_refilled_at_us();
        for (view, renders) in views.iter_mut().zip(&mut renders) {
            if view
                .calculate_hidden_due_at_us(refilled_at_us)
                .is_none_or(|due_at_us| due_at_us > now_us)
            {
                continue;
            }
            let Some(mut job) = view.dispatch_hidden_render(now_us, 0) else {
                continue;
            };
            job.run();
            let cost_us = job.cost_us();
            renders.push(HiddenRender {
                cost_us,
                charged_us: budget.charge(cost_us, now_us),
                instructions: job.guest_instructions(),
            });
            view.adopt_hidden_render(job, now_us);
        }
        let refilled_at_us = budget.calculate_refilled_at_us();
        let due_at_us = (views.iter())
            .filter_map(|view| view.calculate_hidden_due_at_us(refilled_at_us))
            .min();
        let wait_us = due_at_us
            .unwrap_or(end_at_us)
            .min(end_at_us)
            .saturating_sub(started.elapsed().as_micros() as u64);
        let Ok(first) = loads.recv_timeout(Duration::from_micros(wait_us)) else {
            continue;
        };
        for result in iter::once(first).chain(loads.try_iter()) {
            let NetEventKind::Call(call) = result.kind else {
                continue;
            };
            if let Some(view) = views.iter_mut().find(|view| view.holds_load_ticket(result.ticket)) {
                view.complete_call(result.ticket, call);
            }
        }
    }
    let counts: Vec<usize> = renders.iter().map(Vec::len).collect();
    assert!(
        counts.iter().any(|&count| count > 0),
        "the hidden Views did not render once in {HIDDEN_STREAM_SECONDS} s"
    );
    let mut costs_us: Vec<f64> = renders.iter().flatten().map(|render| render.cost_us).collect();
    costs_us.sort_unstable_by(f64::total_cmp);
    let mut instructions: Vec<u32> = renders.iter().flatten().map(|render| render.instructions).collect();
    instructions.sort_unstable();
    let charged_us: i64 = renders.iter().flatten().map(|render| render.charged_us).sum();
    let app = served_link
        .as_deref()
        .unwrap_or("the requests guest, a message every 20 ms");
    println!("{HIDDEN_STREAM_VIEWS} hidden Views of {app}, a render when it is due over {HIDDEN_STREAM_SECONDS} s");
    println!(
        "  hidden renders of each View {counts:?}, {:.1} a second in all",
        costs_us.len() as f64 / f64::from(HIDDEN_STREAM_SECONDS)
    );
    println!(
        "  microseconds of one hidden render: min {:.1}, median {:.1}, max {:.1}, {charged_us} charged to the key in all",
        costs_us[0],
        costs_us[costs_us.len() / 2],
        costs_us[costs_us.len() - 1]
    );
    println!(
        "  instructions of one hidden render: min {}, median {}, max {}",
        instructions[0],
        instructions[instructions.len() / 2],
        instructions[instructions.len() - 1]
    );
    if server.is_some() {
        assert!(
            counts.iter().all(|&count| count > HIDDEN_STREAM_SECONDS as usize),
            "{counts:?}"
        );
    }
    drop(views);
    drop(server);
}

// Catches a served app whose route loses its query or its fragment, a tab that does not follow the path of the route, and
// a link to another route of the app on screen that starts it again
#[test]
fn showcase_served_by_nakd_opens_the_tab_of_its_route_and_its_link_keeps_the_instance() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).expect("pack showcase");
    let dir = TempDir::create("pipeline-showcase-routes");
    fs::write(dir.path.join("showcase.nak"), &packed.image).expect("write showcase.nak");
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let viewport = FrameContext {
        viewport_width: 1280,
        viewport_height: 800,
        ..FrameContext::default()
    };
    let finish = |view: &mut View, pins: &mut PinStore| {
        let (ticket, kind) = wait_for_event(&loads);
        assert!(view.holds_load_ticket(ticket));
        let NetEventKind::Load(outcome) = kind else {
            panic!("the network thread reports an image");
        };
        view.complete_load(outcome, pins, false)
    };
    let has_text = |view: &View, text: &str| {
        let solver = view.solver();
        (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
    };

    let link = server.format_link("/showcase?x=a%20b#y", None);
    let remote = RemoteAddress::parse(&link).unwrap();
    let mut view = View::open_remote(remote, &net, &mut pins);
    assert!(finish(&mut view, &mut pins));
    view.render(viewport, &mut FrameTimings::default());
    assert!(has_text(&view, "/?x=a%20b#y"));

    let solver = view.solver();
    let link = (0..solver.elements().len())
        .find(|&index| solver.element_text(index) == "Open the Gallery tab")
        .expect("the Links card holds the link");
    let target = solver.find_link(link).expect("a link of the Host").unwrap();
    let guest = view.guest().unwrap();
    let ResolvedTarget::Nak(GuestAddress::Remote(gallery)) =
        resolve_target(Some((guest.address(), guest.slug())), target).unwrap()
    else {
        panic!("the target is a route of the app");
    };
    let serial = view.serial();
    let request = LoadRequest {
        remote: gallery,
        write: HistoryWrite::Push,
        keeps_same_app: true,
        typed_host: None,
    };
    view.start_load(request, &net, &mut pins);
    assert!(!finish(&mut view, &mut pins));
    assert_eq!(view.serial(), serial);
    view.render(viewport, &mut FrameTimings::default());
    assert!(view.format_address().ends_with("/showcase/gallery"));
    let solver = view.solver();
    let chosen_section = (0..solver.elements().len()).find(|&index| {
        let element = &solver.elements()[index];
        let is_section = nak_ui::item_index(element.id, "section").is_some();
        is_section && (element.a11y_flags & A11Y_TOGGLED) != 0
    });
    let chosen_section = chosen_section.expect("the section bar marks one section chosen");
    assert_eq!(solver.element_text(chosen_section), "Gallery");
    drop(server);
}

// Catches a served app whose fragment does not scroll its first frame, a section that lands under the sticky bar or below
// it, and a first frame that needs a second solve to reach it
#[test]
fn showcase_served_by_nakd_at_a_fragment_draws_that_section_under_its_bar_in_its_first_frame() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).expect("pack showcase");
    let dir = TempDir::create("pipeline-showcase-fragment");
    fs::write(dir.path.join("showcase.nak"), &packed.image).expect("write showcase.nak");
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let link = server.format_link("/showcase#gallery", None);
    let mut view = View::open_remote(RemoteAddress::parse(&link).unwrap(), &net, &mut pins);
    let (ticket, kind) = wait_for_event(&loads);
    assert!(view.holds_load_ticket(ticket));
    let NetEventKind::Load(outcome) = kind else {
        panic!("the network thread reports an image");
    };
    assert!(view.complete_load(outcome, &mut pins, false));
    let viewport = FrameContext {
        viewport_width: 1280,
        viewport_height: 800,
        ..FrameContext::default()
    };
    view.render(viewport, &mut FrameTimings::default());
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let view_rect = ClipRect::from_viewport(0, 0, 1280, 800);
    view.solve(view_rect, -1, -1, &mut HostFonts::new(), &mut primitives);
    let solver = view.solver();
    let find_rect = |id: u64| {
        let index = (solver.elements().iter()).position(|element| element.id == id);
        solver.node_rect(index.expect("the frame holds the element"))
    };
    let bar = solver.node_rect(find_sticky_bar(solver.elements()));
    assert!(view.read_root_scroll() > 0);
    assert_eq!(find_rect(SHOWCASE_GALLERY).y, bar.y + bar.h);
    drop(server);
}

// Catches a server without a root app whose root fails the load, a catalog that leaves out an app of its folder, and a row
// whose address does not load its app
#[test]
fn a_folder_without_index_served_by_nakd_lists_its_apps_and_a_row_loads_its_app() {
    build_guests();
    let dir = TempDir::create("pipeline-catalog");
    for name in ["hello", "showcase"] {
        let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).expect("pack the guest");
        fs::write(dir.path.join(format!("{name}.nak")), &packed.image).expect("write the app");
    }
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(server.parse_link("/"), &net, &mut pins);
    wait_for_load(&mut view, &loads, &mut pins);
    assert!(view.catalog().is_some(), "the root gives the catalog");
    view.build_page(&SettingsState::default());
    let solver = view.solver();
    let targets: Vec<String> = (0..solver.elements().len())
        .filter_map(|index| solver.find_link(index)?.ok().map(str::to_owned))
        .collect();
    assert_eq!(targets.len(), 2, "{targets:?}");
    let paths = targets
        .iter()
        .map(|target| target.split('?').next().unwrap_or_default());
    let paths: Vec<_> = paths.map(|path| path.rsplit('/').next().unwrap_or_default()).collect();
    assert_eq!(paths, ["hello", "showcase"], "{targets:?}");
    let Ok(ResolvedTarget::Nak(GuestAddress::Remote(remote))) = resolve_target(None, &targets[0]) else {
        panic!("a row names a whole nak address");
    };
    let request = LoadRequest {
        remote,
        write: HistoryWrite::Push,
        keeps_same_app: true,
        typed_host: None,
    };
    view.start_load(request, &net, &mut pins);
    wait_for_load(&mut view, &loads, &mut pins);
    assert_eq!(view.guest().map(|guest| guest.slug()), Some("hello"));
    drop(server);
}

// Catches a folder that answers a request of its guest otherwise than `nakd` serving the same folder, a path through `..`,
// a key, an image or a dot name that reaches its file, a stream of a file that loses or repeats a chunk, and a picture by
// path that does not get the size of its file
#[test]
fn a_folder_opened_from_the_disk_answers_its_guest_as_nakd_serving_that_folder() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("folder_requests"), &TEST_KEY).expect("pack folder_requests");
    let dir = TempDir::create("pipeline-folder-origin");
    write_folder_site(&dir.path, &packed.image);
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut served = View::open_remote(server.parse_link("/"), &net, &mut pins);
    wait_for_load(&mut served, &loads, &mut pins);
    let fed = format!("fed {FOLDER_FEED_BYTES}");
    drive_folder_guest(&mut served, &loads, |view| has_element_text(view, &fed));
    drop(server);
    let mut opened = View::open_local(&dir.path, ROOT_ROUTE, &net).expect("the folder opens");
    drive_folder_guest(&mut opened, &loads, |view| has_element_text(view, &fed));
    let not_found = |op, path: &str| {
        (
            op,
            path.to_owned(),
            CQE_OUTCOME_TRANSPORT_ERROR,
            TRANSPORT_ERR_NOT_FOUND,
            0,
        )
    };
    let mut expected = vec![
        (
            OP_QUERY,
            "/hello.txt".to_owned(),
            CQE_OUTCOME_OK,
            0,
            FOLDER_HELLO.len() as u64,
        ),
        (
            OP_QUERY,
            "/notes/day.txt".to_owned(),
            CQE_OUTCOME_OK,
            0,
            FOLDER_DAY.len() as u64,
        ),
        not_found(OP_QUERY, "/missing.txt"),
        (
            OP_QUERY,
            "/notes/../hello.txt".to_owned(),
            CQE_OUTCOME_TRANSPORT_ERROR,
            TRANSPORT_ERR_INVALID_ARG,
            0,
        ),
        not_found(OP_QUERY, "/secret.key"),
        not_found(OP_QUERY, "/index.nak"),
        not_found(OP_QUERY, "/.env"),
        not_found(OP_ACTION, "/save"),
        (
            OP_STREAM_OPEN,
            "/feed.bin".to_owned(),
            CQE_OUTCOME_OK,
            0,
            FOLDER_FEED_BYTES as u64,
        ),
    ];
    expected.sort();
    assert_eq!(collect_request_rows(&served, |_| true), expected);
    assert_eq!(collect_request_rows(&opened, |_| true), expected);
    let header = parse_header(PNG).unwrap().to_size_word();
    for view in [&mut served, &mut opened] {
        solve_folder_view(view);
        assert_eq!(view.collect_picture_sizes(), [header]);
    }
}

// Catches a `.nak` opened as a file that reads the files beside it, and a refused request that leaves its guest waiting
// or sends a request after it
#[test]
fn a_bare_nak_beside_the_files_of_its_folder_gets_the_no_network_origin_error_for_every_request() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("folder_requests"), &TEST_KEY).expect("pack folder_requests");
    let dir = TempDir::create("pipeline-bare-nak");
    write_folder_site(&dir.path, &packed.image);
    let (results, loads) = mpsc::channel();
    let net = NetClient::new(results, WakeProxy::default());
    let mut view = View::open_local(&dir.path.join("index.nak"), ROOT_ROUTE, &net).expect("the file opens");
    let viewport = build_folder_viewport();
    for _ in 0..3 {
        view.render(viewport, &mut FrameTimings::default());
        solve_folder_view(&mut view);
        view.start_picture_fetches(Instant::now(), true);
    }
    let refused = |op, path: &str| {
        (
            op,
            path.to_owned(),
            CQE_OUTCOME_TRANSPORT_ERROR,
            TRANSPORT_ERR_NO_NETWORK_ORIGIN,
            0,
        )
    };
    let mut expected = vec![
        refused(OP_QUERY, "/hello.txt"),
        refused(OP_QUERY, "/notes/day.txt"),
        refused(OP_QUERY, "/missing.txt"),
        (
            OP_QUERY,
            "/notes/../hello.txt".to_owned(),
            CQE_OUTCOME_TRANSPORT_ERROR,
            TRANSPORT_ERR_INVALID_ARG,
            0,
        ),
        refused(OP_QUERY, "/secret.key"),
        refused(OP_QUERY, "/index.nak"),
        refused(OP_QUERY, "/.env"),
        refused(OP_ACTION, "/save"),
        refused(OP_STREAM_OPEN, "/feed.bin"),
        refused(PICTURE_ROW_OP, "/mark.png"),
    ];
    expected.sort();
    assert_eq!(collect_request_rows(&view, |_| true), expected);
    assert!(has_element_text(&view, "loading") && has_element_text(&view, "fed 0"));
    assert_eq!(view.collect_picture_sizes(), [0]);
    assert!(!view.waits_for_network());
    assert!(
        loads.try_recv().is_err(),
        "a View without an origin does not send a request"
    );
}

// Catches a folder without `index.nak` that does not list its apps or lists a file that does not verify without a line
// in the Console, a row that does not open its app, and an app of a slug that reads the files of the root of the folder where the folder of its slug holds them
#[test]
fn a_folder_without_index_lists_its_apps_and_a_row_opens_its_app_over_the_folder_of_its_slug() {
    build_guests();
    let dir = TempDir::create("pipeline-folder-catalog");
    for (name, stem) in [("hello", "hello"), ("folder_requests", "requests")] {
        let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).expect("pack the guest");
        fs::write(dir.path.join(format!("{stem}.nak")), &packed.image).expect("write the app");
    }
    fs::write(dir.path.join("broken.nak"), b"not a nak").unwrap();
    fs::write(dir.path.join("hello.txt"), FOLDER_HELLO).unwrap();
    fs::create_dir_all(dir.path.join("requests")).unwrap();
    fs::write(dir.path.join("requests").join("hello.txt"), FOLDER_APP_HELLO).unwrap();
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let typed = ViewAddress::Guest(GuestAddress::file(dir.path.clone())).into();
    let mut view = View::open_address(&typed, &net, &mut pins).expect("the folder opens");
    let catalog = view.catalog().expect("a folder without index.nak lists its apps");
    assert_eq!(catalog.to_address(), GuestAddress::folder(dir.path.clone()));
    view.build_page(&SettingsState::default());
    let solver = view.solver();
    let targets: Vec<String> = (0..solver.elements().len())
        .filter_map(|index| solver.find_link(index)?.ok().map(str::to_owned))
        .collect();
    assert_eq!(targets, ["nak:/hello", "nak:/requests"]);
    let lines = view.console().lines();
    assert!(
        lines.iter().any(|line| line.text.starts_with("Skipped broken.nak (")),
        "{lines:?}"
    );
    let base = view.find_link_base();
    let base = base.as_ref().map(|(address, slug)| (&**address, *slug));
    let Ok(ResolvedTarget::Nak(address)) = resolve_target(base, &targets[1]) else {
        panic!("a row names an app of the folder");
    };
    let mut opened = View::open_address(&ViewAddress::Guest(address).into(), &net, &mut pins).expect("the app opens");
    assert_eq!(opened.guest().map(|guest| guest.slug()), Some("requests"));
    drive_folder_guest(&mut opened, &loads, |view| has_element_text(view, FOLDER_APP_HELLO));
    assert!(!has_element_text(&opened, FOLDER_HELLO));
}

// Catches a folder whose app file that does not verify opens its error page, where `nakd` serving the folder skips that
// file and serves the path from the root app, and a skip that does not write a line in the Console
#[test]
fn a_path_of_an_app_file_that_does_not_verify_opens_the_root_app_as_nakd_serves_it() {
    build_guests();
    let dir = TempDir::create("pipeline-folder-skipped");
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack hello");
    fs::write(dir.path.join("index.nak"), &packed.image).unwrap();
    fs::write(dir.path.join("blog.nak"), b"not a nak").unwrap();
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut served = View::open_remote(server.parse_link("/blog"), &net, &mut pins);
    wait_for_load(&mut served, &loads, &mut pins);
    drop(server);
    let opened = View::open_folder_or_failure(&dir.path, "/blog", &net);
    for view in [&served, &opened] {
        assert_eq!(
            view.guest().map(|guest| (guest.slug(), guest.read_header())),
            Some(("", packed.header().unwrap()))
        );
    }
    let lines = opened.console().lines();
    assert!(
        lines.iter().any(|line| line.text.starts_with("Skipped blog.nak (")),
        "{lines:?}"
    );
}

// Catches a list of the apps of a folder that keeps a file `nakd` serving the folder skips, writes other lines than
// `nakd` writes or in another order than the stems of the files, and leaves a root app of a newer nak out of its count
#[test]
fn a_folder_list_skips_the_files_nakd_skips_with_its_lines_and_counts_a_newer_root_app() {
    build_guests();
    let dir = TempDir::create("pipeline-folder-skips");
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack hello");
    let mut newer = packed.image.clone();
    let abi_at = offset_of!(NakHeader, abi_version);
    newer[abi_at..abi_at + 2].copy_from_slice(&(ABI_VERSION + 1).to_le_bytes());
    fs::write(dir.path.join("index.nak"), &newer).unwrap();
    for name in ["hello.nak", "Bad_Name.nak", ".nak"] {
        fs::write(dir.path.join(name), &packed.image).unwrap();
    }
    let zeta = nak_pack::pack(&read_guest_elf("folder_requests"), &TEST_KEY).expect("pack folder_requests");
    fs::write(dir.path.join("zeta.nak"), &zeta.image).unwrap();
    let mut opened = View::open_local(&dir.path, ROOT_ROUTE, &build_recording_client().0).expect("the folder opens");
    let skipped: Vec<&str> = (opened.console().lines().iter())
        .filter_map(|line| line.text.strip_prefix("Skipped "))
        .map(|text| text.split(' ').next().unwrap_or_default())
        .collect();
    assert_eq!(skipped, ["index.nak", ".nak", "Bad_Name.nak"]);
    let invalid_slug = (opened.console().lines().iter()).any(|line| {
        line.text == "Skipped Bad_Name.nak (invalid slug, expected 1..=64 ASCII lowercase letters, digits, '-', or '_')"
    });
    assert!(invalid_slug);
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut served = View::open_remote(server.parse_link("/"), &net, &mut pins);
    wait_for_load(&mut served, &loads, &mut pins);
    drop(server);
    let mut lists = Vec::new();
    for view in [&mut served, &mut opened] {
        view.build_page(&SettingsState::default());
        let solver = view.solver();
        let targets: Vec<String> = (0..solver.elements().len())
            .filter_map(|index| solver.find_link(index)?.ok())
            .filter_map(|target| target.split('?').next()?.rsplit('/').next().map(str::to_owned))
            .collect();
        lists.push(targets);
    }
    assert_eq!(lists, [["hello", "zeta"], ["hello", "zeta"]]);
    assert!(has_element_text(&opened, "1 more app requires a newer version of nak"));
}

// Covers both a valid newer-ABI app served by `nakd` and newer-ABI apps that break this build's heap or title rules.
#[test]
fn nakd_serves_an_app_of_a_newer_abi_and_the_client_asks_for_a_newer_nak() {
    let dir = TempDir::create("pipeline-newer-abi");
    let build_newer = |app_id, title, heap_size| {
        let mut image = build_listed_image(&TEST_KEY, app_id, title, "");
        let abi_at = offset_of!(NakHeader, abi_version);
        image[abi_at..abi_at + 2].copy_from_slice(&(ABI_VERSION + 1).to_le_bytes());
        set_heap_size(&mut image, heap_size);
        image
    };
    let apps = [
        ("chat", build_listed_image(&TEST_KEY, 1, "Chat", "")),
        ("large", build_newer(2, "Newer", MAX_HEAP_BYTES + 1)),
        ("next", build_newer(3, "Newer", 0)),
        ("titled", build_newer(4, "Newer\ntitle", 0)),
    ];
    for (slug, image) in &apps {
        fs::write(dir.path.join(format!("{slug}.nak")), image).unwrap();
    }
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let (net, loads) = connect_client(Transports::TCP_ONLY);
    let mut pins = build_memory_pins();
    let mut open = |route| {
        let mut view = View::open_remote(server.parse_link(route), &net, &mut pins);
        wait_for_load(&mut view, &loads, &mut pins);
        view
    };
    let mut served = open("/");
    let refused = open("/next").build_banner().map(|banner| banner.text);
    let asks_for_newer_nak = refused
        .as_ref()
        .is_some_and(|text| text.contains("requires a newer version of nak"));
    assert!(asks_for_newer_nak, "{refused:?}");
    let mut opened = View::open_local(&dir.path, ROOT_ROUTE, &net).expect("the folder opens");
    let rows = [
        (&mut served, "1 more app requires a newer version of nak"),
        (&mut opened, "3 more apps require a newer version of nak"),
    ];
    for (view, hidden) in rows {
        view.build_page(&SettingsState::default());
        assert!(
            has_element_text(view, "Chat") && has_element_text(view, hidden),
            "{hidden}"
        );
        assert!(!has_element_text(view, "Newer"));
    }
}

// Catches a file named `.nak` that a folder opens as its root app ahead of `index.nak` or lists as an app, where `nakd`
// serving the folder skips it
#[test]
fn a_file_named_dot_nak_is_skipped_as_nakd_skips_it_with_or_without_index() {
    build_guests();
    let hello = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack hello");
    let requests = nak_pack::pack(&read_guest_elf("folder_requests"), &TEST_KEY).expect("pack folder_requests");
    let (net, _) = build_recording_client();
    let with_index = TempDir::create("pipeline-dot-nak-index");
    fs::write(with_index.path.join(".nak"), &requests.image).unwrap();
    fs::write(with_index.path.join("index.nak"), &hello.image).unwrap();
    let opened = View::open_local(&with_index.path, ROOT_ROUTE, &net).expect("the folder opens");
    let guest = opened.guest().expect("the folder opens its index.nak");
    assert_eq!((guest.slug(), guest.read_header()), ("", hello.header().unwrap()));
    let without_index = TempDir::create("pipeline-dot-nak-list");
    fs::write(without_index.path.join(".nak"), &requests.image).unwrap();
    fs::write(without_index.path.join("hello.nak"), &hello.image).unwrap();
    let mut listed = View::open_local(&without_index.path, ROOT_ROUTE, &net).expect("the folder opens");
    assert!(listed.catalog().is_some(), "a folder without index.nak lists its apps");
    listed.build_page(&SettingsState::default());
    let solver = listed.solver();
    let targets: Vec<&str> = (0..solver.elements().len())
        .filter_map(|index| solver.find_link(index)?.ok())
        .collect();
    assert_eq!(targets, ["nak:/hello"]);
}

// Catches a crash banner that does not name the faulting function or its build, a table of another build or with a
// renamed function over unchanged code that reaches the banner, a table read beside an image without the hash of a
// table, and a result of the View a Reload replaced that the new View takes.
#[test]
fn a_crashed_guest_names_its_function_from_the_symbol_table_of_its_own_build() {
    build_guests();
    let hang = nak_pack::pack(&read_guest_elf("hang"), &TEST_KEY).expect("pack the hang ELF");
    let hello = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack the hello ELF");
    let table = hang.symbol_table.clone().expect("hang has functions");
    let build_hang = |app_id: u8, has_sym_hash: bool| {
        let mut image = hang.image.clone();
        if !has_sym_hash {
            image.truncate(image.len() - TLV_HEADER_BYTES - SYM_HASH_BYTES);
        }
        image[offset_of!(NakHeader, app_id)] = app_id;
        resign(&mut image);
        image
    };
    let named = build_hang(1, true);
    let images = [
        ("named", named.clone(), table.clone()),
        (
            "renamed",
            build_hang(2, true),
            table.replacen("nak_render", "nak_paint", 1),
        ),
        (
            "foreign",
            build_hang(3, true),
            hello.symbol_table.expect("hello has functions"),
        ),
        ("bare", build_hang(4, false), table.clone()),
    ];
    let dir = env::temp_dir().join(format!("nak-pipeline-symbols-{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the served directory");
    for (stem, image, table) in &images {
        fs::write(dir.join(format!("{stem}.nak")), image).expect("write the image");
        fs::write(dir.join(format!("{stem}.sym")), table).expect("write the symbol table");
    }
    let header: NakHeader = bytemuck::pod_read_unaligned(&named[..HEADER_BYTES]);
    let in_build = format!("in build {}", nak_pack::format_build_id(&header));
    let server = LocalServer::start(&dir, &TEST_KEY);

    let (net, loads) = connect_client(Transports::BOTH);
    let crash = |view: &mut View| {
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.request_fault_symbol(&net, &mut build_memory_pins());
    };
    let deliver = |view: &mut View| {
        let result = loads.recv_timeout(LOAD_WAIT).expect("the fetch thread reports");
        let is_held = view.holds_load_ticket(result.ticket);
        if is_held {
            match result.kind {
                NetEventKind::Load(outcome) => {
                    view.complete_load(outcome, &mut build_memory_pins(), false);
                }
                NetEventKind::Symbols(table) => view.finish_symbol_table(table),
                NetEventKind::Call(call) => {
                    view.complete_call(result.ticket, call);
                }
                NetEventKind::PicturePrefix(prefix) => {
                    view.complete_picture_prefix(result.ticket, &prefix);
                }
                NetEventKind::FilesChanged { .. } => {}
            }
        }
        is_held
    };
    let open = |stem: &str| {
        let remote = RemoteAddress::parse(&server.format_link(&format!("/{stem}"), None)).expect("a test link");
        let mut view = View::open_remote(remote, &net, &mut build_memory_pins());
        assert!(deliver(&mut view));
        crash(&mut view);
        view
    };
    let read_banner = |view: &View| view.build_banner().expect("the guest stopped").text;
    let names_render = |view: &View| read_banner(view).contains("(nak_render+0x");

    let mut local =
        View::open_file(&dir.join("named.nak"), ROOT_ROUTE, &build_idle_client()).expect("open the local guest");
    crash(&mut local);
    assert!(names_render(&local), "{}", read_banner(&local));
    assert!(read_banner(&local).contains(&in_build), "{}", read_banner(&local));

    let mut served = open("named");
    assert!(!names_render(&served), "{}", read_banner(&served));
    assert!(read_banner(&served).contains(&in_build), "{}", read_banner(&served));
    assert!(deliver(&mut served));
    assert!(names_render(&served), "{}", read_banner(&served));

    let mut bare_views = Vec::new();
    for stem in ["renamed", "foreign", "bare"] {
        let mut local = View::open_file(&dir.join(format!("{stem}.nak")), ROOT_ROUTE, &build_idle_client())
            .expect("open the guest");
        crash(&mut local);
        bare_views.push((format!("local {stem}"), local));
        let mut view = open(stem);
        assert_eq!(view.is_fetching_symbols(), stem != "bare", "served {stem}");
        if stem != "bare" {
            assert!(deliver(&mut view));
        }
        bare_views.push((format!("served {stem}"), view));
    }
    for (label, view) in &bare_views {
        let banner = read_banner(view);
        assert!(
            banner.contains("pc 0x") && !banner.contains("+0x") && banner.contains(" in build "),
            "{label}: {banner}"
        );
    }

    let mut reloaded = open("named");
    assert!(!reloaded.reload(&net, &mut build_memory_pins()));
    // The table the crashed View asked for keeps coming while the Reload loads, so the image may come second
    while reloaded.has_pending_load() {
        deliver(&mut reloaded);
    }
    let deliver_held = |view: &mut View| {
        while !deliver(view) {}
    };
    crash(&mut reloaded);
    deliver_held(&mut reloaded);
    assert!(names_render(&reloaded), "{}", read_banner(&reloaded));
    drop(server);
    fs::remove_dir_all(&dir).expect("remove the served directory");
}

// Catches a panic banner that names the panic handler where the function that panicked belongs, a chain that lists a
// call the faulting function made and that returned, a fault in a function of the app that loses its own name, a
// banner without a .sym that drops the callers of the fault, a Console without the callers, and an engine that leaves
// other registers or another stack at the fault than the other one.
#[test]
fn a_crash_names_the_caller_of_the_panic_and_lists_the_callers_on_both_engines_with_and_without_its_sym() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("crash"), &TEST_KEY).expect("pack the crash ELF");
    let table = packed.symbol_table.expect("crash has functions");
    let functions: Vec<(u32, u32, &str)> = (table.lines())
        .filter_map(|line| {
            let (address, rest) = line.split_once(' ')?;
            let (size, name) = rest.split_once(' ')?;
            Some((u32::from_str_radix(address, 16).ok()?, size.parse().ok()?, name))
        })
        .collect();
    let find_holder = |pc: u32| {
        (functions.iter())
            .filter(|&&(address, size, _)| pc.wrapping_sub(address) < size)
            .min_by_key(|&&(_, size, _)| size)
            .map(|&(_, _, name)| name)
    };
    let dir = env::temp_dir().join(format!("nak-pipeline-fault-callers-{}", process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).expect("create the guest directory");
    fs::write(dir.join("named.nak"), &packed.image).expect("write the image");
    fs::write(dir.join("named.sym"), &table).expect("write the symbol table");
    fs::write(dir.join("bare.nak"), &packed.image).expect("write the image without its table");

    let (net, _sent) = build_recording_client();
    let read_hex = |text: &str| u32::from_str_radix(&text[2..10], 16).expect("8 hex digits after 0x");
    let crash = |file: &str, route: &str, uses_interpreter: bool| {
        let mut view = View::open_file(&dir.join(file), route, &build_idle_client()).expect("open the crash guest");
        if uses_interpreter {
            view.switch_engine();
        }
        let uses_jit = view.guest().expect("a guest View").uses_jit();
        assert_eq!(uses_jit, cfg!(target_arch = "x86_64") && !uses_interpreter);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.request_fault_symbol(&net, &mut build_memory_pins());
        let banner = view.build_banner().expect("the guest stopped").text;
        let pc = read_hex(banner.split_once(" at pc ").expect(&banner).1);
        let lines = view.console().lines().iter().map(|line| line.text.clone());
        let callers = lines
            .filter_map(|line| Some((read_hex(line.strip_prefix("Called from ")?), line)))
            .collect::<Vec<_>>();
        let fault_function = find_holder(pc).expect("the fault lies in a function");
        for (caller, line) in &callers {
            assert_ne!(find_holder(*caller), Some(fault_function), "{route}: {line}");
        }
        (banner, pc, callers)
    };
    let panicking = "crash::unwrap_missing_value";
    let writing = "crash::write_through_null_pointer";
    let mut banners = [Vec::new(), Vec::new()];
    for (uses_interpreter, banners) in [false, true].into_iter().zip(&mut banners) {
        let (banner, pc, callers) = crash("named.nak", "/panic", uses_interpreter);
        let caller = banner.split_once(", called from ").expect(&banner).1;
        assert_ne!(find_holder(pc), Some(panicking), "{banner}");
        assert_eq!(find_holder(read_hex(caller)), Some(panicking), "{banner}");
        assert!(caller.contains(&format!(" ({panicking}+0x")), "{banner}");
        let names_panicking = |(_, line): &(u32, String)| line.contains(&format!(" ({panicking}+0x"));
        assert!(callers.iter().any(names_panicking), "{callers:?}");
        banners.push(banner);

        let (banner, pc, callers) = crash("named.nak", "/null-write", uses_interpreter);
        assert_eq!(find_holder(pc), Some(writing), "{banner}");
        assert!(
            banner.contains(&format!(" ({writing}+0x")) && !banner.contains("called from"),
            "{banner}"
        );
        let (caller, line) = callers.first().expect("the null write has a caller");
        let caller_function = find_holder(*caller).expect("the caller lies in a function");
        assert!(line.contains(&format!(" ({caller_function}+0x")), "{line}");
        banners.push(banner);

        for (route, fault_function) in [("/panic", panicking), ("/null-write", writing)] {
            let (banner, _, callers) = crash("bare.nak", route, uses_interpreter);
            let chain = banner
                .split_once(" at pc ")
                .and_then(|(_, at)| at.split_once(" in build "));
            let pcs = chain.expect(&banner).0.split(" < ").map(read_hex).collect::<Vec<_>>();
            let holders = pcs[1..].iter().map(|&pc| find_holder(pc)).collect::<Vec<_>>();
            assert!(holders.iter().all(Option::is_some), "{route}: {banner}");
            if route == "/panic" {
                assert!(holders.contains(&Some(fault_function)), "{route}: {banner}");
            } else {
                assert!(
                    !holders.is_empty() && !holders.contains(&Some(fault_function)),
                    "{route}: {banner}"
                );
            }
            assert_eq!(callers.len(), pcs.len() - 1, "{route}: {callers:?}");
            assert!(
                callers.iter().all(|(_, line)| !line.contains('(')),
                "{route}: {callers:?}"
            );
            banners.push(banner);
        }
    }
    assert_eq!(banners[0], banners[1]);
    fs::remove_dir_all(&dir).expect("remove the guest directory");
}

// Catches an overflow that leaves half an element or text behind, a heap counter that starts again between frames, a
// paint with no room in the ext table that drops the elements after it or raises the overflow flag, a table that
// loses or moves its longest records when it grows, and paints written on a baked bound that lose the bound.
#[test]
fn stress_guest_overflows_cleanly_keeps_its_heap_counter_and_its_elements_when_paints_lack_room() {
    build_guests();
    let elf = read_guest_elf("stress");
    let packed = nak_pack::pack(&elf, &TEST_KEY).expect("pack the stress ELF");
    let verified = verify_nak(&packed.image).expect("the packed image verifies");
    let header: NakHeader = bytemuck::pod_read_unaligned(&packed.image[..HEADER_BYTES]);
    let manifest: NakManifestSection = bytemuck::pod_read_unaligned(read_section_bytes(&elf, ".nak_manifest"));
    assert_eq!(header.frame_arena_size, round_to_page(manifest.frame_arena_size));
    assert_ne!(header.frame_arena_size, DEFAULT_FRAME_ARENA_BYTES);
    let layout = SectionLayout::from_header(&header).unwrap();
    let mut instance = NakInstance::new(&verified).expect("create the sandbox");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: 800,
        viewport_height: 600,
        ..FrameContext::default()
    };

    let frame = render_frame(&mut instance, &mut solver, viewport);
    assert_ne!(frame.output_flags & FRAME_OUTPUT_ARENA_OVERFLOW, 0);
    assert_eq!(
        frame.element_count,
        (frame.frame_arena_size - FRAME_ELEMENTS_OFFSET - frame.frame_bytes_used) / size_of::<UiElement>() as u32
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
    let free_bytes = frame.frame_arena_size - FRAME_ELEMENTS_OFFSET - element_bytes - frame.frame_bytes_used;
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
    assert_eq!(
        frame.element_count as usize,
        1 + STRESS_PAINT_FILLER_NODES + STRESS_PAINTS
    );
    let bound_words = count_first_mask_words(EXT_SIZING);
    let record_words = count_first_mask_words(EXT_HOVER_PAINT | EXT_ACTIVE_PAINT | EXT_SIZING);
    let painted = (STRESS_LARGEST_EXT_WORDS - bound_words) / record_words;
    assert_eq!(frame.ext_count as usize, bound_words + painted * record_words);
    let view = instance.view();
    let table = view
        .slice(frame.ext_offset, frame.ext_count * 4, frame.frame_bytes_used)
        .expect("the ext table is readable");
    let words: Vec<u32> = table
        .as_chunks::<4>()
        .0
        .iter()
        .map(|word| u32::from_le_bytes(*word))
        .collect();
    let colors: Vec<[u32; 3]> = solver.elements()[1 + STRESS_PAINT_FILLER_NODES..]
        .iter()
        .map(|element| match element.ext_index as usize {
            0 => [0; 3],
            ext_index => {
                let record = &words[ext_index - 1..][..record_words];
                [record[1], record[8], record[9]]
            }
        })
        .collect();
    let expected: Vec<[u32; 3]> = (1..=STRESS_PAINTS as u32)
        .map(|color| {
            if color as usize <= painted {
                [color, color, STRESS_PAINT_MIN_W]
            } else {
                [0; 3]
            }
        })
        .collect();
    assert_eq!(colors, expected);
}

// Catches card values with their digits in the wrong order, a wrong text length, a number that overwrites the one
// before it, a dashboard frame that crosses the hot mark, a sink that writes the record of every button again where
// 10,000 buttons share one, an ext table that starts unaligned after the odd digits of the first value, a count
// field or clicks label with the wrong text, a bar that scrolls away with the cards, and a card whose height leaves
// out a line of its title or note.
#[test]
fn dashboard_renders_ten_thousand_cards_under_the_hot_mark_with_every_value_in_decimal() {
    let mut instance = create_guest_instance("dashboard");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: DASHBOARD_VIEW_W,
        viewport_height: DASHBOARD_VIEW_H,
        ..FrameContext::default()
    };

    let instructions = instance
        .run_render(viewport, &[])
        .expect("the dashboard renders inside its fuel");
    assert!(
        instructions < HOT_FRAME_INSTRUCTIONS,
        "the dashboard ran {instructions} instructions"
    );
    solver
        .capture_and_validate_pass0(
            &instance.view(),
            [viewport.viewport_width, viewport.viewport_height],
            &mut EncodedImages::default(),
        )
        .expect("the frame passes Pass 0");
    let count_index = solver
        .elements()
        .iter()
        .position(|element| element.layout_flags & LEAF_KIND_MASK == TEXT_INPUT_LEAF)
        .expect("the dashboard bar has a count field");
    let count_element = solver.elements()[count_index];
    let count_text_offset = count_element.text_offset + TEXT_INPUT_HEADER_BYTES as u32;
    let count_bytes = instance
        .view()
        .slice(count_text_offset, count_element.text_len, 0)
        .expect("the count field slice is readable");
    assert_eq!(count_bytes, b"10000");
    assert_eq!(read_element_text(&instance, &solver, count_index + 1), "cards");
    let bar = find_sticky_bar(solver.elements());
    let bar_row = bar + 2;
    let clicks_index = solver
        .elements()
        .iter()
        .rposition(|element| element.parent_index as usize == bar_row)
        .expect("the bar row has children");
    assert_eq!(read_element_text(&instance, &solver, clicks_index), "clicks: 0");
    let elements = solver.elements();
    let records: BTreeSet<u32> = elements
        .iter()
        .map(|element| element.ext_index)
        .filter(|&ext_index| ext_index != 0)
        .collect();
    let ext_count = instance.view().read_frame_context().ext_count;
    assert!(
        records.len() <= 4 && ext_count <= 32,
        "{} records in {ext_count} words",
        records.len()
    );
    let grid = elements
        .iter()
        .position(|element| {
            element.parent_index == elements[bar].parent_index
                && matches!(
                    element.layout_flags & CONTAINER_MODE_MASK,
                    CONTAINER_WRAP_GREEDY | CONTAINER_WRAP_MASONRY
                )
        })
        .expect("the dashboard lays its cards out in a wrapping grid");
    let mut is_in_grid = vec![false; elements.len()];
    for index in grid + 1..elements.len() {
        let parent = elements[index].parent_index as usize;
        is_in_grid[index] = parent == grid || is_in_grid[parent];
    }
    assert_eq!(
        is_in_grid.iter().filter(|&&inside| inside).count(),
        DASHBOARD_CARD_ELEMENTS * DASHBOARD_CARDS + DASHBOARD_CARDS_WITH_NOTE
    );
    let panels: Vec<usize> = (grid + 1..elements.len())
        .filter(|&index| elements[index].parent_index as usize == grid)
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
    let view_rect = ClipRect::from_viewport(0, 0, i32::from(DASHBOARD_VIEW_W), i32::from(DASHBOARD_VIEW_H));
    solve_view(&mut solver, view_rect, 0);
    assert_eq!(
        solver.elements()[bar].layout_flags & PLACEMENT_MASK,
        PLACEMENT_STICKY_Y << PLACEMENT_SHIFT
    );
    let bar_rect = solver.node_rect(bar);
    assert_eq!([bar_rect.x, bar_rect.y, bar_rect.w, bar_rect.h], [16, 0, 1248, 66]);
    assert_eq!(solver.node_rect(bar_row).h, 38);
    let card0_rect = solver.node_rect(panels[0]);
    assert_eq!([card0_rect.x, card0_rect.y, card0_rect.w], [16, 66, 220]);
    let card_heights: Vec<i32> = panels[..8].iter().map(|&panel| solver.node_rect(panel).h).collect();
    assert_eq!(card_heights, [162, 255, 221, 172, 248, 172, 299, 248]);

    solve_view(&mut solver, view_rect, DASHBOARD_SCROLL_Y);
    let scrolled_bar = solver.node_rect(bar);
    assert_eq!([scrolled_bar.y, scrolled_bar.h], [0, 66]);
    assert_eq!(solver.node_rect(panels[0]).y, 66 - DASHBOARD_SCROLL_Y);

    let narrow_rect = ClipRect::from_viewport(0, 0, i32::from(DASHBOARD_NARROW_VIEW_W), i32::from(DASHBOARD_VIEW_H));
    solve_view(&mut solver, narrow_rect, 0);
    let narrow_bar = solver.node_rect(bar);
    assert!(solver.node_rect(bar_row).h > 38, "the bar wraps to a second line");
    assert_eq!(solver.node_rect(panels[0]).y, narrow_bar.y + narrow_bar.h);
}

// Catches a dashboard at its card limit that overflows the Frame Arena and drops the last cards with no message, as 25,000
// cards did once each element took 64 bytes.
#[test]
fn dashboard_at_its_card_limit_writes_every_card_inside_the_frame_arena() {
    let mut instance = create_guest_instance("dashboard");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: DASHBOARD_VIEW_W,
        viewport_height: DASHBOARD_VIEW_H,
        ..FrameContext::default()
    };
    instance.run_render(viewport, &[]).unwrap();
    solver
        .capture_and_validate_pass0(
            &instance.view(),
            [viewport.viewport_width, viewport.viewport_height],
            &mut EncodedImages::default(),
        )
        .unwrap();
    let count_field = nak_ui::id("count");
    let typed = DASHBOARD_MAX_CARDS.to_string();
    let field = solver.find_text_input(count_field).unwrap();
    let splice = TextSpliceInput {
        splice: TextSplice {
            field_id: count_field,
            base_len: field.guest_len,
            start: 0,
            removed: field.guest_len,
            inserted_len: typed.len() as u32,
        },
        inserted: &typed,
    };
    let mut edited = FrameContext {
        input_flags: FRAME_INPUT_TEXT_EDITED,
        focused_id: count_field,
        ..viewport
    };
    let mut input = Vec::new();
    write_input_region(
        Some(&splice),
        &[],
        "/",
        None,
        &mut Vec::new(),
        &mut InputQueue::default(),
        instance.calculate_input_budget(),
        instance.calculate_arena_end(),
        &mut edited,
        &mut input,
    );
    instance.run_render(edited, &input).unwrap();
    instance.run_render(viewport, &[]).unwrap();
    solver
        .capture_and_validate_pass0(
            &instance.view(),
            [viewport.viewport_width, viewport.viewport_height],
            &mut EncodedImages::default(),
        )
        .unwrap();

    let frame = instance.view().read_frame_context();
    assert_eq!(frame.output_flags & FRAME_OUTPUT_ARENA_OVERFLOW, 0);
    let cards = solver.elements().iter().filter(|element| element.id >> 63 == 1).count();
    assert_eq!(cards, DASHBOARD_MAX_CARDS);
}

// Catches a guest that emits the modal anywhere but last under the root, and a solver that scrolls an overlay child of the root,
// lets a click inside the panel reach the backdrop or paints the stuck bar over the modal
#[test]
fn showcase_modal_keeps_panel_clicks_closes_on_its_button_and_covers_the_viewport_at_any_scroll() {
    let mut instance = create_guest_instance("showcase");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: SHOWCASE_VIEW_W,
        viewport_height: SHOWCASE_VIEW_H,
        ..FrameContext::default()
    };
    let [view_w, view_h] = [SHOWCASE_VIEW_W, SHOWCASE_VIEW_H].map(i32::from);
    let view_rect = ClipRect::from_viewport(0, 0, view_w, view_h);

    render_frame(&mut instance, &mut solver, viewport);
    solve_view(&mut solver, view_rect, 0);
    assert_eq!(find_modal_backdrop(&solver), None);
    let open_button = find_element_by_text(&instance, &solver, "Open Modal");
    let [x, y] = calculate_node_center(&solver, open_button);
    let open_modal = solver.find_hot_id(x, y);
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
    let panel_click = solver.find_hot_id(x, y);
    assert_eq!(panel_click, panel_id);

    let click_panel = FrameContext {
        clicked_id: panel_click,
        ..viewport
    };
    render_frame(&mut instance, &mut solver, click_panel);
    solve_view(&mut solver, view_rect, 0);
    assert_eq!(find_modal_backdrop(&solver), Some(backdrop));

    assert_eq!(solver.find_hot_id(4, 4), backdrop_id);
    let [x, y] = calculate_node_center(&solver, find_element_by_text(&instance, &solver, "Close"));
    let click_close = FrameContext {
        clicked_id: solver.find_hot_id(x, y),
        ..viewport
    };
    render_frame(&mut instance, &mut solver, click_close);
    solve_view(&mut solver, view_rect, 0);
    assert_eq!(find_modal_backdrop(&solver), None);

    render_frame(&mut instance, &mut solver, open);
    solve_view(&mut solver, view_rect, SHOWCASE_SCROLL_Y);
    assert!(solver.calculate_root_content_h() > view_h);
    assert!(solver.node_rect(1).y < 0);
    let backdrop = find_modal_backdrop(&solver).expect("Open Modal opens the modal again");
    let rect = solver.node_rect(backdrop);
    assert_eq!([rect.x, rect.y, rect.w, rect.h], [0, 0, view_w, view_h]);
    for [x, y] in [[0, 0], [view_w - 1, 0], [0, view_h - 1], [view_w - 1, view_h - 1]] {
        assert_eq!(solver.find_hot_id(x, y), backdrop_id);
    }
    assert_eq!(solver.node_rect(find_sticky_bar(solver.elements())).y, 0);
    let open_button = find_element_by_text(&instance, &solver, "Open Modal");
    let [x, y] = calculate_node_center(&solver, open_button);
    assert_eq!(solver.find_hot_id(x, y), backdrop_id);
}

// Catches a bar of the showcase that scrolls away with the page, a table that scrolls both ways whose header, corner, first
// column or row of totals leaves its box, and a wide table whose header sticks to the table where the page holds it or whose
// first column scrolls out of the table.
#[test]
fn showcase_bar_and_table_headers_stay_in_view_at_any_scroll() {
    let mut instance = create_guest_instance("showcase");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: SHOWCASE_VIEW_W,
        viewport_height: SHOWCASE_VIEW_H,
        ..FrameContext::default()
    };
    let view_rect = ClipRect::from_viewport(0, 0, i32::from(SHOWCASE_VIEW_W), i32::from(SHOWCASE_VIEW_H));
    render_frame(&mut instance, &mut solver, viewport);
    solve_view(&mut solver, view_rect, 0);
    let rect = |solver: &LayoutSolver, id: u64| solver.node_rect(find_element(solver, id));
    let [map_y, table_y] = [SHOWCASE_MAP, SHOWCASE_TABLE].map(|id| rect(&solver, id).y);
    let bar_h = solver.node_rect(find_sticky_bar(solver.elements())).h;

    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let map_scroll = map_y - bar_h - 10;
    let scrolls = scroll_root(&solver, map_scroll)
        .add_offset(SHOWCASE_MAP, HORIZONTAL, 200)
        .add_offset(SHOWCASE_MAP, VERTICAL, 200);
    let fonts = &mut HostFonts::with_empty_system();
    solver.solve(view_rect, &scrolls, 0, 0, 0, None, None, fonts, &mut primitives);
    let map = rect(&solver, SHOWCASE_MAP);
    let [port_x, port_y, port_bottom] = [map.x, map.y, map.y + map.h];
    assert_eq!(solver.node_rect(find_sticky_bar(solver.elements())).y, 0);
    assert_eq!(rect(&solver, SHOWCASE_MAP_HEADER).y, port_y);
    let corner = rect(&solver, SHOWCASE_MAP_CORNER);
    assert_eq!([corner.x, corner.y], [port_x, port_y]);
    let label = (1..=SHOWCASE_MAP_ROWS)
        .map(|number| rect(&solver, nak_ui::item_id(SHOWCASE_MAP_ROW_LABEL_ID_NAME, number)))
        .find(|label| label.y > port_y + corner.h && label.y < port_bottom)
        .expect("a label of a row lies in the box of the map");
    assert_eq!(label.x, port_x);
    let totals = rect(&solver, SHOWCASE_MAP_TOTALS);
    assert_eq!(totals.y + totals.h, port_bottom);
    let corner_index = find_element(&solver, SHOWCASE_MAP_CORNER);
    let [x, y] = calculate_node_center(&solver, corner_index);
    assert_eq!(solver.find_topmost_index_at(x, y), Some(corner_index));

    let scrolls = scroll_root(&solver, table_y + 40).add_offset(SHOWCASE_TABLE, HORIZONTAL, 100);
    solver.solve(view_rect, &scrolls, 0, 0, 0, None, None, fonts, &mut primitives);
    let table = rect(&solver, SHOWCASE_TABLE);
    assert!(table.y < 0 && table.y + table.h > 0);
    assert_eq!(rect(&solver, SHOWCASE_TABLE_HEADER).y, 0);
    let region = rect(&solver, nak_ui::item_id(SHOWCASE_REGION_ID_NAME, 3));
    assert_eq!(region.x, table.x);
}

// Catches a sticky bar that lets the pointer through to a control that scrolled under it, so a press on the bar between its
// children presses the control.
#[test]
fn showcase_bar_takes_the_pointer_from_a_control_that_scrolled_under_it() {
    let mut instance = create_guest_instance("showcase");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: SHOWCASE_VIEW_W,
        viewport_height: SHOWCASE_TALL_VIEW_H,
        timestamp_us: SHOWCASE_START_US,
        ..FrameContext::default()
    };
    let view_rect = ClipRect::from_viewport(0, 0, i32::from(SHOWCASE_VIEW_W), i32::from(SHOWCASE_TALL_VIEW_H));
    render_frame(&mut instance, &mut solver, viewport);
    solve_view(&mut solver, view_rect, 0);
    let bar = find_sticky_bar(solver.elements());
    let bar_rect = solver.node_rect(bar);
    let controls: Vec<(usize, i32)> = (0..solver.elements().len())
        .filter(|&index| takes_pointer(&solver.elements()[index]) && solver.elements()[index].id != 0)
        .map(|index| (index, solver.node_rect(index).y))
        .filter(|&(_, y)| y >= bar_rect.y + bar_rect.h)
        .collect();
    let mut found = None;
    for (control, control_y) in controls {
        solve_view(&mut solver, view_rect, control_y - bar_rect.y);
        let [bar_now, under] = [bar, control].map(|index| solver.node_rect(index));
        let xs = under.x.max(bar_now.x)..(under.x + under.w).min(bar_now.x + bar_now.w);
        let ys = under.y.max(bar_now.y)..(under.y + under.h).min(bar_now.y + bar_now.h);
        found = (ys.step_by(2))
            .flat_map(|y| xs.clone().step_by(2).map(move |x| [x, y]))
            .find(|&[x, y]| solver.find_topmost_index_at(x, y) == Some(bar));
        if found.is_some() {
            break;
        }
    }
    let [x, y] = found.expect("a control lies under the bar at a point between the children of the bar");
    assert_eq!(solver.find_hot_id(x, y), 0);
    assert_eq!(solver.find_hot_index(x, y), Some(bar));
}

// Catches an animation that adds the time before its press, jumps after a long gap or keeps moving once closed,
// and a value text whose parts come out of order.
#[test]
fn showcase_animation_steps_with_the_clock_caps_a_long_gap_and_stops_where_it_was_closed() {
    let mut instance = create_guest_instance("showcase");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: SHOWCASE_VIEW_W,
        viewport_height: SHOWCASE_TALL_VIEW_H,
        timestamp_us: SHOWCASE_START_US,
        ..FrameContext::default()
    };
    let view_rect = ClipRect::from_viewport(0, 0, i32::from(SHOWCASE_VIEW_W), i32::from(SHOWCASE_TALL_VIEW_H));

    render_frame(&mut instance, &mut solver, viewport);
    solve_view(&mut solver, view_rect, 0);
    find_element_by_text(&instance, &solver, "400 / 1000");
    let label = find_element_by_text(&instance, &solver, "Animate");
    let label_y = solver.node_rect(label).y;
    let bar_h = solver.node_rect(find_sticky_bar(solver.elements())).h;
    solve_view(&mut solver, view_rect, label_y - bar_h);
    let [x, y] = calculate_node_center(&solver, label);
    let animate = solver.find_hot_id(x, y);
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
fn hello_text_rasterized_from_the_glyph_cache_sits_on_its_baseline_and_inks_every_glyph() {
    let mut instance = create_guest_instance("hello");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: 800,
        viewport_height: 600,
        ..FrameContext::default()
    };
    render_frame(&mut instance, &mut solver, viewport);
    let mut fonts = HostFonts::new();
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        ClipRect::from_viewport(0, 0, 800, 600),
        &ScrollStates::default(),
        0,
        0,
        0,
        None,
        None,
        &mut fonts,
        &mut primitives,
    );
    let glyph_pages = read_glyph_pages(&mut fonts);
    let greeting_size = fonts.metrics.find_size(GREETING_FONT_PX);
    let first_line_bottom = GREETING_ORIGIN_PX + greeting_size.line_height();
    let baseline = GREETING_ORIGIN_PX + greeting_size.ascent();
    let mut first_line_ink: Option<[i32; 4]> = None;
    let mut first_line_last_glyph = None;
    for glyph in filter_primitives(&primitives[..solved.emitted_primitives], PRIM_KIND_GLYPH_GRAY) {
        let ink = rasterize_glyph(glyph, &glyph_pages);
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
    let [ink_min_x, ink_min_y, ink_max_x, ink_max_y] = first_line_ink.expect("the greeting has ink");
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
        GREETING_ORIGIN_PX + i32::from(fonts.glyphs.find_glyph('h', GREETING_FONT_PX, 0).unwrap().bearing_x)
    );
    assert_eq!(ink_max_x, last_glyph.pos[0] as i32 + last_glyph.size[0] as i32 - 1);
}

// Catches a wrong channel order in the shader output, a wrong blend factor for premultiplied alpha, a wrong clip packing,
// a wrong ring slot address and a primitive field read from the wrong word, all in one GPU frame. Catches a picture that
// misses its GPU image or its upload, a kept image drawn wrong from the next frame, an offscreen submit that leaves the
// timeline behind, which keeps a picture no frame draws, and a shadow primitive that darkens the inside of its box.
#[test]
fn pipeline_c_every_gpu_draws_the_hello_frame_offscreen_where_the_software_raster_puts_it() {
    for base in open_every_test_gpu() {
        check_hello_frame(base);
    }
}

fn check_hello_frame(mut base: VulkanBase) {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    eprintln!("gpu\t{}, {}", base.name_of_gpu(), base.driver_info());
    let mut instance = create_guest_instance("hello");
    let mut solver = LayoutSolver::new();
    let viewport = FrameContext {
        viewport_width: VIEW_W,
        viewport_height: VIEW_H,
        ..FrameContext::default()
    };
    render_frame(&mut instance, &mut solver, viewport);
    let mut primitives = Vec::new();
    let mut glyph_pages = Vec::new();
    let mut render = |base: &mut VulkanBase| {
        primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
        let mut fonts = HostFonts::new();
        base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
            let solved = solver.solve(
                ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
                &ScrollStates::default(),
                0,
                0,
                0,
                None,
                None,
                &mut fonts,
                &mut primitives,
            );
            glyph_pages = read_glyph_pages(&mut fonts);
            slot.glyph_pages.copy_from_slice(&glyph_pages);
            let picture_slot = slot
                .images
                .place(slot.staging, PICTURE_KEY, 1, PICTURE_TEXELS.as_flattened())
                .expect("the picture gets a GPU image");
            let picture = GpuPrimitive {
                kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, picture_slot),
                ..PICTURE
            };
            let probed_primitives = [
                TRANSLUCENT_BOX,
                CLIPPED_BOX,
                BORDERED_BOX,
                SIDE_BORDERED_BOX,
                picture,
                SHADOW,
            ];
            let count = solved.emitted_primitives;
            primitives.truncate(count);
            slot.primitives[..count].copy_from_slice(&primitives);
            slot.primitives[count..count + probed_primitives.len()].copy_from_slice(&probed_primitives);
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
    assert_eq!(base.count_images(), 1);
    base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |_| 0)
        .expect("the GPU renders an empty frame");
    assert_eq!(base.count_images(), 0);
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
    assert_eq!(boxes.len(), 2, "the hello frame paints the root and the button");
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
    for probe in SIDE_BORDER_PROBES {
        expect_rgba(probe, unpack_rgba(SIDE_BORDERED_BOX.border_color), "a drawn side");
    }
    for probe in SIDE_FILL_PROBES {
        expect_rgba(
            probe,
            unpack_rgba(SIDE_BORDERED_BOX.bg_color),
            "the edge of a side with no border",
        );
    }
    for (probe, texel) in PICTURE_PROBES.into_iter().zip(PICTURE_TEXELS) {
        expect_rgba(probe, texel, "the picture");
    }
    let shadow_rgba = unpack_rgba(SHADOW.bg_color);
    expect_rgba(SHADOW_INSIDE_PROBE, root_rgba, "the inside of a shadow box");
    let blur = f64::from(f32::from_bits(SHADOW.shadow_blur));
    let past_edge = f64::from(SHADOW_BLUR_PROBE[0]) + 0.5 - f64::from(SHADOW.pos[0] + SHADOW.size[0]);
    let ramp = ((past_edge + blur) / (2.0 * blur)).clamp(0.0, 1.0);
    let shadow_mask = 1.0 - ramp * ramp * (3.0 - 2.0 * ramp);
    let at_blur = read_rgba(SHADOW_BLUR_PROBE);
    for channel in 0..3 {
        let expected =
            f64::from(shadow_rgba[channel]) * shadow_mask + f64::from(root_rgba[channel]) * (1.0 - shadow_mask);
        assert!(
            (f64::from(at_blur[channel]) - expected).abs() <= BLEND_TOLERANCE,
            "the shadow {past_edge} px past its edge is {at_blur:?} where the blur gives {expected:.1} in channel {channel}"
        );
    }

    let glyphs = filter_primitives(&primitives, PRIM_KIND_GLYPH_GRAY);
    let rasters: Vec<Vec<InkPixel>> = (glyphs.iter())
        .map(|glyph| rasterize_glyph(glyph, &glyph_pages))
        .collect();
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
                    (low.saturating_sub(CHANNEL_TOLERANCE)..=high.saturating_add(CHANNEL_TOLERANCE))
                        .contains(&actual[channel]),
                    "the ink pixel ({}, {}) is {actual:?}, outside the background and the text color",
                    pixel.x,
                    pixel.y
                );
            }
            if glyphs_per_pixel[&[pixel.x, pixel.y]] != 1 {
                continue;
            }
            let coverage = f64::from(pixel.coverage) / 255.0;
            let luma = [0.2126, 0.7152, 0.0722]
                .iter()
                .zip(text_rgba)
                .map(|(weight, channel)| weight * f64::from(channel) / 255.0)
                .sum::<f64>();
            let dark = 1.0 - (1.0 - coverage).powf(TEXT_INVERSE_GAMMA);
            let light = coverage.powf(TEXT_INVERSE_GAMMA);
            let ink = f64::from(text_rgba[3]) / 255.0 * (dark + (light - dark) * luma);
            for channel in 0..3 {
                let expected = f64::from(text_rgba[channel]) * ink + f64::from(root_rgba[channel]) * (1.0 - ink);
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
    assert!(blended_pixels > 0, "no ink pixel is covered by a single glyph");
}

// Catches a quad of the vertex stage that covers its box past the clip, which shades and discards a fragment for every
// pixel of the box, so boxes of the size of the window in a container of one pixel cost the GPU a window each
#[test]
fn pipeline_c_boxes_clipped_to_one_pixel_shade_only_the_fragments_of_their_clip() {
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let counted = base.count_offscreen_fragments(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
        slot.primitives[..STACKED_BOXES].fill(BOX_IN_ONE_PIXEL);
        STACKED_BOXES
    });
    let Some(fragments) = counted.unwrap() else {
        eprintln!("skipped, the GPU has no pipelineStatisticsQuery");
        return;
    };
    // A quad of one pixel runs one fragment and at most three helpers beside it for the derivatives
    let boxes = STACKED_BOXES as u64;
    assert!((boxes..=4 * boxes).contains(&fragments), "{fragments} fragments");
}

// Catches a quad cut to its clip that moves the place inside the box the fragments read, which draws the edge, the border,
// the corners or the blur of a clipped box elsewhere than the same box drawn whole
#[test]
fn pipeline_c_a_clipped_box_draws_inside_its_clip_the_pixels_of_the_whole_box() {
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let width = OFFSCREEN_EXTENT.width as u16;
    for clipped in CLIPPED_SCENES {
        let whole = GpuPrimitive {
            clip_min_xy: GpuPrimitive::pack_xy(0, 0),
            clip_max_xy: GpuPrimitive::pack_xy(width, OFFSCREEN_EXTENT.height as u16),
            ..clipped
        };
        let [clipped_pixels, whole_pixels] = [clipped, whole].map(|primitive| {
            (base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
                slot.primitives[0] = primitive;
                1
            }))
            .unwrap()
        });
        let [min, max] = [clipped.clip_min_xy, clipped.clip_max_xy].map(|xy| [xy & 0xFFFF, xy >> 16]);
        for y in min[1]..max[1] {
            for x in min[0]..max[0] {
                let at = (y as usize * usize::from(width) + x as usize) * 4;
                let [inside, drawn] = [&clipped_pixels, &whole_pixels].map(|pixels| &pixels[at..at + 4]);
                let differs = inside
                    .iter()
                    .zip(drawn)
                    .any(|(inside, drawn)| inside.abs_diff(*drawn) > 2);
                assert!(
                    !differs,
                    "{clipped:?} at {x}, {y}: {inside:?} where the whole box draws {drawn:?}"
                );
            }
        }
    }
}

// Catches a shader branch that mixes the square along the wrong axis or toward another color than its hue, a hue strip
// that starts away from red or runs backward, an alpha strip without its color or its checkerboard, a part Pass 4
// writes that the shader reads as another, and a field that draws past the box inside its padding
#[test]
fn pipeline_c_a_color_picker_draws_white_its_hue_and_black_at_the_corners_of_its_square() {
    const RGBA: u32 = 0xCC33_CC80;
    const TOLERANCE: u8 = 8;
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let mut arena = TestArena::new();
    let mut solver = LayoutSolver::new();
    capture_color_picker(&mut arena, &mut solver, RGBA, &[]);
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let pixels = (base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
        let solved = solver.solve(
            ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut HostFonts::with_empty_system(),
            &mut primitives,
        );
        let count = solved.emitted_primitives;
        slot.primitives[..count].copy_from_slice(&primitives[..count]);
        count
    }))
    .expect("the GPU renders the picker");
    let read_rgb = |[x, y]: [usize; 2]| {
        let index = (y * OFFSCREEN_EXTENT.width as usize + x) * 4;
        [pixels[index + 2], pixels[index + 1], pixels[index]]
    };
    let [clear_red, clear_green, clear_blue, _] = CLEAR_RGBA;
    let probes = [
        ("the square without saturation at full value", [8, 8], [255, 255, 255]),
        ("the square at its hue", [207, 8], [255, 0, 255]),
        ("the square without value on the left", [8, 107], [0, 0, 0]),
        ("the square without value on the right", [207, 107], [0, 0, 0]),
        ("the hue strip at its start", [8, 131], [255, 0, 0]),
        ("the hue strip at a third", [75, 131], [0, 255, 0]),
        ("the hue strip at two thirds", [141, 131], [0, 0, 255]),
        ("the hue strip at its end", [207, 131], [255, 0, 0]),
        ("the alpha strip at its end", [207, 161], [204, 51, 204]),
        (
            "the padding left of the square",
            [7, 50],
            [clear_red, clear_green, clear_blue],
        ),
    ];
    for (name, at, expected) in probes {
        let drawn = read_rgb(at);
        let is_near = (drawn.iter().zip(expected)).all(|(&channel, wanted)| channel.abs_diff(wanted) <= TOLERANCE);
        assert!(is_near, "{name} at {at:?} is {drawn:?} where {expected:?} belongs");
    }
    let cells = [read_rgb([10, 157]), read_rgb([18, 157])];
    assert!(
        cells[0][0].abs_diff(cells[1][0]) > 30 && cells.iter().all(|cell| cell[0] >= 190),
        "the two first cells of the checkerboard are {cells:?}"
    );
}

// Catches a staging buffer that never grows past its first slot, which leaves a picture of more than 1 MiB undrawn, a
// grown buffer whose upload reads the slot of the old one, and a growth that leaves the picture deferred.
#[test]
fn pipeline_c_a_picture_past_the_first_staging_slot_grows_the_buffer_and_draws_in_the_next_frame() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let side = usize::from(LARGE_PICTURE_SIDE);
    let texels = vec![LARGE_PICTURE_TEXEL; side * side];
    let mut frames = 0;
    let mut has_deferred_pictures = true;
    let mut pixels = Vec::new();
    while has_deferred_pictures && frames < 3 {
        frames += 1;
        pixels = base
            .render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
                let placed = slot
                    .images
                    .place(slot.staging, LARGE_PICTURE_KEY, 1, texels.as_flattened());
                has_deferred_pictures = slot.images.has_deferred_pictures();
                let Some(image_slot) = placed else {
                    return 0;
                };
                slot.primitives[0] = GpuPrimitive {
                    kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, image_slot),
                    ..LARGE_PICTURE
                };
                1
            })
            .expect("the GPU renders the picture");
    }
    let validated = base.has_validation();
    drop(base);
    let [x, y] = LARGE_PICTURE_PROBE;
    let index = (y * OFFSCREEN_EXTENT.width as usize + x) * 4;
    let [blue, green, red, alpha]: [u8; 4] = pixels[index..index + 4].try_into().unwrap();
    assert_eq!(frames, 2);
    assert!(
        [red, green, blue, alpha]
            .iter()
            .zip(LARGE_PICTURE_TEXEL)
            .all(|(&channel, wanted)| channel.abs_diff(wanted) <= CHANNEL_TOLERANCE),
        "the picture at {LARGE_PICTURE_PROBE:?} is {:?} where {LARGE_PICTURE_TEXEL:?} belongs",
        [red, green, blue, alpha]
    );
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
}

// Catches a contain or a none that lights a column and a row past its size at the far edge of an odd box, a letterbox or a
// transparent pixel that hides the background, an opacity that leaves the backdrop out of the blend, and a picture with no
// GPU image that samples a slot it does not hold or leaves its box undrawn, and a shadow that darkens a picture through its
// transparent pixels or is missing past its box.
#[test]
fn pipeline_c_each_picture_lights_the_pixels_of_its_fit_over_its_background() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let mut arena = TestArena::new();
    let translucent = u32::from(u8::MAX - FIT_OPACITY) << IMAGE_TRANSPARENCY_SHIFT;
    let records = [
        build_image_record(2, 1, IMAGE_PIXELATED),
        build_image_record(20, 10, IMAGE_FIT_NONE | IMAGE_PIXELATED),
        build_image_record(1, 1, IMAGE_FIT_FILL | IMAGE_PIXELATED),
        build_image_record(1, 1, IMAGE_FIT_FILL | IMAGE_PIXELATED | translucent),
    ];
    let table_bytes = arena.write_ext_table(&records.concat());
    let texel = u32::from_le_bytes(FIT_TEXEL);
    let heap = arena.layout.heap_offset;
    let none_pixels = heap + 16;
    let transparent_pixel = none_pixels + 20 * 10 * 4;
    let opaque_pixel = transparent_pixel + 4;
    let deferred_pixel = opaque_pixel + 4;
    let shadowed_pixel = deferred_pixel + 4;
    arena.write_words(heap, &[texel; 2]);
    arena.write_words(none_pixels, &[texel; 20 * 10]);
    arena.write_words(transparent_pixel, &[0, texel, texel, 0]);
    let picture = |offset: u32, len: u32, record: u32, [width, height]: [u16; 2], bg_color| UiElement {
        parent_index: 0,
        layout_flags: PIXELS_LEAF,
        text_offset: offset,
        text_len: len,
        width,
        height,
        bg_color,
        ext_index: record * 5 + 1,
        ..UiElement::default()
    };
    let elements = [
        UiElement {
            parent_index: u32::MAX,
            padding: [10; 4],
            gap: 10,
            bg_color: FIT_ROOT_BG,
            ..UiElement::default()
        },
        picture(heap, 8, 0, [101, 50], FIT_LETTERBOX_BG),
        picture(none_pixels, 800, 1, [51, 31], FIT_LETTERBOX_BG),
        picture(transparent_pixel, 4, 2, [20, 20], FIT_TRANSPARENT_BG),
        picture(opaque_pixel, 4, 3, [20, 20], FIT_LETTERBOX_BG),
        picture(deferred_pixel, 4, 2, [20, 20], FIT_DEFERRED_BG),
        UiElement {
            shadow_blur: FIT_SHADOW_BLUR,
            ..picture(shadowed_pixel, 4, 2, [20, 20], 0)
        },
    ];
    let mut solver = LayoutSolver::new();
    arena.capture(&mut solver, &elements, table_bytes).unwrap();
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let pixels = base
        .render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
            let solved = solver.solve(
                ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
                &ScrollStates::default(),
                -1,
                -1,
                0,
                None,
                None,
                &mut HostFonts::new(),
                &mut primitives,
            );
            solver.place_images(&mut primitives, |offset, [width, height], pixels| {
                let key = ImageKey {
                    view_serial: 0,
                    width,
                    height,
                    source: ImageSource::Raw { offset },
                };
                let is_deferred = offset == deferred_pixel;
                (!is_deferred).then(|| slot.images.place(slot.staging, key, 1, pixels))?
            });
            let count = solved.emitted_primitives;
            slot.primitives[..count].copy_from_slice(&primitives[..count]);
            count
        })
        .expect("the GPU renders the pictures");
    let validated = base.has_validation();
    drop(base);
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }

    let read_rgba = |x: i32, y: i32| {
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
    let collect_box = |index: usize| {
        let NodeRect { x, y, w, h } = solver.node_rect(index);
        (y..y + h)
            .flat_map(|row| (x..x + w).map(move |column| read_rgba(column, row)))
            .collect::<Vec<_>>()
    };
    let count_texels = |index: usize| {
        let colors = collect_box(index);
        let letterbox = unpack_rgba(FIT_LETTERBOX_BG);
        let texels = colors.iter().filter(|&&color| is_within(color, FIT_TEXEL)).count();
        let backgrounds = colors.iter().filter(|&&color| is_within(color, letterbox)).count();
        assert_eq!(
            texels + backgrounds,
            colors.len(),
            "picture {index} holds another color"
        );
        texels
    };
    assert_eq!(count_texels(1), 100 * 50, "contain");
    assert_eq!(count_texels(2), 20 * 10, "none");
    let alpha = f64::from(FIT_OPACITY) / 255.0;
    let root = unpack_rgba(FIT_ROOT_BG);
    let mut blended = root;
    for channel in 0..3 {
        blended[channel] =
            (f64::from(FIT_TEXEL[channel]) * alpha + f64::from(root[channel]) * (1.0 - alpha)).round() as u8;
    }
    let boxes = [
        (
            3,
            unpack_rgba(FIT_TRANSPARENT_BG),
            "the background behind a transparent pixel",
        ),
        (4, blended, "the picture at an opacity of 128 over the root"),
        (
            5,
            unpack_rgba(FIT_DEFERRED_BG),
            "the box of a picture with no GPU image",
        ),
        (6, root, "the root through a transparent pixel of a shadowed picture"),
    ];
    for (index, expected, what) in boxes {
        let colors = collect_box(index);
        assert!(
            colors.iter().all(|&color| is_within(color, expected)),
            "{what} holds {:?} where {expected:?} belongs",
            colors.iter().find(|&&color| !is_within(color, expected))
        );
    }
    let NodeRect { x, y, w, h } = solver.node_rect(6);
    let blur = f64::from(FIT_SHADOW_BLUR);
    let past_edge = 1.5;
    let ramp = ((past_edge + blur) / (2.0 * blur)).clamp(0.0, 1.0);
    let shadow_alpha = FIT_SHADOW_ALPHA * (1.0 - ramp * ramp * (3.0 - 2.0 * ramp));
    let outside = read_rgba(x + w + 1, y + h / 2);
    for channel in 0..3 {
        let expected = f64::from(root[channel]) * (1.0 - shadow_alpha);
        assert!(
            (f64::from(outside[channel]) - expected).abs() <= BLEND_TOLERANCE,
            "the shadow {past_edge} px past its picture is {outside:?} where the blur gives {expected:.1} in channel {channel}"
        );
    }
}

// Catches a decoded picture that does not draw from an image, rows uploaded in another order or to another level,
// channels swapped in a format, a premultiplied texel blended as straight alpha, and a level below the first that the
// shader cannot sample. Each texel is held against the decode of the same file on the CPU.
#[test]
fn pipeline_c_each_encoded_format_draws_its_decoded_pixels_and_a_smaller_draw_samples_its_mip() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let mut arena = TestArena::new();
    let starts = [0, 1, 2, 3].map(|index| arena.layout.heap_offset + index * 512);
    for (&start, file) in starts.iter().zip(FILES) {
        arena.write_bytes(start, file);
    }
    let picture = |index: usize, [width, height]: [u16; 2]| UiElement {
        width,
        height,
        bg_color: ENCODED_BG,
        ..build_encoded_picture(starts[index], FILES[index])
    };
    let elements = [
        build_column_root(),
        picture(0, ENCODED_SIZE),
        picture(1, ENCODED_SIZE),
        picture(2, ENCODED_SIZE),
        picture(3, ENCODED_SIZE),
        picture(0, ENCODED_SMALL_SIZE),
    ];
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    arena
        .capture_with_images(&mut solver, &elements, 0, &mut images)
        .unwrap();
    let mut image_decodes = ImageDecodes::default();
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let pixels = base
        .render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
            let solved = solver.solve(
                ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
                &ScrollStates::default(),
                -1,
                -1,
                0,
                None,
                None,
                &mut HostFonts::with_empty_system(),
                &mut primitives,
            );
            image_decodes.place(&solver, 0, &mut *slot.images, &mut primitives);
            for request in image_decodes.take_requests() {
                let arena = arena.view();
                let source = images.find_source(&arena, request.id);
                let source = source.expect("the header table holds the bytes of the picture");
                let levels = decode_levels(&source.bytes, source.header, request.level).unwrap();
                image_decodes.keep_levels(request.id, levels);
            }
            image_decodes.place(&solver, 0, &mut *slot.images, &mut primitives);
            image_decodes.stage(&solver, slot.images, slot.staging, &mut primitives);
            let count = solved.emitted_primitives;
            slot.primitives[..count].copy_from_slice(&primitives[..count]);
            count
        })
        .expect("the GPU renders the pictures");
    let validated = base.has_validation();
    drop(base);
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
    let read_rgb = |[x, y]: [i32; 2]| {
        let index = (y as usize * OFFSCREEN_EXTENT.width as usize + x as usize) * 4;
        let [blue, green, red, _]: [u8; 4] = pixels[index..index + 4].try_into().unwrap();
        [red, green, blue]
    };
    let whole = [6, 4];
    let large = [(1, 0), (2, 1), (3, 2), (4, 3)].map(|(element, file)| (element, file, ENCODED_SCALE, whole, 0));
    let small = (5, 0, 1, ENCODED_SMALL_SIZE, calculate_level_bytes(whole));
    for (element, file, scale, [width, height], level_start) in large.into_iter().chain([small]) {
        let decoded = decode_levels(FILES[file], parse_header(FILES[file]).unwrap(), 0).unwrap();
        let rect = solver.node_rect(element);
        for y in 0..i32::from(height) {
            for x in 0..i32::from(width) {
                let at = level_start + (y as usize * usize::from(width) + x as usize) * 4;
                let texel: [u8; 4] = decoded.bytes[at..at + 4].try_into().unwrap();
                let center = [rect.x + x * scale + scale / 2, rect.y + y * scale + scale / 2];
                let expected = composite_over(texel, ENCODED_BG);
                let actual = read_rgb(center);
                let is_near =
                    (0..3).all(|channel| (f64::from(actual[channel]) - expected[channel]).abs() <= BLEND_TOLERANCE);
                assert!(
                    is_near,
                    "picture {element} at {x}, {y} holds {actual:?} where {expected:?} belongs"
                );
            }
        }
    }
}

// Catches a failed allocation of an image that ends nak, one that does not free the cached images before it tries
// again, a picture without memory that draws anything but its box or asks for its decode before an image leaves, and a
// picture that keeps waiting once an image left.
#[test]
fn pipeline_c_an_image_without_memory_frees_the_cached_images_and_after_a_second_failure_draws_its_box() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let mut arena = TestArena::new();
    let starts = [0, 1, 2, 3].map(|index| arena.layout.heap_offset + index * 512);
    for (&start, file) in starts.iter().zip(FILES) {
        arena.write_bytes(start, file);
    }
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let mut image_decodes = ImageDecodes::default();
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut decodes = 0;
    let [texel_x, texel_y] = [3, 2].map(|texel| (texel * ENCODED_SCALE + ENCODED_SCALE / 2) as usize);
    let mut draw = |base: &mut VulkanBase, files: &[usize], failed_allocations: u32| {
        let pictures = files.iter().map(|&file| UiElement {
            width: ENCODED_SIZE[0],
            height: ENCODED_SIZE[1],
            bg_color: ENCODED_BG,
            ..build_encoded_picture(starts[file], FILES[file])
        });
        let elements: Vec<_> = iter::once(build_column_root()).chain(pictures).collect();
        arena
            .capture_with_images(&mut solver, &elements, 0, &mut images)
            .unwrap();
        base.fail_image_allocations(failed_allocations);
        let decodes_before = decodes;
        let pixels = base
            .render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
                let solved = solver.solve(
                    ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
                    &ScrollStates::default(),
                    -1,
                    -1,
                    0,
                    None,
                    None,
                    &mut HostFonts::with_empty_system(),
                    &mut primitives,
                );
                image_decodes.place(&solver, 0, &mut *slot.images, &mut primitives);
                for request in image_decodes.take_requests() {
                    let arena = arena.view();
                    let source = images.find_source(&arena, request.id);
                    let source = source.expect("the header table holds the bytes of the picture");
                    let levels = decode_levels(&source.bytes, source.header, request.level).unwrap();
                    image_decodes.keep_levels(request.id, levels);
                    decodes += 1;
                }
                image_decodes.place(&solver, 0, &mut *slot.images, &mut primitives);
                image_decodes.stage(&solver, slot.images, slot.staging, &mut primitives);
                let count = solved.emitted_primitives;
                slot.primitives[..count].copy_from_slice(&primitives[..count]);
                count
            })
            .expect("a picture without memory draws its box");
        let boxes: Vec<_> = (0..files.len())
            .map(|row| {
                let y = row * usize::from(ENCODED_SIZE[1]) + texel_y;
                let at = (y * OFFSCREEN_EXTENT.width as usize + texel_x) * 4;
                let [blue, green, red, _]: [u8; 4] = pixels[at..at + 4].try_into().unwrap();
                [red, green, blue] == ENCODED_BG.to_be_bytes()[..3]
            })
            .collect();
        (boxes, base.count_images(), decodes - decodes_before)
    };
    let [first, second, third, fourth] = [0, 1, 2, 3];
    assert_eq!(draw(&mut base, &[first], 0), (vec![false], 1, 1));
    assert_eq!(draw(&mut base, &[second], 1), (vec![false], 1, 1));
    assert_eq!(draw(&mut base, &[third], 2), (vec![true], 0, 1));
    assert_eq!(draw(&mut base, &[third], 0), (vec![true], 0, 0));
    assert_eq!(draw(&mut base, &[third, fourth], 0), (vec![true, false], 1, 1));
    assert_eq!(draw(&mut base, &[third, first], 1), (vec![true, false], 1, 1));
    assert_eq!(draw(&mut base, &[third], 0), (vec![false], 2, 1));
    let validated = base.has_validation();
    drop(base);
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
}

// Catches a refused image that drops the frame, so a guest whose raw picture takes a new key in every frame stops the
// window while memory is short, a primitive of that frame that keeps the slot of the refused image, and keys that keep
// waiting after their picture left.
#[test]
fn pipeline_c_a_raw_picture_without_memory_gives_a_submitted_frame_with_its_box_in_every_frame() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let texels = PICTURE_TEXELS.as_flattened();
    for frame in 0..4 {
        base.fail_image_allocations(2);
        let key = ImageKey {
            source: ImageSource::Raw { offset: frame * 64 },
            ..PICTURE_KEY
        };
        (base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
            let image_slot = (slot.images.place(slot.staging, key, 1, texels)).expect("the table places the picture");
            slot.primitives[0] = GpuPrimitive {
                kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, image_slot),
                ..PICTURE
            };
            1
        }))
        .expect("a frame with a refused image renders");
        let drawn = base.read_ring_slot(OFFSCREEN_SLOT, 0).kind_and_offset;
        assert_eq!(drawn & 0x00FF_FFFF, crate::gpu_primitive::IMAGE_SLOT_NONE);
        assert_eq!(base.count_waiting_keys(), 1);
    }
    finish_gpu_test(base, requires_gpu);
}

// Catches a failed allocation that keeps the largest empty block, which an image of DEDICATED_BYTES or more cannot use,
// so the picture is refused while the memory is there.
#[test]
fn pipeline_c_a_failed_allocation_hands_every_empty_block_back_before_it_tries_again() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let mut frames = GpuPictureFrames::new(&[OPAQUE_SIDE, DEDICATED_SIDE]);
    let [small, dedicated] = [0, 1].map(|index| frames.build_picture(index));
    frames.settle(&mut base, &build_column(&[small]));
    frames.retire_every_image(&mut base);
    assert_eq!((base.count_images(), base.count_memory_blocks()), (0, 1));
    base.fail_memory_calls(1);
    frames.settle(&mut base, &build_column(&[dedicated]));
    assert_eq!((base.count_images(), base.count_memory_blocks()), (1, 0));
    finish_gpu_test(base, requires_gpu);
}

// Catches a failed allocation of a block that asks only once for the size of every block held, which a thumbnail asks for
// too, so a picture is refused while a block of the size it needs would fit.
#[test]
fn pipeline_c_a_failed_block_allocation_asks_again_for_the_smallest_block_that_holds_the_image() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let mut frames = GpuPictureFrames::new(&[BLOCK_PICTURE_SIDE; 3]);
    let row = UiElement {
        parent_index: 0,
        layout_flags: CONTAINER_ROW,
        ..UiElement::default()
    };
    let [first, second, third] = [(0, 1), (1, 1), (2, 4)].map(|(index, parent_index)| {
        let [width, height] = BLOCK_PICTURE_BOX;
        UiElement {
            parent_index,
            width,
            height,
            ..frames.build_picture(index)
        }
    });
    let two = [build_column_root(), row, first, second];
    frames.settle(&mut base, &two);
    let sizes = base.read_memory_block_sizes();
    assert!(sizes.len() == 2 && sizes[1] == sizes[0]);
    base.fail_memory_calls(1);
    frames.settle(&mut base, &[two.as_slice(), &[row, third]].concat());
    assert_eq!(base.count_images(), 3);
    assert_eq!(base.read_memory_block_sizes(), [sizes[0]; 3]);
    finish_gpu_test(base, requires_gpu);
}

// Catches room that frees inside the creation of the images of a frame and does not ask for a frame, so the picture that drew
// its box earlier in that frame stays a box on a still page, and a refusal that does not ask for the frame in which a smaller
// complete image of its picture draws in place of the box.
#[test]
fn pipeline_c_an_image_that_leaves_while_a_picture_waits_for_room_asks_for_a_frame() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let mut frames = GpuPictureFrames::new(&[ENCODED_SIZE; 4]);
    let [kept, cached, refused, created] = [0, 1, 2, 3].map(|index| frames.build_picture(index));
    frames.settle(&mut base, &build_column(&[kept, cached]));
    base.take_frame_request();
    base.fail_image_allocations(2);
    frames.draw(&mut base, &build_column(&[kept, refused]));
    assert_eq!((base.count_waiting_keys(), base.take_frame_request()), (1, true));
    base.fail_image_allocations(1);
    frames.draw(&mut base, &build_column(&[refused, created]));
    assert!(base.take_frame_request());
    finish_gpu_test(base, requires_gpu);
}

// Catches empty memory blocks that the driver never gets back once their images left.
#[test]
fn pipeline_c_the_memory_blocks_of_the_images_that_left_go_back_to_the_driver_past_one() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let side = [1024, 768];
    let opaque = encode_png(side, &[u8::MAX; 4].repeat(usize::from(side[0]) * usize::from(side[1])));
    let len = opaque.len() as u32;
    let mut arena = TestArena::with_rodata_size(4 * len);
    let starts = [0, 1, 2, 3].map(|index| arena.layout.rodata_offset + index * len);
    let mut elements = vec![build_column_root()];
    for row in 0..2 {
        elements.push(UiElement {
            parent_index: 0,
            layout_flags: CONTAINER_ROW,
            ..UiElement::default()
        });
        let row_index = elements.len() as u32 - 1;
        for &start in &starts[row * 2..row * 2 + 2] {
            arena.write_bytes(start, &opaque);
            elements.push(UiElement {
                parent_index: row_index,
                width: side[0] / 2,
                height: side[1] / 2,
                ..build_encoded_picture(start, &opaque)
            });
        }
    }
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    arena
        .capture_with_images(&mut solver, &elements, 0, &mut images)
        .unwrap();
    let mut image_decodes = ImageDecodes::default();
    let mut primitives = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let mut draw = |base: &mut VulkanBase, retires_every_image: bool| {
        let mut has_deferred = false;
        base.render_offscreen(OFFSCREEN_SLOT, OFFSCREEN_EXTENT, |slot| {
            if retires_every_image {
                slot.images.retire_ended_views(|_| false);
                return 0;
            }
            let solved = solver.solve(
                ClipRect::from_viewport(0, 0, VIEW_W.into(), VIEW_H.into()),
                &ScrollStates::default(),
                -1,
                -1,
                0,
                None,
                None,
                &mut HostFonts::with_empty_system(),
                &mut primitives,
            );
            image_decodes.place(&solver, 0, &mut *slot.images, &mut primitives);
            for request in image_decodes.take_requests() {
                let arena = arena.view();
                let source = images.find_source(&arena, request.id);
                let source = source.expect("the header table holds the bytes of the picture");
                let levels = decode_levels(&source.bytes, source.header, request.level).unwrap();
                image_decodes.keep_levels(request.id, levels);
            }
            image_decodes.place(&solver, 0, &mut *slot.images, &mut primitives);
            image_decodes.stage(&solver, slot.images, slot.staging, &mut primitives);
            has_deferred = slot.images.has_deferred_pictures();
            let count = solved.emitted_primitives;
            slot.primitives[..count].copy_from_slice(&primitives[..count]);
            count
        })
        .expect("the GPU renders the pictures");
        has_deferred
    };
    while draw(&mut base, false) {}
    assert_eq!(base.count_images(), 4);
    assert!(base.count_memory_blocks() > 1);
    draw(&mut base, true);
    draw(&mut base, true);
    assert_eq!(base.count_images(), 0);
    assert_eq!(base.count_memory_blocks(), 1);
    let validated = base.has_validation();
    drop(base);
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
}

// Catches a screenshot that draws a decoded picture as its box, one that does not wait for the decode of a picture
// outside .rodata, and an inline decode of a small .rodata picture whose levels never reach its image.
#[test]
fn pipeline_c_a_screenshot_draws_a_rodata_picture_and_a_data_picture_in_its_first_frame() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let picture = |text_offset, bytes: &[u8]| UiElement {
        parent_index: 0,
        layout_flags: PIXELS_LEAF,
        text_offset,
        text_len: bytes.len() as u32,
        width: ENCODED_SIZE[0],
        height: ENCODED_SIZE[1],
        bg_color: ENCODED_BG,
        ..UiElement::default()
    };
    let elements = [
        build_column_root(),
        picture(RODATA_PICTURE, PNG),
        picture(DATA_PICTURE, FILES[1]),
    ];
    let image = build_picture_frame_image(&elements, FILES[1], PNG);
    let address = GuestAddress::file(PathBuf::new());
    let created = create_test_instance(&image, None, 0.0);
    let mut view = View::new(address, image, created, None, KeyStatus::File);
    let dir = env::temp_dir().join(format!("nak-pipeline-encoded-screenshot-{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    let png_path = dir.join("pictures.png");
    let settings = SettingsState::default();
    write_screenshot(
        &mut view,
        &mut base,
        &settings,
        &mpsc::channel().1,
        ENCODED_PAGE,
        DEFAULT_SCALE_PERMILLE,
        &png_path,
    )
    .expect("the screenshot of the pictures is written");
    let validated = base.has_validation();
    drop(base);
    let decoder = png::Decoder::new(Cursor::new(fs::read(&png_path).unwrap()));
    let mut reader = decoder.read_info().expect("the PNG header reads");
    let mut rgb = vec![0; reader.output_buffer_size().expect("the image fits in memory")];
    let info = reader.next_frame(&mut rgb).expect("the PNG decodes");
    fs::remove_dir_all(&dir).unwrap();
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
    for (file, top) in [(PNG, 0), (FILES[1], i32::from(ENCODED_SIZE[1]))] {
        let decoded = decode_levels(file, parse_header(file).unwrap(), 0).unwrap();
        for (index, texel) in decoded.bytes[..6 * 4 * 4].as_chunks::<4>().0.iter().enumerate() {
            let [x, y] = [index as i32 % 6, index as i32 / 6].map(|side| side * ENCODED_SCALE + ENCODED_SCALE / 2);
            let at = ((top + y) as usize * info.width as usize + x as usize) * 3;
            let actual = &rgb[at..at + 3];
            let expected = composite_over(*texel, ENCODED_BG);
            let is_near =
                (0..3).all(|channel| (f64::from(actual[channel]) - expected[channel]).abs() <= BLEND_TOLERANCE);
            assert!(
                is_near,
                "the screenshot holds {actual:?} at {x}, {} where {expected:?} belongs",
                top + y
            );
        }
    }
}

// Catches a screenshot that draws its page before the picture by path it fetches arrives, and one that leaves out the
// size the header of the whole file gives
#[test]
fn pipeline_c_a_screenshot_waits_for_the_pictures_by_path_of_its_page() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let file = build_dnl_jpeg();
    let size_word = parse_header(&file).unwrap().to_size_word();
    let (mut view, sent) = open_path_picture_view(&["/a.jpg"]);
    let (results, loads) = mpsc::channel();
    let ticket = sent.collect().pictures[0].0;
    let kind = NetEventKind::Call(build_picture_file(file));
    results.send(NetEvent { ticket, kind }).unwrap();
    let dir = env::temp_dir().join(format!("nak-pipeline-path-screenshot-{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    let settings = SettingsState::default();
    write_screenshot(
        &mut view,
        &mut base,
        &settings,
        &loads,
        ENCODED_PAGE,
        DEFAULT_SCALE_PERMILLE,
        &dir.join("path.png"),
    )
    .expect("the screenshot of the picture by path is written");
    let validated = base.has_validation();
    drop(base);
    fs::remove_dir_all(&dir).unwrap();
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
    assert_eq!(view.collect_picture_sizes(), [size_word]);
    assert!(!view.waits_for_network());
}

// Catches a window screenshot that draws again without end once a picture by path has its size from the prefix and
// its body does not arrive
#[test]
fn pipeline_c_a_window_screenshot_ends_with_a_picture_by_path_whose_body_does_not_arrive() {
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    let (view, sent) = open_path_picture_view(&["/a.png"]);
    let (results, loads) = mpsc::channel();
    let ticket = sent.collect().pictures[0].0;
    let kind = NetEventKind::PicturePrefix(PNG.to_vec());
    results.send(NetEvent { ticket, kind }).unwrap();
    drop(results);
    let dir = TempDir::create("pipeline-window-prefix-screenshot");
    let mut shell = Shell::new(view);
    shell.hold_for_picture();
    write_window_screenshot(
        &mut shell,
        &mut base,
        &loads,
        ENCODED_PAGE,
        DEFAULT_SCALE_PERMILLE,
        &dir.path.join("prefix.png"),
    )
    .expect("the window screenshot is written");
    drop(base);
    let size_word = parse_header(PNG).unwrap().to_size_word();
    assert_eq!(shell.active_view_mut().collect_picture_sizes(), [size_word]);
}

// Catches a screenshot of a folder that draws its page before the picture by path of its folder arrives, and a picture
// that does not draw the pixels of its file
#[test]
fn pipeline_c_a_screenshot_of_a_folder_draws_the_picture_files_of_the_folder() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    build_guests();
    let dir = TempDir::create("pipeline-folder-screenshot");
    let packed = nak_pack::pack(&read_guest_elf("pictures_by_path"), &TEST_KEY).expect("pack pictures_by_path");
    fs::write(dir.path.join("index.nak"), &packed.image).unwrap();
    let side = usize::from(FOLDER_PICTURE_SIDE);
    let rgba = FOLDER_PICTURE_RGBA.repeat(side * side);
    let picture = encode_png([FOLDER_PICTURE_SIDE; 2], &rgba);
    fs::write(dir.path.join("nak-mark-96.png"), picture).unwrap();
    let (results, loads) = mpsc::channel();
    let net = NetClient::new(results, WakeProxy::default());
    let mut view = View::open_local(&dir.path, ROOT_ROUTE, &net).expect("the folder opens");
    let png_path = dir.path.join("folder.png");
    let page = PageSize {
        width: 640,
        height: 480,
    };
    write_screenshot(
        &mut view,
        &mut base,
        &SettingsState::default(),
        &loads,
        page,
        DEFAULT_SCALE_PERMILLE,
        &png_path,
    )
    .expect("the screenshot of the folder is written");
    let validated = base.has_validation();
    drop(base);
    let decoder = png::Decoder::new(Cursor::new(fs::read(&png_path).unwrap()));
    let mut reader = decoder.read_info().expect("the PNG header reads");
    let mut rgb = vec![0; reader.output_buffer_size().expect("the image fits in memory")];
    reader.next_frame(&mut rgb).expect("the PNG decodes");
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
    let expected = composite_over(FOLDER_PICTURE_RGBA, 0);
    let is_picture_pixel = |pixel: &[u8; 3]| {
        (0..3).all(|channel| (f64::from(pixel[channel]) - expected[channel]).abs() <= BLEND_TOLERANCE)
    };
    let drawn = rgb
        .as_chunks::<3>()
        .0
        .iter()
        .filter(|pixel| is_picture_pixel(pixel))
        .count();
    assert!(
        drawn >= side * side,
        "the screenshot holds {drawn} pixels of the picture"
    );
    assert!(!view.waits_for_network());
}

// Catches guest paragraphs failing to wrap from the Frame Arena, links stuck on one line, inline code backgrounds stopping
// at the first line, and inline pictures misaligned from the baseline
#[test]
fn pipeline_c_screenshot_of_paragraph_wraps_link_and_places_inline_picture() {
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    build_guests();
    let dir = env::temp_dir().join(format!("nak-pipeline-paragraph-screenshot-{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    let guest = dir.join("paragraph.nak");
    let packed = nak_pack::pack(&read_guest_elf("paragraph"), &TEST_KEY).expect("pack the guest ELF");
    fs::write(&guest, packed.image).unwrap();
    let png_path = dir.join("paragraph.png");
    let mut view = View::open_file(&guest, ROOT_ROUTE, &build_idle_client()).expect("the guest opens");
    let page = PageSize {
        width: 450,
        height: 520,
    };
    write_screenshot(
        &mut view,
        &mut base,
        &SettingsState::default(),
        &mpsc::channel().1,
        page,
        DEFAULT_SCALE_PERMILLE,
        &png_path,
    )
    .expect("the screenshot of the paragraph is written");
    drop(base);
    let decoder = png::Decoder::new(Cursor::new(fs::read(&png_path).unwrap()));
    let mut reader = decoder.read_info().expect("the PNG header reads");
    let mut rgb = vec![0; reader.output_buffer_size().expect("the image fits in memory")];
    let info = reader.next_frame(&mut rgb).expect("the PNG decodes");
    fs::remove_dir_all(&dir).unwrap();
    let find_spans = |color: [u8; 3]| -> Vec<Option<Range<usize>>> {
        rgb.chunks_exact(info.width as usize * 3)
            .map(|row| {
                let is_color = |pixel: &[u8; 3]| *pixel == color;
                let first = row.as_chunks::<3>().0.iter().position(is_color)?;
                Some(first..row.as_chunks::<3>().0.iter().rposition(is_color)? + 1)
            })
            .collect()
    };
    // The code span inside the link starts near the end of one line and finishes at the start of the next line
    let code = find_spans(LINK_CODE_COLOR);
    let starts: Vec<usize> = code.iter().flatten().map(|span| span.start).collect();
    let [least, most] = [starts.iter().min(), starts.iter().max()].map(|start| *start.unwrap());
    assert!(most - least > 100, "the code starts at {least} and {most}");
    let first_rows = code.iter().flatten().filter(|span| span.start > least + 100).count();
    assert!(
        first_rows > 10 && starts.len() > 2 * first_rows - 4,
        "{first_rows} of {} rows",
        starts.len()
    );
    let picture: Vec<Range<usize>> = find_spans(INLINE_PICTURE_COLOR).into_iter().flatten().collect();
    assert_eq!(picture.len(), 20);
    assert!(
        picture
            .iter()
            .all(|span| span == &picture[0] && span.len() == 30 && span.start > 60)
    );
}

// Catches a scaled screenshot drawn at the logical size of its page, a guest that reads the device size as its viewport, and a
// page past 65535 device pixels on a side that reaches the GPU
#[test]
fn pipeline_c_a_screenshot_at_a_scale_holds_the_device_pixels_of_its_page() {
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    build_guests();
    let dir = env::temp_dir().join(format!("nak-pipeline-scaled-screenshot-{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    let hello = dir.join("hello.nak");
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack the guest ELF");
    fs::write(&hello, packed.image).unwrap();
    let settings = SettingsState::default();
    let page = PageSize {
        width: 1282,
        height: 800,
    };
    let png_path = dir.join("hello.png");
    let mut view = View::open_file(&hello, ROOT_ROUTE, &build_idle_client()).expect("hello opens");
    let loads = mpsc::channel().1;
    write_screenshot(&mut view, &mut base, &settings, &loads, page, 1250, &png_path)
        .expect("the scaled screenshot of hello is written");
    let context = view.read_guest_frame_context();
    let wide = PageSize {
        width: 60_000,
        height: 10,
    };
    let wide_path = dir.join("wide.png");
    let mut view = View::open_file(&hello, ROOT_ROUTE, &build_idle_client()).expect("hello opens");
    let refused = write_screenshot(&mut view, &mut base, &settings, &loads, wide, 1250, &wide_path);
    drop(base);
    let decoder = png::Decoder::new(Cursor::new(fs::read(&png_path).unwrap()));
    let info = decoder.read_info().expect("the PNG header reads").info().clone();
    let has_wide_png = wide_path.exists();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!([info.width, info.height], [1603, 1000]);
    assert_eq!(
        [context.viewport_width, context.viewport_height, context.scale_permille],
        [1283, 800, 1250]
    );
    assert!(refused.is_err() && !has_wide_png);
    assert_eq!(view.read_guest_frame_context().element_count, 0);
}

// Catches a PNG with red and blue swapped, with its sides or rows swapped, and a guest that stops on its first frame
// and still leaves an image behind
#[test]
fn pipeline_c_a_screenshot_of_hello_holds_its_button_in_rgb_order_and_a_guest_that_stops_leaves_no_file() {
    let requires_gpu = env::var_os(REQUIRE_GPU_VARIABLE).is_some();
    let Some(mut base) = open_test_gpu() else {
        return;
    };
    build_guests();
    let dir = env::temp_dir().join(format!("nak-pipeline-screenshot-{}", process::id()));
    fs::create_dir_all(&dir).unwrap();
    let hello = dir.join("hello.nak");
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).expect("pack the guest ELF");
    fs::write(&hello, packed.image).unwrap();
    let stopping = dir.join("stopping.nak");
    fs::write(&stopping, build_panic_image()).unwrap();
    let settings = SettingsState::default();

    let hello_png = dir.join("hello.png");
    let mut view = View::open_file(&hello, ROOT_ROUTE, &build_idle_client()).expect("hello opens");
    let scale_permille = DEFAULT_SCALE_PERMILLE;
    let loads = mpsc::channel().1;
    write_screenshot(
        &mut view,
        &mut base,
        &settings,
        &loads,
        SCREENSHOT_SIZE,
        scale_permille,
        &hello_png,
    )
    .expect("the screenshot of hello is written");
    let stopping_png = dir.join("stopping.png");
    let mut view = View::open_file(&stopping, ROOT_ROUTE, &build_idle_client()).expect("the stopping guest opens");
    let stopped = write_screenshot(
        &mut view,
        &mut base,
        &settings,
        &loads,
        SCREENSHOT_SIZE,
        scale_permille,
        &stopping_png,
    );
    let validated = base.has_validation();
    drop(base);

    let decoder = png::Decoder::new(Cursor::new(fs::read(&hello_png).unwrap()));
    let mut reader = decoder.read_info().expect("the PNG header reads");
    let mut rgb = vec![0; reader.output_buffer_size().expect("the image fits in memory")];
    let info = reader.next_frame(&mut rgb).expect("the PNG decodes");
    let has_stopping_png = stopping_png.exists();
    fs::remove_dir_all(&dir).unwrap();
    assert_eq!(
        [info.width, info.height],
        [SCREENSHOT_SIZE.width.into(), SCREENSHOT_SIZE.height.into()]
    );
    assert_eq!(info.color_type, png::ColorType::Rgb);
    let button_center = [
        GREETING_ORIGIN_PX + HELLO_BUTTON_SIZE[0] / 2,
        GREETING_ORIGIN_PX
            + HostFonts::new().metrics.find_size(GREETING_FONT_PX).line_height()
            + HELLO_GAP_PX
            + HELLO_BUTTON_SIZE[1] / 2,
    ];
    let index = (button_center[1] as usize * info.width as usize + button_center[0] as usize) * RGB_BYTES;
    let at_button = &rgb[index..index + RGB_BYTES];
    assert!(
        at_button
            .iter()
            .zip(HELLO_BUTTON_RGB)
            .all(|(&actual, expected)| actual.abs_diff(expected) <= CHANNEL_TOLERANCE),
        "the button center is {at_button:?}"
    );
    let message = stopped.expect_err("a guest that stops on its first frame fails the screenshot");
    assert!(message.contains("stopping.nak"), "{message}");
    assert!(!has_stopping_png, "a guest that stops leaves no image");
    if validated {
        assert_eq!(read_validation_message_count(), 0);
    } else {
        assert!(!requires_gpu, "the validation layer is missing");
        eprintln!("validation skipped");
    }
}

// Catches rustc, LLVM, nak-ui or nak-sdk changes that add instructions to the frames of the dashboard and to each element
// of the showcase, whose frame grows with each card it gets
#[test]
fn dashboard_and_showcase_frames_stay_under_their_instruction_ceilings() {
    let context = FrameContext {
        viewport_width: 1280,
        viewport_height: 800,
        scale_permille: DEFAULT_SCALE_PERMILLE,
        ..FrameContext::default()
    };
    let mut dashboard = create_interpreted_instance("dashboard");
    let plain = count_instructions(&mut dashboard, context);
    let virtual_click = FrameContext {
        clicked_id: nak_ui::id("virtual"),
        ..context
    };
    count_instructions(&mut dashboard, virtual_click);
    let virtual_grid = count_instructions(&mut dashboard, context);
    let masonry_click = FrameContext {
        clicked_id: nak_ui::id("masonry"),
        ..context
    };
    count_instructions(&mut dashboard, masonry_click);
    let virtual_masonry = count_instructions(&mut dashboard, context);
    let mut showcase = create_interpreted_instance("showcase");
    let per_element = count_instructions(&mut showcase, context) / showcase.view().read_frame_context().element_count;
    assert!(
        per_element <= SHOWCASE_ELEMENT_INSTRUCTION_CEILING,
        "the showcase frame ran {per_element} instructions per element, over its ceiling of {SHOWCASE_ELEMENT_INSTRUCTION_CEILING}"
    );
    for (frame, instructions, ceiling) in [
        ("dashboard", plain, DASHBOARD_INSTRUCTION_CEILING),
        ("virtual grid", virtual_grid, VIRTUAL_GRID_INSTRUCTION_CEILING),
        ("virtual masonry", virtual_masonry, VIRTUAL_MASONRY_INSTRUCTION_CEILING),
    ] {
        assert!(
            instructions <= ceiling,
            "the {frame} frame ran {instructions} instructions, over its ceiling of {ceiling}"
        );
    }
}

// Catches plain Rust helpers that cost more per element than the same cards written inline, such as a helper that leaves
// `Ui` on the stack. The two versions are two binaries, so one of them cannot slow the other down
#[test]
fn plain_rust_helpers_cost_at_most_five_percent_over_the_same_cards_written_inline() {
    let context = FrameContext {
        viewport_width: 1280,
        viewport_height: 800,
        scale_permille: DEFAULT_SCALE_PERMILLE,
        ..FrameContext::default()
    };
    let [inline, helpers] = ["plain_rust_inline", "plain_rust_helpers"].map(|name| {
        let mut instance = create_interpreted_instance(name);
        let mut solver = LayoutSolver::new();
        let instructions = count_instructions(&mut instance, context);
        solver
            .capture_and_validate_pass0(
                &instance.view(),
                [context.viewport_width, context.viewport_height],
                &mut EncodedImages::default(),
            )
            .expect("the frame passes Pass 0");
        (instructions, solver.elements().len())
    });
    assert_eq!(helpers.1, inline.1);
    assert!(
        u64::from(helpers.0) * 100 <= u64::from(inline.0) * (100 + HELPERS_OVERHEAD_PERCENT),
        "the helpers ran {} instructions against {} inline",
        helpers.0,
        inline.0
    );
}

// Catches a `nak_main!` that hashes the name of the package, which gives every binary of one crate one app_id and so
// one version floor in the pin store of a client
#[test]
fn the_two_binaries_of_one_guest_crate_carry_two_app_ids() {
    build_guests();
    let [inline, helpers] = ["plain_rust_inline", "plain_rust_helpers"].map(|name| {
        let packed = nak_pack::pack(&read_guest_elf(name), &TEST_KEY).expect("pack the guest ELF");
        bytemuck::pod_read_unaligned::<NakHeader>(&packed.image[..HEADER_BYTES]).app_id
    });
    assert_ne!(inline, helpers);
}

// Catches a packed word of `write_element` that moves the radius, the border width or the shadow of an element
#[test]
fn a_showcase_banner_reaches_pass0_with_its_radius_border_and_shadow() {
    let mut instance = create_guest_instance("showcase");
    let mut solver = LayoutSolver::new();
    let context = FrameContext {
        viewport_width: SHOWCASE_VIEW_W,
        viewport_height: SHOWCASE_VIEW_H,
        clicked_id: nak_ui::id("warning_toggle"),
        ..FrameContext::default()
    };
    render_frame(&mut instance, &mut solver, context);
    let banner = solver.elements()[find_element(&solver, SHOWCASE_BANNER_ID)];
    let style = [
        banner.corner_radius,
        u16::from(banner.border_width),
        u16::from(banner.shadow_blur),
    ];
    assert_eq!(style, [8, 1, 8]);
}

fn composite_over(texel: [u8; 4], bg_color: u32) -> [f64; 3] {
    let background = bg_color.to_be_bytes();
    let behind = 1.0 - f64::from(texel[3]) / 255.0;
    [0, 1, 2].map(|channel| f64::from(texel[channel]) + f64::from(background[channel]) * behind)
}

fn write_folder_site(dir: &Path, index: &[u8]) {
    fs::write(dir.join("index.nak"), index).unwrap();
    fs::write(dir.join("hello.txt"), FOLDER_HELLO).unwrap();
    fs::create_dir_all(dir.join("notes")).unwrap();
    fs::write(dir.join("notes").join("day.txt"), FOLDER_DAY).unwrap();
    fs::write(dir.join("secret.key"), [7; 32]).unwrap();
    fs::write(dir.join(".env"), "TOKEN=1").unwrap();
    let feed: Vec<u8> = (0..FOLDER_FEED_BYTES).map(|at| at as u8).collect();
    fs::write(dir.join("feed.bin"), feed).unwrap();
    fs::write(dir.join("mark.png"), PNG).unwrap();
}

fn build_folder_viewport() -> FrameContext {
    FrameContext {
        viewport_width: VIEW_W,
        viewport_height: VIEW_H,
        ..FrameContext::default()
    }
}

// A folder served with `indexed_assets` packed over its files, then three of them changed on disk with their lengths kept
struct IndexedSite {
    dir: TempDir,
    index: Vec<u8>,
    picture_size: [i32; 2],
    world_len: usize,
}

impl IndexedSite {
    /// `fillers` entries of paths the folder does not hold go into the index beside its files.
    fn create(label: &str, fillers: usize) -> Self {
        let dir = TempDir::create(label);
        let world: Vec<u8> = (0..STATIC_STREAM_BYTES).map(|at| (at * 7 + at / 251) as u8).collect();
        fs::create_dir_all(dir.path.join("photos")).expect("create the photos folder");
        fs::create_dir_all(dir.path.join("data")).expect("create the data folder");
        let files: [(&str, &[u8]); 6] = [
            ("photos/a.png", PNG),
            ("photos/b.png", PNG),
            ("data/note.txt", INDEXED_NOTE.as_bytes()),
            ("data/stale.txt", b"stale one"),
            ("data/world.bin", &world),
            ("data/stale.bin", &world),
        ];
        for (path, bytes) in files {
            fs::write(dir.path.join(path), bytes).expect("write a file of the folder");
        }
        let index = build_folder_index(&dir.path).expect("index the folder");
        let filler_paths: Vec<String> = (0..fillers).map(|at| format!("/fill/{at:07}.bin")).collect();
        let fillers = filler_paths.iter().map(|path| AssetEntry {
            path,
            len: 1,
            sha256: [0; 32],
            size: [0; 2],
        });
        let entries: Vec<AssetEntry<'_>> = AssetIndex::parse(&index)
            .expect("the index parses")
            .entries()
            .chain(fillers)
            .collect();
        let index = encode_asset_index(&entries).expect("encode the index with its fillers");
        let options = PackOptions {
            asset_index: Some(&index),
            ..PackOptions::default()
        };
        let packed = nak_pack::pack_with_options(&read_guest_elf("indexed_assets"), &TEST_KEY, options)
            .expect("pack indexed_assets");
        fs::write(dir.path.join("index.nak"), &packed.image).expect("write index.nak");
        fs::write(dir.path.join("index.nakidx"), &index).expect("write index.nakidx");
        let mut changed_png = PNG.to_vec();
        let data_at = (changed_png.windows(4).position(|chunk| chunk == b"IDAT")).expect("the PNG holds IDAT") + 6;
        changed_png[data_at] ^= 0xFF;
        let mut changed_world = world.clone();
        *changed_world.last_mut().expect("the file holds bytes") ^= 1;
        let changed: [(&str, &[u8]); 3] = [
            ("photos/b.png", &changed_png),
            ("data/stale.txt", b"stale two"),
            ("data/stale.bin", &changed_world),
        ];
        for (path, bytes) in changed {
            fs::write(dir.path.join(path), bytes).expect("change a file of the folder");
        }
        let size_word = parse_header(PNG).expect("the PNG reads").to_size_word();
        Self {
            dir,
            index,
            picture_size: [size_word & 0xFFFF, size_word >> 16].map(|side| side as i32),
            world_len: world.len(),
        }
    }

    /// The answer of the index and the first `count` other answers of `view`, in the order they arrive. An answer of an
    /// instance that a failure stopped is left out.
    fn collect_index_and_answers(
        &self,
        view: &View,
        loads: &mpsc::Receiver<NetEvent>,
        count: usize,
    ) -> (u64, CallResult, Vec<(u64, CallResult)>) {
        let mut index = None;
        let mut answers = Vec::new();
        while index.is_none() || answers.len() < count {
            let result = (loads.recv_timeout(LOAD_WAIT)).expect("the network thread answers a call");
            let NetEventKind::Call(call) = result.kind else {
                panic!("a call ends with the result of a call");
            };
            if !view.holds_load_ticket(result.ticket) {
                continue;
            }
            if call.body == self.index {
                index = Some((result.ticket, call));
            } else {
                answers.push((result.ticket, call));
            }
        }
        let (ticket, answer) = index.expect("the index arrived");
        (ticket, answer, answers)
    }
}

fn build_indexed_viewport() -> FrameContext {
    FrameContext {
        viewport_width: INDEXED_VIEW[0],
        viewport_height: INDEXED_VIEW[1],
        ..FrameContext::default()
    }
}

/// Renders the guest of `view` with the answers of `loads` and the headers of its pictures until `is_done` holds and
/// its requests and pictures have all ended.
fn drive_folder_guest(view: &mut View, loads: &mpsc::Receiver<NetEvent>, is_done: impl Fn(&View) -> bool) {
    let viewport = build_folder_viewport();
    view.render(viewport, &mut FrameTimings::default());
    loop {
        solve_folder_view(view);
        view.start_picture_fetches(Instant::now(), true);
        if is_done(view) && !view.waits_for_network() {
            return;
        }
        let event = loads.recv_timeout(LOAD_WAIT).expect("the folder or the server answers");
        match event.kind {
            NetEventKind::Call(call) => {
                view.complete_call(event.ticket, call);
            }
            NetEventKind::PicturePrefix(prefix) => {
                view.complete_picture_prefix(event.ticket, &prefix);
            }
            _ => {}
        }
        for job in view.take_path_headers(usize::MAX) {
            view.accept_path_header(job.id, CopyHeader::read(job.copy_serial, &job.bytes));
        }
        view.render(viewport, &mut FrameTimings::default());
    }
}

fn solve_folder_view(view: &mut View) {
    let view_rect = ClipRect::from_viewport(0, 0, i32::from(VIEW_W), i32::from(VIEW_H));
    let mut primitives = [GpuPrimitive::default(); 64];
    view.solve(view_rect, -1, -1, &mut HostFonts::new(), &mut primitives);
}

/// Runs the guest of `site` until its streams ended and its pictures arrived from the size of the index. The files changed
/// after the pack reach the guest as integrity errors and draw as the broken image, and the View keeps running.
fn check_changed_files(view: &mut View, loads: &mpsc::Receiver<NetEvent>, site: &IndexedSite) {
    let size = site.picture_size;
    assert_eq!(solve_and_place_pictures(view), [size, size]);
    view.start_picture_fetches(Instant::now(), true);
    assert!(view.has_picture_fetches());
    let world_text = format!("world {} ended", site.world_len);
    let is_settled = |view: &View| {
        has_element_text(view, INDEXED_NOTE)
            && has_element_text(view, "stale note file differs from its signed hash")
            && has_element_text(view, &world_text)
            && (0..view.solver().elements().len()).any(|index| {
                let text = view.solver().element_text(index);
                text.starts_with("stale world ") && text.ends_with(" file differs from its signed hash")
            })
            && !view.has_picture_fetches()
    };
    while !is_settled(view) {
        let result = (loads.recv_timeout(LOAD_WAIT)).expect("the origin answers a call");
        match result.kind {
            NetEventKind::Call(call) => {
                view.complete_call(result.ticket, call);
            }
            NetEventKind::PicturePrefix(prefix) => {
                view.complete_picture_prefix(result.ticket, &prefix);
            }
            _ => panic!("a call ends with the result of a call"),
        }
        for job in view.take_path_headers(usize::MAX) {
            view.accept_path_header(job.id, CopyHeader::read(job.copy_serial, &job.bytes));
        }
        view.render(build_indexed_viewport(), &mut FrameTimings::default());
    }
    assert_eq!(solve_and_place_pictures(view), [size, [0, 0]]);
    let rows = view.guest().expect("a guest runs").requests().rows();
    let changed = (rows.iter().find(|row| row.path == "/photos/b.png?v=2")).expect("the changed picture is logged");
    assert_eq!(
        (changed.op, changed.outcome, changed.code),
        (PICTURE_ROW_OP, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_INTEGRITY)
    );
    view.render(build_indexed_viewport(), &mut FrameTimings::default());
    assert!(view.is_running());
    assert!(has_element_text(view, INDEXED_NOTE));
}

/// An answer of the index that the network thread hashed, with other bytes than the image signs.
fn build_hashed_answer(body: Vec<u8>) -> CallResult {
    CallResult {
        sha256: Some(Sha256::digest(&body).into()),
        ..build_picture_file(body)
    }
}

fn has_element_text(view: &View, text: &str) -> bool {
    let solver = view.solver();
    (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
}

fn collect_request_rows(view: &View, keeps: impl Fn(&&RequestRow) -> bool) -> Vec<(u16, String, u8, u32, u64)> {
    let rows = view.guest().expect("a guest runs").requests().rows();
    let mut kept: Vec<_> = (rows.iter().filter(keeps))
        .map(|row| (row.op, row.path.clone(), row.outcome, row.code, row.bytes))
        .collect();
    kept.sort();
    kept
}

// The placement asks for the decodes of the pictures it draws, whose files `View::start_picture_fetches` then fetches
fn solve_and_place_pictures(view: &mut View) -> Vec<[i32; 2]> {
    let view_rect = ClipRect::from_viewport(0, 0, i32::from(INDEXED_VIEW[0]), i32::from(INDEXED_VIEW[1]));
    let mut primitives = [GpuPrimitive::default(); 32];
    view.solve(view_rect, -1, -1, &mut HostFonts::new(), &mut primitives);
    view.place_images(&mut build_image_table(), &mut [], &mut primitives);
    let solver = view.solver();
    (0..solver.elements().len())
        .filter(|&index| solver.elements()[index].layout_flags & LEAF_KIND_MASK == PIXELS_LEAF)
        .map(|index| solver.node_rect(index))
        .map(|rect| [rect.w, rect.h])
        .collect()
}

mod one_file;
