use std::env;
use std::fs;
use std::mem::offset_of;
use std::ops::Range;
use std::path::Path;
use std::process;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use super::*;
use crate::bundle::BundleApp;
use crate::data_dir::tests::TempDir;
use crate::encoded_images::tests::{PNG, build_dnl_jpeg, encode_png};
use crate::encoded_images::{BrokenImage, EncodedId, EncodedPicture, IMAGE_CLOCK, parse_header};
use crate::glyphs::HostFonts;
use crate::gpu_primitive::{PRIM_KIND_GLYPH_GRAY, PRIM_KIND_IMAGE};
use crate::layout::tests::{
    PATH_RECORD, SCROLLED_LIST, TestArena, VIRTUAL_BOX, VIRTUAL_LIST_H, VIRTUAL_PAGE, VIRTUAL_ROW_ESTIMATE,
    VIRTUAL_ROW_ID_NAME, VirtualGuest, build_list_frame, build_path_picture, capture_host_frame, collect_dot_colors,
    find_anchor, find_element, find_last_row_gap, has_cut_line,
};
use crate::layout::{GlyphBitmaps, NodeRect, PIXELS_LEAF, TEXT_INPUT_LEAF, TextPos, takes_pointer};
use crate::net::test_support::{
    LocalServer, SentCommands, build_idle_client, build_recording_client, connect_client, wait_for_event,
};
use crate::net::{
    CatalogLink, Fetched, FetchedApp, FetchedCatalog, KeySource, LoadTimings, NetEvent, NetEventKind, PublisherChain,
    RemoteLoad, Transports, WakeProxy,
};
use crate::pages::{CatalogRow, HostPage, PinFailureAction, find_pin_failure_action, pick_key_colors};
use crate::pins::tests::{KEY_A, PINNED_SECS, build_memory_pins, open_store, record};
use crate::pins::{PINS_FILE_NAME, PinStoreError};
use crate::pipeline::{build_guests, filter_primitives, read_guest_elf};
use crate::renderer::MAX_KEPT_BYTES;
use crate::sandbox::MAX_FRAME_INSTRUCTIONS;
use crate::sandbox::test_support::{
    DATA_PICTURE, JALR, RA, RODATA_PICTURE, T0, TEST_KEY, UNIMP, add_sym_hash, build_blinking_picture_frame_image,
    build_ext_frame_image, build_false_viewport_frame_image, build_holding_frame_image, build_overlapping_frame_image,
    build_panic_image, build_panic_lines_image, build_picture_frame_image, build_ranged_frame_image, build_request,
    build_requesting_frame_image, build_rescaling_frame_image, build_rotated_key, build_static_frame_image,
    build_stepping_requesting_frame_image, build_timed_redraw_image, build_waking_frame_image, counted_loop_image,
    counted_output_loop_image, i, j, li, resign, resign_with, rotate_image, set_heap_size, sign_code,
};
use crate::scroll::{ScrollOffset, Scrollbar, TOP_FRAGMENT_ID, VERTICAL, calculate_glide_start};
use bytemuck::Pod;
use nak_abi::element::{
    CONTAINER_COL, CONTAINER_ROW, LAYOUT_OPTIONAL, LAYOUT_SCROLL_X, LAYOUT_SCROLL_Y, LAYOUT_STICK_TO_BOTTOM,
    LAYOUT_TEXT_WRAP, LEAF_KIND_MASK, ROLE_LINK, UiElement,
};
use nak_abi::encode_pubkey_hex;
use nak_abi::frame::{
    FRAME_INPUT_ROUTE_CHANGED, FRAME_INPUT_TEXT_SUBMITTED, FRAME_OUTPUT_ACTIVE_BITS, FRAME_OUTPUT_HOLD,
};
use nak_abi::nak_file::{ARENA_CODE_OFFSET, SectionLayout};
use nak_abi::queue::{
    CQE_MORE, CQE_OUTCOME_CANCELLED, CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR, Cqe, MAX_OPEN_STREAMS,
    MAX_WAITING_CQES, OP_ACTION, OP_CANCEL, OP_LOG_ERROR, OP_LOG_INFO, OP_QUERY, OP_STREAM_OPEN, OP_STREAM_READ,
};
use nak_abi::wire::{TRANSPORT_ERR_INVALID_ARG, TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_TOO_MANY_OPS};
use nak_pack::PublisherKeyFile;
use nak_ui::{Style, Variant, item_id, item_index, option_id};
use winit::event::Ime;

pub(crate) const PUBLIC_ADDRESS: &str = "nak://example.org/app";
const ROUTED_ADDRESS: &str = "nak://example.org/doom/level?x=1#y";
const ROUTED_GUEST_ROUTE: &str = "/level?x=1#y";
const FAR_PAGE_BOXES: usize = 1300;
const FOCUS_NEAR: u64 = nak_ui::id("focus_near");
const FOCUS_FAR: u64 = nak_ui::id("focus_far");
const CACHE_VIEW_W: u16 = 800;
const CACHE_VIEW_H: u16 = 300;
const CACHE_NARROW_VIEW_W: u16 = 560;
const CACHE_PRIMITIVES: usize = 8192;
const CACHE_IDLE_FRAMES: usize = 5;
const CACHE_SCROLL_Y: i32 = 240;
const LIST_BUTTON: u64 = nak_ui::id("list_button");
const BAR_BUTTON: u64 = nak_ui::id("bar_button");
const SECTION_BUTTON_ID_NAME: &str = "section_button";
const LIST_SCROLL_BAR: Scrollbar = Scrollbar::vertical(SCROLLED_LIST);
const VIRTUAL_BAR: Scrollbar = Scrollbar::vertical(VIRTUAL_BOX);
const VIRTUAL_PAGE_BAR: Scrollbar = Scrollbar::vertical(VIRTUAL_PAGE);
const VIRTUAL_SETTLE_STEPS: usize = 256;
const STUCK_LIST_FLAGS: u32 = LAYOUT_SCROLL_Y | LAYOUT_STICK_TO_BOTTOM;
const ANCHORED_PAGE: u64 = nak_ui::id("anchored_page");
const PAGE_SCROLL_BAR: Scrollbar = Scrollbar::vertical(ANCHORED_PAGE);
const GLIDE_BOX_ID_NAME: &str = "glide_box";
const GLIDE_BOX_H: i32 = 100;
const GLIDE_BOXES: u32 = 100;
const ANCHORED_ROW_ID_NAME: &str = "anchored_row";
const ANCHORED_ROW: u32 = 14;
const SCROLLED_ROWS: usize = 20;
const EDGE_VIEW_HEIGHTS: Range<i32> = 400..440;
const SOLVE_STAGING_BYTES: usize = 64 * 1024;
const TEST_IMAGE_SLOTS: u32 = 64;
const TEST_MAX_IMAGE_SIDE: u32 = 16_384;
const FLIP_PAGE_BYTES: u32 = 64 * 1024;
const SMALL_PAGE_BYTES: u32 = 4096;
const NO_POINTER: [i32; 2] = [-1, -1];
const REDRAW_AT_US: u64 = 2_500;
const LAST_CHUNK_STREAM: u32 = 1;
const CLOSED_STREAM: u32 = 2;
// The counted loop runs two instructions per iteration, so a frame of these runs 1.5 times the hot threshold
const LOOP_ITERATIONS: u32 = HOT_FRAME_INSTRUCTIONS / 4 * 3;
const FULL_BUDGET_ITERATIONS: u32 = MAX_FRAME_INSTRUCTIONS / 2 - 100;
const RUNAWAY_LOOP_ITERATIONS: u32 = MAX_FRAME_INSTRUCTIONS / 2;
const LICENSES_VIEW_H: i32 = 200;
const THUMB_SHIFT_PX: i32 = 10;
const OTHER_KEY: [u8; 32] = [0x11; 32];
const MARK_DEADLINE: Duration = Duration::from_millis(1);
const SPLICE_FIELD: u64 = 7;
const SPLICE_CAPACITY: usize = 32;
const FIRST_WAKE_US: u64 = 2_000_000;
const HIDDEN_WAKE_US: u64 = 7_500_000;
const HIDDEN_RUN_US: u64 = 2_300_000;
const HOLD_AT_US: u64 = 1_000_000;
const HELD_WAKE_US: u64 = 5_000_000;
const WALL_CLOCK_MS: u64 = 1_800_000_000_000;
const CUT_PICTURE_SIDE: u16 = 16;
const PICTURE_VIEW: ClipRect = ClipRect::from_viewport(0, 0, 400, 300);
const GALLERY_PICTURES: usize = 9;
const TURNED_PHOTO: &str = "../guests/showcase/assets/photo-3-exif-turn.jpg";
const TURNED_PHOTO_SIZE: [u32; 2] = [1372, 1920];
const GALLERY_ASSETS: &str = "../guests/showcase/assets";
const GALLERY_PHOTOS: [&str; 7] = [
    "photo-1.jpg",
    "photo-2.jpg",
    "photo-3-exif-turn.jpg",
    "photo-4.jpg",
    "photo-5.jpg",
    "photo-6.webp",
    "photo-7.jpg",
];
const PORTRAIT_PHOTO_SIZE: [i64; 2] = [1277, 1920];
const GALLERY_VIEW: [u16; 2] = [1280, 700];
const GALLERY_STAGING_BYTES: usize = 4 << 20;
const GALLERY_SETTLE_FRAMES: u64 = 64;
const SHOWCASE_SECTION_ID_NAME: &str = "section";
const VIEWER: u64 = nak_ui::id("viewer");
const PHOTO_PREVIOUS: u64 = nak_ui::id("photo_previous");
const PHOTO_NEXT: u64 = nak_ui::id("photo_next");
const THUMBNAIL_ID_NAME: &str = "thumbnail";
const TALLER_GALLERY_VIEW: [u16; 2] = [1280, 900];
const SELECTED_BORDER: u8 = 2;
const SLOT_BITS: u32 = 0x00FF_FFFF;
const CATALOG_ADDRESS: &str = "nak://example.org/";
const CATALOG_VIEW: ClipRect = ClipRect::from_viewport(0, 0, 1280, 700);
const WRITTEN_ROWS_BOUND: usize = 100;

/// An event of the input region of the last frame of a guest with the text it points at, as a test reads it back.
pub(crate) struct SentEvent {
    pub(crate) event: nak_abi::event::InputEvent,
    pub(crate) text: String,
}

/// The `TextSplice` of the input region of the last frame of a guest with the text it inserts, as a test reads it back.
pub(crate) struct SentSplice {
    pub(crate) splice: TextSplice,
    pub(crate) inserted: String,
}

pub(crate) fn create_test_instance(image: &[u8], static_title: Option<String>, verify_us: f64) -> CreatedInstance {
    let mut created = create_instance(image, None).unwrap();
    created.static_title = static_title;
    created.verify_us = verify_us;
    created
}

pub(crate) fn build_fetched_app(publisher: [u8; 32], slug: &str) -> FetchedApp {
    let publisher = PublisherIdentity::unrotated(publisher);
    build_fetched_image(counted_loop_image(1), publisher, slug)
}

/// The answer of a server of the rotated `key` with an app it signed.
pub(crate) fn build_rotated_app(key: &PublisherKeyFile) -> Fetched {
    let image = rotate_image(&counted_loop_image(1), key);
    Fetched::App(build_fetched_image(image, key.identity, "app"))
}

pub(crate) fn build_fetched_image(body: Vec<u8>, publisher: PublisherIdentity, slug: &str) -> FetchedApp {
    FetchedApp {
        body,
        publisher,
        sent_early: false,
        has_route_payload: false,
        was_tcp: false,
        load: RemoteLoad {
            slug: slug.to_owned(),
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
    }
}

pub(crate) fn build_fetched(publisher: [u8; 32], slug: &str) -> Fetched {
    Fetched::App(build_fetched_app(publisher, slug))
}

pub(crate) fn parse_public_remote() -> RemoteAddress {
    RemoteAddress::parse(PUBLIC_ADDRESS).unwrap()
}

pub(crate) fn parse_public_remote_with_key(key: &[u8; 32]) -> RemoteAddress {
    let hex = nak_pack::format_pubkey_hex(key);
    RemoteAddress::parse(&format!("{PUBLIC_ADDRESS}?nak-key={hex}")).unwrap()
}

pub(crate) fn build_catalog_apps(count: usize) -> Vec<CatalogLink> {
    (0..count)
        .map(|at| {
            let slug = format!("app{at:05}");
            let description = format!("The description of app {at}");
            CatalogLink::new(slug, format!("App {at}"), description, 2048)
        })
        .collect()
}

pub(crate) fn open_catalog_view(address: &str, apps: Vec<CatalogLink>, pins: &mut PinStore) -> View {
    let remote = RemoteAddress::parse(address).unwrap();
    let mut view = View::open_remote(remote, &build_idle_client(), pins);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let catalog = FetchedCatalog {
        apps,
        hidden_apps: 0,
        publisher: PublisherChain::from_chain(publisher, None),
    };
    assert!(view.complete_load(Ok(Fetched::Catalog(catalog)), pins, false));
    view.build_page(&SettingsState::default());
    view
}

pub(crate) fn count_catalog_links(view: &View) -> usize {
    let elements = view.solver().elements();
    elements.iter().filter(|element| element.role == ROLE_LINK).count()
}

/// An idle client whose results the row reads, so an empty channel proves that a command did not leave.
pub(crate) fn build_counting_client() -> (NetClient, Receiver<NetEvent>) {
    let (results, loads) = mpsc::channel();
    (NetClient::idle(results, WakeProxy::default()), loads)
}

pub(crate) fn find_pin_failure_button(view: &View, action: PinFailureAction) -> Option<u64> {
    (view.solver.elements().iter())
        .map(|element| element.id)
        .find(|&id| find_pin_failure_action(id) == Some(action))
}

pub(crate) fn has_page_text(view: &View, text: &str) -> bool {
    (0..view.solver.elements().len()).any(|index| view.solver.element_text(index).contains(text))
}

pub(crate) fn build_image_table() -> ImageTable {
    ImageTable::new(TEST_IMAGE_SLOTS, TEST_MAX_IMAGE_SIDE, MAX_KEPT_BYTES)
}

pub(crate) fn read_pod_array<T: Pod>(bytes: &[u8]) -> Vec<T> {
    (bytes.chunks_exact(size_of::<T>()))
        .map(bytemuck::pod_read_unaligned)
        .collect()
}

pub(crate) fn build_hidden_job() -> RenderJob {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let mut view = open_image(build_static_frame_image(&[root], ""));
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.set_hidden(true);
    view.dispatch_hidden_render(0, 0)
        .expect("a hidden View of a running guest hands out its job")
}

impl View {
    /// Whether the guest of this View waits for a symbol table it asked a server for.
    pub(crate) fn is_fetching_symbols(&self) -> bool {
        matches!(
            &self.source,
            ViewSource::Guest(guest) if matches!(guest.fault_symbol, FaultSymbol::LookingUp { .. })
        )
    }

    /// Whether a picture by path of the guest has a fetch on the network thread or one that waits for its retry.
    pub(crate) fn has_picture_fetches(&self) -> bool {
        matches!(&self.source, ViewSource::Guest(guest) if guest.paths.has_fetches())
    }

    /// Scrolls the root to `offset` inside the range of its last solve, as a drag of its thumb would.
    pub(crate) fn scroll_root_to(&mut self, offset: i32) {
        let bar = self.find_root_bar(VERTICAL).expect("the root scrolls");
        self.input.scrolls.scroll_to(bar, offset);
    }

    pub(crate) fn scroll_root_to_element(&mut self, id: u64) {
        let elements = self.solver.elements();
        let index = elements.iter().position(|element| element.id == id);
        let y = self.solver.node_rect(index.expect("the frame shows the element")).y;
        self.scroll_root_to(y);
    }

    pub(crate) fn scroll_target(&self) -> Option<&ScrollTarget> {
        self.input.scrolls.target()
    }

    pub(crate) fn scroll_page_frame_to(&mut self, offset: i32) {
        write_anchored_page(self, 0, &[40; 20], Style::new().scroll_y());
        solve_list_view(self, ClipRect::from_viewport(0, 0, 800, 600));
        self.input.scrolls.scroll_to(PAGE_SCROLL_BAR, offset);
    }

    pub(crate) fn leave_through_failure_page(
        &mut self,
        failed: RemoteAddress,
        app: RemoteAddress,
        net: &NetClient,
        pins: &mut PinStore,
    ) {
        let error = LoadError::Protocol("refused".to_owned());
        let page = Self::from_failed_load(GuestAddress::Remote(failed), error);
        self.replace(page, HistoryWrite::Push);
        let leave = LoadRequest {
            remote: app,
            write: HistoryWrite::Leave,
            keeps_same_app: false,
            typed_host: None,
        };
        assert!(self.start_load(leave, net, pins));
    }

    pub(crate) fn scroll_root_by(&mut self, delta_px: i32) -> bool {
        let bar = self.find_root_bar(VERTICAL).expect("the root scrolls");
        self.scroll_by(bar, delta_px)
    }

    pub(crate) fn calculate_root_max_scroll(&self) -> i32 {
        self.find_root_bar(VERTICAL)
            .map_or(0, |bar| self.calculate_max_scroll(bar))
    }

    pub(crate) fn calculate_root_page_step(&self) -> i32 {
        self.find_root_bar(VERTICAL)
            .map_or(0, |bar| self.calculate_page_step_px(bar))
    }

    /// The offset the glide of the root comes to rest at.
    pub(crate) fn calculate_root_destination(&self) -> i32 {
        let bar = self.find_root_bar(VERTICAL);
        bar.map_or(0, |bar| self.input.scrolls.calculate_glide_destination(bar))
    }

    pub(crate) fn read_root_scroll(&self) -> i32 {
        let bar = self.find_root_bar(VERTICAL);
        bar.map_or(0, |bar| self.input.scrolls.find_offset(bar.id)[VERTICAL])
    }

    pub(crate) fn rewind_solve_cache_to_first_idle_frame(&mut self) {
        self.solve_cache.idle_frames = 1;
    }

    pub(crate) fn is_copying_kept_solve(&self) -> bool {
        self.solve_cache.idle_frames == COPY_IDLE_FRAMES
    }

    pub(crate) fn throttle(&mut self) {
        self.state = ViewState::Throttled;
    }

    /// The hot frames in a row that count toward the throttle, or `None` for a View that does not run.
    pub(crate) fn count_hot_frames(&self) -> Option<u32> {
        match &self.state {
            ViewState::Running { hot_frames } => Some(hot_frames.map_or(0, |hot| hot.count)),
            _ => None,
        }
    }

    pub(crate) fn hold_until_released(&mut self) {
        let ViewSource::Guest(guest) = &mut self.source else {
            panic!("the View runs a guest");
        };
        guest.hold = FrameHold::Holding { until_us: u64::MAX };
    }

    pub(crate) fn raise_hover_wake(&mut self) {
        self.output_flags |= FRAME_OUTPUT_HOVER_WAKE;
    }

    pub(crate) fn is_fetching_symbol_table(&self) -> bool {
        matches!(
            self.guest().map(|guest| &guest.fault_symbol),
            Some(FaultSymbol::LookingUp { .. })
        )
    }

    pub(crate) fn render(&mut self, context: FrameContext, timings: &mut FrameTimings) {
        self.render_without_hold(context, false, &SettingsState::default(), timings);
    }

    pub(crate) fn collect_picture_sizes(&self) -> Vec<u32> {
        let pictures = self.solver.encoded_pictures();
        pictures.iter().map(|picture| picture.size_word).collect()
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn set_avg_job_us(&mut self, avg_job_us: f64) {
        self.avg_job_us = avg_job_us;
    }

    pub(crate) fn find_encoded_picture(&self) -> EncodedPicture {
        self.solver.encoded_pictures()[0]
    }

    pub(crate) fn read_guest_frame_context(&self) -> FrameContext {
        self.guest_instance().view().read_frame_context()
    }

    pub(crate) fn read_guest_heap(&self) -> Vec<u8> {
        let arena = self.guest_instance().view();
        let context = arena.read_frame_context();
        let heap = arena.slice(context.heap_offset, context.heap_size, 0);
        heap.unwrap_or_default().to_vec()
    }

    pub(crate) fn read_guest_alt(&self, index: usize) -> String {
        let [offset, len] = self.solver().find_alt(index);
        String::from_utf8(self.read_guest_array(offset, len)).unwrap()
    }

    /// The splice the last frame of the guest received, read back from the start of its input region.
    pub(crate) fn read_guest_splice(&self) -> Option<SentSplice> {
        let arena = self.guest_instance().view();
        let context = arena.read_frame_context();
        let splice_flags = nak_abi::frame::FRAME_INPUT_TEXT_EDITED | nak_abi::frame::FRAME_INPUT_TEXT_SUBMITTED;
        if context.input_flags & splice_flags == 0 {
            return None;
        }
        let input_base = context.calculate_input_base();
        let header = arena.slice(input_base, size_of::<TextSplice>() as u32, 0)?;
        let splice: TextSplice = bytemuck::pod_read_unaligned(header);
        let bytes_offset = input_base + size_of::<TextSplice>() as u32;
        let inserted = arena.slice(bytes_offset, splice.inserted_len, 0)?;
        Some(SentSplice {
            splice,
            inserted: String::from_utf8(inserted.to_vec()).unwrap(),
        })
    }

    /// The events the last frame of the guest received, read back from its input region.
    pub(crate) fn read_guest_events(&self) -> Vec<SentEvent> {
        let arena = self.guest_instance().view();
        let context = arena.read_frame_context();
        let events: Vec<nak_abi::event::InputEvent> =
            self.read_guest_array(context.events_offset, context.events_count);
        let read_text = |offset, len| {
            let bytes = arena.slice(offset, len, 0).unwrap_or_default();
            String::from_utf8(bytes.to_vec()).unwrap()
        };
        events
            .into_iter()
            .map(|event| {
                let text = if let Some(text) = event.text_committed() {
                    read_text(text.text_offset, text.text_len)
                } else if let Some(environment) = event.environment() {
                    read_text(environment.locale_offset, environment.locale_len)
                } else {
                    String::new()
                };
                SentEvent { event, text }
            })
            .collect()
    }

    pub(crate) fn replace_guest_instance(&mut self, image: &[u8]) {
        let ViewSource::Guest(Guest {
            instance: InstanceState::Ready { instance, .. },
            ..
        }) = &mut self.source
        else {
            panic!("the View holds the instance of its guest");
        };
        **instance = NakInstance::new(&verify_nak(image).unwrap()).unwrap();
    }

    /// Applies `sqes` and dispatches any unblocked FIFO calls as frame adoption does.
    pub(crate) fn apply_test_requests(&mut self, sqes: &[Sqe]) {
        self.apply_sqes(&mut build_sqe_list(sqes), false, false);
        self.start_waiting_calls();
    }

    pub(crate) fn fill_test_request_log(&mut self) {
        if let ViewSource::Guest(guest) = &mut self.source {
            guest.requests.fill_longest();
        }
    }

    pub(crate) fn push_test_stream(&mut self, bytes: u32) {
        if let ViewSource::Guest(guest) = &mut self.source {
            guest.requests.push_open_stream("/live", bytes);
        }
    }

    /// Sends the calls of the guest through `net`, as a guest that a load made does.
    pub(crate) fn attach_test_origin(&mut self, net: NetClient) {
        self.attach_test_origin_at(net, RemoteAddress::parse("nak://127.0.0.1:9/").unwrap());
    }

    pub(crate) fn attach_test_origin_at(&mut self, net: NetClient, remote: RemoteAddress) {
        let ViewSource::Guest(guest) = &mut self.source else {
            panic!("the View holds a guest");
        };
        guest.net = Some(GuestNet::new(Some(CallOrigin::remote(
            net,
            remote,
            None,
            String::new(),
        ))));
    }

    pub(crate) fn find_showcase_section(&self, label: &str) -> u64 {
        let solver = &self.solver;
        (solver.elements().iter().enumerate())
            .find(|&(index, element)| {
                item_index(element.id, SHOWCASE_SECTION_ID_NAME).is_some() && solver.element_text(index) == label
            })
            .map(|(_, element)| element.id)
            .unwrap_or_else(|| panic!("the showcase has the section {label}"))
    }

    fn collect_waiting_cqes(&self) -> Vec<Cqe> {
        let Some(guest) = self.guest() else {
            return Vec::new();
        };
        (guest.net.as_ref()).map_or_else(Vec::new, |net| {
            net.completions().iter().map(|completion| completion.cqe).collect()
        })
    }

    fn read_guest_array<T: Pod>(&self, offset: u32, count: u32) -> Vec<T> {
        let arena = self.guest_instance().view();
        let len = count * size_of::<T>() as u32;
        read_pod_array(arena.slice(offset, len, 0).unwrap_or_default())
    }

    fn read_heap_offset(&self) -> u32 {
        let header = self.guest().unwrap().read_header();
        SectionLayout::from_header(&header).unwrap().heap_offset
    }

    fn guest_instance(&self) -> &NakInstance {
        match self.guest().map(|guest| &guest.instance) {
            Some(InstanceState::Ready { instance, .. })
            | Some(InstanceState::InFlight {
                returned: Some(RenderJob { instance, .. }),
                ..
            }) => instance,
            _ => panic!("the View holds the instance of its guest or the job that came back"),
        }
    }
}

impl RenderJob {
    /// Puts `sqes` in the place of the requests the run of this job read.
    pub(crate) fn replace_test_requests(&mut self, sqes: &[Sqe]) {
        self.sqes = build_sqe_list(sqes);
    }
}

impl Guest {
    /// The bytes of the image the guest runs.
    pub(crate) fn image(&self) -> &[u8] {
        &self.image
    }
}

// Catches a hot-frame counter that does not reset on a cheap frame, a `>` where the threshold is `>=`, and a fault that
// does not stop a throttled view.
#[test]
fn three_consecutive_hot_frames_throttle_the_view_and_a_fault_fails_it_from_any_state() {
    let [hot, cheap] = [HOT_FRAME_INSTRUCTIONS, HOT_FRAME_INSTRUCTIONS - 1];
    assert_eq!(
        find_throttled_frame(&[hot, hot, cheap, hot, hot, hot].map(|it| (it, 0, 0))),
        Some(5)
    );

    let fault = GuestFault {
        pc: ARENA_CODE_OFFSET,
        trap: SandboxTrap::OutOfFuel {
            instruction_limit: MAX_FRAME_INSTRUCTIONS,
        },
    };
    for state in [
        ViewState::Running {
            hot_frames: Some(HotFrames {
                count: 2,
                ended_at_us: 0,
            }),
        },
        ViewState::Throttled,
        ViewState::Failed(ViewError::Layout(LayoutError::TextScratchOverflow)),
    ] {
        assert_eq!(
            update_after_render(&state, Err(fault), true, 0, 0),
            ViewState::Failed(ViewError::Guest(fault))
        );
    }
}

// Catches a count with no time in it, which stops an app after three clicks far apart that each sort a large list, a gap
// measured from the start of the frame before, which lets an app that hangs on the interpreter run on, and a frame sent
// before the one ahead of it ended that starts the count again.
#[test]
fn a_hot_frame_counts_only_within_a_second_of_the_end_of_the_hot_frame_before_it() {
    let second = US_PER_SECOND;
    let run = |gap: u64, duration: u64| {
        let frames: Vec<_> = (0..6)
            .map(|at| at * (gap + duration))
            .map(|sent_at| (HOT_FRAME_INSTRUCTIONS, sent_at, sent_at + duration))
            .collect();
        find_throttled_frame(&frames)
    };
    assert_eq!(run(second, 5_000), Some(2));
    assert_eq!(run(second + 1, 5_000), None);
    assert_eq!(run(0, 3 * second), Some(2));
    let overlapping = [(0, 4 * second), (second, 5 * second), (2 * second, 6 * second)];
    let overlapping = overlapping.map(|(sent_at, ended_at)| (HOT_FRAME_INSTRUCTIONS, sent_at, ended_at));
    assert_eq!(find_throttled_frame(&overlapping), Some(2));
}

// Catches a View that does not hand the clock of its frames to the throttle, a throttle that counts instructions from
// the wrong source, and a real guest that keeps burning its budget past the third click in a row.
#[test]
fn hot_clicks_minutes_apart_leave_the_app_running_and_three_in_a_row_throttle_it() {
    let mut view = open_image(counted_loop_image(LOOP_ITERATIONS));
    let mut timings = FrameTimings::default();
    let minutes = [1, 2, 3, 4].map(|minute| minute * 60 * US_PER_SECOND);
    let clicks = minutes.map(|at_us| (at_us, Some(1)));
    for (timestamp_us, expected) in clicks.into_iter().chain([(minutes[3], Some(2)), (minutes[3], None)]) {
        let click = FrameContext {
            clicked_id: 1,
            timestamp_us,
            ..FrameContext::default()
        };
        view.render(click, &mut timings);
        assert!(
            (HOT_FRAME_INSTRUCTIONS..MAX_FRAME_INSTRUCTIONS).contains(&timings.guest_instructions),
            "the loop ran {} instructions",
            timings.guest_instructions
        );
        assert_eq!(view.count_hot_frames(), expected);
    }
    assert_eq!(view.state, ViewState::Throttled);
}

// Catches a frame whose wait for a worker counts as time the app was idle, so hot frames behind those of other apps do
// not add up.
#[test]
fn a_job_ends_on_the_clock_of_its_frame_with_its_wait_for_a_worker_in_it() {
    let mut view = open_image(counted_loop_image(1));
    view.set_hidden(true);
    let mut job = view
        .dispatch_hidden_render(FIRST_WAKE_US, WALL_CLOCK_MS)
        .expect("the guest runs");
    job.sent_at -= Duration::from_secs(3);
    job.run();
    assert!(job.ended_at_us >= FIRST_WAKE_US + 3 * US_PER_SECOND);
}

// Catches a redraw request that keeps a guest running past the throttle and a throttled view that still asks for frames.
#[test]
fn a_guest_that_requests_redraw_and_runs_hot_frames_is_throttled_on_the_third_frame() {
    let mut view = open_image(counted_output_loop_image(LOOP_ITERATIONS, FRAME_OUTPUT_REQUEST_REDRAW));
    let mut timings = FrameTimings::default();
    for expected in [Some(1), Some(2), None] {
        view.render(FrameContext::default(), &mut timings);
        assert!(timings.guest_instructions >= HOT_FRAME_INSTRUCTIONS);
        assert_eq!(view.count_hot_frames(), expected);
        assert_eq!(view.is_animating(), expected.is_some());
    }
    assert_eq!(view.state, ViewState::Throttled);
}

// Catches an animating View, by the flag or by a redraw time, whose slow state ends at its first fast job, so a guest
// whose slow jobs come between cheap ones flips between the wait and the pipeline, a View with no redraw that stays
// slow past one job under three quarters of the deadline, a job between three quarters and the deadline that moves the
// count, a View under the deadline that the lower limit marks slow, and an opening job or a frame with no deadline
// that keeps the count.
#[test]
fn an_animating_view_stays_slow_for_its_count_of_fast_jobs_and_any_other_view_for_one() {
    let images = [
        (counted_loop_image(1), 1),
        (
            counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_REDRAW),
            SLOW_REDRAW_JOBS,
        ),
        (build_timed_redraw_image(0, REDRAW_AT_US), SLOW_REDRAW_JOBS),
    ];
    for (image, slow_jobs) in images {
        let mut view = open_image(image);
        let mut timings = FrameTimings::default();
        view.render(FrameContext::default(), &mut timings);
        let mut adopt_job_of = |cost_us: f64, deadline: Option<Duration>, is_opening: bool| {
            let mut job = view
                .dispatch_render(
                    FrameContext::default(),
                    is_opening,
                    &SettingsState::default(),
                    &mut timings,
                )
                .expect("a guest View that holds its instance hands out a job");
            job.run();
            job.cost_us = cost_us;
            let deadlines = deadline.map(|deadline| RenderDeadlines {
                frame: deadline,
                refresh: deadline,
            });
            view.adopt_render(job, deadlines, &mut timings);
            view.renders_past_deadline()
        };
        let deadline = Some(MARK_DEADLINE);
        assert!(!adopt_job_of(990.0, deadline, false));
        assert!(adopt_job_of(1010.0, deadline, false));
        assert!(adopt_job_of(760.0, deadline, false));
        for _ in 1..slow_jobs {
            assert!(adopt_job_of(740.0, deadline, false));
        }
        assert!(!adopt_job_of(740.0, deadline, false));
        assert!(!adopt_job_of(760.0, deadline, false));
        assert!(adopt_job_of(1010.0, deadline, false));
        assert!(!adopt_job_of(1010.0, None, false));
        assert!(adopt_job_of(1010.0, deadline, false));
        assert!(!adopt_job_of(1010.0, deadline, true));
    }
}

// Catches an animating View held to the rest of the two refreshes a waiting frame needs, which keeps its job in front
// of a solve that fills most of a refresh and draws the View at half the rate of the screen, and a View with no redraw
// that leaves the wait for a job shorter than the rest of its frame.
#[test]
fn an_animating_view_is_slow_past_the_rest_of_the_next_refresh_and_any_other_view_past_the_rest_of_its_frame() {
    let deadlines = Some(RenderDeadlines {
        frame: Duration::from_micros(7_888),
        refresh: Duration::from_micros(944),
    });
    let images = [
        (counted_loop_image(1), false),
        (counted_output_loop_image(1, FRAME_OUTPUT_REQUEST_REDRAW), true),
    ];
    for (image, is_animating) in images {
        let mut view = open_image(image);
        let mut timings = FrameTimings::default();
        view.render(FrameContext::default(), &mut timings);
        let mut job = view
            .dispatch_render(FrameContext::default(), false, &SettingsState::default(), &mut timings)
            .expect("a guest View that holds its instance hands out a job");
        job.run();
        job.cost_us = 1_650.0;
        view.adopt_render(job, deadlines, &mut timings);
        assert_eq!(view.is_animating(), is_animating);
        assert_eq!(view.renders_past_deadline(), is_animating);
    }
}

// Catches a later frame or a hidden one with a smaller budget than the first, a frame past the budget that runs on, a
// banner or timings that show another limit, and a panic that shows a limit.
#[test]
fn every_render_of_an_instance_runs_under_the_same_limit() {
    let mut view = open_image(counted_loop_image(FULL_BUDGET_ITERATIONS));
    let mut timings = FrameTimings::default();
    for _ in 0..2 {
        view.render(FrameContext::default(), &mut timings);
        assert!(view.is_running());
        let instructions = timings.guest_instructions;
        assert!(instructions > MAX_FRAME_INSTRUCTIONS / 10 * 9, "{instructions}");
    }
    view.set_hidden(true);
    let mut hidden = view
        .dispatch_hidden_render(0, WALL_CLOCK_MS)
        .expect("the guest runs hidden");
    hidden.run();
    assert!(hidden.guest_instructions() > MAX_FRAME_INSTRUCTIONS / 10 * 9);
    assert!(hidden.result.is_ok());

    let mut runaway = open_image(counted_loop_image(RUNAWAY_LOOP_ITERATIONS));
    runaway.render(FrameContext::default(), &mut timings);
    assert_out_of_fuel(&runaway, &timings, MAX_FRAME_INSTRUCTIONS);

    let mut panicked = open_image(build_panic_image());
    panicked.render(FrameContext::default(), &mut timings);
    let ViewState::Failed(ViewError::Guest(fault)) = panicked.state else {
        panic!("the guest panics, the view is {:?}", panicked.state);
    };
    assert_eq!(fault.trap, SandboxTrap::GuestPanic);
    assert_eq!(timings.guest_instructions, 0);
    let text = panicked.build_banner().unwrap().text;
    assert!(!text.contains("instructions"), "{text}");
}

// Catches inline and worker jobs diverging on failure, a failed Pass 0 leaving stale or broken elements in the solver,
// a guest fault clearing the last valid frame, or a stopped View retaining field focus
#[test]
fn a_failed_pass0_empties_the_pane_and_a_guest_fault_keeps_the_last_frame_on_either_thread() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
    let failures = [(build_overlapping_frame_image(), false), (build_panic_image(), true)];
    for runs_inline in [true, false] {
        for (image, keeps_frame) in &failures {
            let mut view = open_image(packed.image.clone());
            let mut timings = FrameTimings::default();
            view.render(FrameContext::default(), &mut timings);
            view.focus_field(item_id("field", 0));
            assert!(view.input.field_edit.is_some());
            let passed = view.solver.elements().to_vec();
            view.replace_guest_instance(image);
            let mut job = view
                .dispatch_render(FrameContext::default(), false, &SettingsState::default(), &mut timings)
                .expect("a guest View that holds its instance hands out a job");
            if runs_inline {
                job = view.run_inline_job(job);
            } else {
                job.run();
            }
            view.adopt_render(job, None, &mut timings);
            let ViewState::Failed(error) = &view.state else {
                panic!("the guest fails, the view is {:?}", view.state);
            };
            assert_eq!(matches!(error, ViewError::Guest(_)), *keeps_frame, "{error:?}");
            let shown = if *keeps_frame { passed } else { Vec::new() };
            assert_eq!(view.solver.elements(), shown);
            assert!(view.input.field_edit.is_none());
        }
    }
}

// Catches an inline job writing `spare_frame` like a worker job and handing Pass 0 a buffer untouched for two frames
#[test]
fn an_inline_job_leaves_the_spare_frame_unwritten_and_a_worker_job_leaves_the_last_frame_there() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap();
    let mut view = open_image(packed.image);
    let mut timings = FrameTimings::default();
    let count_spare_elements = |view: &mut View| {
        let ViewSource::Guest(Guest {
            instance: InstanceState::Ready { spare_frame, .. },
            ..
        }) = &mut view.source
        else {
            panic!("the View holds the instance of its guest");
        };
        let mut probe = LayoutSolver::new();
        probe.swap_frame(spare_frame);
        probe.elements().len()
    };
    for _ in 0..2 {
        view.render(FrameContext::default(), &mut timings);
    }
    assert!(view.element_count() > 0);
    assert_eq!(count_spare_elements(&mut view), 0);
    let mut job = view
        .dispatch_render(FrameContext::default(), false, &SettingsState::default(), &mut timings)
        .expect("a guest View that holds its instance hands out a job");
    job.run();
    view.adopt_render(job, None, &mut timings);
    assert_eq!(count_spare_elements(&mut view), view.element_count());
}

// Catches a title of the guest that misses the View, keeps a character a title never holds, loses to the title of the manifest,
// stays after the guest drops it, goes with a frame that fails Pass 0, or hides the name of the file once neither gives one.
#[test]
fn a_guest_titles_its_view_over_its_manifest_and_an_empty_title_shows_the_name_of_its_file() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let titled = build_static_frame_image(&[root], "E1M1\u{202E}: Hangar");
    let untitled = build_static_frame_image(&[root], "");
    let open = |static_title: Option<&str>| {
        let address = GuestAddress::file(PathBuf::from("guests/level.nak"));
        let static_title = static_title.map(str::to_owned);
        let created = create_test_instance(&untitled, static_title, 0.0);
        View::new(address, untitled.clone(), created, None, KeyStatus::File)
    };
    let render = |view: &mut View, image: &[u8]| {
        view.replace_guest_instance(image);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.format_title().into_owned()
    };
    let mut view = open(Some("Level"));
    assert_eq!(render(&mut view, &titled), "E1M1: Hangar");
    assert_eq!(render(&mut view, &untitled), "Level");
    render(&mut view, &titled);
    assert_eq!(render(&mut view, &build_overlapping_frame_image()), "E1M1: Hangar");
    assert_eq!(render(&mut open(None), &untitled), "level");
}

// Catches a label of stderr that follows the title a guest sets in its frames, a page without a label, and a View that
// keeps the label of its loading address once its app runs
#[test]
fn the_label_of_a_view_on_stderr_is_its_manifest_title_its_file_or_its_slug() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let titled = build_static_frame_image(&[root], "E1M1: Hangar");
    let open = |static_title: Option<&str>| {
        let address = GuestAddress::file(PathBuf::from("guests/level.nak"));
        let static_title = static_title.map(str::to_owned);
        let created = create_test_instance(&titled, static_title, 0.0);
        View::new(address, titled.clone(), created, None, KeyStatus::File)
    };
    for (static_title, label) in [(Some("Level"), "Level"), (None, "level")] {
        let mut view = open(static_title);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        assert_eq!(view.format_title(), "E1M1: Hangar");
        assert_eq!(view.console().label(), label);
    }
    assert_eq!(View::from_page(HostPage::Settings).console().label(), "about:settings");
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let remote = RemoteAddress::parse("nak://127.0.0.1:1/docs/page").unwrap();
    let mut view = View::open_remote(remote, &build_idle_client(), &mut build_memory_pins());
    view.complete_load(Ok(build_fetched(publisher, "docs")), &mut build_memory_pins(), false);
    assert_eq!(view.console().label(), "docs");
}

// Catches a page that scrolls content that fits or scrolls past its end
#[test]
fn the_scroll_of_a_page_stops_at_its_content() {
    let mut timings = FrameTimings::default();
    let mut scroll_to_end = |page, view_h| {
        let mut view = View::from_page(page);
        view.render(FrameContext::default(), &mut timings);
        let view_rect = ClipRect::from_viewport(0, 72, 1280, view_h);
        view.solve(view_rect, -1, -1, &mut HostFonts::new(), &mut []);
        let bar = view.find_root_bar(VERTICAL).unwrap();
        view.scroll_by(bar, -1_000_000);
        view.input.scrolls.find_offset(bar.id)[VERTICAL]
    };
    assert_eq!(scroll_to_end(HostPage::Home, measure_home_h()), 0);
    let licenses_end = scroll_to_end(HostPage::Licenses, 300);
    let mut licenses = View::from_page(HostPage::Licenses);
    licenses.render(FrameContext::default(), &mut timings);
    let view_rect = ClipRect::from_viewport(0, 72, 1280, 300);
    let fonts = &mut HostFonts::new();
    licenses.solve(view_rect, -1, -1, fonts, &mut []);
    let content_h = licenses.solver().calculate_root_content_h();
    assert!(content_h > 300);
    assert_eq!(licenses_end, content_h - 300);
}

#[test]
fn the_scroll_thumb_spans_the_pane_keeps_its_minimum_and_moves_the_content_by_its_shift() {
    let mut timings = FrameTimings::default();
    let mut open_page = |page, view_h| {
        let mut view = View::from_page(page);
        view.render(FrameContext::default(), &mut timings);
        let view_rect = ClipRect::from_viewport(0, 72, 1280, view_h);
        view.solve(view_rect, -1, -1, &mut HostFonts::new(), &mut []);
        view
    };
    let home = open_page(HostPage::Home, measure_home_h());
    assert_eq!(home.calculate_scroll_thumb(home.find_root_bar(VERTICAL).unwrap()), None);

    let mut licenses = open_page(HostPage::Licenses, LICENSES_VIEW_H);
    let bar = licenses.find_root_bar(VERTICAL).unwrap();
    let min_px = i32::from(crate::scroll::SCROLL_THUMB_MIN_PX);
    let content_h = licenses.solver().calculate_root_content_h();
    let range = content_h - LICENSES_VIEW_H;
    assert!(
        LICENSES_VIEW_H * LICENSES_VIEW_H / content_h < min_px,
        "content_h {content_h}"
    );
    let offset = |view: &View| view.input.scrolls.find_offset(bar.id)[VERTICAL];
    let top = licenses.calculate_scroll_thumb(bar).unwrap();
    assert_eq!(top.offset, 0);
    assert_eq!(top.length, min_px);
    licenses.input.scrolls.scroll_to(bar, range);
    let end = licenses.calculate_scroll_thumb(bar).unwrap();
    assert_eq!(end.offset + end.length, LICENSES_VIEW_H);

    let track = LICENSES_VIEW_H - min_px;
    let start = range / 3;
    licenses.input.scrolls.scroll_to(bar, start);
    assert!(!licenses.drag_scroll_thumb(bar, start, 0));
    assert_eq!(offset(&licenses), start);
    assert!(licenses.drag_scroll_thumb(bar, start, THUMB_SHIFT_PX));
    assert_eq!(offset(&licenses), start + THUMB_SHIFT_PX * range / track);
    assert!(licenses.drag_scroll_thumb(bar, start, -LICENSES_VIEW_H));
    assert_eq!(offset(&licenses), 0);
    assert!(licenses.drag_scroll_thumb(bar, start, 2 * LICENSES_VIEW_H));
    assert_eq!(offset(&licenses), range);

    let short = open_page(HostPage::Licenses, min_px);
    assert_eq!(short.calculate_scroll_thumb(bar), None);
}

#[test]
fn a_nak_link_opens_only_under_the_key_it_names_and_a_reload_checks_the_key_again() {
    let dir = TempDir::create("view-key");
    fs::write(dir.path.join("index.nak"), counted_loop_image(1)).unwrap();
    let server = LocalServer::start(&dir.path, &TEST_KEY);
    let mismatch = ViewState::Failed(ViewError::Load(LoadError::KeyMismatch));
    let other = RemoteAddress::parse(&server.format_link("/", Some(&OTHER_KEY))).unwrap();
    for transports in [Transports::QUIC_ONLY, Transports::TCP_ONLY] {
        let (net, loads) = connect_client(transports);
        let mut view = View::open_remote(other.clone(), &net, &mut build_memory_pins());
        finish_remote_load(&mut view, &loads);
        assert_eq!(view.state, mismatch, "{transports:?}");
        assert!(!view.is_running());

        let mut named = View::open_remote(server.parse_link("/"), &net, &mut build_memory_pins());
        finish_remote_load(&mut named, &loads);
        assert!(named.is_running(), "{transports:?} {:?}", named.state);
    }
    let (net, loads) = connect_client(Transports::BOTH);
    let mut view = View::open_remote(other, &net, &mut build_memory_pins());
    finish_remote_load(&mut view, &loads);
    assert!(view.reload(&net, &mut build_memory_pins()));
    assert!(view.is_loading());
    finish_remote_load(&mut view, &loads);
    assert_eq!(view.state, mismatch);
}

#[test]
fn a_remote_image_of_another_publisher_than_the_delegation_fails_its_view() {
    let remote = RemoteAddress::parse("nak://127.0.0.1:1/").unwrap();
    let mut view = View::open_remote(remote, &build_idle_client(), &mut build_memory_pins());
    view.complete_load(Ok(build_fetched(OTHER_KEY, "")), &mut build_memory_pins(), false);
    assert_eq!(
        view.state,
        ViewState::Failed(ViewError::Load(LoadError::PublisherMismatch))
    );
}

#[test]
fn a_remote_guest_without_a_manifest_title_takes_its_slug_and_the_root_app_its_host() {
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    for (slug, title) in [("docs", "docs"), ("", "127.0.0.1")] {
        let remote = RemoteAddress::parse("nak://127.0.0.1:1/docs/page").unwrap();
        let mut view = View::open_remote(remote, &build_idle_client(), &mut build_memory_pins());
        view.complete_load(Ok(build_fetched(publisher, slug)), &mut build_memory_pins(), false);
        assert!(view.guest().is_some(), "{slug:?} {:?}", view.state);
        assert_eq!(view.format_title(), title, "{slug:?}");
    }
}

// Catches an answer whose slug does not head the requested path that runs as that app or pins its host
#[test]
fn a_response_whose_slug_does_not_head_the_path_fails_before_its_pin() {
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let mut pins = build_memory_pins();
    let remote = RemoteAddress::parse("nak://example.org/doom").unwrap();
    let mut view = View::open_remote(remote.clone(), &build_idle_client(), &mut pins);
    view.complete_load(Ok(build_fetched(publisher, "chat")), &mut pins, false);
    assert!(
        matches!(view.state, ViewState::Failed(ViewError::Load(LoadError::Protocol(_)))),
        "{:?}",
        view.state
    );
    assert_eq!(pins.validate_load(&remote), Ok(None));
}

// Catches a frame of a remote guest without its route, with the slug left in it, outside its place between the watches
// and the events, or with the flag of a route change
#[test]
fn every_frame_of_a_remote_guest_carries_its_route_between_the_watches_and_the_events() {
    let mut view = open_routed_guest();
    view.watches.push(WatchEntry {
        id: 11,
        ..WatchEntry::default()
    });
    let mut timings = FrameTimings::default();
    for is_opening in [true, false] {
        view.input.queue.push_text("x", 0);
        let mut job = view
            .dispatch_render(
                FrameContext::default(),
                is_opening,
                &SettingsState::default(),
                &mut timings,
            )
            .expect("a guest View that holds its instance hands out a job");
        let context = job.context;
        assert_eq!(read_job_route(&job), ROUTED_GUEST_ROUTE.as_bytes());
        assert_eq!(
            context.route_offset,
            context.watch_offset + size_of::<WatchEntry>() as u32
        );
        assert!(context.route_offset + context.route_len <= context.events_offset);
        assert_eq!(context.events_count, 1);
        assert_eq!(context.input_flags & FRAME_INPUT_ROUTE_CHANGED, 0);
        job.run();
        view.adopt_render(job, None, &mut timings);
    }
}

// Catches a change of only the fragment that the guest is not told, a frame in flight whose return clears a later change,
// a change told twice, and a hidden frame that does not tell it
#[test]
fn a_route_change_reaches_the_guest_in_the_next_frame_and_an_older_job_leaves_it_set() {
    let mut view = open_routed_guest();
    let mut timings = FrameTimings::default();
    let settings = SettingsState::default();
    let mut dispatch = |view: &mut View| {
        view.dispatch_render(FrameContext::default(), false, &settings, &mut timings)
            .expect("a guest View that holds its instance hands out a job")
    };
    let move_to = |view: &mut View, address: &str| {
        let remote = RemoteAddress::parse(address).unwrap();
        view.change_route(GuestAddress::Remote(remote), HistoryWrite::Push);
    };
    let has_flag = |job: &RenderJob| job.context.input_flags & FRAME_INPUT_ROUTE_CHANGED != 0;
    view.render(FrameContext::default(), &mut FrameTimings::default());

    move_to(&mut view, "nak://example.org/doom/level?x=1#z");
    let mut told = dispatch(&mut view);
    assert!(has_flag(&told));
    assert_eq!(read_job_route(&told), b"/level?x=1#z");
    move_to(&mut view, "nak://example.org/doom/level?x=2");
    told.run();
    view.adopt_render(told, None, &mut FrameTimings::default());
    assert!(view.has_unsent_route_change());

    let mut told = dispatch(&mut view);
    assert!(has_flag(&told));
    assert_eq!(read_job_route(&told), b"/level?x=2");
    told.run();
    view.adopt_render(told, None, &mut FrameTimings::default());
    assert!(!view.has_unsent_route_change());
    let mut quiet = dispatch(&mut view);
    assert!(!has_flag(&quiet));
    quiet.run();
    view.adopt_render(quiet, None, &mut FrameTimings::default());

    move_to(&mut view, "nak://example.org/doom/level?x=2#again");
    view.set_hidden(true);
    let hidden = view
        .dispatch_hidden_render(HIDDEN_RUN_US, 0)
        .expect("a hidden guest View hands out a hidden frame");
    assert!(has_flag(&hidden));
}

// Catches a request that uses the network and does not get exactly one completion, a completion that loses its user_data or
// its op, a cancel that leaves the completion it names, and a completion that waits past the next frame
#[test]
fn every_network_request_completes_once_without_an_origin_in_the_next_frame() {
    let image = build_requesting_frame_image(b"/q", |path, heap| {
        let network = |op, user_data| Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap,
            ..build_request(op, user_data)
        };
        vec![
            network(OP_QUERY, 1),
            network(OP_ACTION, 2),
            network(OP_STREAM_OPEN, 3),
            build_request(OP_CANCEL, 2),
        ]
    });
    let mut view = open_image(image);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert!(view.is_running() && view.has_unsent_completions());
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let context = view.read_guest_frame_context();
    let cqes: Vec<Cqe> = view.read_guest_array(context.cqe_offset, context.cqe_count);
    assert!(cqes.iter().all(|cqe| cqe.body_len_hint == u32::MAX));
    let completions: Vec<_> = (cqes.iter())
        .map(|cqe| (cqe.user_data, cqe.op, cqe.outcome, cqe.code))
        .collect();
    let no_origin = (CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_NO_NETWORK_ORIGIN);
    assert_eq!(
        completions,
        [
            (1, OP_QUERY, no_origin.0, no_origin.1),
            (2, OP_ACTION, CQE_OUTCOME_CANCELLED, 0),
            (3, OP_STREAM_OPEN, no_origin.0, no_origin.1),
        ]
    );
    assert!(view.is_running());
}

// Catches a body written into the heap a frame after or before the frame its completion reaches the guest, a body written
// outside its `recv` buffer, and written bytes that the budget of the instance keeps counted after the job came back
#[test]
fn a_completion_body_lands_in_the_heap_in_the_frame_its_cqe_reaches_the_guest() {
    let image = build_requesting_frame_image(b"/q", |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap + 8,
            ..build_request(OP_QUERY, 1)
        }]
    });
    let mut view = open_image(image);
    let (client, sent) = build_recording_client();
    view.attach_test_origin(client);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let calls = sent.collect().calls;
    let ticket = calls[0].0;
    let body: Vec<u8> = (1..=64).collect();
    let answer = CallResult {
        body: body.clone(),
        body_len_hint: 64,
        ..CallResult::default()
    };
    assert!(view.complete_call(ticket, answer));
    let heap = view.read_heap_offset();
    assert_eq!(view.read_guest_array::<u8>(heap + 8, 64), vec![0; 64]);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let context = view.read_guest_frame_context();
    let cqes: Vec<Cqe> = view.read_guest_array(context.cqe_offset, context.cqe_count);
    assert_eq!((cqes[0].user_data, cqes[0].bytes_written), (1, 64));
    assert_eq!(view.read_guest_array::<u8>(heap, 8), vec![0; 8]);
    assert_eq!(view.read_guest_array::<u8>(heap + 8, 64), body);
    let net = view.guest().unwrap().net.as_ref().unwrap();
    assert_eq!(net.held_bytes(), [2, 64]);
}

// Catches an instance that ends without `CancelInstance`, which leaves its calls on the network thread, and an end that
// sends it twice
#[test]
fn each_end_of_an_instance_sends_one_cancel_instance() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let orphan = UiElement {
        parent_index: 7,
        ..UiElement::default()
    };
    let start = |image: Vec<u8>| {
        let mut view = open_image(image);
        let (client, sent) = build_recording_client();
        view.attach_test_origin(client);
        view.apply_test_requests(&[build_request(OP_QUERY, 1)]);
        assert_eq!(sent.collect().calls.len(), 1);
        (view, sent)
    };
    let duplicate = build_requesting_frame_image(b"/q", |path, heap| {
        let request = Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap,
            ..build_request(OP_QUERY, 9)
        };
        vec![request, request]
    });
    let ends: [(&str, Vec<u8>); 3] = [
        ("a fault of the guest", build_panic_image()),
        ("a failed Pass 0", build_static_frame_image(&[root, orphan], "")),
        ("a stopped request", duplicate),
    ];
    for (name, image) in ends {
        let (mut view, sent) = start(image);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        assert!(matches!(view.state, ViewState::Failed(_)), "{name}");
        assert_eq!(sent.collect().drops.len(), 1, "{name}");
    }
    let (view, sent) = start(build_static_frame_image(&[root], ""));
    drop(view);
    assert_eq!(sent.collect().drops.len(), 1, "a closed View");
    let path = env::temp_dir().join(format!("nak-drop-instance-{}.nak", process::id()));
    fs::write(&path, build_static_frame_image(&[root], "")).unwrap();
    let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    let (client, sent) = build_recording_client();
    view.attach_test_origin(client.clone());
    view.apply_test_requests(&[build_request(OP_QUERY, 1)]);
    assert!(view.reload(&client, &mut build_memory_pins()));
    assert_eq!(sent.collect().drops.len(), 1, "a reload");
    view.attach_test_origin(client.clone());
    view.apply_test_requests(&[build_request(OP_QUERY, 1)]);
    fs::remove_file(&path).unwrap();
    assert!(!view.reload(&client, &mut build_memory_pins()));
    assert_eq!(sent.collect().drops.len(), 1, "a failed reload");
}

// Catches `return_written` dispatching a queued FIFO call before `apply_sqes` cancels it or fails the instance
#[test]
fn a_call_the_returned_bytes_of_a_frame_let_through_stays_when_that_frame_cancels_it_or_fails() {
    const RECV_BYTES: u32 = 16 * 1024 * 1024;
    let cancel = build_requesting_frame_image(b"", |_, _| vec![build_request(OP_CANCEL, 3)]);
    let duplicate = build_requesting_frame_image(b"/q", |path, heap| {
        let request = Sqe {
            path_offset: path,
            path_len: 2,
            recv_offset: heap + 3 * RECV_BYTES,
            recv_len: 1,
            ..build_request(OP_QUERY, 9)
        };
        vec![request, request]
    });
    for (name, mut image) in [("a cancel", cancel), ("a failed frame", duplicate)] {
        set_heap_size(&mut image, 4 * RECV_BYTES);
        let mut view = open_image(image);
        let (client, sent) = build_recording_client();
        view.attach_test_origin(client);
        let heap = view.read_heap_offset();
        let calls: Vec<Sqe> = (1..=3)
            .map(|user_data| Sqe {
                recv_offset: heap + (user_data as u32 - 1) * RECV_BYTES,
                recv_len: RECV_BYTES,
                ..build_request(OP_QUERY, user_data)
            })
            .collect();
        view.apply_test_requests(&calls);
        let started: Vec<u64> = sent.collect().calls.iter().map(|call| call.0).collect();
        assert_eq!(started.len(), 2, "{name}");
        let answer = CallResult {
            body: vec![7; RECV_BYTES as usize],
            body_len_hint: RECV_BYTES,
            ..CallResult::default()
        };
        assert!(view.complete_call(started[0], answer), "{name}");
        view.render(FrameContext::default(), &mut FrameTimings::default());
        assert!(sent.collect().calls.is_empty(), "{name}");
    }
}

// Catches the line of a panic that does not reach the Console of a visible or a hidden View, a request of the frame
// that panicked that reaches the network or stops the lines after it, an invalid entry that drops the lines, and a
// line that loses its kind or its order.
#[test]
fn the_log_lines_of_a_frame_that_panicked_reach_the_console_without_its_other_requests() {
    let image = build_panic_lines_image(&[
        (OP_LOG_INFO, "loading the cart"),
        (OP_QUERY, "/cart"),
        (OP_CANCEL, "/half"),
        (OP_LOG_ERROR, "the app panicked"),
    ]);
    let expected = [
        (LineKind::Info, "loading the cart"),
        (LineKind::Error, "the app panicked"),
    ];
    let read_lines = |view: &View| -> Vec<(LineKind, String)> {
        (view.console().lines().iter())
            .map(|line| (line.kind, line.text.clone()))
            .collect()
    };
    let expected: Vec<_> = expected.map(|(kind, text)| (kind, text.to_owned())).to_vec();

    let mut visible = open_image(image.clone());
    visible.render(FrameContext::default(), &mut FrameTimings::default());
    let ViewState::Failed(ViewError::Guest(fault)) = visible.state else {
        panic!("the guest panics, the view is {:?}", visible.state);
    };
    assert_eq!(fault.trap, SandboxTrap::GuestPanic);
    assert_eq!(read_lines(&visible), expected);
    assert!(visible.guest().unwrap().requests().rows().is_empty());
    assert!(visible.sqes.is_empty());

    let mut hidden = open_image(image);
    let mut job = hidden.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    job.run();
    hidden.adopt_hidden_render(job, HIDDEN_RUN_US);
    assert!(matches!(hidden.state, ViewState::Failed(ViewError::Guest(_))));
    assert_eq!(read_lines(&hidden), expected);
}

// Catches an instance fault leaving open call rows unfinished in `RequestLog`
#[test]
fn the_end_of_an_instance_marks_its_open_calls_as_cancelled_in_the_log() {
    let mut view = open_image(build_panic_image());
    let (client, _sent) = build_recording_client();
    view.attach_test_origin(client);
    view.apply_test_requests(&[build_request(OP_QUERY, 1)]);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert!(matches!(view.state, ViewState::Failed(_)));
    let rows = view.guest().unwrap().requests().rows();
    let outcomes: Vec<_> = rows.iter().map(|row| row.outcome).collect();
    assert_eq!(outcomes, [CQE_OUTCOME_CANCELLED]);
}

// Catches a refused upload body retained in `view.sqes` across visible frame adoption
#[test]
fn an_upload_the_view_refused_leaves_no_body_on_the_view_after_its_frame() {
    const SEND_BYTES: u32 = 16 * 1024 * 1024 - 2;
    let mut image = build_requesting_frame_image(b"/q", |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: 2,
            send_offset: heap,
            send_len: SEND_BYTES,
            recv_offset: 0,
            recv_len: 0,
            ..build_request(OP_ACTION, 1)
        }]
    });
    set_heap_size(&mut image, 2 * SEND_BYTES);
    let mut view = open_image(image);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert!(view.is_running());
    assert!(view.sqes.is_empty());
}

// Catches a refused upload body retained in `view.sqes` across hidden frame adoption
#[test]
fn an_upload_a_hidden_frame_submitted_leaves_no_body_on_the_view_after_its_adoption() {
    const SEND_BYTES: u32 = 16 * 1024 * 1024 - 2;
    let mut image = build_requesting_frame_image(b"/q", |path, heap| {
        vec![Sqe {
            path_offset: path,
            path_len: 2,
            send_offset: heap,
            send_len: SEND_BYTES,
            recv_offset: 0,
            recv_len: 0,
            ..build_request(OP_ACTION, 1)
        }]
    });
    set_heap_size(&mut image, 2 * SEND_BYTES);
    let mut view = open_image(image);
    let mut job = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    job.run();
    view.adopt_hidden_render(job, HIDDEN_RUN_US);
    assert!(view.is_running());
    assert!(view.sqes.is_empty());
}

// Catches dropping a remote guest that has not dispatched any calls sending `CancelInstance` and spawning the network
// thread
#[test]
fn a_remote_guest_that_sent_no_call_sends_no_cancel_instance_at_its_end() {
    let mut view = open_image(build_panic_image());
    let (client, sent) = build_recording_client();
    view.attach_test_origin(client);
    drop(view);
    assert!(sent.collect().drops.is_empty());
}

// Catches a cancel that turns two completions or none, a user_data that a cancel freed and the same frame cannot take again,
// a read of a stream the instance does not hold that does not get a completion, and a user_data of an open request taken
// twice
#[test]
fn a_cancel_turns_one_waiting_completion_and_an_open_user_data_sent_again_stops_the_view() {
    let mut view = open_file_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let read = Sqe {
        handle: 4,
        path_offset: 0,
        path_len: 0,
        ..build_request(OP_STREAM_READ, 7)
    };
    let requests = [
        build_request(OP_QUERY, 5),
        build_request(OP_CANCEL, 5),
        build_request(OP_QUERY, 5),
        build_request(OP_CANCEL, 5),
        build_request(OP_QUERY, 6),
        read,
    ];
    assert_eq!(view.apply_sqes(&mut build_sqe_list(&requests), false, false), None);
    let waiting = view.collect_waiting_cqes();
    assert!(waiting.iter().all(|cqe| cqe.body_len_hint == u32::MAX));
    let outcomes: Vec<_> = (waiting.iter())
        .map(|cqe| (cqe.user_data, cqe.outcome, cqe.code))
        .collect();
    assert_eq!(
        outcomes,
        [
            (5, CQE_OUTCOME_CANCELLED, 0),
            (5, CQE_OUTCOME_CANCELLED, 0),
            (6, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_NO_NETWORK_ORIGIN),
            (7, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_INVALID_ARG),
        ]
    );
    view.apply_sqes(&mut build_sqe_list(&[build_request(OP_QUERY, 6)]), false, false);
    let duplicate = ViewError::Request(RequestError::DuplicateUserData(6));
    assert_eq!(view.state, ViewState::Failed(duplicate));
    assert!(!view.has_unsent_completions());
}

// Catches a waiting completion that leaves a shown View asleep, and a hidden View that holds it back to a timer of its guest
// set a minute ahead or to the whole second after its last hidden frame
#[test]
fn a_waiting_completion_wakes_a_shown_view_and_a_hidden_view_at_once() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let far_wake_us = 60 * US_PER_SECOND + FIRST_WAKE_US;
    let mut view = open_image(build_waking_frame_image(&[root], "", far_wake_us));
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert!(!view.has_unsent_completions());
    view.apply_sqes(&mut build_sqe_list(&[build_request(OP_QUERY, 1)]), false, false);
    assert!(view.has_unsent_completions());

    view.set_hidden(true);
    let mut job = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    job.run();
    view.adopt_hidden_render(job, HIDDEN_RUN_US);
    assert!(!view.has_unsent_completions());
    assert_eq!(view.calculate_hidden_due_at_us(0), Some(far_wake_us));
    view.apply_sqes(&mut build_sqe_list(&[build_request(OP_QUERY, 2)]), false, false);
    assert_eq!(view.calculate_hidden_due_at_us(0), Some(0));
}

// Catches a chunk of a stream that leaves a hidden View asleep while a read of its guest waits for it, and a chunk with no
// read out that wakes the View before its guest asks for one
#[test]
fn a_chunk_with_a_read_out_wakes_a_hidden_view_at_once_and_one_without_leaves_it_asleep() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let far_wake_us = 60 * US_PER_SECOND + FIRST_WAKE_US;
    let build_chunk = |len| CallResult {
        outcome: CQE_OUTCOME_OK,
        flags: CQE_MORE,
        body: vec![7; len],
        body_len_hint: u32::MAX,
        ..CallResult::default()
    };
    for has_read in [true, false] {
        let mut view = open_image(build_waking_frame_image(&[root], "", far_wake_us));
        let (client, sent) = build_recording_client();
        view.attach_test_origin(client);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.apply_test_requests(&[build_request(OP_STREAM_OPEN, 1)]);
        let ticket = sent.collect().calls[0].0;
        assert!(view.complete_call(ticket, build_chunk(0)));
        view.set_hidden(true);
        let mut job = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
        job.run();
        view.adopt_hidden_render(job, HIDDEN_RUN_US);
        if has_read {
            let read = Sqe {
                handle: 1,
                recv_offset: 200,
                ..build_request(OP_STREAM_READ, 2)
            };
            view.apply_test_requests(&[read]);
        }
        assert_eq!(view.calculate_hidden_due_at_us(0), Some(far_wake_us), "{has_read}");
        assert!(view.complete_call(ticket, build_chunk(8)), "{has_read}");
        let expected = if has_read { 0 } else { far_wake_us };
        assert_eq!(view.calculate_hidden_due_at_us(0), Some(expected), "{has_read}");
    }
}

// Catches the end of a stream that waits for the guest outside the count of `MAX_OPEN_STREAMS`, which lets the opens of
// the frame it reached take its slot while a cancel of its read puts the stream back, up to twice the limit, a cancelled
// chunk of a closed stream that keeps its slot, and a cancel that loses the last chunk or the end for the next reads
#[test]
fn a_cancel_of_a_read_whose_end_waits_keeps_the_streams_at_the_limit_and_the_next_reads_take_the_end() {
    let count = MAX_OPEN_STREAMS as u32;
    let image = build_stepping_requesting_frame_image(b"/s", |path, heap| {
        let place = |region: u32, index: u32| heap + region * 4096 + index * 64;
        let open = |user_data: u32, recv_offset| Sqe {
            path_offset: path,
            recv_offset,
            ..build_request(OP_STREAM_OPEN, u64::from(user_data))
        };
        let read = |user_data: u32, handle, recv_offset| Sqe {
            handle,
            path_offset: 0,
            path_len: 0,
            recv_offset,
            ..build_request(OP_STREAM_READ, u64::from(user_data))
        };
        let close = Sqe {
            handle: CLOSED_STREAM,
            ..build_request(OP_CANCEL, 0)
        };
        let streams = 1..=count;
        let kept = (1..=count).filter(|&n| n != CLOSED_STREAM);
        vec![
            streams.clone().map(|n| open(n, place(0, n))).collect(),
            streams.clone().map(|n| read(100 + n, n, place(1, n))).collect(),
            [close]
                .into_iter()
                .chain(streams.map(|n| open(200 + n, place(2, n))))
                .chain(kept.clone().map(|n| build_request(OP_CANCEL, u64::from(100 + n))))
                .collect(),
            kept.map(|n| read(300 + n, n, place(3, n))).collect(),
            vec![read(401, LAST_CHUNK_STREAM, place(1, 0)), open(400, place(2, 0))],
            Vec::new(),
        ]
    });
    let mut view = open_image(image);
    let (client, sent) = build_recording_client();
    view.attach_test_origin(client);
    let read_answers = |view: &View| {
        let context = view.read_guest_frame_context();
        (view
            .read_guest_array::<Cqe>(context.cqe_offset, context.cqe_count)
            .iter())
        .map(|cqe| (cqe.user_data, cqe.outcome, cqe.code, cqe.flags & CQE_MORE, cqe.handle))
        .collect::<Vec<_>>()
    };
    let count_records = |view: &View| view.guest().unwrap().net.as_ref().unwrap().count_stream_records();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let tickets: Vec<u64> = sent.collect().calls.iter().map(|call| call.0).collect();
    let head = CallResult {
        flags: CQE_MORE,
        ..CallResult::default()
    };
    for &ticket in &tickets {
        assert!(view.complete_call(ticket, head.clone()));
    }
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let handles: Vec<u32> = read_answers(&view).iter().map(|answer| answer.4).collect();
    assert_eq!(handles, (1..=count).collect::<Vec<_>>());
    assert_eq!(sent.collect().reads.len(), MAX_OPEN_STREAMS);

    let mut job = dispatch_routed_job(&mut view);
    let chunk = |bytes: &[u8]| CallResult {
        flags: CQE_MORE,
        body: bytes.to_vec(),
        ..CallResult::default()
    };
    for (n, &ticket) in (1..=count).zip(&tickets) {
        match n {
            LAST_CHUNK_STREAM => {
                assert!(view.complete_call(ticket, chunk(b"last")));
                assert!(view.complete_call(ticket, CallResult::default()));
            }
            CLOSED_STREAM => assert!(view.complete_call(ticket, chunk(b"more"))),
            _ => assert!(view.complete_call(ticket, CallResult::default())),
        }
    }
    job.run();
    view.adopt_render(job, None, &mut FrameTimings::default());
    assert_eq!(sent.collect().calls.len(), 1);
    assert_eq!(count_records(&view), MAX_OPEN_STREAMS);

    view.render(FrameContext::default(), &mut FrameTimings::default());
    let answer_of_read = |n: u32| match n {
        CLOSED_STREAM => (u64::from(100 + n), CQE_OUTCOME_CANCELLED, 0, 0, 0),
        _ => (u64::from(100 + n), CQE_OUTCOME_CANCELLED, 0, CQE_MORE, n),
    };
    let refused = (2..=count).map(|n| {
        (
            u64::from(200 + n),
            CQE_OUTCOME_TRANSPORT_ERROR,
            TRANSPORT_ERR_TOO_MANY_OPS,
            0,
            0,
        )
    });
    assert_eq!(
        read_answers(&view),
        (1..=count).map(answer_of_read).chain(refused).collect::<Vec<_>>()
    );

    view.render(FrameContext::default(), &mut FrameTimings::default());
    let answer_of_read = |n: u32| match n {
        LAST_CHUNK_STREAM => (u64::from(300 + n), CQE_OUTCOME_OK, 0, CQE_MORE, n),
        _ => (u64::from(300 + n), CQE_OUTCOME_OK, 0, 0, 0),
    };
    let ends: Vec<_> = (1..=count)
        .filter(|&n| n != CLOSED_STREAM)
        .map(answer_of_read)
        .collect();
    assert_eq!(read_answers(&view), ends);
    let last_chunk_at = view.read_heap_offset() + 3 * 4096 + LAST_CHUNK_STREAM * 64;
    assert_eq!(view.read_guest_array::<u8>(last_chunk_at, 4), b"last");
    assert_eq!(sent.collect().calls.len(), 1);

    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert_eq!(read_answers(&view), [(401, CQE_OUTCOME_OK, 0, 0, 0)]);
    assert_eq!(count_records(&view), 2);
}

// Catches a push without an activation that fills the history, an activation a push does not spend, a replace that scrolls
// the page to its top, a push to a new path whose reset waits for a later frame, a refused route that moves the View or leaves
// the Console without its line, a route equal to the one on screen that counts as a change or spends the activation, and a
// route change of the guest whose frame goes out ahead of the screen
#[test]
fn a_route_request_pushes_once_for_each_activation_and_writes_a_refused_route_into_the_console() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let start = view.to_entry().address;
    let previous_address = |view: &View| view.history().peek(-1).map(|entry| entry.address.clone());
    view.has_immediate_input = false;
    view.input.has_push_activation = true;
    view.apply_sqes(&mut build_route_list(b"/a", 0), false, false);
    assert_eq!(view.guest().unwrap().route, "/a");
    assert_eq!(previous_address(&view), Some(start.clone()));
    assert!(!view.input.has_push_activation && !view.has_immediate_input);
    assert!(view.pending_scroll.is_none());

    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.apply_sqes(&mut build_route_list(b"?page=2", 0), false, false);
    assert_eq!(view.guest().unwrap().route, "/a?page=2");
    assert_eq!(previous_address(&view), Some(start.clone()));
    assert!(view.pending_scroll.is_none() && view.input.scrolls.target().is_none());

    view.input.has_push_activation = true;
    let changes = view.route_changes;
    view.apply_sqes(&mut build_route_list(b"?page=2", SQE_REPLACE_ROUTE), false, false);
    assert_eq!(view.route_changes, changes);
    assert!(view.input.has_push_activation);

    let lines = view.console().lines().len();
    let mut refused = [
        build_route_list(b"nak://example.org/other", 0),
        build_route_list(b"/a/../b", 0),
        build_route_list(b"/\xFF", 0),
    ];
    for list in &mut refused {
        view.apply_sqes(list, false, false);
    }
    assert_eq!(view.console().lines().len(), lines + refused.len());
    assert_eq!(view.guest().unwrap().route, "/a?page=2");
    assert_eq!(view.route_changes, changes);
    assert!(view.input.has_push_activation);
}

// Catches a frame dispatched before a press that spends the activation of the press, so its navigation pushes and the
// frame the press reaches replaces
#[test]
fn a_frame_dispatched_before_a_press_replaces_and_the_frame_of_the_press_pushes() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let mut early = dispatch_routed_job(&mut view);
    view.input.has_push_activation = true;
    early.run();
    early.sqes = build_route_list(b"/early", 0);
    view.adopt_render(early, None, &mut FrameTimings::default());
    assert_eq!(view.guest().unwrap().route, "/early");
    assert!(view.history().peek(-1).is_none());
    assert!(view.input.has_push_activation);
    let early_address = view.to_entry().address;

    let mut pressed = dispatch_routed_job(&mut view);
    pressed.run();
    pressed.sqes = build_route_list(b"/pressed", 0);
    view.adopt_render(pressed, None, &mut FrameTimings::default());
    assert_eq!(view.guest().unwrap().route, "/pressed");
    let previous = view.history().peek(-1).map(|entry| entry.address.clone());
    assert_eq!(previous, Some(early_address));
    assert!(!view.input.has_push_activation);
}

// Catches a navigation of the guest during a load that steps from the current entry, which pushes and moves the entry the
// answer steps from
#[test]
fn a_navigation_of_the_guest_during_a_load_that_steps_replaces_its_entry() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let first = view.to_entry().address;
    move_routed_guest(&mut view, "/second", HistoryWrite::Push);
    let net = build_idle_client();
    let mut pins = build_memory_pins();
    let back = LoadRequest {
        remote: RemoteAddress::parse(ROUTED_ADDRESS).unwrap(),
        write: HistoryWrite::Step(-1),
        keeps_same_app: true,
        typed_host: None,
    };
    view.start_load(back, &net, &mut pins);
    view.input.has_push_activation = true;
    view.apply_sqes(&mut build_route_list(b"/guest", 0), false, false);
    assert_eq!(view.guest().unwrap().route, "/guest");
    let guest_entry = view.to_entry().address;
    let previous = view.history().peek(-1).map(|entry| entry.address.clone());
    assert_eq!(previous, Some(first.clone()));

    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    assert!(!view.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false));
    assert_eq!(view.guest().unwrap().route, ROUTED_GUEST_ROUTE);
    assert!(view.history().peek(-1).is_none());
    let next = view.history().peek(1).map(|entry| entry.address.clone());
    assert_eq!(next, Some(guest_entry));
}

// Catches app mode where the answer of another app of the server replaces the running app, which a link of the root
// app reaches since the server names the app only in its answer, a Reload of a stopped guest that lands the root app
// of the server, a lock that refuses its own app once the guest stops, and a Reload that refuses the app of the window
#[test]
fn app_mode_holds_a_view_on_its_app_through_a_link_and_a_reload_of_a_stopped_guest() {
    let net = build_idle_client();
    let mut pins = build_memory_pins();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let request = LoadRequest {
        remote: RemoteAddress::parse("nak://example.org/blog").unwrap(),
        write: HistoryWrite::Push,
        keeps_same_app: true,
        typed_host: None,
    };
    let mut free = open_routed_guest();
    free.start_load(request.clone(), &net, &mut pins);
    free.complete_load(Ok(build_fetched(publisher, "blog")), &mut pins, false);
    assert_eq!(free.guest().map(Guest::slug), Some("blog"));

    let mut view = open_routed_guest();
    view.lock_to_app();
    view.start_load(request, &net, &mut pins);
    assert!(!view.complete_load(Ok(build_fetched(publisher, "blog")), &mut pins, false));
    assert_eq!(view.guest().map(Guest::slug), Some("doom"));
    assert!(view.pending_load.is_none());
    let lines = view.console().lines();
    assert!(lines.iter().any(|line| line.text == APP_MODE_REFUSAL_LINE), "{lines:?}");

    view.state = ViewState::Throttled;
    view.reload(&net, &mut pins);
    view.complete_load(Ok(build_fetched(publisher, "")), &mut pins, false);
    assert!(view.guest().is_none());
    assert_eq!(view.state, ViewState::Failed(ViewError::Load(LoadError::OtherApp)));
    let inside = GuestAddress::Remote(RemoteAddress::parse("nak://example.org/doom/next").unwrap());
    let outside = GuestAddress::Remote(RemoteAddress::parse("nak://example.org/blog").unwrap());
    assert!(view.opens_locked_app(&inside, None));
    assert!(!view.opens_locked_app(&outside, None));

    view.reload(&net, &mut pins);
    view.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false);
    assert_eq!(view.guest().map(Guest::slug), Some("doom"));
}

// Catches a bundle whose windows share the taskbar button of `nak --app` of the same app, whose pin then starts nak,
// and an id of a bundle that differs between two starts of it
#[test]
fn a_bundle_groups_apart_from_the_same_app_in_nak_on_the_taskbar_and_keeps_its_id() {
    let dir = TempDir::create("view-bundle-taskbar");
    let image = counted_loop_image(1);
    let path = dir.path.join("app.nak");
    fs::write(&path, &image).unwrap();
    let open_bundle = || {
        let net = build_idle_client();
        let app = BundleApp {
            image: image.clone(),
            assets: None,
            title: "App".to_owned(),
        };
        net.local_files().hold_bundle(Arc::new(app));
        let mut view = View::open_bundle(ROOT_ROUTE, &net).unwrap();
        view.lock_to_app();
        view.find_taskbar_app().unwrap()
    };
    let mut file = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    file.lock_to_app();
    let file = file.find_taskbar_app().unwrap();
    let [first, second] = [open_bundle(), open_bundle()];
    assert_eq!(first.id, second.id);
    assert_ne!(first.id, file.id);
    assert!(first.id.starts_with(WINDOW_APP_ID_PREFIX), "{}", first.id);
    assert_eq!(first.relaunch_address, None);
    assert_eq!(file.relaunch_address, Some(path.to_string_lossy().into_owned()));
}

// Catches two documents of two folders that share a taskbar button, since the one viewer runs them both, whose pin then
// opens the other one, two windows on one folder that do not share it, and a pin with the escaped name that the bar shows
#[test]
fn documents_group_on_the_taskbar_by_their_folder() {
    let dir = TempDir::create("view-document-taskbar");
    let find_app = |[folder, name]: [&str; 2]| {
        let path = dir.path.join(folder).join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, "text").unwrap();
        let mut view = View::open_local(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
        view.lock_to_app();
        let app = view.find_taskbar_app().unwrap();
        assert_eq!(app.relaunch_address, Some(path.to_string_lossy().into_owned()));
        app.id
    };
    let [first, beside, other, _] = [
        ["a", "todo.md"],
        ["a", "notes.md"],
        ["b", "todo.md"],
        ["b", "a\u{202E}b.md"],
    ]
    .map(find_app);
    assert_eq!(first, beside);
    assert_ne!(first, other);
}

// Catches the path of a document with two separators at the root of a drive or with the ones of a route on Windows, and
// one whose name drops the folder
#[test]
fn the_path_of_a_document_has_the_separators_of_the_system_and_stays_under_its_folder() {
    let [root, folder, nested, drive] = if cfg!(windows) {
        [r"D:\", r"D:\.notes.md", r"D:\.a\b c.md", r"D:\C:x.md"]
    } else {
        ["/", "/.notes.md", "/.a/b c.md", "/C:x.md"]
    };
    for (route, shown) in [("/.notes.md", folder), ("/.a/b%20c.md#top", nested), ("/C:x.md", drive)] {
        assert_eq!(find_document_path(Path::new(root), route).to_str(), Some(shown));
    }
    let share = r"\\?\UNC\server\notes";
    for (canonical, shown) in [(r"\\?\D:\notes", r"D:\notes"), (share, share), ("/notes", "/notes")] {
        assert_eq!(strip_verbatim_prefix(Path::new(canonical)).to_str(), Some(shown));
    }
}

// Catches a taskbar id of a remote app that differs between two of its routes, stays on the host once the app lands,
// or goes back to the host when a Reload of the stopped guest fails
#[test]
fn a_remote_app_takes_the_taskbar_id_of_its_app_when_it_lands_and_keeps_it() {
    let net = build_idle_client();
    let mut pins = build_memory_pins();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let open = |address: &str, pins: &mut PinStore| {
        let mut view = View::open_remote(RemoteAddress::parse(address).unwrap(), &net, pins);
        view.lock_to_app();
        view
    };
    let find_id = |view: &View| view.find_taskbar_app().map(|app| app.id);
    let mut view = open("nak://example.org/doom/level", &mut pins);
    let mut other_route = open("nak://example.org/doom", &mut pins);
    let host_id = find_id(&view);
    assert!(host_id.is_some());
    assert_eq!(find_id(&other_route), host_id);

    view.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false);
    other_route.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false);
    let app_id = find_id(&view);
    assert_ne!(app_id, host_id);
    assert_eq!(find_id(&other_route), app_id);
    assert_eq!(
        view.find_taskbar_app().and_then(|app| app.relaunch_address),
        Some("nak://example.org/doom/level".to_owned())
    );

    view.state = ViewState::Throttled;
    view.reload(&net, &mut pins);
    view.complete_load(Ok(build_fetched(publisher, "")), &mut pins, false);
    assert_eq!(view.state, ViewState::Failed(ViewError::Load(LoadError::OtherApp)));
    assert_eq!(find_id(&view), app_id);
}

// Catches app mode that shows the list of apps a server answers at its address, whose rows all fail in a locked window
#[test]
fn app_mode_fails_the_list_of_apps_of_a_server() {
    let remote = RemoteAddress::parse("nak://example.org/").unwrap();
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(remote, &build_idle_client(), &mut pins);
    view.lock_to_app();
    let catalog = FetchedCatalog {
        apps: build_catalog_apps(2),
        hidden_apps: 0,
        publisher: PublisherChain::from_chain(nak_pack::derive_pubkey(&TEST_KEY), None),
    };
    assert!(view.complete_load(Ok(Fetched::Catalog(catalog)), &mut pins, false));
    assert!(view.catalog().is_none());
    assert_eq!(view.state, ViewState::Failed(ViewError::Load(LoadError::OtherApp)));
}

// Catches a route request of a hidden View that the View drops, and one that cancels a load the person started
#[test]
fn a_route_request_of_a_hidden_view_changes_its_route_and_leaves_a_waiting_load() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.set_hidden(true);
    let mut pins = build_memory_pins();
    let request = LoadRequest {
        remote: RemoteAddress::parse("nak://example.org/elsewhere").unwrap(),
        write: HistoryWrite::Push,
        keeps_same_app: false,
        typed_host: None,
    };
    view.start_load(request, &build_idle_client(), &mut pins);
    assert!(view.pending_load.is_some());
    let mut hidden = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    hidden.run();
    hidden.sqes = build_route_list(b"/hidden", 0);
    view.adopt_hidden_render(hidden, HIDDEN_RUN_US);
    assert_eq!(view.guest().unwrap().route, "/hidden");
    assert!(view.pending_load.is_some());
}

// Catches a scroll the guest asks for that arms over the scroll of a navigation, one that a hidden frame arms, and one that
// arms without its glide
#[test]
fn a_scroll_request_arms_only_on_screen_where_the_navigations_of_its_frame_did_not_arm_a_target() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.input.scrolls.clear_target();
    let element = ScrollTarget::Element {
        id: nak_ui::id("target"),
        align: ScrollAlign::Start,
    };
    let scroll = Sqe {
        user_data: nak_ui::id("target"),
        op: OP_SCROLL_INTO_VIEW,
        flags: SQE_SCROLL_START,
        ..Sqe::default()
    };
    let adopt_with_scroll = |view: &mut View| {
        let mut job = dispatch_routed_job(view);
        job.run();
        job.sqes = build_sqe_list(&[scroll]);
        view.adopt_render(job, None, &mut FrameTimings::default());
    };
    move_routed_guest(&mut view, "/level?x=1#z", HistoryWrite::Push);
    adopt_with_scroll(&mut view);
    let fragment = ScrollTarget::from_fragment("z");
    assert_eq!(view.input.scrolls.target(), Some(&fragment));
    view.input.scrolls.clear_target();
    adopt_with_scroll(&mut view);
    assert_eq!(view.input.scrolls.target(), Some(&element));
    assert!(view.input.scrolls.allows_target_glide());

    view.input.scrolls.clear_target();
    view.set_hidden(true);
    let mut hidden = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    hidden.run();
    hidden.sqes = build_sqe_list(&[scroll]);
    view.adopt_hidden_render(hidden, HIDDEN_RUN_US);
    assert_eq!(view.input.scrolls.target(), None);
}

// Catches a navigation or a scroll of a frame drawn on a route the Host left since that moves the View, writes the history or
// spends the activation, and a network request of that frame that the View drops
#[test]
fn a_frame_drawn_before_a_route_change_of_the_host_keeps_its_requests_and_drops_its_navigations() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.input.scrolls.clear_target();
    let mut stale = dispatch_routed_job(&mut view);
    let entry_before = view.history().peek(0).map(|entry| entry.address.clone());
    move_routed_guest(&mut view, "/host", HistoryWrite::Push);
    let host_address = view.to_entry().address;
    view.input.has_push_activation = true;
    stale.run();
    let mut list = build_route_list(b"/guest", 0);
    let scroll = Sqe {
        user_data: nak_ui::id("target"),
        op: OP_SCROLL_INTO_VIEW,
        ..Sqe::default()
    };
    list.push(scroll, &[]);
    list.push(build_request(OP_QUERY, 1), b"/a");
    stale.sqes = list;
    view.adopt_render(stale, None, &mut FrameTimings::default());
    assert_eq!(view.guest().unwrap().route, "/host");
    let previous = view.history().peek(-1).map(|entry| entry.address.clone());
    assert_eq!(previous, entry_before);
    assert_eq!(view.history().peek(0).map(|entry| &entry.address), Some(&host_address));
    assert!(view.input.has_push_activation);
    assert_eq!(view.input.scrolls.target(), None);
    assert_eq!(view.guest().unwrap().requests().rows().len(), 1);
}

// Catches a first frame of an instance that leaves a route change made before it untold, so the next frame tells it again,
// a navigation of that frame that the View drops as drawn on a route it left, and an opening frame of an instance that
// rendered, after a switch of its engine, that does not carry the flag of a change
#[test]
fn the_first_frame_of_an_instance_tells_a_route_change_made_before_it() {
    for navigates in [false, true] {
        let mut view = open_routed_guest();
        move_routed_guest(&mut view, "/host", HistoryWrite::Replace);
        let mut opening = view
            .dispatch_render(
                FrameContext::default(),
                true,
                &SettingsState::default(),
                &mut FrameTimings::default(),
            )
            .expect("a guest View that holds its instance hands out a job");
        assert_eq!(opening.context.input_flags & FRAME_INPUT_ROUTE_CHANGED, 0);
        assert_eq!(read_job_route(&opening), b"/host");
        opening.run();
        if navigates {
            opening.sqes = build_route_list(b"/guest", 0);
        }
        view.adopt_render(opening, None, &mut FrameTimings::default());
        let route = if navigates { "/guest" } else { "/host" };
        assert_eq!(view.guest().unwrap().route, route);
        if !navigates {
            let next = dispatch_routed_job(&mut view);
            assert_eq!(next.context.input_flags & FRAME_INPUT_ROUTE_CHANGED, 0);
        }
    }
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    move_routed_guest(&mut view, "/host", HistoryWrite::Replace);
    let switched = view
        .dispatch_render(
            FrameContext::default(),
            true,
            &SettingsState::default(),
            &mut FrameTimings::default(),
        )
        .expect("a guest View that holds its instance hands out a job");
    assert_ne!(switched.context.input_flags & FRAME_INPUT_ROUTE_CHANGED, 0);
}

// Catches a navigation of a click frame whose reset waits for a later frame, a scroll request of the same frame that waits
// behind it, and an element that a second solve brings into view
#[test]
fn a_click_frame_that_navigates_to_a_new_path_resets_and_lands_at_the_element_it_asks_for_in_one_solve() {
    let view_rect = ClipRect::from_viewport(0, 0, 800, 600);
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.clear_scroll_target();
    view.input.scrolls.is_smooth = false;
    let write_page = |view: &mut View| {
        let rows = [40; SCROLLED_ROWS];
        write_anchored_page(view, FAR_PAGE_BOXES, &rows, Style::new().scroll_y());
    };
    write_page(&mut view);
    solve_list_view(&mut view, view_rect);
    view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 300);
    let entry_before = view.history().peek(0).map(|entry| entry.address.clone());
    let row = item_id(ANCHORED_ROW_ID_NAME, 0);
    let scroll = Sqe {
        user_data: row,
        op: OP_SCROLL_INTO_VIEW,
        flags: SQE_SCROLL_START,
        ..Sqe::default()
    };
    view.input.has_push_activation = true;
    let mut click = dispatch_routed_job(&mut view);
    click.run();
    let mut list = build_route_list(b"/other", 0);
    list.push(scroll, &[]);
    click.sqes = list;
    view.adopt_render(click, None, &mut FrameTimings::default());
    assert_eq!(view.guest().unwrap().route, "/other");
    let previous = view.history().peek(-1).map(|entry| entry.address.clone());
    assert_eq!(previous, entry_before);
    assert_eq!(view.input.scrolls.find_offset(ANCHORED_PAGE), [0; 2]);
    assert!(view.pending_scroll.is_none());

    write_page(&mut view);
    solve_list_view(&mut view, view_rect);
    assert_eq!(view.input.scrolls.target(), None);
    let row_rect = view.solver.node_rect(find_element(&view.solver, row));
    assert!(row_rect.y >= view_rect.min_y && row_rect.y + row_rect.h <= view_rect.max_y);
}

// Catches a replace of the guest that drops the offsets of a new path, scrolls to the element of its fragment, or arms a
// target
#[test]
fn a_replace_of_the_guest_keeps_the_offsets_for_a_fragment_and_for_a_new_path() {
    let view_rect = ClipRect::from_viewport(0, 0, 800, 600);
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.clear_scroll_target();
    let rows = [40; SCROLLED_ROWS];
    write_anchored_page(&mut view, FAR_PAGE_BOXES, &rows, Style::new().scroll_y());
    solve_list_view(&mut view, view_rect);
    view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 300);
    for route in [&b"#anchored_row-3"[..], b"/new"] {
        let mut job = dispatch_routed_job(&mut view);
        job.run();
        job.sqes = build_route_list(route, SQE_REPLACE_ROUTE);
        view.adopt_render(job, None, &mut FrameTimings::default());
        assert_eq!(view.input.scrolls.find_offset(ANCHORED_PAGE), [0, 300]);
        assert!(view.pending_scroll.is_none() && view.input.scrolls.target().is_none());
    }
    assert_eq!(view.guest().unwrap().route, "/new");
}

// Catches a replace of the guest, or a navigation without an activation, in the frame that tells a link of the Host that
// drops the fragment of the link
#[test]
fn a_replace_of_the_same_path_in_the_frame_that_tells_a_link_keeps_the_fragment_of_the_link() {
    for flags in [SQE_REPLACE_ROUTE, 0] {
        let mut view = open_routed_guest();
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.input.scrolls.clear_target();
        move_routed_guest(&mut view, "/docs#install", HistoryWrite::Push);
        let mut told = dispatch_routed_job(&mut view);
        told.run();
        told.sqes = build_route_list(b"/docs", flags);
        view.adopt_render(told, None, &mut FrameTimings::default());
        assert_eq!(view.guest().unwrap().route, "/docs");
        assert_eq!(
            view.input.scrolls.target(),
            Some(&ScrollTarget::from_fragment("install")),
            "flags {flags}"
        );
    }
}

// Catches a navigation of a hidden frame written as a replace of the same path that drops the offsets a Back left waiting
#[test]
fn a_hidden_replace_of_the_same_path_keeps_the_offsets_a_back_left_waiting() {
    let view_rect = ClipRect::from_viewport(0, 0, 800, 600);
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.clear_scroll_target();
    let rows = [40; SCROLLED_ROWS];
    write_anchored_page(&mut view, FAR_PAGE_BOXES, &rows, Style::new().scroll_y());
    solve_list_view(&mut view, view_rect);
    view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 300);
    move_routed_guest(&mut view, "/second", HistoryWrite::Push);
    view.set_hidden(true);
    move_routed_guest(&mut view, "/level?x=1#y", HistoryWrite::Step(-1));
    let mut hidden = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    hidden.run();
    hidden.sqes = build_route_list(b"?x=2", 0);
    view.adopt_hidden_render(hidden, HIDDEN_RUN_US);
    assert_eq!(view.guest().unwrap().route, "/level?x=2");
    let waiting = view.pending_scroll.as_ref().and_then(|pending| pending.target.as_ref());
    let keeps_offset = matches!(
        waiting,
        Some(ScrollTarget::Offsets(saved)) if saved.offsets.iter().any(|pair| pair.offset == [0, 300])
    );
    assert!(keeps_offset, "{waiting:?}");
}

// Catches a navigation of a hidden frame whose scroll the View drops or arms while the View is hidden
#[test]
fn the_navigation_of_a_hidden_frame_arms_its_scroll_with_the_first_frame_on_screen() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.input.scrolls.clear_target();
    view.set_hidden(true);
    let mut hidden = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    hidden.run();
    hidden.sqes = build_route_list(b"#w", 0);
    view.adopt_hidden_render(hidden, HIDDEN_RUN_US);
    assert_eq!(view.guest().unwrap().route, "/level?x=1#w");
    assert_eq!(view.input.scrolls.target(), None);
    view.set_hidden(false);
    let shown = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, shown);
    assert_eq!(view.input.scrolls.target(), Some(&ScrollTarget::from_fragment("w")));
}

// Catches a route that names the route the guest sees in another form of its address and counts as a change
#[test]
fn a_route_that_resolves_to_the_route_the_guest_sees_does_not_change_it() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    move_routed_guest(&mut view, "/", HistoryWrite::Push);
    assert_eq!(view.guest().unwrap().route, "/");
    let changes = view.route_changes;
    view.apply_sqes(&mut build_route_list(b"/", 0), false, false);
    assert_eq!(view.route_changes, changes);
}

// Catches a request for an element in sight that ends a running glide, and one that unsticks a list that fits, so the list
// stays at its top once its rows overflow
#[test]
fn a_request_for_an_element_in_sight_keeps_a_glide_and_the_stick_to_the_bottom() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let request = |view: &mut View, number| {
        let id = item_id(ANCHORED_ROW_ID_NAME, number);
        let target = ScrollTarget::Element {
            id,
            align: ScrollAlign::Nearest,
        };
        view.input.scrolls.arm_target(target, true);
        solve_list_view(view, rect);
    };
    let mut view = View::from_page(HostPage::Home);
    view.input.scrolls.is_smooth = true;
    write_anchored_page(&mut view, 0, &[40; SCROLLED_ROWS], Style::new().scroll_y());
    solve_list_view(&mut view, rect);
    assert!(view.scroll_target_by_wheel(PAGE_SCROLL_BAR, -200, true));
    view.advance_glides(Duration::from_millis(8));
    solve_list_view(&mut view, rect);
    let destination = view.input.scrolls.calculate_glide_destination(PAGE_SCROLL_BAR);
    request(&mut view, 15);
    assert!(view.input.scrolls.is_gliding(PAGE_SCROLL_BAR));
    assert_eq!(
        view.input.scrolls.calculate_glide_destination(PAGE_SCROLL_BAR),
        destination
    );

    let mut view = View::from_page(HostPage::Home);
    let stuck = Style::new().stick_to_bottom();
    write_anchored_page(&mut view, 0, &[40; 5], stuck);
    solve_list_view(&mut view, rect);
    request(&mut view, 4);
    write_anchored_page(&mut view, 0, &[40; SCROLLED_ROWS], stuck);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), SCROLLED_ROWS as i32 * 40 - 300);
}

// Catches a request repeated in the next frame that starts the glide again from rest, and one that leaves a wheel glide
// that carries its element out of sight
#[test]
fn a_request_for_an_element_is_judged_where_the_glide_lands() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let open = || {
        let mut view = View::from_page(HostPage::Home);
        view.input.scrolls.is_smooth = true;
        write_box_page(&mut view);
        solve_list_view(&mut view, rect);
        view
    };
    let request = |view: &mut View, number, align| {
        let id = item_id(GLIDE_BOX_ID_NAME, number);
        view.input.scrolls.arm_target(ScrollTarget::Element { id, align }, true);
        solve_list_view(view, rect);
    };
    let step = |view: &mut View| {
        view.advance_glides(Duration::from_millis(8));
        solve_list_view(view, rect);
    };
    let [mut repeated, mut once] = [open(), open()];
    for view in [&mut repeated, &mut once] {
        request(view, 50, ScrollAlign::Start);
        step(view);
    }
    request(&mut repeated, 50, ScrollAlign::Start);
    step(&mut repeated);
    step(&mut once);
    let read_offset = |view: &View| view.input.scrolls.find_offset(ANCHORED_PAGE)[VERTICAL];
    assert_eq!(read_offset(&repeated), read_offset(&once));
    let destination = |view: &View| view.input.scrolls.calculate_glide_destination(PAGE_SCROLL_BAR);
    assert_eq!(destination(&repeated), 50 * GLIDE_BOX_H);

    let mut view = open();
    assert!(view.scroll_target_by_wheel(PAGE_SCROLL_BAR, -2000, true));
    step(&mut view);
    request(&mut view, 2, ScrollAlign::Nearest);
    assert_eq!(destination(&view), 2 * GLIDE_BOX_H);
}

// Catches a request that moves a list that fits only on x and unsticks it from its bottom on y
#[test]
fn a_request_that_moves_only_x_keeps_a_list_that_fits_stuck_to_its_bottom() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let far_cell = nak_ui::id("far_cell");
    let write_list = |view: &mut View, rows: usize| {
        capture_host_frame(&mut view.solver, |ui| {
            let list = Style::new().col().w(400).h(300).scroll_x().scroll_y().stick_to_bottom();
            ui.container(list.id(SCROLLED_LIST), |ui| {
                ui.container(Style::new().row().w(1200).h(40), |ui| {
                    ui.element(Style::new().w(1000).h(40));
                    ui.element(Style::new().w(100).h(40).id(far_cell));
                });
                for _ in 0..rows {
                    ui.element(Style::new().w(400).h(40));
                }
            });
        });
        view.has_unsolved_frame = true;
    };
    let mut view = View::from_page(HostPage::Home);
    write_list(&mut view, 2);
    solve_list_view(&mut view, rect);
    let target = ScrollTarget::Element {
        id: far_cell,
        align: ScrollAlign::Nearest,
    };
    view.input.scrolls.arm_target(target, true);
    solve_list_view(&mut view, rect);
    assert!(view.input.scrolls.find_offset(SCROLLED_LIST)[0] > 0);
    write_list(&mut view, SCROLLED_ROWS);
    solve_list_view(&mut view, rect);
    let max = view.calculate_max_scroll(LIST_SCROLL_BAR);
    assert!(max > 0);
    assert_eq!(read_list_scroll(&view), max);
}

// Catches a walk that scrolls the page under an open listbox or a modal to bring an item of that layer to the start
#[test]
fn a_request_for_an_item_of_a_top_layer_leaves_the_page_under_it() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let select = nak_ui::id("select");
    for is_modal in [false, true] {
        let item = if is_modal {
            item_id("modal_item", 3)
        } else {
            option_id(select, 4)
        };
        let mut view = View::from_page(HostPage::Home);
        capture_host_frame(&mut view.solver, |ui| {
            ui.container(Style::new().col().scroll_y().id(ANCHORED_PAGE), |ui| {
                ui.element(Style::new().w(800).h(1000));
                if is_modal {
                    ui.modal(nak_ui::id("backdrop"), 400, |ui| {
                        for number in 0..4 {
                            let id = item_id("modal_item", number);
                            ui.element(Style::new().w(100).h(40).id(id));
                        }
                    });
                } else {
                    ui.select(select, &["One", "Two", "Three", "Four", "Five"], 0, true);
                }
                ui.element(Style::new().w(800).h(3000));
            });
        });
        view.has_unsolved_frame = true;
        solve_list_view(&mut view, rect);
        view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 800);
        solve_list_view(&mut view, rect);
        let target = ScrollTarget::Element {
            id: item,
            align: ScrollAlign::Start,
        };
        view.input.scrolls.arm_target(target, true);
        solve_list_view(&mut view, rect);
        assert_eq!(view.input.scrolls.find_offset(ANCHORED_PAGE), [0, 800]);
        let item_rect = view.solver.node_rect(find_element(&view.solver, item));
        assert!(item_rect.y >= rect.min_y && item_rect.y + item_rect.h <= rect.max_y);
    }
}

// Catches a jump to a far row whose glide starts over rows the window did not write, so the guest is woken at once
#[test]
fn a_jump_to_a_far_row_glides_over_written_rows() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let row_h = VIRTUAL_ROW_ESTIMATE;
    let (mut view, mut guest) = open_virtual_list(VirtualGuest::new(1000, row_h as u16), rect);
    view.input.scrolls.is_smooth = true;
    let row = 800;
    let reach = (4 * u32::from(VIRTUAL_LIST_H)).div_ceil(row_h);
    guest.range = [row - reach, row + reach];
    guest.write(&mut view.solver);
    view.has_unsolved_frame = true;
    let target = ScrollTarget::Element {
        id: item_id(VIRTUAL_ROW_ID_NAME, row),
        align: ScrollAlign::Nearest,
    };
    view.input.scrolls.arm_target(target, true);
    solve_list_view(&mut view, rect);
    assert!(view.has_glide());
    assert!(view.solver.find_list_entry().is_none());
}

// Catches a duplicate past the limit reported as the limit, and a request past `MAX_WAITING_CQES` waiting completions that
// the View takes
#[test]
fn a_request_past_the_waiting_completions_limit_stops_the_view() {
    let mut view = open_file_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let full: Vec<_> = (1..=MAX_WAITING_CQES as u64)
        .map(|user_data| build_request(OP_QUERY, user_data))
        .collect();
    view.apply_test_requests(&full);
    assert!(view.is_running());
    view.apply_test_requests(&[build_request(OP_QUERY, 1)]);
    let duplicate = ViewError::Request(RequestError::DuplicateUserData(1));
    assert_eq!(view.state, ViewState::Failed(duplicate));

    view.state = ViewState::Running { hot_frames: None };
    view.apply_test_requests(&[build_request(OP_QUERY, MAX_WAITING_CQES as u64 + 1)]);
    let full = ViewError::Request(RequestError::TooManyCompletions);
    assert_eq!(view.state, ViewState::Failed(full));
}

// Catches a click on a section of the showcase that leaves the route as it was, a route the guest builds on its stack that
// reaches the Host cut or empty, a push that the activation of the click does not turn into an entry, and a jump to a row of
// the long list that does not write the row or does not bring it into the box
#[test]
fn the_showcase_pushes_the_route_of_a_section_and_jumps_to_a_far_row_of_its_long_list() {
    let mut view = open_showcase("showcase-route-request");
    view.render(build_gallery_context(), &mut FrameTimings::default());
    let telemetry = view.find_showcase_section("Telemetry");
    view.input.has_push_activation = true;
    press_showcase(&mut view, telemetry);
    assert_eq!(view.guest().unwrap().route, "/telemetry");
    assert!(view.history().peek(-1).is_some());

    let scroll = view.find_showcase_section("Scroll");
    press_showcase(&mut view, scroll);
    assert_eq!(view.guest().unwrap().route, "/scroll");
    view.render(build_gallery_context(), &mut FrameTimings::default());
    let [view_w, view_h] = GALLERY_VIEW.map(i32::from);
    let view_rect = ClipRect::from_viewport(0, 0, view_w, view_h);
    solve_list_view(&mut view, view_rect);
    press_showcase(&mut view, nak_ui::id("jump_to_row"));
    let row = item_id("row", 49_999);
    assert!(view.solver.elements().iter().any(|element| element.id == row));
    assert_eq!(
        view.input.scrolls.target(),
        Some(&ScrollTarget::Element {
            id: row,
            align: ScrollAlign::Start
        })
    );
    solve_list_view(&mut view, view_rect);
    assert_eq!(view.input.scrolls.target(), None);
    let row_rect = view.solver.node_rect(find_element(&view.solver, row));
    let box_rect = view
        .solver
        .node_rect(find_element(&view.solver, nak_ui::id("virtual_box")));
    assert!(row_rect.y >= box_rect.y && row_rect.y < box_rect.y + box_rect.h);
}

// Catches a fragment with a name that differs from its id, an item id read from a number that is not canonical or past
// `u32`, an empty name before the dash, and a `#top` with an id other than `TOP_FRAGMENT_ID`
#[test]
fn a_fragment_names_its_plain_id_and_its_item_id() {
    let fragment = |plain: &str, item: Option<(&str, u32)>| ScrollTarget::Fragment {
        plain: nak_ui::id(plain),
        item: item.map(|(name, index)| item_id(name, index)),
    };
    let rows = [
        ("gallery", fragment("gallery", None)),
        ("comment-42", fragment("comment-42", Some(("comment", 42)))),
        ("comment-042", fragment("comment-042", None)),
        ("a-b-7", fragment("a-b-7", Some(("a-b", 7)))),
        ("comment-", fragment("comment-", None)),
        ("-5", fragment("-5", None)),
        ("row-4294967296", fragment("row-4294967296", None)),
        ("row-0", fragment("row-0", Some(("row", 0)))),
        ("%C3%A9", fragment("\u{e9}", None)),
        ("", ScrollTarget::Top),
    ];
    for (text, target) in rows {
        assert_eq!(ScrollTarget::from_fragment(text), target, "{text}");
    }
    let top = ScrollTarget::Fragment {
        plain: TOP_FRAGMENT_ID,
        item: None,
    };
    assert_eq!(ScrollTarget::from_fragment("top"), top);
}

// Catches a target armed by a job sent before the navigation, by a hidden job, or by a job whose Pass 0 failed, and a
// target of an earlier navigation that the next one leaves armed
#[test]
fn the_scroll_of_a_navigation_arms_with_the_first_job_on_screen_after_its_route_change() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert_eq!(view.input.scrolls.target(), Some(&ScrollTarget::from_fragment("y")));
    assert!(!view.input.scrolls.allows_target_glide());

    let early = dispatch_routed_job(&mut view);
    move_routed_guest(&mut view, "/level?x=1#z", HistoryWrite::Push);
    assert_eq!(view.input.scrolls.target(), None);
    adopt_routed_job(&mut view, early);
    assert_eq!(view.input.scrolls.target(), None);
    let mut failed = dispatch_routed_job(&mut view);
    failed.run();
    failed.pass0 = Err(LayoutError::TextScratchOverflow);
    view.adopt_render(failed, None, &mut FrameTimings::default());
    assert_eq!(view.input.scrolls.target(), None);
    view.state = ViewState::Running { hot_frames: None };
    let told = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, told);
    assert_eq!(view.input.scrolls.target(), Some(&ScrollTarget::from_fragment("z")));
    assert!(view.input.scrolls.allows_target_glide());

    move_routed_guest(&mut view, "/level?x=1#w", HistoryWrite::Push);
    view.set_hidden(true);
    let mut hidden = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    hidden.run();
    view.adopt_hidden_render(hidden, HIDDEN_RUN_US);
    assert_eq!(view.input.scrolls.target(), None);
    view.set_hidden(false);
    let shown = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, shown);
    assert_eq!(view.input.scrolls.target(), Some(&ScrollTarget::from_fragment("w")));
}

// Catches a page on screen that jumps under `smooth_scroll`, a glide that starts past two heights, a first frame that
// needs a second solve, an unseen solve that spends the target, and a Back that glides
#[test]
fn a_fragment_on_the_page_on_screen_glides_and_a_returned_page_jumps() {
    let view_rect = ClipRect::from_viewport(0, 0, 800, 600);
    for is_smooth in [true, false] {
        let mut view = open_routed_guest();
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.input.scrolls.is_smooth = is_smooth;
        move_routed_guest(&mut view, "/level?x=1#anchored_row-0", HistoryWrite::Push);
        let told = dispatch_routed_job(&mut view);
        adopt_routed_job(&mut view, told);
        write_anchored_page(&mut view, FAR_PAGE_BOXES, &[40; 20], Style::new().scroll_y());
        let fonts = &mut HostFonts::with_empty_system();
        view.solve_unseen(view_rect, fonts, &mut []);
        assert!(view.input.scrolls.target().is_some());
        solve_list_view(&mut view, view_rect);
        let destination = FAR_PAGE_BOXES as i32 * 40 + 100 + 19 * 40 - 500;
        let start = calculate_glide_start(0, destination, 600, is_smooth);
        assert_eq!(view.read_root_scroll(), start);
        assert_eq!(view.calculate_root_destination(), destination);
        assert_eq!(read_list_scroll(&view), if is_smooth { 0 } else { 500 });
        assert_eq!(view.has_glide(), is_smooth);
        view.finish_glides();

        move_routed_guest(&mut view, "/level?x=1", HistoryWrite::Push);
        move_routed_guest(&mut view, "/level?x=1#anchored_row-0", HistoryWrite::Step(-1));
        let told = dispatch_routed_job(&mut view);
        adopt_routed_job(&mut view, told);
        assert!(matches!(view.input.scrolls.target(), Some(ScrollTarget::Offsets(_))));
        assert!(!view.input.scrolls.allows_target_glide());
    }
}

// Catches a reset of a new path missing or early, a fragment that forgets a waiting reset, a query change that resets, and
// saved offsets that land at the pixels of another scale
#[test]
fn a_new_path_drops_the_offsets_in_its_first_frame_and_a_return_lands_at_the_scale_of_the_view() {
    let view_rect = ClipRect::from_viewport(0, 0, 800, 600);
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.clear_scroll_target();
    let scroll_page = |view: &mut View| {
        write_anchored_page(view, 0, &[40; 20], Style::new().scroll_y());
        solve_list_view(view, view_rect);
        view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 300);
    };
    scroll_page(&mut view);
    move_routed_guest(&mut view, "/level?x=2", HistoryWrite::Push);
    let told = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, told);
    assert_eq!(view.input.scrolls.find_offset(ANCHORED_PAGE), [0, 300]);

    for routes in [&["/other"][..], &["/a", "/a#anchored_row-3"][..]] {
        scroll_page(&mut view);
        for route in routes {
            move_routed_guest(&mut view, route, HistoryWrite::Push);
        }
        assert_eq!(view.input.scrolls.find_offset(ANCHORED_PAGE), [0, 300]);
        let told = dispatch_routed_job(&mut view);
        adopt_routed_job(&mut view, told);
        assert_eq!(view.input.scrolls.find_offset(ANCHORED_PAGE), [0, 0]);
    }

    scroll_page(&mut view);
    move_routed_guest(&mut view, "/b", HistoryWrite::Push);
    view.set_scale(1250);
    move_routed_guest(&mut view, "/a#anchored_row-3", HistoryWrite::Step(-1));
    let told = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, told);
    write_anchored_page(&mut view, 0, &[40; 20], Style::new().scroll_y());
    solve_list_view(&mut view, view_rect);
    assert_eq!(view.read_root_scroll(), 375);
}

// Catches a Tab that sets back a scroll made after the last solve, on a page whose element is already in sight
#[test]
fn the_focus_keeps_a_scroll_made_after_the_last_solve() {
    let mut view = View::from_page(HostPage::Home);
    write_sticky_sections(&mut view);
    solve_list_view(&mut view, ClipRect::from_viewport(0, 0, 800, 600));
    assert!(view.scroll_root_by(-50));
    view.show_keyboard_focus(item_id(SECTION_BUTTON_ID_NAME, 2));
    assert_eq!(view.read_root_scroll(), 50);
}

// Catches a fragment that glides on a path whose first frame the guest has not drawn yet
#[test]
fn a_fragment_on_a_path_not_drawn_yet_jumps() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    for route in ["/a", "/b", "/b#sec"] {
        move_routed_guest(&mut view, route, HistoryWrite::Push);
    }
    let told = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, told);
    assert_eq!(view.input.scrolls.target(), Some(&ScrollTarget::from_fragment("sec")));
    assert!(!view.input.scrolls.allows_target_glide());
}

// Catches a Back from a new path before its first frame that saves the offsets of the old page into the entry of the new
// path, so a Forward opens the new path at them
#[test]
fn a_return_to_a_path_left_before_its_first_frame_does_not_take_the_offsets_of_the_page_before() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.clear_scroll_target();
    write_anchored_page(&mut view, 0, &[40; 20], Style::new().scroll_y());
    solve_list_view(&mut view, ClipRect::from_viewport(0, 0, 800, 600));
    view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 300);
    move_routed_guest(&mut view, "/b", HistoryWrite::Push);
    move_routed_guest(&mut view, "/level?x=1#y", HistoryWrite::Step(-1));
    move_routed_guest(&mut view, "/b", HistoryWrite::Step(1));
    let told = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, told);
    assert_eq!(view.input.scrolls.target(), None);
}

// Catches a Leave through a failure page whose load answers with a replace that drops the offsets the app was left at
#[test]
fn a_leave_through_a_failure_page_brings_the_app_back_at_its_offsets() {
    let mut pins = build_memory_pins();
    let net = build_idle_client();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let app = RemoteAddress::parse("nak://example.org/app").unwrap();
    let mut view = View::open_remote(app.clone(), &net, &mut pins);
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    write_anchored_page(&mut view, 0, &[40; 20], Style::new().scroll_y());
    solve_list_view(&mut view, ClipRect::from_viewport(0, 0, 800, 600));
    view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 300);
    let other = GuestAddress::Remote(RemoteAddress::parse("nak://example.org/other").unwrap());
    let failed = View::from_failed_load(other, LoadError::Protocol("refused".to_owned()));
    view.replace(failed, HistoryWrite::Push);
    let request = LoadRequest {
        remote: app,
        write: HistoryWrite::Leave,
        keeps_same_app: false,
        typed_host: None,
    };
    assert!(view.start_load(request, &net, &mut pins));
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let saved_page = ScrollOffset {
        id: ANCHORED_PAGE,
        offset: [0, 300],
    };
    let target = view.input.scrolls.target();
    assert!(
        matches!(target, Some(ScrollTarget::Offsets(saved)) if saved.offsets.contains(&saved_page)),
        "{target:?}"
    );
}

// Catches a Tab after a scroll since the last solve that leaves a button above the View out of sight, or that moves the page
// under a button already on screen
#[test]
fn the_focus_judges_sight_at_the_scroll_on_screen() {
    let mut view = View::from_page(HostPage::Home);
    capture_host_frame(&mut view.solver, |ui| {
        ui.container(Style::new().col().scroll_y(), |ui| {
            ui.element(Style::new().w(100).h(200));
            ui.container(Style::new().w(100).h(40), |ui| {
                ui.button(FOCUS_NEAR, "Near", Variant::Primary);
            });
            ui.element(Style::new().w(100).h(360));
            ui.container(Style::new().w(100).h(40), |ui| {
                ui.button(FOCUS_FAR, "Far", Variant::Primary);
            });
            ui.element(Style::new().w(100).h(2000));
        });
    });
    view.has_unsolved_frame = true;
    solve_list_view(&mut view, ClipRect::from_viewport(0, 0, 800, 600));
    assert!(view.scroll_root_by(-500));
    view.show_keyboard_focus(FOCUS_FAR);
    assert_eq!(view.read_root_scroll(), 500);
    view.show_keyboard_focus(FOCUS_NEAR);
    assert_eq!(view.read_root_scroll(), 200);
}

// Catches a Back onto an entry of the same path that glides because the entry did not save offsets
#[test]
fn a_back_onto_an_entry_of_the_same_path_without_offsets_jumps() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    move_routed_guest(&mut view, "/doc#sec", HistoryWrite::Push);
    move_routed_guest(&mut view, "/doc?x=1", HistoryWrite::Push);
    let told = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, told);
    move_routed_guest(&mut view, "/doc#sec", HistoryWrite::Step(-1));
    let told = dispatch_routed_job(&mut view);
    adopt_routed_job(&mut view, told);
    assert_eq!(view.input.scrolls.target(), Some(&ScrollTarget::from_fragment("sec")));
    assert!(!view.input.scrolls.allows_target_glide());
}

// Catches a failure page that saves an empty set of offsets, which a later Forward takes over the fragment of its entry
#[test]
fn a_forward_onto_an_entry_left_from_a_failure_page_lands_at_its_fragment() {
    let mut pins = build_memory_pins();
    let net = build_idle_client();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let mut view = open_routed_guest();
    let gallery = RemoteAddress::parse("nak://example.org/doom/b#gallery").unwrap();
    let failed = View::from_failed_load(
        GuestAddress::Remote(gallery.clone()),
        LoadError::Protocol("refused".to_owned()),
    );
    view.replace(failed, HistoryWrite::Push);
    let back = LoadRequest {
        remote: RemoteAddress::parse(ROUTED_ADDRESS).unwrap(),
        write: HistoryWrite::Step(-1),
        keeps_same_app: false,
        typed_host: None,
    };
    assert!(view.start_load(back, &net, &mut pins));
    view.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false);
    let forward = LoadRequest {
        remote: gallery,
        write: HistoryWrite::Step(1),
        keeps_same_app: false,
        typed_host: None,
    };
    view.start_load(forward, &net, &mut pins);
    assert!(view.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false));
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert_eq!(
        view.input.scrolls.target(),
        Some(&ScrollTarget::from_fragment("gallery"))
    );
}

// Catches a save after a job whose Pass 0 failed and cleared the solver, which loses the list stuck to its bottom
#[test]
fn a_save_after_a_failed_frame_keeps_the_containers_stuck_to_their_bottom() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.clear_scroll_target();
    let list = Style::new().scroll_y().stick_to_bottom();
    write_anchored_page(&mut view, 0, &[40; 20], list);
    solve_list_view(&mut view, ClipRect::from_viewport(0, 0, 800, 600));
    let mut failed = dispatch_routed_job(&mut view);
    failed.run();
    failed.pass0 = Err(LayoutError::TextScratchOverflow);
    view.adopt_render(failed, None, &mut FrameTimings::default());
    view.state = ViewState::Running { hot_frames: None };
    move_routed_guest(&mut view, "/next", HistoryWrite::Push);
    let saved = view.history().peek(-1).unwrap().scroll.clone().unwrap();
    assert!(saved.stuck_ids.contains(&SCROLLED_LIST), "{saved:?}");
}

// Catches a hidden frame, built apart from the frames on screen, that leaves the route out of its input region
#[test]
fn a_hidden_frame_of_a_remote_guest_carries_its_route() {
    let mut view = open_routed_guest();
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.set_hidden(true);
    let job = view
        .dispatch_hidden_render(HIDDEN_RUN_US, 0)
        .expect("a hidden guest View that holds its instance hands out a hidden frame");
    assert_eq!(read_job_route(&job), ROUTED_GUEST_ROUTE.as_bytes());
}

// Catches a badge that calls a key saved before it was, and a host pinned by a first load that its second load does not find
#[test]
fn a_first_load_of_a_public_host_reads_its_key_and_the_next_load_reads_pinned() {
    let mut pins = build_memory_pins();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let mut first = View::open_remote(parse_public_remote(), &build_idle_client(), &mut pins);
    first.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    let guest = first.guest().expect("the first load opens");
    assert_eq!(guest.key.status, KeyStatus::FirstVisit);
    assert!(guest.key.pick_tone() == Tone::Neutral);
    let badge = format!("Key {:02x}{:02x}..{:02x}", publisher[0], publisher[1], publisher[31]);
    assert_eq!(guest.key.format_status().as_deref(), Some(badge.as_str()));
    let mut second = View::open_remote(parse_public_remote(), &build_idle_client(), &mut pins);
    second.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    let guest = second.guest().expect("the second load opens");
    assert_eq!(guest.key.format_status().as_deref(), Some("Pinned"));
    assert!(guest.key.pick_tone() == Tone::Success);
}

// Catches a load whose command leaves without the saved key of its host, which the network thread then does not compare
#[test]
fn a_load_of_a_pinned_host_carries_the_saved_key_with_its_command() {
    let mut pins = build_memory_pins();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    record(&mut pins, &parse_public_remote(), publisher, 1);
    let saved = pins.validate_load(&parse_public_remote()).unwrap();
    let (net, sent) = build_recording_client();
    let view = View::open_remote(parse_public_remote(), &net, &mut pins);
    assert!(view.is_loading());
    assert_eq!(sent.take_pin(false), saved);
    assert!(saved.is_some());
}

// Catches a fetch of the symbols that leaves without the saved key of its host and reaches a server of another key
#[test]
fn a_symbol_fetch_of_a_pinned_host_carries_the_saved_key_and_leaves_the_store_as_it_was() {
    let dir = TempDir::create("view-symbols-pins");
    let mut pins = open_store(&dir);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let (net, sent) = build_recording_client();
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    sent.take_pin(false);
    let image = add_sym_hash(counted_loop_image(1), b"00010000 4 nak_render\n");
    let fetched = build_fetched_image(image, PublisherIdentity::unrotated(publisher), "app");
    view.complete_load(Ok(Fetched::App(fetched)), &mut pins, false);
    pins.wait_for_writes();
    let before = fs::read(dir.path.join(PINS_FILE_NAME)).unwrap();
    view.request_symbol_table(&net, &mut pins);
    let saved = pins.validate_load(&parse_public_remote()).unwrap();
    assert!(saved.is_some());
    assert_eq!(sent.take_pin(true), saved);
    view.finish_symbol_table(None);
    assert_eq!(fs::read(dir.path.join(PINS_FILE_NAME)).unwrap(), before);
}

#[test]
fn an_image_without_a_symbol_hash_does_not_fetch_a_symbol_table() {
    let dir = TempDir::create("view-symbols-bare");
    let mut pins = open_store(&dir);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let (net, sent) = build_recording_client();
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    sent.take_pin(false);
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    view.request_symbol_table(&net, &mut pins);
    assert!(!sent.has_command());
}

// Catches a table of another build that names the fault, and a second request or delivery of a table that lists the
// fault in the Console again.
#[test]
fn a_fetched_symbol_table_names_the_fault_only_when_it_is_of_the_build_of_the_image() {
    const TABLE: &str = "00010000 4 nak_render\n";
    const OTHER_BUILD: &str = "00010000 4 nak_paint\n";
    let image = add_sym_hash(build_panic_image(), TABLE.as_bytes());
    let publisher = PublisherIdentity::unrotated(nak_pack::derive_pubkey(&TEST_KEY));
    let (net, _sent) = build_recording_client();
    let open = || {
        let mut pins = build_memory_pins();
        let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
        let fetched = build_fetched_image(image.clone(), publisher, "app");
        view.complete_load(Ok(Fetched::App(fetched)), &mut pins, false);
        view
    };
    let crash = |view: &mut View| view.render(FrameContext::default(), &mut FrameTimings::default());
    let read_banner = |view: &mut View| {
        view.request_fault_symbol(&net, &mut build_memory_pins());
        view.finish_symbol_table(Some(TABLE.as_bytes().to_vec()));
        let lines = view.console().lines().iter();
        let stops = lines.filter(|line| line.text.starts_with("Stopped at pc ")).count();
        assert_eq!(stops, 1, "the Console lists the fault once");
        view.build_banner().expect("the guest stopped").text
    };
    let on_fault = |table: &str| {
        let mut view = open();
        crash(&mut view);
        view.request_fault_symbol(&net, &mut build_memory_pins());
        assert!(view.is_fetching_symbols());
        view.finish_symbol_table(Some(table.as_bytes().to_vec()));
        read_banner(&mut view)
    };
    let on_load = |table: &str| {
        let mut view = open();
        view.request_symbol_table(&net, &mut build_memory_pins());
        assert!(view.is_fetching_symbols());
        view.finish_symbol_table(Some(table.as_bytes().to_vec()));
        crash(&mut view);
        view.request_fault_symbol(&net, &mut build_memory_pins());
        read_banner(&mut view)
    };
    for (label, banner) in [("on fault", on_fault(TABLE)), ("on load", on_load(TABLE))] {
        assert!(banner.contains("(nak_render+0x0) in build "), "{label}: {banner}");
    }
    for (label, banner) in [("on fault", on_fault(OTHER_BUILD)), ("on load", on_load(OTHER_BUILD))] {
        assert!(banner.contains("pc 0x") && !banner.contains("+0x"), "{label}: {banner}");
    }
}

// Catches a Console or banner that lists as a caller a call the faulting function made into another function and that
// returned before the fault, and a call into the start of the faulting function or through a register that it drops.
#[test]
fn a_leaf_call_counts_as_a_caller_only_when_it_entered_the_function_of_the_fault() {
    const TABLE: &str = "00010000 32 nak_render\n";
    let at = |index: u32| ARENA_CODE_OFFSET + 4 * index;
    let publisher = PublisherIdentity::unrotated(nak_pack::derive_pubkey(&TEST_KEY));
    let (net, _sent) = build_recording_client();
    let crash = |leaf_call_pc: u32| {
        let [ra_high, ra_low] = li(RA, leaf_call_pc + 4);
        let [target_high, target_low] = li(T0, at(2));
        let code = [
            ra_high,
            ra_low,
            target_high,
            target_low,
            UNIMP,
            j(RA, (at(0) as i32) - (at(5) as i32)),
            j(RA, (at(2) as i32) - (at(6) as i32)),
            i(JALR, RA, T0, 0),
        ];
        let image = add_sym_hash(sign_code(&code), TABLE.as_bytes());
        let mut pins = build_memory_pins();
        let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
        let fetched = build_fetched_image(image, publisher, "app");
        view.complete_load(Ok(Fetched::App(fetched)), &mut pins, false);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.request_fault_symbol(&net, &mut pins);
        view.finish_symbol_table(Some(TABLE.as_bytes().to_vec()));
        let lines = view.console().lines().iter().map(|line| line.text.clone());
        lines
            .filter(|line| line.starts_with("Called from "))
            .collect::<Vec<_>>()
    };
    assert_eq!(crash(at(5)), ["Called from 0x00010014 (nak_render+0x14)"]);
    assert!(crash(at(6)).is_empty());
    assert_eq!(crash(at(7)), ["Called from 0x0001001c (nak_render+0x1c)"]);
}

// Catches a banner of a fault in the runtime that looks past an unnamed caller and names a deeper frame of the app,
// which did not call the runtime function.
#[test]
fn a_runtime_fault_names_its_first_caller_outside_the_runtime_with_or_without_a_name() {
    let table = "00001000 16 core::panicking::panic\n00002000 16 crash::app\n";
    let lookup = FaultLookup {
        sym_hash: Some(Sha256::digest(table).into()),
        pcs: vec![0x1004, 0x3000, 0x2004],
    };
    let symbols = find_fault_symbols(table.as_bytes(), &lookup);
    let frames = (lookup.pcs.iter().zip(symbols))
        .map(|(&pc, symbol)| FaultFrame { pc, symbol })
        .collect::<Vec<_>>();
    let place = format_fault_place(&frames[0], &frames[1..]);
    assert_eq!(place, "pc 0x00001004, called from 0x00003000");
    let place = format_fault_place(&frames[0], &frames[2..]);
    assert_eq!(place, "pc 0x00001004, called from 0x00002004 (crash::app+0x4)");
}

// Catches a link that replaces a saved key without a handshake, and a link mismatch that offers to trust its key
#[test]
fn a_link_key_other_than_the_pin_fails_before_its_command_leaves_and_does_not_offer_trust() {
    let mut pins = build_memory_pins();
    record(&mut pins, &parse_public_remote(), KEY_A, 1);
    let (net, loads) = build_counting_client();
    let link_key = nak_pack::derive_pubkey(&TEST_KEY);
    let mut view = View::open_remote(parse_public_remote_with_key(&link_key), &net, &mut pins);
    assert!(loads.try_recv().is_err());
    let Some((_, LoadError::PinMismatch { saved, shown, source })) = view.find_pin_failure() else {
        panic!("the link fails on the saved key: {:?}", view.state);
    };
    assert_eq!((saved.genesis, *shown, *source), (KEY_A, link_key, KeySource::Link));
    render_page(&mut view, PINNED_SECS * 1000);
    assert!(find_pin_failure_button(&view, PinFailureAction::OpenWithoutLinkKey).is_some());
    assert!(find_pin_failure_button(&view, PinFailureAction::TrustNewKey).is_none());
    assert!(view.build_banner().is_none());
}

// Catches a load proven by its link that leaves its host without a pin, so the next visit without the key is unchecked
#[test]
fn a_load_proven_by_a_link_key_pins_its_host_and_the_next_load_without_it_reads_pinned() {
    let dir = TempDir::create("view-link-pins");
    let mut pins = open_store(&dir);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let link = parse_public_remote_with_key(&publisher);
    let mut linked = View::open_remote(link, &build_idle_client(), &mut pins);
    linked.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    let guest = linked.guest().expect("the link loads");
    assert_eq!(guest.key.format_status().as_deref(), Some("Verified"));
    pins.wait_for_writes();
    let mut store = open_store(&dir);
    let saved = store.validate_load(&parse_public_remote()).unwrap();
    assert_eq!(saved.and_then(|pin| pin.host).map(|pin| pin.genesis), Some(publisher));
    let mut plain = View::open_remote(parse_public_remote(), &build_idle_client(), &mut store);
    plain.complete_load(Ok(build_fetched(publisher, "app")), &mut store, false);
    let guest = plain.guest().expect("the plain address loads");
    assert_eq!(guest.key.status, KeyStatus::Pinned);
}

// Catches a mismatch page that shows a date for a pin without a clock, or none for a pin it could date
#[test]
fn the_mismatch_page_of_a_server_dates_the_saved_key_and_offers_to_trust_the_new_one() {
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let open_page = |clock: fn() -> u64| {
        let mut pins = build_memory_pins();
        pins.replace_clock(clock);
        record(&mut pins, &parse_public_remote(), KEY_A, 1);
        let mut view = View::open_remote(parse_public_remote(), &build_idle_client(), &mut pins);
        view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
        let Some((_, LoadError::PinMismatch { source, .. })) = view.find_pin_failure() else {
            panic!("the server key fails on the saved key: {:?}", view.state);
        };
        assert_eq!(*source, KeySource::Server);
        render_page(&mut view, (PINNED_SECS + 3 * 86_400) * 1000);
        assert!(find_pin_failure_button(&view, PinFailureAction::TrustNewKey).is_some());
        assert!(view.build_banner().is_none());
        view
    };
    assert!(has_page_text(&open_page(|| PINNED_SECS), "2026-12-03"));
    assert!(!has_page_text(&open_page(|| 0), "1970-01-01"));
}

// Catches a mismatch page that leaves out the dots of one of its two keys, or shows them in the other order
#[test]
fn a_mismatch_page_shows_the_dots_of_the_saved_key_and_then_of_the_key_shown() {
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let expected = [pick_key_colors(&KEY_A), pick_key_colors(&publisher)].concat();
    for source in [KeySource::Server, KeySource::Link] {
        let mut view = open_mismatch_page(source);
        let view_rect = ClipRect::from_viewport(0, 0, 800, 600);
        view.solve(view_rect, -1, -1, &mut HostFonts::with_empty_system(), &mut []);
        assert_eq!(collect_dot_colors(view.solver(), 0), expected, "{source:?}");
    }
}

// Catches a mismatch page whose sentences or key run past a narrow pane, where they get cut
#[test]
fn a_mismatch_page_in_a_narrow_pane_breaks_its_texts_and_its_key_into_lines() {
    let hex = encode_pubkey_hex(&KEY_A);
    let first_group = std::str::from_utf8(&hex[..8]).unwrap();
    for source in [KeySource::Server, KeySource::Link] {
        let mut view = open_mismatch_page(source);
        let mut fonts = HostFonts::with_empty_system();
        let mut solve_key_height = |width| {
            let view_rect = ClipRect::from_viewport(0, 0, width, 4000);
            view.solve(view_rect, -1, -1, &mut fonts, &mut []);
            let solver = view.solver();
            for index in 0..solver.elements().len() {
                let rect = solver.node_rect(index);
                let is_inside = rect.x >= 0 && rect.x + rect.w <= width;
                let is_text = !solver.element_text(index).is_empty();
                let is_cut = is_text && has_cut_line(solver, index, &mut fonts.metrics);
                assert!(!is_text || is_inside, "{source:?} {width} {rect:?}");
                assert!(!is_cut, "{source:?} {width} {rect:?}");
            }
            let key = (0..solver.elements().len())
                .find(|&index| solver.element_text(index).starts_with(first_group))
                .expect("the page shows the saved key");
            solver.node_rect(key).h
        };
        let wide = solve_key_height(800);
        assert!(solve_key_height(300) > wide, "{source:?}");
    }
}

// Catches a page of a rollback that does not tell the person which two versions met
#[test]
fn a_version_under_the_floor_fails_with_a_page_of_both_numbers() {
    let mut pins = build_memory_pins();
    let mut newer = View::open_remote(parse_public_remote(), &build_idle_client(), &mut pins);
    newer.complete_load(Ok(Fetched::App(build_versioned_body(50_005))), &mut pins, false);
    assert!(newer.guest().is_some());
    let mut older = View::open_remote(parse_public_remote(), &build_idle_client(), &mut pins);
    older.complete_load(Ok(Fetched::App(build_versioned_body(30_003))), &mut pins, false);
    let rollback = LoadError::Rollback {
        floor: 50_005,
        version: 30_003,
    };
    assert!(matches!(older.find_pin_failure(), Some((_, error)) if *error == rollback));
    render_page(&mut older, PINNED_SECS * 1000);
    assert!(has_page_text(&older, "30003") && has_page_text(&older, "50005"));
    assert!(find_pin_failure_button(&older, PinFailureAction::Leave).is_some());
}

// Catches a damaged store that lets a load leave, and one that blocks a local file
#[test]
fn a_damaged_store_fails_a_nak_address_before_its_command_leaves_and_a_local_file_opens() {
    let dir = TempDir::create("view-damaged-pins");
    fs::write(dir.path.join(PINS_FILE_NAME), b"damaged").unwrap();
    let mut pins = open_store(&dir);
    let (net, loads) = build_counting_client();
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    assert!(loads.try_recv().is_err());
    assert!(matches!(
        view.find_pin_failure(),
        Some((_, LoadError::PinStore(PinStoreError::Damaged(_))))
    ));
    render_page(&mut view, PINNED_SECS * 1000);
    assert!(find_pin_failure_button(&view, PinFailureAction::StartNewStore).is_some());
    let path = dir.path.join("local.nak");
    fs::write(&path, counted_loop_image(1)).unwrap();
    let local = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    assert_eq!(local.guest().unwrap().key.status, KeyStatus::File);
}

// Catches an app that runs under a connection of another key chain, though both are signed by one signing key
#[test]
fn an_app_with_another_key_chain_than_its_connection_fails_with_publisher_mismatch() {
    let key = build_rotated_key(1);
    let rotated = rotate_image(&counted_loop_image(1), &key);
    let mut without_chain = counted_loop_image(1);
    let pubkey_at = std::mem::offset_of!(NakHeader, pubkey);
    without_chain[pubkey_at..pubkey_at + 32].copy_from_slice(&key.identity.active);
    resign_with(&mut without_chain, &key.seed);
    let leaf_without_chain = PublisherIdentity::unrotated(key.identity.active);
    let rows = [
        ("a chain behind a leaf without one", &rotated, leaf_without_chain, true),
        (
            "a leaf with a chain over an app without one",
            &without_chain,
            key.identity,
            true,
        ),
        ("the same chain", &rotated, key.identity, false),
    ];
    for (name, image, publisher, is_refused) in rows {
        let refusal = create_instance(image, Some(&publisher)).err();
        let expected = is_refused.then_some(LoadError::PublisherMismatch);
        assert_eq!(refusal, expected, "{name}");
    }
}

// Catches a link that reaches Trust this key because another window saved a pin of its host while it loaded
#[test]
fn a_link_whose_host_got_another_pin_during_its_load_fails_as_a_link() {
    let mut pins = build_memory_pins();
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let link = parse_public_remote_with_key(&publisher);
    let mut view = View::open_remote(link, &build_idle_client(), &mut pins);
    assert!(view.is_loading());
    record(&mut pins, &parse_public_remote(), KEY_A, 1);
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    let Some((_, LoadError::PinMismatch { source, .. })) = view.find_pin_failure() else {
        panic!("the link fails on the pin of the other window: {:?}", view.state);
    };
    assert_eq!(*source, KeySource::Link);
}

// Catches a solve cache that hands back primitives, a result or a solver state that a full solve of the same state
// would not give, after an event that changes the content or an input of the solve.
#[test]
fn every_frame_of_the_solve_cache_matches_a_full_solve_of_the_same_state() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
    let path = env::temp_dir().join(format!("nak-solve-cache-{}.nak", process::id()));
    fs::write(&path, &packed.image).unwrap();
    let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    let mut fonts = HostFonts::with_empty_system();
    let viewport = FrameContext {
        viewport_width: CACHE_VIEW_W,
        viewport_height: CACHE_VIEW_H,
        ..FrameContext::default()
    };
    let wide = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), CACHE_VIEW_H.into());
    let narrow = ClipRect::from_viewport(0, 0, CACHE_NARROW_VIEW_W.into(), CACHE_VIEW_H.into());
    let mut timings = FrameTimings::default();

    view.render(viewport, &mut timings);
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);

    view.scroll_root_to(CACHE_SCROLL_Y);
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);
    assert_eq!(view.read_root_scroll(), CACHE_SCROLL_Y);

    view.focus_field(item_id("field", 0));
    let field = view.input.field_edit.as_mut().unwrap();
    field.edit.insert(&"0123456789".repeat(6));
    field.pending_flags = FRAME_INPUT_TEXT_EDITED;
    view.render(viewport, &mut timings);
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);
    assert!(view.solver.field_scroll()[0] > 0);
    let field = view.input.field_edit.as_mut().unwrap();
    field.edit.apply_ime(&Ime::Preedit("é".to_owned(), None));
    solve_and_compare(&mut view, &mut fonts, wide, NO_POINTER, CACHE_PRIMITIVES);
    let field = view.input.field_edit.as_mut().unwrap();
    field.edit.apply_ime(&Ime::Disabled);

    let (target, pointer) = find_clickable_center(&view, 0);
    solve_idle_frames(&mut view, &mut fonts, wide, pointer);

    let click = FrameContext {
        clicked_id: target,
        ..viewport
    };
    view.render(click, &mut timings);
    solve_idle_frames(&mut view, &mut fonts, wide, pointer);

    view.render(viewport, &mut timings);
    solve_idle_frames(&mut view, &mut fonts, wide, pointer);

    solve_idle_frames(&mut view, &mut fonts, narrow, NO_POINTER);

    view.input.selection = Some(find_text_selection(&view));
    solve_idle_frames(&mut view, &mut fonts, narrow, NO_POINTER);

    assert!(view.reload(&build_idle_client(), &mut build_memory_pins()));
    fs::remove_file(&path).unwrap();
    view.render(viewport, &mut timings);
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);

    let squeezed_capacity = view.solve_cache.result.emitted_primitives / 2;
    let squeezed = solve_and_compare(&mut view, &mut fonts, wide, NO_POINTER, squeezed_capacity);
    assert!(squeezed.solved.dropped_primitives > 0);
    assert_ne!(view.solve_cache.idle_frames, COPY_IDLE_FRAMES);
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);

    let remote = RemoteAddress::parse("nak://127.0.0.1:9/absent").unwrap();
    let mut failed = View::from_source(ViewSource::Address {
        address: GuestAddress::Remote(remote),
        typed_host: None,
        link: None,
    });
    failed.render(viewport, &mut timings);
    solve_idle_frames(&mut failed, &mut fonts, wide, NO_POINTER);
    failed.complete_load(Err(LoadError::Connect(String::new())), &mut build_memory_pins(), false);
    solve_idle_frames(&mut failed, &mut fonts, wide, NO_POINTER);
}

// Catches a picture uploaded again in a frame no render of its guest brought, a kept solve that draws its picture from
// another slot, a copy frame that places no picture, and pixels that reach the staging slot different from the buffer
// of the guest.
#[test]
fn a_picture_uploads_once_and_the_idle_frames_draw_it_from_its_image() {
    let mut view = open_showcase("nak-solve-images");
    let mut fonts = HostFonts::with_empty_system();
    let viewport = FrameContext {
        viewport_width: CACHE_VIEW_W,
        viewport_height: CACHE_VIEW_H,
        ..FrameContext::default()
    };
    let wide = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), CACHE_VIEW_H.into());
    view.render(viewport, &mut FrameTimings::default());
    view.solve(wide, NO_POINTER[0], NO_POINTER[1], &mut fonts, &mut []);
    let elements = view.solver.elements();
    let is_picture =
        |element: &UiElement| element.layout_flags & LEAF_KIND_MASK == PIXELS_LEAF && element.text_len != 0;
    let picture = elements.iter().position(is_picture).unwrap();
    let element = elements[picture];
    let picture_y = view.solver.node_rect(picture).y;
    view.scroll_root_to(picture_y);
    let frame_bytes_used = view.solver.frame_bytes_used();
    let arena = view.guest_instance().view();
    let pixels = arena
        .slice(element.text_offset, element.text_len, frame_bytes_used)
        .unwrap()
        .to_vec();
    let mut images = build_image_table();
    let mut staging = vec![0u8; SOLVE_STAGING_BYTES];
    let mut drawn_slots = Vec::new();
    let started = Instant::now();
    for frame in 1..=CACHE_IDLE_FRAMES as u64 {
        images.start_frame(frame);
        let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
        let solved = view.solve(wide, NO_POINTER[0], NO_POINTER[1], &mut fonts, &mut primitives);
        view.place_images(&mut images, &mut staging, &mut primitives);
        let rect = view.solver.node_rect(picture);
        let emitted = &primitives[..solved.emitted_primitives];
        let mut pictures = filter_primitives(emitted, PRIM_KIND_IMAGE);
        pictures.retain(|drawn| drawn.pos == [rect.x as f32, rect.y as f32]);
        assert_eq!(pictures.len(), 1);
        drawn_slots.push(pictures[0].kind_and_offset & 0x00FF_FFFF);
        let staged = &staging[..images.staged_bytes()];
        if frame == 1 {
            assert!(staged.windows(pixels.len()).any(|window| window == pixels));
        } else {
            assert!(staged.is_empty());
        }
        images.finish_frame(started);
    }
    assert!(drawn_slots.iter().all(|&slot| slot == drawn_slots[0]));
    assert!(view.is_copying_kept_solve());
}

// Catches a solve key that holds the pointer, which solves the pane again for every move inside one element, a key
// without the hot index or the pressed bit, which copies the paint of the element the pointer left, and a kept key
// with the hot index from before a solve that placed again, which keeps a still pointer from copying after a scroll.
#[test]
fn a_pointer_copies_inside_one_hot_element_and_emits_the_paint_of_the_next_one() {
    let mut view = open_showcase("nak-solve-pointer");
    let mut fonts = HostFonts::with_empty_system();
    let viewport = FrameContext {
        viewport_width: CACHE_VIEW_W,
        viewport_height: CACHE_VIEW_H,
        ..FrameContext::default()
    };
    let wide = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), CACHE_VIEW_H.into());
    let mut timings = FrameTimings::default();
    view.render(viewport, &mut timings);
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);
    let (first_id, first) = find_clickable_center(&view, 0);
    let beside_first = [first[0] + 1, first[1]];
    assert_eq!(view.solver.find_hot_id(beside_first[0], beside_first[1]), first_id);
    let (second_id, second) = find_clickable_center(&view, first_id);
    view.render(viewport, &mut timings);
    solve_idle_frames(&mut view, &mut fonts, wide, first);
    let at_first = solve_and_compare(&mut view, &mut fonts, wide, beside_first, CACHE_PRIMITIVES);
    assert!(view.is_copying_kept_solve());
    assert_eq!(at_first.solved.hot_id, first_id);
    let at_second = solve_and_compare(&mut view, &mut fonts, wide, second, CACHE_PRIMITIVES);
    assert!(!view.is_copying_kept_solve());
    assert_eq!(at_second.solved.hot_id, second_id);
    assert_ne!(at_second.primitives, at_first.primitives);
    view.input.pressed_id = second_id;
    solve_idle_frames(&mut view, &mut fonts, wide, second);
    view.input.pressed_id = 0;
    view.scroll_root_to(CACHE_SCROLL_Y);
    assert_eq!(view.solver.find_hot_id(second[0], second[1]), second_id);
    solve_idle_frames(&mut view, &mut fonts, wide, second);
    assert_ne!(view.solver.find_hot_id(second[0], second[1]), second_id);
}

// Catches a kept solve that copies the glyph offsets of the page the cache flipped away from, which draws from a page the
// next frames rewrite
#[test]
fn a_flip_of_the_glyph_pages_solves_the_view_again_from_the_live_page() {
    let mut view = View::from_page(HostPage::Home);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let view_rect = ClipRect::from_viewport(0, 0, 1280, 800);
    let mut fonts = HostFonts::with_page_bytes(FLIP_PAGE_BYTES);
    let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
    for frame in 1..=4 {
        fonts.glyphs.start_frame(frame, None);
        view.solve(view_rect, -1, -1, &mut fonts, &mut primitives);
    }
    assert!(view.is_copying_kept_solve());
    fonts.glyphs.start_frame(5, None);
    let epoch = fonts.glyphs.epoch();
    let flipped = (40..400).find(|&font_size| {
        fonts.glyphs.find_glyph('W', font_size, 0);
        fonts.glyphs.epoch() != epoch
    });
    assert!(flipped.is_some());
    let solved = view.solve(view_rect, -1, -1, &mut fonts, &mut primitives);
    assert!(!view.is_copying_kept_solve());
    let glyphs = filter_primitives(&primitives[..solved.emitted_primitives], PRIM_KIND_GLYPH_GRAY);
    assert!(!glyphs.is_empty());
    for glyph in glyphs {
        let offset = glyph.kind_and_offset & 0x00FF_FFFF;
        assert!(
            (FLIP_PAGE_BYTES..2 * FLIP_PAGE_BYTES).contains(&offset),
            "{glyph:?} reads outside the live page"
        );
    }
}

// Catches a solve with glyphs left for the next frame that the View keeps and copies, which never draws those glyphs
#[test]
fn a_solve_with_glyphs_left_out_of_the_atlas_is_never_kept() {
    let count_copies = |page_bytes| {
        let mut view = View::from_page(HostPage::Home);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        let view_rect = ClipRect::from_viewport(0, 0, 1280, 800);
        let mut fonts = HostFonts::with_page_bytes(page_bytes);
        let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
        (1..=CACHE_IDLE_FRAMES as u64)
            .filter(|&frame| {
                fonts.glyphs.start_frame(frame, None);
                let solved = view.solve(view_rect, -1, -1, &mut fonts, &mut primitives);
                assert_eq!(solved.dropped_primitives > 0, fonts.glyphs.has_missing_glyphs());
                view.is_copying_kept_solve()
            })
            .count()
    };
    assert_eq!(count_copies(SMALL_PAGE_BYTES), 0);
    assert!(count_copies(FLIP_PAGE_BYTES) > 0);
}

// Catches a second solve of an unchanged View into a slice with no room past its last primitive, where the solver counts the
// glyphs clipped out at the edge of the View as dropped, so at most heights the View never keeps its solve
#[test]
fn a_view_with_a_text_line_at_its_edge_keeps_its_solve_at_every_height() {
    let mut view = View::from_page(HostPage::Licenses);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let mut fonts = HostFonts::with_empty_system();
    let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
    let mut frame = 0;
    for view_h in EDGE_VIEW_HEIGHTS {
        let view_rect = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), view_h);
        for _ in 0..CACHE_IDLE_FRAMES {
            frame += 1;
            fonts.glyphs.start_frame(frame, None);
            view.solve(view_rect, -1, -1, &mut fonts, &mut primitives);
        }
        assert!(view.is_copying_kept_solve(), "at a height of {view_h}");
    }
}

// Catches a prefix that stops inside a character, a suffix that starts inside one, a field of one line whose dropped line
// breaks shrink the bytes the splice removes, a long insertion that goes whole past the room it has, and a guest write in
// the middle of the parts that the Host overwrites.
#[test]
fn the_splice_of_an_edit_starts_and_ends_on_character_boundaries_and_goes_in_parts() {
    let mut arena = TestArena::new();
    let buffer = arena.layout.data_offset;
    let mut solver = LayoutSolver::new();
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let field = |flags| UiElement {
        id: SPLICE_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF | flags,
        text_offset: buffer,
        text_len: SPLICE_CAPACITY as u32,
        ..UiElement::default()
    };
    let mut build = |old: &str, new: &str, flags: u32, max_inserted: usize| {
        arena.write_text_input(buffer, old.len() as u32, old.as_bytes());
        arena.capture(&mut solver, &[root, field(flags)], 0).unwrap();
        let mut edit = FieldEdit {
            id: SPLICE_FIELD,
            edit: TextEdit::new(new, SPLICE_CAPACITY, flags != 0, false),
            pending_flags: FRAME_INPUT_TEXT_EDITED,
            expected_text: None,
        };
        let splice = build_text_splice(&mut edit, &solver, max_inserted).unwrap();
        let start = splice.start as usize;
        let inserted = &new[start..start + splice.inserted_len as usize];
        let row = [splice.base_len, splice.start, splice.removed];
        (row, inserted.to_owned(), edit)
    };
    let (row, inserted, _) = build("α", "β", LAYOUT_TEXT_WRAP, usize::MAX);
    assert_eq!((row, inserted.as_str()), ([2, 0, 2], "β"));
    let (row, inserted, _) = build("α", "ı", LAYOUT_TEXT_WRAP, usize::MAX);
    assert_eq!((row, inserted.as_str()), ([2, 0, 2], "ı"));
    let (row, inserted, _) = build("hello", "help me", LAYOUT_TEXT_WRAP, usize::MAX);
    assert_eq!((row, inserted.as_str()), ([5, 3, 2], "p me"));
    let (row, inserted, _) = build("a\nb", "abc", 0, usize::MAX);
    assert_eq!((row, inserted.as_str()), ([3, 0, 3], "abc"));
    let (row, inserted, mut edit) = build("x", "xαβγ", LAYOUT_TEXT_WRAP, 3);
    assert_eq!((row, inserted.as_str()), ([1, 1, 0], "α"));
    assert!(!edit.take_guest_write("xα"));
    edit.expected_text = Some("xα".to_owned());
    assert!(edit.take_guest_write("y"));
}

// Catches a page of the Host built again that keeps the ring on the index of the element before the build.
#[test]
fn a_page_built_again_keeps_the_ring_on_its_element() {
    let mut view = View::from_page(HostPage::Settings);
    let settings = SettingsState::default();
    view.build_page(&settings);
    let solver = view.solver();
    let first = solver.find_next_focus(0, false).unwrap();
    view.show_keyboard_focus(first);
    view.focus_ring_index = Some(0);
    view.build_page(&settings);
    assert_eq!(view.focus_ring_index, view.solver().find_focusable_index(first));
    assert!(view.focus_ring_index.is_some());
}

// Catches a later line's focus ring overflowing the primitive buffer or failing to increment `dropped_primitives`.
#[test]
fn rings_past_a_full_slot_count_as_dropped() {
    let mut view = open_guest("full-slot-rings", "paragraph");
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let link = view.solver().find_next_focus(0, false).unwrap();
    let view_rect = ClipRect::from_viewport(0, 0, 450, 520);
    let mut fonts = HostFonts::with_empty_system();
    let mut solve_into = |view: &mut View, capacity: usize| {
        let mut primitives = vec![GpuPrimitive::default(); capacity];
        let solved = view.solve(view_rect, -1, -1, &mut fonts, &mut primitives);
        (solved.emitted_primitives, solved.dropped_primitives)
    };
    let without_rings = solve_into(&mut view, 4_096).0;
    view.show_keyboard_focus(link);
    let (emitted, dropped) = solve_into(&mut view, 4_096);
    assert_eq!(dropped, 0);
    assert!(emitted > without_rings + 1);
    assert_eq!(
        solve_into(&mut view, without_rings + 1),
        (without_rings + 1, emitted - without_rings - 1)
    );
}

// Catches a guest that stops running and keeps the keyboard focus and the ring of a control in its frozen frame, and a
// failed reload that keeps drawing the ring around an element of the guest it dropped.
#[test]
fn a_view_that_stops_running_or_fails_its_reload_loses_the_ring() {
    let mut view = open_showcase("stopped-ring");
    let mut timings = FrameTimings::default();
    view.render(FrameContext::default(), &mut timings);
    let first = view.solver().find_next_focus(0, false).unwrap();
    view.show_keyboard_focus(first);
    view.state = ViewState::Throttled;
    view.update_keyboard_focus(false);
    assert_eq!([view.focused_id(), view.input.focus_ring_id], [0, 0]);

    let mut view = open_showcase("failed-reload-ring");
    view.render(FrameContext::default(), &mut timings);
    view.show_keyboard_focus(first);
    assert!(view.focus_ring_index.is_some());
    let path = env::temp_dir().join(format!("failed-reload-ring-{}.nak", process::id()));
    fs::write(&path, b"not a nak").unwrap();
    assert!(!view.apply_reload(View::load_file(&path, "/", &build_idle_client())));
    fs::remove_file(&path).unwrap();
    assert_eq!(view.focus_ring_index, None);
}

// Catches a folder that does not list whose error names its path twice
#[test]
fn a_folder_that_does_not_list_names_its_path_once() {
    let dir = TempDir::create("view-folder-gone");
    let folder = dir.path.join("gone");
    let error = View::open_folder(&folder, ROOT_ROUTE, &build_idle_client())
        .err()
        .expect("the folder is absent");
    assert_eq!(error.matches(&folder.display().to_string()).count(), 1, "{error}");
    assert!(error.contains("failed to read folder: "), "{error}");
}

// Catches a dotted name read as a name with an extension, a View that keeps the typed path so its `.sym` and Reload look
// beside another file, and a named folder that opens the `.nak` beside it
#[test]
fn a_file_opens_as_typed_with_its_suffix_tried_once_and_a_named_folder_opens_as_its_folder() {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap();
    let dir = env::temp_dir().join(format!("nak-open-as-typed-{}", process::id()));
    fs::create_dir_all(dir.join("source")).unwrap();
    fs::write(dir.join("app-v1.2.nak"), &packed.image).unwrap();
    fs::write(dir.join("source.nak"), &packed.image).unwrap();
    let net = build_idle_client();
    let folder = View::open_local(&dir.join("source"), ROOT_ROUTE, &net).expect("the folder opens");
    let address = folder
        .guest()
        .expect("a folder without apps opens in the viewer")
        .address();
    assert_eq!(address, &GuestAddress::folder(dir.join("source")));
    let beside = View::open_local(&dir.join("source.nak"), ROOT_ROUTE, &net).expect("the file opens");
    let address = beside.guest().expect("a guest View").address();
    assert_eq!(address, &GuestAddress::file(dir.join("source.nak")));
    let opened = View::open_local(&dir.join("app-v1.2"), ROOT_ROUTE, &net).expect("the suffix is tried");
    let address = opened.guest().expect("a guest View").address();
    assert_eq!(address, &GuestAddress::file(dir.join("app-v1.2.nak")));
    let missing = View::open_local(&dir.join("missing"), ROOT_ROUTE, &net).err().unwrap();
    assert!(
        missing.starts_with(&format!("{}: failed to read file", dir.join("missing").display())),
        "{missing}"
    );
    assert!(!missing.contains("missing.nak"), "{missing}");
    fs::remove_dir_all(&dir).unwrap();
}

// Catches a View that drops the Console lines of the View that replaces it, such as the line of an app file of a folder
// that its load skipped
#[test]
fn a_replaced_view_keeps_the_console_lines_of_the_view_that_replaces_it() {
    build_guests();
    let dir = TempDir::create("view-replace-console");
    let packed = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap();
    fs::write(dir.path.join("index.nak"), &packed.image).unwrap();
    fs::write(dir.path.join("blog.nak"), b"not a nak").unwrap();
    let mut view = View::open_file(&dir.path.join("index.nak"), ROOT_ROUTE, &build_idle_client()).unwrap();
    view.console_mut().push_host("a line of the first app");
    let opened = View::open_folder(&dir.path, "/blog", &build_idle_client()).expect("the folder opens");
    view.replace(opened, HistoryWrite::Push);
    let texts: Vec<&str> = view.console().lines().iter().map(|line| line.text.as_str()).collect();
    assert_eq!(texts.len(), 2, "{texts:?}");
    assert_eq!(texts[0], "a line of the first app");
    assert!(texts[1].starts_with("Skipped blog.nak ("), "{texts:?}");
}

// Catches a field that keeps the focus after a resize hides it in a compaction, so typing and Enter would reach a text the
// page does not show
#[test]
fn a_field_that_a_resize_hides_loses_the_focus() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let row = UiElement {
        parent_index: 0,
        layout_flags: CONTAINER_ROW,
        ..UiElement::default()
    };
    let block = UiElement {
        parent_index: 1,
        width: 300,
        height: 20,
        ..UiElement::default()
    };
    let field = UiElement {
        id: SPLICE_FIELD,
        parent_index: 1,
        layout_flags: TEXT_INPUT_LEAF | LAYOUT_OPTIONAL,
        width: 100,
        height: 20,
        ..UiElement::default()
    };
    let image = build_waking_frame_image(&[root, row, block, field], "Field", FIRST_WAKE_US);
    let mut view = open_image(image);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let mut fonts = HostFonts::new();
    view.solve(ClipRect::from_viewport(0, 0, 600, 200), -1, -1, &mut fonts, &mut []);
    view.focus_field(SPLICE_FIELD);
    assert!(view.input.field_edit.is_some());
    view.solve(ClipRect::from_viewport(0, 0, 350, 200), -1, -1, &mut fonts, &mut []);
    assert!(view.input.field_edit.is_none());
    assert_eq!(view.focused_id(), 0);
}

// Catches a hidden frame that swaps the frame of the solver or takes its title, sends the edit of a field
// or drops it, carries the pointer or the hover, misses the title or the timer of the guest, leaves a fault or a reserved
// output of the guest unseen, or leaves the focus on a field of a guest that stopped.
#[test]
fn a_hidden_frame_applies_only_the_title_and_the_timer_of_the_guest() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let field = UiElement {
        id: SPLICE_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        ..UiElement::default()
    };
    let shown = build_waking_frame_image(&[root, field], "Shown", FIRST_WAKE_US);
    let hidden = build_waking_frame_image(&[root], "Hidden", HIDDEN_WAKE_US);
    let mut view = open_image(shown);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.focus_field(SPLICE_FIELD);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let field_edit = view.input.field_edit.as_mut().unwrap();
    field_edit.edit = TextEdit::new("typed", SPLICE_CAPACITY, false, false);
    field_edit.pending_flags = FRAME_INPUT_TEXT_EDITED | FRAME_INPUT_TEXT_SUBMITTED;
    let elements = view.solver.elements().to_vec();
    assert!(!view.set_hidden(false) && view.set_hidden(true));
    assert!(view.needs_first_hidden_frame());

    view.replace_guest_instance(&hidden);
    let mut job = (view.dispatch_hidden_render(HIDDEN_RUN_US, WALL_CLOCK_MS))
        .expect("a hidden guest View that holds its instance hands out a hidden frame");
    assert!(job.is_hidden() && !view.needs_first_hidden_frame());
    job.run();
    view.adopt_hidden_render(job, HIDDEN_RUN_US);
    assert_eq!(view.solver.elements(), elements);
    assert_eq!([view.solver.title(), &view.format_title()], ["Shown", "Hidden"]);
    assert_eq!(view.wake_at_us(), HIDDEN_WAKE_US);
    let pending_flags = view.input.field_edit.as_ref().unwrap().pending_flags;
    assert_eq!(pending_flags, FRAME_INPUT_TEXT_EDITED | FRAME_INPUT_TEXT_SUBMITTED);
    let context = view.read_guest_frame_context();
    assert_eq!(context.input_flags, FRAME_INPUT_HIDDEN);
    assert_eq!([context.pointer_x, context.pointer_y], [-1, -1]);
    assert_eq!([context.hover_ids[0], context.clicked_id], [0, 0]);
    assert_eq!(context.focused_id, SPLICE_FIELD);
    assert_eq!(context.wall_clock_ms, WALL_CLOCK_MS);

    let reserved = counted_output_loop_image(1, 1 << (!FRAME_OUTPUT_ACTIVE_BITS).trailing_zeros());
    for (image, is_guest_fault) in [(reserved, false), (build_panic_image(), true)] {
        let fielded = build_waking_frame_image(&[root, field], "", FIRST_WAKE_US);
        let mut view = open_image(fielded);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.focus_field(SPLICE_FIELD);
        view.set_hidden(true);
        view.replace_guest_instance(&image);
        let mut job = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
        job.run();
        view.adopt_hidden_render(job, HIDDEN_RUN_US);
        let ViewState::Failed(error) = &view.state else {
            panic!("the guest fails, the view is {:?}", view.state);
        };
        assert_eq!(matches!(error, ViewError::Guest(_)), is_guest_fault);
        assert!(is_guest_fault || *error == ViewError::Layout(LayoutError::InvalidFrameOutput));
        assert!(view.calculate_hidden_due_at_us(0).is_none());
        assert_eq!(view.focused_id(), 0);
    }
}

// Catches a frame on screen or a hidden frame whose ranges are checked against the viewport the guest wrote into the arena,
// which lets a frame valid only at a false width pass and render again on every frame.
#[test]
fn a_frame_valid_only_at_a_false_viewport_fails_on_screen_and_hidden() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let image = build_false_viewport_frame_image(&[root], 700, [600, 900]);
    let context = FrameContext {
        viewport_width: 1000,
        viewport_height: 500,
        ..FrameContext::default()
    };
    let expected = ViewError::Layout(LayoutError::ViewportOutsideValidRange {
        axis: 0,
        min: 600,
        end: 900,
        viewport: 1000,
    });
    let mut shown = open_image(image.clone());
    shown.render(context, &mut FrameTimings::default());
    assert!(matches!(&shown.state, ViewState::Failed(error) if *error == expected));

    let mut hidden = open_image(build_static_frame_image(&[root], ""));
    hidden.render(context, &mut FrameTimings::default());
    hidden.set_hidden(true);
    hidden.replace_guest_instance(&image);
    let mut job = hidden.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    job.run();
    hidden.adopt_hidden_render(job, HIDDEN_RUN_US);
    assert!(matches!(&hidden.state, ViewState::Failed(error) if *error == expected));
}

// Catches a timer that counts as an animation, a wake asked for at once that runs unpaced, one a View on screen never wakes
// for, a hidden timer that runs twice in one second or wakes off a whole second, a timer that a budget back at 0 between
// two whole seconds holds to the later one, and a View shown again that does not send its shown frame.
#[test]
fn a_timer_wakes_a_view_on_screen_at_its_time_and_a_hidden_one_at_its_next_whole_second() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let mut view = open_image(build_waking_frame_image(&[root], "", FIRST_WAKE_US));
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert!(!view.is_animating());
    assert!(!view.is_redraw_due(FIRST_WAKE_US - 1) && view.is_redraw_due(FIRST_WAKE_US));
    assert_eq!(view.calculate_hidden_due_at_us(0), None);
    let late = FrameContext {
        timestamp_us: FIRST_WAKE_US,
        ..FrameContext::default()
    };
    view.render(late, &mut FrameTimings::default());
    assert!(view.is_animating());
    view.render(FrameContext::default(), &mut FrameTimings::default());
    assert!(!view.is_animating());

    view.set_hidden(true);
    let mut job = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    job.run();
    view.adopt_hidden_render(job, HIDDEN_RUN_US);
    assert_eq!(view.calculate_hidden_due_at_us(0), Some(3_000_000));
    view.wake_at_us = HIDDEN_WAKE_US;
    assert_eq!(view.calculate_hidden_due_at_us(0), Some(8_000_000));
    assert_eq!(view.calculate_hidden_due_at_us(8_500_000), Some(8_500_000));
    view.last_hidden_run_at_us = 3_000_000;
    view.wake_at_us = 3_000_000;
    assert_eq!(view.calculate_hidden_due_at_us(0), Some(4_000_000));
    view.wake_at_us = 0;
    assert_eq!(view.calculate_hidden_due_at_us(0), None);

    view.set_hidden(false);
    assert!(view.needs_shown_frame());
    view.render(FrameContext::default(), &mut FrameTimings::default());
    let context = view.read_guest_frame_context();
    assert_eq!(context.input_flags & FRAME_INPUT_SHOWN, FRAME_INPUT_SHOWN);
    assert!(!view.needs_shown_frame());
}

// Catches a frame that a guest fault on the main thread hands back in the device pixels of another scale, and DevTools that
// read the device pixels of a converted frame where the guest wrote logical ones.
#[test]
fn a_guest_fault_at_a_scale_keeps_the_geometry_and_the_logical_elements_of_the_last_frame() {
    let [root, card] = build_scaled_card();
    let mut view = open_image(build_static_frame_image(&[root, card], ""));
    view.set_scale(1250);
    let scaled = FrameContext {
        scale_permille: 1250,
        ..FrameContext::default()
    };
    let mut timings = FrameTimings::default();
    let mut fonts = HostFonts::with_empty_system();
    let view_rect = ClipRect::from_viewport(0, 0, 400, 300);
    view.render(scaled, &mut timings);
    view.solve(view_rect, -1, -1, &mut fonts, &mut []);
    let card_rect = view.solver.node_rect(1);
    assert_eq!([card_rect.w, card_rect.h], [125, 26]);
    view.replace_guest_instance(&build_panic_image());
    view.render(scaled, &mut timings);
    assert!(matches!(view.state, ViewState::Failed(ViewError::Guest(_))));
    view.solve(view_rect, -1, -1, &mut fonts, &mut []);
    assert_eq!(view.solver.node_rect(1), card_rect);
    assert_eq!(view.solver.elements(), [root, card]);
}

// Catches a frame converted at the scale a guest writes into its own `FrameContext`, which sends the conversion of each of
// its frames to the main thread, a context with no scale that reaches the guest as 0, and a hidden frame that hands the
// guest the default scale where it last rendered at another.
#[test]
fn the_scale_of_every_frame_comes_from_the_host() {
    let [root, card] = build_scaled_card();
    let scaled = FrameContext {
        scale_permille: 1250,
        ..FrameContext::default()
    };
    let mut timings = FrameTimings::default();
    let mut view = open_image(build_rescaling_frame_image(&[root, card], 3000));
    view.set_scale(1250);
    let mut job = view
        .dispatch_render(scaled, false, &SettingsState::default(), &mut timings)
        .expect("a guest View that holds its instance hands out a job");
    job.run();
    assert_eq!(job.frame.scale_permille(), 1250);
    assert_eq!(job.frame.elements()[1].width, 125);

    let mut view = open_image(build_static_frame_image(&[root, card], ""));
    view.render(FrameContext::default(), &mut timings);
    assert_eq!(view.read_guest_frame_context().scale_permille, DEFAULT_SCALE_PERMILLE);
    view.set_scale(1250);
    view.render(scaled, &mut timings);
    view.set_hidden(true);
    let mut job = view.dispatch_hidden_render(HIDDEN_RUN_US, 0).unwrap();
    job.run();
    view.adopt_hidden_render(job, HIDDEN_RUN_US);
    assert_eq!(view.read_guest_frame_context().scale_permille, 1250);
}

// Catches a reload that drops the View back to the default scale, so the page comes back smaller after a reload.
#[test]
fn a_reloaded_view_keeps_its_scale() {
    let path = env::temp_dir().join(format!("scaled-reload-{}.nak", process::id()));
    fs::write(&path, build_static_frame_image(&build_scaled_card(), "")).unwrap();
    let mut view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    view.set_scale(1250);
    assert!(view.reload(&build_idle_client(), &mut build_memory_pins()));
    fs::remove_file(&path).unwrap();
    assert_eq!(view.scale_permille(), 1250);
    let scaled = FrameContext {
        scale_permille: 1250,
        ..FrameContext::default()
    };
    view.render(scaled, &mut FrameTimings::default());
    let view_rect = ClipRect::from_viewport(0, 0, 400, 300);
    view.solve(view_rect, -1, -1, &mut HostFonts::with_empty_system(), &mut []);
    assert_eq!(view.solver.node_rect(1).w, 125);
}

// Catches a change of scale that leaves the offset of a list or of the page in the device pixels of the old scale.
#[test]
fn a_change_of_scale_keeps_every_offset_at_its_place() {
    let mut view = View::from_page(HostPage::Home);
    capture_list_frame(
        &mut view,
        &build_list_frame(SCROLLED_ROWS, true, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y),
    );
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    solve_list_view(&mut view, rect);
    view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 60);
    view.scroll_root_to(120);
    view.set_scale(2000);
    assert_eq!([view.read_root_scroll(), read_list_scroll(&view)], [240, 120]);
    solve_list_view(&mut view, rect);
    assert_eq!([view.read_root_scroll(), read_list_scroll(&view)], [240, 120]);
}

// Catches a list whose content shrank that keeps its old offset past the new end, a write back that leaves the old offset
// for a content that grows again, and a list that left a frame and comes back at its old offset.
#[test]
fn a_shrunk_list_lands_at_its_new_end_keeps_it_and_a_list_that_left_starts_at_its_top() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let long = build_list_frame(SCROLLED_ROWS, true, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    capture_list_frame(&mut view, &long);
    solve_list_view(&mut view, rect);
    view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 400);
    let short = build_list_frame(10, true, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    capture_list_frame(&mut view, &short);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 100);
    let list = view.solver.node_rect(2);
    let last = view.solver.node_rect(12);
    assert_eq!(last.y + last.h, list.y + list.h);
    capture_list_frame(&mut view, &long);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 100);

    capture_list_frame(
        &mut view,
        &build_list_frame(SCROLLED_ROWS, false, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y),
    );
    solve_list_view(&mut view, rect);
    capture_list_frame(&mut view, &long);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 0);
}

// Catches a list stuck to the bottom that opens at its top, a new frame that leaves it above its new bottom, a wheel notch
// up that keeps it pinned, and an End that leaves it free.
#[test]
fn a_list_stuck_to_the_bottom_follows_its_content_until_a_scroll_up_and_end_pins_it_again() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let frame = |rows| build_list_frame(rows, true, LAYOUT_SCROLL_Y, STUCK_LIST_FLAGS);
    capture_list_frame(&mut view, &frame(SCROLLED_ROWS));
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 20 * 40 - 300);
    capture_list_frame(&mut view, &frame(SCROLLED_ROWS + 5));
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 25 * 40 - 300);
    assert!(view.scroll_target_by_wheel(LIST_SCROLL_BAR, 120, false));
    capture_list_frame(&mut view, &frame(SCROLLED_ROWS + 10));
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 25 * 40 - 300 - 120);
    assert!(view.scroll_page_to(LIST_SCROLL_BAR, i32::MAX, false));
    capture_list_frame(&mut view, &frame(SCROLLED_ROWS + 15));
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 35 * 40 - 300);
}

// Catches a stuck list whose content fits that stays at its top once the content overflows, and a stuck list that loses
// the bottom after its content shrank.
#[test]
fn a_stuck_list_that_fits_or_shrinks_keeps_to_its_bottom() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let frame = |rows| build_list_frame(rows, true, LAYOUT_SCROLL_Y, STUCK_LIST_FLAGS);
    for (rows, offset) in [
        (5, 0),
        (SCROLLED_ROWS, 20 * 40 - 300),
        (10, 100),
        (SCROLLED_ROWS, 20 * 40 - 300),
    ] {
        capture_list_frame(&mut view, &frame(rows));
        solve_list_view(&mut view, rect);
        assert_eq!(read_list_scroll(&view), offset, "{rows} rows");
    }
}

// Catches a glide toward the bottom of a stuck list that ends at the bottom of the frame it started in, a new frame that
// jumps the list past its running glide, and a stuck flag taken from the offset a glide starts at.
#[test]
fn a_glide_toward_the_bottom_of_a_stuck_list_ends_at_the_bottom_a_new_frame_brings() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let frame = |rows| build_list_frame(rows, true, LAYOUT_SCROLL_Y, STUCK_LIST_FLAGS);
    capture_list_frame(&mut view, &frame(SCROLLED_ROWS));
    solve_list_view(&mut view, rect);
    assert!(view.scroll_target_by_wheel(LIST_SCROLL_BAR, 400, false));
    assert!(view.scroll_target_by_wheel(LIST_SCROLL_BAR, -400, true));
    view.advance_glides(Duration::from_millis(8));
    solve_list_view(&mut view, rect);
    let gliding = read_list_scroll(&view);
    assert!(gliding > 100 && gliding < 20 * 40 - 300);
    capture_list_frame(&mut view, &frame(SCROLLED_ROWS + 5));
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), gliding);
    view.advance_glides(Duration::from_secs(1));
    assert!(!view.has_glide());
    assert_eq!(read_list_scroll(&view), 25 * 40 - 300);
}

// Catches a correction that moves the anchor on screen when rows come above it, grow above it or go from above it, a
// correction cut by the range a second time, a correction for growth below the anchor, a page built again that moves the
// scroll, a correction that moves the epoch or leaves the rows at the old scroll, and a frame solved right after a jump of
// the thumb that takes a correction from the anchor of the scroll before the jump.
#[test]
fn a_scrolled_list_keeps_its_anchor_on_screen_when_rows_come_grow_or_go_above_it() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let list = Style::new().scroll_y();
    write_anchored_page(&mut view, 0, &[40; 20], list);
    solve_list_view(&mut view, rect);
    assert!(view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 200));
    solve_list_view(&mut view, rect);
    let on_screen = read_anchored_row_y(&view);
    let mut grown_above = [40; 30];
    grown_above[3] = 100;
    let mut grown_both = grown_above;
    grown_both[29] = 100;
    for (rows, offset) in [
        (&[40; 20][..], 200),
        (&[40; 30], 600),
        (&grown_above, 660),
        (&grown_both, 660),
        (&grown_both[13..], 80),
    ] {
        write_anchored_page(&mut view, 0, rows, list);
        let epoch = view.input.scrolls.epoch();
        solve_list_view(&mut view, rect);
        assert_eq!(read_list_scroll(&view), offset, "{} rows", rows.len());
        assert_eq!(read_anchored_row_y(&view), on_screen, "{} rows", rows.len());
        assert_eq!(view.input.scrolls.epoch(), epoch);
    }
    assert!(view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 200));
    write_anchored_page(&mut view, 0, &[40; 27], list);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 200);
}

// Catches a list at its top that anchors its rows when rows come above them, and a list stuck to the bottom that a
// correction pulls off its bottom when its last row grows.
#[test]
fn a_list_at_its_top_lets_new_rows_push_its_rows_down_and_a_stuck_list_keeps_its_bottom() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let mut view = View::from_page(HostPage::Home);
    let list = Style::new().scroll_y();
    write_anchored_page(&mut view, 0, &[40; 20], list);
    solve_list_view(&mut view, rect);
    let row_y = read_anchored_row_y(&view);
    write_anchored_page(&mut view, 0, &[40; 30], list);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 0);
    assert_eq!(read_anchored_row_y(&view), row_y + 400);

    let mut view = View::from_page(HostPage::Home);
    let stuck = Style::new().stick_to_bottom();
    write_anchored_page(&mut view, 0, &[40; 20], stuck);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 20 * 40 - 300);
    let mut grown = [40; 20];
    grown[19] = 100;
    write_anchored_page(&mut view, 0, &grown, stuck);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 19 * 40 + 100 - 300);
}

// Catches a list inside a scrolled page whose rows land at the scroll before the correction, and a page that moves the
// list on screen when boxes come above it in the same frame as rows come above the anchor of the list.
#[test]
fn a_list_and_its_page_keep_their_anchors_on_screen_through_one_frame() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let list = Style::new().scroll_y();
    write_anchored_page(&mut view, 0, &[40; 20], list);
    solve_list_view(&mut view, rect);
    assert!(view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, 50));
    assert!(view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 200));
    solve_list_view(&mut view, rect);
    let read_list_y = |view: &View| {
        let solver = view.solver();
        solver.node_rect(find_element(solver, SCROLLED_LIST)).y
    };
    let on_screen = [read_list_y(&view), read_anchored_row_y(&view)];
    write_anchored_page(&mut view, 10, &[40; 30], list);
    solve_list_view(&mut view, rect);
    let page_scroll = view.input.scrolls.find_offset(ANCHORED_PAGE)[VERTICAL];
    assert_eq!([page_scroll, read_list_scroll(&view)], [450, 600]);
    assert_eq!([read_list_y(&view), read_anchored_row_y(&view)], on_screen);
}

// Catches a zoom that takes a correction from an anchor whose distance from the top of the content kept the device pixels
// of the old scale.
#[test]
fn a_zoom_keeps_the_anchor_of_a_scrolled_list_where_the_scroll_put_it() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    write_anchored_page(&mut view, 0, &[40; 20], Style::new().scroll_y());
    solve_list_view(&mut view, rect);
    assert!(view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 200));
    solve_list_view(&mut view, rect);
    view.set_scale(1250);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 250);
}

// Catches a glide that drops the anchor when it starts, so rows that come above it in the frame the glide starts in go
// uncorrected, a glide whose offset a correction leaves behind, and a glide that lands short of the rows a new frame
// brought above its anchor.
#[test]
fn a_glide_in_flight_moves_with_the_correction_and_lands_past_the_new_rows() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let list = Style::new().scroll_y();
    write_anchored_page(&mut view, 0, &[40; 20], list);
    solve_list_view(&mut view, rect);
    assert!(view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 200));
    solve_list_view(&mut view, rect);
    assert!(view.scroll_target_by_wheel(LIST_SCROLL_BAR, -300, true));
    write_anchored_page(&mut view, 0, &[40; 30], list);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), 600);
    view.advance_glides(Duration::from_millis(8));
    solve_list_view(&mut view, rect);
    let gliding = read_list_scroll(&view);
    assert!(gliding > 600 && gliding < 900);
    write_anchored_page(&mut view, 0, &[40; 50], list);
    solve_list_view(&mut view, rect);
    assert_eq!(read_list_scroll(&view), gliding + 800);
    view.advance_glides(Duration::from_secs(1));
    assert!(!view.has_glide());
    assert_eq!(read_list_scroll(&view), 1700);
}

// Catches a list that a scroll of the page moves off the window, wholly or in part, and that takes no anchor or the first
// row on the window, so a scroll of the page alone moves its anchor and rows that come above it go uncorrected.
#[test]
fn a_list_the_page_scrolls_off_the_window_keeps_its_anchor_and_its_correction() {
    let mut view = View::from_page(HostPage::Home);
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let list = Style::new().scroll_y();
    write_anchored_page(&mut view, 0, &[40; 20], list);
    solve_list_view(&mut view, rect);
    assert!(view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 200));
    solve_list_view(&mut view, rect);
    let anchor_id = item_id(ANCHORED_ROW_ID_NAME, ANCHORED_ROW);
    let read_list_anchor = |view: &View| find_anchor(view.solver(), SCROLLED_LIST).id;
    assert_eq!(read_list_anchor(&view), anchor_id);
    for (page_scroll, rows, offset) in [(450, 30, 600), (250, 40, 1000)] {
        assert!(view.input.scrolls.scroll_to(PAGE_SCROLL_BAR, page_scroll));
        solve_list_view(&mut view, rect);
        assert_eq!(read_list_anchor(&view), anchor_id, "{page_scroll}");
        write_anchored_page(&mut view, 0, &vec![40; rows], list);
        solve_list_view(&mut view, rect);
        assert_eq!(read_list_scroll(&view), offset, "{page_scroll}");
    }
}

// Catches a focus that moves into a list scrolled away inside a page scrolled away and stays out of sight in either, a
// button to the right of the box of a list that scrolls on x that stays out of sight, and a glide of the list that carries
// the button out of sight again after the focus moved the list.
#[test]
fn the_focus_scrolls_a_list_and_its_page_until_the_element_is_in_sight() {
    let mut view = View::from_page(HostPage::Home);
    let list_flags = LAYOUT_SCROLL_X | LAYOUT_SCROLL_Y;
    let mut elements = build_list_frame(SCROLLED_ROWS, true, LAYOUT_SCROLL_Y, list_flags);
    let row = 2 + SCROLLED_ROWS;
    elements[row] = UiElement {
        layout_flags: CONTAINER_ROW,
        width: 0,
        ..elements[row]
    };
    let cell = |width: u16| UiElement {
        parent_index: row as u32,
        width,
        height: 40,
        ..UiElement::default()
    };
    let button = UiElement {
        id: LIST_BUTTON,
        role: nak_abi::element::ROLE_BUTTON,
        ..cell(100)
    };
    elements.splice(row + 1..row + 1, [cell(800), button]);
    capture_list_frame(&mut view, &elements);
    let rect = ClipRect::from_viewport(0, 0, 800, 300);
    solve_list_view(&mut view, rect);
    view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 300);
    solve_list_view(&mut view, rect);
    assert!(view.input.scrolls.glide_by(LIST_SCROLL_BAR, 2000));
    view.show_keyboard_focus(LIST_BUTTON);
    solve_list_view(&mut view, rect);
    view.finish_glides();
    solve_list_view(&mut view, rect);
    let [list_x, list_y] = view.input.scrolls.find_offset(SCROLLED_LIST);
    assert!(list_x > 0 && list_y > 0 && view.read_root_scroll() > 0);
    let list = view.solver.node_rect(2);
    let button = view.solver.node_rect(row + 2);
    assert!(button.y >= list.y && button.y + button.h <= list.y + list.h);
    assert!(button.x >= list.x && button.x + button.w <= list.x + list.w);
    assert!(button.y >= rect.min_y && button.y + button.h <= rect.max_y);
    assert_eq!(view.input.key_scroll_id, Some(SCROLLED_LIST));
}

// Catches a focus that lands under the stuck bar or under the stuck header of its section, one that leaves out the header of
// the section it moves back into, a sticky sidebar beside the element that takes height from it, a Tab inside the stuck bar
// that scrolls the page, and stickies taller than the View that turn the range around.
#[test]
fn the_focus_lands_clear_of_the_sticky_elements_that_can_cover_it() {
    let mut view = View::from_page(HostPage::Home);
    write_sticky_sections(&mut view);
    let rect = ClipRect::from_viewport(0, 0, 800, 300);
    solve_list_view(&mut view, rect);
    view.scroll_root_to(view.calculate_root_max_scroll());
    solve_list_view(&mut view, rect);
    let focus = |view: &mut View, id: u64| {
        view.show_keyboard_focus(id);
        solve_list_view(view, rect);
        let solver = &view.solver;
        solver.node_rect(solver.find_focusable_index(id).unwrap()).y
    };
    let below_bar_and_header = 40 + 30;
    assert_eq!(
        focus(&mut view, item_id(SECTION_BUTTON_ID_NAME, 10)),
        below_bar_and_header
    );
    assert_eq!(
        focus(&mut view, item_id(SECTION_BUTTON_ID_NAME, 9)),
        below_bar_and_header
    );
    let scroll = view.read_root_scroll();
    assert_eq!(focus(&mut view, BAR_BUTTON), 0);
    assert_eq!(view.read_root_scroll(), scroll);

    let short = ClipRect::from_viewport(0, 0, 800, 60);
    solve_list_view(&mut view, short);
    view.scroll_root_to(view.calculate_root_max_scroll());
    solve_list_view(&mut view, short);
    view.show_keyboard_focus(item_id(SECTION_BUTTON_ID_NAME, 10));
    solve_list_view(&mut view, short);
    let index = view.solver.find_focusable_index(item_id(SECTION_BUTTON_ID_NAME, 10));
    assert_eq!(view.solver.node_rect(index.unwrap()).y, 60);
}

// Catches a wheel that a page with room or a list with room under the pointer hands to the guest, and a guest that loses the
// wheel over a root with no `scroll_y`.
#[test]
fn the_guest_takes_the_wheel_only_where_no_container_around_the_pointer_scrolls() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let open = |root_flags: u32| {
        let elements = build_list_frame(SCROLLED_ROWS, true, root_flags, LAYOUT_SCROLL_Y);
        let mut view = open_image(build_static_frame_image(&elements, ""));
        let context = FrameContext {
            viewport_width: 800,
            viewport_height: 600,
            ..FrameContext::default()
        };
        view.render(context, &mut FrameTimings::default());
        solve_list_view(&mut view, rect);
        view
    };
    let [over_list, over_page] = [[100, 250], [100, 50]];
    let scrolled = open(LAYOUT_SCROLL_Y);
    assert!(!scrolled.passes_wheel_to_guest(over_list[0], over_list[1], VERTICAL));
    assert!(!scrolled.passes_wheel_to_guest(over_page[0], over_page[1], VERTICAL));
    let still = open(0);
    assert!(!still.passes_wheel_to_guest(over_list[0], over_list[1], VERTICAL));
    assert!(still.passes_wheel_to_guest(over_page[0], over_page[1], VERTICAL));
}

// Catches End, a smooth End or a thumb dragged to the end of a virtual list that stops short of its last row when the rows
// are taller than their estimate, for a list in a box and for a list under a sticky bar in the page.
#[test]
fn end_and_a_thumb_dragged_to_the_end_land_on_the_last_row_of_a_virtual_list() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    type MoveToEnd = fn(&mut View, Scrollbar) -> bool;
    let moves: [(&str, MoveToEnd); 3] = [
        ("End", |view, bar| view.scroll_page_to(bar, i32::MAX, false)),
        ("a smooth End", |view, bar| view.scroll_page_to(bar, i32::MAX, true)),
        ("the thumb", |view, bar| view.drag_scroll_thumb(bar, 0, i32::MAX / 4)),
    ];
    for (layout, bar, is_in_page) in [("box", VIRTUAL_BAR, false), ("page", VIRTUAL_PAGE_BAR, true)] {
        for (name, move_to_end) in moves {
            let guest = VirtualGuest::new(1000, 60);
            let guest = if is_in_page { guest.in_page() } else { guest };
            let (mut view, mut guest) = open_virtual_list(guest, rect);
            assert!(move_to_end(&mut view, bar), "{name} in a {layout}");
            settle_virtual_view(&mut view, &mut guest, rect);
            assert_eq!(guest.range[1], guest.count, "{name} in a {layout}");
            let gap = find_last_row_gap(view.solver(), guest.count);
            assert_eq!(gap, Some(0), "{name} in a {layout}");
            let offset = view.input.scrolls.find_offset(bar.id)[VERTICAL];
            let max = view.calculate_max_scroll(bar);
            assert_eq!(offset, max, "{name} in a {layout}");
        }
    }
}

// Catches a virtual list that keeps seeking its end after it landed, so rows added below pull the scroll down, a wheel move
// before the landing that leaves it seeking its end, and a scroll container with no virtual list that keeps seeking it.
#[test]
fn a_virtual_list_stops_seeking_its_end_once_it_lands_or_the_wheel_moves_it() {
    let rect = ClipRect::from_viewport(0, 0, 800, 600);
    let (mut view, mut guest) = open_virtual_list(VirtualGuest::new(1000, 60), rect);
    assert!(view.scroll_page_to(VIRTUAL_BAR, i32::MAX, false));
    assert!(view.input.scrolls.seeks_end(VIRTUAL_BOX));
    assert!(view.scroll_target_by_wheel(VIRTUAL_BAR, 120, false));
    assert!(!view.input.scrolls.seeks_end(VIRTUAL_BOX));
    assert!(view.scroll_page_to(VIRTUAL_BAR, i32::MAX, false));
    settle_virtual_view(&mut view, &mut guest, rect);
    assert!(!view.input.scrolls.seeks_end(VIRTUAL_BOX));
    let landed = view.input.scrolls.find_offset(VIRTUAL_BOX)[VERTICAL];
    guest.count += 100;
    guest.write(&mut view.solver);
    view.has_unsolved_frame = true;
    solve_list_view(&mut view, rect);
    assert_eq!(view.input.scrolls.find_offset(VIRTUAL_BOX)[VERTICAL], landed);
    let mut view = View::from_page(HostPage::Home);
    let plain = build_list_frame(SCROLLED_ROWS, true, 0, LAYOUT_SCROLL_Y);
    capture_list_frame(&mut view, &plain);
    solve_list_view(&mut view, rect);
    assert!(view.scroll_page_to(LIST_SCROLL_BAR, i32::MAX, false));
    assert!(view.input.scrolls.seeks_end(SCROLLED_LIST));
    solve_list_view(&mut view, rect);
    assert!(!view.input.scrolls.seeks_end(SCROLLED_LIST));
}

// Catches a kept solve that draws a list at the offset it had before a scroll of the list.
#[test]
fn every_kept_solve_of_a_scrolled_list_matches_a_full_solve() {
    let elements = build_list_frame(SCROLLED_ROWS, true, LAYOUT_SCROLL_Y, LAYOUT_SCROLL_Y);
    let mut view = open_image(build_static_frame_image(&elements, ""));
    let mut fonts = HostFonts::with_empty_system();
    let context = FrameContext {
        viewport_width: CACHE_VIEW_W,
        viewport_height: CACHE_VIEW_H,
        ..FrameContext::default()
    };
    view.render(context, &mut FrameTimings::default());
    let wide = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), CACHE_VIEW_H.into());
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);
    view.input.scrolls.scroll_to(LIST_SCROLL_BAR, 100);
    solve_idle_frames(&mut view, &mut fonts, wide, NO_POINTER);
    assert_eq!(read_list_scroll(&view), 100);
}

// Catches a body that fails and keeps the size of its header on the frame, a solve kept with the old size, a header
// table that does not take the failure, which asks for a decode in every frame after, and a Console without its reason.
#[test]
fn a_body_that_fails_lays_out_at_0_by_0_drops_the_solve_and_does_not_ask_for_a_second_decode() {
    let side = usize::from(CUT_PICTURE_SIDE);
    let pixels: Vec<u8> = (0..side * side * 4).map(|byte| (byte * 37) as u8).collect();
    let png = encode_png([CUT_PICTURE_SIDE; 2], &pixels);
    let idat = png.windows(4).position(|kind| kind == b"IDAT").unwrap();
    let cut = &png[..idat + 4 + (png.len() - idat) / 2];
    let mut view = open_image(build_picture_frame_image(&build_picture_frame(cut), cut, &[]));
    let mut fonts = HostFonts::with_empty_system();
    let mut images = build_image_table();
    let mut staging = vec![0; SOLVE_STAGING_BYTES];
    let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
    let mut solve_and_place = |view: &mut View, frame| {
        view.solve(PICTURE_VIEW, -1, -1, &mut fonts, &mut primitives);
        images.start_frame(frame);
        view.place_images(&mut images, &mut staging, &mut primitives);
        let rect = view.solver.node_rect(1);
        ([rect.w, rect.h], view.decode_requests().len())
    };
    view.render(build_picture_context(), &mut FrameTimings::default());
    assert_eq!(solve_and_place(&mut view, 1), ([CUT_PICTURE_SIDE.into(); 2], 1));
    assert!(view.decode_requested_pictures());
    assert_eq!(solve_and_place(&mut view, 2), ([0, 0], 0));
    view.render(build_picture_context(), &mut FrameTimings::default());
    assert_eq!(solve_and_place(&mut view, 3), ([0, 0], 0));
    let broken_lines: Vec<&str> = (view.console().lines().iter())
        .filter(|line| line.kind == LineKind::Host && line.text.contains("is broken, its pixels are malformed"))
        .map(|line| line.text.as_str())
        .collect();
    assert_eq!(broken_lines.len(), 1, "{broken_lines:?}");
    assert!(broken_lines[0].starts_with(&format!("the picture of {} B at ", cut.len())));
}

// Catches a decode kept for a generation the frame does not hold, which draws the pixels of bytes that changed, one kept
// for another entry, and a failure that reaches the header table and leaves the frame at its size.
#[test]
fn a_decode_of_another_generation_is_dropped_and_a_failure_breaks_the_picture_at_once() {
    let mut view = open_image(build_picture_frame_image(&build_picture_frame(PNG), PNG, &[]));
    let mut fonts = HostFonts::with_empty_system();
    let mut solve = |view: &mut View| {
        view.solve(PICTURE_VIEW, -1, -1, &mut fonts, &mut []);
        let rect = view.solver.node_rect(1);
        [rect.w, rect.h]
    };
    view.render(build_picture_context(), &mut FrameTimings::default());
    assert_eq!(solve(&mut view), [6, 4]);
    let picture = view.solver.encoded_pictures()[0];
    let levels = || decode_levels(PNG, parse_header(PNG).unwrap(), 0);
    let older = EncodedId {
        generation: picture.id.generation - 1,
        ..picture.id
    };
    assert!(!view.accept_decode(older, levels()));
    let [offset, len] = picture.id.entry;
    let other_entry = EncodedId {
        entry: [offset + 4, len],
        ..picture.id
    };
    assert!(!view.accept_decode(other_entry, levels()));
    assert_eq!(solve(&mut view), [6, 4]);
    let broken = Err(BrokenImage::BadBody("cut".to_owned()));
    assert!(view.accept_decode(picture.id, broken));
    assert_eq!(solve(&mut view), [0, 0]);
    view.render(build_picture_context(), &mut FrameTimings::default());
    assert_eq!(solve(&mut view), [0, 0]);
    assert_eq!(count_broken_lines(&view), 1);
}

// Catches a View that keeps the levels it holds once it hides, or takes the levels of a reply while hidden, which stay
// counted against the decodes of the Views on screen, and a hidden View that loses a broken body.
#[test]
fn a_hidden_view_drops_the_levels_it_holds_and_those_of_a_reply_and_still_breaks_the_picture() {
    let mut view = open_picture_view(PNG);
    let mut fonts = HostFonts::with_empty_system();
    view.solve(PICTURE_VIEW, -1, -1, &mut fonts, &mut []);
    let picture = view.find_encoded_picture();
    let counted = Arc::new(());
    let counted_levels = || {
        let levels = decode_levels(PNG, parse_header(PNG).unwrap(), 0).unwrap();
        Ok(DecodedLevels {
            budget_guard: Some(Box::new(Arc::clone(&counted))),
            ..levels
        })
    };
    assert!(view.accept_decode(picture.id, counted_levels()));
    assert_eq!(Arc::strong_count(&counted), 2);
    view.set_hidden(true);
    assert_eq!(Arc::strong_count(&counted), 1);
    view.accept_decode(picture.id, counted_levels());
    assert_eq!(Arc::strong_count(&counted), 1);
    let broken = Err(BrokenImage::BadBody("cut".to_owned()));
    assert!(view.accept_decode(picture.id, broken));
    assert_eq!(count_broken_lines(&view), 1);
}

// Catches a screenshot that solves once more after a broken body and leaves undecoded the pictures that solve brings into
// the page, and a Console line of the failure that waits for the next render.
#[test]
fn a_screenshot_decodes_a_picture_that_a_broken_body_brings_into_the_page() {
    let side = usize::from(CUT_PICTURE_SIDE);
    let tall = encode_png([CUT_PICTURE_SIDE, 400], &vec![u8::MAX; side * 400 * 4]);
    let idat = tall.windows(4).position(|kind| kind == b"IDAT").unwrap();
    let cut = &tall[..idat + 4 + (tall.len() - idat) / 2];
    let large_side = 480;
    let large = encode_png([large_side; 2], &vec![u8::MAX; usize::from(large_side).pow(2) * 4]);
    let [root, broken] = build_picture_frame(cut);
    let below = UiElement {
        text_offset: RODATA_PICTURE,
        text_len: large.len() as u32,
        ..broken
    };
    let mut view = open_image(build_picture_frame_image(&[root, broken, below], cut, &large));
    view.render(build_picture_context(), &mut FrameTimings::default());
    let mut fonts = HostFonts::with_empty_system();
    let mut images = build_image_table();
    let mut staging = vec![0; 4 << 20];
    let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
    images.start_frame(1);
    let solved = crate::screenshot::solve_and_decode_pictures(
        &mut view,
        PICTURE_VIEW,
        &mut fonts,
        &mut images,
        &mut staging,
        &mut primitives,
    );
    view.place_images(&mut images, &mut staging, &mut primitives);
    view.stage_decoded_images(&mut images, &mut staging, &mut primitives);
    let rect = view.solver.node_rect(2);
    let emitted = &primitives[..solved.emitted_primitives];
    let mut drawn = filter_primitives(emitted, PRIM_KIND_IMAGE);
    drawn.retain(|primitive| primitive.pos == [rect.x as f32, rect.y as f32]);
    let slots: Vec<_> = (drawn.iter())
        .map(|primitive| primitive.kind_and_offset & 0x00FF_FFFF)
        .collect();
    assert!(slots.len() == 1 && slots[0] != crate::gpu_primitive::IMAGE_SLOT_NONE & 0x00FF_FFFF);
    assert_eq!(count_broken_lines(&view), 1);
}

// Catches a photo of the Gallery of the showcase that Pass 0 reads as broken, and an EXIF turn left out of the natural
// size, which lays a portrait photo out as a landscape one.
#[test]
fn the_showcase_gallery_reads_its_nine_pictures_without_a_broken_one_and_turns_the_exif_photo() {
    let mut view = open_showcase("nak-gallery");
    let context = FrameContext {
        viewport_width: CACHE_VIEW_W,
        viewport_height: CACHE_VIEW_H,
        ..FrameContext::default()
    };
    view.render(context, &mut FrameTimings::default());
    let pictures = view.solver.encoded_pictures();
    assert_eq!(pictures.len(), GALLERY_PICTURES);
    assert!(pictures.iter().all(|picture| picture.size_word != 0));
    assert_eq!(count_broken_lines(&view), 0);
    let turned_len = fs::metadata(Path::new(env!("CARGO_MANIFEST_DIR")).join(TURNED_PHOTO))
        .unwrap()
        .len();
    let turned = pictures
        .iter()
        .find(|picture| u64::from(picture.id.entry[1]) == turned_len);
    let [width, height] = TURNED_PHOTO_SIZE;
    assert_eq!(turned.map(|picture| picture.size_word), Some(width | height << 16));
}

// Catches a Next that stops at the last photo and a Previous that stops at the first, which a viewer that cycles turns into
// a dead button, and a press that moves the viewer by more than one photo.
#[test]
fn the_viewer_of_the_showcase_gallery_cycles_through_its_seven_photos_both_ways() {
    let mut view = open_showcase_gallery("nak-gallery-cycle");
    assert_eq!(find_viewer_photo(&view), 0);
    press_showcase(&mut view, PHOTO_NEXT);
    assert_eq!(find_viewer_photo(&view), 1);
    for _ in 1..GALLERY_PHOTOS.len() {
        press_showcase(&mut view, PHOTO_NEXT);
    }
    assert_eq!(find_viewer_photo(&view), 0);
    press_showcase(&mut view, PHOTO_PREVIOUS);
    assert_eq!(find_viewer_photo(&view), GALLERY_PHOTOS.len() - 1);
}

// Catches a counter and a format between Previous and Next at the width of their text, which moves both buttons as the
// photos cycle.
#[test]
fn previous_and_next_of_the_showcase_gallery_keep_their_place_for_every_photo() {
    let mut view = open_showcase_gallery("nak-gallery-buttons");
    let mut frames = GalleryFrames::new();
    let mut read_buttons_x = |view: &mut View| {
        frames.solve(view);
        [PHOTO_PREVIOUS, PHOTO_NEXT].map(|id| view.solver.node_rect(find_element(&view.solver, id)).x)
    };
    let first = read_buttons_x(&mut view);
    for photo in 1..GALLERY_PHOTOS.len() {
        press_showcase(&mut view, PHOTO_NEXT);
        assert_eq!(find_viewer_photo(&view), photo);
        assert_eq!(read_buttons_x(&mut view), first, "photo {photo}");
    }
}

// Catches a thumbnail that a press of the pointer does not reach, a press on a thumbnail that leaves the viewer on its
// photo, and a border of the selection that stays on the thumbnail of the photo before.
#[test]
fn a_press_on_a_thumbnail_of_the_showcase_gallery_selects_its_photo_and_moves_the_border() {
    let mut view = open_showcase_gallery("nak-gallery-thumbnail");
    let fifth = item_id(THUMBNAIL_ID_NAME, 4);
    let mut frames = GalleryFrames::new();
    frames.solve(&mut view);
    view.scroll_root_to_element(fifth);
    frames.solve(&mut view);
    let rect = view.solver.node_rect(find_element(&view.solver, fifth));
    assert_eq!(view.solver.find_hot_id(rect.x + rect.w / 2, rect.y + rect.h / 2), fifth);
    let read_borders = |view: &View| {
        (0..GALLERY_PHOTOS.len() as u32)
            .map(|index| {
                let thumbnail = find_element(&view.solver, item_id(THUMBNAIL_ID_NAME, index));
                view.solver.elements()[thumbnail].border_width
            })
            .collect::<Vec<_>>()
    };
    let borders_at = |selected: usize| {
        let mut borders = [0; GALLERY_PHOTOS.len()];
        borders[selected] = SELECTED_BORDER;
        borders
    };
    assert_eq!(read_borders(&view), borders_at(0));
    press_showcase(&mut view, fifth);
    assert_eq!(find_viewer_photo(&view), 4);
    assert_eq!(read_borders(&view), borders_at(4));
}

// Catches a viewer whose height follows the aspect of its photo, which a portrait photo turns into a box taller than two
// screens, and a fit that cuts the photo or stretches it.
#[test]
fn the_viewer_keeps_one_height_for_a_portrait_and_a_landscape_photo_and_draws_the_portrait_whole_inside_it() {
    let mut view = open_showcase_gallery("nak-gallery-portrait");
    assert_eq!(find_viewer_photo(&view), 0);
    let mut frames = GalleryFrames::new();
    frames.solve(&mut view);
    view.scroll_root_to_element(VIEWER);
    frames.solve(&mut view);
    let rect = view.solver.node_rect(find_element(&view.solver, VIEWER));
    assert!(rect.h < i32::from(GALLERY_VIEW[1]));
    let drawn = frames.find_picture(&view, VIEWER);
    let dest = [drawn.shadow_blur & 0xFFFF, drawn.shadow_blur >> 16].map(i64::from);
    assert!(dest[0] < i64::from(rect.w) && dest[1] <= i64::from(rect.h));
    let [width, height] = PORTRAIT_PHOTO_SIZE;
    assert!((dest[0] * height - dest[1] * width).abs() < height);
    press_showcase(&mut view, PHOTO_NEXT);
    frames.solve(&mut view);
    let viewer = find_element(&view.solver, VIEWER);
    assert_eq!(view.solver.node_rect(viewer).h, rect.h);
}

// Catches a viewer that keeps the height of the first View after a resize until the guest renders again, and a Gallery
// whose frame asks the guest for a frame at every height of the View.
#[test]
fn a_taller_view_gives_the_viewer_a_taller_box_without_a_frame_of_the_guest() {
    let mut view = open_showcase_gallery("nak-gallery-resize");
    let mut frames = GalleryFrames::new();
    frames.solve(&mut view);
    let short_h = (view.solver).node_rect(find_element(&view.solver, VIEWER)).h;
    assert!(!view.is_outside_valid_range(|| TALLER_GALLERY_VIEW));
    frames.solve_at(&mut view, TALLER_GALLERY_VIEW);
    let tall_h = (view.solver).node_rect(find_element(&view.solver, VIEWER)).h;
    assert!(tall_h > short_h, "{short_h} {tall_h}");
}

// Catches a viewer that waits with its empty box for the level its new photo needs while the table holds the complete
// image its thumbnail draws from, and a smaller image that stays in the viewer once the larger level has come.
#[test]
fn the_frame_after_a_press_draws_the_viewer_from_the_image_of_its_thumbnail_until_its_level_arrives() {
    let mut view = open_showcase_gallery("nak-gallery-levels");
    let mut frames = GalleryFrames::new();
    frames.solve(&mut view);
    view.scroll_root_to_element(VIEWER);
    frames.settle(&mut view);
    let thumbnail_slot = frames.find_slot(&view, item_id(THUMBNAIL_ID_NAME, 1));
    press_showcase(&mut view, PHOTO_NEXT);
    assert!(frames.draw(&mut view));
    assert_eq!(frames.find_slot(&view, VIEWER), thumbnail_slot);
    frames.settle(&mut view);
    let viewer_slot = frames.find_slot(&view, VIEWER);
    assert!(viewer_slot != thumbnail_slot && viewer_slot != crate::gpu_primitive::IMAGE_SLOT_NONE & SLOT_BITS);
}

// Catches a job adopted while its View hides that keeps the levels its Pass 0 decoded, which stay counted while the View
// stays hidden.
#[test]
fn a_job_that_a_hidden_view_adopts_leaves_its_inline_levels_out() {
    let [root, picture] = build_picture_frame(PNG);
    let rodata_picture = UiElement {
        text_offset: RODATA_PICTURE,
        ..picture
    };
    let mut view = open_image(build_picture_frame_image(&[root, rodata_picture], &[], PNG));
    let mut timings = FrameTimings::default();
    let settings = SettingsState::default();
    let job = view.dispatch_render(build_picture_context(), false, &settings, &mut timings);
    let job = view.run_inline_job(job.unwrap());
    view.set_hidden(true);
    view.adopt_render(job, None, &mut timings);
    view.set_hidden(false);
    let mut fonts = HostFonts::with_empty_system();
    let mut images = build_image_table();
    let mut staging = vec![0; SOLVE_STAGING_BYTES];
    let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
    view.solve(PICTURE_VIEW, -1, -1, &mut fonts, &mut primitives);
    images.start_frame(1);
    view.place_images(&mut images, &mut staging, &mut primitives);
    assert_eq!(view.decode_requests().len(), 1);
}

// Catches a View that leaves behind the generations its render job left dead, whose images then stay in the table until
// their clock ends, past the placement of the picture that comes back.
#[test]
fn a_data_picture_that_returns_after_60_s_retires_the_image_of_its_old_generation() {
    let mut view = open_image(build_blinking_picture_frame_image(&build_picture_frame(PNG), PNG));
    let mut fonts = HostFonts::with_empty_system();
    let mut images = build_image_table();
    let mut staging = vec![0; SOLVE_STAGING_BYTES];
    let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
    let started = Instant::now();
    let clock_us = IMAGE_CLOCK.as_micros() as u64;
    let second_us = Duration::from_secs(1).as_micros() as u64;
    let mut generations = Vec::new();
    let mut images_at_placement = Vec::new();
    for (frame, timestamp_us) in [(1, 0), (2, second_us), (3, second_us + clock_us)] {
        let context = FrameContext {
            timestamp_us,
            ..build_picture_context()
        };
        view.render(context, &mut FrameTimings::default());
        view.solve(PICTURE_VIEW, -1, -1, &mut fonts, &mut primitives);
        let pictures = view.solver.encoded_pictures();
        generations.extend(pictures.iter().map(|picture| picture.id.generation));
        images.start_frame(frame);
        view.place_images(&mut images, &mut staging, &mut primitives);
        images_at_placement.push(images.count_view_images(view.serial()));
        view.decode_requested_pictures();
        view.place_images(&mut images, &mut staging, &mut primitives);
        view.stage_decoded_images(&mut images, &mut staging, &mut primitives);
        images.finish_frame(started + Duration::from_micros(timestamp_us));
    }
    assert!(generations.len() == 2 && generations[1] > generations[0]);
    assert_eq!(images_at_placement, [0, 1, 0]);
    assert_eq!(images.count_view_images(view.serial()), 1);
}

/// A View of a guest that shows the picture in `bytes` from its `.data`, after its first frame.
pub(crate) fn open_picture_view(bytes: &[u8]) -> View {
    let mut view = open_image(build_picture_frame_image(&build_picture_frame(bytes), bytes, &[]));
    view.render(build_picture_context(), &mut FrameTimings::default());
    view
}

/// A View of a guest that shows the picture of each of `paths` in a box of 40 by 20 px, whose fetches went out on the
/// recording client.
pub(crate) fn open_path_picture_view(paths: &[&str]) -> (View, SentCommands) {
    let (client, sent) = build_recording_client();
    let remote = RemoteAddress::parse("nak://127.0.0.1:9/").unwrap();
    (open_path_picture_view_at(paths, client, remote), sent)
}

pub(crate) fn open_path_picture_view_at(paths: &[&str], net: NetClient, remote: RemoteAddress) -> View {
    let [root, _] = build_picture_frame(&[]);
    let mut elements = vec![root];
    let mut offset = 0;
    for path in paths {
        elements.push(UiElement {
            parent_index: 0,
            width: 40,
            height: 20,
            ..build_path_picture(offset, path.as_bytes())
        });
        offset += path.len() as u32;
    }
    let mut view = open_image(build_ext_frame_image(
        &elements,
        &PATH_RECORD,
        paths.concat().as_bytes(),
    ));
    view.attach_test_origin_at(net, remote);
    view.render(build_picture_context(), &mut FrameTimings::default());
    let view_rect = ClipRect::from_viewport(0, 0, 400, 300);
    view.solve(
        view_rect,
        -1,
        -1,
        &mut HostFonts::new(),
        &mut [GpuPrimitive::default(); 16],
    );
    view.start_picture_fetches(Instant::now(), true);
    view
}

pub(crate) fn build_picture_file(body: Vec<u8>) -> CallResult {
    CallResult {
        outcome: CQE_OUTCOME_OK,
        body,
        ..CallResult::default()
    }
}

/// A View of a guest that shows the picture in `bytes` from its `.rodata`, which its first frame decoded in its job.
pub(crate) fn open_rodata_picture_view(bytes: &[u8]) -> View {
    let [root, picture] = build_picture_frame(bytes);
    let rodata_picture = UiElement {
        text_offset: RODATA_PICTURE,
        ..picture
    };
    let mut view = open_image(build_picture_frame_image(&[root, rodata_picture], &[], bytes));
    view.render(build_picture_context(), &mut FrameTimings::default());
    view
}

fn build_picture_frame(bytes: &[u8]) -> [UiElement; 2] {
    [
        UiElement {
            parent_index: u32::MAX,
            layout_flags: CONTAINER_COL,
            ..UiElement::default()
        },
        UiElement {
            parent_index: 0,
            layout_flags: PIXELS_LEAF,
            text_offset: DATA_PICTURE,
            text_len: bytes.len() as u32,
            ..UiElement::default()
        },
    ]
}

fn build_picture_context() -> FrameContext {
    FrameContext {
        viewport_width: 400,
        viewport_height: 300,
        ..FrameContext::default()
    }
}

fn open_showcase(name: &str) -> View {
    open_guest(name, "showcase")
}

fn open_guest(name: &str, guest: &str) -> View {
    build_guests();
    let packed = nak_pack::pack(&read_guest_elf(guest), &TEST_KEY).unwrap();
    let path = env::temp_dir().join(format!("{name}-{}.nak", process::id()));
    fs::write(&path, &packed.image).unwrap();
    let view = View::open_file(&path, ROOT_ROUTE, &build_idle_client()).unwrap();
    fs::remove_file(&path).unwrap();
    view
}

// A call of `build_request` names the path `/a`, which Pass 0 copies beside it
fn build_sqe_list(sqes: &[Sqe]) -> SqeList {
    let mut list = SqeList::default();
    for &sqe in sqes {
        let path: &[u8] = if matches!(sqe.op, OP_QUERY | OP_ACTION | OP_STREAM_OPEN) {
            b"/a"
        } else {
            &[]
        };
        list.push(sqe, path);
    }
    list
}

fn build_route_list(route: &[u8], flags: u16) -> SqeList {
    let navigation = Sqe {
        op: OP_NAVIGATE_ROUTE,
        flags,
        path_offset: 1,
        path_len: route.len() as u32,
        ..Sqe::default()
    };
    let mut list = SqeList::default();
    list.push(navigation, route);
    list
}

// A guest of a local file, whose calls complete at once without an origin
fn open_file_guest() -> View {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    open_image(build_waking_frame_image(&[root], "", 0))
}

fn open_image(image: Vec<u8>) -> View {
    let created = create_test_instance(&image, None, 0.0);
    View::new(
        GuestAddress::file(PathBuf::new()),
        image,
        created,
        None,
        KeyStatus::File,
    )
}

fn run_holding_frame(view: &mut View, timestamp_us: u64, is_opening: bool, sqes: Option<SqeList>) -> u64 {
    let context = FrameContext {
        timestamp_us,
        ..FrameContext::default()
    };
    run_holding_context(view, context, is_opening, sqes)
}

fn run_holding_context(view: &mut View, context: FrameContext, is_opening: bool, sqes: Option<SqeList>) -> u64 {
    // A press on the page lets the frame start a hold
    let context = FrameContext {
        clicked_id: nak_ui::id("press"),
        ..context
    };
    let job = view
        .dispatch_render(
            context,
            is_opening,
            &SettingsState::default(),
            &mut FrameTimings::default(),
        )
        .expect("a guest View that holds its instance hands out a job");
    let mut job = view.run_inline_job(job);
    if let Some(sqes) = sqes {
        job.sqes = sqes;
    }
    view.adopt_render(job, None, &mut FrameTimings::default())
}

fn set_guest_rtt(view: &mut View, rtt_us: u64) {
    let ViewSource::Guest(guest) = &mut view.source else {
        panic!("the View runs a guest");
    };
    guest.rtt_us = rtt_us;
}

fn build_scaled_card() -> [UiElement; 2] {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let card = UiElement {
        parent_index: 0,
        width: 100,
        height: 21,
        ..UiElement::default()
    };
    [root, card]
}

// The index of the frame that throttles a View which runs `frames` in a row, each with its instructions and the times it
// was sent and ended at
fn find_throttled_frame(frames: &[(u32, u64, u64)]) -> Option<usize> {
    let mut state = ViewState::Running { hot_frames: None };
    frames.iter().position(|&(instructions, sent_at_us, ended_at_us)| {
        state = update_after_render(&state, Ok(instructions), false, sent_at_us, ended_at_us);
        state == ViewState::Throttled
    })
}

fn assert_out_of_fuel(view: &View, timings: &FrameTimings, instruction_limit: u32) {
    let ViewState::Failed(ViewError::Guest(fault)) = view.state else {
        panic!("the guest runs out of fuel, the view is {:?}", view.state);
    };
    assert_eq!(fault.trap, SandboxTrap::OutOfFuel { instruction_limit });
    let banner = view.build_banner().expect("a stopped guest shows a banner").text;
    let sentence = format!("one render() of the app ran past {instruction_limit} instructions, at pc ");
    assert!(banner.starts_with(&sentence), "{banner}");
    assert_eq!(timings.guest_instructions, instruction_limit);
    let text = view.build_banner().unwrap().text;
    let limit = format!("ran past {instruction_limit} instructions");
    assert!(text.contains(&limit), "{text}");
}

fn solve_idle_frames(view: &mut View, fonts: &mut HostFonts, view_rect: ClipRect, pointer: [i32; 2]) {
    let copies = (0..CACHE_IDLE_FRAMES)
        .filter(|_| {
            solve_and_compare(view, fonts, view_rect, pointer, CACHE_PRIMITIVES);
            view.solve_cache.idle_frames == COPY_IDLE_FRAMES
        })
        .count();
    assert_eq!(copies, CACHE_IDLE_FRAMES - usize::try_from(COPY_IDLE_FRAMES).unwrap());
}

struct ComparedFrame {
    solved: LayoutSolveResult,
    primitives: Vec<GpuPrimitive>,
}

fn solve_and_compare(
    view: &mut View,
    fonts: &mut HostFonts,
    view_rect: ClipRect,
    pointer: [i32; 2],
    capacity: usize,
) -> ComparedFrame {
    let key = SolveKey {
        view_rect,
        scroll_epoch: view.input.scrolls.epoch(),
        active_bar: None,
        chrome_scale_permille: DEFAULT_SCALE_PERMILLE,
        selection: view.input.selection,
        focused_field: view
            .input
            .field_edit
            .as_ref()
            .map(|field| field.edit.to_focused_field(field.id)),
        hot_index: None,
        is_pressed: false,
        focus_ring_id: view.input.focus_ring_id,
        shown_tooltip: None,
        atlas_epoch: fonts.glyphs.epoch(),
        scale_permille: view.scale_permille(),
    };
    let mut staging = vec![0u8; SOLVE_STAGING_BYTES];
    let mut primitives = vec![GpuPrimitive::default(); capacity];
    let [pointer_x, pointer_y] = pointer;
    let solved = view.solve(view_rect, pointer_x, pointer_y, fonts, &mut primitives);
    let dropped = view.place_images(&mut build_image_table(), &mut staging, &mut primitives);
    let cached_nodes = collect_solved_nodes(&view.solver);
    let mut full_staging = vec![0u8; SOLVE_STAGING_BYTES];
    let mut full = vec![GpuPrimitive::default(); capacity];
    let reference = view.run_solver(key, pointer, fonts, &mut full).solved;
    let full_dropped = view.place_images(&mut build_image_table(), &mut full_staging, &mut full);
    assert_eq!(solved, reference);
    assert_eq!(dropped, full_dropped);
    let emitted = reference.emitted_primitives;
    assert_eq!(
        bytemuck::cast_slice::<GpuPrimitive, u8>(&primitives[..emitted]),
        bytemuck::cast_slice::<GpuPrimitive, u8>(&full[..emitted])
    );
    assert_eq!(staging, full_staging);
    assert_eq!(cached_nodes, collect_solved_nodes(&view.solver));
    ComparedFrame { solved, primitives }
}

fn collect_solved_nodes(solver: &LayoutSolver) -> Vec<(NodeRect, ClipRect)> {
    (0..solver.count_solved_nodes())
        .map(|index| (solver.node_rect(index), solver.node_clip(index)))
        .collect()
}

fn find_clickable_center(view: &View, skipped_id: u64) -> (u64, [i32; 2]) {
    let solver = &view.solver;
    (1..solver.count_solved_nodes())
        .filter(|&index| takes_pointer(&solver.elements()[index]))
        .find_map(|index| {
            let clip = solver.node_clip(index);
            let center = [(clip.min_x + clip.max_x) / 2, (clip.min_y + clip.max_y) / 2];
            let id = solver.find_hot_id(center[0], center[1]);
            (!clip.is_empty() && id != 0 && id != skipped_id).then_some((id, center))
        })
        .expect("the showcase shows a clickable element")
}

fn find_text_selection(view: &View) -> TextSelection {
    let solver = &view.solver;
    let element_index = (0..solver.count_solved_nodes())
        .find(|&index| solver.elements()[index].text_len > 8 && !solver.node_clip(index).is_empty())
        .expect("the showcase shows text");
    TextSelection {
        anchor: TextPos {
            element_index,
            byte_offset: 0,
        },
        focus: TextPos {
            element_index,
            byte_offset: 4,
        },
        element_count: solver.elements().len(),
    }
}

fn capture_list_frame(view: &mut View, elements: &[UiElement]) {
    TestArena::new().capture(&mut view.solver, elements, 0).unwrap();
    view.has_unsolved_frame = true;
}

fn write_sticky_sections(view: &mut View) {
    let mut ui = view.solver.begin_host_frame(0);
    ui.container(Style::new().col().scroll_y(), |ui| {
        ui.container(Style::new().row().w(800).h(40).sticky_y(), |ui| {
            ui.button(BAR_BUTTON, "Bar", Variant::Primary);
        });
        ui.container(Style::new().row(), |ui| {
            ui.element(Style::new().w(100).h(200).sticky_y().offset(0, 40));
            ui.container(Style::new().col().w(600), |ui| {
                for section in 0..3 {
                    ui.container(Style::new().col().w(600), |ui| {
                        ui.element(Style::new().w(600).h(30).sticky_y().offset(0, 40));
                        for line in 0..10 {
                            ui.container(Style::new().row().w(600).h(40), |ui| {
                                let id = item_id(SECTION_BUTTON_ID_NAME, section * 10 + line);
                                ui.button(id, "Go", Variant::Primary);
                            });
                        }
                    });
                }
            });
        });
    });
    view.has_unsolved_frame = true;
}

fn solve_list_view(view: &mut View, view_rect: ClipRect) {
    let fonts = &mut HostFonts::with_empty_system();
    view.solve(view_rect, -1, -1, fonts, &mut []);
}

fn open_virtual_list(mut guest: VirtualGuest, view_rect: ClipRect) -> (View, VirtualGuest) {
    let mut view = View::from_page(HostPage::Home);
    guest.write(&mut view.solver);
    view.has_unsolved_frame = true;
    settle_virtual_view(&mut view, &mut guest, view_rect);
    (view, guest)
}

fn settle_virtual_view(view: &mut View, guest: &mut VirtualGuest, view_rect: ClipRect) {
    for _ in 0..VIRTUAL_SETTLE_STEPS {
        view.advance_glides(Duration::from_millis(16));
        solve_list_view(view, view_rect);
        let has_written = guest.follow(&mut view.solver);
        view.has_unsolved_frame |= has_written;
        if !has_written && !view.has_glide() {
            return;
        }
    }
    panic!("the virtual list settles");
}

fn write_box_page(view: &mut View) {
    capture_host_frame(&mut view.solver, |ui| {
        ui.container(Style::new().col().scroll_y().id(ANCHORED_PAGE), |ui| {
            for number in 0..GLIDE_BOXES {
                let id = item_id(GLIDE_BOX_ID_NAME, number);
                ui.element(Style::new().w(800).h(GLIDE_BOX_H as u16).id(id));
            }
        });
    });
    view.has_unsolved_frame = true;
}

fn read_list_scroll(view: &View) -> i32 {
    view.input.scrolls.find_offset(SCROLLED_LIST)[VERTICAL]
}

// The rows take their numbers counted from the last one, so a row keeps its id when rows come or go above it
fn write_anchored_page(view: &mut View, page_boxes: usize, row_heights: &[u16], list: Style) {
    capture_host_frame(&mut view.solver, |ui| {
        ui.container(Style::new().col().scroll_y().id(ANCHORED_PAGE), |ui| {
            for _ in 0..page_boxes {
                ui.element(Style::new().w(800).h(40));
            }
            ui.element(Style::new().w(100).h(100));
            ui.container(list.col().w(400).h(300).id(SCROLLED_LIST), |ui| {
                for (row, &height) in row_heights.iter().enumerate() {
                    let number = (row_heights.len() - 1 - row) as u32;
                    let id = item_id(ANCHORED_ROW_ID_NAME, number);
                    ui.element(Style::new().w(400).h(height).id(id));
                }
            });
            ui.element(Style::new().w(100).h(2000));
        });
    });
    view.has_unsolved_frame = true;
}

fn read_anchored_row_y(view: &View) -> i32 {
    let solver = view.solver();
    let id = item_id(ANCHORED_ROW_ID_NAME, ANCHORED_ROW);
    solver.node_rect(find_element(solver, id)).y
}

// The showcase on its Gallery section, picked by the label of its button
fn open_showcase_gallery(name: &str) -> View {
    let mut view = open_showcase(name);
    view.render(build_gallery_context(), &mut FrameTimings::default());
    let gallery = view.find_showcase_section("Gallery");
    press_showcase(&mut view, gallery);
    // The section pushes its route, and the Shell sends the frame that tells it right after the click
    if view.has_unsent_route_change() {
        view.render(build_gallery_context(), &mut FrameTimings::default());
    }
    view
}

fn press_showcase(view: &mut View, clicked_id: u64) {
    let context = FrameContext {
        clicked_id,
        ..build_gallery_context()
    };
    view.render(context, &mut FrameTimings::default());
}

fn build_gallery_context() -> FrameContext {
    let [viewport_width, viewport_height] = GALLERY_VIEW;
    FrameContext {
        viewport_width,
        viewport_height,
        ..FrameContext::default()
    }
}

// The photo of the Gallery the viewer shows, by the length of its file
fn find_viewer_photo(view: &View) -> usize {
    let viewer = view.solver.elements()[find_element(&view.solver, VIEWER)];
    let assets = Path::new(env!("CARGO_MANIFEST_DIR")).join(GALLERY_ASSETS);
    (GALLERY_PHOTOS.iter())
        .position(|name| fs::metadata(assets.join(name)).unwrap().len() == u64::from(viewer.text_len))
        .expect("the viewer shows a photo of the Gallery")
}

// Frames of the showcase through the solve, the placement and the strips, with the decodes the placement asks for run
// after the frame, as the decode threads hand their levels back in a later frame
#[rustfmt::skip]
struct GalleryFrames {
    images     : ImageTable,
    staging    : Vec<u8>,
    fonts      : HostFonts,
    primitives : Vec<GpuPrimitive>,
    emitted    : usize,
    frame      : u64,
    started    : Instant,
}

impl GalleryFrames {
    fn new() -> Self {
        Self {
            images: build_image_table(),
            staging: vec![0; GALLERY_STAGING_BYTES],
            fonts: HostFonts::with_empty_system(),
            primitives: vec![GpuPrimitive::default(); CACHE_PRIMITIVES],
            emitted: 0,
            frame: 0,
            started: Instant::now(),
        }
    }

    fn solve(&mut self, view: &mut View) {
        self.solve_at(view, GALLERY_VIEW);
    }

    fn solve_at(&mut self, view: &mut View, size: [u16; 2]) {
        let [w, h] = size.map(i32::from);
        let view_rect = ClipRect::from_viewport(0, 0, w, h);
        let solved = view.solve(view_rect, -1, -1, &mut self.fonts, &mut self.primitives);
        self.emitted = solved.emitted_primitives;
    }

    // Returns whether the frame asked for a decode
    fn draw(&mut self, view: &mut View) -> bool {
        self.frame += 1;
        self.images.start_frame(self.frame);
        self.solve(view);
        view.place_images(&mut self.images, &mut self.staging, &mut self.primitives);
        view.stage_decoded_images(&mut self.images, &mut self.staging, &mut self.primitives);
        self.images.finish_frame(self.started);
        let asks_for_decodes = !view.decode_requests().is_empty();
        view.decode_requested_pictures();
        asks_for_decodes
    }

    fn settle(&mut self, view: &mut View) {
        for _ in 0..GALLERY_SETTLE_FRAMES {
            if !self.draw(view) && !self.images.has_deferred_pictures() {
                return;
            }
        }
        panic!("the pictures settle in {GALLERY_SETTLE_FRAMES} frames");
    }

    fn find_picture(&self, view: &View, id: u64) -> GpuPrimitive {
        let rect = view.solver.node_rect(find_element(&view.solver, id));
        let pictures = filter_primitives(&self.primitives[..self.emitted], PRIM_KIND_IMAGE);
        let picture = pictures
            .into_iter()
            .find(|picture| picture.pos == [rect.x as f32, rect.y as f32]);
        *picture.expect("the frame draws the picture")
    }

    fn find_slot(&self, view: &View, id: u64) -> u32 {
        self.find_picture(view, id).kind_and_offset & SLOT_BITS
    }
}

fn finish_remote_load(view: &mut View, loads: &Receiver<NetEvent>) {
    let (ticket, kind) = wait_for_event(loads);
    assert!(view.holds_load_ticket(ticket));
    let NetEventKind::Load(outcome) = kind else {
        panic!("the network thread reports an image");
    };
    view.complete_load(outcome, &mut build_memory_pins(), false);
}

fn render_page(view: &mut View, wall_clock_ms: u64) {
    let context = FrameContext {
        viewport_width: CACHE_VIEW_W,
        viewport_height: CACHE_VIEW_H,
        wall_clock_ms,
        ..FrameContext::default()
    };
    view.render(context, &mut FrameTimings::default());
}

fn open_mismatch_page(source: KeySource) -> View {
    let mut pins = build_memory_pins();
    record(&mut pins, &parse_public_remote(), KEY_A, 1);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let mut view = match source {
        KeySource::Server => {
            let mut view = View::open_remote(parse_public_remote(), &build_idle_client(), &mut pins);
            view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
            view
        }
        KeySource::Link => {
            let link = parse_public_remote_with_key(&publisher);
            View::open_remote(link, &build_idle_client(), &mut pins)
        }
    };
    render_page(&mut view, PINNED_SECS * 1000);
    view
}

fn build_versioned_body(app_version: u32) -> FetchedApp {
    let mut fetched = build_fetched_app(nak_pack::derive_pubkey(&TEST_KEY), "app");
    let at = offset_of!(NakHeader, app_version);
    fetched.body[at..at + 4].copy_from_slice(&app_version.to_le_bytes());
    resign(&mut fetched.body);
    fetched
}

// Catches a load over a crashed guest that cancels the lookup of the symbol table the guest still waits for.
#[test]
fn a_load_over_a_crashed_guest_keeps_its_symbol_lookup() {
    let mut view = open_routed_guest();
    let ViewSource::Guest(guest) = &mut view.source else {
        panic!("the routed View runs a guest");
    };
    guest.fault_symbol = FaultSymbol::LookingUp { ticket: 7 };
    let (net, sent) = build_recording_client();
    let request = LoadRequest {
        remote: RemoteAddress::parse(ROUTED_ADDRESS).unwrap(),
        write: HistoryWrite::Push,
        keeps_same_app: false,
        typed_host: None,
    };
    view.start_load(request, &net, &mut build_memory_pins());
    assert!(!sent.collect_cancels().contains(&7));
    assert!(view.is_fetching_symbol_table());
}

// Catches an answer with the app on screen that keeps the instance without the check of its publisher, a kept instance
// whose key status stays the one of the first answer, and a kept instance whose guest keeps the activation of the page it
// left.
#[test]
fn an_answer_that_keeps_the_instance_passes_the_checks_of_a_new_one() {
    let mut view = open_routed_guest();
    let serial = view.serial();
    let net = build_idle_client();
    let mut pins = build_memory_pins();
    let request = |text: &str| LoadRequest {
        remote: RemoteAddress::parse(text).unwrap(),
        write: HistoryWrite::Push,
        keeps_same_app: true,
        typed_host: None,
    };
    view.start_load(request("nak://example.org/doom/other"), &net, &mut pins);
    assert!(!view.complete_load(Ok(build_fetched([7; 32], "doom")), &mut pins, false));
    let error = view.load_banner().map(|banner| &banner.error);
    assert!(matches!(error, Some(LoadError::PublisherMismatch)));
    assert_eq!(view.serial(), serial);

    let genesis = nak_pack::format_pubkey_hex(&view.guest().unwrap().key.genesis);
    let keyed = format!("nak://example.org/doom/other?nak-key={genesis}");
    view.start_load(request(&keyed), &net, &mut pins);
    view.input.has_push_activation = true;
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    assert!(!view.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false));
    assert_eq!(view.serial(), serial);
    assert!(!view.input.has_push_activation);
    assert!(matches!(view.guest().unwrap().key.status, KeyStatus::Verified));
}

// Catches a catalog that leaves the guest on screen, a refused catalog that drops the page under it, and a pane without
// content that stays empty after a refused catalog
#[test]
fn a_catalog_replaces_a_guest_and_a_refused_one_keeps_a_banner_over_a_page() {
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    let mut pins = build_memory_pins();
    let net = build_idle_client();
    let root = RemoteAddress::parse(CATALOG_ADDRESS).unwrap();
    let request = |remote: &RemoteAddress| LoadRequest {
        remote: remote.clone(),
        write: HistoryWrite::Push,
        keeps_same_app: true,
        typed_host: None,
    };
    let mut view = View::open_remote(parse_public_remote(), &net, &mut pins);
    view.complete_load(Ok(build_fetched(publisher, "app")), &mut pins, false);
    assert!(view.find_running_guest().is_some());
    assert!(!view.start_load(request(&root), &net, &mut pins));
    let catalog = FetchedCatalog {
        apps: build_catalog_apps(3),
        hidden_apps: 0,
        publisher: PublisherChain::from_chain(publisher, None),
    };
    assert!(view.complete_load(Ok(Fetched::Catalog(catalog)), &mut pins, false));
    assert!(view.guest().is_none());
    assert_eq!(view.catalog().map(|catalog| catalog.matches().len()), Some(3));
    assert!(view.can_step(-1), "the guest stays in the history");

    let refused = LoadError::Protocol("app catalog lists an app without a slug".to_owned());
    let mut page = View::from_page(HostPage::Home);
    assert!(!page.start_load(request(&root), &net, &mut pins));
    assert!(!page.complete_load(Err(refused.clone()), &mut pins, false));
    assert!(page.is_home_page());
    assert_eq!(page.load_banner().map(|banner| &banner.error), Some(&refused));

    let mut empty = View::open_remote(root, &net, &mut pins);
    assert!(empty.complete_load(Err(refused.clone()), &mut pins, false));
    assert_eq!(empty.state, ViewState::Failed(ViewError::Load(refused)));
}

// Catches a page that tells of no apps on a server that lists only apps of a newer ABI, or leaves them uncounted
#[test]
fn a_catalog_of_newer_apps_only_counts_them_and_does_not_tell_of_an_empty_server() {
    let mut pins = build_memory_pins();
    let remote = RemoteAddress::parse(CATALOG_ADDRESS).unwrap();
    let mut view = View::open_remote(remote, &build_idle_client(), &mut pins);
    let catalog = FetchedCatalog {
        apps: Vec::new(),
        hidden_apps: 2,
        publisher: PublisherChain::from_chain(nak_pack::derive_pubkey(&TEST_KEY), None),
    };
    assert!(view.complete_load(Ok(Fetched::Catalog(catalog)), &mut pins, false));
    view.build_page(&SettingsState::default());
    assert!(has_page_text(
        &view,
        "2 apps on this server require a newer version of nak"
    ));
    assert!(!has_page_text(&view, "0 apps on this server"));
    assert!(!has_page_text(&view, "does not list any apps"));
}

// Catches the row of a fragment that the first build leaves out, so the page opens at its top
#[test]
fn a_catalog_opened_at_the_fragment_of_a_far_row_shows_that_row_at_the_top() {
    let address = format!("{CATALOG_ADDRESS}#app00500");
    let mut view = open_catalog_view(&address, build_catalog_apps(1000), &mut build_memory_pins());
    let row = nak_ui::id("app00500");
    let elements = view.solver().elements();
    let is_written = elements.iter().any(|element| element.id == row);
    assert!(is_written, "the first build holds the row");
    solve_catalog(&mut view, &mut HostFonts::new());
    let index = find_element(view.solver(), row);
    assert_eq!(view.solver().node_rect(index).y, CATALOG_VIEW.min_y);
}

// Catches a catalog that writes every row in each build, a scroll to its end that shows spacers in the place of rows, and a
// filter that writes the rows it does not match
#[test]
fn a_catalog_of_20000_apps_writes_only_the_rows_near_its_view() {
    let mut view = open_catalog_view(CATALOG_ADDRESS, build_catalog_apps(20_000), &mut build_memory_pins());
    let mut fonts = HostFonts::new();
    solve_catalog(&mut view, &mut fonts);
    assert_eq!(view.catalog().unwrap().rows().first, 0);
    assert!(count_catalog_links(&view) < WRITTEN_ROWS_BOUND);
    let bar = view.find_root_bar(VERTICAL).unwrap();
    view.scroll_page_to(bar, view.calculate_max_scroll(bar), false);
    solve_catalog(&mut view, &mut fonts);
    assert_eq!(view.catalog().unwrap().rows().end, 20_000);
    assert!(count_catalog_links(&view) < WRITTEN_ROWS_BOUND);
    let last = find_element(view.solver(), nak_ui::id("app19999"));
    let rect = view.solver().node_rect(last);
    assert!(rect.y >= CATALOG_VIEW.min_y && rect.y + rect.h <= CATALOG_VIEW.max_y);

    view.set_catalog_filter("9999");
    assert_eq!(count_catalog_links(&view), 2);
}

// Catches a move of the rows that searches the apps again, and a change of the filter that keeps the scroll of the list
// before it
#[test]
fn a_change_of_the_filter_finds_its_matches_once_and_shows_them_from_the_top() {
    let mut view = open_catalog_view(CATALOG_ADDRESS, build_catalog_apps(5_000), &mut build_memory_pins());
    let mut fonts = HostFonts::new();
    view.set_catalog_filter("APP01");
    solve_catalog(&mut view, &mut fonts);
    let matches = view.catalog().unwrap().matches();
    let first_matches = matches.as_ptr();
    assert_eq!((matches.len(), matches[0]), (1_000, CatalogRow::Link(1_000)));
    let bar = view.find_root_bar(VERTICAL).unwrap();
    view.scroll_page_to(bar, view.calculate_max_scroll(bar) / 2, false);
    solve_catalog(&mut view, &mut fonts);
    let catalog = view.catalog().unwrap();
    assert!(catalog.rows().first > 0, "the rows moved");
    assert_eq!(catalog.matches().as_ptr(), first_matches);

    view.set_catalog_filter("app02");
    solve_catalog(&mut view, &mut fonts);
    assert_eq!(view.read_root_scroll(), 0);
    assert_eq!(view.catalog().unwrap().rows().first, 0);
}

// Catches hold duration deviating from `clamp(rtt + 40 ms, 100 ms, 250 ms)`, subsequent held frames extending `until_us`,
// the expiration frame holding a second time, or an unconditionally holding guest holding again before omitting the flag
#[test]
fn a_held_frame_keeps_the_frame_on_screen_for_the_clamp_of_the_round_trip_once_per_ask() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let shown = build_static_frame_image(&[root], "Shown");
    let held = build_holding_frame_image(&[root], "Held", 0, 0);
    for (rtt_us, wait_us) in [(0, 100_000), (80_000, 120_000), (300_000, 250_000)] {
        let mut view = open_image(shown.clone());
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.replace_guest_instance(&held);
        set_guest_rtt(&mut view, rtt_us);
        run_holding_frame(&mut view, HOLD_AT_US, false, None);
        let until_us = HOLD_AT_US + wait_us;
        assert_eq!(view.find_hold_until_us(), Some(until_us), "{rtt_us}");
        assert_eq!([view.solver.title(), &view.format_title()], ["Shown"; 2]);
        run_holding_frame(&mut view, until_us - 1, false, None);
        assert_eq!(view.find_hold_until_us(), Some(until_us));
        assert_eq!(view.solver.title(), "Shown");
        assert!(!view.is_redraw_due(until_us - 1) && view.is_redraw_due(until_us));

        run_holding_frame(&mut view, until_us, false, None);
        assert_eq!([view.solver.title(), &view.format_title()], ["Held"; 2]);
        assert_eq!(view.guest().unwrap().hold, FrameHold::Expired);
        view.replace_guest_instance(&shown);
        run_holding_frame(&mut view, until_us + 1, false, None);
        assert_eq!(view.guest().unwrap().hold, FrameHold::Armed);
        view.replace_guest_instance(&held);
        run_holding_frame(&mut view, until_us + 2, false, None);
        assert_eq!(view.find_hold_until_us(), Some(until_us + 2 + wait_us));
        assert_eq!(view.solver.title(), "Shown");
    }
}

// Catches a held frame delaying its route change, network submissions, or wake timer, or applying navigation and
// scroll-into-view targets before the next on-screen frame (or keeping an older held scroll over a newer one)
#[test]
fn a_held_frame_applies_its_route_calls_and_timer_at_once_and_its_scrolls_with_the_next_frame_on_screen() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let shown = build_static_frame_image(&[root], "Shown");
    let held = build_holding_frame_image(&[root], "Held", HELD_WAKE_US, 0);
    let mut view = open_image(shown.clone());
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.replace_guest_instance(&held);
    let mut list = build_route_list(b"/next#z", 0);
    list.push(build_request(OP_QUERY, 1), b"/a");
    run_holding_frame(&mut view, HOLD_AT_US, false, Some(list));
    assert!(view.find_hold_until_us().is_some());
    assert_eq!(view.guest().unwrap().route, "/next#z");
    assert_eq!(view.guest().unwrap().requests().rows().len(), 1);
    assert_eq!(view.wake_at_us(), HELD_WAKE_US);
    assert_eq!(view.scroll_target(), None);
    view.replace_guest_instance(&shown);
    run_holding_frame(&mut view, HOLD_AT_US + 1, false, None);
    assert_eq!(view.scroll_target(), Some(&ScrollTarget::from_fragment("z")));

    view.input.scrolls.clear_target();
    view.replace_guest_instance(&held);
    for (at_us, name) in [(HOLD_AT_US + 2, "first"), (HOLD_AT_US + 3, "second")] {
        let scroll = Sqe {
            user_data: nak_ui::id(name),
            op: OP_SCROLL_INTO_VIEW,
            ..Sqe::default()
        };
        run_holding_frame(&mut view, at_us, false, Some(build_sqe_list(&[scroll])));
        assert_eq!(view.scroll_target(), None);
    }
    view.replace_guest_instance(&shown);
    run_holding_frame(&mut view, HOLD_AT_US + 4, false, None);
    let second = ScrollTarget::Element {
        id: nak_ui::id("second"),
        align: ScrollAlign::Nearest,
    };
    assert_eq!(view.scroll_target(), Some(&second));
}

// Catches a held frame's focus request applying before the next on-screen frame, getting dropped when unheld, or
// overriding focus moved by the user during the hold
#[test]
fn the_focus_request_of_a_held_frame_lands_with_the_next_frame_on_screen_unless_the_focus_moved() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let field = UiElement {
        id: SPLICE_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        ..UiElement::default()
    };
    let shown = build_static_frame_image(&[root, field], "Shown");
    let held = build_holding_frame_image(&[root, field], "Held", 0, SPLICE_FIELD);
    for moves_focus in [false, true] {
        let mut view = open_image(shown.clone());
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.replace_guest_instance(&held);
        assert_eq!(run_holding_frame(&mut view, HOLD_AT_US, false, None), 0);
        assert!(view.find_hold_until_us().is_some());
        if moves_focus {
            view.set_keyboard_focus(nak_ui::id("moved"));
        }
        view.replace_guest_instance(&shown);
        let requested = run_holding_frame(&mut view, HOLD_AT_US + 1, false, None);
        assert_eq!(requested, if moves_focus { 0 } else { SPLICE_FIELD });
    }
}

// Catches text edits, field submits, opening frames, `FRAME_INPUT_SHOWN`, hidden Views, or out-of-range resizes holding
// the frame, or hiding a View leaving its hold expired
#[test]
fn a_frame_with_a_text_edit_a_submit_an_opening_frame_or_a_hidden_view_reaches_the_solver() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let field = UiElement {
        id: SPLICE_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        ..UiElement::default()
    };
    let shown = build_static_frame_image(&[root, field], "Shown");
    let ranged = build_ranged_frame_image(&[root, field], [[0, 800], [0, 0]]);
    let held = build_holding_frame_image(&[root, field], "Held", 0, 0);
    for case in ["edit", "submit", "opening", "hidden", "shown", "resize"] {
        let first = if case == "resize" { &ranged } else { &shown };
        let mut view = open_image(first.clone());
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.focus_field(SPLICE_FIELD);
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.replace_guest_instance(&held);
        let field_edit = view.input.field_edit.as_mut().unwrap();
        match case {
            "edit" | "submit" => {
                field_edit.edit = TextEdit::new("typed", SPLICE_CAPACITY, false, false);
                field_edit.pending_flags = if case == "edit" {
                    FRAME_INPUT_TEXT_EDITED
                } else {
                    FRAME_INPUT_TEXT_SUBMITTED
                };
            }
            "hidden" => {
                run_holding_frame(&mut view, HOLD_AT_US, false, None);
                assert!(view.find_hold_until_us().is_some());
                view.set_hidden(true);
                assert_eq!(view.find_hold_until_us(), None);
            }
            "shown" => {
                view.set_hidden(true);
                let mut hidden = view.dispatch_hidden_render(HOLD_AT_US, 0).unwrap();
                hidden.run();
                view.adopt_hidden_render(hidden, HOLD_AT_US);
                view.set_hidden(false);
            }
            _ => {}
        }
        let context = FrameContext {
            timestamp_us: HOLD_AT_US + 1,
            viewport_width: if case == "resize" { 1000 } else { 0 },
            ..FrameContext::default()
        };
        run_holding_context(&mut view, context, case == "opening", None);
        assert_eq!(view.solver.title(), "Held", "{case}");
        assert_eq!(view.find_hold_until_us(), None, "{case}");
    }
}

// Catches an inline job during an active hold clobbering the solver's cached on-screen nodes when the frame holds again
// or faults
#[test]
fn an_inline_held_frame_keeps_the_solve_of_the_frame_on_screen() {
    let elements = build_picture_frame(PNG);
    let mut view = open_image(build_picture_frame_image(&elements, PNG, &[]));
    view.render(build_picture_context(), &mut FrameTimings::default());
    let mut fonts = HostFonts::with_empty_system();
    let mut primitives = vec![GpuPrimitive::default(); CACHE_PRIMITIVES];
    let mut solve = |view: &mut View| view.solve(PICTURE_VIEW, -1, -1, &mut fonts, &mut primitives);
    let mut solve_to_copy_state = |view: &mut View| {
        for _ in 0..16 {
            if view.is_copying_kept_solve() {
                return;
            }
            solve(view);
        }
        panic!("the View copies its kept solve within 16 solves");
    };
    solve_to_copy_state(&mut view);
    let held = build_holding_frame_image(&elements[..1], "Held", 0, 0);
    view.replace_guest_instance(&held);
    let context = |timestamp_us| FrameContext {
        timestamp_us,
        ..build_picture_context()
    };
    run_holding_context(&mut view, context(HOLD_AT_US), false, None);
    solve_to_copy_state(&mut view);
    assert_eq!(view.solver.count_solved_nodes(), 2);
    for (at_us, image) in [(HOLD_AT_US + 1, held), (HOLD_AT_US + 2, build_panic_image())] {
        view.replace_guest_instance(&image);
        run_holding_context(&mut view, context(at_us), false, None);
        assert_eq!(view.solver.count_solved_nodes(), 2, "{at_us}");
        solve_to_copy_state(&mut view);
        assert_eq!(view.element_count(), 2, "{at_us}");
        assert_eq!(view.solver.count_solved_nodes(), 2, "{at_us}");
        assert!(view.solver.node_rect(1).w > 0, "{at_us}");
    }
}

// Catches `replace_route` discarding a held frame's deferred focus request or scroll target when staying on the page
#[test]
fn a_replace_of_the_route_keeps_what_a_held_frame_asked_for() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let field = UiElement {
        id: SPLICE_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        ..UiElement::default()
    };
    let shown = build_static_frame_image(&[root, field], "Shown");
    let mut view = open_image(shown.clone());
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.input.scrolls.clear_target();
    let focusing = build_holding_frame_image(&[root, field], "Held", 0, SPLICE_FIELD);
    view.replace_guest_instance(&focusing);
    let scroll = Sqe {
        user_data: nak_ui::id("row"),
        op: OP_SCROLL_INTO_VIEW,
        ..Sqe::default()
    };
    run_holding_frame(&mut view, HOLD_AT_US, false, Some(build_sqe_list(&[scroll])));
    view.replace_guest_instance(&shown);
    let replace = build_route_list(b"/synced", SQE_REPLACE_ROUTE);
    let requested = run_holding_frame(&mut view, HOLD_AT_US + 1, false, Some(replace));
    assert_eq!(view.guest().unwrap().route, "/synced");
    assert_eq!(requested, SPLICE_FIELD);
    let target = ScrollTarget::Element {
        id: nak_ui::id("row"),
        align: ScrollAlign::Nearest,
    };
    assert_eq!(view.scroll_target(), Some(&target));
}

// Catches throttling a held View (visible or hidden) leaving a deferred focus request or expired hold state across resume
#[test]
fn a_throttle_during_a_hold_drops_what_the_held_frame_asked_for() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let field = UiElement {
        id: SPLICE_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        ..UiElement::default()
    };
    let shown = build_static_frame_image(&[root, field], "Shown");
    let focusing = build_holding_frame_image(&[root, field], "Held", 0, SPLICE_FIELD);
    for hides in [false, true] {
        let mut view = open_image(shown.clone());
        view.render(FrameContext::default(), &mut FrameTimings::default());
        view.replace_guest_instance(&focusing);
        run_holding_frame(&mut view, HOLD_AT_US, false, None);
        assert!(view.find_hold_until_us().is_some());
        view.replace_guest_instance(&shown);
        if hides {
            view.set_hidden(true);
            let mut hidden = view.dispatch_hidden_render(HOLD_AT_US + 1, 0).unwrap();
            hidden.run();
            view.throttle();
            view.adopt_hidden_render(hidden, HOLD_AT_US + 1);
            view.set_hidden(false);
        } else {
            let context = FrameContext {
                timestamp_us: HOLD_AT_US + 1,
                ..FrameContext::default()
            };
            let job = view
                .dispatch_render(context, false, &SettingsState::default(), &mut FrameTimings::default())
                .unwrap();
            let job = view.run_inline_job(job);
            view.throttle();
            view.adopt_render(job, None, &mut FrameTimings::default());
        }
        assert!(!view.is_running());
        view.resume();
        assert_eq!(view.guest().unwrap().hold, FrameHold::Armed, "{hides}");
        assert_eq!(run_holding_frame(&mut view, HOLD_AT_US + 2, false, None), 0, "{hides}");
    }
}

// Catches a Host route change leaving an active or expired hold unreset, a stale pre-route-change frame starting a hold,
// or a guest path navigation keeping a prior page's deferred focus request
#[test]
fn a_route_change_starts_the_hold_again_and_drops_what_the_old_page_asked_for() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let field = UiElement {
        id: SPLICE_FIELD,
        parent_index: 0,
        layout_flags: TEXT_INPUT_LEAF,
        ..UiElement::default()
    };
    let shown = build_static_frame_image(&[root, field], "Shown");
    let focusing = build_holding_frame_image(&[root, field], "Held", 0, SPLICE_FIELD);
    let held = build_holding_frame_image(&[root, field], "Held", 0, 0);
    let host_route = |view: &mut View, route: &str| {
        let address = GuestAddress::File {
            path: PathBuf::new(),
            route: route.to_owned(),
        };
        view.change_route(address, HistoryWrite::Push);
    };
    let mut view = open_image(shown.clone());
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.replace_guest_instance(&held);
    run_holding_frame(&mut view, HOLD_AT_US, false, None);
    assert!(view.find_hold_until_us().is_some());
    host_route(&mut view, "/host");
    assert_eq!(view.guest().unwrap().hold, FrameHold::Armed);

    let settings = SettingsState::default();
    let context = FrameContext {
        timestamp_us: HOLD_AT_US + 1,
        ..FrameContext::default()
    };
    let job = view
        .dispatch_render(context, false, &settings, &mut FrameTimings::default())
        .unwrap();
    host_route(&mut view, "/later");
    let job = view.run_inline_job(job);
    view.adopt_render(job, None, &mut FrameTimings::default());
    assert_eq!(view.guest().unwrap().hold, FrameHold::Armed);

    view.replace_guest_instance(&shown);
    run_holding_frame(&mut view, HOLD_AT_US + 2, false, None);
    view.replace_guest_instance(&focusing);
    run_holding_frame(&mut view, HOLD_AT_US + 3, false, None);
    view.replace_guest_instance(&held);
    let navigation = build_route_list(b"/other", 0);
    run_holding_frame(&mut view, HOLD_AT_US + 4, false, Some(navigation));
    view.replace_guest_instance(&shown);
    assert_eq!(run_holding_frame(&mut view, HOLD_AT_US + 5, false, None), 0);
}

// Catches a held frame's scroll-into-view target surviving a path-changing navigation on the next on-screen frame
#[test]
fn a_navigation_to_a_new_path_on_screen_drops_the_scroll_a_held_frame_asked_for() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let mut view = open_image(build_static_frame_image(&[root], "Shown"));
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.input.scrolls.clear_target();
    view.replace_guest_instance(&build_holding_frame_image(&[root], "Held", 0, 0));
    let scroll = Sqe {
        user_data: nak_ui::id("row"),
        op: OP_SCROLL_INTO_VIEW,
        ..Sqe::default()
    };
    run_holding_frame(&mut view, HOLD_AT_US, false, Some(build_sqe_list(&[scroll])));
    view.replace_guest_instance(&build_static_frame_image(&[root], "Shown"));
    let navigation = build_route_list(b"/other", 0);
    run_holding_frame(&mut view, HOLD_AT_US + 1, false, Some(navigation));
    assert_eq!(view.scroll_target(), None);
}

// Catches a header of a picture by path that misses the frame on screen while a render job is out, and a frame of the
// job that comes back without the size the header gave
#[test]
fn a_header_that_arrives_while_a_job_is_out_sizes_the_frame_on_screen_and_the_frame_of_the_job() {
    let file = build_dnl_jpeg();
    let size_word = parse_header(&file).unwrap().to_size_word();
    let (mut view, sent) = open_path_picture_view(&["/a.jpg"]);
    let ticket = sent.collect().pictures[0].0;
    view.complete_call(ticket, build_picture_file(file));
    assert_eq!(view.collect_picture_sizes(), [0]);
    let mut job = dispatch_routed_job(&mut view);
    job.may_hold = false;
    let headers = view.take_path_headers(usize::MAX);
    assert_eq!(headers.len(), 1);
    let copy = CopyHeader::read(headers[0].copy_serial, &headers[0].bytes);
    assert!(view.accept_path_header(headers[0].id, copy));
    assert_eq!(view.collect_picture_sizes(), [size_word]);
    job.run();
    view.adopt_render(job, None, &mut FrameTimings::default());
    assert_eq!(view.collect_picture_sizes(), [size_word]);
}

// Catches a pane that drops the copy of a picture it shows while the pane beside it holds a copy its frames left out.
#[test]
fn panes_on_screen_drop_their_copies_one_tier_at_a_time_across_every_pane() {
    let (mut shows, sent_shows) = open_path_picture_view(&["/a.png"]);
    let (mut left_out, sent_left_out) = open_path_picture_view(&["/b.png"]);
    for (view, sent) in [(&mut shows, &sent_shows), (&mut left_out, &sent_left_out)] {
        let ticket = sent.collect().pictures[0].0;
        assert!(view.complete_call(ticket, build_picture_file(PNG.to_vec())));
        for job in view.take_path_headers(usize::MAX) {
            view.accept_path_header(job.id, CopyHeader::read(job.copy_serial, &job.bytes));
        }
    }
    let ViewSource::Guest(guest) = &mut left_out.source else {
        panic!("the View holds a guest");
    };
    let now = Instant::now();
    (guest.paths).bind(&mut LayoutSolver::new(), None, &mut RequestLog::default(), now);
    assert!(limit_path_copies(&mut [&mut shows, &mut left_out], PNG.len()));
    assert_eq!(
        [shows.copied_path_bytes(), left_out.copied_path_bytes()],
        [PNG.len(), 0]
    );
}

// Catches a picture by path whose pixels fail to decode that leaves the Console without the reason
#[test]
fn a_picture_by_path_that_fails_to_decode_writes_its_reason_to_the_console() {
    let (mut view, sent) = open_path_picture_view(&["/a.png"]);
    let ticket = sent.collect().pictures[0].0;
    view.complete_call(ticket, build_picture_file(PNG.to_vec()));
    let id = view.solver.encoded_pictures()[0].id;
    assert!(view.accept_decode(id, Err(BrokenImage::UnknownFormat)));
    let newest = view.console().lines().back().expect("the failure writes a line");
    let reason = BrokenImage::UnknownFormat;
    assert_eq!(newest.kind, LineKind::Host);
    assert_eq!(newest.text, format!("the picture of /a.png is broken, {reason}"));
}

// Catches a held frame that fails header validation leaving the previous frame visible behind the error banner
#[test]
fn a_held_frame_that_fails_its_check_leaves_an_empty_pane() {
    let root = UiElement {
        parent_index: u32::MAX,
        ..UiElement::default()
    };
    let mut view = open_image(build_static_frame_image(&[root], "Shown"));
    for _ in 0..2 {
        let mut job = dispatch_routed_job(&mut view);
        job.may_hold = false;
        job.run();
        view.adopt_render(job, None, &mut FrameTimings::default());
    }
    let mut primitives = [GpuPrimitive::default(); 8];
    view.solve(CATALOG_VIEW, -1, -1, &mut HostFonts::new(), &mut primitives);
    assert!(!view.has_unsolved_frame());
    view.replace_guest_instance(&counted_output_loop_image(
        1,
        FRAME_OUTPUT_HOLD | 1 << (!FRAME_OUTPUT_ACTIVE_BITS).trailing_zeros(),
    ));
    run_holding_frame(&mut view, HOLD_AT_US, false, None);
    assert_eq!(
        view.state,
        ViewState::Failed(ViewError::Layout(LayoutError::InvalidFrameOutput))
    );
    assert!(view.solver.elements().is_empty());
    assert!(view.has_unsolved_frame());
}

fn open_routed_guest() -> View {
    let remote = RemoteAddress::parse(ROUTED_ADDRESS).unwrap();
    let mut pins = build_memory_pins();
    let mut view = View::open_remote(remote, &build_idle_client(), &mut pins);
    let publisher = nak_pack::derive_pubkey(&TEST_KEY);
    view.complete_load(Ok(build_fetched(publisher, "doom")), &mut pins, false);
    view
}

// Solves the catalog and writes the rows its view came near, as the frame of the Shell does
// The height of the content of the home page in a pane 1280 wide, so a pane of that height holds the page whatever it shows
fn measure_home_h() -> i32 {
    let mut view = View::from_page(HostPage::Home);
    view.render(FrameContext::default(), &mut FrameTimings::default());
    view.solve(
        ClipRect::from_viewport(0, 72, 1280, 200),
        -1,
        -1,
        &mut HostFonts::new(),
        &mut [],
    );
    view.solver().calculate_root_content_h()
}

fn solve_catalog(view: &mut View, fonts: &mut HostFonts) {
    view.solve(CATALOG_VIEW, -1, -1, fonts, &mut []);
    if view.update_catalog_rows() {
        view.solve(CATALOG_VIEW, -1, -1, fonts, &mut []);
    }
}

fn read_job_route(job: &RenderJob) -> &[u8] {
    let input_base = job.instance.calculate_arena_end() - job.input.len() as u32;
    let start = (job.context.route_offset - input_base) as usize;
    &job.input[start..start + job.context.route_len as usize]
}

fn dispatch_routed_job(view: &mut View) -> RenderJob {
    let settings = SettingsState::default();
    let mut timings = FrameTimings::default();
    view.dispatch_render(FrameContext::default(), false, &settings, &mut timings)
        .expect("a guest View that holds its instance hands out a job")
}

fn adopt_routed_job(view: &mut View, mut job: RenderJob) {
    job.run();
    view.adopt_render(job, None, &mut FrameTimings::default());
}

fn count_broken_lines(view: &View) -> usize {
    (view.console().lines().iter())
        .filter(|line| line.kind == LineKind::Host && line.text.contains(" is broken, "))
        .count()
}

fn move_routed_guest(view: &mut View, route: &str, write: HistoryWrite) {
    let remote = RemoteAddress::parse(&format!("nak://example.org/doom{route}")).unwrap();
    view.change_route(GuestAddress::Remote(remote), write);
}

mod image_cache;
mod route_prefetch;
