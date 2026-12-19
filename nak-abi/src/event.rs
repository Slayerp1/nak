//! Discrete [`InputEvent`] records delivered in the frame input region and their typed payloads.
//!
//! Start at [`InputEvent`] and its typed accessors for [`KeyEvent`], [`TextCommittedEvent`], [`PointerEvent`],
//! [`WheelEvent`], [`EnvironmentEvent`], [`DismissedEvent`], and [`ValueEvent`].

use bytemuck::{Pod, Zeroable};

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
/// `InputEvent::kind` emitted when the Host changes the value of a control whose drag and keys it owns, such as a slider
/// with an `EXT_SLIDER` block or a color picker part with an `EXT_COLOR_FIELD` block (decoded with
/// `InputEvent::value_changed`). An input region holds at most one such event per control id.
pub const EVENT_VALUE_CHANGED: u16 = 10;

/// Mouse pointer device kind (`0`) in `PointerEvent`.
pub const POINTER_KIND_MOUSE: u8 = 0;
/// Touch contact pointer device kind (`1`) in `PointerEvent`. The Host of this version does not send it.
pub const POINTER_KIND_TOUCH: u8 = 1;
/// Stylus or pen pointer device kind (`2`) in `PointerEvent`. The Host of this version does not send it.
pub const POINTER_KIND_PEN: u8 = 2;
/// Primary (left) pointer button bit (`1 << 0`) in `PointerEvent`.
pub const POINTER_BUTTON_PRIMARY: u8 = 1 << 0;
/// Secondary (right) pointer button bit (`1 << 1`) in `PointerEvent`.
pub const POINTER_BUTTON_SECONDARY: u8 = 1 << 1;
/// Middle (wheel) pointer button bit (`1 << 2`) in `PointerEvent`.
pub const POINTER_BUTTON_MIDDLE: u8 = 1 << 2;
/// Back side pointer button bit (`1 << 3`) in `PointerEvent`.
pub const POINTER_BUTTON_BACK: u8 = 1 << 3;
/// Forward side pointer button bit (`1 << 4`) in `PointerEvent`.
pub const POINTER_BUTTON_FORWARD: u8 = 1 << 4;
/// Pointer movement action (`0`) in `PointerEvent`.
pub const POINTER_ACTION_MOVE: u8 = 0;
/// Pointer button press action (`1`) in `PointerEvent`.
pub const POINTER_ACTION_DOWN: u8 = 1;
/// Pointer button release action (`2`) in `PointerEvent`.
pub const POINTER_ACTION_UP: u8 = 2;
/// Pointer entered the View action (`3`) in `PointerEvent`. The Host of this version does not send it.
pub const POINTER_ACTION_ENTER: u8 = 3;
/// Pointer left the View action (`4`) in `PointerEvent`. The Host of this version does not send it.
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
/// Wheel delta unit (`2`) measured in viewport pages (scaled by `SUBPX_PER_UNIT`). The Host of this version does not send it.
pub const WHEEL_UNIT_PAGE: u8 = 2;
/// User prefers dark color scheme (`1 << 0`) in `EnvironmentEvent` flags.
pub const ENV_DARK: u16 = 1 << 0;
/// User prefers reduced motion (`1 << 1`) in `EnvironmentEvent` flags.
pub const ENV_REDUCED_MOTION: u16 = 1 << 1;
/// User prefers high contrast (`1 << 2`) in `EnvironmentEvent` flags.
pub const ENV_HIGH_CONTRAST: u16 = 1 << 2;

/// One event of the input region, an `EVENT_*` kind, the `key::MOD_*` keys held and 28 bytes of payload read with the method
/// of the kind.
/// A guest skips a kind it does not know.
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct InputEvent {
    /// Event discriminant (`EVENT_KEY_DOWN` through `EVENT_VALUE_CHANGED`).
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

    /// Decodes an `EVENT_VALUE_CHANGED` payload if this event has that kind.
    #[inline]
    pub fn value_changed(&self) -> Option<ValueEvent> {
        (self.kind == EVENT_VALUE_CHANGED).then(|| bytemuck::cast(self.payload))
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

/// The payload of `EVENT_POINTER`. `x_subpx` and `y_subpx` are in sixteenths of a logical pixel of the View, at the
/// point where the pointer was locked under the capture. Under the capture `delta_x_subpx` and `delta_y_subpx` hold the
/// motion in sixteenths of a count of the mouse, with no DPI and no acceleration, and they are 0 outside it.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct PointerEvent {
    /// Pointer X coordinate in sixteenths of a View logical pixel (lock point under capture).
    pub x_subpx       : i32,
    /// Pointer Y coordinate in sixteenths of a View logical pixel (lock point under capture).
    pub y_subpx       : i32,
    /// Relative horizontal mouse motion in sixteenths of a count under capture (`0` outside capture).
    pub delta_x_subpx : i32,
    /// Relative vertical mouse motion in sixteenths of a count under capture (`0` outside capture).
    pub delta_y_subpx : i32,
    /// Stable identifier distinguishing simultaneous pointers or touch contacts.
    pub pointer_id    : u16,
    /// A `POINTER_KIND_*`.
    pub pointer_kind  : u8,
    /// The `POINTER_BUTTON_*` bits held after this event.
    pub buttons       : u8,
    /// Normalized stylus or touch pressure (`0..=65535`), always `0` from the Host of this version.
    pub pressure      : u16,
    /// Stylus X tilt angle in degrees (`-90..=90`, `0` when unavailable or from the Host of this version).
    pub tilt_x        : i8,
    /// Stylus Y tilt angle in degrees (`-90..=90`, `0` when unavailable or from the Host of this version).
    pub tilt_y        : i8,
    /// A `POINTER_ACTION_*`.
    pub action        : u8,
    /// The `POINTER_BUTTON_*` bit of the pressed or released button, or `0` for a move.
    pub button        : u8,
    /// Reserved alignment padding, always `0`.
    pub reserved0     : u16,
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
    pub delta_x_subpx : i32,
    /// Vertical scroll delta in sixteenths of `unit` (positive scrolls down).
    pub delta_y_subpx : i32,
    /// Scroll unit discriminant (`WHEEL_UNIT_PIXEL`, `WHEEL_UNIT_LINE`, or `WHEEL_UNIT_PAGE`).
    pub unit          : u8,
    /// Reserved alignment padding, always `0`.
    pub reserved0     : [u8; 3],
    /// Reserved trailing payload words, always `0`.
    pub reserved      : [u32; 4],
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

/// Payload of `EVENT_VALUE_CHANGED`, carrying the control's `u64` id and the new value computed by the Host.
#[repr(C)]
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq, Pod, Zeroable)]
pub struct ValueEvent {
    /// Low 32 bits of the control's `u64` id.
    pub id_low: u32,
    /// High 32 bits of the control's `u64` id.
    pub id_high: u32,
    /// New value, in thousandths (`0..=1000`) for a slider or `0xRRGGBBAA` for an `EXT_COLOR_FIELD`.
    pub value: u32,
    /// Reserved trailing payload words, always `0`.
    pub reserved: [u32; 4],
}

impl PointerEvent {
    /// The X coordinate in logical pixels of the View, rounded down.
    #[inline]
    pub const fn x(&self) -> i32 {
        self.x_subpx.div_euclid(SUBPX_PER_UNIT)
    }

    /// The Y coordinate in logical pixels of the View, rounded down.
    #[inline]
    pub const fn y(&self) -> i32 {
        self.y_subpx.div_euclid(SUBPX_PER_UNIT)
    }
}

impl DismissedEvent {
    /// Returns the dismissed top layer's full `u64` id.
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id_low as u64 | (self.id_high as u64) << 32
    }
}

impl ValueEvent {
    /// The full `u64` id of the control.
    #[inline]
    pub const fn id(&self) -> u64 {
        self.id_low as u64 | (self.id_high as u64) << 32
    }
}

const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    assert!(size_of::<InputEvent>() == 32 && align_of::<InputEvent>() == 4);
    assert!(size_of::<KeyEvent>() == 28 && size_of::<TextCommittedEvent>() == 28);
    assert!(size_of::<PointerEvent>() == 28 && size_of::<WheelEvent>() == 28);
    assert!(size_of::<EnvironmentEvent>() == 28 && size_of::<DismissedEvent>() == 28);
    assert!(offset_of!(PointerEvent, pointer_id) + 4 == 20 && offset_of!(PointerEvent, action) + 4 == 28);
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
    assert!(offset_of!(PointerEvent, delta_x_subpx) == 8);
    assert!(offset_of!(PointerEvent, delta_y_subpx) == 12);
    assert!(offset_of!(PointerEvent, pointer_kind) == 18);
    assert!(offset_of!(PointerEvent, buttons) == 19);
    assert!(offset_of!(PointerEvent, pressure) == 20);
    assert!(offset_of!(PointerEvent, tilt_x) == 22);
    assert!(offset_of!(PointerEvent, tilt_y) == 23);
    assert!(offset_of!(PointerEvent, button) == 25);
    assert!(offset_of!(PointerEvent, reserved0) == 26);
    assert!(offset_of!(WheelEvent, delta_x_subpx) == 0);
    assert!(offset_of!(WheelEvent, delta_y_subpx) == 4);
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
    assert!(size_of::<ValueEvent>() == 28);
    assert!(offset_of!(ValueEvent, id_low) == 0);
    assert!(offset_of!(ValueEvent, id_high) == 4);
    assert!(offset_of!(ValueEvent, value) == 8);
    assert!(offset_of!(ValueEvent, reserved) == 12);
};

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a pointer up to a pixel left of the View that reads as its first column
    #[test]
    fn a_pointer_position_rounds_down_on_both_sides_of_0() {
        let pointer = PointerEvent {
            x_subpx: -1,
            y_subpx: 2 * SUBPX_PER_UNIT - 1,
            ..PointerEvent::default()
        };
        assert_eq!([pointer.x(), pointer.y()], [-1, 1]);
    }
}
