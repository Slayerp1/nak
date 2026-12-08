//! Arithmetic between logical pixels and the device pixels of a display scale, for one length and for the lengths of an
//! element. The one `unsafe` block of the file holds SSE2 operations on values and touches no memory.

#[cfg(target_arch = "x86_64")]
use core::arch::x86_64::{
    __m128i, _mm_add_epi16, _mm_adds_epu16, _mm_and_si128, _mm_andnot_si128, _mm_cmpeq_epi16, _mm_insert_epi16,
    _mm_mulhi_epu16, _mm_mullo_epi16, _mm_or_si128, _mm_set_epi16, _mm_set1_epi16, _mm_setzero_si128, _mm_sub_epi16,
    _mm_xor_si128,
};
#[cfg(target_arch = "x86_64")]
use core::mem;

use crate::layout::resolve_font_size;
use nak_abi::element::{FONT_PX_MASK, LAYOUT_WIDTH_PERMILLE, UiElement};
use nak_abi::event::SUBPX_PER_UNIT;
use nak_abi::frame::DEFAULT_SCALE_PERMILLE;

pub(crate) const MIN_SCALE_PERMILLE: u16 = 250;
pub(crate) const MAX_SCALE_PERMILLE: u16 = 10_000;
/// The zooms of a page and of the interface, in percent, smallest first.
pub const ZOOM_STEPS: [u16; 12] = [50, 60, 70, 80, 90, 100, 110, 120, 130, 150, 175, 200];
pub const DEFAULT_ZOOM_PCT: u16 = 100;
/// The progress of a track at its ceil, 1 in 16.16.
pub const CQ_PROGRESS_ONE: u32 = 1 << 16;
#[cfg(target_arch = "x86_64")]
const FACTOR_SHIFT: u32 = 26;
#[cfg(target_arch = "x86_64")]
const LENGTHS_START: usize = mem::offset_of!(UiElement, width);
#[cfg(target_arch = "x86_64")]
const LENGTHS_END: usize = mem::offset_of!(UiElement, bg_color);
#[cfg(target_arch = "x86_64")]
const _: () = assert!(
    LENGTHS_END - LENGTHS_START == size_of::<__m128i>()
        && mem::offset_of!(UiElement, height) == LENGTHS_START + 2
        && mem::offset_of!(UiElement, padding) == LENGTHS_START + 4
        && mem::offset_of!(UiElement, font_size) == LENGTHS_START + 12
        && mem::offset_of!(UiElement, gap) == LENGTHS_START + 14,
    "width, height, the four paddings, font_size and gap are eight u16 in a row"
);

/// A stored scale, with 0 read as `DEFAULT_SCALE_PERMILLE`.
pub const fn resolve_scale_permille(scale_permille: u16) -> u16 {
    if scale_permille == 0 {
        DEFAULT_SCALE_PERMILLE
    } else {
        scale_permille
    }
}

pub fn compose_scale(display_scale_permille: u16, zoom_pct: u16) -> u16 {
    let scale = u32::from(display_scale_permille) * u32::from(zoom_pct) / 100;
    scale.clamp(MIN_SCALE_PERMILLE.into(), MAX_SCALE_PERMILLE.into()) as u16
}

pub fn calculate_zoom_step(zoom_pct: u16, steps: i32) -> u16 {
    let below = ZOOM_STEPS.partition_point(|&step| step <= zoom_pct);
    let index = below as i64 - 1 + i64::from(steps);
    let index = index.clamp(0, ZOOM_STEPS.len() as i64 - 1) as usize;
    ZOOM_STEPS[index]
}

/// The step closest to `zoom_pct`, the larger one when two are as close.
pub fn calculate_nearest_zoom_step(zoom_pct: u16) -> u16 {
    let above = ZOOM_STEPS.partition_point(|&step| step < zoom_pct);
    let Some(&upper) = ZOOM_STEPS.get(above) else {
        return ZOOM_STEPS[ZOOM_STEPS.len() - 1];
    };
    match above.checked_sub(1).map(|index| ZOOM_STEPS[index]) {
        Some(lower) if zoom_pct - lower < upper - zoom_pct => lower,
        _ => upper,
    }
}

/// The device pixels of a length of `px` logical pixels, `floor(px * scale_permille / 1000)` up to `u32::MAX`.
pub const fn to_device_px(px: u32, scale_permille: u16) -> u32 {
    let device_px = px as u64 * scale_permille as u64 / DEFAULT_SCALE_PERMILLE as u64;
    if device_px > u32::MAX as u64 {
        u32::MAX
    } else {
        device_px as u32
    }
}

/// The device pixels of a size whose 0 means automatic or none, at least 1 when `px` is not 0.
pub const fn to_device_size(px: u32, scale_permille: u16) -> u32 {
    let device_px = to_device_px(px, scale_permille);
    if px != 0 && device_px == 0 { 1 } else { device_px }
}

/// The font size a solve at `scale_permille` draws `font_size` at, with the default size for a size of 0 and every bit
/// above the size kept.
#[inline(always)]
pub fn to_device_font_size(font_size: u16, scale_permille: u16) -> u16 {
    let font_px = resolve_font_size(font_size) & FONT_PX_MASK;
    let font_px = to_device_px(font_px.into(), scale_permille).clamp(1, FONT_PX_MASK.into()) as u16;
    (font_size & !FONT_PX_MASK) | font_px
}

#[inline(always)]
pub fn scale_element(element: &UiElement, scale_permille: u16) -> UiElement {
    #[cfg(target_arch = "x86_64")]
    {
        scale_element_sse2(element, scale_permille)
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        scale_element_by_field(element, scale_permille)
    }
}

/// The progress in 16.16 of a track for an inner width of `inner_w`, all in logical pixels, which is 0 up to `floor`, 1
/// from `ceil` on, and a smoothstep between them or a straight line with `is_linear`. Pass 0 keeps `floor` below `ceil`
/// in a guest frame, and a `ceil` at or below `floor` counts as one pixel above it.
pub fn calculate_cq_progress(inner_w: i64, floor: u16, ceil: u16, is_linear: bool) -> u32 {
    let one = u64::from(CQ_PROGRESS_ONE);
    let [floor, ceil] = [floor, ceil].map(i64::from);
    let ceil = ceil.max(floor + 1);
    let t = (inner_w.clamp(floor, ceil) - floor) as u64 * one / (ceil - floor) as u64;
    // `t * t` reaches 2^32 at 1, so the smoothstep stays inside `u64` up to 2^48
    let eased = if is_linear {
        t
    } else {
        (t * t * (3 * one - 2 * t)) >> 32
    };
    eased as u32
}

/// The pixels of a length at the 16.16 `progress` of its track, `floor_px` at 0 and `full_px` at 1, rounded down, with a
/// `floor_px` below or above `full_px`.
pub fn calculate_cq_length(floor_px: u32, full_px: u32, progress: u32) -> u32 {
    let [floor_px, full_px] = [floor_px, full_px].map(i64::from);
    (floor_px + (((full_px - floor_px) * i64::from(progress)) >> 16)) as u32
}

/// The device pixels at `to_permille` of `device_px` at `from_permille`, rounded to the nearest, so a scroll taken back and
/// forth between two scales stays where it was.
pub fn rescale_device_px(device_px: i32, from_permille: u16, to_permille: u16) -> i32 {
    let [from, to] = [from_permille, to_permille].map(i64::from);
    let rescaled = (i64::from(device_px) * to + from / 2).div_euclid(from);
    rescaled.clamp(i32::MIN.into(), i32::MAX.into()) as i32
}

/// The largest logical size whose device pixels fit in `device_px`, and 0 for a device size of 0. A box of this size fits
/// the device size and fills it whenever a logical size converts to it exactly.
pub fn to_logical_size(device_px: i64, scale_permille: u16) -> i64 {
    if device_px <= 0 {
        return 0;
    }
    let scale = i64::from(scale_permille);
    ((device_px + 1) * i64::from(DEFAULT_SCALE_PERMILLE) - 1).div_euclid(scale)
}

/// The logical pixels of a device position or scroll, rounded up.
pub fn to_logical_offset(device_px: i64, scale_permille: u16) -> i64 {
    -(-device_px * i64::from(DEFAULT_SCALE_PERMILLE)).div_euclid(scale_permille.into())
}

/// The sixteenths of a logical pixel of a device position, rounded down, so a sixteenth divided by 16 is the logical pixel
/// a whole position gives.
pub fn to_logical_subpx(device_px: i64, scale_permille: u16) -> i64 {
    let subpx = i64::from(SUBPX_PER_UNIT) * i64::from(DEFAULT_SCALE_PERMILLE);
    (device_px * subpx).div_euclid(scale_permille.into())
}

#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn scale_element_sse2(element: &UiElement, scale_permille: u16) -> UiElement {
    // The rounded factor adds under 2^-10 of a pixel to a `u16`, so one multiply gives the floor of `to_device_px`
    let factor = (u64::from(scale_permille) << FACTOR_SHIFT).div_ceil(DEFAULT_SCALE_PERMILLE.into());
    let to_px = |px: u32| ((u64::from(px) * factor) >> FACTOR_SHIFT) as u32;
    let to_line = |px: u8| {
        let device_px = to_px(px.into());
        let device_px = if px != 0 && device_px == 0 { 1 } else { device_px };
        device_px.min(u8::MAX.into()) as u8
    };
    let keeps_width = (element.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0;
    let font_px = resolve_font_size(element.font_size) & FONT_PX_MASK;
    let font_px = to_px(font_px.into()).clamp(1, FONT_PX_MASK.into()) as u16;
    let font_size = (element.font_size & !FONT_PX_MASK) | font_px;
    let bytes: &[u8; size_of::<UiElement>()] = bytemuck::cast_ref(element);
    #[expect(
        clippy::unwrap_used,
        reason = "the range and the array take their lengths from the same two constants"
    )]
    let lengths: [u8; LENGTHS_END - LENGTHS_START] = bytes[LENGTHS_START..LENGTHS_END].try_into().unwrap();
    let lengths = scale_lengths(lengths, scale_permille, keeps_width, font_size);
    let mut scaled = *element;
    let bytes: &mut [u8; size_of::<UiElement>()] = bytemuck::cast_mut(&mut scaled);
    bytes[LENGTHS_START..LENGTHS_END].copy_from_slice(&lengths);
    scaled.corner_radius = to_px(element.corner_radius.into()).min(u16::MAX.into()) as u16;
    scaled.border_width = to_line(element.border_width);
    scaled.shadow_blur = to_line(element.shadow_blur);
    scaled
}

// With `scale = 1000 * whole + rest` the floor of `px * scale / 1000` is `px * whole` plus the high 32 bits of
// `px * ceil(rest * 2^32 / 1000)`, exact for every `u16`. The product is taken in two 16 bit halves with one carry.
// @SAFETY SSE2 is part of every x86_64 target, and every operation of the block takes values and gives a value
#[cfg(target_arch = "x86_64")]
#[inline(always)]
fn scale_lengths(
    lengths: [u8; LENGTHS_END - LENGTHS_START],
    scale_permille: u16,
    keeps_width: bool,
    font_size: u16,
) -> [u8; LENGTHS_END - LENGTHS_START] {
    let unit = u64::from(DEFAULT_SCALE_PERMILLE);
    let whole = scale_permille / DEFAULT_SCALE_PERMILLE;
    let fraction = (u64::from(scale_permille % DEFAULT_SCALE_PERMILLE) << 32).div_ceil(unit);
    let px: __m128i = bytemuck::cast(lengths);
    let device_px = unsafe {
        let zero = _mm_setzero_si128();
        let ones = _mm_set1_epi16(-1);
        let whole = _mm_set1_epi16(whole as i16);
        let fraction_high = _mm_set1_epi16((fraction >> 16) as i16);
        let fraction_low = _mm_set1_epi16(fraction as i16);
        let low = _mm_mullo_epi16(px, fraction_high);
        let carried = _mm_mulhi_epu16(px, fraction_low);
        let has_no_carry = _mm_cmpeq_epi16(_mm_adds_epu16(low, carried), _mm_add_epi16(low, carried));
        let high = _mm_mulhi_epu16(px, fraction_high);
        let fraction_px = _mm_sub_epi16(_mm_add_epi16(high, has_no_carry), ones);
        let fits = _mm_cmpeq_epi16(_mm_mulhi_epu16(px, whole), zero);
        let whole_px = _mm_or_si128(_mm_mullo_epi16(px, whole), _mm_xor_si128(fits, ones));
        let device_px = _mm_adds_epu16(whole_px, fraction_px);
        let is_lost = _mm_andnot_si128(_mm_cmpeq_epi16(px, zero), _mm_cmpeq_epi16(device_px, zero));
        let sizes = _mm_set_epi16(0, 0, 0, 0, 0, 0, 1, 1);
        let device_px = _mm_or_si128(device_px, _mm_and_si128(is_lost, sizes));
        let kept = _mm_set_epi16(0, 0, 0, 0, 0, 0, 0, -i16::from(keeps_width));
        let device_px = _mm_or_si128(_mm_andnot_si128(kept, device_px), _mm_and_si128(kept, px));
        _mm_insert_epi16(device_px, i32::from(font_size), 6)
    };
    bytemuck::cast(device_px)
}

#[cfg(any(test, not(target_arch = "x86_64")))]
fn scale_element_by_field(element: &UiElement, scale_permille: u16) -> UiElement {
    let to_length = |px: u16| to_device_px(px.into(), scale_permille).min(u16::MAX.into()) as u16;
    let to_size = |px: u16| to_device_size(px.into(), scale_permille).min(u16::MAX.into()) as u16;
    let to_line = |px: u8| to_device_size(px.into(), scale_permille).min(u8::MAX.into()) as u8;
    let width = if (element.layout_flags & LAYOUT_WIDTH_PERMILLE) != 0 {
        element.width
    } else {
        to_size(element.width)
    };
    UiElement {
        width,
        height: to_size(element.height),
        padding: element.padding.map(to_length),
        font_size: to_device_font_size(element.font_size, scale_permille),
        gap: to_length(element.gap),
        corner_radius: to_length(element.corner_radius),
        border_width: to_line(element.border_width),
        shadow_blur: to_line(element.shadow_blur),
        ..*element
    }
}

#[cfg(test)]
mod tests;
