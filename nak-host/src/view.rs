#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::BTreeMap;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::atlas::Atlas;
use crate::layout::{ClipRect, LayoutError, LayoutSolveResult, LayoutSolver, TextSelection};
use crate::pages::{ABOUT_SCHEME, HostPage};
use crate::sandbox::{GuestFault, MAX_FRAME_INSTRUCTIONS, NakInstance, verify_nak};
use nak_abi::{FrameContext, GpuPrimitive, MAX_CODE_RODATA_SIZE, MAX_DATA_BSS_SIZE, NakHeader};
use nak_ui::Tone;

const HOT_FRAME_INSTRUCTIONS: u32 = 9 * MAX_FRAME_INSTRUCTIONS / 10;
const HOT_FRAMES_BEFORE_THROTTLE: u32 = 3;
const MAX_IMAGE_BYTES: u64 =
    size_of::<NakHeader>() as u64 + MAX_CODE_RODATA_SIZE as u64 + MAX_DATA_BSS_SIZE as u64;

#[derive(Copy, Clone, Debug, Default)]
pub struct FrameTimings {
    pub guest_instructions: u32,
    pub guest_us: f64,
    pub pass0_us: f64,
    pub solve_us: f64,
    pub elements: usize,
    pub primitives: usize,
    pub views: usize,
    pub views_solve_us: f64,
    pub shell_us: f64,
    pub total_primitives: usize,
    pub dropped_primitives: usize,
    pub record_submit_us: f64,
    pub gpu_us: f64,
    pub frame_us: f64,
    pub present_mode: &'static str,
    pub resizes: u64,
    pub frames_presented: u64,
}

pub(crate) fn calculate_elapsed_us(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1e6
}

pub struct Banner {
    pub tone: Tone,
    pub text: String,
}

pub struct Symbol {
    size: u32,
    name: String,
}

pub fn read_symbols(nak_path: &Path) -> BTreeMap<u32, Symbol> {
    let mut symbols = BTreeMap::new();
    let Ok(text) = fs::read_to_string(nak_path.with_extension("sym")) else {
        return symbols;
    };
    for line in text.lines() {
        let mut fields = line.splitn(3, ' ');
        let Some(addr) = fields
            .next()
            .and_then(|addr| u32::from_str_radix(addr, 16).ok())
        else {
            continue;
        };
        let Some(size) = fields.next().and_then(|size| size.parse().ok()) else {
            continue;
        };
        let Some(name) = fields.next() else {
            continue;
        };
        symbols.insert(
            addr,
            Symbol {
                size,
                name: name.to_owned(),
            },
        );
    }
    symbols
}

#[derive(Default)]
pub struct InputState {
    pub scroll_y: i32,
    pub scroll_remainder: f64,
    pub hot_id: u64,
    pub selection: Option<TextSelection>,
}

pub struct View {
    pub input: InputState,
    source: ViewSource,
    solver: LayoutSolver,
    state: ViewState,
    content_h: i32,
    view_h: i32,
}

impl View {
    pub fn new(
        path: PathBuf,
        image: Vec<u8>,
        instance: NakInstance,
        symbols: BTreeMap<u32, Symbol>,
        verify_us: f64,
    ) -> Self {
        Self::from_source(ViewSource::Guest(Guest {
            instance: Box::new(instance),
            image,
            path,
            symbols,
            verify_us,
        }))
    }

    pub fn from_page(page: HostPage) -> Self {
        Self::from_source(ViewSource::Page(page))
    }

    pub fn open(address: &str) -> Result<Self, String> {
        let address = address.trim();
        let is_page = address
            .get(..ABOUT_SCHEME.len())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case(ABOUT_SCHEME));
        if !is_page {
            return Self::open_file(Path::new(address));
        }
        HostPage::find(address).map(Self::from_page)
    }

    pub fn open_file(path: &Path) -> Result<Self, String> {
        let cannot_read = |error| format!("cannot read {}: {error}", path.display());
        let file = File::open(path).map_err(cannot_read)?;
        let mut image = Vec::new();
        (&file)
            .take(MAX_IMAGE_BYTES + 1)
            .read_to_end(&mut image)
            .map_err(cannot_read)?;
        if image.len() as u64 > MAX_IMAGE_BYTES {
            let size = file.metadata().map_err(cannot_read)?.len();
            return Err(format!(
                "{} is {size} bytes and the largest valid image is {MAX_IMAGE_BYTES} bytes",
                path.display()
            ));
        }
        let created = create_instance(path, &image)?;
        Ok(Self::new(
            path.to_path_buf(),
            image,
            created.instance,
            read_symbols(path),
            created.verify_us,
        ))
    }

    pub fn get_title(&self) -> Cow<'_, str> {
        match &self.source {
            ViewSource::Guest(guest) => guest
                .path
                .file_name()
                .map_or(Cow::Borrowed(""), |name| name.to_string_lossy()),
            ViewSource::Page(page) => Cow::Borrowed(page.get_title()),
        }
    }

    pub fn get_address(&self) -> Cow<'_, str> {
        match &self.source {
            ViewSource::Guest(guest) => guest.path.to_string_lossy(),
            ViewSource::Page(page) => Cow::Borrowed(page.get_address()),
        }
    }

    pub fn get_guest(&self) -> Option<&Guest> {
        match &self.source {
            ViewSource::Guest(guest) => Some(guest),
            ViewSource::Page(_) => None,
        }
    }

    pub fn is_home_page(&self) -> bool {
        matches!(self.source, ViewSource::Page(HostPage::Home))
    }

    pub fn is_running(&self) -> bool {
        matches!(self.state, ViewState::Running { .. })
    }

    pub fn count_elements(&self) -> usize {
        self.solver.elements().len()
    }

    pub fn hit_test(&self, mouse_x: i32, mouse_y: i32) -> u64 {
        self.solver.hit_test(mouse_x, mouse_y)
    }

    pub fn get_solver(&self) -> &LayoutSolver {
        &self.solver
    }

    pub fn render(&mut self, context: FrameContext, timings: &mut FrameTimings) {
        let started = Instant::now();
        let instance = match &mut self.source {
            ViewSource::Guest(guest) => &mut guest.instance,
            ViewSource::Page(page) => {
                let page = *page;
                let mut ui = self
                    .solver
                    .begin_host_frame(context.hot_id, context.clicked_id);
                page.build(&mut ui);
                timings.guest_us = calculate_elapsed_us(started);
                timings.guest_instructions = 0;
                timings.pass0_us = 0.0;
                return;
            }
        };
        let result = instance.run_render(context);
        timings.guest_us = calculate_elapsed_us(started);
        timings.guest_instructions = result.unwrap_or(0);
        self.state = update_after_render(&self.state, result);
        if result.is_err() {
            return;
        }
        let pass0_started = Instant::now();
        if let Err(error) = self.solver.capture_and_validate_pass0(&instance.view()) {
            self.state = ViewState::Failed(ViewError::Layout(error));
        }
        timings.pass0_us = calculate_elapsed_us(pass0_started);
    }

    pub fn solve(
        &mut self,
        view_rect: ClipRect,
        mouse_x: i32,
        mouse_y: i32,
        atlas: &mut Atlas,
        out_primitives: &mut [GpuPrimitive],
    ) -> LayoutSolveResult {
        self.view_h = view_rect.max_y - view_rect.min_y;
        let arena = match &self.source {
            ViewSource::Guest(guest) => Some(guest.instance.view()),
            ViewSource::Page(_) => None,
        };
        let solved = self.solver.solve(
            view_rect,
            self.input.scroll_y,
            mouse_x,
            mouse_y,
            self.input.selection,
            arena.as_ref(),
            atlas,
            out_primitives,
        );
        let solved = solved.unwrap_or_else(|error| {
            if !matches!(self.state, ViewState::Failed(_)) {
                self.state = ViewState::Failed(ViewError::Layout(error));
            }
            LayoutSolveResult::default()
        });
        self.content_h = solved.content_h;
        self.clamp_scroll_y();
        solved
    }

    pub fn scroll_by(&mut self, delta_px: i32) -> bool {
        let scroll_y = self.input.scroll_y;
        self.input.scroll_y = scroll_y.saturating_sub(delta_px);
        self.clamp_scroll_y();
        self.input.scroll_y != scroll_y
    }

    pub fn reload(&mut self) -> bool {
        let ViewSource::Guest(guest) = &mut self.source else {
            return false;
        };
        self.input = InputState::default();
        match create_instance(&guest.path, &guest.image) {
            Ok(created) => {
                *guest.instance = created.instance;
                guest.verify_us = created.verify_us;
                self.solver.clear();
                self.state = ViewState::Running { hot_frames: 0 };
                true
            }
            Err(message) => {
                self.state = ViewState::Failed(ViewError::Sandbox(message));
                false
            }
        }
    }

    pub fn resume(&mut self) {
        if self.state == ViewState::Throttled {
            self.state = ViewState::Running { hot_frames: 0 };
        }
    }

    pub fn reset_hot_frames(&mut self) {
        if self.is_running() {
            self.state = ViewState::Running { hot_frames: 0 };
        }
    }

    pub fn get_banner(&self) -> Option<Banner> {
        let text = match &self.state {
            ViewState::Running { .. } => return None,
            ViewState::Throttled => format!(
                "the guest is unresponsive, {HOT_FRAMES_BEFORE_THROTTLE} frames in a row used over 90 % of its instruction budget"
            ),
            ViewState::Failed(ViewError::Guest(fault)) => format!(
                "the guest stopped with {} at {}",
                fault.trap,
                self.format_location(fault.pc)
            ),
            ViewState::Failed(ViewError::Layout(error)) => {
                format!("the guest frame fails layout with {error:?}")
            }
            ViewState::Failed(ViewError::Sandbox(message)) => message.clone(),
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
            source,
            solver: LayoutSolver::new(),
            state: ViewState::Running { hot_frames: 0 },
            content_h: 0,
            view_h: 0,
        }
    }

    fn clamp_scroll_y(&mut self) {
        let max_scroll_y = (self.content_h - self.view_h).max(0);
        self.input.scroll_y = self.input.scroll_y.clamp(0, max_scroll_y);
    }

    fn format_location(&self, pc: u32) -> String {
        let ViewSource::Guest(guest) = &self.source else {
            return format!("pc 0x{pc:08x}");
        };
        let symbol = guest
            .symbols
            .range(..=pc)
            .next_back()
            .filter(|(addr, symbol)| pc - **addr < symbol.size);
        match symbol {
            Some((addr, symbol)) => format!("pc 0x{pc:08x} ({}+0x{:x})", symbol.name, pc - addr),
            None => format!("pc 0x{pc:08x}"),
        }
    }
}

pub struct Guest {
    instance: Box<NakInstance>,
    image: Vec<u8>,
    path: PathBuf,
    symbols: BTreeMap<u32, Symbol>,
    verify_us: f64,
}

impl Guest {
    pub fn read_header(&self) -> NakHeader {
        bytemuck::pod_read_unaligned(&self.image[..size_of::<NakHeader>()])
    }

    pub fn read_frame_context(&self) -> FrameContext {
        self.instance.view().read_frame_context()
    }

    pub fn get_image_len(&self) -> usize {
        self.image.len()
    }

    pub fn get_verify_us(&self) -> f64 {
        self.verify_us
    }
}

pub(crate) struct CreatedInstance {
    pub(crate) instance: NakInstance,
    pub(crate) verify_us: f64,
}

pub(crate) fn create_instance(path: &Path, image: &[u8]) -> Result<CreatedInstance, String> {
    let verify_started = Instant::now();
    let verified = verify_nak(image)
        .map_err(|error| format!("{} fails verification: {error:?}", path.display()))?;
    let verify_us = calculate_elapsed_us(verify_started);
    let instance = NakInstance::new(&verified)
        .map_err(|error| format!("cannot reserve the guest sandbox: {error}"))?;
    Ok(CreatedInstance {
        instance,
        verify_us,
    })
}

enum ViewSource {
    Guest(Guest),
    Page(HostPage),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ViewState {
    Running { hot_frames: u32 },
    Throttled,
    Failed(ViewError),
}

#[derive(Clone, Debug, PartialEq, Eq)]
enum ViewError {
    Guest(GuestFault),
    Layout(LayoutError),
    Sandbox(String),
}

fn update_after_render(state: &ViewState, result: Result<u32, GuestFault>) -> ViewState {
    match (state, result) {
        (_, Err(fault)) => ViewState::Failed(ViewError::Guest(fault)),
        (ViewState::Running { hot_frames }, Ok(instructions)) => {
            if instructions < HOT_FRAME_INSTRUCTIONS {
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
mod tests {
    use std::env;
    use std::process;

    use super::*;
    use crate::sandbox::SandboxTrap;
    use crate::sandbox::test_support::counted_loop_image;

    const LOOP_ITERATIONS: u32 = 3_200_000;

    // Catches a hot-frame counter that never resets on a cheap frame, a `>` where the limit is `>=`, and a fault that fails to stop a throttled view.
    #[test]
    fn three_consecutive_hot_frames_throttle_the_view_and_a_fault_fails_it_from_any_state() {
        let hot = Ok(HOT_FRAME_INSTRUCTIONS);
        let sequence = [hot, hot, Ok(1), hot, hot, hot];
        let mut state = ViewState::Running { hot_frames: 0 };
        let mut throttled_at = Vec::new();
        for (index, result) in sequence.into_iter().enumerate() {
            state = update_after_render(&state, result);
            if state == ViewState::Throttled {
                throttled_at.push(index);
            }
        }
        assert_eq!(throttled_at, [5]);

        let fault = GuestFault {
            pc: 0x1000,
            trap: SandboxTrap::OutOfFuel,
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
        let image = counted_loop_image(LOOP_ITERATIONS);
        let instance = NakInstance::new(&verify_nak(&image).unwrap()).unwrap();
        let mut view = View::new(PathBuf::new(), image, instance, BTreeMap::new(), 0.0);
        let mut timings = FrameTimings::default();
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
                    .contains(&timings.guest_instructions),
                "the loop ran {} instructions",
                timings.guest_instructions
            );
            assert_eq!(view.state, expected);
        }
    }

    // Catches an address bar that hands an about address to the file system, an unknown page that opens anyway, and a view that scrolls content that fits or scrolls past its end.
    #[test]
    fn about_addresses_open_pages_paths_open_guests_and_the_scroll_stops_at_the_content() {
        let licenses = View::open("about:licenses").unwrap();
        assert!(matches!(
            licenses.source,
            ViewSource::Page(HostPage::Licenses)
        ));
        assert_eq!(licenses.get_title(), "Licenses");
        assert!(View::open("about:nothing").is_err());

        let path = env::temp_dir().join(format!("nak-view-test-{}.nak", process::id()));
        fs::write(&path, counted_loop_image(1)).unwrap();
        let opened = View::open(path.to_str().unwrap());
        fs::remove_file(&path).unwrap();
        assert!(matches!(opened.unwrap().source, ViewSource::Guest(_)));

        let mut timings = FrameTimings::default();
        let mut scroll_to_end = |page, view_h| {
            let mut view = View::from_page(page);
            view.render(FrameContext::default(), &mut timings);
            let view_rect = ClipRect::from_viewport(0, 72, 1280, view_h);
            view.solve(view_rect, -1, -1, &mut Atlas::new_empty(), &mut []);
            view.scroll_by(-1_000_000);
            view
        };
        let home = scroll_to_end(HostPage::Home, 728);
        assert_eq!(home.input.scroll_y, 0);
        let licenses = scroll_to_end(HostPage::Licenses, 300);
        assert!(licenses.content_h > 300);
        assert_eq!(licenses.input.scroll_y, licenses.content_h - 300);
    }
}
