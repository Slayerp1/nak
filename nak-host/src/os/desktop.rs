//! Host operating system boundary for the window compositor, the window icons, the cursor, the scroll settings of the user
//! and the notices of the OS that the settings or the clock changed.
//! Reads the wheel and animation settings once at startup, wraps the window transitions and the cursor position, and
//! records a change of the settings, a set clock, a resume from sleep and the size loop of the window for the event loop.
//! On Windows it also times the redraw that the event loop holds back in the size loop.

use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::Duration;

use winit::dpi::PhysicalPosition;
use winit::raw_window_handle::RawWindowHandle;
use winit::window::Window;

use crate::net::WakeProxy;
use crate::view::TaskbarApp;
pub use os::{CLOAKS_FIRST_SHOW, DRAWS_IN_RESIZE, add_window_icons, read_scroll_preferences};

const CHANGE_ENVIRONMENT: u8 = 1 << 0;
const CHANGE_CLOCK: u8 = 1 << 1;
static OS_CHANGES: AtomicU8 = AtomicU8::new(0);
static IS_IN_SIZE_MOVE: AtomicBool = AtomicBool::new(false);

/// What the OS reported since the last `take_os_changes`.
#[derive(Clone, Copy)]
pub struct OsChanges {
    /// A setting that the environment of the guests reads may have changed.
    pub has_environment: bool,
    /// The clock of the computer was set, or the computer woke from sleep.
    pub has_clock: bool,
}

/// Starts OS watchers that do not need a window handle, on Linux the clock timer and the Settings portal before the
/// Vulkan worker can touch the environment, waking the loop through `wake`.
pub fn start_os_watchers(wake: WakeProxy) {
    os::start_os_watchers(wake);
}

/// Starts recording the OS changes of `take_os_changes` and the size loop of `is_in_size_move` from the messages of `window`.
pub fn watch_window_messages(window: RawWindowHandle) {
    os::watch_window_messages(window);
}

pub fn take_os_changes() -> OsChanges {
    let changes = OS_CHANGES.swap(0, Ordering::Relaxed);
    OsChanges {
        has_environment: changes & CHANGE_ENVIRONMENT != 0,
        has_clock: changes & CHANGE_CLOCK != 0,
    }
}

pub fn is_in_size_move() -> bool {
    IS_IN_SIZE_MOVE.load(Ordering::Relaxed)
}

/// Arms the timer that wakes the event loop after `delay` in the size loop of Windows, and returns false when no timer
/// runs. A timer that is armed already stays as it is.
pub fn arm_size_move_timer(window: RawWindowHandle, delay: Duration) -> bool {
    match window {
        RawWindowHandle::Win32(handle) => os::arm_size_move_timer(handle.hwnd.get(), delay),
        _ => false,
    }
}

pub fn cancel_size_move_timer(window: RawWindowHandle) {
    if let RawWindowHandle::Win32(handle) = window {
        os::cancel_size_move_timer(handle.hwnd.get());
    }
}

/// Gives `window` the taskbar id of `app`, with the command that opens the app again from a pinned button and `name`
/// beside it. Linux takes the id when the window opens, in `add_window_icons`.
pub fn set_taskbar_app(window: RawWindowHandle, app: &TaskbarApp, name: &str) {
    if let RawWindowHandle::Win32(handle) = window {
        os::set_taskbar_app(handle.hwnd.get(), app, name);
    }
}

#[cfg(feature = "e2e-test")]
pub fn read_taskbar_app_id(window: RawWindowHandle) -> Option<String> {
    match window {
        RawWindowHandle::Win32(handle) => os::read_taskbar_app_id(handle.hwnd.get()),
        _ => None,
    }
}

#[cfg(feature = "e2e-test")]
pub fn read_taskbar_relaunch_command(window: RawWindowHandle) -> Option<String> {
    match window {
        RawWindowHandle::Win32(handle) => os::read_taskbar_relaunch_command(handle.hwnd.get()),
        _ => None,
    }
}

pub fn set_transitions_disabled(window: RawWindowHandle, disabled: bool) {
    if let RawWindowHandle::Win32(handle) = window {
        os::set_transitions_disabled(handle.hwnd.get(), disabled);
    }
}

pub fn set_cloaked(window: RawWindowHandle, cloaked: bool) {
    if let RawWindowHandle::Win32(handle) = window {
        os::set_cloaked(handle.hwnd.get(), cloaked);
    }
}

pub fn wait_for_composition() {
    os::wait_for_composition();
}

pub fn read_cursor_position(window: RawWindowHandle) -> Option<PhysicalPosition<f64>> {
    let [x, y] = os::read_cursor_position(window)?;
    Some(PhysicalPosition::new(x.into(), y.into()))
}

pub fn request_activation_token(window: &Window) -> bool {
    os::request_activation_token(window)
}

/// Fails with the package to install when a library that winit loads at the start of the chosen display server is
/// missing, since winit panics on it.
pub fn check_display_libraries() -> Result<(), String> {
    os::check_display_libraries()
}

#[cfg(windows)]
mod os {
    use std::ffi::c_void;
    use std::path::Path;
    use std::ptr;
    use std::sync::OnceLock;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::time::Duration;

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, WPARAM};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_CLOAK, DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::UI::Shell::PropertiesSystem::SHGetPropertyStoreForWindow;
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, GetSystemMetrics, KillTimer, PBT_APMRESUMEAUTOMATIC, PBT_APMRESUMESUSPEND, SM_CXSMICON,
        SPI_GETCLIENTAREAANIMATION, SPI_GETWHEELSCROLLLINES, SetTimer, SystemParametersInfoW, WM_DESTROY,
        WM_ENTERSIZEMOVE, WM_EXITSIZEMOVE, WM_NCDESTROY, WM_POWERBROADCAST, WM_SETTINGCHANGE, WM_TIMECHANGE, WM_TIMER,
    };
    use windows_sys::core::{BOOL, GUID, HRESULT};
    use winit::dpi::PhysicalSize;
    use winit::platform::windows::{IconExtWindows, WindowAttributesExtWindows};
    use winit::raw_window_handle::RawWindowHandle;
    use winit::window::{Icon, Window, WindowAttributes};

    use super::{CHANGE_CLOCK, CHANGE_ENVIRONMENT, IS_IN_SIZE_MOVE, OS_CHANGES};
    use crate::crash_report::ignore_poison;
    use crate::net::WakeProxy;
    use crate::os::install::read_exe_path;
    use crate::scroll::{DEFAULT_WHEEL_LINES, ScrollPreferences, WheelStep};
    use crate::view::TaskbarApp;

    // @PERF A resize draws inside the size message, because request_redraw is a WM_PAINT that waits for an empty queue and
    // the DWM stretches the previous frame until then
    pub const DRAWS_IN_RESIZE: bool = true;
    pub const CLOAKS_FIRST_SHOW: bool = true;
    const WHEEL_PAGESCROLL: u32 = u32::MAX;
    const APP_ICON_GROUP: u16 = 1;
    const SIZE_MOVE_TIMER_ID: usize = 1;
    static IS_SIZE_MOVE_TIMER_ARMED: AtomicBool = AtomicBool::new(false);
    static SIZE_MOVE_WAKE: OnceLock<WakeProxy> = OnceLock::new();
    const MESSAGES_SUBCLASS_ID: usize = 1;
    const IID_PROPERTY_STORE: GUID = GUID::from_u128(0x886D8EEB_8CF2_4446_8D02_CDBA1DBDCF99);
    const APP_USER_MODEL_KEYS: GUID = GUID::from_u128(0x9F4C2855_9F79_4B39_A8D0_E1D42DE1D5F3);
    const RELAUNCH_COMMAND_KEY: u32 = 2;
    const RELAUNCH_NAME_KEY: u32 = 4;
    const APP_ID_KEY: u32 = 5;
    const VALUE_EMPTY: u16 = 0;
    const VALUE_TEXT: u16 = 31;
    static HAS_TASKBAR_APP: AtomicBool = AtomicBool::new(false);

    // The property store of a window and its key and value, which windows-sys 0.61 leaves out, as far as this file uses
    // them
    #[repr(C)]
    struct PropertyKey {
        format_id: GUID,
        id: u32,
    }

    #[repr(C)]
    struct PropertyValue {
        kind: u16,
        reserved: [u16; 3],
        text: *mut u16,
        rest: usize,
    }

    #[rustfmt::skip]
    #[repr(C)]
    struct PropertyStoreVtbl {
        query_interface : usize,
        add_ref         : usize,
        release         : unsafe extern "system" fn(*mut c_void) -> u32,
        get_count       : usize,
        get_at          : usize,
        get_value       : unsafe extern "system" fn(*mut c_void, *const PropertyKey, *mut PropertyValue) -> HRESULT,
        set_value       : unsafe extern "system" fn(*mut c_void, *const PropertyKey, *const PropertyValue) -> HRESULT,
    }

    // Animation effects turned off in the settings of Windows turn the glide off, and a setting of 0 lines
    // scrolls one, because a wheel that moves nothing looks broken
    pub fn read_scroll_preferences() -> ScrollPreferences {
        let mut is_animated = BOOL::from(true);
        let mut wheel_lines = DEFAULT_WHEEL_LINES;
        // @SAFETY Each action writes one BOOL or one u32 into the local it points at
        let (has_animation, has_wheel_lines) = unsafe {
            (
                SystemParametersInfoW(SPI_GETCLIENTAREAANIMATION, 0, (&raw mut is_animated).cast(), 0) != 0,
                SystemParametersInfoW(SPI_GETWHEELSCROLLLINES, 0, (&raw mut wheel_lines).cast(), 0) != 0,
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

    // Windows takes the taskbar id on the window once it exists, in `set_taskbar_app`
    pub fn add_window_icons(attributes: WindowAttributes, _app_id: Option<&str>) -> Result<WindowAttributes, String> {
        let load = |size| {
            Icon::from_resource(APP_ICON_GROUP, size).map_err(|error| format!("cannot load the window icon: {error}"))
        };
        // @SAFETY GetSystemMetrics takes no pointers and only reads one system value
        let small_side = unsafe { GetSystemMetrics(SM_CXSMICON) } as u32;
        let small = load(Some(PhysicalSize::new(small_side, small_side)))?;
        let big = load(None)?;
        Ok(attributes.with_window_icon(Some(small)).with_taskbar_icon(Some(big)))
    }

    // The timer of the size loop wakes the event loop through the same proxy as the workers
    pub(super) fn start_os_watchers(wake: WakeProxy) {
        let _ = SIZE_MOVE_WAKE.set(wake);
    }

    // @WORKAROUND The msg hook of winit 0.30.13 sees posted messages only, and Windows sends a change of the settings, a
    // set clock, a resume and the start and end of the size loop to the window procedure with SendMessage, so the window
    // takes a subclass. A sent message wakes the wait of the loop of winit, and the AboutToWait after it takes the change.
    // Remove once winit hands those messages over
    pub(super) fn watch_window_messages(window: RawWindowHandle) {
        let RawWindowHandle::Win32(handle) = window else {
            return;
        };
        // @SAFETY The HWND belongs to a live window of this thread, and the subclass takes itself off at WM_NCDESTROY
        unsafe {
            SetWindowSubclass(
                handle.hwnd.get() as HWND,
                Some(record_window_message),
                MESSAGES_SUBCLASS_ID,
                0,
            );
        }
    }

    // @WORKAROUND winit 0.30.13 gives no timed wake while Windows runs the modal loop of a resize, so a window timer ends a
    // redraw held there. Windows rounds the delay up to 10 ms and to the tick of its timers.
    // Remove once winit honors WaitUntil in that loop
    pub(super) fn arm_size_move_timer(hwnd: isize, delay: Duration) -> bool {
        if IS_SIZE_MOVE_TIMER_ARMED.load(Ordering::Relaxed) {
            return true;
        }
        let delay_ms = u32::try_from(delay.as_nanos().div_ceil(1_000_000))
            .unwrap_or(u32::MAX)
            .max(1);
        // @SAFETY The HWND belongs to a live window of this thread, and a timer without a callback posts WM_TIMER to it
        let is_armed = unsafe { SetTimer(hwnd as HWND, SIZE_MOVE_TIMER_ID, delay_ms, None) } != 0;
        IS_SIZE_MOVE_TIMER_ARMED.store(is_armed, Ordering::Relaxed);
        is_armed
    }

    pub(super) fn cancel_size_move_timer(hwnd: isize) {
        if IS_SIZE_MOVE_TIMER_ARMED.swap(false, Ordering::Relaxed) {
            // @SAFETY The HWND belongs to a live window of this thread, and KillTimer of a timer that already ran is harmless
            unsafe {
                KillTimer(hwnd as HWND, SIZE_MOVE_TIMER_ID);
            }
        }
    }

    // The command and the name of the pinned button go before the id, which regroups the button. A bundle refuses an
    // address, so its command holds the exe by itself
    pub(super) fn set_taskbar_app(hwnd: isize, app: &TaskbarApp, name: &str) {
        let exe = read_exe_path().unwrap_or(Path::new(""));
        let command = match &app.relaunch_address {
            Some(address) => format!("\"{}\" --app -- \"{address}\"", exe.display()),
            None => format!("\"{}\"", exe.display()),
        };
        let values = [
            (RELAUNCH_COMMAND_KEY, Some(command.as_str())),
            (RELAUNCH_NAME_KEY, Some(name)),
            (APP_ID_KEY, Some(app.id.as_str())),
        ];
        HAS_TASKBAR_APP.store(write_app_properties(hwnd, values), Ordering::Relaxed);
    }

    #[cfg(feature = "e2e-test")]
    pub(super) fn read_taskbar_app_id(hwnd: isize) -> Option<String> {
        read_taskbar_property(hwnd, APP_ID_KEY)
    }

    #[cfg(feature = "e2e-test")]
    pub(super) fn read_taskbar_relaunch_command(hwnd: isize) -> Option<String> {
        read_taskbar_property(hwnd, RELAUNCH_COMMAND_KEY)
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

    pub(super) fn set_cloaked(hwnd: isize, cloaked: bool) {
        let value = BOOL::from(cloaked);
        // @SAFETY The HWND belongs to a live window of this thread and the attribute reads exactly one BOOL from a local
        unsafe {
            DwmSetWindowAttribute(
                hwnd as _,
                DWMWA_CLOAK as u32,
                (&raw const value).cast(),
                size_of::<BOOL>() as u32,
            );
        }
    }

    pub(super) fn wait_for_composition() {
        // @SAFETY DwmFlush takes no arguments
        unsafe {
            DwmFlush();
        }
    }

    pub(super) fn read_cursor_position(window: RawWindowHandle) -> Option<[i32; 2]> {
        let RawWindowHandle::Win32(handle) = window else {
            return None;
        };
        let mut point = POINT::default();
        // @SAFETY Both calls write one POINT into a local, and the HWND belongs to a live window of this thread
        let read = unsafe { GetCursorPos(&mut point) != 0 && ScreenToClient(handle.hwnd.get() as _, &mut point) != 0 };
        read.then_some([point.x, point.y])
    }

    // A handler on Windows raises its window by itself
    pub(super) fn request_activation_token(_window: &Window) -> bool {
        false
    }

    pub(super) fn check_display_libraries() -> Result<(), String> {
        Ok(())
    }

    unsafe extern "system" fn record_window_message(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        subclass_id: usize,
        _data: usize,
    ) -> LRESULT {
        let is_resume = matches!(wparam as u32, PBT_APMRESUMEAUTOMATIC | PBT_APMRESUMESUSPEND);
        let change = match message {
            WM_SETTINGCHANGE => CHANGE_ENVIRONMENT,
            WM_TIMECHANGE => CHANGE_ENVIRONMENT | CHANGE_CLOCK,
            WM_POWERBROADCAST if is_resume => CHANGE_ENVIRONMENT | CHANGE_CLOCK,
            _ => 0,
        };
        if change != 0 {
            OS_CHANGES.fetch_or(change, Ordering::Relaxed);
        }
        if matches!(message, WM_ENTERSIZEMOVE | WM_EXITSIZEMOVE) {
            IS_IN_SIZE_MOVE.store(message == WM_ENTERSIZEMOVE, Ordering::Relaxed);
        }
        // The shell frees the properties of the taskbar only when the window clears them before it goes
        if message == WM_DESTROY && HAS_TASKBAR_APP.swap(false, Ordering::Relaxed) {
            let values = [
                (RELAUNCH_COMMAND_KEY, None),
                (RELAUNCH_NAME_KEY, None),
                (APP_ID_KEY, None),
            ];
            write_app_properties(hwnd as isize, values);
        }
        let is_size_move_timer = message == WM_TIMER && wparam == SIZE_MOVE_TIMER_ID;
        if is_size_move_timer || matches!(message, WM_EXITSIZEMOVE | WM_NCDESTROY) {
            cancel_size_move_timer(hwnd as isize);
        }
        if is_size_move_timer
            && let Some(wake) = SIZE_MOVE_WAKE.get()
            && let Some(proxy) = &*ignore_poison(wake.lock())
        {
            let _ = proxy.send_event(());
        }
        // @SAFETY Windows calls the subclass with a live HWND and the message it passes on unchanged
        unsafe {
            if message == WM_NCDESTROY {
                RemoveWindowSubclass(hwnd, Some(record_window_message), subclass_id);
            }
            DefSubclassProc(hwnd, message, wparam, lparam)
        }
    }

    // Writes each text, or clears the value of `None`, on the property store of the window, and returns whether the
    // store opened. A window whose store does not open stays in the group of nak
    fn write_app_properties(hwnd: isize, values: [(u32, Option<&str>); 3]) -> bool {
        let Some(store) = open_property_store(hwnd) else {
            return false;
        };
        // @SAFETY An IPropertyStore starts with the pointer to its table of methods, in the order of PropertyStoreVtbl
        let methods = unsafe { &**(store as *mut *const PropertyStoreVtbl) };
        for (id, text) in values {
            let mut wide: Option<Vec<u16>> = text.map(|text| text.encode_utf16().chain([0]).collect());
            let value = PropertyValue {
                kind: if wide.is_some() { VALUE_TEXT } else { VALUE_EMPTY },
                reserved: [0; 3],
                text: wide.as_mut().map_or(ptr::null_mut(), |wide| wide.as_mut_ptr()),
                rest: 0,
            };
            let key = PropertyKey {
                format_id: APP_USER_MODEL_KEYS,
                id,
            };
            // @SAFETY The store is alive, and the key and the value with its text outlive the call, which copies them
            unsafe { (methods.set_value)(store, &key, &value) };
        }
        // @SAFETY SHGetPropertyStoreForWindow gave one reference, released once here
        unsafe { (methods.release)(store) };
        true
    }

    #[cfg(feature = "e2e-test")]
    fn read_taskbar_property(hwnd: isize, id: u32) -> Option<String> {
        use windows_sys::Win32::System::Com::CoTaskMemFree;

        let store = open_property_store(hwnd)?;
        // @SAFETY An IPropertyStore starts with the pointer to its table of methods, in the order of PropertyStoreVtbl
        let methods = unsafe { &**(store as *mut *const PropertyStoreVtbl) };
        let key = PropertyKey {
            format_id: APP_USER_MODEL_KEYS,
            id,
        };
        let mut value = PropertyValue {
            kind: VALUE_EMPTY,
            reserved: [0; 3],
            text: ptr::null_mut(),
            rest: 0,
        };
        // @SAFETY The store is alive, the key outlives the call, and the call writes one value that this function owns
        unsafe { (methods.get_value)(store, &key, &mut value) };
        let text = (value.kind == VALUE_TEXT && !value.text.is_null()).then(|| {
            // @SAFETY A value of text points to a NUL terminated UTF 16 string that the store allocated
            let len = (0..).take_while(|&at| unsafe { *value.text.add(at) } != 0).count();
            // @SAFETY The string holds `len` units before its NUL
            let text = String::from_utf16_lossy(unsafe { std::slice::from_raw_parts(value.text, len) });
            // @SAFETY The store allocated the string with the task allocator, and this is its one release
            unsafe { CoTaskMemFree(value.text.cast()) };
            text
        });
        // @SAFETY SHGetPropertyStoreForWindow gave one reference, released once here
        unsafe { (methods.release)(store) };
        text
    }

    fn open_property_store(hwnd: isize) -> Option<*mut c_void> {
        let mut store: *mut c_void = ptr::null_mut();
        // @SAFETY The HWND belongs to a live window of this thread, the identifier outlives the call, and the call writes
        // one pointer to store
        let opened = unsafe { SHGetPropertyStoreForWindow(hwnd as HWND, &IID_PROPERTY_STORE, &mut store) };
        (opened >= 0 && !store.is_null()).then_some(store)
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::env;
    use std::ffi::CStr;
    use std::io;
    use std::ptr;
    use std::sync::Arc;
    use std::sync::atomic::Ordering;
    use std::thread;

    use winit::platform::startup_notify::WindowExtStartupNotify;
    use winit::platform::wayland::WindowAttributesExtWayland;
    use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};
    use winit::window::{Icon, Window, WindowAttributes};
    use x11rb::protocol::xproto::ConnectionExt;

    use super::{CHANGE_CLOCK, CHANGE_ENVIRONMENT, OS_CHANGES};
    use crate::crash_report::ignore_poison;
    use crate::net::WakeProxy;
    use crate::os::portal;
    use crate::scroll::ScrollPreferences;
    use crate::view::TaskbarApp;

    // A resize asks for a frame, so the frame of a Wayland window waits for the frame callback of the compositor
    pub const DRAWS_IN_RESIZE: bool = false;
    pub const CLOAKS_FIRST_SHOW: bool = false;
    const WINDOW_ICON_SIZE: u32 = 48;
    const WINDOW_ICON_RGBA: &[u8] = include_bytes!("../../assets/nak-48.rgba");
    const APP_ID: &str = "nak";
    const CLOCK_WATCH_SECONDS: libc::time_t = 365 * 24 * 60 * 60;
    const XKBCOMMON: DisplayLibrary = DisplayLibrary {
        file: c"libxkbcommon.so.0",
        debian: "libxkbcommon0",
        other: "libxkbcommon",
    };
    const XKBCOMMON_X11: DisplayLibrary = DisplayLibrary {
        file: c"libxkbcommon-x11.so.0",
        debian: "libxkbcommon-x11-0",
        other: "libxkbcommon-x11",
    };

    /// A library that winit opens with dlopen and panics without, and its package on Debian and on Fedora and Arch.
    struct DisplayLibrary {
        file: &'static CStr,
        debian: &'static str,
        other: &'static str,
    }

    // Linux has no setting of the glide that every desktop shares, so the glide is on as on Windows until the setting of
    // nak turns it off
    pub fn read_scroll_preferences() -> ScrollPreferences {
        ScrollPreferences {
            is_smooth: true,
            ..ScrollPreferences::default()
        }
    }

    pub fn add_window_icons(attributes: WindowAttributes, app_id: Option<&str>) -> Result<WindowAttributes, String> {
        let icon = Icon::from_rgba(WINDOW_ICON_RGBA.to_vec(), WINDOW_ICON_SIZE, WINDOW_ICON_SIZE)
            .map_err(|error| format!("invalid window icon: {error}"))?;
        let app_id = app_id.unwrap_or(APP_ID);
        Ok(attributes.with_window_icon(Some(icon)).with_name(app_id, app_id))
    }

    // A timer of CLOCK_REALTIME with TFD_TIMER_CANCEL_ON_SET ends its read with ECANCELED when the clock is set and when
    // the computer resumes, and never for a change of /etc/localtime or of the season, which move no clock. The display
    // preferences come from the Settings portal on a second thread started before the Vulkan worker spawns, so its
    // environment read stays single-threaded and its first reply can arrive before frame 0
    pub(super) fn start_os_watchers(wake: WakeProxy) {
        let settings_wake = Arc::clone(&wake);
        let _ = thread::Builder::new()
            .name("nak-clock".to_owned())
            .spawn(move || watch_clock(&wake));
        if let Some(bus_path) = portal::find_session_bus() {
            // @SAFETY getuid takes no arguments and always succeeds
            let uid = unsafe { libc::getuid() };
            let _ = thread::Builder::new().name("nak-portal".to_owned()).spawn(move || {
                portal::watch_settings(&bus_path, uid, || record_change(CHANGE_ENVIRONMENT, &settings_wake))
            });
        }
    }

    pub(super) fn watch_window_messages(_window: RawWindowHandle) {}

    pub(super) fn arm_size_move_timer(_hwnd: isize, _delay: std::time::Duration) -> bool {
        false
    }

    pub(super) fn cancel_size_move_timer(_hwnd: isize) {}

    pub(super) fn set_taskbar_app(_hwnd: isize, _app: &TaskbarApp, _name: &str) {}

    #[cfg(feature = "e2e-test")]
    pub(super) fn read_taskbar_app_id(_hwnd: isize) -> Option<String> {
        None
    }

    #[cfg(feature = "e2e-test")]
    pub(super) fn read_taskbar_relaunch_command(_hwnd: isize) -> Option<String> {
        None
    }

    pub(super) fn set_transitions_disabled(_hwnd: isize, _disabled: bool) {}

    pub(super) fn set_cloaked(_hwnd: isize, _cloaked: bool) {}

    pub(super) fn wait_for_composition() {}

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

    // @WORKAROUND On X11 winit 0.30.13 grants the request and announces a startup on the root window, which a browser
    // that already runs does not end, so the launch cursor of the desktop would spin for about 15 seconds. Only a
    // Wayland window asks. Remove once winit gives a token without that announcement
    pub(super) fn request_activation_token(window: &Window) -> bool {
        let is_wayland =
            (window.window_handle()).is_ok_and(|handle| matches!(handle.as_raw(), RawWindowHandle::Wayland(_)));
        is_wayland && window.request_activation_token().is_ok()
    }

    // @WORKAROUND winit 0.30.13 panics at the start without libxkbcommon, and on X11 without libxkbcommon-x11, so nak looks
    // for them first. winit picks Wayland when WAYLAND_DISPLAY or WAYLAND_SOCKET holds a value, and X11 when DISPLAY does.
    // Remove once winit returns an error for a missing library.
    // Breaks if winit opens another library or picks by another rule, which brings the panic back
    pub(super) fn check_display_libraries() -> Result<(), String> {
        let is_set = |name: &str| env::var_os(name).is_some_and(|value| !value.is_empty());
        let is_x11 = !is_set("WAYLAND_DISPLAY") && !is_set("WAYLAND_SOCKET") && is_set("DISPLAY");
        let libraries: &[DisplayLibrary] = if is_x11 {
            &[XKBCOMMON, XKBCOMMON_X11]
        } else {
            &[XKBCOMMON]
        };
        check_libraries(libraries)
    }

    fn watch_clock(wake: &WakeProxy) {
        // @SAFETY timerfd_create takes no pointers
        let timer = unsafe { libc::timerfd_create(libc::CLOCK_REALTIME, libc::TFD_CLOEXEC) };
        if timer < 0 {
            return;
        }
        loop {
            let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
            let mut expirations = 0u64;
            // @SAFETY Each call reads or writes one value of the type it points at in a local, and the timer is open
            let read = unsafe {
                libc::clock_gettime(libc::CLOCK_REALTIME, &raw mut now);
                let far = libc::itimerspec {
                    it_interval: libc::timespec { tv_sec: 0, tv_nsec: 0 },
                    it_value: libc::timespec {
                        tv_sec: now.tv_sec.saturating_add(CLOCK_WATCH_SECONDS),
                        tv_nsec: 0,
                    },
                };
                let flags = libc::TFD_TIMER_ABSTIME | libc::TFD_TIMER_CANCEL_ON_SET;
                if libc::timerfd_settime(timer, flags, &raw const far, ptr::null_mut()) < 0 {
                    break;
                }
                libc::read(timer, (&raw mut expirations).cast(), size_of::<u64>())
            };
            let error = (read < 0).then(|| io::Error::last_os_error().raw_os_error());
            match error {
                Some(Some(libc::ECANCELED)) => record_change(CHANGE_ENVIRONMENT | CHANGE_CLOCK, wake),
                Some(Some(libc::EINTR)) | None => {}
                Some(_) => break,
            }
        }
        // @SAFETY The timer is open and nothing reads it past this point
        unsafe {
            libc::close(timer);
        }
    }

    fn record_change(changes: u8, wake: &WakeProxy) {
        OS_CHANGES.fetch_or(changes, Ordering::Relaxed);
        if let Some(proxy) = &*ignore_poison(wake.lock()) {
            let _ = proxy.send_event(());
        }
    }

    fn check_libraries(libraries: &[DisplayLibrary]) -> Result<(), String> {
        for library in libraries {
            // @SAFETY The name is a C string that lives for the program, and dlopen does not keep a pointer to it
            let handle = unsafe { libc::dlopen(library.file.as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
            if handle.is_null() {
                return Err(format!(
                    "cannot load {}, install the package {} (Debian, Ubuntu) or {} (Fedora, Arch)",
                    library.file.to_string_lossy(),
                    library.debian,
                    library.other
                ));
            }
            // @SAFETY The handle came from the dlopen above and is closed once
            unsafe {
                libc::dlclose(handle);
            }
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        #[test]
        fn a_missing_display_library_names_its_packages_and_a_present_one_passes() {
            let missing = DisplayLibrary {
                file: c"libnak-absent-display.so.0",
                debian: "nak-absent-deb",
                other: "nak-absent-rpm",
            };
            let error = check_libraries(&[missing]).expect_err("a library that is not installed fails the check");
            assert!(error.contains("libnak-absent-display.so.0"), "{error}");
            assert!(
                error.contains("nak-absent-deb") && error.contains("nak-absent-rpm"),
                "{error}"
            );
            let present = DisplayLibrary {
                file: c"libc.so.6",
                debian: "libc6",
                other: "glibc",
            };
            assert_eq!(check_libraries(&[present]), Ok(()));
        }
    }
}
