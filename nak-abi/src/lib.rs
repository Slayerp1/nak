//! Shared `#![no_std]` binary contract for NAK guests, packager, daemon, and host.
//! Defines the `.nak` envelope, sandbox memory layout, frame and GPU ABI, `nak/1` wire contract, and delegation DER.
#![no_std]
#![deny(missing_docs)]

pub mod delegation;
pub mod icon;
pub mod key;
pub mod wire;

mod layout;

use core::ops::RangeInclusive;

use bytemuck::{Pod, Zeroable};

pub use layout::*;

/// Magic bytes: 0x15 (ASCII 'NAK': Negative Acknowledge) followed by "NAK".
pub const NAK_MAGIC: [u8; 4] = [0x15, b'N', b'A', b'K'];

/// The oldest `NakHeader::abi_version` the `nak` client runs.
pub const MIN_ABI_VERSION: u16 = 2;
/// The newest `NakHeader::abi_version` the `nak` client runs, and the version `nak-pack` writes.
pub const ABI_VERSION: u16 = 2;

/// Optional release date string stamped into release builds (`None` on development builds).
pub const RELEASE_DATE: Option<&str> = None;

/// Domain separation prefix of the signed message, followed by `NakHeader[0..96]`, the SHA-256 of the payload and
/// the trailing TLV.
// @SECURITY Binds every signature to the `.nak` v2 format, so a signature the same key made for another protocol
// or for the `nak-v1` layout never verifies as a `.nak` v2 image.
pub const SIG_DOMAIN: &[u8; 7] = b"nak-v2\0";

/// Leading `NakHeader` bytes covered by the signature (every field except `signature` itself).
pub const SIGNED_HEADER_SIZE: usize = 96;
/// The bytes of the SHA-256 of the payload in the signed message.
pub const PAYLOAD_HASH_SIZE: usize = 32;
/// The bytes of the signed message in front of the trailing TLV.
pub const SIGNED_PREFIX_SIZE: usize = SIG_DOMAIN.len() + SIGNED_HEADER_SIZE + PAYLOAD_HASH_SIZE;
/// The most bytes of the title of an app, in `NakManifestSection::title` and in the `TLV_TAG_TITLE` record.
pub const MAX_TITLE_SIZE: usize = 128;
/// The most bytes of the description of an app, in `NakManifestSection::description` and in the `TLV_TAG_DESCRIPTION` record.
pub const MAX_DESCRIPTION_SIZE: usize = 512;
/// The most bytes of the signed TLV records after the payload of an image.
pub const MAX_TRAILING_TLV_SIZE: usize = 64 * 1024;
/// The bytes in front of the value of a TLV record, a little endian `u16` tag and a little endian `u32` length.
pub const TLV_HEADER_SIZE: usize = size_of::<u16>() + size_of::<u32>();
/// Set in the tag of a TLV record that a Host which does not know the tag must reject. A Host skips an unknown tag without it.
pub const TLV_CRITICAL_BIT: u16 = 0x8000;
/// The tag of the TLV record that holds the title of the app in UTF-8.
pub const TLV_TAG_TITLE: u16 = 0x0001;
/// The tag of the TLV record that holds the description of the app in UTF-8.
pub const TLV_TAG_DESCRIPTION: u16 = 0x0002;
/// The bits of `NakHeader::permissions` the Host knows, and a header with any other bit fails to load.
pub const KNOWN_PERMISSIONS_MASK: u32 = 0;

/// File extension (`.nak`) for signed NAK guest application images.
pub const NAK_FILE_SUFFIX: &str = ".nak";
/// Suffix of the symbol table beside an image.
pub const SYM_FILE_SUFFIX: &str = ".sym";
/// First line of a symbol table, followed by the first `SYM_TAG_SIZE` of the image's `NakHeader::signature` in lowercase hex.
pub const SYM_TAG_PREFIX: &str = "sig ";
/// Leading byte count (`16`) of `NakHeader` signature encoded as lowercase hex on a `.sym` tag line.
pub const SYM_TAG_SIZE: usize = 16;
/// Allowed printable ASCII byte range (`0x21..=0x7E`) for symbol names inside a `.sym` file.
pub const SYM_NAME_BYTE_RANGE: RangeInclusive<u8> = 0x21..=0x7E;

/// Hardware L1 data cache line size (x86-64 / ARM64 / RISC-V).
pub const CPU_CACHE_LINE_SIZE: usize = 64;

/// Arena section page granularity (16 KB), a multiple of both 4 KB x86-64 pages and 16 KB ARM64 pages.
/// Every section starts on a 16 KB boundary, and the stack, Frame Arena, and heap sizes are multiples of it.
pub const OS_PAGE_SIZE: u32 = 16_384;
/// The alignment of `.data + .bss`, the Frame Arena and the heap, and the least unmapped gap in front of the
/// Frame Arena and of the heap, so a Windows view at its 64 KB granularity maps each of the three by itself.
pub const SHARED_SECTION_ALIGN: u32 = 65_536;

/// Fixed Arena byte offset of the guest `.text` VMA (`0x0001_0000`). `.rodata` starts on the next page boundary after the code.
// @SECURITY The first 64 KB (`0x0000_0000 .. 0x0001_0000`) stay unmapped as a null guard, so guest pointers never
// violate LLVM `nonnull` assumptions, C null dereferences trap, and addresses wrapping past `u32::MAX` via a 12-bit
// immediate trap in both the JIT and the interpreter.
// @SECURITY `.rodata` starts on a page boundary after the code, so the MMU seals it read-only apart from any writable section.
pub const ARENA_CODE_OFFSET: u32 = 0x0001_0000;
/// The initial `sp` of every guest and the top of its Call Stack, which ends at `STACK_TOP - NakHeader::stack_size`.
// @SECURITY `[STACK_TOP .. 2^32)` stays unmapped, so `RETURN_SENTINEL_PC` and an address that wraps below 0 by a
// 12-bit immediate trap in the JIT and in the interpreter alike.
pub const STACK_TOP: u32 = 0xFFFE_0000;
/// The lowest address a Call Stack of `MAX_STACK_SIZE` reaches.
pub const STACK_REGION_OFFSET: u32 = STACK_TOP - MAX_STACK_SIZE;

/// Size in bytes of the `FrameContext` header placed at the start of the Ephemeral Frame Arena
/// (`[frame_arena_offset .. frame_arena_offset + 256]`, passed in `a0` to `render()`).
pub const FRAME_CONTEXT_SIZE: u32 = 256;

/// Byte offset relative to `frame_arena_offset` where `UiElement[0]` starts, right after
/// the four cache lines of `FrameContext`.
pub const FRAME_ELEMENTS_OFFSET: u32 = 256;

/// The ids `FrameContext::hover_ids` holds.
pub const FRAME_HOVER_IDS: usize = 6;

/// Default Call Stack size when `nak_main!` omits `stack_size`, 256 KB.
pub const DEFAULT_STACK_SIZE: u32 = 256 * 1024;
/// Default Frame Arena size when `nak_main!` omits `frame_arena_size`, 1 MB.
pub const DEFAULT_FRAME_ARENA_SIZE: u32 = 1024 * 1024;
/// Default Persistent App Heap size when `nak_main!` omits `heap_size`, 1 MB.
pub const DEFAULT_HEAP_SIZE: u32 = 1024 * 1024;

/// Protocol hard upper limit for `.text` + `.rodata` combined (16 MB).
pub const MAX_CODE_RODATA_SIZE: u32 = 16 * 1024 * 1024;
/// Protocol hard upper limit for `.data` + `.bss` combined (4 MB).
pub const MAX_DATA_BSS_SIZE: u32 = 4 * 1024 * 1024;
/// Protocol hard upper limit for the Guest Call Stack (4 MB).
pub const MAX_STACK_SIZE: u32 = 4 * 1024 * 1024;
/// Protocol hard upper limit for the Ephemeral Frame Arena (16 MB).
pub const MAX_FRAME_ARENA_SIZE: u32 = 16 * 1024 * 1024;
/// Protocol hard upper limit for the Persistent App Heap (64 MB).
pub const MAX_HEAP_SIZE: u32 = 64 * 1024 * 1024;
/// Maximum valid `.nak` file size in bytes across header, code/rodata, data/bss, and trailing TLV caps.
pub const MAX_IMAGE_SIZE: u64 = core::mem::size_of::<NakHeader>() as u64
    + MAX_CODE_RODATA_SIZE as u64
    + MAX_DATA_BSS_SIZE as u64
    + MAX_TRAILING_TLV_SIZE as u64;
/// Maximum valid `.sym` symbol table file size in bytes (matching `MAX_CODE_RODATA_SIZE`).
pub const MAX_SYM_SIZE: u64 = MAX_CODE_RODATA_SIZE as u64;

/// The bytes of the input region at the top of the Frame Arena are at most `frame_arena_size / MAX_HOST_INPUT_DIVISOR`.
pub const MAX_HOST_INPUT_DIVISOR: u32 = 4;
/// `FrameContext::host_input_bytes` and every block of the input region start on a multiple of these bytes.
pub const HOST_INPUT_ALIGN: u32 = 8;
/// The `FrameContext::scale_permille` of a display at 100 %, one device pixel per logical pixel.
pub const DEFAULT_SCALE_PERMILLE: u16 = 1000;
/// The most elements a frame watches in a Frame Arena of `frame_arena_size` bytes, so their entries take at most half of the
/// input region. An arena of one OS page watches 32 elements, and the 16 MB of the largest arena 32,768.
pub const fn max_watch_entries(frame_arena_size: u32) -> u32 {
    frame_arena_size / (MAX_HOST_INPUT_DIVISOR * 2 * size_of::<WatchEntry>() as u32)
}
/// Set while a part of the box is inside the View after the clips of its ancestors.
pub const WATCH_FLAG_VISIBLE: u32 = 1 << 0;

/// Set by the Host in `FrameContext::input_flags` while the View has the keys and the mouse, with or without a button held.
/// The pointer is locked and hidden then, `FrameContext::mouse_x` and `mouse_y` hold the point where it was locked, and its
/// motion arrives in the `delta_x` and `delta_y` of `EVENT_POINTER`.
pub const FRAME_INPUT_HAS_CAPTURE: u32 = 1 << 0;
/// Set by the Host in `FrameContext::input_flags` when the user edited the text of the field `TextSplice::field_id` since the
/// previous `render()`. The `TextSplice` of the edit starts the input region, and `FRAME_INPUT_TEXT_SUBMITTED` is never set
/// in the same frame.
pub const FRAME_INPUT_TEXT_EDITED: u32 = 1 << 1;
/// Set by the Host in `FrameContext::input_flags` when Enter was pressed in the field `TextSplice::field_id`, or Ctrl+Enter
/// in a field with `LAYOUT_TEXT_WRAP`, since the previous `render()`. A `TextSplice` starts the input region, and any edit
/// before the Enter already went out in an earlier frame with `FRAME_INPUT_TEXT_EDITED`.
pub const FRAME_INPUT_TEXT_SUBMITTED: u32 = 1 << 2;
/// Set by the Host in `FrameContext::input_flags` in every frame of a View the window does not show, a View of a tab
/// in the background, of a minimized window or of a window that draws no frame. Such a frame runs only for `FrameContext::wake_at_us` and for the first
/// frame after the View was hidden. The Host draws none of its elements, the pointer is at -1, and the edits of a field
/// wait for the View to show again.
pub const FRAME_INPUT_HIDDEN: u32 = 1 << 3;
/// Set by the Host in `FrameContext::input_flags` in the first frame after a View that was hidden shows again.
pub const FRAME_INPUT_SHOWN: u32 = 1 << 4;
/// Reserved for the frame after the route of the View changed.
pub const FRAME_INPUT_ROUTE_CHANGED: u32 = 1 << 5;
/// Reserved for the last frame before the View closes.
pub const FRAME_INPUT_CLOSING: u32 = 1 << 7;

/// Set in `FrameContext::output_flags` when the guest exhausts `frame_arena_size` during `render()`.
pub const FRAME_OUTPUT_ARENA_OVERFLOW: u32 = 1 << 0;
/// Set in `FrameContext::output_flags` when the guest has another frame to show and asks the Host to call `render()` again.
pub const FRAME_OUTPUT_REQUEST_REDRAW: u32 = 1 << 1;
/// Set in `FrameContext::output_flags` when a click inside the View, or an Enter while the View is active and no control
/// or text field in it has the focus, gives the keys and the mouse to the guest.
pub const FRAME_OUTPUT_WANTS_CAPTURE: u32 = 1 << 2;
/// Set in `FrameContext::output_flags` when the guest read the hover of an element in this frame, so the Host calls `render()` again when the element under the pointer changes. A guest that leaves it clear runs no code when the hover changes, and the Host paints its declared hover and pressed states by itself.
pub const FRAME_OUTPUT_HOVER_WAKE: u32 = 1 << 3;
/// Reserved for a frame the Host holds back until the data it waits for arrives.
pub const FRAME_OUTPUT_HOLD: u32 = 1 << 4;
/// Reserved for a View that asks before it closes with work the user has not saved.
pub const FRAME_OUTPUT_UNSAVED_WORK: u32 = 1 << 5;
/// The bits of `FrameContext::output_flags` this Host reads. Pass 0 refuses a frame that sets any other bit.
pub const FRAME_OUTPUT_ACTIVE_BITS: u32 = FRAME_OUTPUT_ARENA_OVERFLOW
    | FRAME_OUTPUT_REQUEST_REDRAW
    | FRAME_OUTPUT_WANTS_CAPTURE
    | FRAME_OUTPUT_HOVER_WAKE;

/// The `InputEvent::kind` of a key pressed or repeated, read with `InputEvent::key`.
pub const EVENT_KEY_DOWN: u16 = 1;
/// The `InputEvent::kind` of a key let go, read with `InputEvent::key`.
pub const EVENT_KEY_UP: u16 = 2;
/// The `InputEvent::kind` of text typed or composed, read with `InputEvent::text_committed`.
pub const EVENT_TEXT_COMMITTED: u16 = 3;
/// The `InputEvent::kind` of a pointer that moved, pressed or let go, read with `InputEvent::pointer`.
pub const EVENT_POINTER: u16 = 4;
/// The `InputEvent::kind` of a turn of the wheel, read with `InputEvent::wheel`.
pub const EVENT_WHEEL: u16 = 5;
/// The `InputEvent::kind` of the locale, the time zone and the display preferences, read with `InputEvent::environment`. It
/// arrives in the first frame.
pub const EVENT_ENVIRONMENT: u16 = 6;
/// Reserved for a gamepad.
pub const EVENT_GAMEPAD: u16 = 7;
/// Reserved for files dropped on the View.
pub const EVENT_DROP: u16 = 8;
/// `InputEvent::kind` emitted when the Host closes a top layer on an outside press or `Esc` (decoded with
/// `InputEvent::dismissed`). When a single press dismisses nested layers, their events appear first in the input region,
/// innermost first.
pub const EVENT_DISMISSED: u16 = 9;

/// Mouse pointer device kind (`0`) in `PointerEvent`.
pub const POINTER_KIND_MOUSE: u8 = 0;
/// Touch contact pointer device kind (`1`) in `PointerEvent`.
pub const POINTER_KIND_TOUCH: u8 = 1;
/// Stylus or pen pointer device kind (`2`) in `PointerEvent`.
pub const POINTER_KIND_PEN: u8 = 2;
/// Primary (left) pointer button bit (`1 << 0`) in `PointerEvent` button mask (button index `1`).
pub const POINTER_BUTTON_PRIMARY: u8 = 1 << 0;
/// Secondary (right) pointer button bit (`1 << 1`) in `PointerEvent` button mask (button index `2`).
pub const POINTER_BUTTON_SECONDARY: u8 = 1 << 1;
/// Middle (wheel) pointer button bit (`1 << 2`) in `PointerEvent` button mask (button index `3`).
pub const POINTER_BUTTON_MIDDLE: u8 = 1 << 2;
/// Back side pointer button bit (`1 << 3`) in `PointerEvent` button mask (button index `4`).
pub const POINTER_BUTTON_BACK: u8 = 1 << 3;
/// Forward side pointer button bit (`1 << 4`) in `PointerEvent` button mask (button index `5`).
pub const POINTER_BUTTON_FORWARD: u8 = 1 << 4;
/// Pointer movement action (`0`) in `PointerEvent`.
pub const POINTER_ACTION_MOVE: u8 = 0;
/// Pointer button press action (`1`) in `PointerEvent`.
pub const POINTER_ACTION_DOWN: u8 = 1;
/// Pointer button release action (`2`) in `PointerEvent`.
pub const POINTER_ACTION_UP: u8 = 2;
/// Pointer entered the View action (`3`) in `PointerEvent`.
pub const POINTER_ACTION_ENTER: u8 = 3;
/// Pointer left the View action (`4`) in `PointerEvent`.
pub const POINTER_ACTION_LEAVE: u8 = 4;
/// Pointer capture or touch sequence cancelled action (`5`) in `PointerEvent`.
pub const POINTER_ACTION_CANCEL: u8 = 5;
/// The sixteenths of a logical pixel, of a count of the mouse and of a `WHEEL_UNIT_*` that `PointerEvent` and `WheelEvent`
/// carry their positions, motion and scrolls in.
pub const SUBPX_PER_UNIT: i32 = 16;
/// Wheel delta unit (`0`) measured in logical pixels (scaled by `SUBPX_PER_UNIT`).
pub const WHEEL_UNIT_PIXEL: u8 = 0;
/// Wheel delta unit (`1`) measured in text lines (scaled by `SUBPX_PER_UNIT`).
pub const WHEEL_UNIT_LINE: u8 = 1;
/// Wheel delta unit (`2`) measured in viewport pages (scaled by `SUBPX_PER_UNIT`).
pub const WHEEL_UNIT_PAGE: u8 = 2;
/// User prefers dark color scheme (`1 << 0`) in `EnvironmentEvent` flags.
pub const ENV_DARK: u16 = 1 << 0;
/// User prefers reduced motion (`1 << 1`) in `EnvironmentEvent` flags.
pub const ENV_REDUCED_MOTION: u16 = 1 << 1;
/// User prefers high contrast (`1 << 2`) in `EnvironmentEvent` flags.
pub const ENV_HIGH_CONTRAST: u16 = 1 << 2;

/// Sentinel id for a disabled control or container. Passing `DISABLED_ID` to `button`, `icon_button`, `choice`,
/// `toggle`, `checkbox`, `radio`, `slider`, `disclosure`, or `link` renders it disabled. The Host suppresses hover and
/// active paints and never reports `DISABLED_ID` in `FrameContext::hover_ids`, `clicked_id`, or `pressed_id`.
pub const DISABLED_ID: u64 = u64::MAX;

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

/// Number of built-in `icon::*` PUA characters the Host rasterizes.
pub const ICON_COUNT: u32 = 17;

/// App identity, runtime sizes, title and description that `nak_main!` places in the non-alloc `.nak_manifest` ELF section
/// for `nak-pack`. The title and the description are UTF-8 padded with zero bytes, and an all zero field holds none.
#[rustfmt::skip]
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NakManifestSection {
    /// Sixteen-byte application identifier copied into `NakHeader`.
    pub app_id           : [u8; 16],
    /// Application version number copied into `NakHeader` (must be below `0xFFFF_FFFF`).
    pub app_version      : u32,
    /// Requested capability bitmask copied into `NakHeader` (must stay within `KNOWN_PERMISSIONS_MASK`).
    pub permissions      : u32,
    /// Guest call stack size in bytes (16 KB multiple up to `MAX_STACK_SIZE`).
    pub stack_size       : u32,
    /// Guest Ephemeral Frame Arena size in bytes (16 KB multiple up to `MAX_FRAME_ARENA_SIZE`).
    pub frame_arena_size : u32,
    /// Guest Persistent App Heap size in bytes (0 or 16 KB multiple up to `MAX_HEAP_SIZE`).
    pub heap_size        : u32,
    /// UTF-8 application title padded with trailing zero bytes (all zero when unset).
    pub title            : [u8; MAX_TITLE_SIZE],
    /// UTF-8 application description padded with trailing zero bytes (all zero when unset).
    pub description      : [u8; MAX_DESCRIPTION_SIZE],
}

impl NakManifestSection {
    /// The manifest of `app_id` with version 1, no permissions, the default sizes and no title or description.
    pub const fn new(app_id: [u8; 16]) -> Self {
        Self {
            app_id,
            app_version: 1,
            permissions: 0,
            stack_size: DEFAULT_STACK_SIZE,
            frame_arena_size: DEFAULT_FRAME_ARENA_SIZE,
            heap_size: DEFAULT_HEAP_SIZE,
            title: [0; MAX_TITLE_SIZE],
            description: [0; MAX_DESCRIPTION_SIZE],
        }
    }

    /// Sets `app_version` on the manifest.
    pub const fn app_version(mut self, app_version: u32) -> Self {
        self.app_version = app_version;
        self
    }

    /// Sets the `permissions` bitmask on the manifest.
    pub const fn permissions(mut self, permissions: u32) -> Self {
        self.permissions = permissions;
        self
    }

    /// Sets the guest call `stack_size` in bytes.
    pub const fn stack_size(mut self, stack_size: u32) -> Self {
        self.stack_size = stack_size;
        self
    }

    /// Sets the guest `frame_arena_size` in bytes.
    pub const fn frame_arena_size(mut self, frame_arena_size: u32) -> Self {
        self.frame_arena_size = frame_arena_size;
        self
    }

    /// Sets the guest persistent `heap_size` in bytes.
    pub const fn heap_size(mut self, heap_size: u32) -> Self {
        self.heap_size = heap_size;
        self
    }

    /// Fails the build of the guest when `title` is empty, longer than `MAX_TITLE_SIZE` or holds a character that
    /// `is_forbidden_metadata_char` rejects.
    pub const fn title(mut self, title: &str) -> Self {
        write_padded_metadata(&mut self.title, title);
        self
    }

    /// Fails the build of the guest when `description` is empty, longer than `MAX_DESCRIPTION_SIZE` or holds a
    /// character that `is_forbidden_metadata_char` rejects.
    pub const fn description(mut self, description: &str) -> Self {
        write_padded_metadata(&mut self.description, description);
        self
    }
}

/// Why a title or a description of an app fails validation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum MetadataTextError {
    /// Metadata string had zero bytes.
    Empty,
    /// Metadata string exceeded `MAX_TITLE_SIZE` or `MAX_DESCRIPTION_SIZE` (carries byte length).
    TooLong(usize),
    /// Metadata bytes were invalid UTF-8.
    InvalidUtf8,
    /// Metadata contained a control, BiDi, separator, or private-use character.
    ForbiddenChar(char),
    /// Zero-padded manifest field had nonzero bytes after the first NUL terminator.
    BytesAfterNul,
}

/// Fixed 160-byte header at the start of every `.nak` binary image.
// @SECURITY `signature` covers `SIG_DOMAIN`, `NakHeader[0..96]` (including `permissions`, `app_id`,
// `app_version`, and all per-section sizes), the SHA-256 of the payload and the trailing TLV records.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NakHeader {
    /// Four-byte file magic, must equal `NAK_MAGIC`.
    pub magic            : [u8; 4],
    /// Guest ABI version (`MIN_ABI_VERSION..=ABI_VERSION`).
    pub abi_version      : u16,
    /// Reserved header flags bitmask, must be `0`.
    pub flags            : u16,
    /// Requested guest capability bitmask (must stay within `KNOWN_PERMISSIONS_MASK`).
    pub permissions      : u32,
    /// Publisher-assigned application version (`0..0xFFFF_FFFF`).
    pub app_version      : u32,
    /// Sixteen-byte application identifier.
    pub app_id           : [u8; 16],
    /// 4-byte-aligned offset of the `render()` entry point within `.text` (`< code_size`).
    pub entry_offset     : u32,
    /// Byte length of the rv32im `.text` payload (4-byte multiple, at least 4).
    pub code_size        : u32,
    /// Byte length of the read-only `.rodata` payload.
    pub rodata_size      : u32,
    /// Byte length of the initialized read-write `.data` payload.
    pub data_size        : u32,
    /// Byte length of zero-initialized `.bss` memory appended after `.data`.
    pub bss_size         : u32,
    /// Guest call stack size in bytes (`OS_PAGE_SIZE..=MAX_STACK_SIZE`, page multiple).
    pub stack_size       : u32,
    /// Ephemeral Frame Arena size in bytes (`OS_PAGE_SIZE..=MAX_FRAME_ARENA_SIZE`, page multiple).
    pub frame_arena_size : u32,
    /// Persistent App Heap size in bytes (`0..=MAX_HEAP_SIZE`, page multiple).
    pub heap_size        : u32,
    /// Ed25519 publisher public key that signs this image (at byte offset 64).
    pub pubkey           : [u8; 32],
    /// Ed25519 signature over `SIG_DOMAIN`, `NakHeader[0..96]`, payload SHA-256, and trailing TLV.
    pub signature        : [u8; 64],
}

/// Whether a viewport size lies in the range `min..end` of `FrameContext::valid_w_min` and `valid_w_end` (or the heights),
/// with an end of 0 for no upper bound.
pub const fn is_in_valid_range(size: u16, min: u16, end: u16) -> bool {
    size >= min && (end == 0 || size < end)
}

/// Whether `ch` is a character a title or a description of an app never holds. These are the C0 and C1 controls,
/// DEL, the BiDi controls, the line and paragraph separators and the three Private Use ranges, where the `icon::*`
/// characters of the Host lie.
pub const fn is_forbidden_metadata_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{0000}'..='\u{001F}'
            | '\u{007F}'
            | '\u{0080}'..='\u{009F}'
            | '\u{061C}'
            | '\u{200E}'..='\u{200F}'
            | '\u{202A}'..='\u{202E}'
            | '\u{2066}'..='\u{2069}'
            | '\u{2028}'..='\u{2029}'
            | '\u{E000}'..='\u{F8FF}'
            | '\u{F0000}'..='\u{FFFFD}'
            | '\u{100000}'..='\u{10FFFD}'
    )
}

/// The text of `bytes` when it holds 1 to `max_len` bytes of UTF-8 with no character `is_forbidden_metadata_char` rejects.
pub const fn validate_metadata_str(
    bytes: &[u8],
    max_len: usize,
) -> Result<&str, MetadataTextError> {
    if bytes.is_empty() {
        return Err(MetadataTextError::Empty);
    }
    if bytes.len() > max_len {
        return Err(MetadataTextError::TooLong(bytes.len()));
    }
    let Ok(text) = core::str::from_utf8(bytes) else {
        return Err(MetadataTextError::InvalidUtf8);
    };
    let mut at = 0;
    while at < bytes.len() {
        let (ch, len) = decode_valid_char(bytes, at);
        if is_forbidden_metadata_char(ch) {
            return Err(MetadataTextError::ForbiddenChar(ch));
        }
        at += len;
    }
    Ok(text)
}

/// The text of a title or a description field of `NakManifestSection`, or `None` for an all zero field.
// @SECURITY Every byte after the first zero byte is zero too, so two manifests that show the same text never differ
// in hidden bytes.
pub const fn read_padded_metadata(field: &[u8]) -> Result<Option<&str>, MetadataTextError> {
    let mut len = 0;
    while len < field.len() && field[len] != 0 {
        len += 1;
    }
    let mut at = len;
    while at < field.len() {
        if field[at] != 0 {
            return Err(MetadataTextError::BytesAfterNul);
        }
        at += 1;
    }
    if len == 0 {
        return Ok(None);
    }
    match validate_metadata_str(field.split_at(len).0, field.len()) {
        Ok(text) => Ok(Some(text)),
        Err(error) => Err(error),
    }
}

/// Splits an untrusted `.nak` image into its header, payload sections and trailing TLV records, and checks every
/// size of the header, the length of the image and every TLV record. It checks no signature.
pub fn parse_nak_envelope(bytes: &[u8]) -> Result<NakEnvelope<'_>, EnvelopeError> {
    let Some(header_bytes) = bytes.get(..size_of::<NakHeader>()) else {
        return Err(EnvelopeError::TooShort { len: bytes.len() });
    };
    // @SECURITY `pod_read_unaligned` copies out of the buffer, and `bytemuck::from_bytes` would panic on a network
    // buffer that is not aligned for the `u32` fields of `NakHeader`.
    let header: NakHeader = bytemuck::pod_read_unaligned(header_bytes);
    let layout = SectionLayout::from_header(&header).map_err(EnvelopeError::Header)?;
    let code_end = size_of::<NakHeader>() as u64 + header.code_size as u64;
    let rodata_end = code_end + header.rodata_size as u64;
    let payload_end = rodata_end + header.data_size as u64;
    if (bytes.len() as u64) < payload_end {
        return Err(EnvelopeError::TruncatedPayload {
            expected: payload_end,
            actual: bytes.len() as u64,
        });
    }
    // Every end is at most `bytes.len()`, so the casts are exact
    let (code_end, rodata_end, payload_end) =
        (code_end as usize, rodata_end as usize, payload_end as usize);
    let trailing_tlv = &bytes[payload_end..];
    let metadata = parse_trailing_tlv(trailing_tlv)?;
    Ok(NakEnvelope {
        header,
        layout,
        code: &bytes[size_of::<NakHeader>()..code_end],
        rodata: &bytes[code_end..rodata_end],
        data: &bytes[rodata_end..payload_end],
        payload: &bytes[size_of::<NakHeader>()..payload_end],
        trailing_tlv,
        title: metadata.title,
        description: metadata.description,
    })
}

/// Parses and validates strictly ascending trailing TLV records up to `MAX_TRAILING_TLV_SIZE`, returning extracted metadata.
pub fn parse_trailing_tlv(trailing_tlv: &[u8]) -> Result<TlvMetadata<'_>, EnvelopeError> {
    if trailing_tlv.len() > MAX_TRAILING_TLV_SIZE {
        return Err(EnvelopeError::TrailingTlvTooLarge(trailing_tlv.len()));
    }
    let mut metadata = TlvMetadata {
        title: None,
        description: None,
    };
    let mut previous_tag = 0;
    let mut records = trailing_tlv;
    while !records.is_empty() {
        let Some((record_header, rest)) = records.split_first_chunk::<TLV_HEADER_SIZE>() else {
            return Err(EnvelopeError::MalformedTlv);
        };
        let [tag_low, tag_high, len @ ..] = *record_header;
        let tag = u16::from_le_bytes([tag_low, tag_high]);
        let Some((value, rest)) = rest.split_at_checked(u32::from_le_bytes(len) as usize) else {
            return Err(EnvelopeError::MalformedTlv);
        };
        if (tag & !TLV_CRITICAL_BIT) == 0 {
            return Err(EnvelopeError::ReservedTlvTag(tag));
        }
        // @SECURITY Strictly ascending tags do not leave room for a second title that a reader taking the last one would show
        if tag <= previous_tag {
            return Err(EnvelopeError::NonAscendingTlvTag(tag));
        }
        previous_tag = tag;
        match tag {
            TLV_TAG_TITLE => {
                let text = validate_metadata_str(value, MAX_TITLE_SIZE);
                metadata.title = Some(text.map_err(EnvelopeError::InvalidTitle)?);
            }
            TLV_TAG_DESCRIPTION => {
                let text = validate_metadata_str(value, MAX_DESCRIPTION_SIZE);
                metadata.description = Some(text.map_err(EnvelopeError::InvalidDescription)?);
            }
            _ if (tag & TLV_CRITICAL_BIT) != 0 => {
                return Err(EnvelopeError::UnsupportedCriticalTag(tag));
            }
            _ => {}
        }
        records = rest;
    }
    Ok(metadata)
}

/// Checks that the leading `sig <hex>` line of a `.sym` table matches `signature` and returns the remaining body bytes.
pub fn strip_sym_tag<'a>(table: &'a [u8], signature: &[u8; 64]) -> Option<&'a [u8]> {
    let (line, body) = match table.iter().position(|&byte| byte == b'\n') {
        Some(end) => (&table[..end], &table[end + 1..]),
        None => (table, &table[table.len()..]),
    };
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let digits = line.strip_prefix(SYM_TAG_PREFIX.as_bytes())?;
    let is_this_build = digits.len() == 2 * SYM_TAG_SIZE
        && digits
            .as_chunks::<2>()
            .0
            .iter()
            .zip(&signature[..SYM_TAG_SIZE])
            .all(|(pair, &byte)| {
                *pair == [encode_hex_nibble(byte >> 4), encode_hex_nibble(byte & 0xF)]
            });
    is_this_build.then_some(body)
}

/// Hex string length (`64` ASCII bytes) of a 32-byte Ed25519 public key.
pub const PUBKEY_HEX_LEN: usize = 64;

/// Failure returned by `decode_pubkey_hex` when parsing a hex-encoded Ed25519 public key.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum PubkeyHexError {
    /// Input length differed from `PUBKEY_HEX_LEN` (carries actual byte length).
    WrongLength(usize),
    /// Input contained a byte outside ASCII hexadecimal digits.
    InvalidHexDigit,
}

/// Encodes a 32-byte Ed25519 public key as 64 lowercase ASCII hex bytes.
pub fn encode_pubkey_hex(pubkey: &[u8; 32]) -> [u8; PUBKEY_HEX_LEN] {
    let mut out = [0; PUBKEY_HEX_LEN];
    for (pair, &byte) in out.as_chunks_mut::<2>().0.iter_mut().zip(pubkey) {
        *pair = [encode_hex_nibble(byte >> 4), encode_hex_nibble(byte & 0xF)];
    }
    out
}

/// Decodes a 64-character ASCII hex string into a 32-byte Ed25519 public key.
pub fn decode_pubkey_hex(text: &str) -> Result<[u8; 32], PubkeyHexError> {
    let digits = text.as_bytes();
    if digits.len() != PUBKEY_HEX_LEN {
        return Err(PubkeyHexError::WrongLength(text.len()));
    }
    let read_digit = |digit: u8| char::from(digit).to_digit(16);
    let mut pubkey = [0; 32];
    for (byte, &[high, low]) in pubkey.iter_mut().zip(digits.as_chunks::<2>().0) {
        let (Some(high), Some(low)) = (read_digit(high), read_digit(low)) else {
            return Err(PubkeyHexError::InvalidHexDigit);
        };
        *byte = (high << 4 | low) as u8;
    }
    Ok(pubkey)
}

const fn encode_hex_nibble(nibble: u8) -> u8 {
    if nibble < 10 {
        b'0' + nibble
    } else {
        b'a' + nibble - 10
    }
}

/// Rejection reasons for a `NakHeader` whose sizes violate the protocol caps or alignment rules.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HeaderError {
    /// Leading 4 bytes did not match `NAK_MAGIC`.
    BadMagic,
    /// `abi_version` fell outside `MIN_ABI_VERSION..=ABI_VERSION`.
    UnsupportedAbiVersion(u16),
    /// Header `flags` carried unknown nonzero bits.
    UnsupportedFlags(u16),
    /// Header `permissions` carried bits outside `KNOWN_PERMISSIONS_MASK`.
    UnsupportedPermissions(u32),
    /// Header `app_version` equaled the reserved sentinel `0xFFFF_FFFF`.
    InvalidAppVersion(u32),
    /// Combined `code_size + rodata_size` exceeded `MAX_CODE_RODATA_SIZE`.
    CodeRodataTooLarge,
    /// Combined `data_size + bss_size` exceeded `MAX_DATA_BSS_SIZE`.
    DataBssTooLarge,
    /// `code_size` was below 4 bytes or misaligned to 4 bytes.
    InvalidCodeSize(u32),
    /// `entry_offset` reached or passed `code_size` or was misaligned to 4 bytes.
    InvalidEntryOffset(u32),
    /// `stack_size` fell outside `OS_PAGE_SIZE..=MAX_STACK_SIZE` or was misaligned to `OS_PAGE_SIZE`.
    InvalidStackSize(u32),
    /// `frame_arena_size` fell outside `OS_PAGE_SIZE..=MAX_FRAME_ARENA_SIZE` or was misaligned to `OS_PAGE_SIZE`.
    InvalidFrameArenaSize(u32),
    /// `heap_size` exceeded `MAX_HEAP_SIZE` or was misaligned to `OS_PAGE_SIZE`.
    InvalidHeapSize(u32),
}

/// Why the bytes of a `.nak` image fail `parse_nak_envelope`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EnvelopeError {
    /// Image buffer was shorter than the 160-byte `NakHeader`.
    TooShort {
        /// Actual input byte length.
        len: usize,
    },
    /// Embedded `NakHeader` failed `SectionLayout` validation.
    Header(HeaderError),
    /// Image buffer ended before the declared `code`, `.rodata`, and `.data` payload bytes.
    TruncatedPayload {
        /// Minimum byte length required by `NakHeader` section sizes.
        expected: u64,
        /// Actual input byte length.
        actual: u64,
    },
    /// Trailing TLV slice exceeded `MAX_TRAILING_TLV_SIZE`.
    TrailingTlvTooLarge(usize),
    /// A trailing TLV record was truncated mid-header or mid-value.
    MalformedTlv,
    /// A TLV record used reserved tag `0` (with or without `TLV_CRITICAL_BIT`).
    ReservedTlvTag(u16),
    /// A TLV tag was less than or equal to the preceding tag.
    NonAscendingTlvTag(u16),
    /// An unknown TLV tag set `TLV_CRITICAL_BIT` and must be rejected.
    UnsupportedCriticalTag(u16),
    /// `TLV_TAG_TITLE` payload failed metadata string validation.
    InvalidTitle(MetadataTextError),
    /// `TLV_TAG_DESCRIPTION` payload failed metadata string validation.
    InvalidDescription(MetadataTextError),
}

/// The parts of a `.nak` image that `parse_nak_envelope` checked, borrowed from the image.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
pub struct NakEnvelope<'a> {
    /// Validated 160-byte `NakHeader` copied from the image prefix.
    pub header       : NakHeader,
    /// Derived 4 GB sandbox section offsets for this header.
    pub layout       : SectionLayout,
    /// Guest rv32im `.text` instruction bytes.
    pub code         : &'a [u8],
    /// Guest read-only `.rodata` bytes.
    pub rodata       : &'a [u8],
    /// Guest initialized `.data` bytes.
    pub data         : &'a [u8],
    /// The code, the `.rodata` and the `.data` bytes, whose SHA-256 the signed message holds.
    pub payload      : &'a [u8],
    /// The TLV records after the payload, signed as they are.
    pub trailing_tlv : &'a [u8],
    /// Optional validated app title from `TLV_TAG_TITLE`.
    pub title        : Option<&'a str>,
    /// Optional validated app description from `TLV_TAG_DESCRIPTION`.
    pub description  : Option<&'a str>,
}

/// Validated optional app metadata extracted from trailing TLV records by `parse_trailing_tlv`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct TlvMetadata<'a> {
    /// App title from `TLV_TAG_TITLE`, if present.
    pub title: Option<&'a str>,
    /// App description from `TLV_TAG_DESCRIPTION`, if present.
    pub description: Option<&'a str>,
}

/// Byte offsets of every guest section inside the 4 GB Arena, derived only from `NakHeader` sizes.
///
/// ```text
/// 0x0000_0000 .. 0x0001_0000          Null Guard
/// 0x0001_0000 .. rodata_offset        .text VMA (code lives in Host memory)
/// rodata_offset .. +rodata_size       .rodata (read-only)
/// [16 KB guard at least]
/// data_offset .. +data_bss_size       .data then .bss (read-write)
/// [64 KB guard at least]
/// frame_arena_offset .. +size         Ephemeral Frame Arena (FrameContext at the start)
/// [64 KB guard at least]
/// heap_offset .. +heap_size           Persistent App Heap
/// stack_offset .. STACK_TOP           Call Stack (sp starts at STACK_TOP)
/// STACK_TOP .. 2^32                   unmapped
/// ```
// @INVARIANT `.rodata` and `.data` VMAs are baked into guest code by the linker (`AUIPC`). `nak-sdk/link.x` places
// `.rodata` at `rodata_offset`, `.data` at `data_offset`, and `.bss` right after `.data` to match `SectionLayout`,
// and `nak-pack` verifies every section VMA against these offsets.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct SectionLayout {
    /// Guest virtual entry PC (`ARENA_CODE_OFFSET + entry_offset`).
    pub entry_pc           : u32,
    /// Guest virtual start address of `.rodata` (16 KB aligned).
    pub rodata_offset      : u32,
    /// Unrounded `.rodata` byte size from `NakHeader`.
    pub rodata_size        : u32,
    /// Guest virtual start address of `.data` (64 KB aligned, guarded from `.rodata`).
    pub data_offset        : u32,
    /// Combined `.data + .bss` byte size.
    pub data_bss_size      : u32,
    /// Lowest mapped guest address of the Call Stack (`STACK_TOP - stack_size`).
    pub stack_offset       : u32,
    /// Initial stack pointer and exclusive upper bound of the Call Stack (`STACK_TOP`).
    pub stack_top          : u32,
    /// Guest virtual start address of the Ephemeral Frame Arena (64 KB aligned).
    pub frame_arena_offset : u32,
    /// Ephemeral Frame Arena byte size (16 KB multiple).
    pub frame_arena_size   : u32,
    /// Guest virtual start address of the Persistent App Heap (64 KB aligned).
    pub heap_offset        : u32,
    /// Persistent App Heap byte size (0 or 16 KB multiple).
    pub heap_size          : u32,
}

impl SectionLayout {
    /// Validates every size cap and alignment rule of `h`, then computes the section offsets.
    pub const fn from_header(h: &NakHeader) -> Result<Self, HeaderError> {
        if !matches!(h.magic, NAK_MAGIC) {
            return Err(HeaderError::BadMagic);
        }
        if h.abi_version < MIN_ABI_VERSION || h.abi_version > ABI_VERSION {
            return Err(HeaderError::UnsupportedAbiVersion(h.abi_version));
        }
        if h.flags != 0 {
            return Err(HeaderError::UnsupportedFlags(h.flags));
        }
        if (h.permissions & !KNOWN_PERMISSIONS_MASK) != 0 {
            return Err(HeaderError::UnsupportedPermissions(h.permissions));
        }
        if h.app_version == u32::MAX {
            return Err(HeaderError::InvalidAppVersion(h.app_version));
        }
        // @SECURITY Sums in `u64` so `code_size = 0xFFFF_F000, rodata_size = 0x2000` cannot wrap
        // a `u32` addition below the cap.
        if (h.code_size as u64) + (h.rodata_size as u64) > MAX_CODE_RODATA_SIZE as u64 {
            return Err(HeaderError::CodeRodataTooLarge);
        }
        if (h.data_size as u64) + (h.bss_size as u64) > MAX_DATA_BSS_SIZE as u64 {
            return Err(HeaderError::DataBssTooLarge);
        }
        if h.code_size < 4 || h.code_size & 3 != 0 {
            return Err(HeaderError::InvalidCodeSize(h.code_size));
        }
        if h.entry_offset >= h.code_size || h.entry_offset & 3 != 0 {
            return Err(HeaderError::InvalidEntryOffset(h.entry_offset));
        }
        if !is_page_multiple_in(h.stack_size, OS_PAGE_SIZE, MAX_STACK_SIZE) {
            return Err(HeaderError::InvalidStackSize(h.stack_size));
        }
        if !is_page_multiple_in(h.frame_arena_size, OS_PAGE_SIZE, MAX_FRAME_ARENA_SIZE) {
            return Err(HeaderError::InvalidFrameArenaSize(h.frame_arena_size));
        }
        if !is_page_multiple_in(h.heap_size, 0, MAX_HEAP_SIZE) {
            return Err(HeaderError::InvalidHeapSize(h.heap_size));
        }

        // @INVARIANT The caps above bound every offset below the stack under `2^27`, so this `u32` arithmetic cannot
        // overflow (proven at compile time by the worst-case header in the contract block).
        let rodata_offset = align_up(ARENA_CODE_OFFSET + h.code_size, OS_PAGE_SIZE);
        let rodata_end = rodata_offset + align_up(h.rodata_size, OS_PAGE_SIZE);
        let data_offset = align_up(rodata_end + OS_PAGE_SIZE, SHARED_SECTION_ALIGN);
        let data_bss_size = h.data_size + h.bss_size;
        let data_bss_end = data_offset + align_up(data_bss_size, OS_PAGE_SIZE);
        let frame_arena_offset =
            align_up(data_bss_end + SHARED_SECTION_ALIGN, SHARED_SECTION_ALIGN);
        let frame_arena_end = frame_arena_offset + h.frame_arena_size;
        let heap_offset = align_up(frame_arena_end + SHARED_SECTION_ALIGN, SHARED_SECTION_ALIGN);

        Ok(Self {
            entry_pc: ARENA_CODE_OFFSET + h.entry_offset,
            rodata_offset,
            rodata_size: h.rodata_size,
            data_offset,
            data_bss_size,
            stack_offset: STACK_TOP - h.stack_size,
            stack_top: STACK_TOP,
            frame_arena_offset,
            frame_arena_size: h.frame_arena_size,
            heap_offset,
            heap_size: h.heap_size,
        })
    }
}

/// Shared 256-byte header at the start of the Ephemeral Frame Arena (`frame_arena_offset`, passed in `a0`), in four
/// cache lines. The Host writes lines 0, 1 and 3 before `render()` and the guest writes line 2. Pass 0 refuses a frame
/// that sets a reserved output bit or a reserved output field, and the reserved input fields reach the guest as 0.
/// A guest on `nak-sdk` reads the input through the methods of the `nak_sdk::Frame` its `render` gets, and the viewport
/// and the hover through `Ui`, and `Ui` writes the output fields when `render` returns.
///
/// The Host calls `render()` on the first frame, clicks, redraw requests, focus changes, text edits or Enter presses,
/// keys or text sent to the active View, hover changes when the last frame set `FRAME_OUTPUT_HOVER_WAKE`, watched box
/// changes, scheduled `wake_at_us` deadlines, visibility changes, and `Environment` updates. When a View captures input,
/// `render()` also runs on capture start/end, pointer moves, and wheel events (and outside capture, on wheel events over
/// an element with no scroll container around it that overflows on the axis of the wheel). A change of the viewport (a
/// window resize, a zoom, a pane divider) runs `render()` in its frame when the viewport leaves the ranges `valid_w_*`
/// and `valid_h_*` of the last frame. A watched element, the root included, runs `render()` after the solve that changed
/// its box. Scrolling, other resizes and pointer moves outside capture skip guest execution. Guests emit their full UI
/// each frame and leave layout sizing to the Host. The crate doc of `nak-ui` names the three levels of a responsive
/// page.
///
/// The input region is the last `host_input_bytes` bytes of the Frame Arena, `input_base = frame_arena_offset +
/// frame_arena_size - host_input_bytes`. It holds, each block 8-byte aligned, the `TextSplice` and its inserted bytes
/// when `FRAME_INPUT_TEXT_EDITED` or `FRAME_INPUT_TEXT_SUBMITTED` is set (always at `input_base`), the `WatchEntry`
/// array at `watch_offset`, the `InputEvent` array at `events_offset`, and the texts the events point at. Every
/// `*_offset` of the input region is a guest address, 0 when its length or count is 0.
// @PERF align(64) puts each line on one L1 cache line, so every line has one writer (the Host writes lines 0, 1 and 3,
// the guest line 2), and align(256) would also realign the Host stack where run_render takes the struct by value
// @INVARIANT Integer-only fields so rv32im guests never require hardware FPU instructions or soft-float routines
#[rustfmt::skip]
#[repr(C, align(64))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct FrameContext {
    /// Page area width in logical pixels when this frame was built, the widest box whose device pixels fit the View.
    /// A guest reads it through `Ui::viewport_w`, which records the range, so a frame that branches on it renders again
    /// only when the width crosses a value it was compared with.
    pub viewport_w         : u16,
    /// Like `viewport_w`, the height.
    pub viewport_h         : u16,
    /// The device pixels per logical pixel, in thousandths, 1250 on a display at 125 %. A guest writes the lengths of a
    /// `UiElement` and reads sizes and positions in logical pixels, apart from `WatchEntry::dev_inner_w` and
    /// `dev_inner_h`.
    pub scale_permille     : u16,
    /// The `key::MOD_*` keys held when the Host built this frame.
    pub modifiers          : u16,
    /// The logical pixel of the pointer relative to the View, rounded down, or -1 outside it. During the drag of an
    /// `EXT_DRAG_CAPTURE` element it follows the pointer past the edges of the View, where it can be negative. With
    /// `FRAME_INPUT_HAS_CAPTURE` set, the point where the pointer was locked.
    pub mouse_x            : i16,
    /// Like `mouse_x`, on the vertical axis.
    pub mouse_y            : i16,
    /// The `FRAME_INPUT_*` bits.
    pub input_flags        : u32,
    /// Id of the element currently held down by the primary pointer button when the Host built this frame, or 0.
    /// Already 0 on the frame whose events deliver the button release.
    pub pressed_id         : u64,
    /// The id of the element the left button pressed since the previous `render()`, or 0. It is the element under the pointer drawn last among those whose id is not 0, or 0 when that element has `DISABLED_ID`, so a press on an enabled or disabled child leaves its parent unclicked. The Host sets it on the press of the button.
    pub clicked_id         : u64,
    /// The id of the text input or the other control with the focus, or 0.
    pub focused_id         : u64,
    /// Microseconds since `nak` started, in whole milliseconds. It never goes back, and `Ui::request_redraw_at` takes a time on the same clock.
    // @SECURITY Rounded to the millisecond while several origins share the process, and to the microsecond in
    // Process-per-Origin mode.
    pub timestamp_us       : u64,
    /// The guest address of this `FrameContext` and the start of the Frame Arena.
    pub frame_arena_offset : u32,
    /// The bytes of the Frame Arena, the `frame_arena_size` of `nak_main!` rounded up to a 16 KB page.
    pub frame_arena_size   : u32,
    /// The guest address of the Persistent App Heap.
    pub heap_offset        : u32,
    /// The bytes of the Persistent App Heap, the `heap_size` of `nak_main!` rounded up to a 16 KB page.
    pub heap_size          : u32,
    /// Hovered element id followed by its identified ancestors (nearest first), padded with `0`. The walk stops at
    /// `DISABLED_ID`, so hovering a disabled element leaves this array zeroed, and a disabled ancestor stops propagation
    /// past itself. Deeper trees truncate the outermost ancestors.
    pub hover_ids          : [u64; FRAME_HOVER_IDS],
    /// Reserved for the route of the View in the input region, 0.
    pub route_offset       : u32,
    /// Reserved, 0.
    pub route_len          : u32,
    /// The guest address of the `InputEvent` array in the input region, oldest first.
    pub events_offset      : u32,
    /// The events at `events_offset`. Events that do not fit the input region wait for the next `render()` in their order.
    pub events_count       : u32,
    /// The `FRAME_OUTPUT_*` bits.
    pub output_flags       : u32,
    /// The elements written from `FRAME_ELEMENTS_OFFSET` up.
    pub element_count      : u32,
    /// Counts the text and the ext table written down from the bottom of the input region.
    pub frame_bytes_used   : u32,
    /// The guest address of the ext table, `ext_count` words of `u32` 4-byte aligned in `.rodata`, `.data + .bss`, the
    /// heap, the last `frame_bytes_used` bytes below the input region or the input region, or 0 with no table. A table the
    /// Host cannot read fails the frame.
    pub ext_offset         : u32,
    /// The words of the ext table, at most `MAX_EXT_WORDS`.
    pub ext_count          : u32,
    /// Reserved for submissions to the Host, 0.
    pub sqe_offset         : u32,
    /// The smallest viewport width in logical px at which this frame stays valid. The frame is valid for the widths from
    /// `valid_w_min` up to `valid_w_end`, the end left out, and both 0 mean a frame that read no width. The Host runs
    /// `render()` before its next solve once the width leaves the range, and Pass 0 refuses a frame whose range leaves
    /// out the width it was built at. `nak-sdk` fills the range from `Ui::viewport_w`.
    pub valid_w_min        : u16,
    /// The end of the range of `valid_w_min`, left out of it, or 0 for no upper bound.
    pub valid_w_end        : u16,
    /// Like `valid_w_min`, the heights, filled from `Ui::viewport_h`.
    pub valid_h_min        : u16,
    /// Like `valid_w_end`, the heights.
    pub valid_h_end        : u16,
    /// 0 asks for no timed redraw. Any other value asks the Host to call `render()` again once `timestamp_us` has reached it.
    /// `FRAME_OUTPUT_REQUEST_REDRAW` asks for the next frame and wins when both are set. Any input event listed on
    /// `FrameContext` still runs `render()` earlier, and the time written in that frame replaces this one. A hidden View
    /// never wakes for it.
    pub redraw_at_us       : u64,
    /// 0 asks for no timer. Any other value asks the Host to call `render()` again once `timestamp_us` has reached it,
    /// also while the View is hidden. A visible View wakes at the earlier of this time and `redraw_at_us`. A hidden View
    /// wakes at the first whole second of the Host clock at or after this time, at most once a second, and the wake waits
    /// while the hidden frames of the guests signed with its key ran past 50,000,000 instructions a minute. A change of
    /// the clock of the computer and a resume from sleep wake every View with a timer. The time written in the next frame
    /// replaces this one.
    pub wake_at_us         : u64,
    /// The id of an element of this frame that takes the focus and asks for it, or 0. The Host moves the focus to it in
    /// the active View when neither the address bar nor the capture holds the keys, and refuses an element behind an
    /// open `A11Y_MODAL`.
    pub requested_focus_id : u64,
    /// Guest address of the UTF-8 View title (must reside in a valid text section, same as `UiElement::text_offset`).
    /// The Host truncates to `MAX_TITLE_SIZE` bytes on a UTF-8 boundary and strips `is_forbidden_metadata_char` codepoints.
    pub title_offset       : u32,
    /// The bytes of the title. 0 drops the title of the frame, and the View shows the title of its manifest.
    pub title_len          : u16,
    /// Reserved, 0, the count of the submissions at `sqe_offset`.
    pub sqe_count          : u16,
    /// One bit for each `key::*` scancode held while this View receives the keys, scancode `n` at bit `n % 64` of
    /// word `n / 64`.
    pub scancodes_down     : [u64; 4],
    /// Reserved for completions of the Host, 0.
    pub cqe_offset         : u32,
    /// Reserved, 0.
    pub cqe_count          : u32,
    /// The guest address of the `WatchEntry` array in the input region, in the order of the elements.
    pub watch_offset       : u32,
    /// The entries at `watch_offset`, at most `max_watch_entries(frame_arena_size)`, and 0 in the first frame.
    pub watch_count        : u32,
    /// Milliseconds since 1970-01-01 UTC when the Host built this frame. It can go back when the clock of the computer is set.
    pub wall_clock_ms      : u64,
    /// The bytes of the input region at the top of the Frame Arena, a multiple of `HOST_INPUT_ALIGN` and at most
    /// `frame_arena_size / MAX_HOST_INPUT_DIVISOR`. The guest writes no byte there and none above it.
    pub host_input_bytes   : u32,
    /// Reserved, 0.
    pub reserved_in        : u32,
}

impl FrameContext {
    /// Whether the window does not show this View, `FRAME_INPUT_HIDDEN`.
    #[inline]
    pub const fn is_hidden(&self) -> bool {
        self.input_flags & FRAME_INPUT_HIDDEN != 0
    }

    /// Whether the key at `scancode`, a `key::*` HID usage, is held.
    #[inline]
    pub const fn is_scancode_down(&self, scancode: u8) -> bool {
        (self.scancodes_down[(scancode / 64) as usize] >> (scancode % 64)) & 1 != 0
    }

    /// The guest address where the input region starts.
    #[inline]
    pub const fn calculate_input_base(&self) -> u32 {
        self.frame_arena_offset + self.frame_arena_size - self.host_input_bytes
    }
}

/// The edit of a text input since the previous `render()`, at the start of the input region with its `inserted_len` bytes of
/// UTF-8 after it. The guest replaces the `removed` bytes from `start` with them only while its buffer holds `base_len` bytes,
/// and `start` and `start + removed` fall on character boundaries.
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct TextSplice {
    /// The id of the text input the edit and the Enter belong to, also after the focus left it.
    pub field_id     : u64,
    /// Expected byte length of the guest text buffer before applying this splice.
    pub base_len     : u32,
    /// UTF-8 character-boundary byte offset where replacement begins.
    pub start        : u32,
    /// Byte count removed starting at `start` (ending on a character boundary).
    pub removed      : u32,
    /// Byte length of the UTF-8 replacement slice immediately following this struct.
    pub inserted_len : u32,
}

/// The box inside the padding of an element with a `WATCH` after the last layout of the Host, in the logical pixels of the
/// View where `PointerEvent::x_subpx / 16` lies, after the scrolls of every scroll container around the element. A container
/// with `LAYOUT_SCROLL_Y` has the height of its content in `content_h` and its scroll in `scroll_y`, and a container with
/// `LAYOUT_SCROLL_X` has the width of its content in `content_w` and its scroll in `scroll_x`. On an axis without its bit
/// an element has the content equal to its box and a scroll of 0. In a container with `LAYOUT_SCROLL_Y`, `anchor_id` names
/// the element the Host keeps in place when the content above it changes, chosen as CSS Scroll Anchoring chooses it.
/// `anchor_offset` is the distance of that element below the top of the box inside the padding. Both are 0 at a scroll of
/// 0 and when no element with an id meets the scrollport. `rendered_h` is 0 on an element without an `EXT_VIRTUAL_LIST`
/// block.
///
/// The entry of an element with an `EXT_VIRTUAL_LIST` block reads as the entry of a list that scrolls itself. `scroll_y` is
/// the top of the view below the top of the list inside its padding, negative while the list starts below the top of the
/// view. `h` is the height of the view and `dev_inner_h` its device pixels. `content_h` is the inner height of the list,
/// `above_h + rows + below_h`, and `rendered_h` the height of the written rows. `anchor_id` and `anchor_offset` are the
/// anchor of the scroll container of the view when it lies inside the list, its offset measured from the top of the view,
/// and 0 otherwise. `x`, `y` and `w` stay the box. The list fills the width of its parent, or its `max_w`, so a new range
/// of rows leaves `w` as it was.
///
/// Such a guest writes its rows around the row of `anchor_id`, `(h + anchor_offset).max(0)` of height above it and
/// `(2 * h - anchor_offset).max(h)` from it down, counted by `rendered_h` over the rows of its last frame. With an
/// `anchor_id` of 0 or of no row it starts at the row its estimate puts at `scroll_y.max(0)`, at most the last row. It ends
/// the range at the count of rows, and counts by its estimate when its last frame wrote no row. Its `above_h` and
/// `below_h` are the rows it leaves out at each end times the estimate of a row and its gap.
///
/// `w` and `h` are the largest logical sizes whose device pixels fit the box, so a child of that size never overflows it.
/// `x`, `y` and the scrolls round up, and `content_w` and `content_h` are `w` and `h` plus the overflow of the content
/// rounded up, so `scroll_y + h` reaches `content_h` at the end of the content, and `scroll_x + w` reaches `content_w`. A
/// box that fills the window sets `expand_w` and `expand_h`.
///
/// `dev_inner_w, dev_inner_h` are the device pixels of the box, the size of a `Ui::pixels` buffer drawn one pixel of the
/// buffer per pixel of the screen.
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct WatchEntry {
    /// Unique watched element `id` from `UiElement`.
    pub id            : u64,
    /// Scroll-anchoring target element `id` in a `LAYOUT_SCROLL_Y` container, or `0`.
    pub anchor_id     : u64,
    /// Content-box left coordinate in View logical pixels after ancestor scroll offsets.
    pub x             : i32,
    /// Content-box top coordinate in View logical pixels after ancestor scroll offsets.
    pub y             : i32,
    /// Content-box width in logical pixels that fits inside its device-pixel box.
    pub w             : u32,
    /// Content-box height in logical pixels (or scrollport height for `EXT_VIRTUAL_LIST`).
    pub h             : u32,
    /// Total scrollable content width in logical pixels (equals `w` without `LAYOUT_SCROLL_X`).
    pub content_w     : u32,
    /// Total scrollable content height in logical pixels (equals `h` without `LAYOUT_SCROLL_Y`).
    pub content_h     : u32,
    /// Current horizontal scroll offset in logical pixels (`0` without `LAYOUT_SCROLL_X`).
    pub scroll_x      : i32,
    /// Current vertical scroll offset in logical pixels (or list offset for `EXT_VIRTUAL_LIST`).
    pub scroll_y      : i32,
    /// Distance in logical pixels of `anchor_id` below the scrollport content top (`0` when unanchored).
    pub anchor_offset : i32,
    /// Height in logical pixels of written virtual-list rows (`0` without `EXT_VIRTUAL_LIST`).
    pub rendered_h    : u32,
    /// Content-box width in physical device pixels.
    pub dev_inner_w   : u16,
    /// Content-box height in physical device pixels.
    pub dev_inner_h   : u16,
    /// Watch status bitmask (`WATCH_FLAG_VISIBLE`).
    pub flags         : u32,
}

/// One event of the input region, an `EVENT_*` kind, the `key::MOD_*` keys held and 28 bytes of payload read with the method
/// of the kind.
/// A guest skips a kind it does not know.
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct InputEvent {
    /// Event discriminant (`EVENT_KEY_DOWN` through `EVENT_DISMISSED`).
    pub kind: u16,
    /// Active `MOD_*` modifier mask when this event was recorded.
    pub modifiers: u16,
    /// 28-byte event-specific payload decoded by the accessor matching `kind`.
    pub payload: [u32; 7],
}

impl InputEvent {
    /// The key of an `EVENT_KEY_DOWN` or an `EVENT_KEY_UP`.
    #[inline]
    pub fn key(&self) -> Option<KeyEvent> {
        matches!(self.kind, EVENT_KEY_DOWN | EVENT_KEY_UP).then(|| bytemuck::cast(self.payload))
    }

    /// The text of an `EVENT_TEXT_COMMITTED`.
    #[inline]
    pub fn text_committed(&self) -> Option<TextCommittedEvent> {
        (self.kind == EVENT_TEXT_COMMITTED).then(|| bytemuck::cast(self.payload))
    }

    /// The pointer of an `EVENT_POINTER`.
    #[inline]
    pub fn pointer(&self) -> Option<PointerEvent> {
        (self.kind == EVENT_POINTER).then(|| bytemuck::cast(self.payload))
    }

    /// The wheel of an `EVENT_WHEEL`.
    #[inline]
    pub fn wheel(&self) -> Option<WheelEvent> {
        (self.kind == EVENT_WHEEL).then(|| bytemuck::cast(self.payload))
    }

    /// The environment of an `EVENT_ENVIRONMENT`.
    #[inline]
    pub fn environment(&self) -> Option<EnvironmentEvent> {
        (self.kind == EVENT_ENVIRONMENT).then(|| bytemuck::cast(self.payload))
    }

    /// Decodes an `EVENT_DISMISSED` payload if this event has that kind.
    #[inline]
    pub fn dismissed(&self) -> Option<DismissedEvent> {
        (self.kind == EVENT_DISMISSED).then(|| bytemuck::cast(self.payload))
    }
}

/// The payload of `EVENT_KEY_DOWN` and `EVENT_KEY_UP`.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct KeyEvent {
    /// The `key::*` place of the key.
    pub scancode    : u16,
    /// 1 for a key held long enough to repeat, 0 for the first press and for a release.
    pub repeat      : u8,
    /// Reserved alignment padding, always `0`.
    pub reserved0   : u8,
    /// The Unicode scalar of the key in the layout of the keyboard, `key::NAMED_BIT` with the `key::*` usage of a named key
    /// (Enter, Tab, Escape, Backspace, Delete, Space, the arrows, Home, End, Page Up, Page Down, F1 to F24), or 0.
    pub logical_key : u32,
    /// Reserved trailing payload words, always `0`.
    pub reserved    : [u32; 5],
}

/// The payload of `EVENT_TEXT_COMMITTED`, `text_len` bytes of UTF-8 at the guest address `text_offset` in the input region.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct TextCommittedEvent {
    /// Guest address of the committed UTF-8 bytes inside the input region.
    pub text_offset: u32,
    /// Byte length of the committed UTF-8 string at `text_offset`.
    pub text_len: u32,
    /// Reserved trailing payload words, always `0`.
    pub reserved: [u32; 5],
}

/// The payload of `EVENT_POINTER`. `x_subpx` and `y_subpx` are in sixteenths of a logical pixel of the View, at the point
/// where the pointer was locked under the capture. Under the capture `delta_x` and `delta_y` hold the motion in sixteenths
/// of a count of the mouse, with no DPI and no acceleration, and they are 0 outside it.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct PointerEvent {
    /// Pointer X coordinate in sixteenths of a View logical pixel (lock point under capture).
    pub x_subpx      : i32,
    /// Pointer Y coordinate in sixteenths of a View logical pixel (lock point under capture).
    pub y_subpx      : i32,
    /// Relative horizontal mouse motion in sixteenths of a count under capture (`0` outside capture).
    pub delta_x      : i32,
    /// Relative vertical mouse motion in sixteenths of a count under capture (`0` outside capture).
    pub delta_y      : i32,
    /// Stable identifier distinguishing simultaneous pointers or touch contacts.
    pub pointer_id   : u16,
    /// A `POINTER_KIND_*`.
    pub pointer_kind : u8,
    /// The `POINTER_BUTTON_*` bits held after this event.
    pub buttons      : u8,
    /// Normalized stylus or touch pressure (`0..=65535`).
    pub pressure     : u16,
    /// Stylus X tilt angle in degrees (`-90..=90`, `0` when unavailable).
    pub tilt_x       : i8,
    /// Stylus Y tilt angle in degrees (`-90..=90`, `0` when unavailable).
    pub tilt_y       : i8,
    /// A `POINTER_ACTION_*`.
    pub action       : u8,
    /// The button of a press or a release, 1 to 5 for the bits of `POINTER_BUTTON_*` in order, 0 for a move.
    pub button       : u8,
    /// Reserved alignment padding, always `0`.
    pub reserved0    : u16,
}

/// The payload of `EVENT_WHEEL`, in sixteenths of the `WHEEL_UNIT_*` of `unit`. A positive `dy_subpx` scrolls down toward the end
/// of a page and a positive `dx_subpx` scrolls right. It arrives under the capture, and outside it over an element with no
/// scroll container around it that overflows on the axis of the larger part of the wheel and no focused text area that
/// scrolls on that axis, once 150 ms passed since a scroll container or that text area last took the wheel. Outside the
/// capture a wheel of no length never arrives. A wheel the user turns with Shift arrives as it was turned, with `key::MOD_SHIFT`.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct WheelEvent {
    /// Horizontal scroll delta in sixteenths of `unit` (positive scrolls right).
    pub dx_subpx  : i32,
    /// Vertical scroll delta in sixteenths of `unit` (positive scrolls down).
    pub dy_subpx  : i32,
    /// Scroll unit discriminant (`WHEEL_UNIT_PIXEL`, `WHEEL_UNIT_LINE`, or `WHEEL_UNIT_PAGE`).
    pub unit      : u8,
    /// Reserved alignment padding, always `0`.
    pub reserved0 : [u8; 3],
    /// Reserved trailing payload words, always `0`.
    pub reserved  : [u32; 4],
}

/// The payload of `EVENT_ENVIRONMENT`, with the BCP 47 locale of the user at the guest address `locale_offset` in the
/// input region.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct EnvironmentEvent {
    /// Guest address of the UTF-8 BCP 47 locale tag in the input region (`0` if empty).
    pub locale_offset      : u32,
    /// Byte length of the BCP 47 locale tag at `locale_offset`.
    pub locale_len         : u32,
    /// The minutes the local time is ahead of UTC.
    pub utc_offset_minutes : i16,
    /// The `ENV_*` bits.
    pub env_flags          : u16,
    /// The `ABI_VERSION` of the Host.
    pub host_abi_version   : u16,
    /// Reserved alignment padding, always `0`.
    pub reserved0          : u16,
    /// Reserved trailing payload words, always `0`.
    pub reserved           : [u32; 3],
}

/// Payload of `EVENT_DISMISSED`, carrying the dismissed top layer's `u64` id split across two `u32` halves.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct DismissedEvent {
    /// Low 32 bits of the dismissed top layer `u64` id.
    pub id_low: u32,
    /// High 32 bits of the dismissed top layer `u64` id.
    pub id_high: u32,
    /// Reserved trailing payload words, always `0`.
    pub reserved: [u32; 5],
}

impl DismissedEvent {
    /// Returns the dismissed top layer's full `u64` id.
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id_low as u64 | (self.id_high as u64) << 32
    }
}

/// Flat 64-byte UI node emitted by `.nak` guests into the Ephemeral Frame Arena from `FRAME_ELEMENTS_OFFSET`, after the
/// `FrameContext`.
///
/// Its lengths are logical pixels, which the Host converts at `FrameContext::scale_permille` and caps at 65,535 device
/// pixels, 52,428 logical pixels at 125 %. A width, a height, a border or a shadow that is not 0 stays at least 1 device
/// pixel.
///
/// A C or Zig SDK writes an element as three copies of 28, 28 and 8 bytes, with the pointer of each copy passed
/// through an empty `asm` that takes and returns it in one register. Clang and Zig at `-O3` on `riscv32` then store
/// 16 words with no `memset` or `memcpy` call, where a plain `*slot = element` calls `memset`.
// @PERF `align(8)` keeps every target at the 8-byte alignment of the `u64` id, and Pass 0 loads each element once into the
// registers of the CPU and stores it from there into a snapshot whose elements each start a cache line. Split into Hot
// (`0..40B`, Passes 0..3), Cold (`40..56B`, Pass 4) and the extension (`56..64B`, Pass 0, the sizing and placing of
// Passes 1 to 3, the paints of Pass 4 and the focus walk).
// @INVARIANT For every element at index `i > 0`, `parent_idx < i` (topological DAG order).
// The root element (`i == 0`) uses `parent_idx == u32::MAX`.
#[rustfmt::skip]
#[repr(C, align(8))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct UiElement {
    /// Element identity for hit-testing, focus, scroll state, and watches (`0` anonymous, `DISABLED_ID` disabled).
    pub id            : u64,
    /// Index of the parent `UiElement` (`< self_idx`), or `0xFFFF_FFFF` on the root element `0`.
    pub parent_idx    : u32,
    /// Packed container mode, alignments, placement, scroll, watch, leaf kind, and layout bit flags.
    pub layout_flags  : u32,
    /// Guest address of UTF-8 text, `LEAF_TEXT_INPUT` header+buffer, or `LEAF_PIXELS` image bytes (`0` when empty).
    pub text_offset   : u32,
    /// Byte length of text or image payload, or buffer capacity in bytes for `LEAF_TEXT_INPUT`.
    pub text_len      : u32,
    /// Explicit width in logical pixels (or permille with `LAYOUT_WIDTH_PERMILLE`), `0` for auto sizing.
    pub width         : u16,
    /// Explicit height in logical pixels (or permille with `LAYOUT_HEIGHT_PERMILLE`), `0` for auto sizing.
    pub height        : u16,
    /// `[top, right, bottom, left]` in LTR (block start, inline end, block end, inline start).
    pub padding       : [u16; 4],
    /// Packed font pixel size in bits `0..10` (`0` uses `DEFAULT_FONT_PX`) and `FONT_*` style bits in `10..16`.
    pub font_size     : u16,
    /// Spacing in logical pixels between consecutive flow children (and default line gap for wrapping containers).
    pub gap           : u16,
    /// Straight-alpha `0xRRGGBBAA` background color (or drop shadow color on `PRIM_KIND_SHADOW`).
    pub bg_color      : u32,
    /// Straight-alpha `0xRRGGBBAA` inner border color.
    pub border_color  : u32,
    /// Straight-alpha `0xRRGGBBAA` text and icon tint color.
    pub text_color    : u32,
    /// Uniform corner radius in logical pixels.
    pub corner_radius : u16,
    /// Uniform inner border thickness in logical pixels.
    pub border_width  : u8,
    /// Drop shadow blur radius in logical pixels (`0` disables the shadow).
    pub shadow_blur   : u8,
    /// 0 names no ext record, and `1..=MAX_EXT_WORDS` names the record that starts at word `ext_idx - 1` of the ext table.
    pub ext_idx       : u32,
    /// Semantic accessibility role (`ROLE_NONE..=MAX_ROLE`).
    pub role          : u8,
    /// The `DIR_*` direction in bits 0 and 1 and the heading level from `HEADING_LEVEL_SHIFT`.
    pub dir_and_level : u8,
    /// Packed accessibility state bitmask (`A11Y_*`, restricted to `A11Y_KNOWN_BITS`).
    pub a11y_flags    : u16,
}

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
}

const fn align_up(x: u32, alignment: u32) -> u32 {
    (x + (alignment - 1)) & !(alignment - 1)
}

const fn is_page_multiple_in(size: u32, min: u32, max: u32) -> bool {
    size >= min && size <= max && size.is_multiple_of(OS_PAGE_SIZE)
}

/// The character that starts at `bytes[at]` and its length in bytes, in text that is already valid UTF-8.
const fn decode_valid_char(bytes: &[u8], at: usize) -> (char, usize) {
    let lead = bytes[at] as u32;
    let (len, mut code) = match lead {
        0x00..0x80 => (1, lead),
        0x80..0xE0 => (2, lead & 0x1F),
        0xE0..0xF0 => (3, lead & 0x0F),
        _ => (4, lead & 0x07),
    };
    let mut i = 1;
    while i < len {
        code = (code << 6) | (bytes[at + i] as u32 & 0x3F);
        i += 1;
    }
    match char::from_u32(code) {
        Some(ch) => (ch, len),
        None => (char::REPLACEMENT_CHARACTER, len),
    }
}

const fn write_padded_metadata(field: &mut [u8], text: &str) {
    if validate_metadata_str(text.as_bytes(), field.len()).is_err() {
        panic!(
            "metadata title or description must be non-empty UTF-8 within its byte limit and contain no control, BiDi, separator, or private-use characters"
        );
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < field.len() {
        field[i] = if i < bytes.len() { bytes[i] } else { 0 };
        i += 1;
    }
}

// Unified Compile-Time ABI, Alignment & Cache-Line Contract Verification.
const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    // 1. NakHeader is 160 bytes at the 4-byte alignment of its `u32` fields, with `pubkey` at 64 and `signature` at 96.
    assert!(size_of::<NakHeader>() == 160);
    assert!(align_of::<NakHeader>() == 4);
    assert!(offset_of!(NakHeader, magic) == 0);
    assert!(offset_of!(NakHeader, abi_version) == 4);
    assert!(offset_of!(NakHeader, flags) == 6);
    assert!(offset_of!(NakHeader, permissions) == 8);
    assert!(offset_of!(NakHeader, app_version) == 12);
    assert!(offset_of!(NakHeader, app_id) == 16);
    assert!(offset_of!(NakHeader, entry_offset) == 32);
    assert!(offset_of!(NakHeader, code_size) == 36);
    assert!(offset_of!(NakHeader, rodata_size) == 40);
    assert!(offset_of!(NakHeader, data_size) == 44);
    assert!(offset_of!(NakHeader, bss_size) == 48);
    assert!(offset_of!(NakHeader, stack_size) == 52);
    assert!(offset_of!(NakHeader, frame_arena_size) == 56);
    assert!(offset_of!(NakHeader, heap_size) == 60);
    assert!(offset_of!(NakHeader, pubkey) == CPU_CACHE_LINE_SIZE);
    assert!(offset_of!(NakHeader, signature) == SIGNED_HEADER_SIZE);

    // 2. NakManifestSection is the 676 byte ELF metadata section that nak-pack reads unaligned
    assert!(size_of::<NakManifestSection>() == 676);
    assert!(align_of::<NakManifestSection>() == 4);
    assert!(offset_of!(NakManifestSection, app_id) == 0);
    assert!(offset_of!(NakManifestSection, app_version) == 16);
    assert!(offset_of!(NakManifestSection, permissions) == 20);
    assert!(offset_of!(NakManifestSection, stack_size) == 24);
    assert!(offset_of!(NakManifestSection, frame_arena_size) == 28);
    assert!(offset_of!(NakManifestSection, heap_size) == 32);
    assert!(offset_of!(NakManifestSection, title) == 36);
    assert!(offset_of!(NakManifestSection, description) == 164);
    assert!(SIGNED_PREFIX_SIZE == 135);

    // 3. FrameContext is four L1 cache lines at frame_arena_offset (passed in a0), input in lines 0, 1 and 3 and output
    // in line 2, every offset inside the 12-bit lw immediate
    assert!(size_of::<FrameContext>() == 4 * CPU_CACHE_LINE_SIZE);
    assert!(align_of::<FrameContext>() == CPU_CACHE_LINE_SIZE);
    assert!(FRAME_CONTEXT_SIZE as usize == size_of::<FrameContext>());
    assert!(FRAME_ELEMENTS_OFFSET == FRAME_CONTEXT_SIZE);
    assert!(offset_of!(FrameContext, viewport_w) == 0);
    assert!(offset_of!(FrameContext, viewport_h) == 2);
    assert!(offset_of!(FrameContext, scale_permille) == 4);
    assert!(offset_of!(FrameContext, modifiers) == 6);
    assert!(offset_of!(FrameContext, mouse_x) == 8);
    assert!(offset_of!(FrameContext, mouse_y) == 10);
    assert!(offset_of!(FrameContext, input_flags) == 12);
    assert!(offset_of!(FrameContext, pressed_id) == 16);
    assert!(offset_of!(FrameContext, clicked_id) == 24);
    assert!(offset_of!(FrameContext, focused_id) == 32);
    assert!(offset_of!(FrameContext, timestamp_us) == 40);
    assert!(offset_of!(FrameContext, frame_arena_offset) == 48);
    assert!(offset_of!(FrameContext, frame_arena_size) == 52);
    assert!(offset_of!(FrameContext, heap_offset) == 56);
    assert!(offset_of!(FrameContext, heap_size) == 60);
    assert!(offset_of!(FrameContext, hover_ids) == 64);
    assert!(offset_of!(FrameContext, route_offset) == 112);
    assert!(offset_of!(FrameContext, route_len) == 116);
    assert!(offset_of!(FrameContext, events_offset) == 120);
    assert!(offset_of!(FrameContext, events_count) == 124);
    assert!(offset_of!(FrameContext, output_flags) == 128);
    assert!(offset_of!(FrameContext, element_count) == 132);
    assert!(offset_of!(FrameContext, frame_bytes_used) == 136);
    assert!(offset_of!(FrameContext, ext_offset) == 140);
    assert!(offset_of!(FrameContext, ext_count) == 144);
    assert!(offset_of!(FrameContext, sqe_offset) == 148);
    assert!(offset_of!(FrameContext, valid_w_min) == 152);
    assert!(offset_of!(FrameContext, valid_w_end) == 154);
    assert!(offset_of!(FrameContext, valid_h_min) == 156);
    assert!(offset_of!(FrameContext, valid_h_end) == 158);
    assert!(offset_of!(FrameContext, redraw_at_us) == 160);
    assert!(offset_of!(FrameContext, wake_at_us) == 168);
    assert!(offset_of!(FrameContext, requested_focus_id) == 176);
    assert!(offset_of!(FrameContext, title_offset) == 184);
    assert!(offset_of!(FrameContext, title_len) == 188);
    assert!(offset_of!(FrameContext, sqe_count) == 190);
    assert!(offset_of!(FrameContext, scancodes_down) == 192);
    assert!(offset_of!(FrameContext, cqe_offset) == 224);
    assert!(offset_of!(FrameContext, cqe_count) == 228);
    assert!(offset_of!(FrameContext, watch_offset) == 232);
    assert!(offset_of!(FrameContext, watch_count) == 236);
    assert!(offset_of!(FrameContext, wall_clock_ms) == 240);
    assert!(offset_of!(FrameContext, host_input_bytes) == 248);
    assert!(offset_of!(FrameContext, reserved_in) == 252);
    assert!(size_of::<TextSplice>() == 24 && align_of::<TextSplice>() == 8);
    assert!(offset_of!(TextSplice, field_id) == 0);
    assert!(offset_of!(TextSplice, base_len) == 8);
    assert!(offset_of!(TextSplice, start) == 12);
    assert!(offset_of!(TextSplice, removed) == 16);
    assert!(offset_of!(TextSplice, inserted_len) == 20);
    assert!(size_of::<WatchEntry>() == 64 && align_of::<WatchEntry>() == 8);
    assert!(offset_of!(WatchEntry, id) == 0);
    assert!(offset_of!(WatchEntry, anchor_id) == 8);
    assert!(offset_of!(WatchEntry, x) == 16 && offset_of!(WatchEntry, y) == 20);
    assert!(offset_of!(WatchEntry, w) == 24 && offset_of!(WatchEntry, h) == 28);
    assert!(offset_of!(WatchEntry, content_w) == 32 && offset_of!(WatchEntry, content_h) == 36);
    assert!(offset_of!(WatchEntry, scroll_x) == 40 && offset_of!(WatchEntry, scroll_y) == 44);
    assert!(offset_of!(WatchEntry, anchor_offset) == 48);
    assert!(offset_of!(WatchEntry, rendered_h) == 52);
    assert!(offset_of!(WatchEntry, dev_inner_w) == 56 && offset_of!(WatchEntry, dev_inner_h) == 58);
    assert!(offset_of!(WatchEntry, flags) == 60);
    assert!(max_watch_entries(OS_PAGE_SIZE) == 32);
    assert!(size_of::<InputEvent>() == 32 && align_of::<InputEvent>() == 4);
    assert!(size_of::<KeyEvent>() == 28 && size_of::<TextCommittedEvent>() == 28);
    assert!(size_of::<PointerEvent>() == 28 && size_of::<WheelEvent>() == 28);
    assert!(size_of::<EnvironmentEvent>() == 28 && size_of::<DismissedEvent>() == 28);
    assert!(
        offset_of!(PointerEvent, pointer_id) + 4 == 20
            && offset_of!(PointerEvent, action) + 4 == 28
    );
    assert!(offset_of!(EnvironmentEvent, host_abi_version) + 4 == 16);
    assert!(offset_of!(InputEvent, kind) == 0);
    assert!(offset_of!(InputEvent, modifiers) == 2);
    assert!(offset_of!(InputEvent, payload) == 4);
    assert!(offset_of!(KeyEvent, scancode) == 0);
    assert!(offset_of!(KeyEvent, repeat) == 2);
    assert!(offset_of!(KeyEvent, reserved0) == 3);
    assert!(offset_of!(KeyEvent, logical_key) == 4);
    assert!(offset_of!(KeyEvent, reserved) == 8);
    assert!(offset_of!(TextCommittedEvent, text_offset) == 0);
    assert!(offset_of!(TextCommittedEvent, text_len) == 4);
    assert!(offset_of!(TextCommittedEvent, reserved) == 8);
    assert!(offset_of!(PointerEvent, x_subpx) == 0);
    assert!(offset_of!(PointerEvent, y_subpx) == 4);
    assert!(offset_of!(PointerEvent, delta_x) == 8);
    assert!(offset_of!(PointerEvent, delta_y) == 12);
    assert!(offset_of!(PointerEvent, pointer_kind) == 18);
    assert!(offset_of!(PointerEvent, buttons) == 19);
    assert!(offset_of!(PointerEvent, pressure) == 20);
    assert!(offset_of!(PointerEvent, tilt_x) == 22);
    assert!(offset_of!(PointerEvent, tilt_y) == 23);
    assert!(offset_of!(PointerEvent, button) == 25);
    assert!(offset_of!(PointerEvent, reserved0) == 26);
    assert!(offset_of!(WheelEvent, dx_subpx) == 0);
    assert!(offset_of!(WheelEvent, dy_subpx) == 4);
    assert!(offset_of!(WheelEvent, unit) == 8);
    assert!(offset_of!(WheelEvent, reserved0) == 9);
    assert!(offset_of!(WheelEvent, reserved) == 12);
    assert!(offset_of!(EnvironmentEvent, locale_offset) == 0);
    assert!(offset_of!(EnvironmentEvent, locale_len) == 4);
    assert!(offset_of!(EnvironmentEvent, utc_offset_minutes) == 8);
    assert!(offset_of!(EnvironmentEvent, env_flags) == 10);
    assert!(offset_of!(EnvironmentEvent, reserved0) == 14);
    assert!(offset_of!(EnvironmentEvent, reserved) == 16);
    assert!(offset_of!(DismissedEvent, id_low) == 0);
    assert!(offset_of!(DismissedEvent, id_high) == 4);
    assert!(offset_of!(DismissedEvent, reserved) == 8);
    assert!(
        (size_of::<TextSplice>() as u32).is_multiple_of(HOST_INPUT_ALIGN)
            && (size_of::<InputEvent>() as u32).is_multiple_of(HOST_INPUT_ALIGN)
    );
    assert!(ARENA_CODE_OFFSET == SHARED_SECTION_ALIGN);
    assert!(SHARED_SECTION_ALIGN.is_multiple_of(OS_PAGE_SIZE));
    assert!(STACK_TOP.is_multiple_of(SHARED_SECTION_ALIGN));
    assert!(STACK_REGION_OFFSET & 0xFFF == 0);
    assert!((u32::MAX - STACK_TOP) as usize + 1 == 128 * 1024);

    // 4. UiElement is one cache line, 8B-aligned, with the Hot and Cold split at 40B and the extension at 56B. The named
    // fields of layout_flags cover every bit apart from the reserved ones, and no two of them share a bit
    assert!(size_of::<UiElement>() == CPU_CACHE_LINE_SIZE);
    assert!(align_of::<UiElement>() == 8);
    assert!(offset_of!(UiElement, id) == 0);
    assert!(offset_of!(UiElement, parent_idx) == 8);
    assert!(offset_of!(UiElement, layout_flags) == 12);
    assert!(offset_of!(UiElement, text_offset) == 16);
    assert!(offset_of!(UiElement, text_len) == 20);
    assert!(offset_of!(UiElement, width) == 24);
    assert!(offset_of!(UiElement, height) == 26);
    assert!(offset_of!(UiElement, padding) == 28);
    assert!(offset_of!(UiElement, font_size) == 36);
    assert!(offset_of!(UiElement, gap) == 38);
    assert!(offset_of!(UiElement, bg_color) == UI_ELEMENT_HOT_SIZE);
    assert!(offset_of!(UiElement, border_color) == 44);
    assert!(offset_of!(UiElement, text_color) == 48);
    assert!(offset_of!(UiElement, corner_radius) == 52);
    assert!(offset_of!(UiElement, border_width) == 54);
    assert!(offset_of!(UiElement, shadow_blur) == 55);
    assert!(offset_of!(UiElement, ext_idx) == 56);
    assert!(offset_of!(UiElement, role) == 60);
    assert!(offset_of!(UiElement, dir_and_level) == 61);
    assert!(offset_of!(UiElement, a11y_flags) == 62);
    let layout_fields = [
        CONTAINER_MODE_MASK,
        MAIN_ALIGN_MASK,
        LAYOUT_SCROLL_Y | LAYOUT_SCROLL_X,
        CROSS_ALIGN_MASK,
        PLACEMENT_MASK,
        LAYOUT_STICK_TO_BOTTOM,
        LAYOUT_EXPAND_W | LAYOUT_EXPAND_H | LAYOUT_WIDTH_PERMILLE | LAYOUT_HEIGHT_PERMILLE,
        ANCHOR_INLINE_END | ANCHOR_BLOCK_END | ANCHOR_CENTER_INLINE | ANCHOR_CENTER_BLOCK,
        WATCH_MASK,
        LEAF_KIND_MASK,
        LAYOUT_TEXT_WRAP | LAYOUT_NO_SELECT | LAYOUT_OPTIONAL,
        LAYOUT_HIDE_SCROLLBAR,
        LAYOUT_HOST_VIRTUAL,
        LAYOUT_HOST_SIZED,
    ];
    let mut covered = 0u32;
    let mut i = 0;
    while i < layout_fields.len() {
        assert!(covered & layout_fields[i] == 0);
        covered |= layout_fields[i];
        i += 1;
    }
    assert!(covered == u32::MAX);
    let font_fields = [
        FONT_PX_MASK,
        FONT_BOLD,
        FONT_ITALIC,
        FONT_MONO,
        FONT_UNDERLINE,
        FONT_STRIKETHROUGH,
        FONT_ELLIPSIS,
    ];
    let mut covered = 0u16;
    let mut i = 0;
    while i < font_fields.len() {
        assert!(covered & font_fields[i] == 0);
        covered |= font_fields[i];
        i += 1;
    }
    assert!(covered == u16::MAX);
    assert!(
        DIR_MASK & HEADING_LEVEL_MASK == 0
            && (DIR_MASK | HEADING_LEVEL_MASK) & DIR_AND_LEVEL_RESERVED_BITS == 0
    );
    assert!(DIR_MASK | HEADING_LEVEL_MASK | DIR_AND_LEVEL_RESERVED_BITS == u8::MAX);

    // 5. GpuPrimitive: 48B (3 x 16B SIMD registers), 16B-aligned; matches uber_ui.slang.
    assert!(size_of::<GpuPrimitive>() == 48);
    assert!(size_of::<GpuPrimitive>() <= CPU_CACHE_LINE_SIZE);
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

    // 6. SectionLayout. The worst-case header (every cap maxed, worst 16 KB rounding of code and rodata) evaluates
    // without `u32` overflow, keeps the sections below the stack under `2^27` and clear of the stack region, and
    // three edge headers keep an unmapped page between .rodata and .data and 64 KB in front of the Frame Arena and heap.
    const fn has_unmapped_gaps(l: &SectionLayout) -> bool {
        let rodata_end = l.rodata_offset + align_up(l.rodata_size, OS_PAGE_SIZE);
        let data_bss_end = l.data_offset + align_up(l.data_bss_size, OS_PAGE_SIZE);
        let frame_arena_end = l.frame_arena_offset + l.frame_arena_size;
        l.data_offset >= rodata_end + OS_PAGE_SIZE
            && l.frame_arena_offset >= data_bss_end + SHARED_SECTION_ALIGN
            && l.heap_offset >= frame_arena_end + SHARED_SECTION_ALIGN
            && l.stack_offset >= l.heap_offset + l.heap_size + SHARED_SECTION_ALIGN
    }
    let base = NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        flags: 0,
        permissions: 0,
        app_version: 0,
        app_id: [0; 16],
        entry_offset: 0,
        code_size: 4,
        rodata_size: 0,
        data_size: 0,
        bss_size: 0,
        stack_size: OS_PAGE_SIZE,
        frame_arena_size: OS_PAGE_SIZE,
        heap_size: OS_PAGE_SIZE,
        pubkey: [0; 32],
        signature: [0; 64],
    };
    let max_header = NakHeader {
        rodata_size: MAX_CODE_RODATA_SIZE - 4,
        data_size: MAX_DATA_BSS_SIZE,
        stack_size: MAX_STACK_SIZE,
        frame_arena_size: MAX_FRAME_ARENA_SIZE,
        heap_size: MAX_HEAP_SIZE,
        ..base
    };
    match SectionLayout::from_header(&max_header) {
        Ok(l) => {
            assert!((l.heap_offset as u64) + (l.heap_size as u64) < (1 << 27));
            assert!(l.heap_offset + MAX_HEAP_SIZE + SHARED_SECTION_ALIGN <= STACK_REGION_OFFSET);
            assert!(l.stack_offset == STACK_REGION_OFFSET);
            assert!(has_unmapped_gaps(&l));
        }
        Err(_) => panic!("worst-case header must pass validation"),
    }
    let no_rodata = NakHeader {
        data_size: 4,
        ..base
    };
    let rodata_to_64k = NakHeader {
        rodata_size: 0xC000,
        data_size: 4,
        ..base
    };
    let no_data_bss = NakHeader {
        rodata_size: 4,
        ..base
    };
    let edges = [no_rodata, rodata_to_64k, no_data_bss];
    let mut i = 0;
    while i < edges.len() {
        match SectionLayout::from_header(&edges[i]) {
            Ok(l) => assert!(has_unmapped_gaps(&l)),
            Err(_) => panic!("every edge header must pass validation"),
        }
        i += 1;
    }
    match SectionLayout::from_header(&rodata_to_64k) {
        Ok(l) => assert!((l.rodata_offset + l.rodata_size).is_multiple_of(SHARED_SECTION_ALIGN)),
        Err(_) => panic!("the edge header must pass validation"),
    }

    assert!(MAX_IMAGE_SIZE <= u32::MAX as u64);
    assert!(MAX_SYM_SIZE <= u32::MAX as u64);

    // 7. Verify wire sizes, field offsets, zero padding, and cap bounds for nak/1 and TCP mux headers (little endian)
    assert!(size_of::<wire::RequestHeader>() == 16 && align_of::<wire::RequestHeader>() == 4);
    assert!(offset_of!(wire::RequestHeader, wire_version) == 0);
    assert!(offset_of!(wire::RequestHeader, wire_op) == 1);
    assert!(offset_of!(wire::RequestHeader, flags) == 2);
    assert!(offset_of!(wire::RequestHeader, content_type) == 4);
    assert!(offset_of!(wire::RequestHeader, slug_len) == 6);
    assert!(offset_of!(wire::RequestHeader, path_len) == 8);
    assert!(offset_of!(wire::RequestHeader, meta_len) == 10);
    assert!(offset_of!(wire::RequestHeader, body_len) == 12);
    assert!(size_of::<wire::ResponseHeader>() == 12 && align_of::<wire::ResponseHeader>() == 4);
    assert!(offset_of!(wire::ResponseHeader, outcome) == 0);
    assert!(offset_of!(wire::ResponseHeader, reserved) == 1);
    assert!(offset_of!(wire::ResponseHeader, content_type) == 2);
    assert!(offset_of!(wire::ResponseHeader, code) == 4);
    assert!(offset_of!(wire::ResponseHeader, body_len_hint) == 8);
    assert!(
        size_of::<wire::Flight1RequestHeader>() == 40
            && align_of::<wire::Flight1RequestHeader>() == 2
    );
    assert!(offset_of!(wire::Flight1RequestHeader, wire_version) == 0);
    assert!(offset_of!(wire::Flight1RequestHeader, wire_op) == 1);
    assert!(offset_of!(wire::Flight1RequestHeader, flags) == 2);
    assert!(offset_of!(wire::Flight1RequestHeader, path_len) == 4);
    assert!(offset_of!(wire::Flight1RequestHeader, reserved) == 6);
    assert!(offset_of!(wire::Flight1RequestHeader, cached_nak_sha256) == 8);
    assert!(
        size_of::<wire::Flight1ResponseHeader>() == 8
            && align_of::<wire::Flight1ResponseHeader>() == 4
    );
    assert!(offset_of!(wire::Flight1ResponseHeader, status) == 0);
    assert!(offset_of!(wire::Flight1ResponseHeader, flags) == 1);
    assert!(offset_of!(wire::Flight1ResponseHeader, slug_len) == 2);
    assert!(offset_of!(wire::Flight1ResponseHeader, nak_len) == 4);
    assert!(size_of::<wire::MuxFrameHeader>() == 8 && align_of::<wire::MuxFrameHeader>() == 4);
    assert!(offset_of!(wire::MuxFrameHeader, stream_id) == 0);
    assert!(offset_of!(wire::MuxFrameHeader, kind_and_len) == 4);
    assert!(wire::MAX_REQUEST_HEADERS_BYTES == 8272 && wire::MAX_RESPONSE_HEADERS_BYTES == 72);
    assert!(wire::MAX_ROUTE_LEN <= u16::MAX as usize);
    assert!(wire::MAX_UPSTREAM_META_LEN <= u16::MAX as usize);
    assert!(wire::MUX_MAX_RESP_STREAM_CREDIT <= wire::MUX_MAX_FIELD);
    assert!(wire::MUX_MAX_DATA_PAYLOAD <= wire::MUX_MAX_FIELD);
    assert!(wire::MUX_INITIAL_REQ_STREAM_CREDIT >= wire::MAX_REQUEST_HEADERS_BYTES);
    assert!(wire::MAX_CATALOG_SIZE <= u32::MAX as usize);
    assert!(delegation::MAX_DELEGATION_CERT_LEN <= u16::MAX as usize);
    assert!(delegation::DELEGATION_ISSUER_CN.len() == 0x11);
    assert!(cfg!(target_endian = "little"));
};
