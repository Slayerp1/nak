#![no_std]

use core::fmt;
use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

pub use nak_abi::*;

pub const MB: u32 = 1024 * 1024;

const ELEMENT_BYTES: u32 = size_of::<UiElement>() as u32;
const FNV64_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV64_PRIME: u64 = 0x0000_0100_0000_01b3;
const FNV128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

unsafe extern "C" {
    static __bss_end: [u8; 0];
}

static HEAP_OFFSET: AtomicU32 = AtomicU32::new(0);
static HEAP_SIZE: AtomicU32 = AtomicU32::new(0);
static HEAP_USED: AtomicU32 = AtomicU32::new(0);

pub struct Ui {
    low: u32,
    high: u32,
    count: u32,
    current_parent: u32,
    overflow: bool,
    hot_id: u64,
    clicked_id: u64,
}

impl Ui {
    pub fn container(&mut self, style: Style, children: impl FnOnce(&mut Ui)) -> Response {
        let index = self.count;
        let response = self.emit(style, 0, 0);
        let parent = self.current_parent;
        self.current_parent = index;
        children(self);
        self.current_parent = parent;
        response
    }

    pub fn node(&mut self, style: Style) -> Response {
        self.emit(style, 0, 0)
    }

    /// A mutable buffer in `.data`, `.bss` or the heap passed to two `text` calls in one frame shows its last contents in both elements, because the Host reads the bytes after `render()` returns.
    pub fn text(&mut self, style: Style, text: &str) -> Response {
        if text.is_empty() {
            return self.emit(style, 0, 0);
        }
        let addr = text.as_ptr().addr() as u32;
        if addr < read_bss_end() || addr >= self.high {
            return self.emit(style, addr, text.len() as u32);
        }
        if self.overflow
            || text.len() > (self.high - self.low).saturating_sub(ELEMENT_BYTES) as usize
        {
            self.overflow = true;
            return self.respond(style.id);
        }
        let len = text.len() as u32;
        self.high -= len;
        // @SAFETY the len bytes below the old high lie inside the free part of the committed Frame Arena and copy tolerates any overlap
        unsafe { ptr::copy(text.as_ptr(), locate(self.high), text.len()) };
        self.emit(style, self.high, len)
    }

    pub fn text_fmt(&mut self, style: Style, args: fmt::Arguments<'_>) -> Response {
        if self.overflow || self.high - self.low < ELEMENT_BYTES {
            self.overflow = true;
            return self.respond(style.id);
        }
        let mut writer = ArenaWriter {
            start: self.low,
            end: self.high - ELEMENT_BYTES,
            written: 0,
        };
        if fmt::write(&mut writer, args).is_err() {
            self.overflow = true;
            return self.respond(style.id);
        }
        let len = writer.written;
        self.high -= len;
        // @SAFETY ArenaWriter kept both ranges inside the free part of the committed Frame Arena and copy tolerates the overlap
        unsafe { ptr::copy(locate(self.low), locate(self.high), len as usize) };
        self.emit(style, self.high, len)
    }

    fn emit(&mut self, style: Style, text_offset: u32, text_len: u32) -> Response {
        if self.overflow || self.high - self.low < ELEMENT_BYTES {
            self.overflow = true;
            return self.respond(style.id);
        }
        let element = UiElement {
            id: style.id,
            parent_idx: if self.count == 0 {
                u32::MAX
            } else {
                self.current_parent
            },
            layout_flags: style.layout_flags,
            text_offset,
            text_len,
            width: style.width,
            height: style.height,
            padding: style.padding,
            gap: style.gap,
            font_size: style.font_size,
            bg_color: style.bg_color,
            border_color: style.border_color,
            text_color: style.text_color,
            corner_radius: style.corner_radius,
            border_width: style.border_width,
            shadow_blur: style.shadow_blur,
        };
        // @SAFETY low plus 56 is at most high inside the committed Frame Arena and low stays 8 byte aligned from frame_arena_offset plus 64
        unsafe { locate(self.low).cast::<UiElement>().write(element) };
        self.low += ELEMENT_BYTES;
        self.count += 1;
        self.respond(style.id)
    }

    fn respond(&self, id: u64) -> Response {
        Response {
            hovered: id != 0 && id == self.hot_id,
            clicked: id != 0 && id == self.clicked_id,
        }
    }
}

#[derive(Copy, Clone)]
pub struct Style {
    id: u64,
    layout_flags: u32,
    width: u16,
    height: u16,
    padding: [u16; 4],
    gap: u16,
    font_size: u16,
    bg_color: u32,
    border_color: u32,
    text_color: u32,
    corner_radius: u16,
    border_width: u8,
    shadow_blur: u8,
}

impl Style {
    pub const fn new() -> Self {
        Self {
            id: 0,
            layout_flags: 0,
            width: 0,
            height: 0,
            padding: [0; 4],
            gap: 0,
            font_size: 0,
            bg_color: 0,
            border_color: 0,
            text_color: 0,
            corner_radius: 0,
            border_width: 0,
            shadow_blur: 0,
        }
    }

    pub const fn row(mut self) -> Self {
        self.layout_flags = (self.layout_flags & !LAYOUT_COL) | LAYOUT_ROW;
        self
    }

    pub const fn col(mut self) -> Self {
        self.layout_flags = (self.layout_flags & !LAYOUT_ROW) | LAYOUT_COL;
        self
    }

    pub const fn wrap(mut self) -> Self {
        self.layout_flags |= LAYOUT_WRAP;
        self
    }

    pub const fn expand_w(mut self) -> Self {
        self.layout_flags |= LAYOUT_EXPAND_W;
        self
    }

    pub const fn expand_h(mut self) -> Self {
        self.layout_flags |= LAYOUT_EXPAND_H;
        self
    }

    pub const fn w(mut self, px: u16) -> Self {
        self.width = px;
        self
    }

    pub const fn h(mut self, px: u16) -> Self {
        self.height = px;
        self
    }

    pub const fn pad(mut self, px: u16) -> Self {
        self.padding = [px; 4];
        self
    }

    pub const fn gap(mut self, px: u16) -> Self {
        self.gap = px;
        self
    }

    pub const fn font(mut self, px: u16) -> Self {
        self.font_size = px;
        self
    }

    pub const fn bg(mut self, rgba: u32) -> Self {
        self.bg_color = rgba;
        self
    }

    pub const fn border(mut self, rgba: u32, px: u8) -> Self {
        self.border_color = rgba;
        self.border_width = px;
        self
    }

    pub const fn text_color(mut self, rgba: u32) -> Self {
        self.text_color = rgba;
        self
    }

    pub const fn radius(mut self, px: u16) -> Self {
        self.corner_radius = px;
        self
    }

    pub const fn shadow(mut self, px: u8) -> Self {
        self.shadow_blur = px;
        self
    }

    pub const fn id(mut self, id: u64) -> Self {
        self.id = id;
        self
    }
}

impl Default for Style {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Copy, Clone)]
pub struct Response {
    pub hovered: bool,
    pub clicked: bool,
}

/// `ctx` points at the `FrameContext` the Host wrote at `frame_arena_offset`, and the Host calls this once per frame.
#[doc(hidden)]
pub unsafe fn run_frame(ctx: *mut FrameContext, render: impl FnOnce(&mut Ui, &FrameContext)) {
    // @SAFETY the caller guarantees ctx points at the FrameContext inside the committed Frame Arena
    let frame = unsafe { ctx.read() };
    HEAP_OFFSET.store(frame.heap_offset, Ordering::Relaxed);
    HEAP_SIZE.store(frame.heap_size, Ordering::Relaxed);
    let arena_end = frame.frame_arena_offset + frame.frame_arena_size;
    let mut ui = Ui {
        low: frame.frame_arena_offset + FRAME_ELEMENTS_OFFSET,
        high: arena_end,
        count: 0,
        current_parent: 0,
        overflow: false,
        hot_id: frame.hot_id,
        clicked_id: frame.clicked_id,
    };
    render(&mut ui, &frame);
    // @SAFETY ctx is the same FrameContext read above and render holds no reference into it
    unsafe {
        (*ctx).element_count = ui.count;
        (*ctx).frame_bytes_used = arena_end - ui.high;
        (*ctx).status_flags = if ui.overflow {
            FRAME_STATUS_ARENA_OVERFLOW
        } else {
            0
        };
    }
}

/// FNV-1a 64 of `name`, with 0 mapped to 1 because the Host hit tests only elements whose id is not 0.
pub const fn id(name: &str) -> u64 {
    replace_zero(hash_fnv1a_64(FNV64_OFFSET_BASIS, name.as_bytes()))
}

pub const fn id_idx(name: &str, idx: u32) -> u64 {
    let hash = hash_fnv1a_64(FNV64_OFFSET_BASIS, name.as_bytes());
    replace_zero(hash_fnv1a_64(hash, &idx.to_le_bytes()))
}

/// Bump allocation in the Persistent App Heap that survives across frames and is never freed.
pub fn heap_alloc(size: u32, align: u32) -> Option<*mut u8> {
    if !align.is_power_of_two() {
        return None;
    }
    let base = HEAP_OFFSET.load(Ordering::Relaxed);
    let start = (base + HEAP_USED.load(Ordering::Relaxed)).checked_next_multiple_of(align)?;
    let end = start.checked_add(size)?;
    if end > base + HEAP_SIZE.load(Ordering::Relaxed) {
        return None;
    }
    HEAP_USED.store(end - base, Ordering::Relaxed);
    Some(locate(start))
}

#[doc(hidden)]
pub const fn calculate_app_id(name: &str) -> [u8; 16] {
    let bytes = name.as_bytes();
    let mut hash = FNV128_OFFSET_BASIS;
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u128;
        hash = hash.wrapping_mul(FNV128_PRIME);
        i += 1;
    }
    hash.to_le_bytes()
}

#[doc(hidden)]
pub const fn create_default_manifest(app_id: [u8; 16]) -> NakManifestSection {
    NakManifestSection {
        app_id,
        app_version: 1,
        permissions: 0,
        stack_size: DEFAULT_STACK_SIZE,
        frame_arena_size: DEFAULT_FRAME_ARENA_SIZE,
        heap_size: DEFAULT_HEAP_SIZE,
    }
}

/// Defines `nak_render` and the panic handler, so a guest binary calls it exactly once.
#[macro_export]
macro_rules! nak_main {
    ($render:path $(, $field:ident = $value:expr)* $(,)?) => {
        #[unsafe(no_mangle)]
        pub unsafe extern "C" fn nak_render(ctx: *mut $crate::FrameContext) {
            // @SAFETY the Host calls nak_render once per frame with a0 pointing at the FrameContext it wrote at frame_arena_offset
            unsafe { $crate::run_frame(ctx, $render) }
        }

        #[panic_handler]
        fn nak_panic(_: &core::panic::PanicInfo) -> ! {
            // @SAFETY unimp only raises an illegal instruction trap that the Host reports as GuestPanic
            unsafe { core::arch::asm!("unimp", options(noreturn)) }
        }

        const _: () = {
            #[used]
            #[unsafe(link_section = ".nak_manifest")]
            static NAK_MANIFEST: $crate::NakManifestSection = $crate::NakManifestSection {
                $($field: $value,)*
                ..$crate::create_default_manifest($crate::calculate_app_id(env!("CARGO_PKG_NAME")))
            };
        };
    };
}

struct ArenaWriter {
    start: u32,
    end: u32,
    written: u32,
}

impl fmt::Write for ArenaWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        if s.len() > (self.end - self.start - self.written) as usize {
            return Err(fmt::Error);
        }
        // @SAFETY the check above keeps the destination inside the free part of the committed Frame Arena and copy tolerates any overlap
        unsafe { ptr::copy(s.as_ptr(), locate(self.start + self.written), s.len()) };
        self.written += s.len() as u32;
        Ok(())
    }
}

const fn hash_fnv1a_64(mut hash: u64, bytes: &[u8]) -> u64 {
    let mut i = 0;
    while i < bytes.len() {
        hash ^= bytes[i] as u64;
        hash = hash.wrapping_mul(FNV64_PRIME);
        i += 1;
    }
    hash
}

const fn replace_zero(hash: u64) -> u64 {
    if hash == 0 { 1 } else { hash }
}

fn locate(addr: u32) -> *mut u8 {
    ptr::with_exposed_provenance_mut(addr as usize)
}

fn read_bss_end() -> u32 {
    (&raw const __bss_end).addr() as u32
}
