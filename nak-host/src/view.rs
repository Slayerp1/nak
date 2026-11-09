#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::fs;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::Instant;

use crate::atlas::Atlas;
use crate::layout::{ClipRect, LayoutError, LayoutSolveResult, LayoutSolver};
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
    pub shell_us: f64,
    pub total_primitives: usize,
    pub dropped_primitives: usize,
    pub record_submit_us: f64,
    pub gpu_us: f64,
    pub frame_us: f64,
    pub present_mode: &'static str,
}

pub(crate) fn calculate_elapsed_us(started: Instant) -> f64 {
    started.elapsed().as_secs_f64() * 1e6
}

pub struct Banner {
    pub tone: Tone,
    pub text: String,
}

#[derive(Clone)]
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
}

pub struct View {
    pub input: InputState,
    instance: NakInstance,
    solver: LayoutSolver,
    state: ViewState,
    path: PathBuf,
    file_name: String,
    image: Vec<u8>,
    symbols: BTreeMap<u32, Symbol>,
}

impl View {
    pub fn new(
        path: PathBuf,
        image: Vec<u8>,
        instance: NakInstance,
        symbols: BTreeMap<u32, Symbol>,
    ) -> Self {
        let file_name = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        Self {
            input: InputState::default(),
            instance,
            solver: LayoutSolver::new(),
            state: ViewState::Running { hot_frames: 0 },
            path,
            file_name,
            image,
            symbols,
        }
    }

    pub fn open(path: &Path) -> Result<Self, String> {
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
        let instance = create_instance(path, &image)?;
        Ok(Self::new(
            path.to_path_buf(),
            image,
            instance,
            read_symbols(path),
        ))
    }

    pub fn duplicate(&self) -> Result<Self, String> {
        let instance = create_instance(&self.path, &self.image)?;
        Ok(Self::new(
            self.path.clone(),
            self.image.clone(),
            instance,
            self.symbols.clone(),
        ))
    }

    pub fn get_path(&self) -> &Path {
        &self.path
    }

    pub fn get_file_name(&self) -> &str {
        &self.file_name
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

    pub fn render(&mut self, context: FrameContext, timings: &mut FrameTimings) {
        let guest_started = Instant::now();
        let result = self.instance.run_render(context);
        timings.guest_us = calculate_elapsed_us(guest_started);
        timings.guest_instructions = result.unwrap_or(0);
        self.state = update_after_render(&self.state, result);
        if result.is_err() {
            return;
        }
        let pass0_started = Instant::now();
        if let Err(error) = self
            .solver
            .capture_and_validate_pass0(&self.instance.view())
        {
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
        let solved = self.solver.solve(
            view_rect,
            self.input.scroll_y,
            mouse_x,
            mouse_y,
            Some(&self.instance.view()),
            atlas,
            out_primitives,
        );
        solved.unwrap_or_else(|error| {
            if !matches!(self.state, ViewState::Failed(_)) {
                self.state = ViewState::Failed(ViewError::Layout(error));
            }
            LayoutSolveResult::default()
        })
    }

    pub fn reload(&mut self) {
        self.input = InputState::default();
        match create_instance(&self.path, &self.image) {
            Ok(instance) => {
                self.instance = instance;
                self.solver.clear();
                self.state = ViewState::Running { hot_frames: 0 };
            }
            Err(message) => self.state = ViewState::Failed(ViewError::Sandbox(message)),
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

    fn format_location(&self, pc: u32) -> String {
        let symbol = self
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

fn create_instance(path: &Path, image: &[u8]) -> Result<NakInstance, String> {
    let verified = verify_nak(image)
        .map_err(|error| format!("{} fails verification: {error:?}", path.display()))?;
    NakInstance::new(&verified)
        .map_err(|error| format!("cannot reserve the guest sandbox: {error}"))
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
        let mut view = View::new(PathBuf::new(), image, instance, BTreeMap::new());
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
}
