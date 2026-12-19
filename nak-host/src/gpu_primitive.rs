//! The instance record that Pass 4 of the layout solver writes and `uber_ui.slang` draws.

use bytemuck::{Pod, Zeroable};

/// SDF rounded box with solid inner border and optional inline drop shadow.
pub const PRIM_KIND_BOX: u32 = 0;
/// 1D grayscale glyph (1 byte/px coverage in `AtlasBuffer`, premultiplied with `bg_color`).
pub const PRIM_KIND_GLYPH_GRAY: u32 = 1;
/// A GPU image sampled into the SDF box, the slot of the image in bits 0 to 23 of `kind_and_offset`, composited over
/// `bg_color` under the border and multiplied by the opacity. `shadow_blur` holds the low 16 bits of the drawn width and
/// height in device pixels, and `border_width_and_sides` their high 4 bits in bits 24 to 31, the opacity in bits 12 to 19
/// and the nearest sampler in bit 20. The drawn size is centered on the box.
pub const PRIM_KIND_IMAGE: u32 = 2;
/// The largest drawn width or height of a `PRIM_KIND_IMAGE` in device pixels, the 20 bits its fields hold.
pub const MAX_IMAGE_DEST: u32 = 0xF_FFFF;
/// The slot of a `PRIM_KIND_IMAGE` whose picture has no GPU image yet. It samples nothing, so the primitive draws the
/// box with its `bg_color` and its border at its opacity.
pub const IMAGE_SLOT_NONE: u32 = 0xFF_FFFF;
/// Standalone SDF drop shadow (uses `bg_color` for shadow color/alpha), drawn outside its box only, as the shadow of a
/// `PRIM_KIND_BOX` is. Pass 4 draws it before a picture with a `shadow_blur`, so the transparent pixels of the picture
/// show what lies under its box.
pub const PRIM_KIND_SHADOW: u32 = 3;
/// A part of a color picker, the `COLOR_FIELD_*` part in bits 0 to 23 of `kind_and_offset` and its color in `bg_color`.
pub const PRIM_KIND_COLOR_FIELD: u32 = 4;

/// 48-byte GPU instance record written directly into mapped VRAM by Pass 4 of the Host layout solver. A picture is one
/// `PRIM_KIND_IMAGE`, after a `PRIM_KIND_SHADOW` when it has a `shadow_blur`.
// @PERF `align(16)` keeps `size_of == 48` (`3 * 16B`, matching the scalar layout stride of Slang) and allows 128-bit
// SIMD stores (`xmm` / `vec4`) into the mapped Vulkan BDA buffer.
// @INVARIANT Matches `struct GpuPrimitive` in `nak-host/shaders/uber_ui.slang` byte for byte.
#[rustfmt::skip]
#[repr(C, align(16))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuPrimitive {
    /// Top-left primitive origin `[x, y]` in physical device pixels.
    pub pos                    : [f32; 2],
    /// Primitive extent `[width, height]` in physical device pixels.
    pub size                   : [f32; 2],
    /// Straight-alpha `0xRRGGBBAA` fill, glyph tint, or shadow color unpacked in the shader.
    pub bg_color               : u32,
    /// Straight-alpha `0xRRGGBBAA` inner border color unpacked in the shader.
    pub border_color           : u32,
    /// Corner radius in physical device pixels.
    pub radius                 : f32,
    /// `f32::to_bits` of the blur in device pixels for `PRIM_KIND_BOX` and `PRIM_KIND_SHADOW`, and the drawn size of a
    /// `PRIM_KIND_IMAGE`.
    pub shadow_blur            : u32,
    /// Packed clip-rect minimum corner `x | (y << 16)` in device pixels.
    pub clip_min_xy            : u32,
    /// Packed clip-rect maximum corner `x | (y << 16)` in device pixels.
    pub clip_max_xy            : u32,
    /// Packed `PRIM_KIND_*` in bits `24..32` and 24-bit glyph atlas offset or bindless image slot in `0..24`.
    pub kind_and_offset        : u32,
    /// The width in device pixels in bits 0 to 7 and the `BORDER_*` sides it draws in bits 8 to 11, where 0 draws all four.
    pub border_width_and_sides : u32,
}

impl GpuPrimitive {
    /// Packs device-pixel `[x, y]` coordinates into a single `u32` for `clip_min_xy` or `clip_max_xy`.
    #[inline]
    pub const fn pack_xy(x: u16, y: u16) -> u32 {
        (x as u32) | ((y as u32) << 16)
    }

    /// Packs an 8-bit `PRIM_KIND_*` discriminant and 24-bit atlas byte offset or image slot.
    #[inline]
    pub const fn pack_kind_and_offset(kind: u32, offset_or_slot: u32) -> u32 {
        ((kind & 0xFF) << 24) | (offset_or_slot & 0x00FF_FFFF)
    }

    /// Packs an 8-bit device-pixel border width and 4-bit `BORDER_*` side mask.
    #[inline]
    pub const fn pack_border_width_and_sides(width: u8, sides: u8) -> u32 {
        (width as u32) | (((sides & 0xF) as u32) << 8)
    }

    /// Packs the low 16 bits of `[width, height]` drawn image size into `shadow_blur` for `PRIM_KIND_IMAGE`.
    #[inline]
    pub const fn pack_image_dest(dest: [u32; 2]) -> u32 {
        (dest[0] & 0xFFFF) | (dest[1] & 0xFFFF) << 16
    }

    /// Packs high 4-bit image extents, 8-bit opacity, and nearest-sampler bit into `border_width_and_sides`.
    #[inline]
    pub const fn pack_image_fields(dest: [u32; 2], opacity: u8, is_nearest: bool) -> u32 {
        let dest_high = (dest[0] >> 16 & 0xF) | (dest[1] >> 16 & 0xF) << 4;
        (opacity as u32) << 12 | (is_nearest as u32) << 20 | dest_high << 24
    }

    // @INVARIANT Matches the quad of `vs_main`, so the pixel budget of a solve counts what the GPU shades
    pub fn calculate_drawn_area(&self) -> u64 {
        let kind = self.kind_and_offset >> 24;
        let blur = f32::from_bits(self.shadow_blur);
        let pad = if (kind == PRIM_KIND_BOX && blur > 0.0) || kind == PRIM_KIND_SHADOW {
            blur.max(0.5)
        } else {
            0.0
        };
        let [w, h] = [0, 1].map(|axis| {
            let clip_min = f32::from((self.clip_min_xy >> (16 * axis)) as u16);
            let clip_max = f32::from((self.clip_max_xy >> (16 * axis)) as u16);
            let quad_min = (self.pos[axis] - pad).max(clip_min);
            (self.pos[axis] + self.size[axis] + pad).min(clip_max).max(quad_min) - quad_min
        });
        (f64::from(w) * f64::from(h)) as u64
    }
}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    // GpuPrimitive is 48 B, three 16 B SIMD registers at a 16 B alignment, and matches uber_ui.slang
    assert!(size_of::<GpuPrimitive>() == 48);
    assert!(align_of::<GpuPrimitive>() == 16);
    assert!(offset_of!(GpuPrimitive, pos) == 0);
    assert!(offset_of!(GpuPrimitive, size) == 8);
    assert!(offset_of!(GpuPrimitive, bg_color) == 16);
    assert!(offset_of!(GpuPrimitive, border_color) == 20);
    assert!(offset_of!(GpuPrimitive, radius) == 24);
    assert!(offset_of!(GpuPrimitive, shadow_blur) == 28);
    assert!(offset_of!(GpuPrimitive, clip_min_xy) == 32);
    assert!(offset_of!(GpuPrimitive, clip_max_xy) == 36);
    assert!(offset_of!(GpuPrimitive, kind_and_offset) == 40);
    assert!(offset_of!(GpuPrimitive, border_width_and_sides) == 44);
};
