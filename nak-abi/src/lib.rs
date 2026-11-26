//! Shared binary contract for NAK guests, packager, daemon, and host.
//! Defines the signed `.nak` file header and parser, the sandbox memory layout, the integer
//! `FrameContext` and `UiElement` frame types, and the `GpuPrimitive` layout read by the shader.
#![no_std]

use core::hint::cold_path;
use core::ops::RangeInclusive;

use bytemuck::{Pod, Zeroable};

/// Magic bytes: 0x15 (ASCII 'NAK': Negative Acknowledge) followed by "NAK".
pub const NAK_MAGIC: [u8; 4] = [0x15, b'N', b'A', b'K'];

/// The oldest `NakHeader::abi_version` the `nak` client runs.
pub const MIN_ABI_VERSION: u16 = 2;
/// The newest `NakHeader::abi_version` the `nak` client runs, and the version `nak-pack` writes.
pub const ABI_VERSION: u16 = 2;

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

/// Default TCP port for `nak://` (`0x15` = 21 repeated: `2121`, or `9000` in dev).
pub const DEFAULT_PORT: u16 = 9000;
pub const NAK_FILE_SUFFIX: &str = ".nak";
/// Suffix of the symbol table beside an image, and of a wire request for the symbol table of the image named by the rest.
pub const SYM_FILE_SUFFIX: &str = ".sym";
/// First line of a symbol table, followed by the first `SYM_TAG_SIZE` of the image's `NakHeader::signature` in lowercase hex.
pub const SYM_TAG_PREFIX: &str = "sig ";
pub const SYM_TAG_SIZE: usize = 16;
pub const SYM_NAME_BYTE_RANGE: RangeInclusive<u8> = 0x21..=0x7E;

pub const WIRE_VERSION: u16 = 1;
pub const MAX_WIRE_NAME_SIZE: u16 = 255;
pub const WIRE_STATUS_OK: u16 = 0;
pub const WIRE_STATUS_NOT_FOUND: u16 = 1;
pub const WIRE_STATUS_UNSUPPORTED_VERSION: u16 = 2;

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
pub const MAX_IMAGE_SIZE: u64 = core::mem::size_of::<NakHeader>() as u64
    + MAX_CODE_RODATA_SIZE as u64
    + MAX_DATA_BSS_SIZE as u64
    + MAX_TRAILING_TLV_SIZE as u64;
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
/// Reserved for a dismissed top layer.
pub const FRAME_INPUT_DISMISSED: u32 = 1 << 6;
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

/// The `MOD_*` bits of `FrameContext::modifiers` and `InputEvent::modifiers`.
pub const MOD_SHIFT: u16 = 1 << 0;
pub const MOD_CTRL: u16 = 1 << 1;
pub const MOD_ALT: u16 = 1 << 2;
pub const MOD_SUPER: u16 = 1 << 3;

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

/// Set in `KeyEvent::logical_key` for a named key, with the `HID_KEY_*` usage of that key in the low bits. Without it the
/// value is the Unicode scalar of the key in the layout of the keyboard, or 0.
pub const KEY_NAMED_BIT: u32 = 0x8000_0000;

/// The `PointerEvent::pointer_kind` values.
pub const POINTER_KIND_MOUSE: u8 = 0;
pub const POINTER_KIND_TOUCH: u8 = 1;
pub const POINTER_KIND_PEN: u8 = 2;
/// The bits of `PointerEvent::buttons`, and `PointerEvent::button` is the bit index plus 1.
pub const POINTER_BUTTON_PRIMARY: u8 = 1 << 0;
pub const POINTER_BUTTON_SECONDARY: u8 = 1 << 1;
pub const POINTER_BUTTON_MIDDLE: u8 = 1 << 2;
pub const POINTER_BUTTON_BACK: u8 = 1 << 3;
pub const POINTER_BUTTON_FORWARD: u8 = 1 << 4;
/// The `PointerEvent::action` values.
pub const POINTER_ACTION_MOVE: u8 = 0;
pub const POINTER_ACTION_DOWN: u8 = 1;
pub const POINTER_ACTION_UP: u8 = 2;
pub const POINTER_ACTION_ENTER: u8 = 3;
pub const POINTER_ACTION_LEAVE: u8 = 4;
pub const POINTER_ACTION_CANCEL: u8 = 5;
/// The sixteenths of a logical pixel, of a count of the mouse and of a `WHEEL_UNIT_*` that `PointerEvent` and `WheelEvent`
/// carry their positions, motion and scrolls in.
pub const SUBPX_PER_UNIT: i32 = 16;
/// The `WheelEvent::unit` values.
pub const WHEEL_UNIT_PIXEL: u8 = 0;
pub const WHEEL_UNIT_LINE: u8 = 1;
pub const WHEEL_UNIT_PAGE: u8 = 2;
/// The bits of `EnvironmentEvent::env_flags`.
pub const ENV_DARK: u16 = 1 << 0;
pub const ENV_REDUCED_MOTION: u16 = 1 << 1;
pub const ENV_HIGH_CONTRAST: u16 = 1 << 2;

/// The USB HID usages of page `0x07` that `KeyEvent::scancode` and `FrameContext::scancodes_down` name. A scancode names the
/// place of the key, so W A S D stay on the same keys under a Greek or an AZERTY layout.
pub const HID_KEY_A: u8 = 0x04;
pub const HID_KEY_B: u8 = 0x05;
pub const HID_KEY_C: u8 = 0x06;
pub const HID_KEY_D: u8 = 0x07;
pub const HID_KEY_E: u8 = 0x08;
pub const HID_KEY_F: u8 = 0x09;
pub const HID_KEY_G: u8 = 0x0A;
pub const HID_KEY_H: u8 = 0x0B;
pub const HID_KEY_I: u8 = 0x0C;
pub const HID_KEY_J: u8 = 0x0D;
pub const HID_KEY_K: u8 = 0x0E;
pub const HID_KEY_L: u8 = 0x0F;
pub const HID_KEY_M: u8 = 0x10;
pub const HID_KEY_N: u8 = 0x11;
pub const HID_KEY_O: u8 = 0x12;
pub const HID_KEY_P: u8 = 0x13;
pub const HID_KEY_Q: u8 = 0x14;
pub const HID_KEY_R: u8 = 0x15;
pub const HID_KEY_S: u8 = 0x16;
pub const HID_KEY_T: u8 = 0x17;
pub const HID_KEY_U: u8 = 0x18;
pub const HID_KEY_V: u8 = 0x19;
pub const HID_KEY_W: u8 = 0x1A;
pub const HID_KEY_X: u8 = 0x1B;
pub const HID_KEY_Y: u8 = 0x1C;
pub const HID_KEY_Z: u8 = 0x1D;
pub const HID_KEY_1: u8 = 0x1E;
pub const HID_KEY_2: u8 = 0x1F;
pub const HID_KEY_3: u8 = 0x20;
pub const HID_KEY_4: u8 = 0x21;
pub const HID_KEY_5: u8 = 0x22;
pub const HID_KEY_6: u8 = 0x23;
pub const HID_KEY_7: u8 = 0x24;
pub const HID_KEY_8: u8 = 0x25;
pub const HID_KEY_9: u8 = 0x26;
pub const HID_KEY_0: u8 = 0x27;
pub const HID_KEY_ENTER: u8 = 0x28;
pub const HID_KEY_ESCAPE: u8 = 0x29;
pub const HID_KEY_BACKSPACE: u8 = 0x2A;
pub const HID_KEY_TAB: u8 = 0x2B;
pub const HID_KEY_SPACE: u8 = 0x2C;
pub const HID_KEY_MINUS: u8 = 0x2D;
pub const HID_KEY_EQUAL: u8 = 0x2E;
pub const HID_KEY_BRACKET_LEFT: u8 = 0x2F;
pub const HID_KEY_BRACKET_RIGHT: u8 = 0x30;
pub const HID_KEY_BACKSLASH: u8 = 0x31;
pub const HID_KEY_SEMICOLON: u8 = 0x33;
pub const HID_KEY_QUOTE: u8 = 0x34;
pub const HID_KEY_BACKQUOTE: u8 = 0x35;
pub const HID_KEY_COMMA: u8 = 0x36;
pub const HID_KEY_PERIOD: u8 = 0x37;
pub const HID_KEY_SLASH: u8 = 0x38;
pub const HID_KEY_CAPS_LOCK: u8 = 0x39;
pub const HID_KEY_F1: u8 = 0x3A;
pub const HID_KEY_F2: u8 = 0x3B;
pub const HID_KEY_F3: u8 = 0x3C;
pub const HID_KEY_F4: u8 = 0x3D;
pub const HID_KEY_F5: u8 = 0x3E;
pub const HID_KEY_F6: u8 = 0x3F;
pub const HID_KEY_F7: u8 = 0x40;
pub const HID_KEY_F8: u8 = 0x41;
pub const HID_KEY_F9: u8 = 0x42;
pub const HID_KEY_F10: u8 = 0x43;
pub const HID_KEY_F11: u8 = 0x44;
pub const HID_KEY_F12: u8 = 0x45;
pub const HID_KEY_PRINT_SCREEN: u8 = 0x46;
pub const HID_KEY_SCROLL_LOCK: u8 = 0x47;
pub const HID_KEY_PAUSE: u8 = 0x48;
pub const HID_KEY_INSERT: u8 = 0x49;
pub const HID_KEY_HOME: u8 = 0x4A;
pub const HID_KEY_PAGE_UP: u8 = 0x4B;
pub const HID_KEY_DELETE: u8 = 0x4C;
pub const HID_KEY_END: u8 = 0x4D;
pub const HID_KEY_PAGE_DOWN: u8 = 0x4E;
pub const HID_KEY_ARROW_RIGHT: u8 = 0x4F;
pub const HID_KEY_ARROW_LEFT: u8 = 0x50;
pub const HID_KEY_ARROW_DOWN: u8 = 0x51;
pub const HID_KEY_ARROW_UP: u8 = 0x52;
pub const HID_KEY_NUM_LOCK: u8 = 0x53;
pub const HID_KEY_NUMPAD_DIVIDE: u8 = 0x54;
pub const HID_KEY_NUMPAD_MULTIPLY: u8 = 0x55;
pub const HID_KEY_NUMPAD_SUBTRACT: u8 = 0x56;
pub const HID_KEY_NUMPAD_ADD: u8 = 0x57;
pub const HID_KEY_NUMPAD_ENTER: u8 = 0x58;
pub const HID_KEY_NUMPAD_1: u8 = 0x59;
pub const HID_KEY_NUMPAD_2: u8 = 0x5A;
pub const HID_KEY_NUMPAD_3: u8 = 0x5B;
pub const HID_KEY_NUMPAD_4: u8 = 0x5C;
pub const HID_KEY_NUMPAD_5: u8 = 0x5D;
pub const HID_KEY_NUMPAD_6: u8 = 0x5E;
pub const HID_KEY_NUMPAD_7: u8 = 0x5F;
pub const HID_KEY_NUMPAD_8: u8 = 0x60;
pub const HID_KEY_NUMPAD_9: u8 = 0x61;
pub const HID_KEY_NUMPAD_0: u8 = 0x62;
pub const HID_KEY_NUMPAD_DECIMAL: u8 = 0x63;
pub const HID_KEY_INTL_BACKSLASH: u8 = 0x64;
pub const HID_KEY_CONTEXT_MENU: u8 = 0x65;
pub const HID_KEY_NUMPAD_EQUAL: u8 = 0x67;
pub const HID_KEY_F13: u8 = 0x68;
pub const HID_KEY_F14: u8 = 0x69;
pub const HID_KEY_F15: u8 = 0x6A;
pub const HID_KEY_F16: u8 = 0x6B;
pub const HID_KEY_F17: u8 = 0x6C;
pub const HID_KEY_F18: u8 = 0x6D;
pub const HID_KEY_F19: u8 = 0x6E;
pub const HID_KEY_F20: u8 = 0x6F;
pub const HID_KEY_F21: u8 = 0x70;
pub const HID_KEY_F22: u8 = 0x71;
pub const HID_KEY_F23: u8 = 0x72;
pub const HID_KEY_F24: u8 = 0x73;
pub const HID_KEY_NUMPAD_COMMA: u8 = 0x85;
pub const HID_KEY_INTL_RO: u8 = 0x87;
pub const HID_KEY_KANA_MODE: u8 = 0x88;
pub const HID_KEY_INTL_YEN: u8 = 0x89;
pub const HID_KEY_CONVERT: u8 = 0x8A;
pub const HID_KEY_NON_CONVERT: u8 = 0x8B;
pub const HID_KEY_LANG1: u8 = 0x90;
pub const HID_KEY_LANG2: u8 = 0x91;
pub const HID_KEY_CONTROL_LEFT: u8 = 0xE0;
pub const HID_KEY_SHIFT_LEFT: u8 = 0xE1;
pub const HID_KEY_ALT_LEFT: u8 = 0xE2;
pub const HID_KEY_SUPER_LEFT: u8 = 0xE3;
pub const HID_KEY_CONTROL_RIGHT: u8 = 0xE4;
pub const HID_KEY_SHIFT_RIGHT: u8 = 0xE5;
pub const HID_KEY_ALT_RIGHT: u8 = 0xE6;
pub const HID_KEY_SUPER_RIGHT: u8 = 0xE7;

/// The id of a disabled control or container. Passing `DISABLED_ID` to `button`, `icon_button`, `choice`, `toggle`,
/// `checkbox`, `radio`, `slider`, `disclosure` or `link` draws it disabled. The Host does not paint a hover or a press for
/// it, and does not hand it to a guest as `FrameContext::hover_id`, in `FrameContext::hover_ids` or as
/// `FrameContext::clicked_id`.
pub const DISABLED_ID: u64 = u64::MAX;

/// The `CONTAINER_*` values are numbered in the order Hosts implement them, so the modes one Host lays out run from 0 to
/// its highest.
pub const CONTAINER_MODE_MASK: u32 = 0xF;
pub const CONTAINER_COL: u32 = 0;
pub const CONTAINER_ROW: u32 = 1;
pub const CONTAINER_WRAP_GREEDY: u32 = 2;
pub const CONTAINER_WRAP_MASONRY: u32 = 3;
/// Lays all the children out on one line when they fit, and one child on each line when they do not.
pub const CONTAINER_WRAP_STACK: u32 = 4;
pub const CONTAINER_GRID: u32 = 5;
pub const CONTAINER_INLINE: u32 = 6;
pub const CONTAINER_WRAP_BALANCE: u32 = 7;
pub const CONTAINER_WRAP_JUSTIFY: u32 = 8;
pub const CONTAINER_WRAP_COLUMNS: u32 = 9;
pub const MAIN_ALIGN_SHIFT: u32 = 4;
pub const MAIN_ALIGN_MASK: u32 = 3 << MAIN_ALIGN_SHIFT;
/// Scrolls the children of the container vertically inside its box, the root included, with the wheel, the keys, the
/// overlay scrollbar and the focus. A container other than the root needs an `id` other than 0 and `DISABLED_ID` that no
/// other scroll container of the frame has, and a leaf with it fails Pass 0.
pub const LAYOUT_SCROLL_Y: u32 = 1 << 6;
/// Scrolls the children of the container horizontally inside its box, the root included, with the wheel, Shift with the
/// wheel, the arrow keys, the overlay scrollbar and the focus. A container other than the root needs an `id` other than 0
/// and `DISABLED_ID` that no other scroll container of the frame has, and a leaf with it fails Pass 0.
pub const LAYOUT_SCROLL_X: u32 = 1 << 7;
// @PERF The cross alignment shares its byte with the placement. Pass 0 checks one field with a highest value per byte
// with one `vpmaxub`, and a second one per byte made Pass 0 of the dashboard 6 % slower. The cross alignment is that
// field, and Pass 0 reads from its highest value whether a row of the frame aligns on the baseline. The placement is
// numbered by bits with no order between its values, so it needs no highest value. Bit 10 takes an element out of the
// flow and bits 11 and 12 are the sticky axes, and no sticky value sets bit 10, so the Host tells an overlay by one bit.
// `ALIGN_CENTER` and `PLACEMENT_OVERLAY` both sit below bit 11, so a guest sets them with one `ori`, and at bit 11 the
// dashboard ran one instruction more for each card
pub const CROSS_ALIGN_SHIFT: u32 = 8;
pub const CROSS_ALIGN_MASK: u32 = 3 << CROSS_ALIGN_SHIFT;
pub const ALIGN_START: u32 = 0;
pub const ALIGN_CENTER: u32 = 1;
pub const ALIGN_END: u32 = 2;
pub const ALIGN_SPACE_BETWEEN: u32 = 3;
/// The cross alignment that lines up the first baselines of the children of a row and of each line of a wrapping row
/// or a stack. A column keeps its children at the start.
pub const ALIGN_BASELINE: u32 = 3;
pub const PLACEMENT_SHIFT: u32 = 10;
/// The placement of an element. Its low bit takes the element out of the flow and its two high bits make it sticky on y
/// and on x. The values 3 and 7 have no meaning, and a guest frame with one of them, or with a sticky element that an
/// `ANCHOR_CENTER_*` centers, fails Pass 0. `PLACEMENT_TOP_LAYER` sets the sticky bit of x with the low bit, so a Host that
/// lays out the top layer tests a sticky bit together with the low bit.
pub const PLACEMENT_MASK: u32 = 7 << PLACEMENT_SHIFT;
pub const PLACEMENT_FLOW: u32 = 0;
pub const PLACEMENT_OVERLAY: u32 = 1;
/// Keeps the element in the flow and holds it against the top edge of the content box of the nearest ancestor that
/// scrolls on y, the root when none does, as sticky positioning does in CSS. It stays inside the content box of its
/// parent, which is the whole scrolled content when the parent is that ancestor. With `ANCHOR_BLOCK_END` it holds against
/// the bottom edge. The `y` of an `EXT_OFFSET` block sets its distance from that edge, in pixels or in thousandths of the
/// height of that content box. The element with its children draws after the flow siblings written before the next
/// overlay sibling, and after all of them when no overlay sibling follows it.
pub const PLACEMENT_STICKY_Y: u32 = 2;
/// Keeps the element in the flow and holds it against the left edge of the content box of the nearest ancestor that
/// scrolls on x, the root when none does, as sticky positioning does in CSS. It stays inside the content box of its
/// parent, which is the whole scrolled content when the parent is that ancestor. With `ANCHOR_INLINE_END` it holds against
/// the right edge. The `x` of an `EXT_OFFSET` block sets its distance from that edge, in pixels or in thousandths of the
/// width of that content box. The element with its children draws after the flow siblings written before the next
/// overlay sibling, and after all of them when no overlay sibling follows it.
pub const PLACEMENT_STICKY_X: u32 = 4;
/// Sticks on both axes, each to the nearest ancestor that scrolls on it, as `PLACEMENT_STICKY_Y` and `PLACEMENT_STICKY_X`
/// do.
pub const PLACEMENT_STICKY_XY: u32 = 6;
pub const PLACEMENT_TOP_LAYER: u32 = 5;
/// Keeps a container with `LAYOUT_SCROLL_Y` at the bottom of its content while the content grows, as a chat does. The
/// container opens at its bottom. A user scroll up lets it go, and a scroll back to the bottom, End or the thumb dragged to
/// the bottom keeps it there again. An element with it and no `LAYOUT_SCROLL_Y` fails Pass 0.
pub const LAYOUT_STICK_TO_BOTTOM: u32 = 1 << 13;
pub const LAYOUT_EXPAND_W: u32 = 1 << 14;
pub const LAYOUT_EXPAND_H: u32 = 1 << 15;
/// Reads `width` as thousandths (`0..=1000`) of the inner width of the parent, and a value above 1000 counts as 1000.
pub const LAYOUT_WIDTH_PERMILLE: u32 = 1 << 16;
pub const LAYOUT_HEIGHT_PERMILLE: u32 = 1 << 17;
/// Puts an overlay against the inline end of the inner box of its parent, its right edge in a text read left to right.
pub const ANCHOR_INLINE_END: u32 = 1 << 18;
/// Puts an overlay against the block end of the inner box of its parent, its bottom edge.
pub const ANCHOR_BLOCK_END: u32 = 1 << 19;
pub const ANCHOR_CENTER_INLINE: u32 = 1 << 20;
pub const ANCHOR_CENTER_BLOCK: u32 = 1 << 21;
pub const WATCH_SHIFT: u32 = 22;
pub const WATCH_MASK: u32 = 3 << WATCH_SHIFT;
pub const WATCH_NONE: u32 = 0;
/// Hands the guest the `WatchEntry` of the element in every frame, and runs `render()` when its `w`, `h`, `dev_inner_w`,
/// `dev_inner_h` or `WATCH_FLAG_VISIBLE` changes or the element first gets one. The id of the element is unique in the
/// frame and neither 0 nor `DISABLED_ID`.
pub const WATCH_SIZE_AND_VISIBILITY: u32 = 1;
/// Like `WATCH_SIZE_AND_VISIBILITY`, and also runs `render()` when the scroll, the content size, the anchor or `rendered_h`
/// changes.
pub const WATCH_SCROLL: u32 = 2;
pub const LEAF_KIND_SHIFT: u32 = 24;
pub const LEAF_KIND_MASK: u32 = 3 << LEAF_KIND_SHIFT;
pub const LEAF_BOX: u32 = 0;
/// Marks a text input. In a guest frame `text_offset` points at a 4-byte aligned `u32` length followed by
/// `text_len` bytes in `.data + .bss` or the heap, so `text_len` is the capacity.
/// Pass 0 copies the first `len` bytes and drops `\n` and `\r` from a field without `LAYOUT_TEXT_WRAP`, and `text_len`
/// becomes the length it kept. The Host draws the caret and the selection of the field with focus.
pub const LEAF_TEXT_INPUT: u32 = 1;
/// Marks a picture. With the width and the height of its pixels in the `EXT_IMAGE` block of its ext record, `text_offset`
/// and `text_len` reference a buffer of premultiplied `[R, G, B, A]` pixels in the Arena, as `Ui::pixels` writes it.
/// Without an `EXT_IMAGE` block, or with one whose word 0 is 0, they point at the bytes of a PNG, JPEG or WebP file, as
/// `Ui::image_bytes` writes it, and the Host reads the size of the picture from the header of the file. A file the Host
/// cannot read draws the broken image, `bg_color` in the box with a natural size of 0 by 0. The block holds how the
/// picture fits the box, the sampler and the opacity. The Host draws the picture over `bg_color` with SDF rounded corners
/// and border.
pub const LEAF_PIXELS: u32 = 2;
pub const LAYOUT_TEXT_WRAP: u32 = 1 << 26;
pub const LAYOUT_NO_SELECT: u32 = 1 << 27;
pub const LAYOUT_SHOW_ON_HOVER: u32 = 1 << 28;
/// Leaves the overlay scrollbars of a scroll container undrawn, for a strip of tabs, a carousel or a scrollbar the guest
/// draws. The container still scrolls with the wheel, the keys and the focus.
pub const LAYOUT_HIDE_SCROLLBAR: u32 = 1 << 29;
/// Set by the Host on its copy of an element whose ext record holds an `EXT_VIRTUAL_LIST` block. A guest frame with it
/// fails Pass 0.
pub const LAYOUT_HOST_VIRTUAL: u32 = 1 << 30;
/// Set by the Host on its copy of a `LEAF_PIXELS` element and of an element whose ext record holds a `Sizing` block. A
/// guest frame with it fails Pass 0.
pub const LAYOUT_HOST_SIZED: u32 = 1 << 31;
/// The low 10 bits of `UiElement::font_size`, the size of the font in pixels from 1 to 1023.
pub const FONT_PX_MASK: u16 = 0x03FF;
/// The size in pixels the Host draws a text at when the low 10 bits of its `font_size` are 0.
pub const DEFAULT_FONT_PX: u16 = 14;
/// Draws the text of an element bold.
pub const FONT_BOLD: u16 = 1 << 10;
/// Draws the text of an element italic.
pub const FONT_ITALIC: u16 = 1 << 11;
/// Draws the text of an element in the monospace font, where every character has the same advance.
pub const FONT_MONO: u16 = 1 << 12;
/// Draws a line under every line of the text of an element, in its `text_color`.
pub const FONT_UNDERLINE: u16 = 1 << 13;
/// Draws a line through every line of the text of an element, in its `text_color`.
pub const FONT_STRIKETHROUGH: u16 = 1 << 14;
/// The bit of `UiElement::font_size` no meaning holds yet, 0 in every element.
pub const FONT_RESERVED_BITS: u16 = 1 << 15;
pub const ROLE_NONE: u8 = 0;
pub const ROLE_BUTTON: u8 = 1;
pub const ROLE_LINK: u8 = 2;
pub const ROLE_TEXT_INPUT: u8 = 3;
pub const ROLE_CHECKBOX: u8 = 4;
pub const ROLE_SWITCH: u8 = 5;
pub const ROLE_TAB: u8 = 6;
pub const ROLE_HEADING: u8 = 7;
pub const ROLE_DIALOG: u8 = 8;
pub const ROLE_BANNER: u8 = 9;
pub const ROLE_PROGRESS: u8 = 10;
pub const ROLE_IMAGE: u8 = 11;
pub const ROLE_RADIO: u8 = 12;
pub const ROLE_RADIO_GROUP: u8 = 13;
pub const ROLE_SLIDER: u8 = 14;
pub const MAX_ROLE: u8 = ROLE_SLIDER;
pub const DIR_MASK: u8 = 0b11;
pub const DIR_INHERIT: u8 = 0;
pub const DIR_LTR: u8 = 1;
pub const DIR_RTL: u8 = 2;
pub const DIR_AUTO: u8 = 3;
/// Shift of the three bits of the heading level in `UiElement::dir_and_level`, 0 for none and 1 to 6 for the levels.
pub const HEADING_LEVEL_SHIFT: u8 = 2;
pub const HEADING_LEVEL_MASK: u8 = 0b111 << HEADING_LEVEL_SHIFT;
pub const MAX_HEADING_LEVEL: u8 = 6;
/// The bits 5 to 7 of `UiElement::dir_and_level`, 0 in every element.
pub const DIR_AND_LEVEL_RESERVED_BITS: u8 = 0b111 << 5;
pub const A11Y_DISABLED: u16 = 1 << 0;
pub const A11Y_TOGGLED: u16 = 1 << 1;
pub const A11Y_SELECTED: u16 = 1 << 2;
pub const A11Y_EXPANDED: u16 = 1 << 3;
pub const A11Y_INVALID: u16 = 1 << 4;
pub const A11Y_READ_ONLY: u16 = 1 << 5;
pub const A11Y_PASSWORD: u16 = 1 << 6;
pub const A11Y_MODAL: u16 = 1 << 7;
pub const A11Y_LIVE: u16 = 1 << 8;
pub const A11Y_BUSY: u16 = 1 << 9;
/// The `A11Y_*` bits, and every other bit of `UiElement::a11y_flags` is 0.
pub const A11Y_KNOWN_BITS: u16 = (1 << 10) - 1;
/// The most `u32` words an ext table at `FrameContext::ext_offset` holds, which is also the largest `UiElement::ext_idx`.
pub const MAX_EXT_WORDS: u32 = MAX_FRAME_ARENA_SIZE / 4;
/// Set in the mask word of an ext record when a block of 4 words with the paint of the element under the pointer follows the mask.
pub const EXT_HOVER_PAINT: u32 = 1 << 0;
/// Set in the mask word of an ext record when a block of 4 words with the paint of the pressed element follows, after the hover block when both are there.
pub const EXT_ACTIVE_PAINT: u32 = 1 << 1;
/// Shift of the six field bits of the hover block in the mask word.
pub const EXT_HOVER_FIELDS_SHIFT: u32 = 2;
/// Shift of the six field bits of the active block in the mask word.
pub const EXT_ACTIVE_FIELDS_SHIFT: u32 = 8;
/// Field bit of a paint block whose word 0 replaces `bg_color`.
pub const EXT_PAINT_BG: u32 = 1 << 0;
/// Field bit of a paint block whose word 1 replaces `border_color`.
pub const EXT_PAINT_BORDER_COLOR: u32 = 1 << 1;
/// Field bit of a paint block whose word 2 replaces `text_color`.
pub const EXT_PAINT_TEXT_COLOR: u32 = 1 << 2;
/// Field bit of a paint block whose bits 0 to 15 of word 3 replace `corner_radius`. Word 3 holds bytes 52 to 56 of `UiElement` as a little endian `u32`.
pub const EXT_PAINT_RADIUS: u32 = 1 << 3;
/// Field bit of a paint block whose bits 16 to 23 of word 3 replace `border_width`.
pub const EXT_PAINT_BORDER_WIDTH: u32 = 1 << 4;
/// Field bit of a paint block whose bits 24 to 31 of word 3 replace `shadow_blur`.
pub const EXT_PAINT_SHADOW: u32 = 1 << 5;
/// Set in the mask word of an ext record when a sizing block of 4 words follows the paint blocks, word 0 `min_w | max_w << 16`,
/// word 1 `min_h | max_h << 16`, the low 16 bits of word 2 the gap between two lines plus one, the high 16 bits of word 2
/// and word 3 zero. A bound of 0 is not set, and a word 2 of 0 leaves the gap between two lines at `UiElement::gap`.
/// The bounds and the gap are logical pixels, and the Host caps a bound at 65,535 device pixels.
pub const EXT_SIZING: u32 = 1 << 14;
/// Set in the mask word of an ext record when a block of 6 words with the lengths of the element at the floor of a track
/// follows the sizing block. Word 0 is `padding[0] | padding[1] << 16`, word 1 `padding[2] | padding[3] << 16`, word 2
/// `gap | font_px << 16`, word 3 `radius | blur << 16 | flags << 24`, word 4 `width | height << 16`, and word 5 the name of
/// the track in its low 8 bits with the high 24 bits zero. The lengths are logical pixels.
///
/// The Host gives each length whose `CQ_LERP_*` flag is set `floor + (written - floor) * t`, with `t` the progress of the
/// nearest `EXT_CQ_TRACK` above the element whose name is the name of the block, and any track for the name 0. An element
/// with no such track keeps the lengths it wrote, and so does a width or a height the element does not set in pixels. A
/// block with no flag of a length, with a high bit in word 5, with `CQ_LERP_FONT_SIZE` and a font of 0 or past
/// `FONT_PX_MASK`, or with `CQ_LERP_WIDTH` or `CQ_LERP_HEIGHT` and a size of 0 fails Pass 0.
pub const EXT_CQ_LERP: u32 = 1 << 15;
/// The flag of an `EXT_CQ_LERP` block that takes `t` along a straight line between the floor and the ceil of its track,
/// where without it `t` follows a smoothstep.
pub const CQ_LERP_LINEAR: u8 = 1;
/// The flag of an `EXT_CQ_LERP` block whose four paddings follow the track.
pub const CQ_LERP_PADDING: u8 = 1 << 1;
/// The flag of an `EXT_CQ_LERP` block whose gap follows the track.
pub const CQ_LERP_GAP: u8 = 1 << 2;
/// The flag of an `EXT_CQ_LERP` block whose font size in pixels follows the track.
pub const CQ_LERP_FONT_SIZE: u8 = 1 << 3;
/// The flag of an `EXT_CQ_LERP` block whose corner radius follows the track.
pub const CQ_LERP_RADIUS: u8 = 1 << 4;
/// The flag of an `EXT_CQ_LERP` block whose shadow blur follows the track.
pub const CQ_LERP_SHADOW: u8 = 1 << 5;
/// The flag of an `EXT_CQ_LERP` block whose width in pixels follows the track.
pub const CQ_LERP_WIDTH: u8 = 1 << 6;
/// The flag of an `EXT_CQ_LERP` block whose height in pixels follows the track.
pub const CQ_LERP_HEIGHT: u8 = 1 << 7;
/// The flags of an `EXT_CQ_LERP` block that name a length.
pub const CQ_LERP_LENGTH_FLAGS: u8 = CQ_LERP_PADDING
    | CQ_LERP_GAP
    | CQ_LERP_FONT_SIZE
    | CQ_LERP_RADIUS
    | CQ_LERP_SHADOW
    | CQ_LERP_WIDTH
    | CQ_LERP_HEIGHT;
/// The bit of word 3 of an `EXT_CQ_LERP` block where its flags start.
pub const CQ_LERP_FLAGS_SHIFT: u32 = 24;
/// Set in the mask word of an overlay or a sticky element whose ext record holds an offset block of 2 words after the
/// lengths block, the `i32` offsets `x` and `y`. They move an overlay from where its anchors put it, and they hold a sticky
/// element that far inside the edge it sticks to. An offset is in pixels up to `MAX_OFFSET_PX` either way, or with
/// `EXT_OFFSET_X_PERMILLE` or `EXT_OFFSET_Y_PERMILLE` in thousandths up to `MAX_OFFSET_PERMILLE` either way. The search for
/// an equal record skips a record with an offset.
pub const EXT_OFFSET: u32 = 1 << 16;
/// Set in the mask word of an ext record when a track block of 2 words follows the offset block, word 0
/// `floor | ceil << 16` in logical pixels and word 1 the name of the track in its low 8 bits with the high 24 bits zero,
/// where 0 is no name. The progress `t` of the track is 0 up to an inner width of `floor`, 1 from `ceil` on, and goes from
/// 0 to 1 between the two. A block with `floor >= ceil` or a high bit in word 1 fails Pass 0.
pub const EXT_CQ_TRACK: u32 = 1 << 17;
/// Set in the mask word of the ext record of a column inside a scroll container that holds only the rows near the view,
/// when a block of 2 `u32` words follows the track block. Word 0 `above_h` is the estimated height of the rows above the
/// first written row and word 1 `below_h` the estimated height of the rows below the last written row, in logical pixels up
/// to `MAX_VIRTUAL_PX` each, and 0 where that end of the list is written. The view of the list is the scrollport of its
/// nearest ancestor with `LAYOUT_SCROLL_Y`. The Host makes the column `above_h + written + below_h` tall, places the
/// written rows `above_h` below its top inside its padding, and with `WATCH_SCROLL` wakes the guest only when the view
/// comes within half a view height of an end of the written rows that is no end of the list. The block fails Pass 0 on the
/// root, on an element that is no column, scrolls, is a leaf or has text, and on a main alignment other than start. It
/// fails as well with a height the guest sets, as `height`, `LAYOUT_EXPAND_H`, `LAYOUT_HEIGHT_PERMILLE`, or `min_h` or
/// `max_h` of a sizing block.
pub const EXT_VIRTUAL_LIST: u32 = 1 << 18;
/// Set in the mask word of the ext record of a `LEAF_PIXELS` element when an image block of 4 words follows the virtual
/// block. Word 0 is `src_w | src_h << 16`, the width and the height of the pixels, which are the logical size of the
/// picture, and 0 for the bytes of an encoded file. Word 1 holds an `IMAGE_FIT_*` value in bits 0 to 2,
/// `IMAGE_PIXELATED` and the transparency `255 - opacity` from `IMAGE_TRANSPARENCY_SHIFT`, with every other bit 0. Words
/// 2 and 3 are reserved for the `alt` text and 0. With one of `width` and `height` set and the other 0, the other follows
/// the aspect of the picture. A fit past `IMAGE_FIT_NONE`, another bit in word 1, a reserved word other than 0, and the
/// block on an element that is not a `LEAF_PIXELS` fail Pass 0.
pub const EXT_IMAGE: u32 = 1 << 19;
/// Scales the picture to the largest size of its aspect inside the content box, as the `contain` of CSS `object-fit`
/// does. A word 1 of 0 draws it this way, linear and opaque.
pub const IMAGE_FIT_CONTAIN: u32 = 0;
/// Scales the picture to the smallest size of its aspect that covers the content box and cuts what passes the box, as
/// the `cover` of CSS `object-fit` does.
pub const IMAGE_FIT_COVER: u32 = 1;
/// Stretches the picture over the content box, as the `fill` of CSS `object-fit` does.
pub const IMAGE_FIT_FILL: u32 = 2;
/// Draws the picture at the smaller of `IMAGE_FIT_NONE` and `IMAGE_FIT_CONTAIN`, as the scale down of CSS `object-fit`
/// does.
pub const IMAGE_FIT_SCALE_DOWN: u32 = 3;
/// Draws the picture at its logical size, centered and cut by the box, as the `none` of CSS `object-fit` does.
pub const IMAGE_FIT_NONE: u32 = 4;
pub const IMAGE_FIT_MASK: u32 = 7;
/// Draws each pixel of the screen from the nearest pixel of the picture, where without it the Host filters between them.
pub const IMAGE_PIXELATED: u32 = 1 << 3;
pub const IMAGE_TRANSPARENCY_SHIFT: u32 = 8;
/// The bits word 1 of an image block may set.
pub const IMAGE_MODE_BITS: u32 =
    IMAGE_FIT_MASK | IMAGE_PIXELATED | 0xFF << IMAGE_TRANSPARENCY_SHIFT;
/// Set in the mask word of an ext record for a draggable element. A left press on the element starts a guest pointer drag in
/// the Host, keeps page text selection off, locks the element cursor icon until release, and wakes the guest on pointer move,
/// release and cancel.
pub const EXT_DRAG_CAPTURE: u32 = 1 << 21;
/// Shift of the four-bit `CURSOR_*` hint in the mask word of an ext record.
pub const EXT_CURSOR_SHIFT: u32 = 22;
/// Four-bit `CURSOR_*` hint field in the mask word of an ext record.
pub const EXT_CURSOR_MASK: u32 = 0xF << EXT_CURSOR_SHIFT;
/// Defers the cursor shape to an ancestor or to the Host default for the element.
pub const CURSOR_AUTO: u8 = 0;
/// Standard arrow cursor.
pub const CURSOR_DEFAULT: u8 = 1;
/// Pointing hand cursor for interactive controls.
pub const CURSOR_POINTER: u8 = 2;
/// Text I-beam cursor.
pub const CURSOR_TEXT: u8 = 3;
/// Horizontal column resize cursor.
pub const CURSOR_COL_RESIZE: u8 = 4;
/// Vertical row resize cursor.
pub const CURSOR_ROW_RESIZE: u8 = 5;
/// Top-left to bottom-right diagonal resize cursor.
pub const CURSOR_NWSE_RESIZE: u8 = 6;
/// Top-right to bottom-left diagonal resize cursor.
pub const CURSOR_NESW_RESIZE: u8 = 7;
/// Four-way move cursor.
pub const CURSOR_MOVE: u8 = 8;
/// Open hand cursor for grabbable items.
pub const CURSOR_GRAB: u8 = 9;
/// Closed hand cursor while dragging a grabbed item.
pub const CURSOR_GRABBING: u8 = 10;
/// Precision crosshair cursor.
pub const CURSOR_CROSSHAIR: u8 = 11;
/// Action not allowed cursor.
pub const CURSOR_NOT_ALLOWED: u8 = 12;
/// Largest valid `CURSOR_*` value. Higher values fail Pass 0.
pub const MAX_CURSOR: u8 = CURSOR_NOT_ALLOWED;
/// Shift of the `BORDER_*` sides that draw the border of an element in the mask word of an ext record. With no side set the
/// border draws all four.
pub const EXT_BORDER_SIDES_SHIFT: u32 = 26;
pub const EXT_BORDER_SIDES_MASK: u32 = 0xF << EXT_BORDER_SIDES_SHIFT;
/// Reads the `x` of an offset block in thousandths of the inner width of the parent of an overlay, and of the width of the
/// content box of the ancestor a sticky element sticks to on x.
pub const EXT_OFFSET_X_PERMILLE: u32 = 1 << 30;
/// Reads the `y` of an offset block in thousandths of the inner height of the parent of an overlay, and of the height of
/// the content box of the ancestor a sticky element sticks to on y.
pub const EXT_OFFSET_Y_PERMILLE: u32 = 1 << 31;
/// The sides of `EXT_BORDER_SIDES_MASK` and of `GpuPrimitive::border_width_and_sides`, in the order of `UiElement::padding`.
pub const BORDER_TOP: u8 = 1;
pub const BORDER_RIGHT: u8 = 1 << 1;
pub const BORDER_BOTTOM: u8 = 1 << 2;
pub const BORDER_LEFT: u8 = 1 << 3;
/// The largest offset in pixels of an offset block, and its negative the smallest.
pub const MAX_OFFSET_PX: i32 = 1 << 29;
/// The largest offset in thousandths of an offset block, ten times its base, and its negative the smallest. The base is
/// the inner width or height of the parent of an overlay and of the content box a sticky element sticks to.
pub const MAX_OFFSET_PERMILLE: i32 = 10_000;
/// The largest `above_h` and `below_h` of an `EXT_VIRTUAL_LIST` block in logical pixels.
pub const MAX_VIRTUAL_PX: u32 = 1 << 29;
/// The bits of an ext mask word the Host knows, and a mask with any other bit fails Pass 0.
pub const EXT_MASK_BITS: u32 = ((1 << 15) - 1)
    | EXT_CQ_LERP
    | EXT_OFFSET
    | EXT_CQ_TRACK
    | EXT_VIRTUAL_LIST
    | EXT_IMAGE
    | EXT_DRAG_CAPTURE
    | EXT_CURSOR_MASK
    | EXT_BORDER_SIDES_MASK
    | EXT_OFFSET_X_PERMILLE
    | EXT_OFFSET_Y_PERMILLE;
/// The words of one paint block of an ext record.
pub const EXT_PAINT_BLOCK_WORDS: usize = 4;
pub const EXT_SIZING_BLOCK_WORDS: usize = 4;
pub const EXT_CQ_LERP_BLOCK_WORDS: usize = 6;
pub const EXT_OFFSET_BLOCK_WORDS: usize = 2;
pub const EXT_CQ_TRACK_BLOCK_WORDS: usize = 2;
pub const EXT_VIRTUAL_LIST_BLOCK_WORDS: usize = 2;
pub const EXT_IMAGE_BLOCK_WORDS: usize = 4;
pub const MAX_EXT_RECORD_WORDS: usize = count_ext_record_words(EXT_MASK_BITS);
pub const TEXT_INPUT_HEADER_SIZE: usize = size_of::<u32>();

/// Byte boundary separating Hot layout fields (`0..40B`) from Cold paint fields (`40..56B`) and the extension (`56..64B`).
pub const UI_ELEMENT_HOT_SIZE: usize = 40;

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

/// A cross. Every `ICON_*` is a Private Use Area character the Host draws at every font size, one em wide, in the
/// `text_color` of its element.
pub const ICON_CLOSE: char = '\u{E000}';
/// Three horizontal bars.
pub const ICON_MENU: char = '\u{E001}';
/// A circular arrow.
pub const ICON_RELOAD: char = '\u{E002}';
/// A square split by a vertical line.
pub const ICON_SPLIT: char = '\u{E003}';
/// Angle brackets around a slash, the DevTools mark.
pub const ICON_DEVTOOLS: char = '\u{E004}';
/// A warning triangle.
pub const ICON_WARNING: char = '\u{E005}';
/// A plus inside a square.
pub const ICON_NEW_VIEW: char = '\u{E006}';
/// A gear.
pub const ICON_SETTINGS: char = '\u{E007}';
/// A page with a folded corner and two lines.
pub const ICON_LICENSES: char = '\u{E008}';
/// A horizontal bar, as wide as the bar of `ICON_PLUS`.
pub const ICON_MINUS: char = '\u{E009}';
/// A plus.
pub const ICON_PLUS: char = '\u{E00A}';
/// A check mark.
pub const ICON_CHECK: char = '\u{E00B}';
/// Two diagonal corner resize lines in the bottom right.
pub const ICON_RESIZE_CORNER: char = '\u{E00C}';
/// Two vertical resize lines for horizontal edge dragging, outer line shorter.
pub const ICON_RESIZE_X: char = '\u{E00D}';
/// Two horizontal resize lines for vertical edge dragging, outer line shorter.
pub const ICON_RESIZE_Y: char = '\u{E00E}';
/// A chevron that points right, the mark of a closed disclosure.
pub const ICON_CHEVRON_RIGHT: char = '\u{E00F}';
/// A chevron that points down, the mark of an open disclosure.
pub const ICON_CHEVRON_DOWN: char = '\u{E010}';
pub const ICON_COUNT: u32 = 17;
const EXT_LAYOUT_COMPONENTS: u32 =
    EXT_SIZING | EXT_CQ_LERP | EXT_OFFSET | EXT_CQ_TRACK | EXT_VIRTUAL_LIST | EXT_IMAGE;
const EXT_LAYOUT_SHIFT: u32 = EXT_LAYOUT_COMPONENTS.trailing_zeros();
const EXT_LAYOUT_SETS: usize = 1 << EXT_LAYOUT_COMPONENTS.count_ones();
// The words of the layout blocks of every set of layout components, at the bits of the set from `EXT_LAYOUT_SHIFT` up
static EXT_LAYOUT_WORDS: [u8; EXT_LAYOUT_SETS] = {
    let mut words = [0; EXT_LAYOUT_SETS];
    let mut set = 0;
    while set < EXT_LAYOUT_SETS {
        let mask = (set as u32) << EXT_LAYOUT_SHIFT;
        words[set] = (EXT_SIZING_BLOCK_WORDS * (mask & EXT_SIZING != 0) as usize
            + EXT_CQ_LERP_BLOCK_WORDS * (mask & EXT_CQ_LERP != 0) as usize
            + EXT_OFFSET_BLOCK_WORDS * (mask & EXT_OFFSET != 0) as usize
            + EXT_CQ_TRACK_BLOCK_WORDS * (mask & EXT_CQ_TRACK != 0) as usize
            + EXT_VIRTUAL_LIST_BLOCK_WORDS * (mask & EXT_VIRTUAL_LIST != 0) as usize
            + EXT_IMAGE_BLOCK_WORDS * (mask & EXT_IMAGE != 0) as usize) as u8;
        set += 1;
    }
    words
};

/// App identity, runtime sizes, title and description that `nak_main!` places in the non-alloc `.nak_manifest` ELF section
/// for `nak-pack`. The title and the description are UTF-8 padded with zero bytes, and an all zero field holds none.
#[rustfmt::skip]
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NakManifestSection {
    pub app_id           : [u8; 16],
    pub app_version      : u32,
    pub permissions      : u32,
    pub stack_size       : u32,
    pub frame_arena_size : u32,
    pub heap_size        : u32,
    pub title            : [u8; MAX_TITLE_SIZE],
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

    pub const fn app_version(mut self, app_version: u32) -> Self {
        self.app_version = app_version;
        self
    }

    pub const fn permissions(mut self, permissions: u32) -> Self {
        self.permissions = permissions;
        self
    }

    pub const fn stack_size(mut self, stack_size: u32) -> Self {
        self.stack_size = stack_size;
        self
    }

    pub const fn frame_arena_size(mut self, frame_arena_size: u32) -> Self {
        self.frame_arena_size = frame_arena_size;
        self
    }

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
    Empty,
    TooLong(usize),
    InvalidUtf8,
    ForbiddenChar(char),
    BytesAfterNul,
}

/// Fixed 160-byte header at the start of every `.nak` binary image.
// @SECURITY `signature` covers `SIG_DOMAIN`, `NakHeader[0..96]` (including `permissions`, `app_id`,
// `app_version`, and all per-section sizes), the SHA-256 of the payload and the trailing TLV records.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NakHeader {
    pub magic            : [u8; 4],
    pub abi_version      : u16,
    pub flags            : u16,
    pub permissions      : u32,
    pub app_version      : u32,
    pub app_id           : [u8; 16],
    pub entry_offset     : u32,
    pub code_size        : u32,
    pub rodata_size      : u32,
    pub data_size        : u32,
    pub bss_size         : u32,
    pub stack_size       : u32,
    pub frame_arena_size : u32,
    pub heap_size        : u32,
    pub pubkey           : [u8; 32],
    pub signature        : [u8; 64],
}

/// Whether a viewport size lies in the range `min..end` of `FrameContext::valid_w_min` and `valid_w_end` (or the heights),
/// with an end of 0 for no upper bound.
pub const fn is_in_valid_range(size: u16, min: u16, end: u16) -> bool {
    size >= min && (end == 0 || size < end)
}

/// The words of the ext record that starts with `mask`, the mask word and one block for each component the mask names.
// @PERF A record with paints only, the most common one, adds its two paint bits and reads no table, because rv32im has
// no instruction for count_ones and a guest runs this for every record its search steps over. A record with a layout
// block takes the words of its layout blocks with one load, so a new layout component adds no work to any record. As
// a sum with one term for each component, the two `cq` blocks made the render of the dashboard guest 3 % slower, and
// with the short path it measured 7 % faster than before them
// @PERF Inline on the Host, where a block lookup clears the bits from its component up and the test of the layout
// components folds away for the sizing block. Out of line, the solve of 10,000 cards with a baked `max_w` measured 3 %
// slower
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
pub const fn count_ext_record_words(mask: u32) -> usize {
    let has_hover = mask & EXT_HOVER_PAINT != 0;
    let has_active = mask & EXT_ACTIVE_PAINT != 0;
    let words = 1 + EXT_PAINT_BLOCK_WORDS * (has_hover as usize + has_active as usize);
    if mask & EXT_LAYOUT_COMPONENTS == 0 {
        return words;
    }
    cold_path();
    words + EXT_LAYOUT_WORDS[((mask & EXT_LAYOUT_COMPONENTS) >> EXT_LAYOUT_SHIFT) as usize] as usize
}

/// The words of the ext record that starts with `mask` before the block of `component`, the mask word included, since the
/// blocks follow the order of their bits.
#[cfg_attr(not(target_arch = "riscv32"), inline(always))]
pub const fn count_ext_words_before(mask: u32, component: u32) -> usize {
    count_ext_record_words(mask & (component - 1))
}

/// Whether `ch` is a character a title or a description of an app never holds. These are the C0 and C1 controls,
/// DEL, the BiDi controls, the line and paragraph separators and the three Private Use ranges, where the `ICON_*` of
/// the Host lie.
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
    if trailing_tlv.len() > MAX_TRAILING_TLV_SIZE {
        return Err(EnvelopeError::TrailingTlvTooLarge(trailing_tlv.len()));
    }

    let mut title = None;
    let mut description = None;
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
        // @SECURITY Strictly ascending tags leave no room for a second title that a reader taking the last one would show
        if tag <= previous_tag {
            return Err(EnvelopeError::NonAscendingTlvTag(tag));
        }
        previous_tag = tag;
        match tag {
            TLV_TAG_TITLE => {
                let text = validate_metadata_str(value, MAX_TITLE_SIZE);
                title = Some(text.map_err(EnvelopeError::InvalidTitle)?);
            }
            TLV_TAG_DESCRIPTION => {
                let text = validate_metadata_str(value, MAX_DESCRIPTION_SIZE);
                description = Some(text.map_err(EnvelopeError::InvalidDescription)?);
            }
            _ if (tag & TLV_CRITICAL_BIT) != 0 => {
                return Err(EnvelopeError::UnsupportedCriticalTag(tag));
            }
            _ => {}
        }
        records = rest;
    }

    Ok(NakEnvelope {
        header,
        layout,
        code: &bytes[size_of::<NakHeader>()..code_end],
        rodata: &bytes[code_end..rodata_end],
        data: &bytes[rodata_end..payload_end],
        payload: &bytes[size_of::<NakHeader>()..payload_end],
        trailing_tlv,
        title,
        description,
    })
}

pub fn strip_sym_tag<'a>(table: &'a [u8], signature: &[u8; 64]) -> Option<&'a [u8]> {
    let (line, body) = match table.iter().position(|&byte| byte == b'\n') {
        Some(end) => (&table[..end], &table[end + 1..]),
        None => (table, &table[table.len()..]),
    };
    let line = line.strip_suffix(b"\r").unwrap_or(line);
    let digits = line.strip_prefix(SYM_TAG_PREFIX.as_bytes())?;
    let to_hex = |nibble: u8| {
        if nibble < 10 {
            b'0' + nibble
        } else {
            b'a' + nibble - 10
        }
    };
    let is_this_build = digits.len() == 2 * SYM_TAG_SIZE
        && digits
            .as_chunks::<2>()
            .0
            .iter()
            .zip(&signature[..SYM_TAG_SIZE])
            .all(|(pair, &byte)| *pair == [to_hex(byte >> 4), to_hex(byte & 0xF)]);
    is_this_build.then_some(body)
}

/// Rejection reasons for a `NakHeader` whose sizes violate the protocol caps or alignment rules.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HeaderError {
    BadMagic,
    UnsupportedAbiVersion(u16),
    UnsupportedFlags(u16),
    UnsupportedPermissions(u32),
    InvalidAppVersion(u32),
    CodeRodataTooLarge,
    DataBssTooLarge,
    InvalidCodeSize(u32),
    InvalidEntryOffset(u32),
    InvalidStackSize(u32),
    InvalidFrameArenaSize(u32),
    InvalidHeapSize(u32),
}

/// Why the bytes of a `.nak` image fail `parse_nak_envelope`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum EnvelopeError {
    TooShort { len: usize },
    Header(HeaderError),
    TruncatedPayload { expected: u64, actual: u64 },
    TrailingTlvTooLarge(usize),
    MalformedTlv,
    ReservedTlvTag(u16),
    NonAscendingTlvTag(u16),
    UnsupportedCriticalTag(u16),
    InvalidTitle(MetadataTextError),
    InvalidDescription(MetadataTextError),
}

/// The parts of a `.nak` image that `parse_nak_envelope` checked, borrowed from the image.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
pub struct NakEnvelope<'a> {
    pub header       : NakHeader,
    pub layout       : SectionLayout,
    pub code         : &'a [u8],
    pub rodata       : &'a [u8],
    pub data         : &'a [u8],
    /// The code, the `.rodata` and the `.data` bytes, whose SHA-256 the signed message holds.
    pub payload      : &'a [u8],
    /// The TLV records after the payload, signed as they are.
    pub trailing_tlv : &'a [u8],
    pub title        : Option<&'a str>,
    pub description  : Option<&'a str>,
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
    pub entry_pc           : u32,
    pub rodata_offset      : u32,
    pub rodata_size        : u32,
    pub data_offset        : u32,
    pub data_bss_size      : u32,
    pub stack_offset       : u32,
    pub stack_top          : u32,
    pub frame_arena_offset : u32,
    pub frame_arena_size   : u32,
    pub heap_offset        : u32,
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
    /// The `MOD_*` keys held when the Host built this frame.
    pub modifiers          : u16,
    /// The logical pixel of the pointer relative to the View, rounded down, or -1 outside it. During the drag of an
    /// `EXT_DRAG_CAPTURE` element it follows the pointer past the edges of the View, where it can be negative. With
    /// `FRAME_INPUT_HAS_CAPTURE` set, the point where the pointer was locked.
    pub mouse_x            : i16,
    /// Like `mouse_x`, on the vertical axis.
    pub mouse_y            : i16,
    /// The `FRAME_INPUT_*` bits.
    pub input_flags        : u32,
    /// The id under the pointer as of the last `render()` the Host ran, which is also `hover_ids[0]`. It follows the pointer only in a guest that sets `FRAME_OUTPUT_HOVER_WAKE`.
    pub hover_id           : u64,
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
    /// The id under the pointer and then the ids of its ancestors that have one, nearest first, with 0 in the slots left. The walk stops at `DISABLED_ID`, so a disabled element under the pointer leaves all zeros and one above the pointer leaves itself and the ancestors past it out. A tree with more ids above the pointer loses the outermost ones.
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
    /// The guest address of the UTF-8 title of the View, in a section a text of an element may lie in. The Host shows its
    /// first `MAX_TITLE_SIZE` bytes cut on a character boundary, with the characters of `is_forbidden_metadata_char` left out.
    pub title_offset       : u32,
    /// The bytes of the title. 0 drops the title of the frame, and the View shows the title of its manifest.
    pub title_len          : u16,
    /// Reserved, 0, the count of the submissions at `sqe_offset`.
    pub sqe_count          : u16,
    /// One bit for each `HID_KEY_*` scancode held while this View receives the keys, scancode `n` at bit `n % 64` of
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

    /// Whether the key at `scancode`, a `HID_KEY_*`, is held.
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
    pub base_len     : u32,
    pub start        : u32,
    pub removed      : u32,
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
    pub id            : u64,
    pub anchor_id     : u64,
    pub x             : i32,
    pub y             : i32,
    pub w             : u32,
    pub h             : u32,
    pub content_w     : u32,
    pub content_h     : u32,
    pub scroll_x      : i32,
    pub scroll_y      : i32,
    pub anchor_offset : i32,
    pub rendered_h    : u32,
    pub dev_inner_w   : u16,
    pub dev_inner_h   : u16,
    pub flags         : u32,
}

/// One event of the input region, an `EVENT_*` kind, the `MOD_*` keys held and 28 bytes of payload read with the method
/// of the kind.
/// A guest skips a kind it does not know.
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct InputEvent {
    pub kind: u16,
    pub modifiers: u16,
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
}

/// The payload of `EVENT_KEY_DOWN` and `EVENT_KEY_UP`.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct KeyEvent {
    /// The `HID_KEY_*` place of the key.
    pub scancode    : u16,
    /// 1 for a key held long enough to repeat, 0 for the first press and for a release.
    pub repeat      : u8,
    pub reserved0   : u8,
    /// The Unicode scalar of the key in the layout of the keyboard, `KEY_NAMED_BIT` with the `HID_KEY_*` usage of a named key
    /// (Enter, Tab, Escape, Backspace, Delete, Space, the arrows, Home, End, Page Up, Page Down, F1 to F24), or 0.
    pub logical_key : u32,
    pub reserved    : [u32; 5],
}

/// The payload of `EVENT_TEXT_COMMITTED`, `text_len` bytes of UTF-8 at the guest address `text_offset` in the input region.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct TextCommittedEvent {
    pub text_offset: u32,
    pub text_len: u32,
    pub reserved: [u32; 5],
}

/// The payload of `EVENT_POINTER`. `x_subpx` and `y_subpx` are in sixteenths of a logical pixel of the View, at the point
/// where the pointer was locked under the capture. Under the capture `delta_x` and `delta_y` hold the motion in sixteenths
/// of a count of the mouse, with no DPI and no acceleration, and they are 0 outside it.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct PointerEvent {
    pub x_subpx      : i32,
    pub y_subpx      : i32,
    pub delta_x      : i32,
    pub delta_y      : i32,
    pub pointer_id   : u16,
    /// A `POINTER_KIND_*`.
    pub pointer_kind : u8,
    /// The `POINTER_BUTTON_*` bits held after this event.
    pub buttons      : u8,
    pub pressure     : u16,
    pub tilt_x       : i8,
    pub tilt_y       : i8,
    /// A `POINTER_ACTION_*`.
    pub action       : u8,
    /// The button of a press or a release, 1 to 5 for the bits of `POINTER_BUTTON_*` in order, 0 for a move.
    pub button       : u8,
    pub reserved0    : u16,
}

/// The payload of `EVENT_WHEEL`, in sixteenths of the `WHEEL_UNIT_*` of `unit`. A positive `dy_subpx` scrolls down toward the end
/// of a page and a positive `dx_subpx` scrolls right. It arrives under the capture, and outside it over an element with no
/// scroll container around it that overflows on the axis of the larger part of the wheel and no focused text area that
/// scrolls on that axis, once 150 ms passed since a scroll container or that text area last took the wheel. Outside the
/// capture a wheel of no length never arrives. A wheel the user turns with Shift arrives as it was turned, with `MOD_SHIFT`.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct WheelEvent {
    pub dx_subpx  : i32,
    pub dy_subpx  : i32,
    pub unit      : u8,
    pub reserved0 : [u8; 3],
    pub reserved  : [u32; 4],
}

/// The payload of `EVENT_ENVIRONMENT`, with the BCP 47 locale of the user at the guest address `locale_offset` in the
/// input region.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct EnvironmentEvent {
    pub locale_offset      : u32,
    pub locale_len         : u32,
    /// The minutes the local time is ahead of UTC.
    pub utc_offset_minutes : i16,
    /// The `ENV_*` bits.
    pub env_flags          : u16,
    /// The `ABI_VERSION` of the Host.
    pub host_abi_version   : u16,
    pub reserved0          : u16,
    pub reserved           : [u32; 3],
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
    pub id            : u64,
    pub parent_idx    : u32,
    pub layout_flags  : u32,
    pub text_offset   : u32,
    pub text_len      : u32,
    pub width         : u16,
    pub height        : u16,
    /// Block start, inline end, block end and inline start, the top, right, bottom and left of a text read left to right.
    pub padding       : [u16; 4],
    pub font_size     : u16,
    pub gap           : u16,
    pub bg_color      : u32,
    pub border_color  : u32,
    pub text_color    : u32,
    pub corner_radius : u16,
    pub border_width  : u8,
    pub shadow_blur   : u8,
    /// 0 names no ext record, and `1..=MAX_EXT_WORDS` names the record that starts at word `ext_idx - 1` of the ext table.
    pub ext_idx       : u32,
    pub role          : u8,
    /// The `DIR_*` direction in bits 0 and 1 and the heading level from `HEADING_LEVEL_SHIFT`.
    pub dir_and_level : u8,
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
    pub pos                    : [f32; 2],
    pub size                   : [f32; 2],
    pub bg_color               : u32,
    pub border_color           : u32,
    pub radius                 : f32,
    /// `f32::to_bits` of the blur in device pixels for `PRIM_KIND_BOX` and `PRIM_KIND_SHADOW`, and the drawn size of a
    /// `PRIM_KIND_IMAGE`.
    pub shadow_blur            : u32,
    pub clip_min_xy            : u32,
    pub clip_max_xy            : u32,
    pub kind_and_offset        : u32,
    /// The width in device pixels in bits 0 to 7 and the `BORDER_*` sides it draws in bits 8 to 11, where 0 draws all four.
    pub border_width_and_sides : u32,
}

impl GpuPrimitive {
    #[inline]
    pub const fn pack_xy(x: u16, y: u16) -> u32 {
        (x as u32) | ((y as u32) << 16)
    }

    #[inline]
    pub const fn pack_kind_and_offset(kind: u32, offset_or_slot: u32) -> u32 {
        ((kind & 0xFF) << 24) | (offset_or_slot & 0x00FF_FFFF)
    }

    #[inline]
    pub const fn pack_border_width_and_sides(width: u8, sides: u8) -> u32 {
        (width as u32) | (((sides & 0xF) as u32) << 8)
    }

    #[inline]
    pub const fn pack_image_dest(dest: [u32; 2]) -> u32 {
        (dest[0] & 0xFFFF) | (dest[1] & 0xFFFF) << 16
    }

    #[inline]
    pub const fn pack_image_fields(dest: [u32; 2], opacity: u8, is_nearest: bool) -> u32 {
        let dest_high = (dest[0] >> 16 & 0xF) | (dest[1] >> 16 & 0xF) << 4;
        (opacity as u32) << 12 | (is_nearest as u32) << 20 | dest_high << 24
    }
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct WireRequest {
    pub magic: [u8; 4],
    pub version: u16,
    pub name_size: u16,
}

#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct WireResponse {
    pub magic: [u8; 4],
    pub version: u16,
    pub status: u16,
    pub body_size: u32,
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
    assert!(offset_of!(FrameContext, hover_id) == 16);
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
    assert!(size_of::<WatchEntry>() == 64 && align_of::<WatchEntry>() == 8);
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
    assert!(size_of::<EnvironmentEvent>() == 28);
    assert!(
        offset_of!(PointerEvent, pointer_id) + 4 == 20
            && offset_of!(PointerEvent, action) + 4 == 28
    );
    assert!(offset_of!(EnvironmentEvent, host_abi_version) + 4 == 16);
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
    assert!(offset_of!(UiElement, bg_color) == UI_ELEMENT_HOT_SIZE);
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
        LAYOUT_TEXT_WRAP | LAYOUT_NO_SELECT | LAYOUT_SHOW_ON_HOVER,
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
        FONT_RESERVED_BITS,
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

    assert!(size_of::<WireRequest>() == 8);
    assert!(size_of::<WireResponse>() == 12);
    assert!(MAX_IMAGE_SIZE <= u32::MAX as u64);
    assert!(MAX_SYM_SIZE <= u32::MAX as u64);

    // 7. The layout components of an ext mask lie side by side, so every set of them has one entry of `EXT_LAYOUT_WORDS`
    assert!(EXT_LAYOUT_COMPONENTS >> EXT_LAYOUT_SHIFT == EXT_LAYOUT_SETS as u32 - 1);
};
