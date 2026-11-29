//! Keyboard scancodes, modifier bitmasks, and logical key flags.
//!
//! The `u8` constants are USB HID usages of page `0x07` that `KeyEvent::scancode` and
//! `FrameContext::scancodes_down` name. A scancode names the physical place of a key, so
//! `W`, `A`, `S`, `D` stay on the same keys across keyboard layouts.

/// Shift modifier bit (`1 << 0`) in `FrameContext` and `InputEvent` modifier masks.
pub const MOD_SHIFT: u16 = 1 << 0;
/// Control modifier bit (`1 << 1`) in `FrameContext` and `InputEvent` modifier masks.
pub const MOD_CTRL: u16 = 1 << 1;
/// Alt or Option modifier bit (`1 << 2`) in `FrameContext` and `InputEvent` modifier masks.
pub const MOD_ALT: u16 = 1 << 2;
/// Super, Windows, or Command modifier bit (`1 << 3`) in `FrameContext` and `InputEvent` modifier masks.
pub const MOD_SUPER: u16 = 1 << 3;

/// Set in `KeyEvent::logical_key` for a named key, with the `key::*` HID usage of that key in the low bits. Without it the
/// value is the Unicode scalar of the key in the layout of the keyboard, or 0.
pub const NAMED_BIT: u32 = 0x8000_0000;

/// Physical US QWERTY `A` key scancode (USB HID usage `0x04`).
pub const A: u8 = 0x04;
/// Physical US QWERTY `B` key scancode (USB HID usage `0x05`).
pub const B: u8 = 0x05;
/// Physical US QWERTY `C` key scancode (USB HID usage `0x06`).
pub const C: u8 = 0x06;
/// Physical US QWERTY `D` key scancode (USB HID usage `0x07`).
pub const D: u8 = 0x07;
/// Physical US QWERTY `E` key scancode (USB HID usage `0x08`).
pub const E: u8 = 0x08;
/// Physical US QWERTY `F` key scancode (USB HID usage `0x09`).
pub const F: u8 = 0x09;
/// Physical US QWERTY `G` key scancode (USB HID usage `0x0A`).
pub const G: u8 = 0x0A;
/// Physical US QWERTY `H` key scancode (USB HID usage `0x0B`).
pub const H: u8 = 0x0B;
/// Physical US QWERTY `I` key scancode (USB HID usage `0x0C`).
pub const I: u8 = 0x0C;
/// Physical US QWERTY `J` key scancode (USB HID usage `0x0D`).
pub const J: u8 = 0x0D;
/// Physical US QWERTY `K` key scancode (USB HID usage `0x0E`).
pub const K: u8 = 0x0E;
/// Physical US QWERTY `L` key scancode (USB HID usage `0x0F`).
pub const L: u8 = 0x0F;
/// Physical US QWERTY `M` key scancode (USB HID usage `0x10`).
pub const M: u8 = 0x10;
/// Physical US QWERTY `N` key scancode (USB HID usage `0x11`).
pub const N: u8 = 0x11;
/// Physical US QWERTY `O` key scancode (USB HID usage `0x12`).
pub const O: u8 = 0x12;
/// Physical US QWERTY `P` key scancode (USB HID usage `0x13`).
pub const P: u8 = 0x13;
/// Physical US QWERTY `Q` key scancode (USB HID usage `0x14`).
pub const Q: u8 = 0x14;
/// Physical US QWERTY `R` key scancode (USB HID usage `0x15`).
pub const R: u8 = 0x15;
/// Physical US QWERTY `S` key scancode (USB HID usage `0x16`).
pub const S: u8 = 0x16;
/// Physical US QWERTY `T` key scancode (USB HID usage `0x17`).
pub const T: u8 = 0x17;
/// Physical US QWERTY `U` key scancode (USB HID usage `0x18`).
pub const U: u8 = 0x18;
/// Physical US QWERTY `V` key scancode (USB HID usage `0x19`).
pub const V: u8 = 0x19;
/// Physical US QWERTY `W` key scancode (USB HID usage `0x1A`).
pub const W: u8 = 0x1A;
/// Physical US QWERTY `X` key scancode (USB HID usage `0x1B`).
pub const X: u8 = 0x1B;
/// Physical US QWERTY `Y` key scancode (USB HID usage `0x1C`).
pub const Y: u8 = 0x1C;
/// Physical US QWERTY `Z` key scancode (USB HID usage `0x1D`).
pub const Z: u8 = 0x1D;
/// Top-row digit `1` key scancode (USB HID usage `0x1E`).
pub const DIGIT_1: u8 = 0x1E;
/// Top-row digit `2` key scancode (USB HID usage `0x1F`).
pub const DIGIT_2: u8 = 0x1F;
/// Top-row digit `3` key scancode (USB HID usage `0x20`).
pub const DIGIT_3: u8 = 0x20;
/// Top-row digit `4` key scancode (USB HID usage `0x21`).
pub const DIGIT_4: u8 = 0x21;
/// Top-row digit `5` key scancode (USB HID usage `0x22`).
pub const DIGIT_5: u8 = 0x22;
/// Top-row digit `6` key scancode (USB HID usage `0x23`).
pub const DIGIT_6: u8 = 0x23;
/// Top-row digit `7` key scancode (USB HID usage `0x24`).
pub const DIGIT_7: u8 = 0x24;
/// Top-row digit `8` key scancode (USB HID usage `0x25`).
pub const DIGIT_8: u8 = 0x25;
/// Top-row digit `9` key scancode (USB HID usage `0x26`).
pub const DIGIT_9: u8 = 0x26;
/// Top-row digit `0` key scancode (USB HID usage `0x27`).
pub const DIGIT_0: u8 = 0x27;
/// Main Return or Enter key scancode (USB HID usage `0x28`).
pub const ENTER: u8 = 0x28;
/// Escape key scancode (USB HID usage `0x29`).
pub const ESCAPE: u8 = 0x29;
/// Backspace key scancode (USB HID usage `0x2A`).
pub const BACKSPACE: u8 = 0x2A;
/// Tab key scancode (USB HID usage `0x2B`).
pub const TAB: u8 = 0x2B;
/// Spacebar key scancode (USB HID usage `0x2C`).
pub const SPACE: u8 = 0x2C;
/// Top-row US `-` and `_` key scancode (USB HID usage `0x2D`).
pub const MINUS: u8 = 0x2D;
/// Top-row US `=` and `+` key scancode (USB HID usage `0x2E`).
pub const EQUAL: u8 = 0x2E;
/// Physical US `[` and `{` key scancode (USB HID usage `0x2F`).
pub const BRACKET_LEFT: u8 = 0x2F;
/// Physical US `]` and `}` key scancode (USB HID usage `0x30`).
pub const BRACKET_RIGHT: u8 = 0x30;
/// Physical US `\` and `|` key scancode (USB HID usage `0x31`).
pub const BACKSLASH: u8 = 0x31;
/// Physical US semicolon key scancode (USB HID usage `0x33`).
pub const SEMICOLON: u8 = 0x33;
/// Physical US apostrophe and double-quote key scancode (USB HID usage `0x34`).
pub const QUOTE: u8 = 0x34;
/// Physical US grave accent and tilde key scancode (USB HID usage `0x35`).
pub const BACKQUOTE: u8 = 0x35;
/// Physical US `,` and `<` key scancode (USB HID usage `0x36`).
pub const COMMA: u8 = 0x36;
/// Physical US `.` and `>` key scancode (USB HID usage `0x37`).
pub const PERIOD: u8 = 0x37;
/// Physical US `/` and `?` key scancode (USB HID usage `0x38`).
pub const SLASH: u8 = 0x38;
/// Caps Lock key scancode (USB HID usage `0x39`).
pub const CAPS_LOCK: u8 = 0x39;
/// Function key `F1` scancode (USB HID usage `0x3A`).
pub const F1: u8 = 0x3A;
/// Function key `F2` scancode (USB HID usage `0x3B`).
pub const F2: u8 = 0x3B;
/// Function key `F3` scancode (USB HID usage `0x3C`).
pub const F3: u8 = 0x3C;
/// Function key `F4` scancode (USB HID usage `0x3D`).
pub const F4: u8 = 0x3D;
/// Function key `F5` scancode (USB HID usage `0x3E`).
pub const F5: u8 = 0x3E;
/// Function key `F6` scancode (USB HID usage `0x3F`).
pub const F6: u8 = 0x3F;
/// Function key `F7` scancode (USB HID usage `0x40`).
pub const F7: u8 = 0x40;
/// Function key `F8` scancode (USB HID usage `0x41`).
pub const F8: u8 = 0x41;
/// Function key `F9` scancode (USB HID usage `0x42`).
pub const F9: u8 = 0x42;
/// Function key `F10` scancode (USB HID usage `0x43`).
pub const F10: u8 = 0x43;
/// Function key `F11` scancode (USB HID usage `0x44`).
pub const F11: u8 = 0x44;
/// Function key `F12` scancode (USB HID usage `0x45`).
pub const F12: u8 = 0x45;
/// Print Screen key scancode (USB HID usage `0x46`).
pub const PRINT_SCREEN: u8 = 0x46;
/// Scroll Lock key scancode (USB HID usage `0x47`).
pub const SCROLL_LOCK: u8 = 0x47;
/// Pause or Break key scancode (USB HID usage `0x48`).
pub const PAUSE: u8 = 0x48;
/// Insert key scancode (USB HID usage `0x49`).
pub const INSERT: u8 = 0x49;
/// Home navigation key scancode (USB HID usage `0x4A`).
pub const HOME: u8 = 0x4A;
/// Page Up navigation key scancode (USB HID usage `0x4B`).
pub const PAGE_UP: u8 = 0x4B;
/// Forward Delete key scancode (USB HID usage `0x4C`).
pub const DELETE: u8 = 0x4C;
/// End navigation key scancode (USB HID usage `0x4D`).
pub const END: u8 = 0x4D;
/// Page Down navigation key scancode (USB HID usage `0x4E`).
pub const PAGE_DOWN: u8 = 0x4E;
/// Right arrow key scancode (USB HID usage `0x4F`).
pub const ARROW_RIGHT: u8 = 0x4F;
/// Left arrow key scancode (USB HID usage `0x50`).
pub const ARROW_LEFT: u8 = 0x50;
/// Down arrow key scancode (USB HID usage `0x51`).
pub const ARROW_DOWN: u8 = 0x51;
/// Up arrow key scancode (USB HID usage `0x52`).
pub const ARROW_UP: u8 = 0x52;
/// Num Lock key scancode (USB HID usage `0x53`).
pub const NUM_LOCK: u8 = 0x53;
/// Numpad divide (`/`) key scancode (USB HID usage `0x54`).
pub const NUMPAD_DIVIDE: u8 = 0x54;
/// Numpad multiply (`*`) key scancode (USB HID usage `0x55`).
pub const NUMPAD_MULTIPLY: u8 = 0x55;
/// Numpad subtract (`-`) key scancode (USB HID usage `0x56`).
pub const NUMPAD_SUBTRACT: u8 = 0x56;
/// Numpad add (`+`) key scancode (USB HID usage `0x57`).
pub const NUMPAD_ADD: u8 = 0x57;
/// Numpad Enter key scancode (USB HID usage `0x58`).
pub const NUMPAD_ENTER: u8 = 0x58;
/// Numpad `1` key scancode (USB HID usage `0x59`).
pub const NUMPAD_1: u8 = 0x59;
/// Numpad `2` key scancode (USB HID usage `0x5A`).
pub const NUMPAD_2: u8 = 0x5A;
/// Numpad `3` key scancode (USB HID usage `0x5B`).
pub const NUMPAD_3: u8 = 0x5B;
/// Numpad `4` key scancode (USB HID usage `0x5C`).
pub const NUMPAD_4: u8 = 0x5C;
/// Numpad `5` key scancode (USB HID usage `0x5D`).
pub const NUMPAD_5: u8 = 0x5D;
/// Numpad `6` key scancode (USB HID usage `0x5E`).
pub const NUMPAD_6: u8 = 0x5E;
/// Numpad `7` key scancode (USB HID usage `0x5F`).
pub const NUMPAD_7: u8 = 0x5F;
/// Numpad `8` key scancode (USB HID usage `0x60`).
pub const NUMPAD_8: u8 = 0x60;
/// Numpad `9` key scancode (USB HID usage `0x61`).
pub const NUMPAD_9: u8 = 0x61;
/// Numpad `0` key scancode (USB HID usage `0x62`).
pub const NUMPAD_0: u8 = 0x62;
/// Numpad decimal separator key scancode (USB HID usage `0x63`).
pub const NUMPAD_DECIMAL: u8 = 0x63;
/// ISO extra key between left Shift and `Z` (USB HID usage `0x64`).
pub const INTL_BACKSLASH: u8 = 0x64;
/// Application or Context Menu key scancode (USB HID usage `0x65`).
pub const CONTEXT_MENU: u8 = 0x65;
/// Numpad `=` key scancode (USB HID usage `0x67`).
pub const NUMPAD_EQUAL: u8 = 0x67;
/// Function key `F13` scancode (USB HID usage `0x68`).
pub const F13: u8 = 0x68;
/// Function key `F14` scancode (USB HID usage `0x69`).
pub const F14: u8 = 0x69;
/// Function key `F15` scancode (USB HID usage `0x6A`).
pub const F15: u8 = 0x6A;
/// Function key `F16` scancode (USB HID usage `0x6B`).
pub const F16: u8 = 0x6B;
/// Function key `F17` scancode (USB HID usage `0x6C`).
pub const F17: u8 = 0x6C;
/// Function key `F18` scancode (USB HID usage `0x6D`).
pub const F18: u8 = 0x6D;
/// Function key `F19` scancode (USB HID usage `0x6E`).
pub const F19: u8 = 0x6E;
/// Function key `F20` scancode (USB HID usage `0x6F`).
pub const F20: u8 = 0x6F;
/// Function key `F21` scancode (USB HID usage `0x70`).
pub const F21: u8 = 0x70;
/// Function key `F22` scancode (USB HID usage `0x71`).
pub const F22: u8 = 0x71;
/// Function key `F23` scancode (USB HID usage `0x72`).
pub const F23: u8 = 0x72;
/// Function key `F24` scancode (USB HID usage `0x73`).
pub const F24: u8 = 0x73;
/// Numpad comma key scancode (USB HID usage `0x85`).
pub const NUMPAD_COMMA: u8 = 0x85;
/// JIS Ro or ABNT2 key left of right Shift (USB HID usage `0x87`).
pub const INTL_RO: u8 = 0x87;
/// Japanese Katakana/Hiragana/Romaji key scancode (USB HID usage `0x88`).
pub const KANA_MODE: u8 = 0x88;
/// JIS Yen key left of Backspace (USB HID usage `0x89`).
pub const INTL_YEN: u8 = 0x89;
/// Japanese Henkan (Convert) key scancode (USB HID usage `0x8A`).
pub const CONVERT: u8 = 0x8A;
/// Japanese Muhenkan (Non-Convert) key scancode (USB HID usage `0x8B`).
pub const NON_CONVERT: u8 = 0x8B;
/// Hangul or Kana language key scancode (USB HID usage `0x90`).
pub const LANG1: u8 = 0x90;
/// Hanja or Eisu language key scancode (USB HID usage `0x91`).
pub const LANG2: u8 = 0x91;
/// Left Control key scancode (USB HID usage `0xE0`).
pub const CONTROL_LEFT: u8 = 0xE0;
/// Left Shift key scancode (USB HID usage `0xE1`).
pub const SHIFT_LEFT: u8 = 0xE1;
/// Left Alt or Option key scancode (USB HID usage `0xE2`).
pub const ALT_LEFT: u8 = 0xE2;
/// Left Super, Windows, or Command key scancode (USB HID usage `0xE3`).
pub const SUPER_LEFT: u8 = 0xE3;
/// Right Control key scancode (USB HID usage `0xE4`).
pub const CONTROL_RIGHT: u8 = 0xE4;
/// Right Shift key scancode (USB HID usage `0xE5`).
pub const SHIFT_RIGHT: u8 = 0xE5;
/// Right Alt or AltGr key scancode (USB HID usage `0xE6`).
pub const ALT_RIGHT: u8 = 0xE6;
/// Right Super, Windows, or Command key scancode (USB HID usage `0xE7`).
pub const SUPER_RIGHT: u8 = 0xE7;
