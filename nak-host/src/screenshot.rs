#![forbid(unsafe_code)]

use std::fs;
use std::path::Path;
use std::sync::mpsc::Receiver;

use ash::vk;
use png::{BitDepth, ColorType, Encoder, EncodingError};

use crate::glyphs::HostFonts;
use crate::gpu_primitive::GpuPrimitive;
use crate::input_region::HostEnvironment;
use crate::layout::{ClipRect, LayoutSolveResult};
use crate::net::{LoadPayload, LoadResult};
use crate::pins::PinStore;
use crate::renderer::{FrameSlot, ImageTable, VulkanBase};
use crate::scale::to_logical_size;
use crate::settings::SettingsState;
use crate::view::{FrameTimings, NO_POINTER, View};
use nak_abi::frame::{DEFAULT_SCALE_PERMILLE, FrameContext};

pub const DEFAULT_PAGE_SIZE: PageSize = PageSize {
    width: 1280,
    height: 800,
};
const SIZE_SEPARATOR: char = 'x';
const RING_SLOT: usize = 0;
const BGRA_BYTES: usize = 4;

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
            let device = (u32::from(side) * u32::from(scale_permille)
                + u32::from(DEFAULT_SCALE_PERMILLE) / 2)
                / u32::from(DEFAULT_SCALE_PERMILLE);
            u16::try_from(device.max(1)).ok()
        };
        Some(Self {
            width: to_device(self.width)?,
            height: to_device(self.height)?,
        })
    }
}

pub fn wait_for_load(view: &mut View, loads: &Receiver<LoadResult>, pins: &mut PinStore) {
    while view.is_loading() {
        let Ok(result) = loads.recv() else {
            return;
        };
        if let LoadPayload::Load(outcome) = result.payload
            && view.holds_load_ticket(result.ticket)
        {
            view.finish_load(outcome, pins);
        }
    }
}

/// Renders the opening frame of the View at `scale_permille`, draws it into an offscreen image of the device pixels of the
/// page size and writes that image to `path` as an RGB PNG.
pub fn write_screenshot(
    view: &mut View,
    base: &mut VulkanBase,
    settings: &SettingsState,
    page_size: PageSize,
    scale_permille: u16,
    path: &Path,
) -> Result<(), String> {
    let PageSize { width, height } = page_size;
    let size = page_size.to_device(scale_permille).ok_or_else(|| {
        format!("the page of {width}x{height} passes 65535 device pixels on a side at this scale")
    })?;
    view.set_scale(scale_permille);
    let [viewport_w, viewport_h] = [size.width, size.height]
        .map(|side| to_logical_size(side.into(), scale_permille).min(u16::MAX.into()) as u16);
    let context = FrameContext {
        viewport_w,
        viewport_h,
        scale_permille,
        mouse_x: NO_POINTER,
        mouse_y: NO_POINTER,
        ..FrameContext::default()
    };
    let mut timings = FrameTimings::default();
    let mut fonts = HostFonts::new();
    // @INVARIANT A screenshot gets the environment of no user, so the same page gives the same picture on every machine
    view.start_guest_input(&HostEnvironment::default());
    let metrics = &mut fonts.metrics;
    if let Some(job) = view.dispatch_render(context, true, settings, metrics, &mut timings) {
        let job = view.run_inline_job(job);
        view.adopt_render(job, None, &mut timings);
    }
    if let Some(banner) = view.get_banner() {
        return Err(format!("{}: {}", view.get_address(), banner.text));
    }
    let extent = vk::Extent2D {
        width: size.width.into(),
        height: size.height.into(),
    };
    let page_rect = ClipRect::from_viewport(0, 0, size.width.into(), size.height.into());
    let mut pixels = Vec::new();
    let mut has_deferred_pictures = true;
    while has_deferred_pictures {
        pixels = base
            .render_offscreen(RING_SLOT, extent, |slot| {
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
                let solved = solve_and_decode_pictures(
                    view, page_rect, &mut fonts, images, staging, primitives,
                );
                view.place_images(images, staging, primitives);
                view.stage_decoded_images(images, staging, primitives);
                has_deferred_pictures = images.has_deferred_pictures();
                fonts.glyphs.write_staged(glyph_pages);
                solved.emitted_primitives
            })
            .map_err(|error| format!("cannot draw the page, {error}"))?;
    }
    let png = encode_png(size, &convert_bgra_to_rgb(&pixels))
        .map_err(|error| format!("cannot encode the PNG, {error}"))?;
    fs::write(path, png).map_err(|error| format!("cannot write {}: {error}", path.display()))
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
        if view.move_catalog_rows() {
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
