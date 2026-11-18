//! Lifecycle, render job handoff, and solve cache for a single pane.
//! Owns a guest instance, remote load ticket, or host page, lends the guest out in `RenderJob` values and swaps validated snapshots into its solver on adoption, throttles runaway guests, and caches solved `GpuPrimitive` slices across idle frames and places their pictures into the atlas of each frame.
#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::fs::File;
use std::io::{self, Read};
use std::mem;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant};

use crate::atlas::{Atlas, BakedAtlas};
use crate::fetch::{
    FetchedBody, LoadError, LoadResult, LoadTimings, RemoteAddress, WakeProxy, is_nak_address,
    spawn_fetch, spawn_symbol_fetch,
};
use crate::layout::{
    CapturedFrame, CaretTarget, ClipRect, FocusedField, LayoutError, LayoutSolveResult,
    LayoutSolver, TextSelection,
};
use crate::pages::{ABOUT_SCHEME, HostPage, build_status_page};
use crate::sandbox::{GuestFault, NakInstance, RenderFuel, SandboxTrap, verify_nak};
use crate::scroll::Glide;
use crate::settings::SettingsState;
use crate::symbols::{FaultLookup, find_fault_symbol, read_fault_symbol};
use crate::text_edit::{TextEdit, TextUnit};
use nak_abi::{
    FRAME_HOVER_IDS, FRAME_INPUT_TEXT_EDITED, FRAME_OUTPUT_HOVER_WAKE, FRAME_OUTPUT_REQUEST_REDRAW,
    FRAME_OUTPUT_WANTS_CAPTURE, FrameContext, GpuPrimitive, MAX_IMAGE_BYTES, NAK_FILE_SUFFIX,
    NakHeader, WireRequest, WireResponse,
};
use nak_ui::Tone;

pub const SLOW_REDRAW_JOBS: u8 = 32;
const HOT_FRAMES_BEFORE_THROTTLE: u32 = 3;
const SCROLL_THUMB_MIN_PX: i32 = 32;
const PAGE_STEP_EIGHTHS: i32 = 7;
const GLIDE_JUMP_PANES: i32 = 2;
const KEPT_SOLVE_IDLE_FRAMES: u32 = 2;
const COPY_IDLE_FRAMES: u32 = 3;
const BACK_UNDER_DEADLINE_RATIO: f64 = 0.75;
const AVERAGED_JOBS: f64 = 8.0;
const LOADING_STATUS: &str = "Loading";
const NOT_LOADED_STATUS: &str = "Not loaded";
const VERIFIED_STATUS: &str = "Verified";
static NEXT_TICKET: AtomicU64 = AtomicU64::new(1);

#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default, PartialEq)]
pub struct FrameTimings {
    pub guest_fuel         : RenderFuel,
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
    pub atlas_used_bytes   : usize,
    pub atlas_slot_bytes   : usize,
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

pub(crate) const fn calculate_hot_frame_instructions(instruction_limit: u32) -> u32 {
    9 * (instruction_limit / 10)
}

pub struct Banner {
    pub tone: Tone,
    pub text: String,
}

#[derive(Copy, Clone, Debug, PartialEq)]
pub struct ScrollThumb {
    pub offset: i32,
    pub length: i32,
}

#[derive(Default)]
pub struct InputState {
    pub scroll_y: i32,
    pub scroll_remainder: f64,
    pub glide: Glide,
    /// The hover the guest was last rendered with, `FrameContext::hover_ids` of that frame.
    pub hover_ids: [u64; FRAME_HOVER_IDS],
    pub input_flags: u32,
    pub buttons: u32,
    pub focused_field: u64,
    pub selection: Option<TextSelection>,
    pub field_edit: Option<FieldEdit>,
    pub pending_click: Option<u64>,
    pub pressed_id: u64,
}

pub struct FieldEdit {
    pub id: u64,
    pub edit: TextEdit,
    pub pending_flags: u32,
}

#[derive(Copy, Clone, PartialEq)]
pub enum BarReveal {
    None,
    Pending,
    Until(Instant),
}

#[rustfmt::skip]
pub struct View {
    pub input              : InputState,
    pub bar_reveal         : BarReveal,
    source                 : ViewSource,
    solver                 : LayoutSolver,
    state                  : ViewState,
    has_unsolved_frame     : bool,
    slow_jobs              : u8,
    avg_job_us             : f64,
    content_h              : i32,
    view_h                 : i32,
    solved_hot_index       : Option<u32>,
    solve_cache            : SolveCache,
}

impl View {
    pub fn new(
        address: GuestAddress,
        image: Vec<u8>,
        instance: NakInstance,
        verify_us: f64,
        timings: Option<LoadTimings>,
    ) -> Self {
        Self::from_source(ViewSource::Guest(Guest {
            uses_jit: instance.uses_jit(),
            has_native_code: instance.has_native_code(),
            instance: InstanceState::Ready {
                instance: Box::new(instance),
                spare_frame: CapturedFrame::default(),
            },
            image,
            address,
            fault_symbol: FaultSymbol::Unresolved,
            verify_us,
            timings,
        }))
    }

    pub fn from_page(page: HostPage) -> Self {
        Self::from_source(ViewSource::Page(page))
    }

    pub fn open(
        text: &str,
        load_sender: &Sender<LoadResult>,
        wake: &WakeProxy,
    ) -> Result<Self, String> {
        let text = text.trim();
        let is_page = text
            .get(..ABOUT_SCHEME.len())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case(ABOUT_SCHEME));
        if is_page {
            return HostPage::find(text).map(Self::from_page);
        }
        match GuestAddress::parse(text)? {
            GuestAddress::File(path) => Self::open_file(&path),
            GuestAddress::Remote(remote) => Ok(Self::open_remote(remote, load_sender, wake)),
        }
    }

    pub fn open_file(path: &Path) -> Result<Self, String> {
        Self::load_file(path).map_err(|error| format!("{}: {error}", path.display()))
    }

    pub fn open_remote(
        remote: RemoteAddress,
        load_sender: &Sender<LoadResult>,
        wake: &WakeProxy,
    ) -> Self {
        let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        spawn_fetch(
            remote.clone(),
            ticket,
            load_sender.clone(),
            Arc::clone(wake),
        );
        let mut view = Self::from_source(ViewSource::Remote(remote));
        view.state = ViewState::Loading {
            ticket,
            previous_pubkey: None,
        };
        view
    }

    pub fn clone_fresh(
        &self,
        load_sender: &Sender<LoadResult>,
        wake: &WakeProxy,
    ) -> Result<Self, String> {
        match &self.source {
            ViewSource::Page(page) => Ok(Self::from_page(*page)),
            ViewSource::Remote(remote)
            | ViewSource::Guest(Guest {
                address: GuestAddress::Remote(remote),
                ..
            }) => Ok(Self::open_remote(remote.clone(), load_sender, wake)),
            ViewSource::Guest(Guest {
                address: GuestAddress::File(path),
                ..
            }) => Self::open_file(path),
        }
    }

    pub fn get_title(&self) -> Cow<'_, str> {
        match &self.source {
            ViewSource::Guest(guest) => strip_image_extension(guest.address.get_title()),
            ViewSource::Remote(remote) => strip_image_extension(Cow::Borrowed(remote.get_name())),
            ViewSource::Page(page) => Cow::Borrowed(page.get_title()),
        }
    }

    pub fn get_address(&self) -> Cow<'_, str> {
        match &self.source {
            ViewSource::Guest(guest) => guest.address.format(),
            ViewSource::Remote(remote) => Cow::Owned(remote.to_string()),
            ViewSource::Page(page) => Cow::Borrowed(page.get_address()),
        }
    }

    pub fn get_guest(&self) -> Option<&Guest> {
        match &self.source {
            ViewSource::Guest(guest) => Some(guest),
            ViewSource::Remote(_) | ViewSource::Page(_) => None,
        }
    }

    pub fn is_home_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(HostPage::Home))
    }

    pub fn is_settings_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(HostPage::Settings))
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, ViewState::Running { .. })
    }

    pub fn has_unsolved_frame(&self) -> bool {
        self.has_unsolved_frame
    }

    pub fn renders_past_deadline(&self) -> bool {
        self.slow_jobs > 0
    }

    pub fn get_avg_job_us(&self) -> f64 {
        self.avg_job_us
    }

    pub fn is_animating(&self) -> bool {
        self.is_redraw_due(u64::MAX)
    }

    pub fn requests_every_frame(&self) -> bool {
        self.is_running() && self.solver.get_output_flags() & FRAME_OUTPUT_REQUEST_REDRAW != 0
    }

    pub fn is_redraw_due(&self, clock_us: u64) -> bool {
        let redraw_at_us = self.solver.get_redraw_at_us();
        self.is_running()
            && (self.solver.get_output_flags() & FRAME_OUTPUT_REQUEST_REDRAW != 0
                || (1..=clock_us).contains(&redraw_at_us))
    }

    pub fn wants_capture(&self) -> bool {
        self.is_running() && self.solver.get_output_flags() & FRAME_OUTPUT_WANTS_CAPTURE != 0
    }

    /// Whether the last frame of the guest read a hover, so a change of the element under the pointer renders it again.
    pub fn wants_hover_wake(&self) -> bool {
        self.is_running() && self.solver.get_output_flags() & FRAME_OUTPUT_HOVER_WAKE != 0
    }

    pub fn is_loading(&self) -> bool {
        matches!(self.state, ViewState::Loading { .. })
    }

    pub fn holds_job(&self, ticket: u64) -> bool {
        matches!(
            self.get_instance_state(),
            Some(InstanceState::InFlight { ticket: held, .. }) if *held == ticket
        )
    }

    pub fn is_in_flight(&self) -> bool {
        matches!(
            self.get_instance_state(),
            Some(InstanceState::InFlight { .. })
        )
    }

    pub fn is_opening(&self) -> bool {
        matches!(
            self.get_instance_state(),
            Some(InstanceState::InFlight {
                is_opening: true,
                ..
            })
        )
    }

    pub fn has_returned_job(&self) -> bool {
        matches!(
            self.get_instance_state(),
            Some(InstanceState::InFlight {
                returned: Some(_),
                ..
            })
        )
    }

    pub fn holds_load_ticket(&self, ticket: u64) -> bool {
        matches!(self.state, ViewState::Loading { ticket: loading, .. } if loading == ticket)
            || matches!(
                &self.source,
                ViewSource::Guest(guest) if guest.fault_symbol == FaultSymbol::LookingUp { ticket }
            )
    }

    pub fn needs_opening_frame(&self) -> bool {
        let has_stopped_guest = matches!(self.source, ViewSource::Guest(_)) && !self.is_running();
        self.solver.elements().is_empty() && !has_stopped_guest
    }

    pub fn count_elements(&self) -> usize {
        self.solver.elements().len()
    }

    pub fn hit_test(&self, mouse_x: i32, mouse_y: i32) -> u64 {
        self.solver.hit_test(mouse_x, mouse_y)
    }

    pub fn find_hot_index(&self, mouse_x: i32, mouse_y: i32) -> Option<u32> {
        let hot_index = self.solver.find_hot_index(mouse_x, mouse_y);
        hot_index.map(|index| index as u32)
    }

    pub fn find_hover_ids(&self, mouse_x: i32, mouse_y: i32) -> [u64; FRAME_HOVER_IDS] {
        self.solver.find_hover_ids(mouse_x, mouse_y)
    }

    /// The hot element of the last solve, the one the pane is painted with.
    pub fn get_solved_hot_index(&self) -> Option<u32> {
        self.solved_hot_index
    }

    pub fn get_solver(&self) -> &LayoutSolver {
        &self.solver
    }

    pub fn has_unsent_field_input(&self) -> bool {
        let field = self.input.field_edit.as_ref();
        self.is_running()
            && (field.map_or(0, |field| field.id) != self.input.focused_field
                || field.is_some_and(|field| field.pending_flags != 0))
    }

    /// Gives the focus to the text input `id` of the last frame with all of its text selected, and takes it away when the frame has no such field or the View is not running.
    pub fn focus_field(&mut self, id: u64) {
        let is_running = self.is_running();
        let solver = &self.solver;
        let input = solver.find_text_input(id).filter(|_| is_running);
        self.input.field_edit = input.map(|input| {
            let text = solver.get_element_text(input.index);
            FieldEdit {
                id,
                edit: TextEdit::new(text, input.capacity as usize, input.is_multiline),
                pending_flags: 0,
            }
        });
    }

    /// Moves the caret of the field with focus `step` lines, at `x` inside the line, at the x it kept, or at the x of the caret.
    pub fn move_field_caret(
        &mut self,
        step: isize,
        x: Option<i32>,
        extends_selection: bool,
    ) -> bool {
        let Some(FieldEdit { id, edit, .. }) = &mut self.input.field_edit else {
            return false;
        };
        let x = x.or(edit.get_desired_x());
        let caret = edit.get_caret();
        let target = self
            .solver
            .find_field_byte(*id, caret, step, x, &BakedAtlas);
        let Some(CaretTarget { byte, x }) = target else {
            return false;
        };
        let desired_x = (step != 0).then_some(x);
        edit.place_caret_on_line(byte, desired_x, extends_selection);
        true
    }

    /// Scrolls the text area with focus under the pointer while its lines can move that way, and the page otherwise, at once and with the distance its glide had left.
    pub fn scroll_by_wheel(&mut self, delta_px: i32, mouse_x: i32, mouse_y: i32) -> bool {
        let max_scroll = self.solver.get_field_max_scroll();
        if let Some(field) = self.find_wheel_field(mouse_x, mouse_y) {
            let pending_px = field.edit.finish_glide();
            if field
                .edit
                .scroll_by(delta_px.saturating_add(pending_px), max_scroll)
            {
                return true;
            }
        }
        let pending_px = self.input.glide.finish();
        self.scroll_by(delta_px.saturating_add(pending_px))
    }

    pub fn glide_by_wheel(&mut self, delta_px: i32, mouse_x: i32, mouse_y: i32) -> bool {
        let max_scroll = self.solver.get_field_max_scroll();
        let field = self.find_wheel_field(mouse_x, mouse_y);
        field.is_some_and(|field| field.edit.glide_by(delta_px, max_scroll))
            || self.glide_by(delta_px)
    }

    pub fn scroll_field_by(&mut self, delta_px: i32) -> bool {
        let max_scroll = self.solver.get_field_max_scroll();
        let field = self.input.field_edit.as_mut();
        field.is_some_and(|field| field.edit.scroll_by(delta_px, max_scroll))
    }

    pub fn has_field_scroll_room(&self, speed: f64) -> bool {
        let scroll = self.solver.get_field_scroll();
        let max_scroll = self.solver.get_field_max_scroll();
        (0..2).any(|axis| {
            (speed < 0.0 && scroll[axis] > 0) || (speed > 0.0 && scroll[axis] < max_scroll[axis])
        })
    }

    pub fn calculate_field_overshoot(&self, mouse_x: i32, mouse_y: i32) -> i32 {
        let solver = &self.solver;
        let field = self.input.field_edit.as_ref();
        let input = field
            .and_then(|field| solver.find_text_input(field.id))
            .filter(|input| input.index < solver.count_solved_nodes());
        input.map_or(0, |input| {
            let clip = solver.get_node_clip(input.index);
            let [at, min, max] = if input.is_multiline {
                [mouse_y, clip.min_y, clip.max_y]
            } else {
                [mouse_x, clip.min_x, clip.max_x]
            };
            (at - (max - 1)).max(0) - (min - at).max(0)
        })
    }

    pub fn place_field_caret(
        &mut self,
        mouse_x: i32,
        mouse_y: i32,
        pressed_unit: Option<TextUnit>,
    ) -> bool {
        let is_past_edge = self.calculate_field_overshoot(mouse_x, mouse_y) != 0;
        let Some(field) = &mut self.input.field_edit else {
            return false;
        };
        let unit = pressed_unit.unwrap_or(field.edit.get_selection_unit());
        let picks_glyph_cell = unit != TextUnit::Char;
        let byte = self.solver.hit_test_input_byte(
            field.id,
            mouse_x,
            mouse_y,
            picks_glyph_cell,
            &BakedAtlas,
        );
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
        let guest = match &mut self.source {
            ViewSource::Guest(guest) => guest,
            ViewSource::Page(_) => {
                self.build_page(settings);
                record_host_frame(timings, started);
                return None;
            }
            ViewSource::Remote(remote) => {
                let address = remote.format_without_key();
                let status = if matches!(self.state, ViewState::Loading { .. }) {
                    LOADING_STATUS
                } else {
                    NOT_LOADED_STATUS
                };
                self.has_unsolved_frame = true;
                self.solve_cache.forget();
                let mut ui = self
                    .solver
                    .begin_host_frame(context.hot_id, context.clicked_id);
                build_status_page(&mut ui, &address, status);
                record_host_frame(timings, started);
                return None;
            }
        };
        let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
        let InstanceState::Ready {
            mut instance,
            spare_frame,
        } = mem::replace(
            &mut guest.instance,
            InstanceState::InFlight {
                ticket,
                is_opening,
                returned: None,
            },
        )
        else {
            unreachable!("a View hands out one job at a time");
        };
        if let Some(field) = &mut self.input.field_edit {
            if field.pending_flags & FRAME_INPUT_TEXT_EDITED != 0
                && let Some(input) = self.solver.find_text_input(field.id)
            {
                instance.write_text_input(input.address, field.edit.get_text());
            }
            context.focused_field = field.id;
            context.input_flags |= mem::take(&mut field.pending_flags);
        }
        self.input.focused_field = context.focused_field;
        Some(RenderJob {
            ticket,
            instance,
            context,
            frame: spare_frame,
            result: Ok(RenderFuel::default()),
            pass0: Ok(()),
            guest_us: 0.0,
            pass0_us: 0.0,
        })
    }

    pub fn build_page(&mut self, settings: &SettingsState) {
        let ViewSource::Page(page) = self.source else {
            return;
        };
        self.has_unsolved_frame = true;
        self.solve_cache.forget();
        let mut ui = self.solver.begin_host_frame(0, 0);
        page.build(&mut ui, settings);
    }

    // @PERF A job run on the main thread takes the frame the solver read last, so Pass 0 writes a buffer still in cache, and a guest fault hands the frame back so the pane keeps it
    pub fn run_held_job(&mut self, mut job: RenderJob) -> RenderJob {
        self.solver.swap_frame(&mut job.frame);
        job.run();
        if job.result.is_err() {
            self.solver.swap_frame(&mut job.frame);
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

    pub fn adopt_render(
        &mut self,
        mut job: RenderJob,
        deadline: Option<Duration>,
        timings: &mut FrameTimings,
    ) {
        let is_opening = self.is_opening();
        self.has_unsolved_frame = true;
        self.solve_cache.forget();
        timings.guest_us = job.guest_us;
        timings.pass0_us = job.pass0_us;
        timings.guest_fuel = match job.result {
            Ok(fuel) => fuel,
            Err(GuestFault {
                trap: SandboxTrap::OutOfFuel { instruction_limit },
                ..
            }) => RenderFuel {
                instructions: instruction_limit,
                instruction_limit,
            },
            Err(_) => RenderFuel::default(),
        };
        self.state = update_after_render(&self.state, job.result);
        // @INVARIANT A failed Pass 0 leaves an empty pane behind the banner and a guest fault keeps the last frame, the same on the main thread and on a worker
        if job.result.is_ok() {
            self.solver.swap_frame(&mut job.frame);
            if let Err(error) = job.pass0 {
                self.state = ViewState::Failed(ViewError::Layout(error));
            }
        }
        // @INVARIANT The throttle counts only frames driven by an event, so the opening frame and a Reload never count toward it
        if is_opening && self.is_running() {
            self.state = ViewState::Running { hot_frames: 0 };
        }
        let render_us = job.guest_us + job.pass0_us;
        self.avg_job_us = if is_opening {
            render_us
        } else {
            self.avg_job_us + (render_us - self.avg_job_us) / AVERAGED_JOBS
        };
        let deadline_us = deadline
            .filter(|_| !is_opening)
            .map(|deadline| deadline.as_secs_f64() * 1e6);
        // @PERF A job past the deadline keeps an animating View slow for SLOW_REDRAW_JOBS jobs under three quarters of it and any other View for one, because a guest whose slow jobs come between cheap ones loses a frame of the screen each time it crosses back
        self.slow_jobs = match deadline_us {
            None => 0,
            Some(deadline_us) if render_us >= deadline_us => {
                if self.is_animating() {
                    SLOW_REDRAW_JOBS
                } else {
                    1
                }
            }
            Some(deadline_us) if render_us < deadline_us * BACK_UNDER_DEADLINE_RATIO => {
                self.slow_jobs.saturating_sub(1)
            }
            Some(_) => self.slow_jobs,
        };
        let ViewSource::Guest(guest) = &mut self.source else {
            unreachable!("only a guest View hands out a job");
        };
        guest.instance = InstanceState::Ready {
            instance: job.instance,
            spare_frame: job.frame,
        };
        self.sync_field_edit();
    }

    pub fn solve(
        &mut self,
        view_rect: ClipRect,
        mouse_x: i32,
        mouse_y: i32,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        // @INVARIANT A solve into an empty slice draws nothing, so the frame stays unsolved and a guest that asks for redraw waits until the frame is drawn
        if !out_primitives.is_empty() {
            self.has_unsolved_frame = false;
        }
        self.view_h = view_rect.max_y - view_rect.min_y;
        let field = self.input.field_edit.as_ref();
        let focused_field = field.map(|field| field.edit.to_focused_field(field.id));
        let has_preedit = field.is_some_and(|field| !field.edit.get_preedit().is_empty());
        if has_preedit {
            self.solve_cache.forget();
        }
        let hot_index = self.solver.find_hot_index(mouse_x, mouse_y);
        let hot_id = hot_index.map_or(0, |index| self.solver.elements()[index].id);
        let key = SolveKey {
            view_rect,
            scroll_y: self.input.scroll_y,
            selection: self.input.selection,
            focused_field,
            hot_index: hot_index.map(|index| index as u32),
            is_pressed: self.is_pressed(hot_id),
        };
        let pointer = [mouse_x, mouse_y];
        let idle_frames = self
            .solve_cache
            .count_idle_frames(key, out_primitives.len());
        let solved = if idle_frames >= COPY_IDLE_FRAMES {
            let cache = &mut self.solve_cache;
            out_primitives[..cache.primitives.len()].copy_from_slice(&cache.primitives);
            cache.idle_frames = COPY_IDLE_FRAMES;
            cache.result
        } else {
            let solved = if idle_frames == KEPT_SOLVE_IDLE_FRAMES {
                let mut kept = mem::take(&mut self.solve_cache.primitives);
                kept.resize(
                    self.solve_cache.result.emitted_primitives,
                    GpuPrimitive::default(),
                );
                let solved = self.run_solver(key, pointer, &mut kept);
                kept.truncate(solved.emitted_primitives);
                out_primitives[..kept.len()].copy_from_slice(&kept);
                self.solve_cache.primitives = kept;
                solved
            } else {
                self.run_solver(key, pointer, out_primitives)
            };
            // @INVARIANT A solve into an empty slice emits and counts no primitive, so its result is never kept
            let is_kept = !out_primitives.is_empty() && !has_preedit;
            self.solve_cache.record(key, solved, is_kept, idle_frames);
            let is_pressed = self.is_pressed(solved.hot_id);
            // @INVARIANT A solve that placed again found its hot element after the hit test of the key, so the kept key takes the hot index and the pressed bit this solve painted with
            if let Some(kept) = &mut self.solve_cache.key {
                kept.hot_index = solved.hot_index;
                kept.is_pressed = is_pressed;
            }
            solved
        };
        self.content_h = solved.content_h;
        self.solved_hot_index = solved.hot_index;
        self.clamp_scroll_y();
        if let Some(field) = &mut self.input.field_edit {
            field.edit.set_scroll(self.solver.get_field_scroll());
            // @PERF The kept key takes the scroll this solve settled on, so the next idle frame reuses the solve
            if let Some(kept) = &mut self.solve_cache.key {
                kept.focused_field = Some(field.edit.to_focused_field(field.id));
            }
        }
        solved
    }

    pub fn place_images(&self, atlas: &mut Atlas, out_primitives: &mut [GpuPrimitive]) -> usize {
        self.solver
            .place_images(out_primitives, |pixels| atlas.alloc_rgba_aligned(pixels))
    }

    pub fn scroll_by(&mut self, delta_px: i32) -> bool {
        let scroll_y = self.input.scroll_y;
        self.input.scroll_y = scroll_y.saturating_sub(delta_px);
        self.clamp_scroll_y();
        self.input.scroll_y != scroll_y
    }

    pub fn calculate_max_scroll_y(&self) -> i32 {
        (self.content_h - self.view_h).max(0)
    }

    pub fn calculate_scroll_thumb(&self) -> Option<ScrollThumb> {
        self.calculate_scroll_thumb_at(self.input.scroll_y)
    }

    pub fn drag_scroll_thumb(&mut self, start_scroll_y: i32, shift_px: i32) -> bool {
        let Some(thumb) = self.calculate_scroll_thumb() else {
            return false;
        };
        let track = i64::from(self.view_h - thumb.length);
        let range = i64::from(self.content_h - self.view_h);
        let target = i64::from(start_scroll_y) + i64::from(shift_px) * range / track;
        let scroll_y = self.input.scroll_y;
        self.input.scroll_y = target.clamp(0, range) as i32;
        self.input.glide = Glide::default();
        self.input.scroll_y != scroll_y
    }

    pub fn glide_by(&mut self, delta_px: i32) -> bool {
        let max_scroll_y = self.calculate_max_scroll_y();
        self.input
            .glide
            .add(delta_px, self.input.scroll_y, max_scroll_y)
    }

    /// Moves the page to `target_y`. A glide covers two pane heights at most and the page jumps over the rest at once.
    pub fn scroll_page_to(&mut self, target_y: i32, glides: bool) -> bool {
        let max_scroll_y = self.calculate_max_scroll_y();
        let target_y = target_y.clamp(0, max_scroll_y);
        let glide_px = if glides {
            GLIDE_JUMP_PANES * self.view_h
        } else {
            0
        };
        let scroll_y = self.input.scroll_y;
        self.input.scroll_y = scroll_y.clamp(
            target_y.saturating_sub(glide_px),
            target_y.saturating_add(glide_px),
        );
        self.input.glide = Glide::default();
        let input = &mut self.input;
        let has_glide = input
            .glide
            .add(input.scroll_y - target_y, input.scroll_y, max_scroll_y);
        input.scroll_y != scroll_y || has_glide
    }

    /// Moves the page one page step toward `pointer_y` on its scrollbar track, and returns false once the thumb at the destination of the page covers the pointer.
    pub fn step_track_page(&mut self, pointer_y: i32, glides: bool) -> bool {
        let destination_y = self.input.glide.calculate_destination(self.input.scroll_y);
        let destination_y = destination_y.clamp(0, self.calculate_max_scroll_y());
        let Some(thumb) = self.calculate_scroll_thumb_at(destination_y) else {
            return false;
        };
        let page_px = self.calculate_page_step_px();
        let delta_px = if pointer_y < thumb.offset {
            page_px
        } else if pointer_y >= thumb.offset + thumb.length {
            -page_px
        } else {
            return false;
        };
        if glides {
            self.glide_by(delta_px)
        } else {
            self.scroll_by(delta_px)
        }
    }

    pub fn step_glides(&mut self, elapsed: Duration) {
        let max_scroll_y = self.calculate_max_scroll_y();
        let input = &mut self.input;
        input.glide.step(elapsed, &mut input.scroll_y, max_scroll_y);
        let max_scroll = self.solver.get_field_max_scroll();
        if let Some(field) = &mut self.input.field_edit {
            field.edit.step_glide(elapsed, max_scroll);
        }
    }

    pub fn finish_glides(&mut self) {
        let pending_px = self.input.glide.finish();
        self.scroll_by(pending_px);
        let max_scroll = self.solver.get_field_max_scroll();
        if let Some(field) = &mut self.input.field_edit {
            let pending_px = field.edit.finish_glide();
            field.edit.scroll_by(pending_px, max_scroll);
        }
    }

    pub fn has_glide(&self) -> bool {
        let field = self.input.field_edit.as_ref();
        self.input.glide.is_active() || field.is_some_and(|field| field.edit.has_glide())
    }

    pub fn calculate_page_step_px(&self) -> i32 {
        self.view_h * PAGE_STEP_EIGHTHS / 8
    }

    pub fn reload(&mut self, load_sender: &Sender<LoadResult>, wake: &WakeProxy) -> bool {
        let previous_pubkey = self.get_guest().map(|guest| guest.read_header().pubkey);
        let remote = match &self.source {
            ViewSource::Page(_) => return false,
            ViewSource::Remote(remote) => remote.clone(),
            ViewSource::Guest(guest) => match &guest.address {
                GuestAddress::Remote(remote) => remote.clone(),
                GuestAddress::File(path) => {
                    let path = path.clone();
                    return self.reload_file(&path);
                }
            },
        };
        *self = Self::open_remote(remote, load_sender, wake);
        if let ViewState::Loading {
            previous_pubkey: kept,
            ..
        } = &mut self.state
        {
            *kept = previous_pubkey;
        }
        true
    }

    pub fn finish_load(&mut self, outcome: Result<FetchedBody, LoadError>) {
        let ViewSource::Remote(remote) = &self.source else {
            return;
        };
        let remote = remote.clone();
        let previous_pubkey = match self.state {
            ViewState::Loading {
                previous_pubkey, ..
            } => previous_pubkey,
            _ => None,
        };
        let loaded = outcome.and_then(|fetched| {
            let created = create_instance(&fetched.body, remote.get_key())?;
            let pubkey = read_header(&fetched.body).pubkey;
            let mut view = Self::new(
                GuestAddress::Remote(remote),
                fetched.body,
                created.instance,
                created.verify_us,
                Some(fetched.timings),
            );
            if previous_pubkey != Some(pubkey) {
                view.bar_reveal = BarReveal::Pending;
            }
            Ok(view)
        });
        match loaded {
            Ok(view) => *self = view,
            Err(error) => {
                self.input = InputState::default();
                self.solver.clear();
                self.solve_cache.forget();
                self.state = ViewState::Failed(ViewError::Load(error));
            }
        }
    }

    pub fn request_symbol_table(&mut self, load_sender: &Sender<LoadResult>, wake: &WakeProxy) {
        if let ViewSource::Guest(guest) = &mut self.source
            && guest.fault_symbol == FaultSymbol::Unresolved
            && let GuestAddress::Remote(remote) = &guest.address
        {
            guest.fault_symbol = start_symbol_fetch(remote, load_sender, wake);
        }
    }

    pub fn request_fault_symbol(&mut self, load_sender: &Sender<LoadResult>, wake: &WakeProxy) {
        let Some(lookup) = self.find_fault_lookup() else {
            return;
        };
        let ViewSource::Guest(guest) = &mut self.source else {
            return;
        };
        guest.fault_symbol = match (&guest.fault_symbol, &guest.address) {
            (FaultSymbol::Fetched(table), _) => {
                FaultSymbol::from(find_fault_symbol(table, &lookup))
            }
            (FaultSymbol::Unresolved, GuestAddress::File(path)) => {
                FaultSymbol::from(read_fault_symbol(path, &lookup))
            }
            (FaultSymbol::Unresolved, GuestAddress::Remote(remote)) => {
                start_symbol_fetch(remote, load_sender, wake)
            }
            _ => return,
        };
    }

    pub fn finish_symbol_table(&mut self, table: Option<Vec<u8>>) {
        let lookup = self.find_fault_lookup();
        if let ViewSource::Guest(guest) = &mut self.source
            && matches!(guest.fault_symbol, FaultSymbol::LookingUp { .. })
        {
            guest.fault_symbol = match (table, lookup) {
                (Some(table), Some(lookup)) => {
                    FaultSymbol::from(find_fault_symbol(&table, &lookup))
                }
                (Some(table), None) => FaultSymbol::Fetched(table),
                (None, _) => FaultSymbol::Missing,
            };
        }
    }

    pub fn resume(&mut self) {
        if self.state == ViewState::Throttled {
            self.state = ViewState::Running { hot_frames: 0 };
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
            (ViewSource::Remote(_), ViewState::Loading { .. }) => {
                Some(Cow::Borrowed(LOADING_STATUS))
            }
            (ViewSource::Remote(_), ViewState::Failed(ViewError::Load(error))) => {
                Some(Cow::Owned(error.to_string()))
            }
            _ => None,
        }
    }

    pub fn get_banner(&self) -> Option<Banner> {
        let text = match &self.state {
            ViewState::Running { .. } | ViewState::Loading { .. } => return None,
            ViewState::Throttled => format!(
                "the guest is unresponsive, {HOT_FRAMES_BEFORE_THROTTLE} frames in a row used over 90 % of its instruction budget"
            ),
            ViewState::Failed(ViewError::Guest(fault)) => {
                let stop = format!(
                    "the guest stopped with {} at {}",
                    fault.trap,
                    self.format_location(fault.pc)
                );
                match fault.trap {
                    SandboxTrap::OutOfFuel { instruction_limit } => {
                        format!("{stop}, one render() ran past {instruction_limit} instructions")
                    }
                    _ => stop,
                }
            }
            ViewState::Failed(ViewError::Layout(error)) => {
                format!("the guest frame fails layout with {error:?}")
            }
            ViewState::Failed(ViewError::Load(error)) => error.to_string(),
        };
        let tone = if self.state == ViewState::Throttled {
            Tone::Warning
        } else {
            Tone::Danger
        };
        Some(Banner { tone, text })
    }

    fn from_source(source: ViewSource) -> Self {
        Self {
            input: InputState::default(),
            bar_reveal: BarReveal::None,
            source,
            solver: LayoutSolver::new(),
            state: ViewState::Running { hot_frames: 0 },
            has_unsolved_frame: false,
            slow_jobs: 0,
            avg_job_us: 0.0,
            content_h: 0,
            view_h: 0,
            solved_hot_index: None,
            solve_cache: SolveCache::default(),
        }
    }

    fn load_file(path: &Path) -> Result<Self, LoadError> {
        let image = read_image_file(path)?;
        let created = create_instance(&image, None)?;
        Ok(Self::new(
            GuestAddress::File(path.to_path_buf()),
            image,
            created.instance,
            created.verify_us,
            None,
        ))
    }

    fn reload_file(&mut self, path: &Path) -> bool {
        self.input = InputState::default();
        match Self::load_file(path) {
            Ok(view) => {
                *self = view;
                true
            }
            Err(error) => {
                // @INVARIANT A failed reload drops the instance of the old guest, so a job of it that comes back finds no View and is dropped as after a close
                if let ViewSource::Guest(guest) = &mut self.source {
                    guest.instance = InstanceState::Dropped;
                }
                self.state = ViewState::Failed(ViewError::Load(error));
                false
            }
        }
    }

    fn run_solver(
        &mut self,
        key: SolveKey,
        [mouse_x, mouse_y]: [i32; 2],
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        if let Some(field) = &self.input.field_edit {
            self.solver.set_preedit(field.edit.get_preedit());
        }
        self.solver.solve(
            key.view_rect,
            key.scroll_y,
            mouse_x,
            mouse_y,
            self.input.pressed_id,
            key.selection,
            key.focused_field,
            &BakedAtlas,
            out_primitives,
        )
    }

    fn is_pressed(&self, hot_id: u64) -> bool {
        self.input.pressed_id != 0 && hot_id == self.input.pressed_id
    }

    // @INVARIANT A View that stopped running and a field the guest dropped from its frame lose the focus, and a text the guest wrote into its buffer replaces the copy
    // @SECURITY A text typed after the job left stays, cut to the capacity of the new frame, so the next dispatch never writes past the buffer that frame checked
    fn sync_field_edit(&mut self) {
        let is_running = self.is_running();
        let solver = &self.solver;
        let field = self.input.field_edit.take().filter(|_| is_running);
        self.input.field_edit = field.and_then(|mut field| {
            let input = solver.find_text_input(field.id)?;
            let text = solver.get_element_text(input.index);
            let keeps_text = field.pending_flags & FRAME_INPUT_TEXT_EDITED != 0;
            let capacity = input.capacity as usize;
            field
                .edit
                .sync(text, capacity, input.is_multiline, keeps_text);
            Some(field)
        });
    }

    fn get_instance_state(&self) -> Option<&InstanceState> {
        self.get_guest().map(|guest| &guest.instance)
    }

    fn clamp_scroll_y(&mut self) {
        self.input.scroll_y = self.input.scroll_y.clamp(0, self.calculate_max_scroll_y());
    }

    fn find_wheel_field(&mut self, mouse_x: i32, mouse_y: i32) -> Option<&mut FieldEdit> {
        let hot_id = self.solver.hit_test(mouse_x, mouse_y);
        let field = self.input.field_edit.as_mut();
        field.filter(|field| field.id == hot_id && field.edit.is_multiline())
    }

    fn calculate_scroll_thumb_at(&self, scroll_y: i32) -> Option<ScrollThumb> {
        if self.content_h <= self.view_h || self.view_h <= SCROLL_THUMB_MIN_PX {
            return None;
        }
        let view_h = i64::from(self.view_h);
        let content_h = i64::from(self.content_h);
        let length = (view_h * view_h / content_h).max(i64::from(SCROLL_THUMB_MIN_PX));
        let offset = i64::from(scroll_y) * (view_h - length) / (content_h - view_h);
        Some(ScrollThumb {
            offset: offset as i32,
            length: length as i32,
        })
    }

    fn find_fault_lookup(&self) -> Option<FaultLookup> {
        let (ViewSource::Guest(guest), ViewState::Failed(ViewError::Guest(fault))) =
            (&self.source, &self.state)
        else {
            return None;
        };
        Some(FaultLookup {
            signature: guest.read_header().signature,
            pc: fault.pc,
        })
    }

    fn format_location(&self, pc: u32) -> String {
        match &self.source {
            ViewSource::Guest(Guest {
                fault_symbol: FaultSymbol::Found(symbol),
                ..
            }) => format!("pc 0x{pc:08x} ({symbol})"),
            _ => format!("pc 0x{pc:08x}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GuestAddress {
    File(PathBuf),
    Remote(RemoteAddress),
}

impl GuestAddress {
    pub fn parse(text: &str) -> Result<Self, String> {
        if is_nak_address(text) {
            return RemoteAddress::parse(text).map(Self::Remote);
        }
        let mut path = text.to_owned();
        if !path.ends_with(NAK_FILE_SUFFIX) {
            path.push_str(NAK_FILE_SUFFIX);
        }
        Ok(Self::File(PathBuf::from(path)))
    }

    fn format(&self) -> Cow<'_, str> {
        match self {
            Self::File(path) => path.to_string_lossy(),
            Self::Remote(remote) => Cow::Owned(remote.to_string()),
        }
    }

    fn get_title(&self) -> Cow<'_, str> {
        match self {
            Self::File(path) => path
                .file_name()
                .map_or(Cow::Borrowed(""), |name| name.to_string_lossy()),
            Self::Remote(remote) => Cow::Borrowed(remote.get_name()),
        }
    }
}

pub struct Guest {
    instance: InstanceState,
    image: Vec<u8>,
    address: GuestAddress,
    fault_symbol: FaultSymbol,
    verify_us: f64,
    timings: Option<LoadTimings>,
    uses_jit: bool,
    has_native_code: bool,
}

impl Guest {
    pub fn read_header(&self) -> NakHeader {
        read_header(&self.image)
    }

    pub fn get_image_len(&self) -> usize {
        self.image.len()
    }

    pub fn get_verify_us(&self) -> f64 {
        self.verify_us
    }

    pub fn get_timings(&self) -> Option<LoadTimings> {
        self.timings
    }

    pub fn format_address_without_key(&self) -> Cow<'_, str> {
        match &self.address {
            GuestAddress::File(path) => path.to_string_lossy(),
            GuestAddress::Remote(remote) => Cow::Owned(remote.format_without_key()),
        }
    }

    pub fn pick_key_tone(&self) -> Tone {
        if self.is_verified_by_link() {
            Tone::Success
        } else {
            Tone::Neutral
        }
    }

    pub fn format_key_status(&self) -> Option<Cow<'static, str>> {
        if !self.is_remote() {
            return None;
        }
        if self.is_verified_by_link() {
            return Some(Cow::Borrowed(VERIFIED_STATUS));
        }
        let pubkey = self.read_header().pubkey;
        Some(Cow::Owned(format!(
            "Key {:02x}{:02x}..{:02x}",
            pubkey[0],
            pubkey[1],
            pubkey[pubkey.len() - 1]
        )))
    }

    pub fn calculate_tx_bytes(&self) -> Option<usize> {
        match &self.address {
            GuestAddress::File(_) => None,
            GuestAddress::Remote(remote) => {
                Some(size_of::<WireRequest>() + remote.get_name().len())
            }
        }
    }

    pub fn calculate_rx_bytes(&self) -> Option<usize> {
        match self.address {
            GuestAddress::File(_) => None,
            GuestAddress::Remote(_) => Some(size_of::<WireResponse>() + self.image.len()),
        }
    }

    pub fn is_remote(&self) -> bool {
        matches!(self.address, GuestAddress::Remote(_))
    }

    pub fn is_verified_by_link(&self) -> bool {
        matches!(&self.address, GuestAddress::Remote(remote) if remote.get_key().is_some())
    }

    pub fn uses_jit(&self) -> bool {
        self.uses_jit
    }

    pub fn has_native_code(&self) -> bool {
        self.has_native_code
    }
}

pub struct RenderJob {
    ticket: u64,
    instance: Box<NakInstance>,
    context: FrameContext,
    frame: CapturedFrame,
    result: Result<RenderFuel, GuestFault>,
    pass0: Result<(), LayoutError>,
    guest_us: f64,
    pass0_us: f64,
}

impl RenderJob {
    pub fn get_ticket(&self) -> u64 {
        self.ticket
    }

    pub fn run(&mut self) {
        let started = Instant::now();
        self.result = self.instance.run_render(self.context);
        self.guest_us = calculate_elapsed_us(started);
        if self.result.is_ok() {
            let pass0_started = Instant::now();
            self.pass0 = self.frame.capture_and_validate_pass0(&self.instance.view());
            self.pass0_us = calculate_elapsed_us(pass0_started);
        }
    }
}

struct CreatedInstance {
    instance: NakInstance,
    verify_us: f64,
}

fn create_instance(image: &[u8], key: Option<&[u8; 32]>) -> Result<CreatedInstance, LoadError> {
    let verify_started = Instant::now();
    let verified = verify_nak(image).map_err(LoadError::Verify)?;
    let verify_us = calculate_elapsed_us(verify_started);
    if key.is_some_and(|key| *key != read_header(image).pubkey) {
        return Err(LoadError::KeyMismatch);
    }
    let instance =
        NakInstance::new(&verified).map_err(|error| LoadError::Sandbox(error.to_string()))?;
    Ok(CreatedInstance {
        instance,
        verify_us,
    })
}

#[derive(Copy, Clone, PartialEq)]
struct SolveKey {
    view_rect: ClipRect,
    scroll_y: i32,
    selection: Option<TextSelection>,
    focused_field: Option<FocusedField>,
    hot_index: Option<u32>,
    is_pressed: bool,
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

    fn record(
        &mut self,
        key: SolveKey,
        solved: LayoutSolveResult,
        is_kept: bool,
        idle_frames: u32,
    ) {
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

enum ViewSource {
    Guest(Guest),
    Remote(RemoteAddress),
    Page(HostPage),
}

enum InstanceState {
    Ready {
        instance: Box<NakInstance>,
        spare_frame: CapturedFrame,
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
        hot_frames: u32,
    },
    Throttled,
    Loading {
        ticket: u64,
        previous_pubkey: Option<[u8; 32]>,
    },
    Failed(ViewError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ViewError {
    Guest(GuestFault),
    Layout(LayoutError),
    Load(LoadError),
}

#[derive(PartialEq, Eq)]
enum FaultSymbol {
    Unresolved,
    LookingUp { ticket: u64 },
    Fetched(Vec<u8>),
    Found(String),
    Missing,
}

impl From<Option<String>> for FaultSymbol {
    fn from(symbol: Option<String>) -> Self {
        symbol.map_or(Self::Missing, Self::Found)
    }
}

fn read_image_file(path: &Path) -> Result<Vec<u8>, LoadError> {
    let cannot_read = |error: io::Error| LoadError::File(error.to_string());
    let file = File::open(path).map_err(cannot_read)?;
    let mut image = Vec::new();
    (&file)
        .take(MAX_IMAGE_BYTES + 1)
        .read_to_end(&mut image)
        .map_err(cannot_read)?;
    if image.len() as u64 > MAX_IMAGE_BYTES {
        let size = file.metadata().map_err(cannot_read)?.len();
        return Err(LoadError::TooLarge(size));
    }
    Ok(image)
}

fn read_header(image: &[u8]) -> NakHeader {
    bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()])
}

fn start_symbol_fetch(
    remote: &RemoteAddress,
    load_sender: &Sender<LoadResult>,
    wake: &WakeProxy,
) -> FaultSymbol {
    let ticket = NEXT_TICKET.fetch_add(1, Ordering::Relaxed);
    spawn_symbol_fetch(
        remote.clone(),
        ticket,
        load_sender.clone(),
        Arc::clone(wake),
    );
    FaultSymbol::LookingUp { ticket }
}

fn strip_image_extension(name: Cow<'_, str>) -> Cow<'_, str> {
    match name {
        Cow::Borrowed(name) => Cow::Borrowed(name.strip_suffix(NAK_FILE_SUFFIX).unwrap_or(name)),
        Cow::Owned(name) => Cow::Owned(
            name.strip_suffix(NAK_FILE_SUFFIX)
                .unwrap_or(&name)
                .to_owned(),
        ),
    }
}

fn record_host_frame(timings: &mut FrameTimings, started: Instant) {
    timings.guest_us = calculate_elapsed_us(started);
    timings.guest_fuel = RenderFuel::default();
    timings.pass0_us = 0.0;
}

fn update_after_render(state: &ViewState, result: Result<RenderFuel, GuestFault>) -> ViewState {
    match (state, result) {
        (_, Err(fault)) => ViewState::Failed(ViewError::Guest(fault)),
        (ViewState::Running { hot_frames }, Ok(fuel)) => {
            if fuel.instructions < calculate_hot_frame_instructions(fuel.instruction_limit) {
                ViewState::Running { hot_frames: 0 }
            } else if hot_frames + 1 >= HOT_FRAMES_BEFORE_THROTTLE {
                ViewState::Throttled
            } else {
                ViewState::Running {
                    hot_frames: hot_frames + 1,
                }
            }
        }
        (state, Ok(_)) => state.clone(),
    }
}

#[cfg(test)]
impl View {
    pub(crate) fn rewind_solve_cache_to_first_idle_frame(&mut self) {
        self.solve_cache.idle_frames = 1;
    }

    pub(crate) fn is_copying_kept_solve(&self) -> bool {
        self.solve_cache.idle_frames == COPY_IDLE_FRAMES
    }

    pub(crate) fn raise_hover_wake(&mut self) {
        self.solver.raise_output_flags(FRAME_OUTPUT_HOVER_WAKE);
    }

    pub(crate) fn is_fetching_symbol_table(&self) -> bool {
        matches!(
            self.get_guest().map(|guest| &guest.fault_symbol),
            Some(FaultSymbol::LookingUp { .. })
        )
    }

    pub(crate) fn render(&mut self, context: FrameContext, timings: &mut FrameTimings) {
        let settings = SettingsState::default();
        if let Some(job) = self.dispatch_render(context, false, &settings, timings) {
            let job = self.run_held_job(job);
            self.adopt_render(job, None, timings);
        }
    }

    #[cfg(target_arch = "x86_64")]
    pub(crate) fn set_avg_job_us(&mut self, avg_job_us: f64) {
        self.avg_job_us = avg_job_us;
    }

    pub(crate) fn read_guest_frame_context(&self) -> FrameContext {
        self.get_guest_instance().view().read_frame_context()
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

    fn get_guest_instance(&self) -> &NakInstance {
        match self.get_guest().map(|guest| &guest.instance) {
            Some(InstanceState::Ready { instance, .. })
            | Some(InstanceState::InFlight {
                returned: Some(RenderJob { instance, .. }),
                ..
            }) => instance,
            _ => panic!("the View holds the instance of its guest or the job that came back"),
        }
    }
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::fs;
    use std::process;
    use std::sync::Mutex;
    use std::sync::mpsc;
    use std::time::Duration;

    use super::*;
    use crate::atlas::PIXELS;
    use crate::fetch::LoadPayload;
    use crate::fetch::tests::{build_header, parse_link, serve_reply};
    use crate::layout::{NodeRect, TextPos};
    use crate::pipeline::{build_guests, filter_primitives, read_guest_elf};
    use crate::sandbox::test_support::{
        TEST_KEY, build_overlapping_frame_image, build_panic_image, build_timed_redraw_image,
        counted_loop_image, counted_output_loop_image,
    };
    use crate::sandbox::{MAX_FIRST_FRAME_INSTRUCTIONS, MAX_FRAME_INSTRUCTIONS};
    use nak_abi::{
        LAYOUT_RGBA_BUFFER, NAK_MAGIC, NAK_WIRE_VERSION, PRIM_KIND_ICON_RGBA, WIRE_STATUS_OK,
    };
    use nak_ui::id_idx;
    use winit::event::Ime;

    const CACHE_VIEW_W: u16 = 800;
    const CACHE_VIEW_H: u16 = 300;
    const CACHE_NARROW_VIEW_W: u16 = 560;
    const CACHE_PRIMITIVES: usize = 8192;
    const CACHE_IDLE_FRAMES: usize = 5;
    const CACHE_SCROLL_Y: i32 = 240;
    const CACHE_SLOT_COUNT: usize = 2;
    const SOLVE_ATLAS_BYTES: usize = 64 * 1024;
    const NO_POINTER: [i32; 2] = [-1, -1];
    const REDRAW_AT_US: u64 = 2_500;
    const HOT_FRAME_INSTRUCTIONS: u32 = calculate_hot_frame_instructions(MAX_FRAME_INSTRUCTIONS);
    // The counted loop runs two instructions per iteration, so these two counts land each frame halfway between the hot threshold and the limit
    const LOOP_ITERATIONS: u32 = (HOT_FRAME_INSTRUCTIONS + MAX_FRAME_INSTRUCTIONS) / 4;
    const INIT_LOOP_ITERATIONS: u32 =
        (calculate_hot_frame_instructions(MAX_FIRST_FRAME_INSTRUCTIONS)
            + MAX_FIRST_FRAME_INSTRUCTIONS)
            / 4;
    const RUNAWAY_INIT_LOOP_ITERATIONS: u32 = MAX_FIRST_FRAME_INSTRUCTIONS / 2;
    const LICENSES_VIEW_H: i32 = 200;
    const THUMB_SHIFT_PX: i32 = 10;
    const LOAD_WAIT: Duration = Duration::from_secs(5);
    const OTHER_KEY: [u8; 32] = [0x11; 32];
    const MARK_DEADLINE: Duration = Duration::from_millis(1);

    // Catches a hot-frame counter that never resets on a cheap frame, a `>` where the limit is `>=`, a first call measured against the limit of a later call, and a fault that fails to stop a throttled view.
    #[test]
    fn three_consecutive_hot_frames_throttle_the_view_and_a_fault_fails_it_from_any_state() {
        let fuel = |instructions, instruction_limit| {
            Ok(RenderFuel {
                instructions,
                instruction_limit,
            })
        };
        let hot = fuel(HOT_FRAME_INSTRUCTIONS, MAX_FRAME_INSTRUCTIONS);
        let sequence = [hot, hot, fuel(1, MAX_FRAME_INSTRUCTIONS), hot, hot, hot];
        let mut state = ViewState::Running { hot_frames: 0 };
        let mut throttled_at = Vec::new();
        for (index, result) in sequence.into_iter().enumerate() {
            state = update_after_render(&state, result);
            if state == ViewState::Throttled {
                throttled_at.push(index);
            }
        }
        assert_eq!(throttled_at, [5]);
        let fresh = ViewState::Running { hot_frames: 0 };
        let first_call = |instructions| {
            update_after_render(&fresh, fuel(instructions, MAX_FIRST_FRAME_INSTRUCTIONS))
        };
        assert_eq!(first_call(HOT_FRAME_INSTRUCTIONS), fresh);
        assert_eq!(
            first_call(calculate_hot_frame_instructions(
                MAX_FIRST_FRAME_INSTRUCTIONS
            )),
            ViewState::Running { hot_frames: 1 }
        );

        let fault = GuestFault {
            pc: 0x1000,
            trap: SandboxTrap::OutOfFuel {
                instruction_limit: MAX_FRAME_INSTRUCTIONS,
            },
        };
        for state in [
            ViewState::Running { hot_frames: 2 },
            ViewState::Throttled,
            ViewState::Failed(ViewError::Layout(LayoutError::TextScratchOverflow)),
        ] {
            assert_eq!(
                update_after_render(&state, Err(fault)),
                ViewState::Failed(ViewError::Guest(fault))
            );
        }
    }

    // Catches a throttle policy that counts instructions from the wrong source or lets a real guest keep burning its budget past the third click.
    #[test]
    fn a_guest_that_burns_ninety_percent_of_its_budget_is_throttled_on_the_third_click() {
        let mut view = open_image(counted_loop_image(LOOP_ITERATIONS));
        let mut timings = FrameTimings::default();
        view.render(FrameContext::default(), &mut timings);
        let click = FrameContext {
            clicked_id: 1,
            ..FrameContext::default()
        };
        for expected in [
            ViewState::Running { hot_frames: 1 },
            ViewState::Running { hot_frames: 2 },
            ViewState::Throttled,
        ] {
            view.render(click, &mut timings);
            assert!(
                (HOT_FRAME_INSTRUCTIONS..MAX_FRAME_INSTRUCTIONS)
                    .contains(&timings.guest_fuel.instructions),
                "the loop ran {} instructions",
                timings.guest_fuel.instructions
            );
            assert_eq!(view.state, expected);
        }
    }

    // Catches a redraw request that keeps a guest running past the throttle and a throttled view that still asks for frames.
    #[test]
    fn a_guest_that_requests_redraw_and_burns_ninety_percent_of_its_budget_is_throttled_on_the_third_frame()
     {
        let mut view = open_image(counted_output_loop_image(
            LOOP_ITERATIONS,
            FRAME_OUTPUT_REQUEST_REDRAW,
        ));
        let mut timings = FrameTimings::default();
        view.render(FrameContext::default(), &mut timings);
        for expected in [
            ViewState::Running { hot_frames: 1 },
            ViewState::Running { hot_frames: 2 },
            ViewState::Throttled,
        ] {
            view.render(FrameContext::default(), &mut timings);
            assert!(timings.guest_fuel.instructions >= HOT_FRAME_INSTRUCTIONS);
            assert_eq!(view.state, expected);
            assert_eq!(view.is_animating(), expected != ViewState::Throttled);
        }
    }

    // Catches an animating View, by the flag or by a redraw time, whose slow state ends at its first fast job, so a guest whose slow jobs come between cheap ones flips between the wait and the pipeline, a View with no redraw that stays slow past one job under three quarters of the deadline, a job between three quarters and the deadline that moves the count, a View under the deadline that the lower limit marks slow, and an opening job or a frame with no deadline that keeps the count.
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
            let mut adopt_job_of = |guest_us: f64, deadline: Option<Duration>, is_opening: bool| {
                let mut job = view
                    .dispatch_render(
                        FrameContext::default(),
                        is_opening,
                        &SettingsState::default(),
                        &mut timings,
                    )
                    .expect("a guest View that holds its instance hands out a job");
                job.run();
                job.guest_us = guest_us;
                job.pass0_us = 0.0;
                view.adopt_render(job, deadline, &mut timings);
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

    // Catches a first-call limit that holds on every call or on none, a Reload that keeps the spent first call, a banner or timings that show the limit of another call, and a panic that shows a limit.
    #[test]
    fn the_first_render_of_an_instance_runs_under_the_first_frame_limit_and_every_later_one_under_the_frame_limit()
     {
        let path = env::temp_dir().join(format!("nak-first-frame-{}.nak", process::id()));
        fs::write(&path, counted_loop_image(INIT_LOOP_ITERATIONS)).unwrap();
        let mut view = View::open_file(&path).unwrap();
        let (load_sender, _loads) = mpsc::channel();
        let wake = Arc::new(Mutex::new(None));
        let mut timings = FrameTimings::default();
        view.render(FrameContext::default(), &mut timings);
        assert_eq!(view.state, ViewState::Running { hot_frames: 1 });
        assert_eq!(
            timings.guest_fuel.instruction_limit,
            MAX_FIRST_FRAME_INSTRUCTIONS
        );
        view.render(FrameContext::default(), &mut timings);
        assert_out_of_fuel(&view, &timings, MAX_FRAME_INSTRUCTIONS);
        assert!(view.reload(&load_sender, &wake));
        view.render(FrameContext::default(), &mut timings);
        fs::remove_file(&path).unwrap();
        assert!(view.is_running(), "{:?}", view.state);
        assert_eq!(
            timings.guest_fuel.instruction_limit,
            MAX_FIRST_FRAME_INSTRUCTIONS
        );

        let mut runaway = open_image(counted_loop_image(RUNAWAY_INIT_LOOP_ITERATIONS));
        runaway.render(FrameContext::default(), &mut timings);
        assert_out_of_fuel(&runaway, &timings, MAX_FIRST_FRAME_INSTRUCTIONS);

        let mut panicked = open_image(build_panic_image());
        panicked.render(FrameContext::default(), &mut timings);
        let ViewState::Failed(ViewError::Guest(fault)) = panicked.state else {
            panic!("the guest panics, the view is {:?}", panicked.state);
        };
        assert_eq!(fault.trap, SandboxTrap::GuestPanic);
        assert_eq!(timings.guest_fuel.instructions, 0);
        let text = panicked.get_banner().unwrap().text;
        assert!(!text.contains("instructions"), "{text}");
    }

    // Catches a held job and a worker job that leave different panes behind a failure, a failed Pass 0 whose elements land in the solver or leave the last frame behind the banner, a guest fault that empties the pane, and a field that keeps the focus on a View that stopped.
    #[test]
    fn a_failed_pass0_empties_the_pane_and_a_guest_fault_keeps_the_last_frame_on_either_thread() {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
        let failures = [
            (build_overlapping_frame_image(), false),
            (build_panic_image(), true),
        ];
        for runs_held in [true, false] {
            for (image, keeps_frame) in &failures {
                let mut view = open_image(packed.image.clone());
                let mut timings = FrameTimings::default();
                view.render(FrameContext::default(), &mut timings);
                view.focus_field(id_idx("field", 0));
                assert!(view.input.field_edit.is_some());
                let passed = view.solver.elements().to_vec();
                view.replace_guest_instance(image);
                let mut job = view
                    .dispatch_render(
                        FrameContext::default(),
                        false,
                        &SettingsState::default(),
                        &mut timings,
                    )
                    .expect("a guest View that holds its instance hands out a job");
                if runs_held {
                    job = view.run_held_job(job);
                } else {
                    job.run();
                }
                view.adopt_render(job, None, &mut timings);
                let ViewState::Failed(error) = &view.state else {
                    panic!("the guest fails, the view is {:?}", view.state);
                };
                assert_eq!(
                    matches!(error, ViewError::Guest(_)),
                    *keeps_frame,
                    "{error:?}"
                );
                let shown = if *keeps_frame { passed } else { Vec::new() };
                assert_eq!(view.solver.elements(), shown);
                assert!(view.input.field_edit.is_none());
            }
        }
    }

    // Catches a held job that writes the spare frame the way a worker job does, which hands Pass 0 a buffer last touched two frames ago.
    #[test]
    fn a_held_job_leaves_the_spare_frame_unwritten_and_a_worker_job_leaves_the_last_frame_there() {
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
        assert!(view.count_elements() > 0);
        assert_eq!(count_spare_elements(&mut view), 0);
        let mut job = view
            .dispatch_render(
                FrameContext::default(),
                false,
                &SettingsState::default(),
                &mut timings,
            )
            .expect("a guest View that holds its instance hands out a job");
        job.run();
        view.adopt_render(job, None, &mut timings);
        assert_eq!(count_spare_elements(&mut view), view.count_elements());
    }

    // Catches an address bar that hands an about address to the file system, an unknown page that opens anyway, and a view that scrolls content that fits or scrolls past its end.
    #[test]
    fn about_addresses_open_pages_paths_open_guests_and_the_scroll_stops_at_the_content() {
        let (load_sender, _) = mpsc::channel();
        let wake = Arc::new(Mutex::new(None));
        let licenses = View::open("about:licenses", &load_sender, &wake).unwrap();
        assert!(matches!(
            licenses.source,
            ViewSource::Page(HostPage::Licenses)
        ));
        assert_eq!(licenses.get_title(), "Licenses");
        assert!(View::open("about:nothing", &load_sender, &wake).is_err());

        let path = env::temp_dir().join(format!("nak-view-test-{}.nak", process::id()));
        fs::write(&path, counted_loop_image(1)).unwrap();
        let opened = View::open(path.to_str().unwrap(), &load_sender, &wake);
        fs::remove_file(&path).unwrap();
        assert!(matches!(opened.unwrap().source, ViewSource::Guest(_)));

        let mut timings = FrameTimings::default();
        let mut scroll_to_end = |page, view_h| {
            let mut view = View::from_page(page);
            view.render(FrameContext::default(), &mut timings);
            let view_rect = ClipRect::from_viewport(0, 72, 1280, view_h);
            view.solve(view_rect, -1, -1, &mut []);
            view.scroll_by(-1_000_000);
            view
        };
        let home = scroll_to_end(HostPage::Home, 728);
        assert_eq!(home.input.scroll_y, 0);
        let licenses = scroll_to_end(HostPage::Licenses, 300);
        assert!(licenses.content_h > 300);
        assert_eq!(licenses.input.scroll_y, licenses.content_h - 300);
    }

    #[test]
    fn the_scroll_thumb_spans_the_pane_keeps_its_minimum_and_moves_the_content_by_its_shift() {
        let mut timings = FrameTimings::default();
        let mut open_page = |page, view_h| {
            let mut view = View::from_page(page);
            view.render(FrameContext::default(), &mut timings);
            let view_rect = ClipRect::from_viewport(0, 72, 1280, view_h);
            view.solve(view_rect, -1, -1, &mut []);
            view
        };
        assert_eq!(
            open_page(HostPage::Home, 728).calculate_scroll_thumb(),
            None
        );

        let mut licenses = open_page(HostPage::Licenses, LICENSES_VIEW_H);
        let range = licenses.content_h - LICENSES_VIEW_H;
        assert!(
            LICENSES_VIEW_H * LICENSES_VIEW_H / licenses.content_h < SCROLL_THUMB_MIN_PX,
            "content_h {}",
            licenses.content_h
        );
        let top = licenses.calculate_scroll_thumb().unwrap();
        assert_eq!(top.offset, 0);
        assert_eq!(top.length, SCROLL_THUMB_MIN_PX);
        licenses.input.scroll_y = range;
        let end = licenses.calculate_scroll_thumb().unwrap();
        assert_eq!(end.offset + end.length, LICENSES_VIEW_H);

        let track = LICENSES_VIEW_H - SCROLL_THUMB_MIN_PX;
        let start = range / 3;
        licenses.input.scroll_y = start;
        assert!(!licenses.drag_scroll_thumb(start, 0));
        assert_eq!(licenses.input.scroll_y, start);
        assert!(licenses.drag_scroll_thumb(start, THUMB_SHIFT_PX));
        assert_eq!(
            licenses.input.scroll_y,
            start + THUMB_SHIFT_PX * range / track
        );
        assert!(licenses.drag_scroll_thumb(start, -LICENSES_VIEW_H));
        assert_eq!(licenses.input.scroll_y, 0);
        assert!(licenses.drag_scroll_thumb(start, 2 * LICENSES_VIEW_H));
        assert_eq!(licenses.input.scroll_y, range);

        let short = open_page(HostPage::Licenses, SCROLL_THUMB_MIN_PX);
        assert_eq!(short.calculate_scroll_thumb(), None);
    }

    #[test]
    fn a_nak_link_opens_only_under_the_key_it_names_and_a_reload_checks_the_key_again() {
        let image = counted_loop_image(1);
        let pubkey = read_header(&image).pubkey;
        let mut reply = build_header(
            NAK_MAGIC,
            NAK_WIRE_VERSION,
            WIRE_STATUS_OK,
            image.len() as u32,
        );
        reply.extend_from_slice(&image);
        let addr = serve_reply(reply, false);
        let (load_sender, loads) = mpsc::channel::<LoadResult>();
        let wake = Arc::new(Mutex::new(None));
        let finish = |view: &mut View| {
            let result = loads
                .recv_timeout(LOAD_WAIT)
                .expect("the fetch thread reports");
            assert!(view.holds_load_ticket(result.ticket));
            let LoadPayload::Image(outcome) = result.payload else {
                panic!("the fetch thread reports an image");
            };
            view.finish_load(outcome);
        };
        let mismatch = ViewState::Failed(ViewError::Load(LoadError::KeyMismatch));

        let mut other = View::open_remote(parse_link(addr, Some(&OTHER_KEY)), &load_sender, &wake);
        finish(&mut other);
        assert_eq!(other.state, mismatch);
        assert!(!other.is_running());
        assert!(other.reload(&load_sender, &wake));
        assert!(other.is_loading());
        finish(&mut other);
        assert_eq!(other.state, mismatch);

        let mut named = View::open_remote(parse_link(addr, Some(&pubkey)), &load_sender, &wake);
        finish(&mut named);
        assert!(named.is_running(), "{:?}", named.state);
    }

    // Catches a solve cache that hands back primitives, a result or a solver state that a full solve of the same state would not give, after an event that changes the content or an input of the solve.
    #[test]
    fn every_frame_of_the_solve_cache_matches_a_full_solve_of_the_same_state() {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
        let path = env::temp_dir().join(format!("nak-solve-cache-{}.nak", process::id()));
        fs::write(&path, &packed.image).unwrap();
        let mut view = View::open_file(&path).unwrap();
        let viewport = FrameContext {
            viewport_w: CACHE_VIEW_W,
            viewport_h: CACHE_VIEW_H,
            ..FrameContext::default()
        };
        let wide = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), CACHE_VIEW_H.into());
        let narrow = ClipRect::from_viewport(0, 0, CACHE_NARROW_VIEW_W.into(), CACHE_VIEW_H.into());
        let mut timings = FrameTimings::default();

        view.render(viewport, &mut timings);
        solve_idle_frames(&mut view, wide, NO_POINTER);

        view.input.scroll_y = CACHE_SCROLL_Y;
        solve_idle_frames(&mut view, wide, NO_POINTER);
        assert_eq!(view.input.scroll_y, CACHE_SCROLL_Y);

        view.focus_field(id_idx("field", 0));
        let field = view.input.field_edit.as_mut().unwrap();
        field.edit.insert(&"0123456789".repeat(6));
        field.pending_flags = FRAME_INPUT_TEXT_EDITED;
        view.render(viewport, &mut timings);
        solve_idle_frames(&mut view, wide, NO_POINTER);
        assert!(view.solver.get_field_scroll()[0] > 0);
        let field = view.input.field_edit.as_mut().unwrap();
        field.edit.apply_ime(&Ime::Preedit("é".to_owned(), None));
        solve_and_compare(&mut view, wide, NO_POINTER, CACHE_PRIMITIVES, 0);
        let field = view.input.field_edit.as_mut().unwrap();
        field.edit.apply_ime(&Ime::Disabled);

        let (target, pointer) = find_clickable_center(&view, 0);
        solve_idle_frames(&mut view, wide, pointer);

        let click = FrameContext {
            clicked_id: target,
            ..viewport
        };
        view.render(click, &mut timings);
        solve_idle_frames(&mut view, wide, pointer);

        view.render(viewport, &mut timings);
        solve_idle_frames(&mut view, wide, pointer);

        solve_idle_frames(&mut view, narrow, NO_POINTER);

        view.input.selection = Some(find_text_selection(&view));
        solve_idle_frames(&mut view, narrow, NO_POINTER);

        let (load_sender, _loads) = mpsc::channel();
        let wake = Arc::new(Mutex::new(None));
        assert!(view.reload(&load_sender, &wake));
        fs::remove_file(&path).unwrap();
        view.render(viewport, &mut timings);
        solve_idle_frames(&mut view, wide, NO_POINTER);

        let squeezed_capacity = view.solve_cache.result.emitted_primitives / 2;
        let squeezed = solve_and_compare(&mut view, wide, NO_POINTER, squeezed_capacity, 0);
        assert!(squeezed.solved.dropped_primitives > 0);
        assert_ne!(view.solve_cache.idle_frames, COPY_IDLE_FRAMES);
        solve_idle_frames(&mut view, wide, NO_POINTER);

        let remote = RemoteAddress::parse("nak://127.0.0.1:9/absent.nak").unwrap();
        let mut failed = View::from_source(ViewSource::Remote(remote));
        failed.render(viewport, &mut timings);
        solve_idle_frames(&mut failed, wide, NO_POINTER);
        failed.finish_load(Err(LoadError::Connect(String::new())));
        solve_idle_frames(&mut failed, wide, NO_POINTER);
    }

    // Catches a kept solve whose picture keeps the atlas offset of the slot it was first solved in, a copy frame that places no picture, a solve with a picture that is never kept, and pixels that reach the atlas different from the buffer of the guest.
    #[test]
    fn idle_frames_with_a_visible_rgba_buffer_point_into_the_atlas_slot_they_are_given() {
        let mut view = open_showcase("nak-solve-slots");
        let viewport = FrameContext {
            viewport_w: CACHE_VIEW_W,
            viewport_h: CACHE_VIEW_H,
            ..FrameContext::default()
        };
        let wide = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), CACHE_VIEW_H.into());
        view.render(viewport, &mut FrameTimings::default());
        view.solve(wide, NO_POINTER[0], NO_POINTER[1], &mut []);
        view.scroll_by(-1_000_000);
        let element = view
            .solver
            .elements()
            .iter()
            .find(|element| element.layout_flags & LAYOUT_RGBA_BUFFER != 0)
            .unwrap();
        let frame_bytes_used = view.solver.get_frame_bytes_used();
        let arena = view.get_guest_instance().view();
        let pixels = arena
            .slice(element.text_offset, element.text_len, frame_bytes_used)
            .unwrap()
            .to_vec();
        for frame in 0..CACHE_IDLE_FRAMES {
            let slot = frame % CACHE_SLOT_COUNT;
            let compared = solve_and_compare(&mut view, wide, NO_POINTER, CACHE_PRIMITIVES, slot);
            let emitted = &compared.primitives[..compared.solved.emitted_primitives];
            let pictures = filter_primitives(emitted, PRIM_KIND_ICON_RGBA);
            assert_eq!(pictures.len(), 1);
            let start =
                ((pictures[0].kind_and_offset & 0x00FF_FFFF) - compared.atlas_base) as usize;
            assert_eq!(
                compared.atlas_slot.get(start..start + pixels.len()),
                Some(&pixels[..])
            );
        }
        assert!(view.is_copying_kept_solve());
    }

    // Catches a solve key that holds the pointer, which solves the pane again for every move inside one element, a key without the hot index or the pressed bit, which copies the paint of the element the pointer left, and a kept key with the hot index from before a solve that placed again, which keeps a still pointer from copying after a scroll.
    #[test]
    fn a_pointer_copies_inside_one_hot_element_and_emits_the_paint_of_the_next_one() {
        let mut view = open_showcase("nak-solve-pointer");
        let viewport = FrameContext {
            viewport_w: CACHE_VIEW_W,
            viewport_h: CACHE_VIEW_H,
            ..FrameContext::default()
        };
        let wide = ClipRect::from_viewport(0, 0, CACHE_VIEW_W.into(), CACHE_VIEW_H.into());
        let mut timings = FrameTimings::default();
        view.render(viewport, &mut timings);
        solve_idle_frames(&mut view, wide, NO_POINTER);
        let (first_id, first) = find_clickable_center(&view, 0);
        let beside_first = [first[0] + 1, first[1]];
        assert_eq!(view.hit_test(beside_first[0], beside_first[1]), first_id);
        let (second_id, second) = find_clickable_center(&view, first_id);
        view.render(viewport, &mut timings);
        solve_idle_frames(&mut view, wide, first);
        let at_first = solve_and_compare(&mut view, wide, beside_first, CACHE_PRIMITIVES, 0);
        assert!(view.is_copying_kept_solve());
        assert_eq!(at_first.solved.hot_id, first_id);
        let at_second = solve_and_compare(&mut view, wide, second, CACHE_PRIMITIVES, 0);
        assert!(!view.is_copying_kept_solve());
        assert_eq!(at_second.solved.hot_id, second_id);
        assert_ne!(at_second.primitives, at_first.primitives);
        view.input.pressed_id = second_id;
        solve_idle_frames(&mut view, wide, second);
        view.input.pressed_id = 0;
        view.input.scroll_y = CACHE_SCROLL_Y;
        assert_eq!(view.hit_test(second[0], second[1]), second_id);
        solve_idle_frames(&mut view, wide, second);
        assert_ne!(view.hit_test(second[0], second[1]), second_id);
    }

    fn open_showcase(name: &str) -> View {
        build_guests();
        let packed = nak_pack::pack(&read_guest_elf("showcase"), &TEST_KEY).unwrap();
        let path = env::temp_dir().join(format!("{name}-{}.nak", process::id()));
        fs::write(&path, &packed.image).unwrap();
        let view = View::open_file(&path).unwrap();
        fs::remove_file(&path).unwrap();
        view
    }

    fn open_image(image: Vec<u8>) -> View {
        let instance = NakInstance::new(&verify_nak(&image).unwrap()).unwrap();
        View::new(
            GuestAddress::File(PathBuf::new()),
            image,
            instance,
            0.0,
            None,
        )
    }

    fn assert_out_of_fuel(view: &View, timings: &FrameTimings, instruction_limit: u32) {
        let ViewState::Failed(ViewError::Guest(fault)) = view.state else {
            panic!("the guest runs out of fuel, the view is {:?}", view.state);
        };
        assert_eq!(fault.trap, SandboxTrap::OutOfFuel { instruction_limit });
        assert_eq!(
            timings.guest_fuel,
            RenderFuel {
                instructions: instruction_limit,
                instruction_limit,
            }
        );
        let text = view.get_banner().unwrap().text;
        let limit = format!("ran past {instruction_limit} instructions");
        assert!(text.contains(&limit), "{text}");
    }

    fn solve_idle_frames(view: &mut View, view_rect: ClipRect, pointer: [i32; 2]) {
        let copies = (0..CACHE_IDLE_FRAMES)
            .filter(|&frame| {
                let slot = frame % CACHE_SLOT_COUNT;
                solve_and_compare(view, view_rect, pointer, CACHE_PRIMITIVES, slot);
                view.solve_cache.idle_frames == COPY_IDLE_FRAMES
            })
            .count();
        assert_eq!(
            copies,
            CACHE_IDLE_FRAMES - usize::try_from(COPY_IDLE_FRAMES).unwrap()
        );
    }

    struct ComparedFrame {
        solved: LayoutSolveResult,
        primitives: Vec<GpuPrimitive>,
        atlas_slot: Vec<u8>,
        atlas_base: u32,
    }

    fn solve_and_compare(
        view: &mut View,
        view_rect: ClipRect,
        pointer: [i32; 2],
        capacity: usize,
        slot: usize,
    ) -> ComparedFrame {
        let key = SolveKey {
            view_rect,
            scroll_y: view.input.scroll_y,
            selection: view.input.selection,
            focused_field: view
                .input
                .field_edit
                .as_ref()
                .map(|field| field.edit.to_focused_field(field.id)),
            hot_index: None,
            is_pressed: false,
        };
        let atlas_base = (PIXELS.len() + slot * SOLVE_ATLAS_BYTES) as u32;
        let mut atlas_slot = vec![0u8; SOLVE_ATLAS_BYTES];
        let mut primitives = vec![GpuPrimitive::default(); capacity];
        let [mouse_x, mouse_y] = pointer;
        let solved = view.solve(view_rect, mouse_x, mouse_y, &mut primitives);
        let dropped = view.place_images(
            &mut Atlas::new(&mut atlas_slot, atlas_base),
            &mut primitives,
        );
        let cached_nodes = collect_solved_nodes(&view.solver);
        let mut full_slot = vec![0u8; SOLVE_ATLAS_BYTES];
        let mut full = vec![GpuPrimitive::default(); capacity];
        let reference = view.run_solver(key, pointer, &mut full);
        let full_dropped =
            view.place_images(&mut Atlas::new(&mut full_slot, atlas_base), &mut full);
        assert_eq!(solved, reference);
        assert_eq!(dropped, full_dropped);
        let emitted = reference.emitted_primitives;
        assert_eq!(
            bytemuck::cast_slice::<GpuPrimitive, u8>(&primitives[..emitted]),
            bytemuck::cast_slice::<GpuPrimitive, u8>(&full[..emitted])
        );
        assert_eq!(atlas_slot, full_slot);
        assert_eq!(cached_nodes, collect_solved_nodes(&view.solver));
        ComparedFrame {
            solved,
            primitives,
            atlas_slot,
            atlas_base,
        }
    }

    fn collect_solved_nodes(solver: &LayoutSolver) -> Vec<(NodeRect, ClipRect)> {
        (0..solver.count_solved_nodes())
            .map(|index| (solver.get_node_rect(index), solver.get_node_clip(index)))
            .collect()
    }

    fn find_clickable_center(view: &View, skipped_id: u64) -> (u64, [i32; 2]) {
        let solver = &view.solver;
        (1..solver.count_solved_nodes())
            .filter(|&index| solver.elements()[index].id != 0)
            .find_map(|index| {
                let clip = solver.get_node_clip(index);
                let center = [(clip.min_x + clip.max_x) / 2, (clip.min_y + clip.max_y) / 2];
                let id = solver.hit_test(center[0], center[1]);
                (!clip.is_empty() && id != 0 && id != skipped_id).then_some((id, center))
            })
            .expect("the showcase shows a clickable element")
    }

    fn find_text_selection(view: &View) -> TextSelection {
        let solver = &view.solver;
        let element_index = (0..solver.count_solved_nodes())
            .find(|&index| {
                solver.elements()[index].text_len > 8 && !solver.get_node_clip(index).is_empty()
            })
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
}
