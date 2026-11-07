#![no_std]

use bytemuck::{Pod, Zeroable};

/// Magic bytes: 0x15 (ASCII 'NAK': Negative Acknowledge) followed by "NAK".
pub const NAK_MAGIC: [u8; 4] = [0x15, b'N', b'A', b'K'];

/// Current ABI version enforced by the `nak` client.
pub const NAK_ABI_VERSION: u16 = 1;

/// Domain separation prefix prepended to `NakHeader[0..96]` and all payload sections
/// when computing or verifying the Ed25519 signature.
pub const NAK_SIG_DOMAIN: &[u8; 7] = b"nak-v1\0";

/// Default TCP port for `nak://` (`0x15` = 21 repeated: `2121`, or `9000` in dev).
pub const NAK_DEFAULT_PORT: u16 = 9000;

/// Fixed 160-byte header at the start of every `.nak` binary image.
// @SECURITY: `signature` covers `NakHeader[0..96]` (including `permissions`, `app_id`,
// `app_version`, and all section sizes) plus all payload sections with `NAK_SIG_DOMAIN`.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NakHeader {
    pub magic: [u8; 4],
    pub abi_version: u16,
    pub flags: u16,
    pub permissions: u64,
    pub app_id: [u8; 16],
    pub app_version: u64,
    pub entry_offset: u32,
    pub code_size: u32,
    pub rodata_size: u32,
    pub data_size: u32,
    pub bss_size: u32,
    pub certs_size: u32,
    pub pubkey: [u8; 32],
    pub signature: [u8; 64],
}

/// Shared input/output frame header located at the start of the Arena Output Region.
// @INVARIANT: Integer-only fields (`u16`, `i16`, `u32`, `u64`) so `rv32im` guests
// never require hardware FPU instructions or soft-float routines.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct FrameContext {
    pub viewport_w: u16,
    pub viewport_h: u16,
    pub mouse_x: i16,
    pub mouse_y: i16,
    pub hot_id: u64,
    pub clicked_id: u64,
    // @SECURITY: Rounded to millisecond precision in in-process multi-origin mode;
    // full microsecond precision in Process-per-Origin mode.
    pub timestamp_us: u64,
    pub element_count: u32,
    pub elements_offset: u32,
    pub string_bytes_used: u32,
    pub _pad: u32,
}

pub const LAYOUT_ROW: u32 = 1 << 0;
pub const LAYOUT_COL: u32 = 1 << 1;
pub const LAYOUT_WRAP: u32 = 1 << 2;
pub const LAYOUT_EXPAND_W: u32 = 1 << 3;
pub const LAYOUT_EXPAND_H: u32 = 1 << 4;
pub const ALIGN_CENTER_MAIN: u32 = 1 << 5;
pub const ALIGN_CENTER_CROSS: u32 = 1 << 6;

/// Flat 56-byte UI node emitted by `.nak` guests into the Arena Output Region.
// @PERF: Divided into Hot layout fields (`0..40B`, touched by Passes 0..3) and
// Cold visual/paint fields (`40..56B`, touched only once in Pass 4 when emitting `GpuPrimitive`).
// @INVARIANT: For every element at index `i > 0`, `parent_idx < i` (topological DAG order).
// The root element (`i == 0`) uses `parent_idx == u32::MAX`.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct UiElement {
    pub id: u64,
    pub parent_idx: u32,
    pub layout_flags: u32,
    pub text_offset: u32,
    pub text_len: u32,
    pub width: u16,
    pub height: u16,
    pub padding: [u16; 4],
    pub gap: u16,
    pub font_size: u16,
    pub bg_color: u32,
    pub border_color: u32,
    pub corner_radius: u16,
    pub shadow_blur: u16,
    pub border_width: u16,
    pub _pad: u16,
}

/// SDF rounded box with solid inner border and optional inline drop shadow.
pub const PRIM_KIND_BOX: u32 = 0;
/// 1D grayscale glyph (1 byte/px coverage in `AtlasBuffer`, premultiplied with `bg_color`).
pub const PRIM_KIND_GLYPH_GRAY: u32 = 1;
/// 1D color icon, emoji, or raw framebuffer (`u32` premultiplied `0xRRGGBBAA` words, 4B-aligned).
/// When `border_color != 0`, it packs `src_w | (src_h << 16)` for nearest-neighbor scaling.
pub const PRIM_KIND_ICON_RGBA: u32 = 2;
/// Standalone SDF drop shadow (uses `bg_color` for shadow color/alpha).
pub const PRIM_KIND_SHADOW: u32 = 3;

/// 48-byte GPU instance record written directly into mapped VRAM by Pass 4 of the Host layout solver.
// @INVARIANT: Must match `struct GpuPrimitive` in `nak/shaders/uber_ui.slang` byte-for-byte.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Pod, Zeroable)]
pub struct GpuPrimitive {
    pub pos: [f32; 2],
    pub size: [f32; 2],
    pub bg_color: u32,
    pub border_color: u32,
    pub radius: f32,
    pub shadow_blur: f32,
    pub clip_min_xy: u32,
    pub clip_max_xy: u32,
    pub kind_and_offset: u32,
    pub border_width: f32,
}

impl GpuPrimitive {
    #[inline]
    pub const fn pack_xy(x: u16, y: u16) -> u32 {
        (x as u32) | ((y as u32) << 16)
    }

    #[inline]
    pub const fn pack_kind_and_offset(kind: u32, atlas_byte_offset: u32) -> u32 {
        ((kind & 0xFF) << 24) | (atlas_byte_offset & 0x00FF_FFFF)
    }
}

const _: () = {
    assert!(core::mem::size_of::<NakHeader>() == 160);
    assert!(core::mem::align_of::<NakHeader>() == 8);
    assert!(core::mem::size_of::<FrameContext>() == 48);
    assert!(core::mem::align_of::<FrameContext>() == 8);
    assert!(core::mem::size_of::<UiElement>() == 56);
    assert!(core::mem::align_of::<UiElement>() == 8);
    assert!(core::mem::size_of::<GpuPrimitive>() == 48);
    assert!(core::mem::align_of::<GpuPrimitive>() == 4);
};

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{align_of, offset_of, size_of};

    #[test]
    fn verify_abi_sizes_and_offsets() {
        assert_eq!(size_of::<NakHeader>(), 160);
        assert_eq!(align_of::<NakHeader>(), 8);
        assert_eq!(offset_of!(NakHeader, pubkey), 64);
        assert_eq!(offset_of!(NakHeader, signature), 96);

        assert_eq!(size_of::<FrameContext>(), 48);
        assert_eq!(offset_of!(FrameContext, element_count), 32);
        assert_eq!(offset_of!(FrameContext, elements_offset), 36);
        assert_eq!(offset_of!(FrameContext, string_bytes_used), 40);

        assert_eq!(size_of::<UiElement>(), 56);
        assert_eq!(offset_of!(UiElement, bg_color), 40);

        assert_eq!(size_of::<GpuPrimitive>(), 48);
        assert_eq!(offset_of!(GpuPrimitive, kind_and_offset), 40);
        assert_eq!(offset_of!(GpuPrimitive, border_width), 44);
    }

    #[test]
    fn verify_gpu_primitive_packing() {
        let xy = GpuPrimitive::pack_xy(1920, 1080);
        assert_eq!(xy & 0xFFFF, 1920);
        assert_eq!(xy >> 16, 1080);

        let ko = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_ICON_RGBA, 0x0012_3456);
        assert_eq!(ko >> 24, PRIM_KIND_ICON_RGBA);
        assert_eq!(ko & 0x00FF_FFFF, 0x0012_3456);
    }
}
