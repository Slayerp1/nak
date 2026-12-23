//! Lifecycle, render job handoff, and solve cache for a single pane.
//! Owns the guest instance, remote load ticket or host page of the pane and hands its pictures to the GPU images of the renderer.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::VecDeque;
use std::fs;
use std::io;
use std::iter;
use std::mem;
use std::path::{MAIN_SEPARATOR_STR, Path, PathBuf, is_separator};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::bundle::read_exe_stem;
use crate::color_field::ColorMemory;
use crate::console::{ConsoleLog, LineKind};
use crate::encoded_images::{BrokenImage, DecodedLevels, EncodedId, EncodedImages, EncodedSource, decode_levels};
use crate::glyphs::{HostFonts, TextMetrics};
use crate::gpu_primitive::GpuPrimitive;
use crate::input_region::{Completion, HostEnvironment, InputQueue, calculate_max_inserted, write_input_region};
use crate::layout::{
    AppColors, CapturedFrame, CaretTarget, ClipRect, FocusedField, HeaderOutput, LayoutError, LayoutSolveResult,
    LayoutSolver, ScrollContainer, SqeList, TargetSolve, TextSelection, TooltipTrigger, capture_header_output,
    capture_panic_lines,
};
use crate::link::{escape_target, resolve_route};
use crate::local_files::{
    FolderCatalog, LocalSource, build_app_image_path, has_folder_app, opens_in_viewer, opens_same_app, read_app_file,
    read_folder_catalog,
};
use crate::net::{
    CallResult, Fetched, FetchedApp, FetchedCatalog, LoadError, LoadTimings, NetClient, RemoteAddress, RemoteLoad,
};
use crate::os::thread_time::read_thread_cpu_us;
use crate::pages::{CatalogOrigin, CatalogPage, HostPage, build_pin_failure_page, build_status_page};
use crate::pins::{HostPin, KeyStatus, PinExpectation, PinStore, PublisherKey, parse_app_identity};
use crate::renderer::{ImageKey, ImageSource, ImageTable};
use crate::sandbox::{FaultCallers, GuestFault, NakInstance, SandboxTrap, VerifiedNak, verify_nak, verify_viewer};
use crate::scale::resolve_scale_permille;
use crate::scroll::{
    HORIZONTAL, SCROLL_AXIS_BITS, SCROLL_BITS, SavedScroll, ScrollStates, ScrollTarget, ScrollThumb, Scrollbar,
    VERTICAL, calculate_glide_start,
};
use crate::settings::SettingsState;
use crate::symbols::{FaultLookup, FrameSymbol, find_fault_symbols, read_fault_symbols};
use crate::text_edit::{TextEdit, TextUnit};
use crate::theme::Theme;
use crate::tooltip::TooltipState;
use crate::typed_address::{TypedAddress, has_nak_suffix};
use crate::update::read_unix_secs;
use asset_index::IndexArrival;
use guest_net::RequestError;
use history::{History, HistoryEntry, HistoryWrite, ViewAddress};
use image_decodes::{DecodeRequest, ImageDecodes};
use nak_abi::frame::{
    DEFAULT_SCALE_PERMILLE, FRAME_HOVER_IDS, FRAME_INPUT_FILES_CHANGED, FRAME_INPUT_HIDDEN, FRAME_INPUT_RIGHT_CLICK,
    FRAME_INPUT_ROUTE_CHANGED, FRAME_INPUT_SHOWN, FRAME_INPUT_TEXT_EDITED, FRAME_INPUT_TEXT_SUBMITTED,
    FRAME_OUTPUT_HOLD, FRAME_OUTPUT_HOVER_WAKE, FRAME_OUTPUT_REQUEST_CAPTURE, FRAME_OUTPUT_REQUEST_REDRAW,
    FRAME_OUTPUT_USER_PALETTE, FrameContext, MAX_HOLD_US, TextSplice, WatchEntry,
};
use nak_abi::nak_file::{
    AssetIndexRecord, NAK_FILE_SUFFIX, NakHeader, SYM_HASH_BYTES, encode_build_id_hex, is_forbidden_metadata_char,
};
use nak_abi::queue::{OP_NAVIGATE_ROUTE, OP_SCROLL_INTO_VIEW, SQE_REPLACE_ROUTE, SQE_SCROLL_START, Sqe};
use nak_abi::rotation::{LOCAL_VIEWER_KEY, PublisherIdentity};
use nak_abi::route::{
    RouteParts, split_route, strip_slug, write_app_route, write_encoded_file_path, write_percent_encoded,
};
use nak_pack::asset_index::{VerifiedAssetIndex, read_asset_index_file};
use nak_pack::includes::find_book_src;
use nak_pack::one_file::{NakFile, OneFileAssets};
use nak_pack::pages::DOCUMENT_EXTENSIONS;
use nak_pack::site::{
    SiteRoute, decode_file_path, find_relative_path, find_site_route, open_regular_file, resolve_site_file,
};
use nak_pack::viewer::read_viewer_image;
use nak_ui::{ScrollAlign, TextSpliceInput, Tone, Ui};
use path_images::{CopyHeader, CopyTier, HeaderJob, PathImages, is_path_id};

mod asset_index;
mod guest_net;
pub mod history;

pub(crate) use guest_net::{CallOrigin, GuestNet, RoutePayload};
pub use guest_net::{INDEX_ROW_OP, PICTURE_ROW_OP, RequestLog, RequestRow};
pub(crate) mod image_decodes;
pub(crate) mod path_images;

pub const SLOW_REDRAW_JOBS: u8 = 32;
pub const ROOT_ROUTE: &str = "/";
pub(crate) const NO_POINTER: i16 = -1;
pub(crate) const US_PER_SECOND: u64 = 1_000_000;
pub(crate) const PIXEL_BUDGET_LINE: &str =
    "The frame covers more than 64 times the area of the View, and the primitives past that are dropped";
pub(crate) const APP_MODE_REFUSAL_LINE: &str = "the link was not followed, since app mode keeps the window on its app";
/// The instructions from which a frame counts toward the throttle, 90 % of what the slowest measured loop runs in 16 ms.
pub(crate) const HOT_FRAME_INSTRUCTIONS: u32 = 31_500_000;
const HOT_FRAMES_BEFORE_THROTTLE: u32 = 3;
const HOT_FRAME_GAP_US: u64 = US_PER_SECOND;
const PAGE_STEP_EIGHTHS: i32 = 7;
const KEPT_SOLVE_IDLE_FRAMES: u32 = 2;
const COPY_IDLE_FRAMES: u32 = 3;
const BACK_UNDER_DEADLINE_RATIO: f64 = 0.75;
const AVERAGED_JOBS: f64 = 8.0;
const LOADING_STATUS: &str = "Loading";
const NOT_LOADED_STATUS: &str = "Not loaded";
const MAX_LEFT_EDITS: usize = 32;
const MAX_COLOR_MEMORY: usize = 16;
const MIN_HOLD_US: u64 = 100_000;
const HOLD_MARGIN_US: u64 = 40_000;
const WINDOW_APP_ID_PREFIX: &str = "nak.app.";
const LOCAL_VIEWER_NAME: &str = "Markdown files";
const BUNDLE_TASKBAR_TAG: &[u8] = b"bundle\0";
const APP_HASH_BYTES: usize = 16;
const REFUSED_DOCUMENT_NAME: &str = r"nak does not open a name that starts with a dot, contains ~, :, \ or a broken % escape, includes .key or .pem, is not UTF-8, or names a Windows device";
const UNRESOLVED_DOCUMENT_PATH: &str =
    "its name on disk differs in case, or it is a link that nak does not follow from this folder";
const VERBATIM_PREFIX: &str = r"\\?\";
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);
static NEXT_VIEW_SERIAL: AtomicU64 = AtomicU64::new(1);

#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct FrameTimings {
    /// Instructions of the last `render()`, or 0 when no guest ran.
    pub guest_instructions : u32,
    pub guest_us           : f64,
    pub pass0_us           : f64,
    pub solve_us           : f64,
    pub elements           : usize,
    pub primitives         : usize,

    pub views              : usize,
    pub views_solve_us     : f64,
    pub shell_us           : f64,

    pub total_primitives   : usize,
    pub dropped_primitives : usize,
    pub uploaded_bytes     : usize,
    pub staging_slot_bytes : usize,
    pub record_submit_us   : f64,
    pub gpu_us             : f64,

    pub frame_us           : f64,
    pub wait_us            : f64,
    pub present_mode       : &'static str,
    pub resizes            : u64,
    pub frames_presented   : u64,
}

pub(crate) fn calculate_elapsed_us(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1e6
}

pub(crate) fn calculate_us_between(started: Instant, ended: Instant) -> f64 {
    ended.saturating_duration_since(started).as_secs_f64() * 1e6
}

pub struct Banner {
    pub tone: Tone,
    pub text: String,
    pub offers_updates: bool,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct RenderDeadlines {
    pub frame: Duration,
    pub refresh: Duration,
}

#[rustfmt::skip]
#[derive(Default)]
pub struct InputState {
    pub queue               : InputQueue,
    pub input_flags         : u32,
    pub pending_click       : Option<u64>,
    pub pressed_id          : u64,
    /// True when discrete user input (click, key press, or field submit) reached the guest since its last route push,
    /// allowing the next `OP_NAVIGATE_ROUTE` to push a history entry. Cleared by Host navigations and loads.
    pub has_push_activation : bool,
    pub env_flags           : u16,

    /// The hover the guest was last rendered with, `FrameContext::hover_ids` of that frame.
    pub hover_ids           : [u64; FRAME_HOVER_IDS],
    /// When the tooltips of the frame show, with no `render()`.
    pub tooltips            : TooltipState,

    /// The element other than a text input that has the keyboard focus, or 0.
    pub keyboard_focus      : u64,
    /// The element the keyboard moved the focus to, drawn with the focus ring, or 0.
    pub focus_ring_id       : u64,
    /// The `focused_id` of the last frame sent to the guest.
    pub sent_focused_id     : u64,
    /// The anchor of the top layer of the placement 5 that holds the focus, which takes the focus when the guest closes
    /// that layer, or 0.
    pub focus_anchor_id     : u64,
    /// The link of the Host the person gave the focus to with Tab, a press on it or Esc back to it, which Enter follows,
    /// or 0. Every other change of the focus clears it.
    pub link_focus          : u64,
    /// The anchor of the top layer with the focus when that anchor held `link_focus` as the layer took the focus, which
    /// Esc gives the link focus back to, or 0.
    pub link_anchor_id      : u64,

    pub selection           : Option<TextSelection>,
    pub field_edit          : Option<FieldEdit>,
    /// The edits and the Enters of the fields the focus left before a `render()` carried them, oldest first, each sent
    /// ahead of the field with focus.
    pub departed_edits      : VecDeque<FieldEdit>,
    /// The edits of the fields the focus left after the guest took them, newest last, so a field the focus comes back to
    /// keeps its undo while its text is the one the edit left.
    pub left_edits          : VecDeque<FieldEdit>,

    pub scrolls             : ScrollStates,
    /// The innermost scroll container of the element the last press in the page or the last Tab reached, which the
    /// scroll keys move first.
    pub key_scroll_id       : Option<u64>,
    pub color_memory        : Vec<ColorMemory>,
}

impl InputState {
    fn keep_left_edit(&mut self, field: FieldEdit) {
        self.left_edits.retain(|left| left.id != field.id);
        if !field.edit.has_history() {
            return;
        }
        self.left_edits.push_back(field);
        if self.left_edits.len() > MAX_LEFT_EDITS {
            self.left_edits.pop_front();
        }
    }
}

pub struct FieldEdit {
    pub id: u64,
    pub edit: TextEdit,
    pub pending_flags: u32,
    /// The text the next Pass 0 shows while a long edit goes to the guest in parts, and any other text there means the
    /// guest wrote its buffer.
    expected_text: Option<String>,
}

impl FieldEdit {
    /// Ends the wait for the next part of a long edit, and returns whether the guest buffer holds a text other than the part
    /// sent, which means the guest wrote it.
    fn take_guest_write(&mut self, text: &str) -> bool {
        self.expected_text.take().is_some_and(|expected| expected != text)
    }

    // @INVARIANT A text the guest wrote into its buffer replaces the copy of a field with focus and drops a departed edit,
    // and a text typed after the job left stays, cut to the capacity of the new frame, so the next splice never reaches
    // past the buffer that frame checked
    fn update_with_frame(&mut self, solver: &LayoutSolver, is_departed: bool) -> bool {
        let Some(input) = solver.find_text_input(self.id) else {
            return false;
        };
        let text = solver.field_text(&input);
        if self.take_guest_write(text) {
            if is_departed {
                return false;
            }
            self.pending_flags &= !FRAME_INPUT_TEXT_EDITED;
        }
        let keeps_text = is_departed || self.pending_flags & FRAME_INPUT_TEXT_EDITED != 0;
        let capacity = input.capacity as usize;
        self.edit
            .sync(text, capacity, input.is_multiline, input.is_masked, keeps_text);
        self.edit.set_read_only(input.is_read_only);
        true
    }
}

#[derive(Copy, Clone, PartialEq)]
pub enum BarReveal {
    None,
    Pending,
    Until(Instant),
}

/// A load of `remote` the person asked for, with the entry it writes and whether an answer with the app and the image on
/// screen keeps the instance.
#[derive(Clone)]
pub struct LoadRequest {
    pub remote: RemoteAddress,
    pub write: HistoryWrite,
    pub keeps_same_app: bool,
    pub typed_host: Option<String>,
}

/// The app that a View in app mode stays on. A remote address takes its slug and its genesis key from the first app
/// that lands, apart from a key its link names.
#[rustfmt::skip]
#[derive(Clone)]
struct AppLock {
    address    : GuestAddress,
    slug       : Option<String>,
    genesis    : Option<[u8; 32]>,
    app_id     : Option<[u8; 16]>,
    taskbar_id : Option<String>,
}

impl AppLock {
    // Whether `target` reaches the locked app, with `slug` the app that a history entry ran there
    fn holds_target(&self, target: &GuestAddress, slug: Option<&str>) -> bool {
        match (&self.address, target) {
            (GuestAddress::File { path, .. }, GuestAddress::File { path: target, .. }) => path == target,
            (GuestAddress::Bundle { .. }, GuestAddress::Bundle { .. }) => true,
            (GuestAddress::Document { folder, .. }, GuestAddress::Document { folder: target, .. }) => folder == target,
            (GuestAddress::Folder { folder, .. }, GuestAddress::Folder { folder: target, route }) => {
                folder == target
                    && self.slug.as_deref().is_none_or(|locked| {
                        slug.map_or_else(|| opens_same_app(target, route, locked), |slug| slug == locked)
                    })
            }
            (GuestAddress::Remote(locked), GuestAddress::Remote(target)) => {
                locked.host() == target.host()
                    && locked.port() == target.port()
                    && target
                        .key()
                        .is_none_or(|key| self.genesis.is_none_or(|genesis| *key == genesis))
                    && self.slug.as_deref().is_none_or(|locked| {
                        slug.map_or_else(|| target.format_guest_route(locked).is_some(), |slug| slug == locked)
                    })
            }
            _ => false,
        }
    }

    fn holds_source(&self, source: &ViewSource) -> bool {
        match source {
            ViewSource::Guest(guest) => self.holds_guest(guest),
            ViewSource::Address { .. } => true,
            ViewSource::Catalog(_) | ViewSource::Page(_) => false,
        }
    }

    fn holds_guest(&self, guest: &Guest) -> bool {
        match &guest.address {
            GuestAddress::Remote(running) => self.holds_answer(running, &guest.slug, guest.key.genesis),
            running => self.holds_target(running, Some(&guest.slug)),
        }
    }

    fn holds_answer(&self, remote: &RemoteAddress, slug: &str, genesis: [u8; 32]) -> bool {
        let GuestAddress::Remote(locked) = &self.address else {
            return false;
        };
        locked.host() == remote.host()
            && locked.port() == remote.port()
            && self.slug.as_deref().is_none_or(|locked| locked == slug)
            && self.genesis.is_none_or(|locked| locked == genesis)
    }

    fn learn(&mut self, guest: &Guest) {
        self.slug.get_or_insert_with(|| guest.slug.clone());
        self.genesis.get_or_insert(guest.key.genesis);
        if self.app_id.is_none() {
            self.app_id = Some(read_header(&guest.image).app_id);
            self.taskbar_id = self.format_taskbar_id();
        }
    }

    // Derived from the genesis key and `app_id` (plus the folder path for the shared Markdown viewer), or from the
    // remote host and port until the first app loads.
    fn format_taskbar_id(&self) -> Option<String> {
        // The exe of a bundle is a separate program, so its windows group apart from `nak --app` of the same app
        let identity = match (&self.genesis, &self.app_id, &self.address) {
            (Some(genesis), Some(app_id), GuestAddress::Bundle { .. }) => {
                [BUNDLE_TASKBAR_TAG, &genesis[..], &app_id[..]].concat()
            }
            (
                Some(genesis),
                Some(app_id),
                GuestAddress::Document { folder, .. } | GuestAddress::Folder { folder, .. },
            ) if *genesis == LOCAL_VIEWER_KEY => {
                [&genesis[..], &app_id[..], folder.as_os_str().as_encoded_bytes()].concat()
            }
            (Some(genesis), Some(app_id), _) => [&genesis[..], &app_id[..]].concat(),
            (_, _, GuestAddress::Remote(remote)) => remote.format_host_with_port().into_bytes(),
            _ => return None,
        };
        Some(format!("{WINDOW_APP_ID_PREFIX}{}", format_app_hash(&identity)))
    }
}

/// The taskbar button of a window in app mode, with the id that groups the windows of one app and the address that a
/// pinned button opens again, `None` for a bundle, which a pinned button starts without one.
pub struct TaskbarApp {
    pub id: String,
    #[cfg_attr(
        all(not(windows), not(test)),
        expect(dead_code, reason = "only Windows keeps a command that a pinned button runs")
    )]
    pub relaunch_address: Option<String>,
}

pub struct LoadBanner {
    pub request: LoadRequest,
    pub error: LoadError,
}

impl LoadBanner {
    pub fn format_text(&self) -> String {
        format!(
            "{} did not load, {}",
            self.request.remote.format_without_key(),
            self.error
        )
    }
}

#[rustfmt::skip]
pub struct View {
    pub input         : InputState,
    pub bar_reveal    : BarReveal,
    /// The text typed into the bar of this View while its bar does not have the focus, which the bar shows until the View
    /// starts a load or moves to another address.
    pub address_draft : Option<TextEdit>,

    source                  : ViewSource,
    serial                  : u64,
    frame_serial            : u64,
    state                   : ViewState,
    history                 : History,
    pending_load            : Option<PendingLoad>,
    load_banner             : Option<LoadBanner>,
    index_retry             : IndexRetry,
    /// True for app2 behind app1 in the pending load of a View, until its commit.
    is_staged               : bool,
    route_changes           : u32,
    told_route_changes      : u32,
    /// Whether the last adopted frame told of the route of the guest dropped the reply of that route without a claim.
    has_left_route_reply    : bool,
    console                 : ConsoleLog,
    app_lock                : Option<AppLock>,

    solver                  : LayoutSolver,
    solve_cache             : SolveCache,
    has_unsolved_frame      : bool,
    solved_hot_index        : Option<u32>,
    focus_ring_index        : Option<usize>,
    /// The zoom the user gave this pane in percent, or `None` while it follows the default zoom of the settings.
    zoom_pct                : Option<u16>,
    pending_scroll          : Option<PendingScroll>,
    held_scroll             : Option<ScrollTarget>,
    held_focus              : Option<HeldFocus>,
    /// The frames on screen that may start a hold, two from a frame with an input of the person and one after a navigation
    /// of the guest.
    hold_trigger_frames     : u8,

    input_bytes             : Vec<u8>,
    sqes                    : SqeList,
    watches                 : Vec<WatchEntry>,
    sent_watches            : Vec<WatchEntry>,
    has_unsent_watch        : bool,
    sent_viewport           : [u16; 2],
    sent_scale              : u16,
    output_flags            : u32,
    /// Whether a press, a key or another input of the user came since the last job, so the job that answers it draws at
    /// once when it comes back past the deadline.
    has_immediate_input     : bool,

    wake_at_us              : u64,
    has_due_wake            : bool,
    redraw_at_us            : u64,
    slow_jobs               : u8,
    avg_job_us              : f64,

    is_hidden               : bool,
    /// When the View hid last, so the copies of the pictures of the View hidden longest leave first.
    hidden_at               : Option<Instant>,
    /// Whether the last frame the guest received carried `FRAME_INPUT_HIDDEN`.
    guest_sees_hidden       : bool,
    /// The theme of the last frame of the guest on screen.
    drawn_app_theme         : Option<&'static Theme>,
    has_changed_files       : bool,
    last_hidden_run_at_us   : u64,

    image_decodes           : ImageDecodes,
    has_passed_pixel_budget : bool,
    has_deferred_font_query : bool,
}

impl View {
    pub(crate) fn new(
        address: GuestAddress,
        image: Vec<u8>,
        created: CreatedInstance,
        remote_load: Option<RemoteLoad>,
        key_status: KeyStatus,
    ) -> Self {
        let CreatedInstance {
            instance,
            static_title,
            sym_hash,
            verify_us,
            prefetches_route: _,
            prefers_app_mode,
            asset_index: _,
        } = created;
        let identity = parse_app_identity(&image).map_or_else(
            || PublisherIdentity::unrotated(read_header(&image).pubkey),
            |chain| chain.id,
        );
        let key = PublisherKey {
            genesis: identity.genesis,
            rotations: identity.chain_len,
            status: key_status,
        };
        let slug = (remote_load.as_ref()).map_or_else(String::new, |load| load.slug.clone());
        let route = match &address {
            GuestAddress::File { route, .. }
            | GuestAddress::Document { route, .. }
            | GuestAddress::Bundle { route } => route.clone(),
            GuestAddress::Folder { .. } | GuestAddress::Remote(_) => ROOT_ROUTE.to_owned(),
        };
        let uses_jit = instance.uses_jit();
        let has_native_code = instance.has_native_code();
        Self::from_source(ViewSource::Guest(Guest {
            instance: InstanceState::Ready {
                instance: Box::new(instance),
                spare_frame: CapturedFrame::default(),
                images: EncodedImages::default(),
                app_colors: AppColors::default(),
            },
            image,
            address,
            key,
            slug,
            route,
            remote_load,
            verify_us,
            static_title,
            dynamic_title: String::new(),
            uses_jit,
            has_native_code,
            prefers_app_mode,
            fault_symbol: FaultSymbol::Unresolved,
            sym_hash,
            net: Some(GuestNet::new(None)),
            rtt_us: 0,
            requests: RequestLog::default(),
            paths: PathImages::default(),
            hold: FrameHold::Armed,
        }))
    }

    pub fn from_page(page: HostPage) -> Self {
        Self::from_source(ViewSource::Page(page))
    }

    pub fn from_page_at(page: HostPage, place_id: u64) -> Self {
        let mut view = Self::from_page(page);
        let target = ScrollTarget::Fragment {
            plain: place_id,
            item: None,
        };
        view.input.scrolls.arm_target(target, false);
        view
    }

    pub fn open_address(typed: &TypedAddress, net: &NetClient, pins: &mut PinStore) -> Result<Self, String> {
        match &typed.address {
            ViewAddress::Page(page) => Ok(Self::from_page(*page)),
            ViewAddress::Guest(GuestAddress::File { path, route }) => Self::open_local(path, route, net),
            ViewAddress::Guest(GuestAddress::Document { folder, route }) => Self::open_document(folder, route, net),
            ViewAddress::Guest(GuestAddress::Folder { folder, route }) => Self::open_folder(folder, route, net),
            ViewAddress::Guest(GuestAddress::Remote(remote)) => {
                let typed_host = typed.typed_host.clone();
                Ok(Self::open_typed_remote(remote.clone(), typed_host, net, pins))
            }
            ViewAddress::Guest(GuestAddress::Bundle { route }) => Self::open_bundle(route, net),
        }
    }

    pub fn open_bundle(route: &str, net: &NetClient) -> Result<Self, String> {
        Self::load_bundle(route, net).map_err(|error| error.to_string())
    }

    pub fn open_bundle_or_failure(route: &str, net: &NetClient) -> Self {
        Self::load_bundle(route, net).unwrap_or_else(|error| {
            let address = GuestAddress::Bundle {
                route: route.to_owned(),
            };
            Self::from_failed_load(address, error)
        })
    }

    /// The folder at `path` as the origin of its files, a Markdown file in the viewer, and any other path as a `.nak` file
    /// whose assets, when it holds them, are its origin.
    pub fn open_local(path: &Path, route: &str, net: &NetClient) -> Result<Self, String> {
        if path.is_dir() {
            return Self::open_folder(path, route, net);
        }
        if let Some((folder, route)) = split_document_path(path) {
            return Self::open_document(&folder, &route, net);
        }
        Self::open_file(path, route, net)
    }

    /// `open_local` that gives a failure page of the address for a load that fails.
    pub fn open_local_or_failure(path: &Path, route: &str, net: &NetClient) -> Self {
        if path.is_dir() {
            return Self::open_folder_or_failure(path, route, net);
        }
        if let Some((folder, route)) = split_document_path(path) {
            return Self::open_document_or_failure(&folder, &route, net);
        }
        Self::open_file_or_failure(path, route, net)
    }

    pub fn open_document(folder: &Path, route: &str, net: &NetClient) -> Result<Self, String> {
        Self::load_document(folder, route, net)
            .map_err(|error| format!("{}: {error}", format_document_path(folder, route)))
    }

    pub fn open_document_or_failure(folder: &Path, route: &str, net: &NetClient) -> Self {
        Self::load_document(folder, route, net).unwrap_or_else(|error| {
            let address = GuestAddress::Document {
                folder: folder.to_path_buf(),
                route: route.to_owned(),
            };
            Self::from_failed_load(address, error)
        })
    }

    /// The guest of the `.nak` file at `path`, whose requests the assets of a one file answer through `net`.
    pub fn open_file(path: &Path, route: &str, net: &NetClient) -> Result<Self, String> {
        let path = find_image_file(path).map_err(|error| format!("{}: {error}", path.display()))?;
        Self::load_file(&path, route, net).map_err(|error| format!("{}: {error}", path.display()))
    }

    /// The guest of the file at `path` started at `route`, or a failure page of that address that Reload opens again.
    pub fn open_file_or_failure(path: &Path, route: &str, net: &NetClient) -> Self {
        let path = &find_image_file(path).unwrap_or_else(|_| path.to_path_buf());
        Self::load_file(path, route, net).unwrap_or_else(|error| {
            let address = GuestAddress::File {
                path: path.to_path_buf(),
                route: route.to_owned(),
            };
            Self::from_failed_load(address, error)
        })
    }

    /// Opens the app, Markdown viewer, or app catalog that `route` resolves to in `folder`.
    pub fn open_folder(folder: &Path, route: &str, net: &NetClient) -> Result<Self, String> {
        let mut console = ConsoleLog::new(&format_file_title(folder));
        let mut view = Self::load_folder(folder, route, net, &mut console)
            .map_err(|error| format!("{}: {error}", folder.display()))?;
        view.console.merge(console);
        Ok(view)
    }

    /// `open_folder` with a failure page of the address that Reload opens again for a folder that does not open.
    pub fn open_folder_or_failure(folder: &Path, route: &str, net: &NetClient) -> Self {
        let mut console = ConsoleLog::new(&format_file_title(folder));
        let mut view = Self::load_folder(folder, route, net, &mut console).unwrap_or_else(|error| {
            let address = GuestAddress::Folder {
                folder: folder.to_path_buf(),
                route: route.to_owned(),
            };
            Self::from_failed_load(address, error)
        });
        view.console.merge(console);
        view
    }

    pub fn open_remote(remote: RemoteAddress, net: &NetClient, pins: &mut PinStore) -> Self {
        Self::open_typed_remote(remote, None, net, pins)
    }

    pub fn clone_fresh(&self, net: &NetClient, pins: &mut PinStore) -> Result<Self, String> {
        let (address, typed_host) = match &self.source {
            ViewSource::Page(page) => return Ok(Self::from_page(*page)),
            ViewSource::Catalog(catalog) => (Cow::Owned(catalog.to_address()), None),
            ViewSource::Address {
                address, typed_host, ..
            } => (Cow::Borrowed(address), typed_host.clone()),
            ViewSource::Guest(Guest { address, .. }) => (Cow::Borrowed(address), None),
        };
        match &*address {
            GuestAddress::Remote(remote) => Ok(Self::open_typed_remote(remote.clone(), typed_host, net, pins)),
            GuestAddress::File { path, .. } => Self::open_file(path, ROOT_ROUTE, net),
            GuestAddress::Document { folder, route } => Self::open_document(folder, route, net),
            GuestAddress::Folder { folder, route } => Self::open_folder(folder, route, net),
            GuestAddress::Bundle { .. } => Self::open_bundle(ROOT_ROUTE, net),
        }
    }

    /// Holds this View on its app, so a load that answers with another app or with a list of apps fails, and a list of
    /// apps on screen fails at once.
    pub fn lock_to_app(&mut self) {
        let address = match &self.source {
            ViewSource::Guest(guest) => guest.address.clone(),
            ViewSource::Address { address, .. } => address.clone(),
            ViewSource::Catalog(catalog) => catalog.to_address(),
            ViewSource::Page(_) => return,
        };
        let genesis = match &address {
            GuestAddress::Remote(remote) => remote.key().copied(),
            GuestAddress::File { .. }
            | GuestAddress::Document { .. }
            | GuestAddress::Folder { .. }
            | GuestAddress::Bundle { .. } => None,
        };
        let mut lock = AppLock {
            address,
            slug: None,
            genesis,
            app_id: None,
            taskbar_id: None,
        };
        if let ViewSource::Guest(guest) = &self.source {
            lock.learn(guest);
        }
        if lock.taskbar_id.is_none() {
            lock.taskbar_id = lock.format_taskbar_id();
        }
        let failed = matches!(self.source, ViewSource::Catalog(_))
            .then(|| Self::from_failed_load(lock.address.clone(), LoadError::OtherApp));
        self.app_lock = Some(lock);
        self.bar_reveal = BarReveal::None;
        if let Some(failed) = failed {
            self.replace(failed, HistoryWrite::Replace);
        }
    }

    /// Whether `target` reaches the app that app mode holds this View on, with `slug` the app that a history entry ran
    /// there. A View out of app mode reaches every target.
    pub fn opens_locked_app(&self, target: &GuestAddress, slug: Option<&str>) -> bool {
        self.app_lock
            .as_ref()
            .is_none_or(|lock| lock.holds_target(target, slug))
    }

    /// Whether the app of the guest declares that it reads best in app mode.
    pub fn prefers_app_mode(&self) -> bool {
        self.guest().is_some_and(|guest| guest.prefers_app_mode)
    }

    /// Taskbar identity for an app-mode View, derived from the locked app's genesis key and `app_id` (plus the folder
    /// path for the shared Markdown viewer), or from the remote host and port until the first app loads.
    pub fn find_taskbar_app(&self) -> Option<TaskbarApp> {
        let lock = self.app_lock.as_ref()?;
        let relaunch_address = match &lock.address {
            GuestAddress::Bundle { .. } => None,
            GuestAddress::Document { folder, route } => {
                Some(find_document_path(folder, route).to_string_lossy().into_owned())
            }
            address => Some(address.format().into_owned()),
        };
        Some(TaskbarApp {
            id: lock.taskbar_id.clone()?,
            relaunch_address,
        })
    }

    pub fn taskbar_app_id(&self) -> Option<&str> {
        self.app_lock.as_ref()?.taskbar_id.as_deref()
    }

    pub fn format_title(&self) -> Cow<'_, str> {
        match &self.source {
            ViewSource::Guest(guest) if !guest.dynamic_title.is_empty() => Cow::Borrowed(&guest.dynamic_title),
            ViewSource::Page(page) => Cow::Borrowed(page.title()),
            source => source.format_console_label(),
        }
    }

    pub fn format_address(&self) -> Cow<'_, str> {
        match &self.source {
            ViewSource::Guest(guest) => guest.address.format(),
            ViewSource::Address { address, .. } => address.format(),
            ViewSource::Page(page) => Cow::Borrowed(page.address()),
            ViewSource::Catalog(catalog) => Cow::Owned(catalog.to_address().format().into_owned()),
        }
    }

    pub fn format_address_without_key(&self) -> Cow<'_, str> {
        match &self.source {
            ViewSource::Guest(guest) => guest.address.format_without_key(),
            ViewSource::Address { address, .. } => address.format_without_key(),
            ViewSource::Page(page) => Cow::Borrowed(page.address()),
            ViewSource::Catalog(catalog) => Cow::Owned(catalog.to_address().format_without_key().into_owned()),
        }
    }

    pub fn guest(&self) -> Option<&Guest> {
        match &self.source {
            ViewSource::Guest(guest) => Some(guest),
            ViewSource::Address { .. } | ViewSource::Page(_) | ViewSource::Catalog(_) => None,
        }
    }

    pub fn is_home_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(HostPage::Home))
    }

    pub fn is_settings_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(HostPage::Settings))
    }

    pub fn is_themes_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(HostPage::Themes))
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, ViewState::Running { .. })
    }

    pub fn is_stopped(&self) -> bool {
        matches!(
            (&self.source, &self.state),
            (ViewSource::Guest(_), ViewState::Failed(_))
        )
    }

    pub fn find_pin_failure(&self) -> Option<(&RemoteAddress, &LoadError)> {
        match (&self.source, &self.state) {
            (
                ViewSource::Address {
                    address: GuestAddress::Remote(remote),
                    ..
                },
                ViewState::Failed(ViewError::Load(error)),
            ) if error.is_pin_failure() => Some((remote, error)),
            _ => None,
        }
    }

    pub fn has_unsolved_frame(&self) -> bool {
        self.has_unsolved_frame
    }

    pub fn renders_past_deadline(&self) -> bool {
        self.slow_jobs > 0
    }

    pub fn avg_job_us(&self) -> f64 {
        self.avg_job_us
    }

    // @INVARIANT A timer of the guest counts as an animation only when it was due already as its frame ran, so a clock with
    // `wake_at_us` leaves the pacing of the frames and the count of slow jobs as they are, and a wake asked for at once runs
    // paced like a redraw
    pub fn is_animating(&self) -> bool {
        self.requests_every_frame() || (self.is_running() && (self.redraw_at_us != 0 || self.has_due_wake))
    }

    pub fn requests_every_frame(&self) -> bool {
        self.is_running() && self.output_flags & FRAME_OUTPUT_REQUEST_REDRAW != 0
    }

    pub fn is_redraw_due(&self, clock_us: u64) -> bool {
        let due_times = 1..=clock_us;
        let hold_until_us = self.find_hold_until_us().unwrap_or(0);
        self.is_running()
            && (self.output_flags & FRAME_OUTPUT_REQUEST_REDRAW != 0
                || due_times.contains(&self.redraw_at_us)
                || due_times.contains(&self.wake_at_us)
                || due_times.contains(&hold_until_us))
    }

    /// The time the last frame of the guest asked to wake at, or 0.
    pub fn wake_at_us(&self) -> u64 {
        self.wake_at_us
    }

    pub fn redraw_at_us(&self) -> u64 {
        self.redraw_at_us
    }

    /// The end of the hold of a View on screen. A hidden View keeps its hold until a hidden frame runs, so a hide and a show
    /// before that frame end the same hold.
    pub fn find_hold_until_us(&self) -> Option<u64> {
        if !self.is_running() || self.is_hidden {
            return None;
        }
        match self.guest()?.hold {
            FrameHold::Holding { until_us } => Some(until_us),
            FrameHold::Armed | FrameHold::Expired => None,
        }
    }

    pub fn release_hold(&mut self) -> bool {
        let is_running = self.is_running();
        let ViewSource::Guest(guest) = &mut self.source else {
            return false;
        };
        let held = is_running && matches!(guest.hold, FrameHold::Holding { .. });
        if held {
            guest.hold = FrameHold::Expired;
        }
        held
    }

    pub fn is_hidden(&self) -> bool {
        self.is_hidden
    }

    /// Marks the View hidden or shown, and returns whether that changed.
    pub fn set_hidden(&mut self, is_hidden: bool) -> bool {
        if is_hidden {
            self.image_decodes.drop_levels();
        }
        let has_changed = mem::replace(&mut self.is_hidden, is_hidden) != is_hidden;
        if has_changed {
            self.hidden_at = is_hidden.then(Instant::now);
            if let ViewSource::Guest(Guest { net: Some(net), .. }) = &mut self.source {
                net.set_hidden(is_hidden);
            }
        }
        has_changed
    }

    /// Whether a hidden View has a guest that has not received a hidden frame since it hid, which goes out at once.
    pub fn needs_first_hidden_frame(&self) -> bool {
        self.can_render_hidden() && !self.guest_sees_hidden
    }

    /// Returns the Host timestamp at which a hidden View is due to render, or `None` if no hidden frame is pending. The
    /// first hidden frame after hiding is due immediately. Queued completions are due at `refilled_at_us` (when the
    /// publisher key's budget refills to zero), even if `wake_at_us` is further ahead. Otherwise, `wake_at_us` is due
    /// at the next whole second at or after `wake_at_us` and strictly after `last_hidden_run_at_us`, or at
    /// `refilled_at_us` if later.
    // @INVARIANT A timer waits for the budget after its whole second, so it goes out in the same pass as the completions
    // of its key and a stream of another View of the key does not push it to a later second each time
    pub fn calculate_hidden_due_at_us(&self, refilled_at_us: u64) -> Option<u64> {
        if self.needs_first_hidden_frame() {
            return Some(0);
        }
        if !self.can_render_hidden() || !self.guest_sees_hidden {
            return None;
        }
        if self.has_unsent_completions() {
            return Some(refilled_at_us);
        }
        (self.wake_at_us != 0).then(|| {
            let earliest_at_us = self.wake_at_us.max(self.last_hidden_run_at_us.saturating_add(1));
            (earliest_at_us.div_ceil(US_PER_SECOND).saturating_mul(US_PER_SECOND)).max(refilled_at_us)
        })
    }

    /// Whether a View on screen has a guest that saw it hidden last, so its next frame carries `FRAME_INPUT_SHOWN`.
    pub fn needs_shown_frame(&self) -> bool {
        !self.is_hidden && self.guest_sees_hidden && self.accepts_guest_input()
    }

    /// Makes a timer of the guest due now, after the clock of the computer was set or the computer woke from sleep.
    pub fn force_wake(&mut self) {
        if self.wake_at_us != 0 {
            self.wake_at_us = 1;
        }
    }

    // @INVARIANT Input capture requires both the on-screen frame and the guest's latest frame to set
    // `FRAME_OUTPUT_REQUEST_CAPTURE`, so a held frame that drops capture releases immediately without entering a
    // capture requested only by an unpresented held frame
    pub fn wants_capture(&self) -> bool {
        let flags = self.output_flags & self.solver.output_flags();
        self.is_running() && flags & FRAME_OUTPUT_REQUEST_CAPTURE != 0
    }

    /// Whether the last frame of the guest read a hover, so a change of the element under the pointer renders it again.
    pub fn wants_hover_wake(&self) -> bool {
        self.is_running() && self.output_flags & FRAME_OUTPUT_HOVER_WAKE != 0
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, ViewState::Loading { .. }) || self.pending_load.is_some()
    }

    /// Whether the View shows the page of an address that is loading or did not open, which names its load itself.
    pub fn is_status_page(&self) -> bool {
        matches!(self.source, ViewSource::Address { .. })
    }

    pub fn history(&self) -> &History {
        &self.history
    }

    pub fn load_banner(&self) -> Option<&LoadBanner> {
        self.load_banner.as_ref()
    }

    /// The banner of a load comes first, and a failure page of that address second.
    pub fn find_search_offer(&self) -> Option<&str> {
        if let Some(banner) = &self.load_banner {
            let has_failed_lookup = matches!(banner.error, LoadError::Resolve(_));
            return banner.request.typed_host.as_deref().filter(|_| has_failed_lookup);
        }
        match (&self.source, &self.state) {
            (ViewSource::Address { typed_host, .. }, ViewState::Failed(ViewError::Load(LoadError::Resolve(_)))) => {
                typed_host.as_deref()
            }
            _ => None,
        }
    }

    pub fn dismiss_load_banner(&mut self) {
        self.load_banner = None;
    }

    /// Takes the banner of a failed load and returns its request, which Retry starts again.
    pub fn take_load_request(&mut self) -> Option<LoadRequest> {
        self.load_banner.take().map(|banner| banner.request)
    }

    pub fn has_pending_load(&self) -> bool {
        self.pending_load.is_some()
    }

    pub fn find_load_started_at(&self) -> Option<Instant> {
        self.pending_load.as_ref().map(|pending| pending.started_at)
    }

    /// The step from the entry on screen to the entry `delta` away from the target of a pending Back or Forward, or from
    /// the entry on screen without one, with that entry.
    pub fn find_step(&self, delta: isize) -> Option<(isize, &HistoryEntry)> {
        let pending = match self.pending_load.as_ref().map(|pending| pending.request.write) {
            Some(HistoryWrite::Step(pending)) => pending,
            _ => 0,
        };
        let step = pending.checked_add(delta)?;
        Some((step, self.history.peek(step)?))
    }

    pub fn can_step(&self, delta: isize) -> bool {
        self.find_step(delta).is_some()
    }

    /// Gives the guest the status of its link key, after a change of the route without a load that adds or drops it.
    pub fn set_key_status(&mut self, key_status: KeyStatus) {
        if let ViewSource::Guest(guest) = &mut self.source {
            guest.key.status = key_status;
        }
    }

    /// Gives the calls of a guest of the publisher of `position` the position the store moved to or took.
    pub fn move_call_position(&mut self, position: PublisherIdentity) {
        if let Some(staged) = self.staged_mut() {
            staged.move_call_position(position);
        }
        if let ViewSource::Guest(guest) = &mut self.source
            && let Some(net) = &mut guest.net
        {
            net.move_position(position);
        }
    }

    pub fn publisher_key(&self) -> Option<&PublisherKey> {
        match &self.source {
            ViewSource::Guest(guest) => Some(&guest.key),
            ViewSource::Catalog(catalog) => catalog.key(),
            ViewSource::Address { .. } | ViewSource::Page(_) => None,
        }
    }

    /// The id of the guest in the exceptions of the theme for apps. It outlives a new version, address or place on disk,
    /// and every local Markdown file has the one of the viewer.
    pub fn calculate_app_color_id(&self) -> Option<String> {
        let ViewSource::Guest(guest) = &self.source else {
            return None;
        };
        let identity = [guest.key.genesis.as_slice(), &guest.read_header().app_id].concat();
        Some(format_app_hash(&identity))
    }

    /// The name of the guest in the list of those exceptions, which a title it sets while it runs does not change.
    pub fn format_app_name(&self) -> Cow<'_, str> {
        match self.shown_key() {
            Some(_) => self.source.format_console_label(),
            None => Cow::Borrowed(LOCAL_VIEWER_NAME),
        }
    }

    /// Publisher key shown in the window chrome, returning `None` for the embedded viewer (`LOCAL_VIEWER_KEY`).
    pub fn shown_key(&self) -> Option<&PublisherKey> {
        self.publisher_key().filter(|key| key.genesis != LOCAL_VIEWER_KEY)
    }

    pub fn remote(&self) -> Option<&RemoteAddress> {
        match &self.source {
            ViewSource::Guest(guest) => guest.remote(),
            ViewSource::Catalog(catalog) => catalog.remote(),
            ViewSource::Address { .. } | ViewSource::Page(_) => None,
        }
    }

    /// The address and the slug that a relative link of the page and a link to another app of its server resolve against.
    /// A guest has them, and the list of the apps of a folder, whose rows link to the paths of the apps.
    pub fn find_link_base(&self) -> Option<(Cow<'_, GuestAddress>, &str)> {
        match &self.source {
            ViewSource::Guest(guest) => Some((Cow::Borrowed(guest.address()), guest.slug())),
            ViewSource::Catalog(
                catalog @ CatalogPage {
                    origin: CatalogOrigin::Folder { .. },
                    ..
                },
            ) => Some((Cow::Owned(catalog.to_address()), "")),
            _ => None,
        }
    }

    pub fn holds_host_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(_) | ViewSource::Catalog(_))
    }

    pub fn is_host_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(_))
    }

    pub fn catalog(&self) -> Option<&CatalogPage> {
        match &self.source {
            ViewSource::Catalog(catalog) => Some(catalog),
            _ => None,
        }
    }

    pub fn find_running_guest(&self) -> Option<&Guest> {
        self.guest().filter(|_| self.is_running())
    }

    /// Whether the guest on screen takes `entry` as a change of its route without a load, an entry of its app with the
    /// host, the port and the link key it runs, or its local file.
    pub fn can_change_route(&self, entry: &HistoryEntry) -> bool {
        let Some(guest) = self.find_running_guest() else {
            return false;
        };
        match (&entry.address, &entry.slug, guest.address()) {
            (ViewAddress::Guest(GuestAddress::Remote(remote)), Some(slug), _) => self.runs_app(remote, slug),
            (ViewAddress::Guest(GuestAddress::File { path, .. }), _, GuestAddress::File { path: running, .. }) => {
                path == running
            }
            (ViewAddress::Guest(GuestAddress::Bundle { .. }), _, GuestAddress::Bundle { .. }) => true,
            (
                ViewAddress::Guest(GuestAddress::Document { folder, .. }),
                _,
                GuestAddress::Document { folder: running, .. },
            ) => folder == running,
            (
                ViewAddress::Guest(GuestAddress::Folder { folder, .. }),
                Some(slug),
                GuestAddress::Folder { folder: running, .. },
            ) => folder == running && *slug == guest.slug,
            _ => false,
        }
    }

    pub fn console(&self) -> &ConsoleLog {
        &self.console
    }

    pub fn console_mut(&mut self) -> &mut ConsoleLog {
        &mut self.console
    }

    pub fn to_entry(&self) -> HistoryEntry {
        self.source.to_entry()
    }

    pub fn holds_job(&self, ticket: u64) -> bool {
        matches!(
            self.instance_state(),
            Some(InstanceState::InFlight { ticket: held, .. }) if *held == ticket
        )
    }

    pub fn is_in_flight(&self) -> bool {
        matches!(self.instance_state(), Some(InstanceState::InFlight { .. }))
    }

    pub fn is_opening(&self) -> bool {
        matches!(
            self.instance_state(),
            Some(InstanceState::InFlight { is_opening: true, .. })
        )
    }

    pub fn mark_immediate_input(&mut self) {
        self.has_immediate_input = true;
    }

    /// Whether the job that came back draws at once, because it opens the guest or answers an input of the user, or because
    /// it was out when that input came.
    pub fn has_immediate_arrival(&self) -> bool {
        match self.instance_state() {
            Some(InstanceState::InFlight {
                returned: Some(job), ..
            }) => job.is_immediate || self.has_immediate_input,
            _ => false,
        }
    }

    /// Drops the mark of an input that no job took, so a later job of an animation never draws past the vertical blank.
    pub fn clear_immediate_input(&mut self) {
        self.has_immediate_input &= self.is_in_flight();
    }

    pub fn has_returned_job(&self) -> bool {
        matches!(
            self.instance_state(),
            Some(InstanceState::InFlight { returned: Some(_), .. })
        )
    }

    pub fn holds_load_ticket(&self, ticket: u64) -> bool {
        matches!(self.state, ViewState::Loading { ticket: loading, .. } if loading == ticket)
            || (self.pending_load.as_ref()).is_some_and(|pending| pending.link.ticket == ticket)
            || (self.staged()).is_some_and(|staged| staged.holds_load_ticket(ticket))
            || matches!(
                &self.source,
                ViewSource::Guest(guest) if guest.fault_symbol == FaultSymbol::LookingUp { ticket }
                    || guest.net.as_ref().is_some_and(|net| net.holds_ticket(ticket))
                    || guest.paths.holds_ticket(ticket)
            )
    }

    /// Whether a running guest that holds its instance has never run `render()`, or a page of the Host has no elements.
    pub fn needs_opening_frame(&self) -> bool {
        match &self.source {
            ViewSource::Guest(Guest {
                instance: InstanceState::Ready { instance, .. },
                ..
            }) => self.is_running() && !instance.has_rendered(),
            ViewSource::Guest(_) => false,
            ViewSource::Page(_) | ViewSource::Catalog(_) | ViewSource::Address { .. } => {
                self.solver.elements().is_empty()
            }
        }
    }

    pub fn element_count(&self) -> usize {
        self.solver.elements().len()
    }

    pub fn background_color(&self) -> Option<u32> {
        let root = self.solver.elements().first()?;
        (root.bg_color & 0xFF == 0xFF).then_some(root.bg_color)
    }

    pub fn find_hot_index(&self, pointer_x: i32, pointer_y: i32) -> Option<u32> {
        let hot_index = self.solver.find_hot_index(pointer_x, pointer_y);
        hot_index.map(|index| index as u32)
    }

    pub fn collect_hover_ids(&self, pointer_x: i32, pointer_y: i32) -> [u64; FRAME_HOVER_IDS] {
        self.solver.collect_hover_ids(pointer_x, pointer_y)
    }

    pub fn find_cursor_at(&self, pointer_x: i32, pointer_y: i32) -> u8 {
        self.solver.find_cursor_at(pointer_x, pointer_y)
    }

    pub fn is_drag_capture_at(&self, pointer_x: i32, pointer_y: i32) -> bool {
        self.solver.is_drag_capture_at(pointer_x, pointer_y)
    }

    /// The hot element of the last solve, the one the pane is painted with.
    pub fn solved_hot_index(&self) -> Option<u32> {
        self.solved_hot_index
    }

    /// The element the focus ring is around, which the View keeps in step with each frame it adopts.
    pub fn focus_ring_index(&self) -> Option<usize> {
        self.focus_ring_index
    }

    pub fn solver(&self) -> &LayoutSolver {
        &self.solver
    }

    /// The device pixels per logical pixel of this View, in thousandths, which its solves use and its guest reads.
    pub fn scale_permille(&self) -> u16 {
        self.solver.scale_permille()
    }

    /// Moves the View to `scale_permille` with its glides ended, and with its scroll, its content and the scroll of its text
    /// input at the same place in the device pixels of the new scale.
    pub fn set_scale(&mut self, scale_permille: u16) {
        let from = self.scale_permille();
        let to = resolve_scale_permille(scale_permille);
        if to == from {
            return;
        }
        self.finish_glides();
        self.input.scrolls.rescale(from, to);
        if let Some(field) = &mut self.input.field_edit {
            field.edit.rescale(from, to);
        }
        self.solver.set_scale(to);
    }

    pub fn zoom_pct(&self) -> Option<u16> {
        self.zoom_pct
    }

    /// The scale of the zoom reaches the View only through `set_scale`.
    pub fn set_zoom_pct(&mut self, zoom_pct: Option<u16>) {
        self.zoom_pct = zoom_pct;
    }

    /// Whether a running guest has not seen the element with the focus yet, or an edit or an Enter of a field.
    pub fn has_unsent_focus_input(&self) -> bool {
        let field = self.input.field_edit.as_ref();
        self.accepts_guest_input()
            && (self.focused_id() != self.input.sent_focused_id
                || field.is_some_and(|field| field.pending_flags != 0)
                || !self.input.departed_edits.is_empty())
    }

    /// The id of the text input or the other element with the focus, or 0.
    pub fn focused_id(&self) -> u64 {
        let field = self.input.field_edit.as_ref();
        field.map_or(self.input.keyboard_focus, |field| field.id)
    }

    /// Moves the focus to `id` with the focus ring, a text input with all of its text selected and any other element as the
    /// keyboard focus, and scrolls every scroll container around the element until the element is in sight. The caller hands
    /// over a text input already focused.
    pub fn show_keyboard_focus(&mut self, id: u64) {
        let link_focus = mem::take(&mut self.input.link_focus);
        if self.input.field_edit.as_ref().is_none_or(|field| field.id != id) {
            self.input.keyboard_focus = id;
        }
        self.input.focus_ring_id = id;
        self.focus_ring_index = self.solver.find_focusable_index(id);
        self.keep_focus_anchor(self.focus_ring_index, link_focus);
        if let Some(index) = self.focus_ring_index {
            self.input.key_scroll_id = self.collect_scroll_ids(index).first().copied();
        }
        self.scroll_focus_into_view();
    }

    /// Gives the focus to `id`, an element other than a text input, without a focus ring, as a `request_focus` of the guest
    /// and a press on a control do, and takes the keyboard focus and the ring away for 0, as a press on the page does.
    pub fn set_keyboard_focus(&mut self, id: u64) {
        let link_focus = mem::take(&mut self.input.link_focus);
        self.input.keyboard_focus = id;
        self.input.focus_ring_id = 0;
        self.focus_ring_index = None;
        let index = (id != 0).then(|| self.solver.find_focusable_index(id)).flatten();
        self.keep_focus_anchor(index, link_focus);
    }

    // @INVARIANT A hue over black changes no byte of the color and no field of the solve key, so the kept solve goes
    pub fn keep_color_memory(&mut self, kept: ColorMemory) {
        let memory = &mut self.input.color_memory;
        memory.retain(|other| other.id != kept.id);
        memory.push(kept);
        if memory.len() > MAX_COLOR_MEMORY {
            memory.remove(0);
        }
        self.solve_cache.forget();
    }

    /// Keeps the keyboard focus as the link Enter follows when the person moved it onto a link of the Host.
    pub fn mark_link_focus(&mut self) {
        let focus = self.input.keyboard_focus;
        let is_host_link =
            (self.solver.find_focusable_index(focus)).is_some_and(|index| self.solver.find_link(index).is_some());
        if focus != 0 && is_host_link {
            self.input.link_focus = focus;
        }
    }

    /// Opens the context menu of the element `id` at `point`, device pixels from the top left of the View, as a right
    /// click of that element that holds the right button down on it when `is_pressed`.
    pub fn open_context_menu(&mut self, id: u64, point: [i32; 2], is_pressed: bool) {
        let right_click = &mut self.input.queue.right_click;
        right_click.right_clicked_id = id;
        right_click.context_menu_id = id;
        if is_pressed {
            right_click.right_pressed_id = id;
        }
        // A right click from the keys queues no event, so a click without an id runs the frame that carries it
        self.input.pending_click.get_or_insert(0);
        self.solver.set_context_menu_point(Some(point));
        self.solve_cache.forget();
    }

    /// Closes the context menu of the View, and returns whether one was open.
    pub fn close_context_menu(&mut self) -> bool {
        if mem::take(&mut self.input.queue.right_click.context_menu_id) == 0 {
            return false;
        }
        self.solver.set_context_menu_point(None);
        self.solve_cache.forget();
        true
    }

    /// Whether a running guest has an event in its queue that runs it by itself.
    pub fn has_unsent_events(&self) -> bool {
        self.accepts_guest_input() && self.input.queue.has_waking_events()
    }

    pub fn has_unsent_completions(&self) -> bool {
        self.accepts_guest_input()
            && (self.guest()).is_some_and(|guest| guest.net.as_ref().is_some_and(GuestNet::has_completions))
    }

    pub fn has_unsent_file_change(&self) -> bool {
        self.has_changed_files && !self.is_hidden && self.accepts_guest_input()
    }

    pub fn has_unsent_watch(&self) -> bool {
        self.accepts_guest_input() && self.has_unsent_watch
    }

    /// Whether a shown View runs a guest whose frame is valid for viewport sizes that leave out the size `viewport` gives,
    /// so the guest renders before the next solve. A hidden View waits until it is shown, and `viewport` runs only for a
    /// frame that asked for a range.
    pub fn is_outside_valid_range(&self, viewport: impl FnOnce() -> [u16; 2]) -> bool {
        !self.is_hidden
            && self.accepts_guest_input()
            && self.solver.valid_ranges() != [[0; 2]; 2]
            && !self.solver.is_viewport_valid(viewport())
    }

    /// Whether this View runs a guest that takes keys, text and pointer events, which a page of the Host never does.
    pub fn accepts_guest_input(&self) -> bool {
        self.guest().is_some() && self.is_running()
    }

    /// Whether a wheel on `axis` at `pointer_x` and `pointer_y` inside the View reaches the guest, because no scroll
    /// container around the element under the pointer and no focused text area under it can scroll on that axis.
    pub fn passes_wheel_to_guest(&self, pointer_x: i32, pointer_y: i32, axis: usize) -> bool {
        let has_field = self.find_wheel_field(pointer_x, pointer_y, axis).is_some();
        let ids = self.collect_pointer_scroll_ids(pointer_x, pointer_y);
        let can_scroll = (ids.into_iter()).any(|id| self.calculate_max_scroll(Scrollbar { id, axis }) > 0);
        self.accepts_guest_input() && !can_scroll && !has_field
    }

    /// The ids of the scroll containers around the element `index`, the element included, the innermost first. A container
    /// keeps a range of 0 on an axis without its scroll bit, so no input moves it on that axis.
    pub fn collect_scroll_ids(&self, index: usize) -> Vec<u64> {
        let elements = self.solver.elements();
        let mut ids = Vec::new();
        let mut at = index;
        while let Some(element) = elements.get(at) {
            if (element.layout_flags & SCROLL_BITS) != 0 {
                ids.push(element.id);
            }
            if at == 0 {
                break;
            }
            at = element.parent_index as usize;
        }
        ids
    }

    /// The ids of the scroll containers around the element under the pointer, the innermost first.
    pub fn collect_pointer_scroll_ids(&self, pointer_x: i32, pointer_y: i32) -> Vec<u64> {
        let index = self.solver.find_topmost_index_at(pointer_x, pointer_y);
        index.map_or_else(Vec::new, |index| self.collect_scroll_ids(index))
    }

    /// Whether the wheel target `id` is still under the pointer, the text area with focus under it or a scroll container
    /// around the element under it.
    pub fn is_wheel_target_at(&self, pointer_x: i32, pointer_y: i32, id: u64) -> bool {
        self.find_hot_text_area(pointer_x, pointer_y) == Some(id)
            || self.collect_pointer_scroll_ids(pointer_x, pointer_y).contains(&id)
    }

    /// Whether the wheel target `id`, the text area with focus or a scroll container of the last solve, scrolls on `axis`.
    pub fn scrolls_on_axis(&self, id: u64, axis: usize) -> bool {
        let field = self.input.field_edit.as_ref();
        if field.is_some_and(|field| field.id == id && field.edit.is_multiline()) {
            return axis == VERTICAL;
        }
        let index = self.find_solved_scroll_index(id);
        index.is_some_and(|index| (self.solver.elements()[index].layout_flags & SCROLL_AXIS_BITS[axis]) != 0)
    }

    /// How far the wheel target `bar`, the text area with focus or a scroll container, can still move on its axis from where
    /// its glide comes to rest, toward its start and toward its end. The text area with focus moves on y and has no room on x.
    pub fn calculate_wheel_room(&self, bar: Scrollbar) -> [i32; 2] {
        let field = self.input.field_edit.as_ref();
        if let Some(field) = field.filter(|field| field.id == bar.id && field.edit.is_multiline()) {
            if bar.axis != VERTICAL {
                return [0; 2];
            }
            let max = self.solver.field_max_scroll()[VERTICAL].max(0);
            let destination = field.edit.calculate_scroll_destination().clamp(0, max);
            return [destination, max - destination];
        }
        let destination = self.input.scrolls.calculate_glide_destination(bar);
        [destination, self.calculate_max_scroll(bar) - destination]
    }

    /// The scroll containers on `axis` the keys move, from the one the last press or Tab reached out to the root, or else
    /// the root.
    pub fn collect_key_scroll_chain(&self, axis: usize) -> Vec<Scrollbar> {
        let key_scroll_id = self.input.key_scroll_id;
        let index = key_scroll_id.and_then(|id| self.find_solved_scroll_index(id));
        match index {
            Some(index) => (self.collect_scroll_ids(index).into_iter())
                .map(|id| Scrollbar { id, axis })
                .collect(),
            None => self.find_root_bar(axis).into_iter().collect(),
        }
    }

    /// The scrollbar of the root on `axis`, when the root scrolls on that axis.
    pub fn find_root_bar(&self, axis: usize) -> Option<Scrollbar> {
        let root = self.solver.elements().first()?;
        let scrolls = (root.layout_flags & SCROLL_AXIS_BITS[axis]) != 0;
        let record = self.solver.find_root_scroll().filter(|_| scrolls);
        record.map(|record| Scrollbar { id: record.id, axis })
    }

    /// The scrollbar whose band lies under the pointer in the last solve, as `LayoutSolver::find_scrollbar_at` finds it.
    pub fn find_scrollbar_at(&self, pointer_x: i32, pointer_y: i32) -> Option<Scrollbar> {
        (self.solver).find_scrollbar_at(pointer_x, pointer_y, &self.input.scrolls)
    }

    /// Queues the initial environment ahead of all events for a new guest. `environment` excludes `ENV_DARK`, which is
    /// derived from `settings` for this guest.
    pub fn start_guest_input(&mut self, environment: &HostEnvironment, settings: &SettingsState) {
        let environment = self.resolve_app_theme(environment, settings);
        if self.guest().is_some() {
            self.input.queue.push_environment_first(&environment);
        }
    }

    /// Queues an environment update for a guest (hidden or visible), replacing any pending one. `is_new` reports whether
    /// `environment` changed since the previous call. Returns whether the environment or effective theme changed.
    // @INVARIANT Guests still wake when only their theme changed because translation needs a fresh author-colored frame.
    pub fn push_environment(&mut self, environment: &HostEnvironment, settings: &SettingsState, is_new: bool) -> bool {
        let before = (self.input.env_flags, self.input.queue.app_theme);
        let resolved = self.resolve_app_theme(environment, settings);
        let has_guest = self.guest().is_some();
        let mut has_changed = has_guest && (is_new || before != (self.input.env_flags, self.input.queue.app_theme));
        if has_changed {
            self.input.queue.push_environment(&resolved);
        }
        if let Some(staged) = self.staged_mut() {
            has_changed |= staged.push_environment(environment, settings, is_new);
        }
        has_changed
    }

    /// Gives the focus to the text input `id` of the last frame with all of its text selected, as Tab does, and takes it away
    /// when the frame has no such field or the View is not running. An edit or an Enter of the field the focus leaves waits
    /// for a `render()` that carries it ahead of the field with focus.
    pub fn focus_field(&mut self, id: u64) {
        let link_focus = mem::take(&mut self.input.link_focus);
        let is_running = self.is_running();
        let solver = &self.solver;
        let departed = &mut self.input.departed_edits;
        let left = &mut self.input.left_edits;
        let input = solver.find_text_input(id).filter(|_| is_running);
        // @INVARIANT A field the focus comes back to takes its departed edit back, so an id is in one place at most and the
        // parts of a long edit that are left go on from the text the guest holds
        let new_field = input.map(|input| {
            let position = departed.iter().position(|field| field.id == id);
            if let Some(mut field) = position.and_then(|position| departed.remove(position)) {
                field.edit.select_all();
                return field;
            }
            let text = solver.field_text(&input);
            let mut edit = TextEdit::new(text, input.capacity as usize, input.is_multiline, input.is_masked);
            let position = left.iter().position(|field| field.id == id);
            if let Some(field) = position.and_then(|position| left.remove(position)) {
                edit.take_history(field.edit);
            }
            edit.set_read_only(input.is_read_only);
            FieldEdit {
                id,
                edit,
                pending_flags: 0,
                expected_text: None,
            }
        });
        if new_field.is_some() {
            self.input.keyboard_focus = 0;
        }
        self.input.focus_ring_id = 0;
        self.focus_ring_index = None;
        self.keep_focus_anchor(input.map(|input| input.index), link_focus);
        let old_field = mem::replace(&mut self.input.field_edit, new_field);
        if let Some(field) = old_field.filter(|field| field.id != id && is_running) {
            if field.pending_flags != 0 {
                self.input.departed_edits.push_back(field);
            } else {
                self.input.keep_left_edit(field);
            }
        }
    }

    /// Puts the caret of the field with focus after its last character with nothing selected, so text typed after a
    /// `request_focus` of the guest goes to the end of the field.
    pub fn place_field_caret_at_end(&mut self) {
        if let Some(field) = self.input.field_edit.as_mut() {
            let end = field.edit.text().len();
            field.edit.place_caret(end, false);
        }
    }

    /// Moves the caret of the field with focus `step` lines, at `x` inside the line, at the x it kept, or at the x of the caret.
    pub fn move_field_caret(
        &mut self,
        step: isize,
        x: Option<i32>,
        extends_selection: bool,
        metrics: &mut TextMetrics,
    ) -> bool {
        let Some(FieldEdit { id, edit, .. }) = &mut self.input.field_edit else {
            return false;
        };
        let x = x.or(edit.desired_x());
        let focus = edit.to_focused_field(*id);
        let target = self.solver.find_field_byte(focus, step, x, metrics);
        let Some(CaretTarget { byte, x }) = target else {
            return false;
        };
        let desired_x = (step != 0).then_some(x);
        edit.place_caret_on_line(byte, desired_x, extends_selection);
        true
    }

    /// The targets a wheel on `axis` at the pointer tries in turn, the scrollbar on that axis under the pointer, the text area
    /// with focus under the pointer when it scrolls on that axis, and the scroll containers around the element under the
    /// pointer from the innermost out.
    pub fn collect_wheel_targets(
        &self,
        pointer_x: i32,
        pointer_y: i32,
        bar: Option<Scrollbar>,
        axis: usize,
    ) -> Vec<Scrollbar> {
        let mut targets: Vec<Scrollbar> = bar.filter(|bar| bar.axis == axis).into_iter().collect();
        if let Some(id) = self.find_wheel_field(pointer_x, pointer_y, axis) {
            targets.push(Scrollbar { id, axis });
        }
        for id in self.collect_pointer_scroll_ids(pointer_x, pointer_y) {
            let chained = Scrollbar { id, axis };
            if !targets.contains(&chained) {
                targets.push(chained);
            }
        }
        targets
    }

    /// Moves the wheel target `bar`, of the text area with focus or of a scroll container, by `delta_px`, with a glide or at
    /// once with the distance its glide had left, and returns whether it moved.
    pub fn scroll_target_by_wheel(&mut self, bar: Scrollbar, delta_px: i32, glides: bool) -> bool {
        let max_scroll = self.solver.field_max_scroll();
        let field = self.input.field_edit.as_mut();
        if let Some(field) = field.filter(|field| field.id == bar.id && field.edit.is_multiline()) {
            if glides {
                return field.edit.glide_by(delta_px, max_scroll);
            }
            let pending_px = field.edit.finish_glide();
            return (field.edit).scroll_by(delta_px.saturating_add(pending_px), max_scroll);
        }
        if glides {
            return self.glide_by(bar, delta_px);
        }
        let pending_px = self.input.scrolls.finish_glide(bar);
        self.scroll_by(bar, delta_px.saturating_add(pending_px))
    }

    pub fn scroll_field_by(&mut self, delta_px: i32) -> bool {
        let max_scroll = self.solver.field_max_scroll();
        let field = self.input.field_edit.as_mut();
        field.is_some_and(|field| field.edit.scroll_by(delta_px, max_scroll))
    }

    pub fn has_field_scroll_room(&self, speed: f64) -> bool {
        let scroll = self.solver.field_scroll();
        let max_scroll = self.solver.field_max_scroll();
        (0..2).any(|axis| (speed < 0.0 && scroll[axis] > 0) || (speed > 0.0 && scroll[axis] < max_scroll[axis]))
    }

    pub fn calculate_field_overshoot(&self, pointer_x: i32, pointer_y: i32) -> i32 {
        let solver = &self.solver;
        let field = self.input.field_edit.as_ref();
        let input = field
            .and_then(|field| solver.find_text_input(field.id))
            .filter(|input| input.index < solver.count_solved_nodes());
        input.map_or(0, |input| {
            let clip = solver.node_clip(input.index);
            let [at, min, max] = if input.is_multiline {
                [pointer_y, clip.min_y, clip.max_y]
            } else {
                [pointer_x, clip.min_x, clip.max_x]
            };
            (at - (max - 1)).max(0) - (min - at).max(0)
        })
    }

    pub fn place_field_caret(
        &mut self,
        pointer_x: i32,
        pointer_y: i32,
        pressed_unit: Option<TextUnit>,
        metrics: &mut TextMetrics,
    ) -> bool {
        let is_past_edge = self.calculate_field_overshoot(pointer_x, pointer_y) != 0;
        let Some(field) = &mut self.input.field_edit else {
            return false;
        };
        let unit = pressed_unit.unwrap_or(field.edit.selection_unit());
        let picks_glyph_cell = unit != TextUnit::Char;
        let byte = self
            .solver
            .find_input_byte_at(field.id, pointer_x, pointer_y, picks_glyph_cell, metrics);
        if let Some(byte) = byte {
            field.edit.place_caret_by_unit(byte, pressed_unit);
            if is_past_edge {
                field.edit.stop_following_caret();
            }
        }
        byte.is_some()
    }

    pub fn dispatch_render(
        &mut self,
        mut context: FrameContext,
        is_opening: bool,
        settings: &SettingsState,
        timings: &mut FrameTimings,
    ) -> Option<RenderJob> {
        let started = Instant::now();
        let focused_id = self.focused_id();
        let untold_route_change = self.find_untold_route_change();
        let is_running = self.is_running();
        let leaves_valid_range = self.is_outside_valid_range(|| [context.viewport_width, context.viewport_height]);
        let guest = match &mut self.source {
            ViewSource::Guest(guest) => guest,
            ViewSource::Page(_) | ViewSource::Catalog(_) => {
                self.build_page(settings);
                record_host_frame(timings, started);
                return None;
            }
            ViewSource::Address { .. } => {
                self.write_address_frame(context.hover_ids[0], context.wall_clock_ms / 1000, settings);
                record_host_frame(timings, started);
                return None;
            }
        };
        if !is_running || !matches!(guest.instance, InstanceState::Ready { .. }) {
            return None;
        }
        context.focused_id = focused_id;
        context.env_flags = self.input.env_flags;
        let has_rendered = matches!(&guest.instance, InstanceState::Ready { instance, .. } if instance.has_rendered());
        // @INVARIANT A frame of a hidden View carries FRAME_INPUT_HIDDEN on either path, and the first frame on screen
        // after it FRAME_INPUT_SHOWN, so a guest never reads SHOWN while it is hidden
        if self.is_hidden {
            context.input_flags |= FRAME_INPUT_HIDDEN;
            self.guest_sees_hidden = true;
        } else if has_rendered && mem::take(&mut self.guest_sees_hidden) {
            context.input_flags |= FRAME_INPUT_SHOWN;
        }
        if has_rendered && !self.is_hidden && mem::take(&mut self.has_changed_files) {
            context.input_flags |= FRAME_INPUT_FILES_CHANGED;
        }
        self.sent_viewport = [context.viewport_width, context.viewport_height];
        self.sent_scale = context.scale_permille;
        // Frame 0 reads the initial route directly without `FRAME_INPUT_ROUTE_CHANGED`, while a post-render `is_opening`
        // dispatch (such as a DevTools engine toggle) still reports any pending route change
        if untold_route_change.is_some() && has_rendered {
            context.input_flags |= FRAME_INPUT_ROUTE_CHANGED;
        }
        let mut job = guest.lend_job(context, is_opening, false);
        job.app_theme = self.input.queue.app_theme;
        job.route_count = untold_route_change;
        job.has_push_activation = self.input.has_push_activation;
        job.is_immediate = mem::take(&mut self.has_immediate_input) || is_opening;
        let budget = job.instance.calculate_input_budget();
        let arena_end = job.instance.calculate_arena_end();
        let max_inserted = calculate_max_inserted(budget, self.watches.len(), guest.route.len());
        let input = &mut self.input;
        let sent_field = input.departed_edits.front_mut().or(input.field_edit.as_mut());
        // @INVARIANT TEXT_EDITED and TEXT_SUBMITTED go out only with a splice and never in the same frame, so an edit always
        // reaches the guest before its Enter
        let splice_input = sent_field.and_then(|field| {
            let splice = build_text_splice(field, &self.solver, max_inserted);
            if splice.is_none() {
                field.pending_flags = 0;
            } else if field.expected_text.is_some() {
                job.context.input_flags |= FRAME_INPUT_TEXT_EDITED;
            } else if field.pending_flags & FRAME_INPUT_TEXT_EDITED != 0 {
                job.context.input_flags |= FRAME_INPUT_TEXT_EDITED;
                field.pending_flags &= !FRAME_INPUT_TEXT_EDITED;
            } else {
                job.context.input_flags |= mem::take(&mut field.pending_flags);
            }
            let field = &*field;
            splice.map(|splice| {
                let start = splice.start as usize;
                TextSpliceInput {
                    splice,
                    inserted: &field.edit.text()[start..start + splice.inserted_len as usize],
                }
            })
        });
        if let FrameHold::Holding { until_us } = guest.hold
            && job.context.timestamp_us >= until_us
        {
            guest.hold = FrameHold::Expired;
        }
        job.input = mem::take(&mut self.input_bytes);
        job.sqes = mem::take(&mut self.sqes);
        let has_key_or_button = write_input_region(
            splice_input.as_ref(),
            &self.watches,
            &guest.route,
            guest.net.as_mut(),
            &mut job.completion_writes,
            &mut input.queue,
            budget,
            arena_end,
            &mut job.context,
            &mut job.input,
        );
        // @INVARIANT A hold starts only on a frame with a click, a key, a pointer button or a route change of the Host, on
        // the frame after it and on the frame after a navigation of the guest. The events of the frame are known only once
        // the input region took them
        if has_key_or_button || job.context.clicked_id != 0 || job.context.input_flags & FRAME_INPUT_ROUTE_CHANGED != 0
        {
            self.hold_trigger_frames = 2;
        }
        let may_start_hold = self.hold_trigger_frames > 0;
        self.hold_trigger_frames = self.hold_trigger_frames.saturating_sub(1);
        // @INVARIANT Frames carrying a text edit, field submit, or `FRAME_INPUT_SHOWN` bypass holding so typed text appears
        // immediately and field submits present on the page where Enter was pressed
        let shows_now = FRAME_INPUT_TEXT_EDITED | FRAME_INPUT_TEXT_SUBMITTED | FRAME_INPUT_SHOWN;
        let may_hold_now = match guest.hold {
            FrameHold::Armed => may_start_hold,
            FrameHold::Holding { .. } => true,
            FrameHold::Expired => false,
        };
        // A staged View swaps in at its commit, so its frames do not hold
        job.may_hold = !is_opening
            && !self.is_hidden
            && !self.is_staged
            && !leaves_valid_range
            && job.app_theme == self.drawn_app_theme
            && job.context.input_flags & shows_now == 0
            && may_hold_now;
        self.sent_watches.clone_from(&self.watches);
        self.has_unsent_watch = false;
        if (input.departed_edits.front()).is_some_and(|field| field.expected_text.is_none() && field.pending_flags == 0)
            && let Some(field) = input.departed_edits.pop_front()
        {
            input.keep_left_edit(field);
        }
        input.sent_focused_id = job.context.focused_id;
        Some(job)
    }

    /// Hands out a frame of a hidden View with `FRAME_INPUT_HIDDEN`, which the Host reads with no Pass 0. The guest gets the
    /// size and the focus it last rendered with, no pointer, no hover and no edit of a field, and its queued events.
    // @INVARIANT A hidden frame carries no splice, so the edits of a field wait for a frame whose Pass 0 the field follows
    pub fn dispatch_hidden_render(&mut self, timestamp_us: u64, wall_clock_ms: u64) -> Option<RenderJob> {
        let is_running = self.is_running();
        let route_count = self.find_untold_route_change();
        let ViewSource::Guest(guest) = &mut self.source else {
            return None;
        };
        if !is_running || !matches!(guest.instance, InstanceState::Ready { .. }) {
            return None;
        }
        let route_flag = if route_count.is_some() {
            FRAME_INPUT_ROUTE_CHANGED
        } else {
            0
        };
        let context = FrameContext {
            viewport_width: self.sent_viewport[0],
            viewport_height: self.sent_viewport[1],
            scale_permille: self.sent_scale,
            pointer_x: NO_POINTER,
            pointer_y: NO_POINTER,
            focused_id: self.input.sent_focused_id,
            timestamp_us,
            input_flags: FRAME_INPUT_HIDDEN | route_flag,
            wall_clock_ms,
            env_flags: self.input.env_flags,
            ..FrameContext::default()
        };
        let mut job = guest.lend_job(context, false, true);
        job.route_count = route_count;
        job.has_push_activation = self.input.has_push_activation;
        let budget = job.instance.calculate_input_budget();
        let arena_end = job.instance.calculate_arena_end();
        job.input = mem::take(&mut self.input_bytes);
        job.sqes = mem::take(&mut self.sqes);
        write_input_region(
            None,
            &self.sent_watches,
            &guest.route,
            guest.net.as_mut(),
            &mut job.completion_writes,
            &mut self.input.queue,
            budget,
            arena_end,
            &mut job.context,
            &mut job.input,
        );
        self.guest_sees_hidden = true;
        Some(job)
    }

    pub fn build_page(&mut self, settings: &SettingsState) {
        match self.source {
            ViewSource::Page(_) => {
                self.solver.set_theme(settings.theme());
                self.write_host_frame(|source, ui| {
                    if let ViewSource::Page(page) = source {
                        page.build(ui, settings);
                    }
                });
            }
            ViewSource::Catalog(_) => {
                self.solver.set_theme(settings.theme());
                self.write_catalog_frame();
            }
            ViewSource::Address { .. } => {
                let unix_secs = read_unix_secs().unwrap_or_default();
                self.write_address_frame(self.input.hover_ids[0], unix_secs, settings);
            }
            ViewSource::Guest(_) => {}
        }
    }

    /// A page built again leaves the frame to solve once more.
    // @PERF Stays out of `solve`, since a bool read there made the shell rows 6.5 % and 4.2 % slower at 125 %
    #[cold]
    #[inline(never)]
    pub fn update_catalog_rows(&mut self) -> bool {
        let ViewSource::Catalog(catalog) = &mut self.source else {
            return false;
        };
        let Some(entry) = self.solver.find_list_entry() else {
            return false;
        };
        if !catalog.update_rows(&entry) {
            return false;
        }
        self.write_catalog_frame();
        true
    }

    pub fn set_catalog_filter(&mut self, text: &str) {
        let ViewSource::Catalog(catalog) = &mut self.source else {
            return;
        };
        catalog.set_filter(text);
        self.input.scrolls.clear_offsets(&[]);
        self.write_catalog_frame();
    }

    // @PERF Main-thread jobs normally swap in the solver's `CapturedFrame` so Pass 0 writes into a cache-warm buffer,
    // swapping it back on a guest fault or new hold. While a hold is already active, jobs that may hold write into
    // `spare_frame` like worker jobs so `solve_cache` and the solved on-screen nodes stay intact
    pub fn run_inline_job(&mut self, mut job: RenderJob) -> RenderJob {
        let lends_frame = !(job.may_hold && self.find_hold_until_us().is_some());
        if lends_frame {
            self.solver.swap_frame(&mut job.frame);
        }
        // @PERF An inline job costs the CPU time of the main thread where the OS has a fine clock, because one preemption
        // inside a fast job would mark an animating View slow for SLOW_REDRAW_JOBS jobs and send its next jobs to a worker.
        // A worker job keeps the wall time, since the frame waits for the moment it arrives.
        let thread_started_at_us = read_thread_cpu_us();
        job.run();
        if let Some((started_at_us, ended_at_us)) = thread_started_at_us.zip(read_thread_cpu_us()) {
            job.cost_us = ended_at_us - started_at_us;
        }
        if lends_frame && (job.result.is_err() || job.is_held) {
            self.solver.swap_frame(&mut job.frame);
            self.solve_cache.forget();
        }
        job
    }

    pub fn keep_returned_job(&mut self, job: RenderJob) {
        if let ViewSource::Guest(Guest {
            instance: InstanceState::InFlight { returned, .. },
            ..
        }) = &mut self.source
        {
            *returned = Some(job);
        }
    }

    pub fn take_returned_job(&mut self) -> Option<RenderJob> {
        match &mut self.source {
            ViewSource::Guest(Guest {
                instance: InstanceState::InFlight { returned, .. },
                ..
            }) => returned.take(),
            _ => None,
        }
    }

    /// Adopts a finished visible `RenderJob` and returns any focus target ID for the Shell to apply (or `0`). Held frames
    /// leave the solver's on-screen frame and title untouched, deferring any scroll-into-view target and focus request to
    /// the next presented frame.
    pub fn adopt_render(
        &mut self,
        mut job: RenderJob,
        deadlines: Option<RenderDeadlines>,
        timings: &mut FrameTimings,
    ) -> u64 {
        let is_opening = self.is_opening();
        let is_held = job.is_held && job.pass0.is_ok();
        // A held job does not capture its frame, so the first frame on screen after the right click decides. That frame and
        // every later one keep the menu open only while they write it, so a right click that opens none stops matching
        if job.context.input_flags & FRAME_INPUT_RIGHT_CLICK != 0
            && !is_held
            && self.input.queue.right_click.right_clicked_id == 0
            && (job.result.is_err() || job.pass0.is_err() || !job.frame.has_context_menu_layer())
        {
            self.close_context_menu();
        }
        if !is_held {
            self.has_unsolved_frame = true;
            self.solve_cache.forget();
        }
        let arms_scroll = job.result.is_ok() && job.pass0.is_ok();
        timings.guest_us = job.guest_us;
        timings.pass0_us = job.pass0_us;
        timings.guest_instructions = job.guest_instructions();
        let is_route_stale = self.start_adopted_job(&mut job);
        // @INVARIANT A failed Pass 0 leaves an empty pane behind the banner and a guest fault keeps the last frame,
        // the same on the main thread and on a worker
        if is_held {
            self.keep_held_output(job.header, job.context.timestamp_us, is_route_stale);
        } else if job.result.is_ok() {
            if job.is_held {
                self.solver.clear();
            } else {
                self.solver.swap_frame(&mut job.frame);
            }
            // Switch focus ring and selection theme in the same frame as the translated colors.
            self.drawn_app_theme = job.app_theme;
            self.solver.set_theme(job.app_theme.unwrap_or_default());
            self.bind_path_pictures(Instant::now());
            self.frame_serial += 1;
            // @INVARIANT A frame that fails Pass 0 reaches the solver cleared, so the View keeps the title of the last valid one
            match &job.pass0 {
                Ok(()) => {
                    if let ViewSource::Guest(guest) = &mut self.source {
                        guest.dynamic_title.replace_range(.., self.solver.title());
                        // Bypassed frames that set `FRAME_OUTPUT_HOLD` still mark the hold expired so
                        // unconditional callers hold once
                        let asks = self.solver.output_flags() & FRAME_OUTPUT_HOLD != 0;
                        guest.hold = if asks { FrameHold::Expired } else { FrameHold::Armed };
                    }
                }
                Err(error) => self.state = ViewState::Failed(ViewError::Layout(error.clone())),
            }
            self.wake_at_us = self.solver.wake_at_us();
            self.redraw_at_us = self.solver.redraw_at_us();
            self.output_flags = self.solver.output_flags();
            self.has_due_wake = (1..=job.context.timestamp_us).contains(&self.wake_at_us);
        }
        let cost_us = job.cost_us;
        self.avg_job_us = if is_opening {
            cost_us
        } else {
            self.avg_job_us + (cost_us - self.avg_job_us) / AVERAGED_JOBS
        };
        let is_animating = self.is_animating();
        // @PERF An animating View is held to the rest of the next refresh, so a job that would push its frame past that
        // refresh runs on a worker beside the solve. Held to the rest of two refreshes, the job stays in front of the solve
        // and the View draws at half the rate of the screen
        let deadline_at_us = deadlines
            .filter(|_| !is_opening)
            .map(|deadlines| {
                if is_animating {
                    deadlines.refresh
                } else {
                    deadlines.frame
                }
            })
            .map(|deadline| deadline.as_secs_f64() * 1e6);
        // @PERF A job past the deadline keeps an animating View slow for SLOW_REDRAW_JOBS jobs under three quarters
        // of it and any other View for one, because a guest whose slow jobs come between cheap ones loses a frame of
        // the screen each time it crosses back
        self.slow_jobs = match deadline_at_us {
            None => 0,
            Some(deadline_at_us) if cost_us >= deadline_at_us => {
                if is_animating {
                    SLOW_REDRAW_JOBS
                } else {
                    1
                }
            }
            Some(deadline_at_us) if cost_us < deadline_at_us * BACK_UNDER_DEADLINE_RATIO => {
                self.slow_jobs.saturating_sub(1)
            }
            Some(_) => self.slow_jobs,
        };
        let inline_levels = job.images.take_inline_levels();
        if !self.is_hidden && !is_held {
            for decoded in inline_levels {
                (self.image_decodes).keep_levels(decoded.id, decoded.levels);
            }
        }
        (self.image_decodes).add_dead_generations(job.images.take_dead_generations());
        let has_push_activation = job.has_push_activation;
        let requested_focus_id = job.header.requested_focus_id;
        let focused_id = job.context.focused_id;
        let mut sqes = self.return_adopted_job(job);
        if is_held {
            if !sqes.is_empty()
                && let Some(target) = self.apply_job_sqes(&mut sqes, has_push_activation, is_route_stale, true)
            {
                self.held_scroll = Some(target);
            }
            if requested_focus_id != 0 && !is_route_stale {
                self.held_focus = Some(HeldFocus {
                    id: requested_focus_id,
                    focused_id,
                });
            }
        } else if arms_scroll {
            self.arm_pending_scroll();
            let scroll_request = if sqes.is_empty() {
                None
            } else {
                self.apply_job_sqes(&mut sqes, has_push_activation, is_route_stale, false)
            };
            // A scroll the guest asks for arms only when the navigations of the frame did not leave a scroll waiting or a
            // target armed
            if let Some(target) = scroll_request.or(self.held_scroll.take())
                && self.pending_scroll.is_none()
                && self.input.scrolls.target().is_none()
            {
                self.input.scrolls.arm_target(target, true);
            }
        } else {
            self.held_scroll = None;
        }
        self.has_left_route_reply = self.end_route_frame(is_route_stale);
        if !self.finish_adopted_job(sqes) || is_held {
            return 0;
        }
        // Discard a deferred focus request if focus changed on the on-screen frame during the hold
        let focused_id = self.focused_id();
        let held_focus = (self.held_focus.take())
            .filter(|held| held.focused_id == focused_id)
            .map_or(0, |held| held.id);
        let dropped_field = self.update_field_edit();
        self.update_keyboard_focus(dropped_field);
        match self.solver.requested_focus() {
            0 => held_focus,
            requested => requested,
        }
    }

    /// Takes back a hidden frame that ran at `now_us`, and returns whether the title of the View changed. It applies the
    /// title and the timer of the guest, and the pane keeps the frame it last solved and the cost of its frames on screen.
    pub fn adopt_hidden_render(&mut self, mut job: RenderJob, now_us: u64) -> bool {
        let applies_sqes = job.result.is_ok() && job.pass0.is_ok() && !job.sqes.is_empty();
        let is_route_stale = self.start_adopted_job(&mut job);
        #[expect(clippy::unreachable, reason = "only a guest View hands out a job")]
        let ViewSource::Guest(guest) = &mut self.source else {
            unreachable!("only a guest View hands out a job");
        };
        guest.hold = FrameHold::Armed;
        let mut has_new_title = false;
        if job.result.is_ok() {
            match &job.pass0 {
                Ok(()) => {
                    self.wake_at_us = job.header.wake_at_us;
                    self.has_due_wake = false;
                    mem::swap(&mut guest.dynamic_title, &mut job.hidden_title);
                    has_new_title = guest.dynamic_title != job.hidden_title;
                }
                Err(error) => self.state = ViewState::Failed(ViewError::Layout(error.clone())),
            }
        }
        self.last_hidden_run_at_us = now_us;
        let has_push_activation = job.has_push_activation;
        let mut sqes = self.return_adopted_job(job);
        // A scroll of a hidden frame names an element outside the frame of the solver, so it is dropped
        if applies_sqes {
            self.apply_job_sqes(&mut sqes, has_push_activation, is_route_stale, true);
        }
        self.end_route_frame(is_route_stale);
        self.finish_adopted_job(sqes);
        has_new_title
    }

    pub fn solve(
        &mut self,
        view_rect: ClipRect,
        pointer_x: i32,
        pointer_y: i32,
        fonts: &mut HostFonts,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        // @INVARIANT A solve that measured `.notdef` for a query to the system left for a later frame solves again from the
        // start, since a solve of the same frame and size runs Passes 2 and 3 again at most, and its kept solve goes too
        if mem::take(&mut self.has_deferred_font_query) {
            self.solver.clear_solve();
            self.solve_cache.forget();
        }
        let deferred_queries = fonts.deferred_query_count();
        // @INVARIANT A solve of a new frame drops the scroll of the containers the frame no longer holds, the frames of a
        // page of the Host included, which no Pass 0 writes
        let prunes_scrolls = self.has_unsolved_frame;
        // @INVARIANT A solve into an empty slice draws nothing, so the frame stays unsolved and a guest that asks for
        // redraw waits until the frame is drawn
        if !out_primitives.is_empty() {
            self.has_unsolved_frame = false;
        }
        let field = self.input.field_edit.as_ref();
        let focused_field = field.map(|field| field.edit.to_focused_field(field.id));
        let has_preedit = field.is_some_and(|field| !field.edit.preedit().is_empty());
        if has_preedit {
            self.solve_cache.forget();
        }
        let scrolls = &self.input.scrolls;
        let hit = self.solver.find_pointer_hit(pointer_x, pointer_y, scrolls);
        let hot_index = hit.hot_index;
        let hot_id = hot_index.map_or(0, |index| self.solver.elements()[index].id);
        let key = SolveKey {
            view_rect,
            scroll_epoch: self.input.scrolls.epoch(),
            active_bar: scrolls.dragged_bar.or(hit.bar),
            chrome_scale_permille: self.input.scrolls.chrome_scale_permille,
            selection: self.input.selection,
            focused_field,
            hot_index: hot_index.map(|index| index as u32),
            is_pressed: self.is_pressed(hot_id),
            focus_ring_id: self.input.focus_ring_id,
            // The shell draws the tooltip of a cut text, so it changes no primitive of the View
            shown_tooltip: (self.input.tooltips.shown()).filter(|trigger| !trigger.is_cut_text),
            atlas_epoch: fonts.glyphs.epoch(),
            scale_permille: self.scale_permille(),
        };
        let pointer = [pointer_x, pointer_y];
        let idle_frames = self.solve_cache.count_idle_frames(key, out_primitives.len());
        let mut active_bar = key.active_bar;
        let is_copied = idle_frames >= COPY_IDLE_FRAMES;
        let mut outcome = None;
        let solved = if is_copied {
            let cache = &mut self.solve_cache;
            out_primitives[..cache.primitives.len()].copy_from_slice(&cache.primitives);
            cache.idle_frames = COPY_IDLE_FRAMES;
            cache.result
        } else {
            let TargetSolve { solved, target } = if idle_frames == KEPT_SOLVE_IDLE_FRAMES {
                let mut kept = mem::take(&mut self.solve_cache.primitives);
                // @INVARIANT The slice has one slot past the kept primitives where the slot of the frame has room for it. Past
                // a full slice the solver counts every glyph as dropped, a glyph clipped out at the edge of the View too,
                // and a solve with a dropped primitive is never kept
                let kept_primitives = self.solve_cache.result.emitted_primitives;
                let room = (kept_primitives + 1).min(out_primitives.len());
                kept.resize(room, GpuPrimitive::default());
                let ran = self.run_solver(key, pointer, fonts, &mut kept);
                kept.truncate(ran.solved.emitted_primitives);
                out_primitives[..kept.len()].copy_from_slice(&kept);
                self.solve_cache.primitives = kept;
                ran
            } else {
                self.run_solver(key, pointer, fonts, out_primitives)
            };
            // @INVARIANT A solve into an empty slice emits and counts no primitive, so its result is never kept
            let is_kept = !out_primitives.is_empty() && !has_preedit;
            outcome = target;
            self.solve_cache.record(key, solved, is_kept, idle_frames);
            let is_pressed = self.is_pressed(solved.hot_id);
            active_bar = self.solver.find_marked_bar();
            // @INVARIANT A solve that placed again found its hot element and its bar after the hit test of the key, so
            // the kept key takes the hot index, the bar and the pressed bit this solve painted with
            if let Some(kept) = &mut self.solve_cache.key {
                kept.hot_index = solved.hot_index;
                kept.active_bar = active_bar;
                kept.is_pressed = is_pressed;
            }
            solved
        };
        self.has_deferred_font_query = fonts.deferred_query_count() != deferred_queries;
        self.solved_hot_index = solved.hot_index;
        self.input.scrolls.active_bar = active_bar;
        let solver = &self.solver;
        (self.input.scrolls).keep_solved(
            solver.scroll_containers(),
            solver.scroll_anchors(),
            solver.virtual_lists(),
            |record| solver.calculate_max_scroll(record),
            prunes_scrolls,
        );
        if let Some(outcome) = outcome {
            self.input.scrolls.keep_target_outcome(&outcome);
        }
        // A control or a field that this solve hid loses the focus, as an element does that turns `display: none` in a
        // browser, so a key or Enter does not reach what the page does not show. The key of the next solve carries the focus
        // ring and the field, so the dropped focus solves again
        // @PERF A copied frame reads the solve before it, so an idle View does not scan the hidden elements
        let focused_id = self.focused_id();
        if !is_copied && focused_id != 0 && self.solver.is_hidden_id(focused_id) {
            self.update_keyboard_focus(false);
        }
        if let Some(field) = &mut self.input.field_edit
            && field.id == focused_id
        {
            field.edit.set_scroll(self.solver.field_scroll());
            // @PERF The kept key takes the scroll this solve settled on, so the next idle frame reuses the solve
            if let Some(kept) = &mut self.solve_cache.key {
                kept.focused_field = Some(field.edit.to_focused_field(field.id));
            }
        }
        solved
    }

    /// Solves the frame of the View into `out_primitives` with no pointer, which rasterizes its glyphs and fills the
    /// caches of the solver. The kept solve and the state of the frame stay as they were, so the next `solve` runs as if
    /// this one never ran.
    pub fn solve_unseen(&mut self, view_rect: ClipRect, fonts: &mut HostFonts, out_primitives: &mut [GpuPrimitive]) {
        let field = self.input.field_edit.as_ref();
        let focused_field = field.map(|field| field.edit.to_focused_field(field.id));
        let deferred_queries = fonts.deferred_query_count();
        let solved = self.solver.solve_with_target(
            view_rect,
            &self.input.scrolls,
            NO_POINTER.into(),
            NO_POINTER.into(),
            self.input.pressed_id,
            self.input.selection,
            focused_field,
            fonts,
            out_primitives,
        );
        if solved.target.is_some() {
            self.solver.clear_solve();
        }
        self.has_deferred_font_query |= fonts.deferred_query_count() != deferred_queries;
    }

    /// Places the raw pictures of the last solve and stages their pixels, and points each encoded picture at the GPU image
    /// that serves it. The strips of decoded images wait for `stage_decoded_images`.
    pub fn place_images(
        &mut self,
        images: &mut ImageTable,
        staging: &mut [u8],
        out_primitives: &mut [GpuPrimitive],
    ) -> usize {
        let dropped = self
            .solver
            .place_images(out_primitives, |offset, [width, height], pixels| {
                let key = ImageKey {
                    view_serial: self.serial,
                    width,
                    height,
                    source: ImageSource::Raw { offset },
                };
                images.place(staging, key, self.frame_serial, pixels)
            });
        (self.image_decodes).place(&self.solver, self.serial, images, out_primitives);
        dropped
    }

    pub fn stage_decoded_images(
        &mut self,
        images: &mut ImageTable,
        staging: &mut [u8],
        out_primitives: &mut [GpuPrimitive],
    ) {
        (self.image_decodes).stage(&self.solver, images, staging, out_primitives);
    }

    /// Keeps the image of the margin picture `turn` of the last solve, nearest first, after every View placed the pictures
    /// it draws, and returns whether the View has that picture. A hidden View does not have a margin.
    pub fn place_margin_image(&mut self, images: &mut ImageTable, turn: usize) -> bool {
        if self.is_hidden {
            return false;
        }
        let Some(margin_picture) = self.solver.margin_pictures().get(turn) else {
            return false;
        };
        (self.image_decodes).place_margin_picture(&self.solver, margin_picture, self.serial, images);
        true
    }

    pub fn stage_margin_images(&mut self, images: &mut ImageTable, staging: &mut [u8]) {
        (self.image_decodes).stage_margin(&self.solver, images, staging);
    }

    /// Whether the last placement found an encoded picture or levels held for one, which the margin, the staging and the
    /// decode requests of a frame work on. A frame where no View has either skips those steps.
    pub(crate) fn has_image_work(&self) -> bool {
        !self.solver.encoded_pictures().is_empty() || self.image_decodes.holds_levels()
    }

    pub(crate) fn decode_requests(&self) -> &[DecodeRequest] {
        self.image_decodes.requests()
    }

    pub(crate) fn margin_decode_requests(&self) -> &[DecodeRequest] {
        self.image_decodes.margin_requests()
    }

    /// Whether the last placement asked for a decode of a drawn picture or of one in the decode margin.
    pub(crate) fn has_decode_requests(&self) -> bool {
        !self.decode_requests().is_empty() || !self.margin_decode_requests().is_empty()
    }

    /// The bytes a decode of `request` owns, while the instance of the guest is with the View. A picture by path finds
    /// them while a job is out too.
    pub(crate) fn find_decode_source(&self, request: &DecodeRequest) -> Option<EncodedSource> {
        if let ViewSource::Guest(guest) = &self.source
            && let Some(source) = guest.paths.find_source(request.id)
        {
            return Some(source);
        }
        let Some(InstanceState::Ready { instance, images, .. }) = self.instance_state() else {
            return None;
        };
        images.find_source(&instance.view(), request.id)
    }

    /// Takes the decode of the picture of `id`, and returns whether the frame of the View shows that picture. A broken
    /// body drops the solve, so the picture lays out at 0 by 0 in the next frame.
    pub(crate) fn accept_decode(&mut self, id: EncodedId, decoded: Result<DecodedLevels, BrokenImage>) -> bool {
        let is_shown = (self.solver.encoded_pictures().iter()).any(|picture| picture.id == id);
        if !is_shown {
            return false;
        }
        match decoded {
            Ok(_) if self.is_hidden => {}
            Ok(levels) => self.image_decodes.keep_levels(id, levels),
            Err(broken) => {
                self.solver.break_encoded_picture(id);
                self.solve_cache.forget();
                let Self {
                    source,
                    image_decodes,
                    console,
                    ..
                } = self;
                match source {
                    ViewSource::Guest(Guest {
                        paths, requests, net, ..
                    }) if is_path_id(id) => paths.break_entry(id, &broken, requests, net.as_ref()),
                    ViewSource::Guest(Guest {
                        instance: InstanceState::Ready { images, .. },
                        ..
                    }) => {
                        images.break_entry(id, &broken);
                        for line in images.take_broken_lines() {
                            console.push_host(&line);
                        }
                    }
                    _ => image_decodes.keep_broken(id, broken),
                }
                if is_path_id(id) {
                    self.bind_path_pictures(Instant::now());
                }
            }
        }
        true
    }

    /// Decodes on this thread the pictures the last placement asked for, and returns whether a body failed, which leaves
    /// the frame to solve again. `--screenshot` and the tests call it between the solve and the placement.
    pub fn decode_requested_pictures(&mut self) -> bool {
        let mut has_failed = false;
        for request in self.image_decodes.take_requests() {
            let Some(source) = self.find_decode_source(&request) else {
                continue;
            };
            let decoded = decode_levels(&source.bytes, source.header, request.level);
            has_failed |= decoded.is_err();
            self.accept_decode(request.id, decoded);
        }
        has_failed
    }

    pub fn serial(&self) -> u64 {
        self.serial
    }

    /// Moves `bar` by `delta_px` toward its start inside its range, and returns whether it moved.
    pub fn scroll_by(&mut self, bar: Scrollbar, delta_px: i32) -> bool {
        self.input.scrolls.scroll_by(bar, delta_px)
    }

    /// How far `bar` scrolls, as its last solve measured it.
    pub fn calculate_max_scroll(&self, bar: Scrollbar) -> i32 {
        self.input.scrolls.find_max(bar)
    }

    /// The thumb of `bar` from the start of its track, at the scale of the chrome of its last solve.
    pub fn calculate_scroll_thumb(&self, bar: Scrollbar) -> Option<ScrollThumb> {
        let offset = self.input.scrolls.find_offset(bar.id)[bar.axis];
        self.calculate_scroll_thumb_at(bar, offset)
    }

    /// The band of `bar` in device pixels of the window.
    pub fn calculate_scroll_band(&self, bar: Scrollbar) -> Option<ClipRect> {
        let index = self.find_solved_scroll_index(bar.id)?;
        let chrome_scale = self.input.scrolls.chrome_scale_permille;
        Some(self.solver.calculate_scroll_band(index, bar.axis, chrome_scale))
    }

    pub fn drag_scroll_thumb(&mut self, bar: Scrollbar, start_offset: i32, shift_px: i32) -> bool {
        let (Some(thumb), Some(band)) = (self.calculate_scroll_thumb(bar), self.calculate_scroll_band(bar)) else {
            return false;
        };
        let [start, end] = band.span(bar.axis);
        let track = i64::from(end - start - thumb.length);
        let range = i64::from(self.calculate_max_scroll(bar));
        let target = i64::from(start_offset) + i64::from(shift_px) * range / track.max(1);
        let has_moved = (self.input.scrolls).scroll_to(bar, target.clamp(0, range) as i32);
        if bar.axis == VERTICAL {
            (self.input.scrolls).set_seeks_end(bar.id, range > 0 && target >= range);
        }
        has_moved
    }

    pub fn glide_by(&mut self, bar: Scrollbar, delta_px: i32) -> bool {
        self.input.scrolls.glide_by(bar, delta_px)
    }

    /// Moves `bar` to `target`. A glide covers two heights of its box at most and the rest is jumped over at once.
    pub fn scroll_page_to(&mut self, bar: Scrollbar, target: i32, glides: bool) -> bool {
        let max = self.calculate_max_scroll(bar);
        let target = target.clamp(0, max);
        let offset = self.input.scrolls.find_offset(bar.id)[bar.axis];
        let start = calculate_glide_start(offset, target, self.calculate_box_length(bar), glides);
        let has_jumped = self.input.scrolls.scroll_to(bar, start);
        let has_glide = self.glide_by(bar, start - target);
        if bar.axis == VERTICAL {
            (self.input.scrolls).set_seeks_end(bar.id, max > 0 && target >= max);
        }
        has_jumped || has_glide
    }

    /// Moves `bar` one page step toward `pointer`, the place of the pointer on the axis of the bar, along its track, and
    /// returns false once the thumb at the destination of the glide covers the pointer.
    pub fn step_track_page(&mut self, bar: Scrollbar, pointer: i32, glides: bool) -> bool {
        let destination = self.input.scrolls.calculate_glide_destination(bar);
        let (Some(thumb), Some(band)) = (
            self.calculate_scroll_thumb_at(bar, destination),
            self.calculate_scroll_band(bar),
        ) else {
            return false;
        };
        let pointer = pointer - band.span(bar.axis)[0];
        let page_px = self.calculate_page_step_px(bar);
        let delta_px = if pointer < thumb.offset {
            page_px
        } else if pointer >= thumb.offset + thumb.length {
            -page_px
        } else {
            return false;
        };
        if glides {
            self.glide_by(bar, delta_px)
        } else {
            self.scroll_by(bar, delta_px)
        }
    }

    pub fn advance_glides(&mut self, elapsed: Duration) {
        self.input.scrolls.advance_glides(elapsed);
        let max_scroll = self.solver.field_max_scroll();
        if let Some(field) = &mut self.input.field_edit {
            field.edit.advance_glide(elapsed, max_scroll);
        }
    }

    pub fn finish_glides(&mut self) {
        self.input.scrolls.finish_glides();
        let max_scroll = self.solver.field_max_scroll();
        if let Some(field) = &mut self.input.field_edit {
            let pending_px = field.edit.finish_glide();
            field.edit.scroll_by(pending_px, max_scroll);
        }
    }

    pub fn has_glide(&self) -> bool {
        let field = self.input.field_edit.as_ref();
        self.input.scrolls.has_glide() || field.is_some_and(|field| field.edit.has_glide())
    }

    /// The step of a page key, a press on the track of `bar` or a page notch of the wheel over the wheel target `bar.id`,
    /// the text area with focus included, seven eighths of the length of its box on the axis of `bar`.
    pub fn calculate_page_step_px(&self, bar: Scrollbar) -> i32 {
        self.calculate_box_length(bar) * PAGE_STEP_EIGHTHS / 8
    }

    pub fn reload(&mut self, net: &NetClient, pins: &mut PinStore) -> bool {
        self.address_draft = None;
        let (address, typed_host) = match &self.source {
            ViewSource::Page(_) => return false,
            ViewSource::Catalog(catalog) => (catalog.to_address(), None),
            ViewSource::Address {
                address, typed_host, ..
            } => (address.clone(), typed_host.clone()),
            ViewSource::Guest(guest) => (guest.address.clone(), None),
        };
        let loaded = match address {
            GuestAddress::Remote(remote) => {
                let request = LoadRequest {
                    remote,
                    write: HistoryWrite::Step(0),
                    keeps_same_app: false,
                    typed_host,
                };
                return self.start_load(request, net, pins);
            }
            GuestAddress::File { path, route } => Self::load_file(&path, &route, net),
            GuestAddress::Document { folder, route } => Self::load_document(&folder, &route, net),
            GuestAddress::Bundle { route } => Self::load_bundle(&route, net),
            GuestAddress::Folder { folder, route } => Self::load_folder(&folder, &route, net, &mut self.console),
        };
        self.apply_reload(loaded)
    }

    /// Starts the load of `remote`, and returns whether the View was replaced. A View with a guest or a page keeps it on
    /// screen and running until the server answers, and one without content shows the load at once. A pin that refuses
    /// the address at once replaces the View with its failure page and writes the refused entry, so `Leave` returns to
    /// the page before it.
    pub fn start_load(&mut self, request: LoadRequest, net: &NetClient, pins: &mut PinStore) -> bool {
        self.address_draft = None;
        self.cancel_load_tickets(net);
        self.pending_load = None;
        self.load_banner = None;
        self.index_retry = IndexRetry::Allowed;
        self.input.has_push_activation = false;
        if matches!(self.source, ViewSource::Address { .. }) {
            let opened = Self::open_typed_remote(request.remote, request.typed_host, net, pins);
            self.replace(opened, request.write);
            return true;
        }
        match send_load(&request.remote, net, pins) {
            Ok(link) => {
                self.pending_load = Some(PendingLoad::new(link, request));
                false
            }
            Err(error) => {
                let failed = Self::from_failed_load(GuestAddress::Remote(request.remote), error);
                self.replace(failed, request.write);
                true
            }
        }
    }

    pub fn cancel_pending_load(&mut self, net: &NetClient) {
        if let Some(pending) = self.pending_load.take()
            && pending.staged.is_none()
        {
            net.cancel(pending.link.ticket);
        }
    }

    pub fn cancel_loads(&self, net: &NetClient) {
        self.cancel_load_tickets(net);
        if let ViewSource::Guest(guest) = &self.source
            && let FaultSymbol::LookingUp { ticket } = guest.fault_symbol
        {
            net.cancel(ticket);
        }
    }

    /// Takes the answer of a load, and returns whether the View was replaced, so the Shell sends it an opening frame. Over
    /// a guest or a page, a plain failure keeps the View with a banner, an answer with the app and the image on screen
    /// changes the route of its instance, and a success or a failure of a pin, a rollback or the store replaces it. A
    /// catalog is a success.
    pub fn complete_load(&mut self, outcome: Result<Fetched, LoadError>, pins: &mut PinStore, stages: bool) -> bool {
        if let Some(pending) = self.pending_load.take() {
            return self.finish_pending_load(pending, outcome, pins, stages);
        }
        let ViewSource::Address {
            address: GuestAddress::Remote(remote),
            link,
            ..
        } = &self.source
        else {
            return false;
        };
        let remote = remote.clone();
        let link = link.clone();
        let previous_pubkey = match self.state {
            ViewState::Loading { previous_pubkey, .. } => previous_pubkey,
            _ => None,
        };
        let is_app = matches!(outcome, Ok(Fetched::App(_)));
        let route_payload = take_route_payload(&outcome, link.as_ref());
        let stages = stages && !self.is_hidden && is_app;
        let request = LoadRequest {
            remote: remote.clone(),
            write: HistoryWrite::Replace,
            keeps_same_app: false,
            typed_host: None,
        };
        let index_retry = self.index_retry;
        let created = outcome.and_then(|fetched| {
            let link = link.as_ref();
            Self::create_fetched(remote, fetched, pins, previous_pubkey, link, route_payload, index_retry)
        });
        match (created, link) {
            (Ok(view), Some(link)) if stages => {
                self.stage(link, request, view);
                return false;
            }
            (Ok(view), _) => self.replace(view, HistoryWrite::Replace),
            (Err(error), _) => self.fail_load(error),
        }
        true
    }

    /// Whether app2 behind this View waits for a frame, its opening frame or one that takes its completions.
    pub fn needs_staged_frame(&self) -> bool {
        self.staged().is_some_and(|staged| {
            !staged.is_in_flight() && (staged.needs_opening_frame() || staged.has_unsent_completions())
        })
    }

    /// Hands out a frame of app2 at the scale of this View, which sets the time of its commit at its first frame.
    pub fn dispatch_staged_render(
        &mut self,
        context: FrameContext,
        environment: &HostEnvironment,
        settings: &SettingsState,
    ) -> Option<RenderJob> {
        let pending = self.pending_load.as_mut()?;
        let staged = pending.staged.as_mut()?;
        let rtt_us = staged.guest().map_or(0, |guest| guest.rtt_us);
        (pending.commit_at_us).get_or_insert_with(|| context.timestamp_us.saturating_add(calculate_hold_us(rtt_us)));
        let is_opening = staged.needs_opening_frame();
        staged.set_scale(context.scale_permille);
        if is_opening {
            staged.start_guest_input(environment, settings);
        }
        let timings = &mut FrameTimings::default();
        staged.dispatch_render(context, is_opening, settings, timings)
    }

    pub fn staged(&self) -> Option<&Self> {
        self.pending_load.as_ref()?.staged.as_deref()
    }

    #[cfg(test)]
    pub(crate) fn staged_viewport(&self) -> Option<[u16; 2]> {
        self.staged().map(|staged| staged.sent_viewport)
    }

    pub fn holds_staged_job(&self, ticket: u64) -> bool {
        self.staged().is_some_and(|staged| staged.holds_job(ticket))
    }

    /// Takes back a frame of app2, and returns whether app2 commits, at a frame that does not ask to hold, a frame told of
    /// its route that left the reply of that route, a fault or a stopped guest, and at an opening frame that came back
    /// after the time of the commit.
    pub fn adopt_staged_render(&mut self, job: RenderJob, deadlines: Option<RenderDeadlines>, now_us: u64) -> bool {
        let Some(PendingLoad {
            staged: Some(staged),
            staged_focus,
            ..
        }) = &mut self.pending_load
        else {
            return false;
        };
        let focus = staged.adopt_render(job, deadlines, &mut FrameTimings::default());
        if focus != 0 {
            *staged_focus = focus;
        }
        let is_past_deadline = (self.find_commit_at_us()).is_some_and(|at_us| at_us <= now_us);
        let Some(pending) = &mut self.pending_load else {
            return false;
        };
        let Some(staged) = pending.staged.as_deref() else {
            return false;
        };
        let commits = !staged.is_running()
            || staged.output_flags & FRAME_OUTPUT_HOLD == 0
            || staged.has_left_route_reply
            || is_past_deadline;
        pending.is_commit_due = commits;
        commits
    }

    pub fn is_staged_commit_due(&self) -> bool {
        (self.pending_load.as_ref()).is_some_and(|pending| pending.is_commit_due)
    }

    pub fn find_commit_at_us(&self) -> Option<u64> {
        let pending = self.pending_load.as_ref()?;
        let staged = pending.staged.as_ref()?;
        let has_frame = !staged.needs_opening_frame() && !staged.is_opening();
        pending.commit_at_us.filter(|_| has_frame)
    }

    /// Puts app2 in the place of this View with the history write of its load and its Console lines after those of this
    /// View. Returns the focus request of its frames, 0 after a fault, and `None` without app2.
    pub fn commit_staged(&mut self) -> Option<u64> {
        let Some(PendingLoad {
            request,
            staged: Some(mut staged),
            staged_focus,
            ..
        }) = (self.pending_load).take_if(|pending| pending.staged.is_some())
        else {
            return None;
        };
        staged.is_staged = false;
        let console = mem::take(&mut staged.console);
        let focus = if staged.is_running() { staged_focus } else { 0 };
        self.replace(*staged, request.write);
        self.arm_pending_scroll();
        self.console.merge(console);
        Some(focus)
    }

    /// Moves the guest on screen to `address` without a load, a route of its app or of its local file, and writes the
    /// entry. The guest reads `FRAME_INPUT_ROUTE_CHANGED` in its next frame, and an address equal to the one on screen
    /// sets it too, so the app can go back to its first state. A replace without a fragment, a link to the address on screen,
    /// scrolls to the top. Clears any pending guest push activation.
    pub fn change_route(&mut self, address: GuestAddress, write: HistoryWrite) {
        self.close_context_menu();
        self.move_route(address, write, RouteOrigin::Host);
    }

    /// Keeps the reset of a new path that waits for its frame. A failure or loading page keeps its offsets for the View its
    /// load answers with.
    pub fn clear_scroll_target(&mut self) {
        if matches!(self.source, ViewSource::Address { .. }) {
            return;
        }
        self.input.scrolls.clear_target();
        self.held_scroll = None;
        if let Some(pending) = &mut self.pending_scroll {
            pending.target = None;
            if !pending.resets {
                self.pending_scroll = None;
            }
        }
    }

    /// Puts `view` in the place of this View with the zoom, the history and the Console of this View, and writes the
    /// entry of `view` by `write`. The serial is the one of `view`, so the jobs and the images of this View retire.
    pub fn replace(&mut self, view: Self, write: HistoryWrite) {
        let view = match &self.app_lock {
            Some(lock) if !lock.holds_source(&view.source) => {
                Self::from_failed_load(lock.address.clone(), LoadError::OtherApp)
            }
            _ => view,
        };
        let scale_permille = self.scale_permille();
        let left = self.collect_saved_scroll();
        let old = mem::replace(self, view);
        self.zoom_pct = old.zoom_pct;
        self.app_lock = old.app_lock;
        if let Some(lock) = &mut self.app_lock {
            self.bar_reveal = BarReveal::None;
            if let ViewSource::Guest(guest) = &self.source {
                lock.learn(guest);
            }
        }
        self.history = old.history;
        let incoming = mem::replace(&mut self.console, old.console);
        self.console.set_label(&self.source.format_console_label());
        self.console.merge(incoming);
        let entry = self.to_entry();
        // A failure or loading View hands its offsets to the View its load answers with, so a Leave from a failure page
        // brings the app back where it was
        let carried = match (write, &old.source, old.pending_scroll) {
            (
                HistoryWrite::Replace,
                ViewSource::Address { .. },
                Some(PendingScroll {
                    target: Some(ScrollTarget::Offsets(saved)),
                    ..
                }),
            ) => Some(saved),
            _ => None,
        };
        if let Some(saved) = self.history.write(write, entry, left).or(carried) {
            self.pending_scroll = Some(PendingScroll {
                resets: false,
                allows_glide: false,
                target: Some(ScrollTarget::Offsets(saved)),
            });
        }
        self.set_scale(scale_permille);
    }

    pub fn has_unsent_route_change(&self) -> bool {
        self.accepts_guest_input() && self.find_untold_route_change().is_some()
    }

    pub fn request_symbol_table(&mut self, net: &NetClient, pins: &mut PinStore) {
        if let ViewSource::Guest(guest) = &mut self.source
            && guest.fault_symbol == FaultSymbol::Unresolved
            && guest.sym_hash.is_some()
            && let GuestAddress::Remote(remote) = &guest.address
        {
            guest.fault_symbol = start_symbol_fetch(remote, guest.slug(), net, pins);
        }
    }

    pub fn request_fault_symbol(&mut self, net: &NetClient, pins: &mut PinStore) {
        let Some(lookup) = self.find_fault_lookup() else {
            return;
        };
        let ViewSource::Guest(guest) = &mut self.source else {
            return;
        };
        let symbols = match (&guest.fault_symbol, &guest.address) {
            (FaultSymbol::Fetched(table), _) => find_fault_symbols(table, &lookup),
            (FaultSymbol::Unresolved, GuestAddress::File { path, .. }) => read_fault_symbols(path, &lookup),
            (FaultSymbol::Unresolved, GuestAddress::Folder { folder, .. }) => {
                read_fault_symbols(&build_app_image_path(folder, &guest.slug), &lookup)
            }
            (FaultSymbol::Unresolved, GuestAddress::Remote(remote)) if lookup.sym_hash.is_some() => {
                match start_symbol_fetch(remote, guest.slug(), net, pins) {
                    FaultSymbol::Missing => Vec::new(),
                    fetching => {
                        guest.fault_symbol = fetching;
                        return;
                    }
                }
            }
            (FaultSymbol::Unresolved | FaultSymbol::Missing, _) => Vec::new(),
            (FaultSymbol::LookingUp { .. } | FaultSymbol::Resolved(_), _) => return,
        };
        self.apply_fault_symbols(&lookup.pcs, symbols);
    }

    /// Queues the completed call for `ticket` on this View's guest and returns `true` if the ticket belonged to it. The
    /// fetch of a picture by path binds the frame of the solver again, so the next frame solves without a render.
    pub fn complete_call(&mut self, ticket: u64, result: CallResult) -> bool {
        if let Some(staged) = self.staged_mut()
            && staged.holds_load_ticket(ticket)
        {
            let is_answered = staged.complete_call(ticket, result);
            // An app2 whose asset index failed commits at once, so its banner takes the place of the page before it
            let has_failed = staged.is_stopped();
            if has_failed && let Some(pending) = &mut self.pending_load {
                pending.is_commit_due = true;
            }
            return is_answered;
        }
        let ViewSource::Guest(guest) = &mut self.source else {
            return false;
        };
        if result.rtt_us > 0 {
            guest.rtt_us = result.rtt_us;
        }
        if guest.paths.holds_ticket(ticket) {
            if guest.paths.finish(ticket, result, &mut guest.requests, Instant::now()) {
                self.bind_path_pictures(Instant::now());
            }
            return true;
        }
        let Some(net) = &mut guest.net else {
            return false;
        };
        if net.holds_asset_index_ticket(ticket) {
            let now = Instant::now();
            match net.accept_asset_index(result, &mut guest.requests, &mut self.console, now) {
                IndexArrival::Verified => {
                    if let Some(index) = net.asset_index() {
                        guest.paths.apply_asset_index(index);
                    }
                    self.bind_path_pictures(now);
                }
                IndexArrival::Retry => {}
                IndexArrival::Failed(failure)
                    if failure.is_of_another_build()
                        && self.index_retry == IndexRetry::Allowed
                        && self.pending_load.is_none() =>
                {
                    self.index_retry = IndexRetry::Due;
                }
                IndexArrival::Failed(failure) => self.fail_load(LoadError::AssetIndex(failure)),
            }
            return true;
        }
        net.complete(ticket, result, &mut guest.requests, &mut self.console)
    }

    /// Reloads the address once when the server returned an asset index from another build, which can happen if the
    /// server reloaded between sending the image and answering the index query. A staged app waiting behind a page
    /// leaves that page on screen. Returns whether the View was replaced, matching `start_load`.
    pub fn retry_stale_index(&mut self, net: &NetClient, pins: &mut PinStore) -> bool {
        let staged_request = (self.pending_load.as_ref())
            .filter(|pending| (pending.staged.as_ref()).is_some_and(|staged| staged.index_retry == IndexRetry::Due))
            .map(|pending| pending.request.clone());
        let is_replaced = if let Some(request) = staged_request {
            self.start_load(request, net, pins)
        } else if self.index_retry == IndexRetry::Due
            && let Some(remote) = self.guest().and_then(Guest::remote).cloned()
        {
            // Leave the screen so the app does not sit holding every answer back, and so any route change inside it is
            // not lost when the retry loads.
            // `Step(0)` keeps the scroll of the entry, which would take the place of a section that waits for its text
            let write = match remote.fragment() {
                None => HistoryWrite::Step(0),
                Some(_) => HistoryWrite::Replace,
            };
            let opened = Self::open_typed_remote(remote, None, net, pins);
            self.replace(opened, write);
            true
        } else {
            return false;
        };
        self.index_retry = IndexRetry::Spent;
        is_replaced
    }

    /// Fails on the first asset index from another build, for callers that do not call `retry_stale_index`.
    pub fn skip_index_retry(&mut self) {
        self.index_retry = IndexRetry::Spent;
    }

    /// Applies an early prefix for a path picture and rebinds the solver if its size changed, returning whether the
    /// frame changed.
    pub fn complete_picture_prefix(&mut self, ticket: u64, prefix: &[u8]) -> bool {
        let ViewSource::Guest(Guest {
            net: Some(net),
            paths,
            requests,
            ..
        }) = &mut self.source
        else {
            return false;
        };
        paths.take_prefix(ticket, prefix, net, requests) && self.bind_path_pictures(Instant::now())
    }

    /// Refreshes any changed pictures for `instance` and schedules `FRAME_INPUT_FILES_CHANGED` for its next visible frame.
    /// Returns whether this View owns `instance` and now needs a frame.
    pub(crate) fn refresh_files(&mut self, instance: u64, changed: &[String]) -> bool {
        let ViewSource::Guest(Guest {
            net: Some(net), paths, ..
        }) = &mut self.source
        else {
            return false;
        };
        if net.instance() != instance {
            return false;
        }
        for path in changed {
            paths.refresh(path, &self.solver, net);
        }
        self.has_changed_files = true;
        self.has_unsent_file_change()
    }

    pub(crate) fn accept_path_header(&mut self, id: EncodedId, copy: CopyHeader) -> bool {
        let ViewSource::Guest(Guest {
            paths, requests, net, ..
        }) = &mut self.source
        else {
            return false;
        };
        let needs_frame = paths.accept_header(id, copy, requests, net.as_ref());
        if needs_frame {
            self.bind_path_pictures(Instant::now());
        }
        needs_frame
    }

    pub(crate) fn take_path_headers(&mut self, max: usize) -> Vec<HeaderJob> {
        match &mut self.source {
            ViewSource::Guest(guest) => guest.paths.take_header_jobs(max),
            _ => Vec::new(),
        }
    }

    /// Starts due fetches for wanted path pictures and cancels fetches scrolled past the stop margin, when `may_start`
    /// and the View shows. `limit_path_copies` gives `may_start`.
    pub fn start_picture_fetches(&mut self, now: Instant, may_start: bool) {
        let ViewSource::Guest(Guest {
            net: Some(net), paths, ..
        }) = &mut self.source
        else {
            return;
        };
        if !may_start || self.is_hidden || !paths.has_fetch_work() {
            return;
        }
        paths.start_fetches(&self.solver, self.image_decodes.requested_ids(), net, now);
    }

    pub(crate) fn copied_path_bytes(&self) -> usize {
        self.guest().map_or(0, |guest| guest.paths.copied_bytes())
    }

    /// The bytes of the copies that stay whatever the limit of `limit_path_copies`. A hidden View hands no decode to the
    /// threads, so the decodes it asked for before it hid keep no copy.
    pub(crate) fn count_pinned_path_bytes(&self) -> usize {
        let is_hidden = self.is_hidden;
        let decode_ids = self.image_decodes.requested_ids().filter(|_| !is_hidden);
        self.guest()
            .map_or(0, |guest| guest.paths.count_pinned_bytes(decode_ids))
    }

    pub(crate) fn drop_path_copies(&mut self, wanted: usize, last: CopyTier) -> usize {
        let ViewSource::Guest(guest) = &mut self.source else {
            return 0;
        };
        let is_hidden = self.is_hidden;
        let decode_ids = self.image_decodes.requested_ids().filter(|_| !is_hidden);
        guest.paths.drop_copies(&self.solver, decode_ids, wanted, last)
    }

    pub(crate) fn stop_picture_fetches(&mut self) {
        if let ViewSource::Guest(Guest {
            net: Some(net), paths, ..
        }) = &mut self.source
        {
            paths.stop_fetches(net);
        }
    }

    pub(crate) fn waits_for_network(&self) -> bool {
        let Some(guest) = self.guest() else {
            return false;
        };
        let has_open_calls =
            (guest.net.as_ref()).is_some_and(|net| net.has_open_calls() || net.waits_for_asset_index());
        has_open_calls || guest.paths.has_fetches() || self.has_unsent_completions()
    }

    pub(crate) fn render_without_hold(
        &mut self,
        context: FrameContext,
        is_opening: bool,
        settings: &SettingsState,
        timings: &mut FrameTimings,
    ) {
        if let Some(mut job) = self.dispatch_render(context, is_opening, settings, timings) {
            job.may_hold = false;
            let job = self.run_inline_job(job);
            self.adopt_render(job, None, timings);
        }
    }

    /// Returns whether a shown View has a retry whose wait ended, which its next frame starts after its solve. A query
    /// of the asset index whose wait ended leaves at once.
    pub fn wake_picture_retries(&mut self, now: Instant) -> bool {
        if let Some(staged) = self.staged_mut() {
            staged.wake_picture_retries(now);
        }
        match &mut self.source {
            ViewSource::Guest(guest) => {
                if let Some(net) = &mut guest.net {
                    net.wake_index_retry(&mut guest.requests, now);
                }
                guest.paths.wake_due_retries(now) && !self.is_hidden
            }
            _ => false,
        }
    }

    /// The earliest retry of a picture of this View or of a query of the asset index of this View and of app2 behind it.
    pub fn find_picture_retry(&self) -> Option<Instant> {
        let staged = self.staged().and_then(View::find_picture_retry);
        let own = match &self.source {
            ViewSource::Guest(guest) => {
                let index_retry = guest.net.as_ref().and_then(GuestNet::find_index_retry);
                guest.paths.find_next_retry().into_iter().chain(index_retry).min()
            }
            _ => None,
        };
        own.into_iter().chain(staged).min()
    }

    /// Completes expired FIFO calls on this View's guest with `Timeout` and returns `true` when at least one expired.
    pub fn expire_waiting_calls(&mut self, now: Instant) -> bool {
        if let Some(staged) = self.staged_mut() {
            staged.expire_waiting_calls(now);
        }
        match &mut self.source {
            ViewSource::Guest(Guest {
                net: Some(net),
                requests,
                ..
            }) => net.expire_waiting(now, requests),
            _ => false,
        }
    }

    /// Earliest submission deadline among calls waiting in this View's byte-budget FIFO and in the one of app2 behind it.
    pub fn find_waiting_call_deadline(&self) -> Option<Instant> {
        let staged = self.staged().and_then(View::find_waiting_call_deadline);
        let own = match &self.source {
            ViewSource::Guest(Guest { net: Some(net), .. }) => net.find_waiting_deadline(),
            _ => None,
        };
        own.into_iter().chain(staged).min()
    }

    pub fn finish_symbol_table(&mut self, table: Option<Vec<u8>>) {
        let lookup = self.find_fault_lookup();
        let ViewSource::Guest(guest) = &mut self.source else {
            return;
        };
        if !matches!(guest.fault_symbol, FaultSymbol::LookingUp { .. }) {
            return;
        }
        match (table, lookup) {
            (table, Some(lookup)) => {
                let symbols = table.map_or_else(Vec::new, |table| find_fault_symbols(&table, &lookup));
                self.apply_fault_symbols(&lookup.pcs, symbols);
            }
            (Some(table), None) => guest.fault_symbol = FaultSymbol::Fetched(table),
            (None, None) => guest.fault_symbol = FaultSymbol::Missing,
        }
    }

    pub fn resume(&mut self) {
        if self.state == ViewState::Throttled {
            self.state = ViewState::Running { hot_frames: None };
        }
    }

    pub fn switch_engine(&mut self) {
        if let ViewSource::Guest(guest) = &mut self.source
            && let InstanceState::Ready { instance, .. } = &mut guest.instance
        {
            instance.switch_engine();
            guest.uses_jit = instance.uses_jit();
        }
    }

    pub fn format_load_status(&self) -> Option<Cow<'static, str>> {
        match (&self.source, &self.state) {
            (ViewSource::Address { .. }, ViewState::Loading { .. }) => Some(Cow::Borrowed(LOADING_STATUS)),
            (ViewSource::Address { .. }, ViewState::Failed(ViewError::Load(error))) => {
                Some(Cow::Owned(error.to_string()))
            }
            _ => None,
        }
    }

    pub fn has_failed_load(&self) -> bool {
        matches!(self.state, ViewState::Failed(ViewError::Load(_)))
    }

    pub fn build_banner(&self) -> Option<Banner> {
        if self.find_pin_failure().is_some() {
            return None;
        }
        let text = match &self.state {
            ViewState::Running { .. } | ViewState::Loading { .. } => return None,
            ViewState::Throttled => format!(
                "the app is unresponsive, {HOT_FRAMES_BEFORE_THROTTLE} frames in a row ran at least {:.1} million instructions each",
                f64::from(HOT_FRAME_INSTRUCTIONS) / 1e6
            ),
            ViewState::Failed(ViewError::Guest(fault)) => {
                format!("{}, at {}", fault.trap, self.format_location(fault.pc))
            }
            ViewState::Failed(ViewError::Layout(error)) => {
                format!("the frame of the app fails layout: {error}")
            }
            ViewState::Failed(ViewError::Load(error)) => {
                format!("{} did not load, {error}", self.format_address_without_key())
            }
            ViewState::Failed(ViewError::Request(error)) => error.to_string(),
        };
        let tone = if self.state == ViewState::Throttled {
            Tone::Warning
        } else {
            Tone::Danger
        };
        let offers_updates =
            matches!(&self.state, ViewState::Failed(ViewError::Load(error)) if error.needs_newer_nak());
        Some(Banner {
            tone,
            text,
            offers_updates,
        })
    }

    fn from_source(source: ViewSource) -> Self {
        let console = ConsoleLog::new(&source.format_console_label());
        let history = History::new(source.to_entry());
        Self {
            input: InputState::default(),
            bar_reveal: BarReveal::None,
            address_draft: None,
            source,
            serial: NEXT_VIEW_SERIAL.fetch_add(1, Ordering::Relaxed),
            frame_serial: 0,
            state: ViewState::Running { hot_frames: None },
            history,
            pending_load: None,
            load_banner: None,
            index_retry: IndexRetry::Allowed,
            is_staged: false,
            route_changes: 0,
            told_route_changes: 0,
            has_left_route_reply: false,
            console,
            app_lock: None,
            solver: LayoutSolver::new(),
            solve_cache: SolveCache::default(),
            has_unsolved_frame: false,
            solved_hot_index: None,
            focus_ring_index: None,
            zoom_pct: None,
            pending_scroll: None,
            held_scroll: None,
            held_focus: None,
            hold_trigger_frames: 0,
            input_bytes: Vec::new(),
            sqes: SqeList::default(),
            watches: Vec::new(),
            sent_watches: Vec::new(),
            has_unsent_watch: false,
            sent_viewport: [0; 2],
            sent_scale: DEFAULT_SCALE_PERMILLE,
            output_flags: 0,
            has_immediate_input: false,
            wake_at_us: 0,
            has_due_wake: false,
            redraw_at_us: 0,
            slow_jobs: 0,
            avg_job_us: 0.0,
            is_hidden: false,
            hidden_at: None,
            guest_sees_hidden: false,
            drawn_app_theme: None,
            has_changed_files: false,
            last_hidden_run_at_us: 0,
            image_decodes: ImageDecodes::default(),
            has_passed_pixel_budget: false,
            has_deferred_font_query: false,
        }
    }

    // @SECURITY The index of a one file reaches the guest only through the record of the image that `create_instance`
    // verified, so the sizes and the assets it hands out are the ones the publisher signed. A bare file stays without an
    // origin
    fn load_file(path: &Path, route: &str, net: &NetClient) -> Result<Self, LoadError> {
        let path = find_image_file(path)?;
        let NakFile { image, assets } = read_app_file(&path)?;
        let created = create_instance(&image, None)?;
        let address = GuestAddress::File {
            path,
            route: route.to_owned(),
        };
        let mut view = Self::new(address, image, created, None, KeyStatus::File);
        if let ViewSource::Guest(guest) = &mut view.source {
            guest.net = Some(build_local_net(net, assets.map(Arc::new), None, "", None));
        }
        view.set_fragment_scroll();
        Ok(view)
    }

    // The file is tested here, so one that is missing gives the failure page of every address with its Reload, and the
    // viewer runs only over a file that opens
    fn load_document(folder: &Path, route: &str, net: &NetClient) -> Result<Self, LoadError> {
        let path = split_route(route).path;
        let file = decode_file_path(path.strip_suffix('/').unwrap_or(path))
            .filter(|file| find_relative_path(file).is_some())
            .ok_or_else(|| LoadError::File(REFUSED_DOCUMENT_NAME.to_owned()))?;
        let site_file = resolve_site_file(folder, "", &file).map(|site_file| site_file.canon_file);
        let is_resolved = site_file.is_some();
        let path = (site_file.map_or_else(|| fs::canonicalize(find_document_path(folder, route)), Ok))
            .map_err(|error| LoadError::File(error.to_string()))?;
        // A link to a folder lets the viewer resolve `index.md` or `README.md` inside it.
        if !path.is_dir() || is_document_path(&path) {
            open_regular_file(&path).map_err(|error| LoadError::File(error.to_string()))?;
        }
        if !is_resolved {
            return Err(LoadError::File(UNRESOLVED_DOCUMENT_PATH.to_owned()));
        }
        let address = GuestAddress::Document {
            folder: folder.to_path_buf(),
            route: route.to_owned(),
        };
        let mut view = Self::create_viewer(address, folder, false, net)?;
        view.set_fragment_scroll();
        Ok(view)
    }

    fn create_viewer(
        address: GuestAddress,
        folder: &Path,
        generates_menu: bool,
        net: &NetClient,
    ) -> Result<Self, LoadError> {
        let image = read_viewer_image();
        let verify_started = Instant::now();
        let verified = verify_viewer(&image).map_err(LoadError::Verify)?;
        let created = build_created_instance(&verified, calculate_elapsed_us(verify_started))?;
        let mut view = Self::new(address, image, created, None, KeyStatus::File);
        if let ViewSource::Guest(guest) = &mut view.source {
            let source = LocalSource::Pages {
                folder: Arc::from(folder),
                generates_menu,
            };
            guest.route = guest.address.format_guest_route("");
            guest.net = Some(GuestNet::new(Some(CallOrigin::local(
                net.clone(),
                source,
                String::new(),
            ))));
        }
        Ok(view)
    }

    // @SECURITY The image verified at the start of the bundle is verified again by `create_instance`, so every View of
    // the bundle runs only bytes the publisher signed
    fn load_bundle(route: &str, net: &NetClient) -> Result<Self, LoadError> {
        let app = (net.local_files().bundle())
            .ok_or_else(|| LoadError::File("the program does not hold an app".to_owned()))?;
        let created = create_instance(&app.image, None)?;
        let address = GuestAddress::Bundle {
            route: route.to_owned(),
        };
        let mut view = Self::new(address, app.image.clone(), created, None, KeyStatus::File);
        if let ViewSource::Guest(guest) = &mut view.source {
            guest.net = Some(build_local_net(net, app.assets.clone(), None, "", None));
        }
        view.set_fragment_scroll();
        Ok(view)
    }

    // An app file that does not read or verify leaves a line in `console` and the path falls to the next entry, as `nakd`
    // serving the folder skips that file. The routing reads the names of the files, and the instance verifies the one
    // image it opens
    fn load_folder(folder: &Path, route: &str, net: &NetClient, console: &mut ConsoleLog) -> Result<Self, LoadError> {
        let build_address = |folder: &Path| GuestAddress::Folder {
            folder: folder.to_path_buf(),
            route: route.to_owned(),
        };
        let path = split_route(route).path;
        let mut skipped: Vec<&str> = Vec::new();
        let mut hides_root = false;
        let mut view = loop {
            let has_app = |slug: &str| !skipped.contains(&slug) && has_folder_app(folder, slug);
            let slug = match find_site_route(path, has_app) {
                SiteRoute::App(slug) => slug,
                SiteRoute::Catalog | SiteRoute::NotFound if opens_in_viewer(folder) => {
                    let book_src = (path == ROOT_ROUTE).then(|| find_book_src(folder)).flatten();
                    let folder = book_src.as_deref().unwrap_or(folder);
                    break Self::create_viewer(build_address(folder), folder, true, net)?;
                }
                SiteRoute::Catalog => {
                    let FolderCatalog {
                        apps,
                        documents,
                        hidden_apps,
                    } = read_folder_catalog(folder, console)?;
                    let origin = CatalogOrigin::Folder {
                        folder: folder.to_path_buf(),
                        route: route.to_owned(),
                    };
                    let hidden_apps = hidden_apps + u32::from(hides_root);
                    let page = CatalogPage::new(origin, apps, documents, hidden_apps);
                    break Self::from_source(ViewSource::Catalog(page));
                }
                SiteRoute::NotFound => return Err(LoadError::NotFound),
            };
            let image_path = build_app_image_path(folder, slug);
            let created = (read_app_file(&image_path))
                .and_then(|file| create_instance(&file.image, None).map(|created| (file, created)))
                .and_then(|(file, created)| {
                    // A one file holds its index, and a bare image that signs one needs it beside
                    let index = match (&file.assets, created.asset_index.as_ref()) {
                        (None, Some(record)) => {
                            Some(read_asset_index_file(&image_path, record).map_err(LoadError::AssetIndexFile)?)
                        }
                        (Some(_), _) | (None, None) => None,
                    };
                    Ok((file, created, index))
                });
            match created {
                Ok((NakFile { image, assets }, created, index)) => {
                    let mut view = Self::new(build_address(folder), image, created, None, KeyStatus::Folder);
                    if let ViewSource::Guest(guest) = &mut view.source {
                        guest.route = guest.address.format_guest_route(slug);
                        guest.net = Some(build_local_net(net, assets.map(Arc::new), Some(folder), slug, index));
                        slug.clone_into(&mut guest.slug);
                    }
                    break view;
                }
                Err(error @ (LoadError::File(_) | LoadError::Verify(_) | LoadError::AssetIndexFile(_))) => {
                    hides_root |= slug.is_empty() && error.needs_newer_nak();
                    let name = image_path
                        .file_name()
                        .map(|name| name.to_string_lossy())
                        .unwrap_or_default();
                    console.push_host(&format!("Skipped {name} ({error})"));
                    skipped.push(slug);
                }
                Err(error) => return Err(error),
            }
        };
        view.set_fragment_scroll();
        Ok(view)
    }

    fn open_typed_remote(
        remote: RemoteAddress,
        typed_host: Option<String>,
        net: &NetClient,
        pins: &mut PinStore,
    ) -> Self {
        match send_load(&remote, net, pins) {
            Ok(link) => {
                let ticket = link.ticket;
                let mut view = Self::from_source(ViewSource::Address {
                    address: GuestAddress::Remote(remote),
                    typed_host,
                    link: Some(link),
                });
                view.state = ViewState::Loading {
                    ticket,
                    previous_pubkey: None,
                };
                view
            }
            Err(error) => Self::from_failed_load(GuestAddress::Remote(remote), error),
        }
    }

    fn from_failed_load(address: GuestAddress, error: LoadError) -> Self {
        let mut view = Self::from_source(ViewSource::Address {
            address,
            typed_host: None,
            link: None,
        });
        view.state = ViewState::Failed(ViewError::Load(error));
        view
    }

    fn create_loaded(
        remote: RemoteAddress,
        fetched: FetchedApp,
        pins: &mut PinStore,
        link: Option<&LoadLink>,
        route_payload: Option<RoutePayload>,
    ) -> Result<Self, LoadError> {
        let route = remote.format_guest_route(&fetched.load.slug).ok_or_else(|| {
            LoadError::Protocol("the app slug of the response does not head the requested path".to_owned())
        })?;
        let created = create_instance(&fetched.body, Some(&fetched.publisher))?;
        let prefetches_route = created.prefetches_route;
        let asset_index = created.asset_index;
        let key_status = pins.record_load(&remote, &fetched.body)?;
        if let Some(link) = link
            && !fetched.load.is_cached
        {
            link.net
                .insert_image(&remote, &fetched.load.slug, fetched.publisher.genesis, &fetched.body);
        }
        let FetchedApp {
            body, load, publisher, ..
        } = fetched;
        let mut view = Self::new(GuestAddress::Remote(remote), body, created, Some(load), key_status);
        if let ViewSource::Guest(guest) = &mut view.source {
            guest.route = route;
            guest.rtt_us = guest.remote_load.as_ref().map_or(0, |load| load.rtt_us);
            // @SECURITY Bind guest calls to the guest's verified genesis key and key position, so a reconnect cannot send
            // calls to a server of another publisher, of a retired signing key or of a fork
            let host = HostPin {
                genesis: publisher.genesis,
                pinned_at: 0,
            };
            let position = (publisher.chain_len > 0).then_some(publisher);
            let origin = link.zip(guest.remote()).map(|(link, remote)| {
                let pin = PinExpectation::new(Some(host), position);
                CallOrigin::remote(link.net.clone(), remote.clone(), pin, guest.slug().to_owned())
            });
            let mut net = GuestNet::new(origin);
            if let Some(record) = asset_index {
                net.fetch_asset_index(record, &mut guest.requests, Instant::now());
            }
            match route_payload {
                Some(payload) => net.keep_route_payload(payload, &guest.route),
                None if !prefetches_route && net.has_origin() => net.hint_route(&guest.route),
                None => {}
            }
            guest.net = Some(net);
        }
        Ok(view)
    }

    fn create_fetched(
        remote: RemoteAddress,
        fetched: Fetched,
        pins: &mut PinStore,
        previous_pubkey: Option<[u8; 32]>,
        link: Option<&LoadLink>,
        route_payload: Option<RoutePayload>,
        index_retry: IndexRetry,
    ) -> Result<Self, LoadError> {
        let mut view = match fetched {
            Fetched::App(body) => Self::create_loaded(remote, body, pins, link, route_payload)?,
            Fetched::Catalog(catalog) => Self::create_catalog(remote, catalog, pins)?,
        };
        view.index_retry = index_retry;
        view.set_fragment_scroll();
        if view.publisher_key().map(|key| key.genesis) != previous_pubkey {
            view.bar_reveal = BarReveal::Pending;
        }
        Ok(view)
    }

    fn create_catalog(remote: RemoteAddress, fetched: FetchedCatalog, pins: &mut PinStore) -> Result<Self, LoadError> {
        let FetchedCatalog {
            apps,
            hidden_apps,
            publisher,
        } = fetched;
        let key = PublisherKey {
            genesis: publisher.id.genesis,
            rotations: publisher.id.chain_len,
            status: pins.record_host(&remote, &publisher)?,
        };
        let origin = CatalogOrigin::Remote { remote, key };
        Ok(Self::from_source(ViewSource::Catalog(CatalogPage::new(
            origin,
            apps,
            Vec::new(),
            hidden_apps,
        ))))
    }

    fn finish_pending_load(
        &mut self,
        pending: PendingLoad,
        outcome: Result<Fetched, LoadError>,
        pins: &mut PinStore,
        stages: bool,
    ) -> bool {
        let PendingLoad { link, request, .. } = pending;
        let previous_pubkey = self.publisher_key().map(|key| key.genesis);
        let route_payload = take_route_payload(&outcome, Some(&link));
        let fetched = match outcome {
            Ok(fetched) => fetched,
            Err(error) => return self.fail_pending_load(request, error),
        };
        let remote = &request.remote;
        // A link of the root app to /blog reads as a route of that app until the server names the app of its answer
        if let Some(lock) = &self.app_lock
            && self.find_running_guest().is_some()
            && !matches!(&fetched, Fetched::App(body)
                if lock.holds_answer(remote, &body.load.slug, body.publisher.genesis))
        {
            self.console.push_host(APP_MODE_REFUSAL_LINE);
            return false;
        }
        if let Fetched::App(body) = &fetched {
            // @SECURITY The instance stays only for the bytes of the image it runs, so an answer of another build of the app
            // starts that build
            let is_same_app = request.keeps_same_app
                && self.runs_app(remote, &body.load.slug)
                && self.guest().is_some_and(|guest| guest.image == body.body);
            if is_same_app && let Some(route) = remote.format_guest_route(&body.load.slug) {
                // @SECURITY The answer that keeps the instance passes the check of its publisher and of the pins that a new
                // instance passes, so a pin changed by another window or a raised floor refuses it the same way
                let checked = if parse_app_identity(&body.body).map(|chain| chain.id) == Some(body.publisher) {
                    pins.record_load(remote, &body.body)
                } else {
                    Err(LoadError::PublisherMismatch)
                };
                let key_status = match checked {
                    Ok(key_status) => key_status,
                    Err(error) => return self.fail_pending_load(request, error),
                };
                if !body.load.is_cached {
                    link.net
                        .insert_image(remote, &body.load.slug, body.publisher.genesis, &body.body);
                }
                if let ViewSource::Guest(guest) = &mut self.source {
                    guest.key.status = key_status;
                    guest.rtt_us = body.load.rtt_us;
                    guest.remote_load = Some(body.load.clone());
                }
                self.change_route(GuestAddress::Remote(request.remote), request.write);
                // The frame of the old route that is out does not claim, and the first frame told of the new one does
                if let Some(payload) = route_payload
                    && let ViewSource::Guest(Guest { net: Some(net), .. }) = &mut self.source
                {
                    net.keep_route_payload(payload, &route);
                }
                return false;
            }
        }
        let stages = stages && !self.is_hidden && matches!(fetched, Fetched::App(_));
        let created = Self::create_fetched(
            remote.clone(),
            fetched,
            pins,
            previous_pubkey,
            Some(&link),
            route_payload,
            self.index_retry,
        );
        match created {
            Ok(view) if stages => {
                self.stage(link, request, view);
                false
            }
            Ok(view) => {
                self.replace(view, request.write);
                true
            }
            Err(error) => self.fail_pending_load(request, error),
        }
    }

    fn stage(&mut self, link: LoadLink, request: LoadRequest, mut view: Self) {
        view.is_staged = true;
        self.pending_load = Some(PendingLoad {
            staged: Some(Box::new(view)),
            ..PendingLoad::new(link, request)
        });
    }

    fn staged_mut(&mut self) -> Option<&mut Self> {
        self.pending_load.as_mut()?.staged.as_deref_mut()
    }

    fn fail_pending_load(&mut self, request: LoadRequest, error: LoadError) -> bool {
        if error.is_pin_failure() {
            let failed = Self::from_failed_load(GuestAddress::Remote(request.remote), error);
            self.replace(failed, request.write);
            return true;
        }
        self.load_banner = Some(LoadBanner { request, error });
        false
    }

    // Whether the guest of this View runs the app `slug` of the host and the port of `remote`, and a link key of `remote`
    // equals the genesis key of the guest
    fn runs_app(&self, remote: &RemoteAddress, slug: &str) -> bool {
        let Some(guest) = self.find_running_guest() else {
            return false;
        };
        let Some(running) = guest.remote() else {
            return false;
        };
        let has_key = remote.key().is_none_or(|key| *key == guest.key.genesis);
        running.host() == remote.host() && running.port() == remote.port() && guest.slug() == slug && has_key
    }

    fn cancel_load_tickets(&self, net: &NetClient) {
        let pending = self.pending_load.as_ref();
        let staged_ticket = pending
            .filter(|pending| pending.staged.is_some())
            .map(|pending| pending.link.ticket);
        if let ViewState::Loading { ticket, .. } = self.state
            && staged_ticket != Some(ticket)
        {
            net.cancel(ticket);
        }
        if let Some(pending) = pending
            && pending.staged.is_none()
        {
            net.cancel(pending.link.ticket);
        }
    }

    fn find_untold_route_change(&self) -> Option<u32> {
        (self.route_changes != self.told_route_changes).then_some(self.route_changes)
    }

    fn mark_route_change_told(&mut self, count: Option<u32>) {
        if let Some(count) = count {
            self.told_route_changes = count;
        }
    }

    fn set_fragment_scroll(&mut self) {
        let fragment = match &self.source {
            ViewSource::Guest(guest) => split_route(&guest.route).fragment,
            ViewSource::Catalog(catalog) => catalog.fragment(),
            ViewSource::Address { .. } | ViewSource::Page(_) => return,
        };
        let target = fragment.map(ScrollTarget::from_fragment);
        self.pending_scroll = target.map(|target| PendingScroll {
            resets: true,
            allows_glide: false,
            target: Some(target),
        });
    }

    // @INVARIANT The scroll of a navigation applies in the first frame that holds the route it changed to, so the frame before
    // keeps its scroll and the new one draws scrolled with one solve
    fn arm_pending_scroll(&mut self) {
        if self.find_untold_route_change().is_some() {
            return;
        }
        if let Some(pending) = self.pending_scroll.take() {
            self.apply_navigation_scroll(pending);
        }
    }

    fn apply_navigation_scroll(&mut self, pending: PendingScroll) {
        let records = self.solver.scroll_containers();
        if pending.resets {
            self.input.scrolls.clear_offsets(records);
        }
        if let Some(mut target) = pending.target {
            // An empty set of offsets would hold the place of a scroll the guest asks for in the same frame
            if let ScrollTarget::Offsets(saved) = &mut target {
                self.input.scrolls.drop_kept_offsets(saved, records);
                if saved.offsets.is_empty() {
                    return;
                }
            }
            self.input.scrolls.arm_target(target, pending.allows_glide);
        }
    }

    fn keep_held_output(&mut self, header: HeaderOutput, timestamp_us: u64, is_route_stale: bool) {
        self.wake_at_us = header.wake_at_us;
        self.redraw_at_us = header.redraw_at_us;
        self.output_flags = header.output_flags;
        self.has_due_wake = (1..=timestamp_us).contains(&self.wake_at_us);
        if !self.is_hidden
            && !is_route_stale
            && let ViewSource::Guest(guest) = &mut self.source
            && guest.hold == FrameHold::Armed
        {
            guest.hold = FrameHold::Holding {
                until_us: timestamp_us.saturating_add(calculate_hold_us(guest.rtt_us)),
            };
        }
    }

    fn reset_hold(&mut self) {
        self.held_scroll = None;
        self.held_focus = None;
        if let ViewSource::Guest(guest) = &mut self.source {
            guest.hold = FrameHold::Armed;
        }
    }

    fn resolve_app_theme(&mut self, environment: &HostEnvironment, settings: &SettingsState) -> HostEnvironment {
        self.input.queue.app_theme = self
            .calculate_app_color_id()
            .and_then(|app| settings.find_app_theme(&app));
        self.input.env_flags =
            environment.env_flags | self.input.queue.app_theme.unwrap_or(settings.theme()).env_flags();
        HostEnvironment {
            env_flags: self.input.env_flags,
            ..environment.clone()
        }
    }

    // Returns whether the Host changed the route again while the job was out
    // A frame that panicked holds only the log lines `capture_panic_lines` kept, which reach the Console before its banner
    fn start_adopted_job(&mut self, job: &mut RenderJob) -> bool {
        self.mark_route_change_told(job.route_count);
        let is_route_stale = self.find_untold_route_change().is_some();
        let is_opening = self.is_opening();
        let [sent_at_us, ended_at_us] = [job.context.timestamp_us, job.ended_at_us];
        self.state = update_after_render(&self.state, job.result, is_opening, sent_at_us, ended_at_us);
        if job.result.is_err() {
            for entry in job.sqes.iter_mut() {
                if let Some(kind) = LineKind::from_log_op(entry.sqe.op) {
                    self.console.push_app(kind, entry.path);
                }
            }
            job.sqes.clear();
        }
        is_route_stale
    }

    // @INVARIANT The broken pictures change the frame of the solver, so they apply after an adoption on screen swapped it in,
    // and the written bytes go back before the requests of the frame apply, so a stream it opens sees the room they leave
    fn return_adopted_job(&mut self, mut job: RenderJob) -> SqeList {
        self.apply_broken_bodies(&mut job.images);
        for line in job.images.take_broken_lines() {
            self.console.push_host(&line);
        }
        #[expect(clippy::unreachable, reason = "only a guest View hands out a job")]
        let ViewSource::Guest(guest) = &mut self.source else {
            unreachable!("only a guest View hands out a job");
        };
        guest.instance = InstanceState::Ready {
            instance: job.instance,
            spare_frame: job.frame,
            images: job.images,
            app_colors: job.app_colors,
        };
        self.input_bytes = job.input;
        self.return_written_bytes();
        job.sqes
    }

    // Returns whether the guest still runs. A guest that stopped drops what its held frames asked for and arms the hold
    fn finish_adopted_job(&mut self, mut sqes: SqeList) -> bool {
        sqes.clear();
        self.sqes = sqes;
        self.end_failed_requests();
        self.start_waiting_calls();
        if self.is_running() {
            return true;
        }
        self.reset_hold();
        let dropped_field = self.update_field_edit();
        self.update_keyboard_focus(dropped_field);
        if self.is_stopped() {
            self.clear_frame_input();
        }
        false
    }

    fn clear_frame_input(&mut self) {
        let input = &mut self.input;
        input.hover_ids = [0; FRAME_HOVER_IDS];
        input.pressed_id = 0;
        input.pending_click = None;
        input.selection = None;
        input.tooltips.clear();
        self.solved_hot_index = None;
        self.finish_glides();
        self.input.scrolls.clear_target();
        self.solve_cache.forget();
    }

    // A frame dispatched ahead of a press does not spend the activation of that press, which belongs to the frame the
    // press reaches
    fn apply_job_sqes(
        &mut self,
        sqes: &mut SqeList,
        had_activation: bool,
        is_route_stale: bool,
        parks_scroll: bool,
    ) -> Option<ScrollTarget> {
        let has_activation = self.input.has_push_activation;
        self.input.has_push_activation &= had_activation;
        let scroll = self.apply_sqes(sqes, is_route_stale, parks_scroll);
        if !had_activation {
            self.input.has_push_activation = has_activation;
        }
        scroll
    }

    // Stop applying submissions as soon as one fails the View. When the Host changed the route while this job was in
    // flight (`is_route_stale`), keep network ops and drop route and scroll ops tied to the old page. Queued FIFO calls
    // start at the end of adoption so same-frame cancellations or faults do not reach the network thread
    fn apply_sqes(&mut self, sqes: &mut SqeList, is_route_stale: bool, parks_scroll: bool) -> Option<ScrollTarget> {
        let mut scroll = None;
        for entry in sqes.iter_mut() {
            let sqe = entry.sqe;
            if let Some(kind) = LineKind::from_log_op(sqe.op) {
                self.console.push_app(kind, entry.path);
                continue;
            }
            match sqe.op {
                OP_NAVIGATE_ROUTE | OP_SCROLL_INTO_VIEW if is_route_stale => {}
                OP_NAVIGATE_ROUTE => self.apply_route_request(&sqe, entry.path, parks_scroll),
                OP_SCROLL_INTO_VIEW => {
                    let align = if sqe.flags & SQE_SCROLL_START != 0 {
                        ScrollAlign::Start
                    } else {
                        ScrollAlign::Nearest
                    };
                    scroll = Some(ScrollTarget::Element {
                        id: sqe.user_data,
                        align,
                    });
                }
                _ => {
                    let ViewSource::Guest(Guest {
                        net: Some(net),
                        requests,
                        ..
                    }) = &mut self.source
                    else {
                        return None;
                    };
                    let may_claim = !is_route_stale;
                    let console = &mut self.console;
                    if let Err(error) = net.submit(entry, requests, console, may_claim, Instant::now()) {
                        self.state = ViewState::Failed(ViewError::Request(error));
                        return None;
                    }
                }
            }
        }
        scroll
    }

    // The first frame told of the route of a guest that runs ends the claim of its route reply. Returns whether it left
    // the reply, which then stops
    fn end_route_frame(&mut self, is_route_stale: bool) -> bool {
        if is_route_stale || matches!(self.state, ViewState::Failed(_)) {
            return false;
        }
        let ViewSource::Guest(Guest { net: Some(net), .. }) = &mut self.source else {
            return false;
        };
        let has_left_reply = net.holds_route_payload();
        net.end_route_frame(&mut self.console);
        has_left_reply
    }

    fn start_waiting_calls(&mut self) {
        if !matches!(self.state, ViewState::Failed(_))
            && let ViewSource::Guest(Guest { net: Some(net), .. }) = &mut self.source
        {
            net.start_waiting();
        }
    }

    // Release the writeback of the returned job from `held_recv` regardless of frame outcome before adoption ends and starts
    // unblocked FIFO calls
    fn return_written_bytes(&mut self) {
        if let ViewSource::Guest(Guest { net: Some(net), .. }) = &mut self.source {
            net.return_written();
        }
    }

    // @INVARIANT Dropping `guest.net` on View failure cancels in-flight requests on the network thread while marking open
    // `guest.requests` rows cancelled for DevTools
    fn end_failed_requests(&mut self) {
        if matches!(self.state, ViewState::Failed(_))
            && let ViewSource::Guest(guest) = &mut self.source
            && guest.net.take().is_some()
        {
            guest.requests.cancel_open_rows();
            guest.paths.clear_tickets();
        }
    }

    // @INVARIANT A failure after the instance started drops it, so a job of it that comes back finds no View and is
    // dropped as after a close. The pane stays empty behind the banner
    fn fail_load(&mut self, error: LoadError) {
        if let ViewSource::Guest(guest) = &mut self.source {
            guest.instance = InstanceState::Dropped;
        }
        self.input = InputState::default();
        self.solver.clear();
        self.solve_cache.forget();
        self.state = ViewState::Failed(ViewError::Load(error));
        self.end_failed_requests();
    }

    // Runs after a frame enters the solver and after a fetch or a header changed a picture, also while a job is out
    fn bind_path_pictures(&mut self, now: Instant) -> bool {
        let ViewSource::Guest(guest) = &mut self.source else {
            return false;
        };
        let has_changed = (guest.paths).bind(&mut self.solver, guest.net.as_ref(), &mut guest.requests, now);
        (self.image_decodes).add_dead_generations(guest.paths.take_dead_generations());
        for line in guest.paths.take_broken_lines() {
            self.console.push_host(&line);
        }
        if has_changed {
            self.solve_cache.forget();
        }
        has_changed
    }

    // Handled inside `View` without `Shell` so a guest cannot cancel a user-initiated load or close an active address
    // bar edit. Invalid routes log to the Console, and navigating to the current route leaves state and push activation
    // untouched so a guest calling `navigate` unconditionally on every frame does not loop
    fn apply_route_request(&mut self, sqe: &Sqe, path: &[u8], parks_scroll: bool) {
        let ViewSource::Guest(guest) = &self.source else {
            return;
        };
        let resolved = match str::from_utf8(path) {
            Err(_) => Err("a route that is not valid UTF-8".to_owned()),
            Ok(text) if !text.starts_with(['/', '?', '#']) => Err(format!(
                "route \"{}\", which does not start with /, ?, or #",
                escape_target(text)
            )),
            Ok(text) => resolve_route((guest.address(), guest.slug()), split_route(text))
                .ok_or_else(|| format!("route \"{}\", which is not a valid route", escape_target(text))),
        };
        let address = match resolved {
            Ok(address) if address.format_guest_route(guest.slug()) == guest.route => return,
            Ok(address) => address,
            Err(asked) => {
                let line = format!("the guest requested {asked}");
                return self.console.push_host(&line);
            }
        };
        let origin = if sqe.flags & SQE_REPLACE_ROUTE != 0 {
            RouteOrigin::GuestReplace
        } else {
            self.hold_trigger_frames = self.hold_trigger_frames.max(1);
            RouteOrigin::GuestNavigate { parks_scroll }
        };
        // Force a replace while a cross-app load is in flight because that load may hold a `HistoryWrite::Step`
        let write =
            if origin != RouteOrigin::GuestReplace && self.input.has_push_activation && self.pending_load.is_none() {
                self.input.has_push_activation = false;
                HistoryWrite::Push
            } else {
                HistoryWrite::Replace
            };
        self.move_route(address, write, origin);
    }

    // Host route changes dispatch immediately and park their scroll target until the notifying frame adopts. Guest
    // navigations run at display cadence without forcing non-path replaces to scroll to top, applying resets and
    // fragments immediately on visible frames (which already drew the new route) and parking them on hidden frames.
    // `GuestReplace` and unactivated same-path fragmentless `GuestNavigate` leave scroll state untouched
    fn move_route(&mut self, address: GuestAddress, write: HistoryWrite, origin: RouteOrigin) {
        let ViewSource::Guest(guest) = &mut self.source else {
            return;
        };
        let route = address.format_guest_route(guest.slug());
        let old_route = mem::replace(&mut guest.route, route);
        guest.address = address;
        self.address_draft = None;
        let parts = split_route(&guest.route);
        let has_new_path = split_route(&old_route).path != parts.path;
        let fragment_target = parts.fragment.map(ScrollTarget::from_fragment);
        self.route_changes = self.route_changes.wrapping_add(1);
        let left = (matches!(write, HistoryWrite::Push | HistoryWrite::Step(_)))
            .then(|| self.collect_saved_scroll())
            .flatten();
        let entry = self.to_entry();
        let entered = self.history.write(write, entry, left);
        let is_host = origin == RouteOrigin::Host;
        if has_new_path && origin != RouteOrigin::GuestReplace {
            self.held_focus = None;
        }
        let keeps_scroll = match origin {
            RouteOrigin::Host => {
                self.has_immediate_input = true;
                self.input.has_push_activation = false;
                self.reset_hold();
                false
            }
            RouteOrigin::GuestNavigate { .. } => {
                write == HistoryWrite::Replace && !has_new_path && fragment_target.is_none()
            }
            RouteOrigin::GuestReplace => true,
        };
        if keeps_scroll {
            return;
        }
        let target = match (entered, fragment_target) {
            (Some(saved), _) => Some(ScrollTarget::Offsets(saved)),
            (None, Some(target)) => Some(target),
            (None, None) if write == HistoryWrite::Replace && is_host => Some(ScrollTarget::Top),
            (None, None) => None,
        };
        let resets = has_new_path || self.pending_scroll.as_ref().is_some_and(|pending| pending.resets);
        self.input.scrolls.clear_target();
        self.held_scroll = None;
        let allows_glide = !resets && matches!(write, HistoryWrite::Push | HistoryWrite::Replace);
        let pending = (resets || target.is_some()).then_some(PendingScroll {
            resets,
            allows_glide,
            target,
        });
        match origin {
            RouteOrigin::GuestNavigate { parks_scroll: false } => {
                self.pending_scroll = None;
                if let Some(pending) = pending {
                    self.apply_navigation_scroll(pending);
                }
            }
            _ => self.pending_scroll = pending,
        }
    }

    // The offsets the View leaves an entry with, with the saved pairs that still wait for their containers over them, so a
    // fast Back and Forward keeps the offsets of the entry. While a reset waits, the offsets on screen belong to the page
    // before, and a failure or loading page shows none, so only the waiting offsets count
    fn collect_saved_scroll(&self) -> Option<SavedScroll> {
        let is_address = matches!(self.source, ViewSource::Address { .. });
        let pending = self.pending_scroll.as_ref();
        if is_address || pending.is_some_and(|pending| pending.resets) {
            return match pending.and_then(|pending| pending.target.as_ref()) {
                Some(ScrollTarget::Offsets(saved)) => Some(saved.clone()),
                _ => None,
            };
        }
        let mut saved = self.input.scrolls.collect_offsets(self.scale_permille());
        let pending = self.pending_scroll.as_ref().and_then(|pending| pending.target.as_ref());
        for waiting in [self.input.scrolls.target(), pending].into_iter().flatten() {
            if let ScrollTarget::Offsets(waiting) = waiting {
                saved.merge(waiting);
            }
        }
        Some(saved)
    }

    fn apply_reload(&mut self, loaded: Result<Self, LoadError>) -> bool {
        match loaded {
            Ok(view) => {
                self.replace(view, HistoryWrite::Step(0));
                true
            }
            Err(error) => {
                self.close_context_menu();
                self.input = InputState::default();
                self.focus_ring_index = None;
                // @INVARIANT A failed reload drops the instance of the old guest, so a job of it that comes back
                // finds no View and is dropped as after a close. Its last frame stays still under the banner
                if let ViewSource::Guest(guest) = &mut self.source {
                    guest.instance = InstanceState::Dropped;
                }
                self.state = ViewState::Failed(ViewError::Load(error));
                self.end_failed_requests();
                false
            }
        }
    }

    // A page of the Host is built whole, with the field that has the focus, so its placeholder hides as the field of a
    // guest does, and the edit of that field takes the text the page holds now
    fn write_host_frame<'p>(&mut self, build: impl FnOnce(&ViewSource, &mut Ui<'p, &mut LayoutSolver>)) {
        self.has_unsolved_frame = true;
        self.solve_cache.forget();
        let focused_id = self.input.field_edit.as_ref().map_or(0, |field| field.id);
        let mut ui = self.solver.begin_host_page_frame(focused_id);
        build(&self.source, &mut ui);
        self.arm_pending_scroll();
        let dropped_field = self.update_field_edit();
        self.update_keyboard_focus(dropped_field);
    }

    fn write_address_frame(&mut self, hot_id: u64, unix_secs: u64, settings: &SettingsState) {
        let ViewSource::Address { address, .. } = &self.source else {
            return;
        };
        self.has_unsolved_frame = true;
        self.solve_cache.forget();
        self.solver.set_theme(settings.theme());
        let mut ui = self.solver.begin_host_frame(hot_id);
        match (&self.state, address) {
            (ViewState::Failed(ViewError::Load(error)), GuestAddress::Remote(remote)) if error.is_pin_failure() => {
                build_pin_failure_page(&mut ui, remote, error, unix_secs);
            }
            (state, address) => {
                let status = if matches!(state, ViewState::Loading { .. }) {
                    LOADING_STATUS
                } else {
                    NOT_LOADED_STATUS
                };
                build_status_page(&mut ui, &address.format_without_key(), status);
            }
        }
    }

    fn write_catalog_frame(&mut self) {
        self.write_host_frame(|source, ui| {
            if let ViewSource::Catalog(catalog) = source {
                catalog.build(ui);
            }
        });
    }

    fn run_solver(
        &mut self,
        key: SolveKey,
        [pointer_x, pointer_y]: [i32; 2],
        fonts: &mut HostFonts,
        out_primitives: &mut [GpuPrimitive],
    ) -> TargetSolve {
        if let Some(field) = &self.input.field_edit {
            self.solver.set_preedit(field.edit.preedit());
        }
        self.solver.set_shown_tooltip(key.shown_tooltip);
        self.solver.set_color_memory(&self.input.color_memory);
        let TargetSolve { mut solved, target } = self.solver.solve_with_target(
            key.view_rect,
            &self.input.scrolls,
            pointer_x,
            pointer_y,
            self.input.pressed_id,
            key.selection,
            key.focused_field,
            fonts,
            out_primitives,
        );
        // @PERF The View writes the ring after the solve, so the solver and the emit of every element keep their body
        // and their state as they were before the focus of the keyboard
        if let Some(index) = self.focus_ring_index.filter(|_| !out_primitives.is_empty()) {
            self.solver.for_each_focus_ring(index, key.view_rect, &mut |ring| {
                let slot = out_primitives.get_mut(solved.emitted_primitives);
                if let Some(slot) = slot.filter(|_| !solved.is_past_pixel_budget) {
                    *slot = ring;
                    solved.emitted_primitives += 1;
                } else {
                    solved.dropped_primitives += 1;
                }
            });
        }
        if solved.is_past_pixel_budget && !self.has_passed_pixel_budget {
            self.has_passed_pixel_budget = true;
            self.console.push_host(PIXEL_BUDGET_LINE);
        }
        // @PERF The View reads the watched boxes after the solve like the ring, so a frame with no `WATCH` pays two tests
        if self.solver.has_watches() || !self.watches.is_empty() {
            self.has_unsent_watch = (self.solver).build_watch_entries(&self.sent_watches, &mut self.watches);
        }
        TargetSolve { solved, target }
    }

    fn is_pressed(&self, hot_id: u64) -> bool {
        self.input.pressed_id != 0 && hot_id == self.input.pressed_id
    }

    fn can_render_hidden(&self) -> bool {
        self.is_hidden && self.accepts_guest_input() && !self.is_in_flight() && !self.needs_opening_frame()
    }

    // @INVARIANT A View that stopped running and a field the guest dropped from its frame lose the focus and their departed edits
    // Returns whether the frame dropped the field with focus of a running guest
    fn update_field_edit(&mut self) -> bool {
        let is_running = self.is_running();
        let input = &mut self.input;
        if !is_running {
            input.field_edit = None;
            input.departed_edits.clear();
            input.left_edits.clear();
            return false;
        }
        let solver = &self.solver;
        let had_field = input.field_edit.is_some();
        input.field_edit =
            (input.field_edit.take()).and_then(|mut field| field.update_with_frame(solver, false).then_some(field));
        (input.departed_edits).retain_mut(|field| field.update_with_frame(solver, true));
        had_field && input.field_edit.is_none()
    }

    // @INVARIANT A focus in a View that stopped running, outside the subtree of an open `A11Y_MODAL`, or on an element the
    // frame dropped or disabled goes, so Enter and Space never press a control behind a modal or in a frozen frame
    // @INVARIANT The focus ring is around the element with the focus or nowhere, so a View with no focus has no ring to move
    fn update_keyboard_focus(&mut self, dropped_field: bool) {
        let focused_id = self.focused_id();
        if focused_id == 0 && !dropped_field {
            return;
        }
        let index = (focused_id != 0)
            .then(|| self.solver.find_focusable_index(focused_id))
            .flatten()
            .filter(|_| self.is_running());
        if let Some(index) = index {
            self.focus_ring_index = (self.input.focus_ring_id != 0).then_some(index);
            self.keep_focus_anchor(Some(index), self.input.link_focus);
            return;
        }
        let has_ring = self.input.focus_ring_id != 0;
        let anchor = self.input.focus_anchor_id;
        self.focus_field(0);
        self.set_keyboard_focus(0);
        // A top layer the guest closed with the focus inside gives the focus to its anchor, as Esc does
        let anchor_index = (anchor != 0 && self.is_running())
            .then(|| self.solver.find_focusable_index(anchor))
            .flatten();
        if let Some(anchor_index) = anchor_index {
            self.focus_field(anchor);
            if self.input.field_edit.is_none() {
                self.set_keyboard_focus(anchor);
                self.input.focus_ring_id = if has_ring { anchor } else { 0 };
                self.focus_ring_index = has_ring.then_some(anchor_index);
            }
        }
    }

    // Keeps the anchor of the top layer that holds the focus at `index`, which takes the focus when the guest closes that
    // layer, and whether that anchor held the link focus `link_focus` the focus came from
    fn keep_focus_anchor(&mut self, index: Option<usize>, link_focus: u64) {
        let anchor = index.map_or(0, |index| self.solver.find_layer_anchor_id(index));
        let held_link = anchor == link_focus || anchor == self.input.link_anchor_id;
        self.input.link_anchor_id = if anchor != 0 && held_link { anchor } else { 0 };
        self.input.focus_anchor_id = anchor;
    }

    // A container it moves drops its glide, so the glide does not carry the element out of sight again. The walk reads the
    // offsets on screen, so a scroll made since the last solve counts
    fn scroll_focus_into_view(&mut self) {
        let Some(index) = self
            .focus_ring_index
            .filter(|&index| index < self.solver.count_solved_nodes())
        else {
            return;
        };
        let scrolls = &self.input.scrolls;
        let read_offset = |record: &ScrollContainer| scrolls.find_offset(record.id);
        let pairs = self.solver.calculate_into_view_offsets(index, [false; 2], read_offset);
        for pair in pairs {
            for axis in [HORIZONTAL, VERTICAL] {
                if pair.offset[axis] != self.input.scrolls.find_offset(pair.id)[axis] {
                    let bar = Scrollbar { id: pair.id, axis };
                    self.input.scrolls.scroll_to(bar, pair.offset[axis]);
                }
            }
        }
    }

    // The index of the scroll container `id` in the last solve
    fn find_solved_scroll_index(&self, id: u64) -> Option<usize> {
        let solver = &self.solver;
        (solver.find_scroll_record_by_id(id))
            .map(|at| solver.scroll_containers()[at].index as usize)
            .filter(|&index| index < solver.count_solved_nodes())
    }

    // The length on the axis of `bar` of the box of the scroll container or of the text input `bar.id` in the last solve
    fn calculate_box_length(&self, bar: Scrollbar) -> i32 {
        let solver = &self.solver;
        let index = self.find_solved_scroll_index(bar.id).or_else(|| {
            (solver.find_text_input(bar.id))
                .map(|input| input.index)
                .filter(|&index| index < solver.count_solved_nodes())
        });
        index.map_or(0, |index| {
            let rect = solver.node_rect(index);
            [rect.w, rect.h][bar.axis]
        })
    }

    // The focused text area under the pointer when the wheel scrolls it on `axis`, which for a text area is y
    fn find_wheel_field(&self, pointer_x: i32, pointer_y: i32, axis: usize) -> Option<u64> {
        self.find_hot_text_area(pointer_x, pointer_y)
            .filter(|_| axis == VERTICAL)
    }

    // The text area with focus when it lies under the pointer
    fn find_hot_text_area(&self, pointer_x: i32, pointer_y: i32) -> Option<u64> {
        let hot_id = self.solver.find_hot_id(pointer_x, pointer_y);
        let field = self.input.field_edit.as_ref();
        let field = field.filter(|field| field.id == hot_id && field.edit.is_multiline());
        field.map(|field| field.id)
    }

    fn instance_state(&self) -> Option<&InstanceState> {
        self.guest().map(|guest| &guest.instance)
    }

    // The frame of the View and the header table both take the failure, so a frame captured before the header table had
    // it lays out at 0 by 0 too
    fn apply_broken_bodies(&mut self, images: &mut EncodedImages) {
        for body in self.image_decodes.take_broken() {
            if self.solver.break_encoded_picture(body.id) {
                self.solve_cache.forget();
            }
            images.break_entry(body.id, &body.broken);
        }
    }

    // The thumb of `bar` with its container scrolled to `offset`, in the band of the last solve
    fn calculate_scroll_thumb_at(&self, bar: Scrollbar, offset: i32) -> Option<ScrollThumb> {
        let solver = &self.solver;
        let record = &solver.scroll_containers()[solver.find_scroll_record_by_id(bar.id)?];
        let chrome_scale = self.input.scrolls.chrome_scale_permille;
        solver.calculate_record_thumb(record, bar.axis, offset, chrome_scale)
    }

    fn find_fault_lookup(&self) -> Option<FaultLookup> {
        let (ViewSource::Guest(guest), ViewState::Failed(ViewError::Guest(fault))) = (&self.source, &self.state) else {
            return None;
        };
        let callers = guest.fault_callers().map_or(&[][..], |callers| &callers.pcs);
        Some(FaultLookup {
            sym_hash: guest.sym_hash,
            pcs: iter::once(fault.pc).chain(callers.iter().copied()).collect(),
        })
    }

    fn apply_fault_symbols(&mut self, pcs: &[u32], symbols: Vec<Option<FrameSymbol>>) {
        let ViewSource::Guest(guest) = &mut self.source else {
            return;
        };
        let symbols = symbols.into_iter().chain(iter::repeat_with(|| None));
        let mut frames: Vec<FaultFrame> = (pcs.iter().zip(symbols))
            .map(|(&pc, symbol)| FaultFrame { pc, symbol })
            .collect();
        let leaf_call_target = guest.fault_callers().and_then(|callers| callers.leaf_call_target);
        if let Some(target) = leaf_call_target
            && let Some(FaultFrame {
                pc,
                symbol: Some(symbol),
            }) = frames.first()
            && target != pc - symbol.offset()
            && frames.len() > 1
        {
            frames.remove(1);
        }
        let Some((at, callers)) = frames.split_first() else {
            return;
        };
        guest.fault_symbol = FaultSymbol::Resolved(format_fault_place(at, callers));
        self.console.push_host(&format!("Stopped at pc {}", at.format()));
        for caller in callers {
            self.console.push_host(&format!("Called from {}", caller.format()));
        }
    }

    fn format_location(&self, pc: u32) -> String {
        let ViewSource::Guest(guest) = &self.source else {
            return format_call_chain(pc, iter::empty());
        };
        let build_id: String = (encode_build_id_hex(&guest.read_header().signature).into_iter())
            .map(char::from)
            .collect();
        let place = match &guest.fault_symbol {
            FaultSymbol::Resolved(place) => Cow::Borrowed(place.as_str()),
            _ => {
                let callers = guest.fault_callers().map_or(&[][..], |callers| &callers.pcs);
                Cow::Owned(format_call_chain(pc, callers.iter().copied()))
            }
        };
        format!("{place} in build {build_id}")
    }
}

/// The address of a guest. The route of a file is the route of its guest, and the route of a folder is the path in the
/// folder as a server of that folder receives it, with the query and the fragment. A document runs the embedded viewer
/// over `folder`, with a percent-encoded route naming the file inside it. A bundle has one app, the one in the file of
/// the program, held in memory by `LocalFiles`, so its address is the route of that app.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestAddress {
    File { path: PathBuf, route: String },
    Folder { folder: PathBuf, route: String },
    Document { folder: PathBuf, route: String },
    Remote(RemoteAddress),
    Bundle { route: String },
}

impl GuestAddress {
    pub fn file(path: PathBuf) -> Self {
        Self::File {
            path,
            route: ROOT_ROUTE.to_owned(),
        }
    }

    pub fn folder(folder: PathBuf) -> Self {
        Self::Folder {
            folder,
            route: ROOT_ROUTE.to_owned(),
        }
    }

    /// The folder address of the app `slug` at the guest route `route`, or `None` for an address that is not a
    /// folder or a route that does not pass the checks of a route.
    pub fn with_folder_route(&self, slug: &str, route: &str) -> Option<Self> {
        let Self::Folder { folder, .. } = self else {
            return None;
        };
        let mut joined = String::new();
        write_app_route(&mut joined, slug, route).ok()?;
        split_route(&joined).validate().ok()?;
        Some(Self::Folder {
            folder: folder.clone(),
            route: joined,
        })
    }

    pub(crate) fn format_guest_route(&self, slug: &str) -> String {
        match self {
            Self::File { route, .. } | Self::Document { route, .. } | Self::Bundle { route } => route.clone(),
            Self::Folder { route, .. } => {
                let parts = split_route(route);
                let path = strip_slug(parts.path, slug).unwrap_or(ROOT_ROUTE);
                RouteParts { path, ..parts }.to_string()
            }
            Self::Remote(remote) => (remote.format_guest_route(slug)).unwrap_or_else(|| ROOT_ROUTE.to_owned()),
        }
    }

    pub(crate) fn format(&self) -> Cow<'_, str> {
        match self {
            Self::File { path, .. } | Self::Folder { folder: path, .. } => path.to_string_lossy(),
            Self::Document { folder, route } => Cow::Owned(format_document_path(folder, route)),
            Self::Remote(remote) => Cow::Owned(remote.to_string()),
            Self::Bundle { route } => Cow::Borrowed(route),
        }
    }

    fn format_without_key(&self) -> Cow<'_, str> {
        match self {
            Self::Remote(remote) => Cow::Owned(remote.format_without_key()),
            _ => self.format(),
        }
    }
}

#[rustfmt::skip]
pub struct Guest {
    instance         : InstanceState,
    image            : Vec<u8>,
    address          : GuestAddress,
    key              : PublisherKey,
    /// The app of the guest on its server or in its folder, empty for the root app and for a file.
    slug             : String,
    route            : String,
    remote_load      : Option<RemoteLoad>,
    verify_us        : f64,

    static_title     : Option<String>,
    dynamic_title    : String,

    uses_jit         : bool,
    has_native_code  : bool,
    prefers_app_mode : bool,
    fault_symbol     : FaultSymbol,
    sym_hash         : Option<[u8; SYM_HASH_BYTES]>,

    /// Main-thread request state for this instance, cleared when a View failure cancels active requests.
    net              : Option<GuestNet>,
    /// Latest observed connection round-trip time in microseconds.
    rtt_us           : u64,
    /// Rolling DevTools call log for this instance, preserved across guest faults.
    requests         : RequestLog,
    paths            : PathImages,

    hold             : FrameHold,
}

impl Guest {
    pub fn read_header(&self) -> NakHeader {
        read_header(&self.image)
    }

    pub fn image_len(&self) -> usize {
        self.image.len()
    }

    pub fn verify_us(&self) -> f64 {
        self.verify_us
    }

    pub fn timings(&self) -> Option<LoadTimings> {
        self.remote_load.as_ref().map(|load| load.timings)
    }

    pub fn format_address_without_key(&self) -> Cow<'_, str> {
        self.address.format_without_key()
    }

    pub fn address(&self) -> &GuestAddress {
        &self.address
    }

    pub fn remote(&self) -> Option<&RemoteAddress> {
        match &self.address {
            GuestAddress::File { .. }
            | GuestAddress::Document { .. }
            | GuestAddress::Folder { .. }
            | GuestAddress::Bundle { .. } => None,
            GuestAddress::Remote(remote) => Some(remote),
        }
    }

    pub fn tx_bytes(&self) -> Option<usize> {
        self.remote_load.as_ref().map(|load| load.tx_bytes)
    }

    pub fn rx_bytes(&self) -> Option<usize> {
        self.remote_load.as_ref().map(|load| load.rx_bytes)
    }

    pub fn is_image_cached(&self) -> bool {
        self.remote_load.as_ref().is_some_and(|load| load.is_cached)
    }

    pub fn slug(&self) -> &str {
        &self.slug
    }

    pub fn format_fallback_title(&self) -> Cow<'_, str> {
        match (&self.address, &self.remote_load) {
            (GuestAddress::File { path, .. }, _) => format_file_title(path),
            (GuestAddress::Document { folder, route }, _) => Cow::Owned(format_document_title(folder, route)),
            (GuestAddress::Bundle { .. }, _) => read_exe_stem(),
            (GuestAddress::Folder { .. }, _) if !self.slug.is_empty() => Cow::Borrowed(&self.slug),
            (GuestAddress::Folder { folder, .. }, _) => format_file_title(folder),
            (GuestAddress::Remote(_), Some(_)) if !self.slug.is_empty() => Cow::Borrowed(&self.slug),
            (GuestAddress::Remote(remote), Some(_)) => remote.format_host(),
            (GuestAddress::Remote(remote), None) => remote.format_title(),
        }
    }

    pub fn uses_jit(&self) -> bool {
        self.uses_jit
    }

    pub fn has_native_code(&self) -> bool {
        self.has_native_code
    }

    pub fn requests(&self) -> &RequestLog {
        &self.requests
    }

    fn lend_job(&mut self, context: FrameContext, is_opening: bool, is_hidden: bool) -> RenderJob {
        let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let in_flight = InstanceState::InFlight {
            ticket,
            is_opening,
            returned: None,
        };
        #[expect(clippy::unreachable, reason = "a View hands out one job at a time")]
        let InstanceState::Ready {
            instance,
            spare_frame,
            images,
            app_colors,
        } = mem::replace(&mut self.instance, in_flight)
        else {
            unreachable!("a View hands out one job at a time");
        };
        RenderJob {
            ticket,
            instance,
            context,
            sent_at: Instant::now(),
            ended_at_us: 0,
            input: Vec::new(),
            completion_writes: Vec::new(),
            is_hidden,
            is_immediate: false,
            result: Ok(0),
            frame: spare_frame,
            images,
            app_theme: None,
            app_colors,
            pass0: Ok(()),
            sqes: SqeList::default(),
            header: HeaderOutput::default(),
            hidden_title: String::new(),
            route_count: None,
            has_push_activation: false,
            may_hold: false,
            is_held: false,
            guest_us: 0.0,
            pass0_us: 0.0,
            cost_us: 0.0,
        }
    }

    fn fault_callers(&self) -> Option<&FaultCallers> {
        match &self.instance {
            InstanceState::Ready { instance, .. } => Some(instance.fault_callers()),
            _ => None,
        }
    }
}

#[rustfmt::skip]
pub struct RenderJob {
    ticket              : u64,
    instance            : Box<NakInstance>,
    context             : FrameContext,
    sent_at             : Instant,
    /// The time on the clock of `context.timestamp_us` when the job ended, its wait for a worker included.
    ended_at_us         : u64,
    input               : Vec<u8>,
    /// Drained completions with non-empty bodies to copy into the guest heap before `render()`.
    completion_writes   : Vec<Completion>,
    is_hidden           : bool,
    is_immediate        : bool,

    result              : Result<u32, GuestFault>,
    frame               : CapturedFrame,
    images              : EncodedImages,
    app_theme           : Option<&'static Theme>,
    app_colors          : AppColors,
    pass0               : Result<(), LayoutError>,
    sqes                : SqeList,
    header              : HeaderOutput,
    hidden_title        : String,
    route_count         : Option<u32>,
    has_push_activation : bool,

    may_hold            : bool,
    is_held             : bool,

    guest_us            : f64,
    pass0_us            : f64,
    cost_us             : f64,
}

impl RenderJob {
    pub fn ticket(&self) -> u64 {
        self.ticket
    }

    /// Whether this is a frame of a hidden View, which runs no Pass 0 and leaves `frame` as it was.
    pub fn is_hidden(&self) -> bool {
        self.is_hidden
    }

    /// Elapsed microseconds for this job, using worker thread CPU time for hidden jobs when supported by the OS.
    pub fn cost_us(&self) -> f64 {
        self.cost_us
    }

    /// Instructions the guest ran, `instruction_limit` on `OutOfFuel`, or 0 on other faults.
    pub fn guest_instructions(&self) -> u32 {
        match self.result {
            Ok(instructions) => instructions,
            Err(GuestFault {
                trap: SandboxTrap::OutOfFuel { instruction_limit },
                ..
            }) => instruction_limit,
            Err(_) => 0,
        }
    }

    /// Total response body bytes queued for heap writeback before `render()`.
    pub fn calculate_writeback_len(&self) -> usize {
        (self.completion_writes.iter()).map(|write| write.body.len()).sum()
    }

    pub fn run(&mut self) {
        let started = Instant::now();
        let thread_started_at_us = if self.is_hidden { read_thread_cpu_us() } else { None };
        self.result = match self.store_completion_bodies() {
            Ok(()) => self.instance.run_render(self.context, &self.input),
            Err(fault) => Err(fault),
        };
        self.guest_us = calculate_elapsed_us(started);
        if let Err(GuestFault {
            trap: SandboxTrap::GuestPanic,
            ..
        }) = self.result
        {
            let arena = self.instance.view();
            capture_panic_lines(&arena, &arena.read_frame_context(), &mut self.sqes);
        }
        if self.result.is_ok() {
            let pass0_started = Instant::now();
            let arena = self.instance.view();
            // The viewport and the scale come from the context the Host keeps. The copy in the Frame Arena is the guest's,
            // so a viewport read there would pass a range that leaves out the real one, and a scale read there would send
            // the conversion of every frame to the main thread
            let viewport = [self.context.viewport_width, self.context.viewport_height];
            let output_flags = arena.read_frame_context().output_flags;
            self.is_held = self.may_hold && output_flags & FRAME_OUTPUT_HOLD != 0;
            if self.is_hidden || self.is_held {
                self.pass0 = capture_header_output(&arena, viewport, &mut self.hidden_title, &mut self.sqes)
                    .map(|header| self.header = header);
            }
            // @INVARIANT A frame that scrolls an element into sight runs its whole Pass 0 and reaches the screen, since the
            // walk to the element reads the watches and the boxes of that frame
            if self.is_held && self.pass0.is_ok() && self.sqes.has_scroll_into_view() {
                self.sqes.clear();
                self.is_held = false;
            }
            if !self.is_hidden && !self.is_held {
                // @PERF The conversion to device pixels runs here on the worker, as one pass after Pass 0 and out of its
                // visitor. Inside the visitor Pass 0 of the 10,000 card dashboard went from 2.25 to 7.95 ns per element,
                // and on the main thread the pass would add 17 % to each solve of a new frame
                let scale_permille = self.context.scale_permille;
                self.images.start_frame(self.context.timestamp_us);
                self.pass0 = (self.frame)
                    .capture_and_validate_pass0(&arena, viewport, &mut self.images, &mut self.sqes)
                    .map(|()| {
                        if let Some(theme) = self.app_theme
                            && output_flags & FRAME_OUTPUT_USER_PALETTE == 0
                        {
                            self.frame.translate_colors(&theme.palette, &mut self.app_colors);
                        }
                        self.frame.convert_to_scale(scale_permille);
                    });
            }
            self.pass0_us = calculate_elapsed_us(pass0_started);
        }
        let thread_spent_us =
            thread_started_at_us.and_then(|started_at_us| Some(read_thread_cpu_us()? - started_at_us));
        self.cost_us = thread_spent_us.unwrap_or(self.guest_us + self.pass0_us);
        self.ended_at_us = (self.context.timestamp_us).saturating_add(self.sent_at.elapsed().as_micros() as u64);
    }

    // Drain each `Completion` buffer immediately after copying to avoid holding duplicate copies across `render()`
    fn store_completion_bodies(&mut self) -> Result<(), GuestFault> {
        for write in self.completion_writes.drain(..) {
            self.instance.store_heap_bytes(write.recv_offset, &write.body)?;
        }
        Ok(())
    }
}

#[rustfmt::skip]
pub(crate) struct CreatedInstance {
    pub(crate) instance : NakInstance,
    static_title     : Option<String>,
    sym_hash         : Option<[u8; SYM_HASH_BYTES]>,
    verify_us        : f64,
    prefetches_route : bool,
    prefers_app_mode : bool,
    asset_index      : Option<AssetIndexRecord>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ViewError {
    Guest(GuestFault),
    Layout(LayoutError),
    Load(LoadError),
    Request(RequestError),
}

/// `publisher` is the publisher of the delegation of a remote load, which signs every app its server serves.
pub(crate) fn create_instance(
    image: &[u8],
    publisher: Option<&PublisherIdentity>,
) -> Result<CreatedInstance, LoadError> {
    let verify_started = Instant::now();
    let verified = verify_nak(image).map_err(LoadError::Verify)?;
    let verify_us = calculate_elapsed_us(verify_started);
    if publisher.is_some_and(|publisher| verified.identity() != *publisher) {
        return Err(LoadError::PublisherMismatch);
    }
    build_created_instance(&verified, verify_us)
}

/// Reconstructs the on-disk path of the file named by `route` inside `folder`. A route that does not decode keeps its
/// segments as they are written.
// Append segments as text because `Path::join` on a name like `C:x.md` replaces `folder` on Windows.
pub(crate) fn find_document_path(folder: &Path, route: &str) -> PathBuf {
    let raw_path = split_route(route).path;
    let path = decode_file_path(raw_path).unwrap_or_else(|| raw_path.to_owned());
    let mut shown = folder.as_os_str().to_owned();
    for segment in path.split('/').skip(1) {
        let ends_in_separator = shown
            .as_encoded_bytes()
            .last()
            .is_some_and(|&byte| is_separator(char::from(byte)));
        if !ends_in_separator {
            shown.push(MAIN_SEPARATOR_STR);
        }
        shown.push(segment);
    }
    PathBuf::from(shown)
}

/// [`find_document_path`] as the address bar, the link preview and the failure page show it.
// @SECURITY A link of a page picks the name, so a character that turns the text around or breaks the line stays as `%XX`,
// or the link would look like another file
pub(crate) fn format_document_path(folder: &Path, route: &str) -> String {
    let path = find_document_path(folder, route);
    let mut shown = String::new();
    for ch in path.to_string_lossy().chars() {
        if is_forbidden_metadata_char(ch) {
            let _ = write_percent_encoded(&mut shown, ch.encode_utf8(&mut [0; 4]).as_bytes());
        } else {
            shown.push(ch);
        }
    }
    shown
}

pub(crate) fn is_document_path(path: &Path) -> bool {
    (path.extension()).is_some_and(|suffix| {
        DOCUMENT_EXTENSIONS
            .iter()
            .any(|known| suffix.eq_ignore_ascii_case(known))
    })
}

/// Holds the file copies of the pictures by path of `views` within `limit`, and returns whether new fetches may start.
/// The copies past the limit leave from the hidden Views first, every copy of one View before the next and the View
/// hidden longest first. The Views on screen then give theirs one tier at a time, so a pane does not drop the pictures
/// it draws while the pane beside it holds copies its frames left out. New fetches start while the copies that stay
/// whatever the limit hold less than it, and once they reach it every fetch in flight stops, so the files on their way
/// do not land on top of the limit.
pub(crate) fn limit_path_copies(views: &mut [&mut View], limit: usize) -> bool {
    views.sort_by_key(|view| (!view.is_hidden, view.hidden_at));
    let mut copied: usize = views.iter().map(|view| view.copied_path_bytes()).sum();
    let count = views.len();
    let shown = views.iter().position(|view| !view.is_hidden).unwrap_or(count);
    let hidden_turns = (0..shown).map(|index| (index, CopyTier::Drawn));
    let tiers = [CopyTier::Unseen, CopyTier::OutsideKept, CopyTier::Kept, CopyTier::Drawn];
    let shown_turns = tiers
        .into_iter()
        .flat_map(|tier| (shown..count).map(move |index| (index, tier)));
    for (index, last) in hidden_turns.chain(shown_turns) {
        if copied <= limit {
            break;
        }
        copied -= views[index].drop_path_copies(copied - limit, last);
    }
    if copied < limit {
        return true;
    }
    let pinned: usize = views.iter().map(|view| view.count_pinned_path_bytes()).sum();
    let may_start = pinned < limit;
    if !may_start {
        for view in views.iter_mut() {
            view.stop_picture_fetches();
        }
    }
    may_start
}

fn build_created_instance(verified: &VerifiedNak<'_>, verify_us: f64) -> Result<CreatedInstance, LoadError> {
    let instance = NakInstance::new(verified).map_err(|error| LoadError::Sandbox(error.to_string()))?;
    Ok(CreatedInstance {
        instance,
        static_title: verified.title().map(str::to_owned),
        sym_hash: verified.sym_hash(),
        verify_us,
        prefetches_route: verified.prefetches_route(),
        prefers_app_mode: verified.prefers_app_mode(),
        asset_index: verified.asset_index(),
    })
}

fn calculate_hold_us(rtt_us: u64) -> u64 {
    rtt_us.saturating_add(HOLD_MARGIN_US).clamp(MIN_HOLD_US, MAX_HOLD_US)
}

/// The holder of the route reply that the network thread keeps for the guest of a load, whose drop stops that reply.
fn take_route_payload(outcome: &Result<Fetched, LoadError>, link: Option<&LoadLink>) -> Option<RoutePayload> {
    match (outcome, link) {
        (Ok(Fetched::App(body)), Some(link)) if body.has_route_payload => {
            let net = link.net.clone();
            Some(RoutePayload::new(link.ticket, net, body.sent_early, body.was_tcp))
        }
        _ => None,
    }
}

#[rustfmt::skip]
#[derive(Copy, Clone, PartialEq)]
struct SolveKey {
    view_rect             : ClipRect,
    scroll_epoch          : u64,
    active_bar            : Option<Scrollbar>,
    chrome_scale_permille : u16,
    selection             : Option<TextSelection>,
    focused_field         : Option<FocusedField>,
    hot_index             : Option<u32>,
    is_pressed            : bool,
    focus_ring_id         : u64,
    shown_tooltip         : Option<TooltipTrigger>,
    atlas_epoch           : u32,
    scale_permille        : u16,
}

#[derive(Default)]
struct SolveCache {
    key: Option<SolveKey>,
    result: LayoutSolveResult,
    idle_frames: u32,
    primitives: Vec<GpuPrimitive>,
}

impl SolveCache {
    fn count_idle_frames(&self, key: SolveKey, capacity: usize) -> u32 {
        if self.key == Some(key) && self.result.emitted_primitives <= capacity {
            self.idle_frames + 1
        } else {
            0
        }
    }

    fn record(&mut self, key: SolveKey, solved: LayoutSolveResult, is_kept: bool, idle_frames: u32) {
        if is_kept && solved.dropped_primitives == 0 {
            self.key = Some(key);
            self.result = solved;
            self.idle_frames = idle_frames;
        } else {
            self.forget();
        }
    }

    fn forget(&mut self) {
        self.key = None;
        self.idle_frames = 0;
    }
}

/// A load of the View with app2 behind app1 when the load carries the reply of its route. App2 runs its frames there and
/// replaces this View at its commit.
#[rustfmt::skip]
struct PendingLoad {
    link          : LoadLink,
    request       : LoadRequest,
    staged        : Option<Box<View>>,
    /// The time on the Host clock past which app2 commits with its latest frame.
    commit_at_us  : Option<u64>,
    /// The last focus request of the frames of app2, which its commit applies.
    staged_focus  : u64,
    /// Whether a frame of app2 called for the commit, which the next exchange of the worker jobs makes.
    is_commit_due : bool,
    started_at    : Instant,
}

impl PendingLoad {
    fn new(link: LoadLink, request: LoadRequest) -> Self {
        Self {
            link,
            request,
            staged: None,
            commit_at_us: None,
            staged_focus: 0,
            is_commit_due: false,
            started_at: Instant::now(),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum IndexRetry {
    Allowed,
    /// A mismatched index arrived, and the Shell should start the retry load.
    Due,
    Spent,
}

/// In-flight app load ticket paired with the `NetClient` handle inherited by the loaded `Guest`.
#[derive(Clone)]
struct LoadLink {
    ticket: u64,
    net: NetClient,
}

// `Holding` keeps the previous frame on screen until `until_us` on the Host clock, and `Expired` presents subsequent
// frames immediately until an on-screen frame omits `FRAME_OUTPUT_HOLD`
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum FrameHold {
    Armed,
    Holding { until_us: u64 },
    Expired,
}

struct HeldFocus {
    id: u64,
    focused_id: u64,
}

// It waits until the guest was told of every route change
struct PendingScroll {
    resets: bool,
    allows_glide: bool,
    target: Option<ScrollTarget>,
}

// `parks_scroll` holds the scroll of a navigation of a hidden frame until a frame on screen
#[derive(Copy, Clone, PartialEq, Eq)]
enum RouteOrigin {
    Host,
    GuestNavigate { parks_scroll: bool },
    GuestReplace,
}

enum ViewSource {
    Guest(Guest),
    /// An address whose guest is loading or did not open.
    Address {
        address: GuestAddress,
        typed_host: Option<String>,
        link: Option<LoadLink>,
    },
    Page(HostPage),
    Catalog(CatalogPage),
}

impl ViewSource {
    // An entry of a catalog holds only its address, so Back loads and checks the catalog again and the history does not
    // keep its rows
    fn to_entry(&self) -> HistoryEntry {
        let (address, slug) = match self {
            Self::Page(page) => (ViewAddress::Page(*page), None),
            Self::Catalog(catalog) => (ViewAddress::Guest(catalog.to_address()), None),
            Self::Address { address, .. } => (ViewAddress::Guest(address.clone()), None),
            Self::Guest(guest) => {
                let slug = match &guest.address {
                    GuestAddress::File { .. } | GuestAddress::Document { .. } | GuestAddress::Bundle { .. } => None,
                    GuestAddress::Folder { .. } | GuestAddress::Remote(_) => Some(guest.slug.clone()),
                };
                (ViewAddress::Guest(guest.address.clone()), slug)
            }
        };
        HistoryEntry {
            address,
            slug,
            scroll: None,
        }
    }

    // The manifest title, the slug or the name of the file, or the address of a page, so the lines of one View keep one
    // name on stderr while its guest sets another title in every frame. `View::title` uses the same name for every
    // View except a page and a guest that set a title
    fn format_console_label(&self) -> Cow<'_, str> {
        match self {
            Self::Guest(guest) => match guest.static_title.as_deref() {
                Some(title) if !title.is_empty() => Cow::Borrowed(title),
                _ => guest.format_fallback_title(),
            },
            Self::Address {
                address: GuestAddress::Remote(remote),
                ..
            } => remote.format_title(),
            Self::Address {
                address: GuestAddress::File { path, .. } | GuestAddress::Folder { folder: path, .. },
                ..
            } => format_file_title(path),
            Self::Address {
                address: GuestAddress::Document { folder, route },
                ..
            } => Cow::Owned(format_document_title(folder, route)),
            Self::Address {
                address: GuestAddress::Bundle { .. },
                ..
            } => read_exe_stem(),
            Self::Page(page) => Cow::Borrowed(page.address()),
            Self::Catalog(catalog) => match &catalog.origin {
                CatalogOrigin::Remote { remote, .. } => remote.format_host(),
                CatalogOrigin::Folder { folder, .. } => format_file_title(folder),
            },
        }
    }
}

enum InstanceState {
    Ready {
        instance: Box<NakInstance>,
        spare_frame: CapturedFrame,
        images: EncodedImages,
        app_colors: AppColors,
    },
    InFlight {
        ticket: u64,
        is_opening: bool,
        returned: Option<RenderJob>,
    },
    Dropped,
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ViewState {
    Running {
        hot_frames: Option<HotFrames>,
    },
    Throttled,
    Loading {
        ticket: u64,
        previous_pubkey: Option<[u8; 32]>,
    },
    Failed(ViewError),
}

/// The frames in a row that ran at least `HOT_FRAME_INSTRUCTIONS`, each sent within `HOT_FRAME_GAP_US` of the end of the
/// one before it.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
struct HotFrames {
    count: u32,
    ended_at_us: u64,
}

#[derive(PartialEq, Eq)]
enum FaultSymbol {
    Unresolved,
    LookingUp { ticket: u64 },
    Fetched(Vec<u8>),
    Missing,
    Resolved(String),
}

struct FaultFrame {
    pc: u32,
    symbol: Option<FrameSymbol>,
}

impl FaultFrame {
    fn format(&self) -> String {
        match &self.symbol {
            Some(symbol) => format!("{} ({symbol})", format_address(self.pc)),
            None => format_address(self.pc),
        }
    }
}

fn format_document_title(folder: &Path, route: &str) -> String {
    format_file_title(Path::new(&format_document_path(folder, route))).into_owned()
}

// Splits a Markdown file path into its base folder and encoded route, returning `None` for non-Markdown paths. The
// bytes of a non-UTF-8 name go into the route as `%XX`, which `load_document` refuses with its reason. Reads the
// on-disk casing so Windows `NOTES.MD` matches `resolve_site_file` byte for byte. Symlinks pointing into another folder
// resolve to the target file and folder so relative links resolve beside it, while symlinks inside the same folder keep
// the link's own name.
fn split_document_path(path: &Path) -> Option<(PathBuf, String)> {
    if !is_document_path(path) {
        return None;
    }
    let typed_folder = path.parent()?;
    let on_disk = fs::canonicalize(path).ok();
    let is_link = fs::symlink_metadata(path).is_ok_and(|metadata| metadata.is_symlink());
    let typed_folder_on_disk = fs::canonicalize(typed_folder).ok();
    let (folder, name) = match &on_disk {
        Some(target) if is_link && target.parent() != typed_folder_on_disk.as_deref() => {
            (strip_verbatim_prefix(target.parent()?), target.file_name()?)
        }
        Some(target) if !is_link => (typed_folder.to_path_buf(), target.file_name()?),
        _ => (typed_folder.to_path_buf(), path.file_name()?),
    };
    let mut route = ROOT_ROUTE.to_owned();
    match name.to_str() {
        Some(name) => write_encoded_file_path(&mut route, name),
        None => write_percent_encoded(&mut route, name.as_encoded_bytes()),
    }
    .ok()?;
    Some((folder, route))
}

// Strips Windows' `\\?\` prefix from canonicalized drive paths so the address bar stays readable, while keeping
// `\\?\UNC\...` share prefixes intact.
fn strip_verbatim_prefix(path: &Path) -> PathBuf {
    let drive_path = (path.to_str())
        .and_then(|text| text.strip_prefix(VERBATIM_PREFIX))
        .filter(|rest| matches!(rest.as_bytes(), [_, b':', ..]));
    drive_path.map_or_else(|| path.to_path_buf(), PathBuf::from)
}

// A folder opens through `View::open_local`, so the `.nak` beside it is tried only for a path that is not found
fn find_image_file(path: &Path) -> Result<PathBuf, LoadError> {
    match fs::metadata(path) {
        Ok(_) => Ok(path.to_path_buf()),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            let mut with_suffix = path.as_os_str().to_os_string();
            with_suffix.push(NAK_FILE_SUFFIX);
            let with_suffix = PathBuf::from(with_suffix);
            let has_suffix = has_nak_suffix(path.as_os_str().as_encoded_bytes());
            (!has_suffix && with_suffix.is_file())
                .then_some(with_suffix)
                .ok_or_else(|| LoadError::File(error.to_string()))
        }
        Err(error) => Err(LoadError::File(error.to_string())),
    }
}

// The assets of a one file answer its app with the index inside the file, whether it was opened alone or in `folder`,
// and the files of `folder` answer an app of a bare `.nak` in it with `index` read beside it. A bare `.nak` opened alone
// gets no origin
fn build_local_net(
    net: &NetClient,
    assets: Option<Arc<OneFileAssets>>,
    folder: Option<&Path>,
    slug: &str,
    index: Option<VerifiedAssetIndex>,
) -> GuestNet {
    let (source, index) = match (assets, folder) {
        (Some(assets), _) => {
            let index = assets.verified_index().clone();
            (LocalSource::OneFile(assets), Some(index))
        }
        (None, Some(folder)) => (LocalSource::Folder(Arc::from(folder)), index),
        (None, None) => return GuestNet::new(None),
    };
    let mut guest_net = GuestNet::new(Some(CallOrigin::local(net.clone(), source, slug.to_owned())));
    if let Some(index) = index {
        guest_net.keep_verified_asset_index(index);
    }
    guest_net
}

fn read_header(image: &[u8]) -> NakHeader {
    bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()])
}

fn send_load(remote: &RemoteAddress, net: &NetClient, pins: &mut PinStore) -> Result<LoadLink, LoadError> {
    let pin = pins.validate_load(remote)?;
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    net.load(remote, pin, ticket);
    Ok(LoadLink {
        ticket,
        net: net.clone(),
    })
}

fn start_symbol_fetch(remote: &RemoteAddress, slug: &str, net: &NetClient, pins: &mut PinStore) -> FaultSymbol {
    let Ok(pin) = pins.validate_load(remote) else {
        return FaultSymbol::Missing;
    };
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    net.fetch_symbols(remote, pin, slug, ticket);
    FaultSymbol::LookingUp { ticket }
}

fn format_fault_place(at: &FaultFrame, callers: &[FaultFrame]) -> String {
    let Some(symbol) = &at.symbol else {
        return format_call_chain(at.pc, callers.iter().map(|caller| caller.pc));
    };
    let first_app_caller = callers
        .iter()
        .find(|caller| (caller.symbol.as_ref()).is_none_or(|symbol| !symbol.is_runtime()));
    match first_app_caller {
        Some(caller) if symbol.is_runtime() => {
            format!(
                "{}, called from {}",
                format_call_chain(at.pc, iter::empty()),
                caller.format()
            )
        }
        _ => format!("pc {}", at.format()),
    }
}

fn format_call_chain(pc: u32, callers: impl Iterator<Item = u32>) -> String {
    callers.fold(format!("pc {}", format_address(pc)), |chain, caller| {
        format!("{chain} < {}", format_address(caller))
    })
}

// Truncated SHA-256 hex digest identifying an app for the taskbar and `settings.cfg`.
fn format_app_hash(identity: &[u8]) -> String {
    let hash = Sha256::digest(identity);
    hash[..APP_HASH_BYTES]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

fn format_address(pc: u32) -> String {
    format!("0x{pc:08x}")
}

// @SECURITY The name of a file reaches the title bar of the OS, the tab, its tooltip and DevTools, so it drops the characters
// a manifest title cannot hold, the BiDi overrides and the line breaks among them
fn format_file_title(path: &Path) -> Cow<'_, str> {
    let name = (path.file_name()).map_or(Cow::Borrowed(""), |name| name.to_string_lossy());
    let name = strip_image_extension(name);
    if !name.chars().any(is_forbidden_metadata_char) {
        return name;
    }
    Cow::Owned(name.chars().filter(|&ch| !is_forbidden_metadata_char(ch)).collect())
}

fn strip_image_extension(name: Cow<'_, str>) -> Cow<'_, str> {
    match name {
        Cow::Borrowed(name) => Cow::Borrowed(name.strip_suffix(NAK_FILE_SUFFIX).unwrap_or(name)),
        Cow::Owned(name) => Cow::Owned(name.strip_suffix(NAK_FILE_SUFFIX).unwrap_or(&name).to_owned()),
    }
}

fn record_host_frame(timings: &mut FrameTimings, started: Instant) {
    timings.guest_us = calculate_elapsed_us(started);
    timings.guest_instructions = 0;
    timings.pass0_us = 0.0;
}

// The bytes the two texts share at the start and the end decide the splice, the start backed and the end moved forward to
// character boundaries. A field of one line whose Pass 0 dropped line breaks gets the whole text, because the length of its
// guest buffer is not the length of its text then. An insertion past `max_inserted` goes in part, and the field keeps the text
// the next Pass 0 shows.
fn build_text_splice(field: &mut FieldEdit, solver: &LayoutSolver, max_inserted: usize) -> Option<TextSplice> {
    if field.pending_flags == 0 {
        return None;
    }
    let input = solver.find_text_input(field.id)?;
    let old = solver.field_text(&input);
    let new = field.edit.text();
    let base_len = input.guest_len;
    let [start, old_end, new_end] = if field.pending_flags & FRAME_INPUT_TEXT_EDITED == 0 {
        [0; 3]
    } else if (old.len() as u32) < base_len {
        [0, base_len as usize, new.len()]
    } else {
        let shared = old.len().min(new.len());
        let mut prefix = (old.bytes().zip(new.bytes()))
            .take_while(|(old_byte, new_byte)| old_byte == new_byte)
            .count();
        while !old.is_char_boundary(prefix) {
            prefix -= 1;
        }
        let mut suffix = (old.bytes().rev().zip(new.bytes().rev()))
            .take(shared - prefix)
            .take_while(|(old_byte, new_byte)| old_byte == new_byte)
            .count();
        while !old.is_char_boundary(old.len() - suffix) {
            suffix -= 1;
        }
        [prefix, old.len() - suffix, new.len() - suffix]
    };
    let inserted = &new[start..new_end];
    let cut = inserted.floor_char_boundary(max_inserted);
    field.expected_text = (cut < inserted.len()).then(|| {
        let kept_after = if (old.len() as u32) < base_len {
            ""
        } else {
            &old[old_end..]
        };
        [&old[..start], &inserted[..cut], kept_after].concat()
    });
    Some(TextSplice {
        field_id: field.id,
        base_len,
        start: start as u32,
        removed: (old_end - start) as u32,
        inserted_len: cut as u32,
    })
}

// The gap runs from the end of a hot frame, since on the interpreter one frame that uses its whole budget can take longer
// than the gap, and an app that hangs would then restart the count with every frame
// @INVARIANT The throttle counts only frames driven by an event, so the opening frame of a load, a Reload or an engine
// switch clears the count, however hot it is
fn update_after_render(
    state: &ViewState,
    result: Result<u32, GuestFault>,
    is_opening: bool,
    sent_at_us: u64,
    ended_at_us: u64,
) -> ViewState {
    match (state, result) {
        (_, Err(fault)) => ViewState::Failed(ViewError::Guest(fault)),
        (ViewState::Running { .. }, Ok(instructions)) if is_opening || instructions < HOT_FRAME_INSTRUCTIONS => {
            ViewState::Running { hot_frames: None }
        }
        (ViewState::Running { hot_frames }, Ok(_)) => {
            let before = hot_frames.filter(|hot| sent_at_us.saturating_sub(hot.ended_at_us) <= HOT_FRAME_GAP_US);
            let count = before.map_or(0, |hot| hot.count) + 1;
            if count >= HOT_FRAMES_BEFORE_THROTTLE {
                return ViewState::Throttled;
            }
            ViewState::Running {
                hot_frames: Some(HotFrames { count, ended_at_us }),
            }
        }
        (state, Ok(_)) => state.clone(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
