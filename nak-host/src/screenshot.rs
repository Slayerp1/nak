#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use ash::vk;
use png::{BitDepth, ColorType, Encoder, EncodingError};

use crate::glyphs::HostFonts;
use crate::gpu_primitive::GpuPrimitive;
use crate::input_region::HostEnvironment;
use crate::layout::{ClipRect, LayoutSolveResult};
use crate::net::{NetEvent, NetEventKind};
use crate::pins::PinStore;
use crate::renderer::{FrameSlot, ImageTable, VulkanBase};
use crate::scale::to_logical_size;
use crate::settings::SettingsState;
use crate::shell::Shell;
use crate::view::path_images::CopyHeader;
use crate::view::{FrameTimings, NO_POINTER, View, limit_path_copies};
use nak_abi::frame::{DEFAULT_SCALE_PERMILLE, FrameContext};

pub const DEFAULT_PAGE_SIZE: PageSize = PageSize {
    width: 1280,
    height: 800,
};
const SIZE_SEPARATOR: char = 'x';
const RING_SLOT: usize = 0;
const BGRA_BYTES: usize = 4;
const SETTLE_WAIT: Duration = Duration::from_secs(10);
#[cfg(debug_assertions)]
const PAGE_TEXT_VARIABLE: &str = "NAK_E2E_PAGE_TEXT";

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PageSize {
    pub width: u16,
    pub height: u16,
}

impl PageSize {
    pub fn parse(text: &str) -> Option<Self> {
        let (width, height) = text.split_once(SIZE_SEPARATOR)?;
        let size = Self {
            width: width.parse().ok()?,
            height: height.parse().ok()?,
        };
        (size.width > 0 && size.height > 0).then_some(size)
    }

    /// The device pixels of a page of this logical size at `scale_permille`, rounded to the nearest like the size of a
    /// window and at least 1 on a side, or `None` when a side passes `u16::MAX`.
    pub fn to_device(self, scale_permille: u16) -> Option<Self> {
        let to_device = |side: u16| {
            let device = (u32::from(side) * u32::from(scale_permille) + u32::from(DEFAULT_SCALE_PERMILLE) / 2)
                / u32::from(DEFAULT_SCALE_PERMILLE);
            u16::try_from(device.max(1)).ok()
        };
        Some(Self {
            width: to_device(self.width)?,
            height: to_device(self.height)?,
        })
    }
}

pub fn wait_for_load(view: &mut View, loads: &Receiver<NetEvent>, pins: &mut PinStore) {
    while view.is_loading() {
        let Ok(result) = loads.recv() else {
            return;
        };
        if let NetEventKind::Load(outcome) = result.kind
            && view.holds_load_ticket(result.ticket)
        {
            view.complete_load(outcome, pins, false);
        }
    }
}

/// Renders the opening frame of `view` at `scale_permille`, settles guest calls and visible path pictures for up to
/// `SETTLE_WAIT`, draws the page into an offscreen device-pixel image, and writes it to `path` as an RGB PNG.
pub fn write_screenshot(
    view: &mut View,
    base: &mut VulkanBase,
    settings: &SettingsState,
    loads: &Receiver<NetEvent>,
    page_size: PageSize,
    scale_permille: u16,
    path: &Path,
) -> Result<(), String> {
    write_scene(
        Scene::Page(view, settings),
        base,
        loads,
        page_size,
        scale_permille,
        path,
    )
}

/// Writes the opening frame of `shell` with its bars around the page, sized to `window_size`. Network events for
/// the active page are read from `loads`.
pub fn write_window_screenshot(
    shell: &mut Shell,
    base: &mut VulkanBase,
    loads: &Receiver<NetEvent>,
    window_size: PageSize,
    scale_permille: u16,
    path: &Path,
) -> Result<(), String> {
    write_scene(Scene::Window(shell), base, loads, window_size, scale_permille, path)
}

fn write_scene(
    mut scene: Scene<'_>,
    base: &mut VulkanBase,
    loads: &Receiver<NetEvent>,
    page_size: PageSize,
    scale_permille: u16,
    path: &Path,
) -> Result<(), String> {
    let PageSize { width, height } = page_size;
    let size = page_size
        .to_device(scale_permille)
        .ok_or_else(|| format!("the page of {width}x{height} passes 65535 device pixels on a side at this scale"))?;
    let [viewport_width, viewport_height] =
        [size.width, size.height].map(|side| to_logical_size(side.into(), scale_permille).min(u16::MAX.into()) as u16);
    let context = FrameContext {
        viewport_width,
        viewport_height,
        scale_permille,
        pointer_x: NO_POINTER,
        pointer_y: NO_POINTER,
        ..FrameContext::default()
    };
    let mut timings = FrameTimings::default();
    let mut fonts = HostFonts::new();
    match &mut scene {
        Scene::Page(view, settings) => {
            view.set_scale(scale_permille);
            // @INVARIANT A screenshot gets the environment of no user apart from the dark flag of its theme, so the same
            // arguments and the same data folder give the same picture on every machine
            let environment = HostEnvironment {
                env_flags: settings.theme().env_flags(),
                ..HostEnvironment::default()
            };
            view.start_guest_input(&environment);
            view.render_without_hold(context, true, settings, &mut timings);
        }
        Scene::Window(shell) => {
            shell.set_scale(scale_permille);
            shell.render_opening_frame(size.width.into(), size.height.into());
        }
    }
    let extent = vk::Extent2D {
        width: size.width.into(),
        height: size.height.into(),
    };
    let page_rect = ClipRect::from_viewport(0, 0, size.width.into(), size.height.into());
    let mut pixels;
    let mut has_deferred_pictures = true;
    scene.view_mut().skip_index_retry();
    let settle_until = Instant::now() + SETTLE_WAIT;
    let mut is_connected = true;
    loop {
        let view = scene.view_mut();
        if let Some(banner) = view.build_banner() {
            if view.has_failed_load() {
                return Err(banner.text);
            }
            return Err(format!("{}: {}", view.format_address(), banner.text));
        }
        pixels = base
            .render_offscreen(RING_SLOT, extent, |mut slot| match &mut scene {
                Scene::Page(view, settings) => {
                    let FrameSlot {
                        primitives,
                        glyph_pages,
                        images,
                        staging,
                        frame,
                        ..
                    } = slot;
                    fonts.start_frame(frame, None);
                    view.input.scrolls.draws_scrollbars = false;
                    let solved = solve_and_decode_pictures(view, page_rect, &mut fonts, images, staging, primitives);
                    view.place_images(images, staging, primitives);
                    view.stage_decoded_images(images, staging, primitives);
                    let may_start = limit_path_copies(&mut [&mut **view], settings.values.picture_memory_bytes);
                    view.start_picture_fetches(Instant::now(), may_start);
                    has_deferred_pictures = images.has_deferred_pictures();
                    fonts.glyphs.write_staged(glyph_pages);
                    solved.emitted_primitives
                }
                Scene::Window(shell) => {
                    let primitive_count = shell.render_frame(&mut slot).primitive_count;
                    // The decode threads of the Shell answer at their own pace, so the picture decodes its requests on
                    // this thread like the picture of a page. A picture by path whose body has not arrived has a
                    // request without a source, and a frame drawn again does not bring the body
                    let view = shell.active_view_mut();
                    let requests = view.decode_requests();
                    let has_sources = requests
                        .iter()
                        .any(|request| view.find_decode_source(request).is_some());
                    view.decode_requested_pictures();
                    has_deferred_pictures = slot.images.has_deferred_pictures() || has_sources;
                    primitive_count
                }
            })
            .map_err(|error| format!("cannot draw the page, {error}"))?;
        let view = scene.view_mut();
        let now = Instant::now();
        match find_settle(view, has_deferred_pictures, is_connected, now, settle_until) {
            Settle::Render => {
                if let Scene::Page(view, settings) = &mut scene {
                    view.render_without_hold(context, false, settings, &mut timings);
                }
            }
            Settle::Wait => is_connected = take_network_events(view, loads, now, settle_until),
            Settle::Draw => {}
            Settle::Done => break,
        }
    }
    #[cfg(debug_assertions)]
    write_page_text(scene.view_mut())?;
    let png =
        encode_png(size, &convert_bgra_to_rgb(&pixels)).map_err(|error| format!("cannot encode the PNG, {error}"))?;
    fs::write(path, png).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

// Debug-only end-to-end test seam (absent from release builds): writes each non-empty frame text on its own line.
#[cfg(debug_assertions)]
fn write_page_text(view: &View) -> Result<(), String> {
    let Some(path) = std::env::var_os(PAGE_TEXT_VARIABLE) else {
        return Ok(());
    };
    let solver = view.solver();
    let texts: Vec<&str> = (0..solver.elements().len())
        .map(|index| solver.element_text(index))
        .filter(|text| !text.is_empty())
        .collect();
    fs::write(path, texts.join("\n")).map_err(|error| format!("cannot write the text of the page, {error}"))
}

enum Scene<'a> {
    Page(&'a mut View, &'a SettingsState),
    Window(&'a mut Shell),
}

impl Scene<'_> {
    fn view_mut(&mut self) -> &mut View {
        match self {
            Self::Page(view, _) => view,
            Self::Window(shell) => shell.active_view_mut(),
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Settle {
    Render,
    Wait,
    Draw,
    Done,
}

// A completion the guest did not read goes to it ahead of a wait, which the completion would hold for the whole settle
fn find_settle(view: &View, has_deferred_pictures: bool, is_connected: bool, now: Instant, until: Instant) -> Settle {
    let is_settling = now < until;
    if is_settling && view.has_unsent_completions() {
        Settle::Render
    } else if is_settling && is_connected && view.waits_for_network() {
        Settle::Wait
    } else if has_deferred_pictures {
        Settle::Draw
    } else {
        Settle::Done
    }
}

// Returns whether the network thread still holds the sender, since a dropped one answers every wait at once
fn take_network_events(view: &mut View, loads: &Receiver<NetEvent>, now: Instant, until: Instant) -> bool {
    let wait_until = view.find_picture_retry().map_or(until, |retry| retry.min(until));
    let (first, waited_to) = match loads.recv_timeout(wait_until.saturating_duration_since(now)) {
        Ok(result) => (Some(result), now),
        Err(RecvTimeoutError::Timeout) => (None, wait_until.max(now)),
        Err(RecvTimeoutError::Disconnected) => return false,
    };
    for result in first.into_iter().chain(loads.try_iter()) {
        if !view.holds_load_ticket(result.ticket) {
            continue;
        }
        match result.kind {
            NetEventKind::Call(call) => {
                view.complete_call(result.ticket, call);
            }
            NetEventKind::PicturePrefix(prefix) => {
                view.complete_picture_prefix(result.ticket, &prefix);
            }
            NetEventKind::Load(_) | NetEventKind::Symbols(_) | NetEventKind::FilesChanged { .. } => {}
        }
    }
    for job in view.take_path_headers(usize::MAX) {
        view.accept_path_header(job.id, CopyHeader::read(job.copy_serial, &job.bytes));
    }
    view.wake_picture_retries(waited_to);
    true
}

/// Solves the page and decodes on this thread the pictures its placement asks for. A body that fails breaks its picture
/// for good and solves the page again, which can bring in pictures the placement before left out, so the loop ends.
pub(crate) fn solve_and_decode_pictures(
    view: &mut View,
    page_rect: ClipRect,
    fonts: &mut HostFonts,
    images: &mut ImageTable,
    staging: &mut [u8],
    primitives: &mut [GpuPrimitive],
) -> LayoutSolveResult {
    let pointer = NO_POINTER.into();
    loop {
        let mut solved = view.solve(page_rect, pointer, pointer, fonts, primitives);
        if view.update_catalog_rows() {
            solved = view.solve(page_rect, pointer, pointer, fonts, primitives);
        }
        view.place_images(images, staging, primitives);
        if !view.decode_requested_pictures() {
            return solved;
        }
    }
}

// The window shows the page opaque over the clear color, so the PNG drops the alpha channel
fn convert_bgra_to_rgb(pixels: &[u8]) -> Vec<u8> {
    pixels
        .as_chunks::<BGRA_BYTES>()
        .0
        .iter()
        .flat_map(|&[blue, green, red, _]| [red, green, blue])
        .collect()
}

fn encode_png(size: PageSize, rgb: &[u8]) -> Result<Vec<u8>, EncodingError> {
    let mut bytes = Vec::new();
    let mut encoder = Encoder::new(&mut bytes, size.width.into(), size.height.into());
    encoder.set_color(ColorType::Rgb);
    encoder.set_depth(BitDepth::Eight);
    let mut writer = encoder.write_header()?;
    writer.write_image_data(rgb)?;
    writer.finish()?;
    Ok(bytes)
}

#[cfg(test)]
mod tests;
