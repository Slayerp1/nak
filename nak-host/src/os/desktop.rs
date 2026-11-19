//! Host operating system boundary for the window compositor, the window icons, the cursor and the scroll settings of the user.
//! Reads the wheel and animation settings once at startup, and wraps compositor sync, the window transitions and the cursor position.

use winit::dpi::PhysicalPosition;
use winit::raw_window_handle::RawWindowHandle;

#[cfg(windows)]
pub use os::wait_for_composition;
pub use os::{IS_SMOOTH_SCROLL_SETTABLE, add_window_icons, read_scroll_preferences};

pub fn set_transitions_disabled(window: RawWindowHandle, disabled: bool) {
    if let RawWindowHandle::Win32(handle) = window {
        os::set_transitions_disabled(handle.hwnd.get(), disabled);
    }
}

pub fn read_cursor_position(window: RawWindowHandle) -> Option<PhysicalPosition<f64>> {
    let [x, y] = os::read_cursor_position(window)?;
    Some(PhysicalPosition::new(x.into(), y.into()))
}

#[cfg(windows)]
mod os {
    use std::thread;
    use std::time::{Duration, Instant};

    use windows_sys::Win32::Foundation::POINT;
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, SM_CXSMICON, SPI_GETCLIENTAREAANIMATION,
        SPI_GETWHEELSCROLLLINES, SystemParametersInfoW,
    };
    use windows_sys::core::BOOL;
    use winit::dpi::PhysicalSize;
    use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
    use winit::raw_window_handle::RawWindowHandle;
    use winit::window::{Icon, WindowAttributes};

    use crate::scroll::{DEFAULT_WHEEL_LINES, ScrollPreferences, WheelStep};

    pub const IS_SMOOTH_SCROLL_SETTABLE: bool = true;
    const WHEEL_PAGESCROLL: u32 = u32::MAX;
    const SHORTEST_COMPOSITION_WAIT: Duration = Duration::from_millis(1);
    const APP_ICON_GROUP: u16 = 1;

    // Animation effects turned off in the settings of Windows turn the glide off, and a setting of 0 lines scrolls one, because a wheel that moves nothing looks broken
    pub fn read_scroll_preferences() -> ScrollPreferences {
        let mut is_animated = BOOL::from(true);
        let mut wheel_lines = DEFAULT_WHEEL_LINES;
        // @SAFETY Each action writes one BOOL or one u32 into the local it points at
        let (has_animation, has_wheel_lines) = unsafe {
            (
                SystemParametersInfoW(
                    SPI_GETCLIENTAREAANIMATION,
                    0,
                    (&raw mut is_animated).cast(),
                    0,
                ) != 0,
                SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut wheel_lines).cast(), 0)
                    != 0,
            )
        };
        let wheel_step = match wheel_lines {
            _ if !has_wheel_lines => WheelStep::Lines(DEFAULT_WHEEL_LINES),
            WHEEL_PAGESCROLL => WheelStep::Page,
            lines => WheelStep::Lines(lines.max(1)),
        };
        ScrollPreferences {
            is_smooth: !has_animation || is_animated != 0,
            wheel_step,
            track_pages: false,
        }
    }

    pub fn wait_for_composition(frame_started: Instant, period: Duration) {
        let flush_started = Instant::now();
        // @SAFETY DwmFlush takes no arguments and only blocks the calling thread until the DWM composes the next frame
        let flushed = unsafe { DwmFlush() } >= 0;
        if !flushed || flush_started.elapsed() < SHORTEST_COMPOSITION_WAIT {
            thread::sleep(period.saturating_sub(frame_started.elapsed()));
        }
    }

    pub fn add_window_icons(attributes: WindowAttributes) -> Result<WindowAttributes, String> {
        let load = |size| {
            Icon::from_resource(APP_ICON_GROUP, size)
                .map_err(|error| format!("cannot load the window icon: {error}"))
        };
        // @SAFETY GetSystemMetrics takes no pointers and only reads one system value
        let small_side = unsafe { GetSystemMetrics(SM_CXSMICON) } as u32;
        let small = load(Some(PhysicalSize::new(small_side, small_side)))?;
        let big = load(None)?;
        Ok(attributes
            .with_window_icon(Some(small))
            .with_taskbar_icon(Some(big)))
    }

    pub(super) fn set_transitions_disabled(hwnd: isize, disabled: bool) {
        let value = BOOL::from(disabled);
        // @SAFETY The HWND belongs to a live window of this thread and the attribute reads exactly one BOOL from a local
        unsafe {
            DwmSetWindowAttribute(
                hwnd as _,
                DWMWA_TRANSITIONS_FORCEDISABLED as u32,
                (&raw const value).cast(),
                size_of::<BOOL>() as u32,
            );
        }
    }

    pub(super) fn read_cursor_position(window: RawWindowHandle) -> Option<[i32; 2]> {
        let RawWindowHandle::Win32(handle) = window else {
            return None;
        };
        let mut point = POINT::default();
        // @SAFETY Both calls write one POINT into a local, and the HWND belongs to a live window of this thread
        let read = unsafe {
            GetCursorPos(&mut point) != 0 && ScreenToClient(handle.hwnd.get() as _, &mut point) != 0
        };
        read.then_some([point.x, point.y])
    }
}

#[cfg(target_os = "linux")]
mod os {
    use winit::platform::wayland::WindowAttributesExtWayland;
    use winit::raw_window_handle::RawWindowHandle;
    use winit::window::{Icon, WindowAttributes};
    use x11rb::protocol::xproto::ConnectionExt;

    use crate::scroll::ScrollPreferences;

    pub const IS_SMOOTH_SCROLL_SETTABLE: bool = false;
    const WINDOW_ICON_SIZE: u32 = 48;
    const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../../assets/nak-48.rgba");
    const APP_ID: &str = "nak";

    // The glide stays off on Linux while its frames are paced on FIFO, the present path where Xwayland can freeze
    pub fn read_scroll_preferences() -> ScrollPreferences {
        ScrollPreferences::default()
    }

    pub fn add_window_icons(attributes: WindowAttributes) -> Result<WindowAttributes, String> {
        let icon = Icon::from_rgba(
            WINDOW_ICON_RGBA.to_vec(),
            WINDOW_ICON_SIZE,
            WINDOW_ICON_SIZE,
        )
        .map_err(|error| format!("invalid window icon: {error}"))?;
        Ok(attributes
            .with_window_icon(Some(icon))
            .with_name(APP_ID, APP_ID))
    }

    pub(super) fn set_transitions_disabled(_hwnd: isize, _disabled: bool) {}

    pub(super) fn read_cursor_position(window: RawWindowHandle) -> Option<[i32; 2]> {
        let window = match window {
            RawWindowHandle::Xlib(handle) => u32::try_from(handle.window).ok()?,
            RawWindowHandle::Xcb(handle) => handle.window.get(),
            _ => return None,
        };
        let (connection, _) = x11rb::connect(None).ok()?;
        let pointer = connection.query_pointer(window).ok()?.reply().ok()?;
        Some([pointer.win_x.into(), pointer.win_y.into()])
    }
}
