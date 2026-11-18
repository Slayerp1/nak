//! Host operating system boundary for process startup preparation, window compositor hooks, clipboard access, the scroll settings of the user, the folder of user data, the file manager, and the console of the parent shell.
//! Filters idle or absent Vulkan drivers and implicit layers before instance creation unless overridden by environment variables, raises the main thread above normal priority on Windows, tracks startup stage timings from process birth, reads the wheel and animation settings once at startup, and wraps native clipboard, cursor, compositor sync, the parent console for the text printed before exit, and release error dialogs.

use std::env;
use std::time::Instant;

use winit::dpi::PhysicalPosition;
use winit::raw_window_handle::RawWindowHandle;

#[cfg(windows)]
pub use os::wait_for_composition;
pub use os::{
    IS_SMOOTH_SCROLL_SETTABLE, find_data_home, open_in_shell, print_to_parent_console,
    read_clipboard, read_scroll_preferences, report_failure, restrict_dir_to_owner,
    restrict_file_to_owner, write_clipboard,
};

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("nak builds for Windows and Linux");

const IMPLICIT_LAYER_VARIABLES: [&str; 3] = [
    "VK_LOADER_LAYERS_DISABLE",
    "VK_LOADER_LAYERS_ENABLE",
    "ENABLE_VULKAN_RENDERDOC_CAPTURE",
];
const DRIVER_FILTER_VARIABLE: &str = "VK_LOADER_DRIVERS_DISABLE";
const LOADER_DRIVER_VARIABLES: [&str; 5] = [
    "VK_LOADER_DRIVERS_SELECT",
    DRIVER_FILTER_VARIABLE,
    "VK_DRIVER_FILES",
    "VK_ICD_FILENAMES",
    "VK_ADD_DRIVER_FILES",
];

pub struct StartupTimer {
    origin: Instant,
    origin_ms: f64,
    marks: Vec<StageMark>,
    calls: Vec<CallTime>,
}

impl StartupTimer {
    pub fn start() -> Self {
        let origin = Instant::now();
        let origin_ms = os::read_process_age_ms();
        Self {
            origin,
            origin_ms,
            marks: vec![StageMark {
                stage: "main",
                ms: origin_ms,
            }],
            calls: Vec::new(),
        }
    }

    pub fn split(&self) -> Self {
        Self {
            origin: self.origin,
            origin_ms: self.origin_ms,
            marks: Vec::new(),
            calls: Vec::new(),
        }
    }

    pub fn mark(&mut self, stage: &'static str) {
        let ms = self.read_ms();
        self.marks.push(StageMark { stage, ms });
    }

    pub fn time_call<T>(&mut self, call: &'static str, run: impl FnOnce() -> T) -> T {
        let started_ms = self.read_ms();
        let result = run();
        self.record_call(call, started_ms);
        result
    }

    pub fn read_ms(&self) -> f64 {
        self.origin_ms + self.origin.elapsed().as_secs_f64() * 1e3
    }

    pub fn record_call(&mut self, call: &'static str, started_ms: f64) {
        let ms = self.read_ms() - started_ms;
        self.calls.push(CallTime {
            call,
            started_ms,
            ms,
        });
    }

    pub fn merge(&mut self, other: Self) {
        self.marks.extend(other.marks);
        self.marks.sort_by(|a, b| a.ms.total_cmp(&b.ms));
        self.calls.extend(other.calls);
        self.calls
            .sort_by(|a, b| a.started_ms.total_cmp(&b.started_ms));
    }

    pub fn print(&self) {
        os::print_to_parent_console(|_| {
            for mark in &self.marks {
                eprintln!("{}\t{:.2}", mark.stage, mark.ms);
            }
            for call in &self.calls {
                eprintln!("time\t{}\t{:.2}", call.call, call.ms);
            }
        });
    }
}

pub(crate) unsafe fn prepare(is_display_filter_wanted: bool) -> bool {
    let is_driver_filter_allowed = LOADER_DRIVER_VARIABLES
        .iter()
        .all(|variable| env::var_os(variable).is_none());
    unsafe {
        os::prepare();
        let has_display_filter =
            is_driver_filter_allowed && os::disable_vulkan_drivers(is_display_filter_wanted);
        disable_implicit_vulkan_layers();
        has_display_filter
    }
}

pub(crate) unsafe fn remove_driver_filter() {
    unsafe { env::remove_var(DRIVER_FILTER_VARIABLE) };
}

pub fn set_transitions_disabled(window: RawWindowHandle, disabled: bool) {
    if let RawWindowHandle::Win32(handle) = window {
        os::set_transitions_disabled(handle.hwnd.get(), disabled);
    }
}

pub fn read_cursor_position(window: RawWindowHandle) -> Option<PhysicalPosition<f64>> {
    let [x, y] = os::read_cursor_position(window)?;
    Some(PhysicalPosition::new(x.into(), y.into()))
}

struct StageMark {
    stage: &'static str,
    ms: f64,
}

struct CallTime {
    call: &'static str,
    started_ms: f64,
    ms: f64,
}

unsafe fn disable_implicit_vulkan_layers() {
    if IMPLICIT_LAYER_VARIABLES
        .iter()
        .any(|variable| env::var_os(variable).is_some())
    {
        return;
    }
    // @PERF Overlay DLLs that load as implicit layers cost 2 to 6 ms in vkCreateInstance, and any of the three variables keeps them because a user who set one chose layers, RenderDoc included since it loads as an implicit layer
    unsafe { env::set_var("VK_LOADER_LAYERS_DISABLE", "~implicit~") };
}

#[cfg(windows)]
mod os {
    use std::env;
    use std::fs::{DirBuilder, OpenOptions};
    use std::io::{self, Write};
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::slice;
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::Foundation::{FILETIME, GlobalFree, INVALID_HANDLE_VALUE, POINT};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::{
        DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, EnumDisplayDevicesW, ScreenToClient,
    };
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, ENABLE_VIRTUAL_TERMINAL_PROCESSING, FreeConsole,
        GetConsoleMode, GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE,
        SetConsoleMode, SetStdHandle,
    };
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetProcessTimes, SetThreadPriority,
        THREAD_PRIORITY_ABOVE_NORMAL,
    };
    use windows_sys::Win32::UI::Shell::ShellExecuteW;
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        GetCursorPos, SPI_GETCLIENTAREAANIMATION, SPI_GETWHEELSCROLLLINES, SW_SHOWNORMAL,
        SystemParametersInfoW,
    };
    #[cfg(not(debug_assertions))]
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows_sys::core::BOOL;
    use winit::raw_window_handle::RawWindowHandle;

    use super::DRIVER_FILTER_VARIABLE;
    use crate::scroll::{DEFAULT_WHEEL_LINES, ScrollPreferences, WheelStep};

    pub const IS_SMOOTH_SCROLL_SETTABLE: bool = true;
    const DATA_HOME_VARIABLE: &str = "LOCALAPPDATA";
    const SHELL_OPEN_OPERATION: &str = "open";
    const SHELL_EXECUTE_ERROR_LIMIT: usize = 32;
    const CONSOLE_OUTPUT: &str = "CONOUT$";
    const PRINTED_STREAMS: [STD_HANDLE; 2] = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    const CF_UNICODETEXT: u32 = 13;
    const WHEEL_PAGESCROLL: u32 = u32::MAX;
    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    const FILETIME_TICKS_PER_MS: f64 = 10_000.0;
    const SHORTEST_COMPOSITION_WAIT: Duration = Duration::from_millis(1);
    const VULKAN_DRIVERS_BY_VENDOR: [(&str, u16); 3] =
        [("*amd*", 0x1002), ("nv-vk*", 0x10DE), ("igvk*", 0x8086)];
    const PCI_VENDOR_PREFIX: &str = "PCI\\VEN_";
    const VENDOR_DIGITS: usize = 4;

    pub fn report_failure(message: &str, print: impl FnOnce(bool)) {
        if !attach_and_print(print) {
            show_failure(message);
        }
    }

    pub fn print_to_parent_console(print: impl FnOnce(bool)) {
        attach_and_print(print);
    }

    pub fn write_clipboard(text: &str) {
        let utf16: Vec<u16> = text.encode_utf16().chain([0]).collect();
        // @SAFETY GlobalLock returns a writable pointer to the utf16 length allocated by GlobalAlloc or null, and SetClipboardData owns the memory once it succeeds
        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return;
            }
            EmptyClipboard();
            let memory = GlobalAlloc(GMEM_MOVEABLE, utf16.len() * size_of::<u16>());
            let target = GlobalLock(memory).cast::<u16>();
            if target.is_null() {
                GlobalFree(memory);
            } else {
                ptr::copy_nonoverlapping(utf16.as_ptr(), target, utf16.len());
                GlobalUnlock(memory);
                if SetClipboardData(CF_UNICODETEXT, memory).is_null() {
                    GlobalFree(memory);
                }
            }
            CloseClipboard();
        }
    }

    pub fn read_clipboard() -> Option<String> {
        // @SAFETY GetClipboardData returns memory that stays valid while the clipboard is open, and GlobalSize bounds the UTF 16 units GlobalLock points at
        unsafe {
            if OpenClipboard(ptr::null_mut()) == 0 {
                return None;
            }
            let memory = GetClipboardData(CF_UNICODETEXT);
            let source = GlobalLock(memory).cast::<u16>();
            let text = (!source.is_null()).then(|| {
                let units = slice::from_raw_parts(source, GlobalSize(memory) / size_of::<u16>());
                let len = units
                    .iter()
                    .position(|&unit| unit == 0)
                    .unwrap_or(units.len());
                let text = String::from_utf16_lossy(&units[..len]);
                GlobalUnlock(memory);
                text
            });
            CloseClipboard();
            text
        }
    }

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

    pub fn find_data_home() -> Result<PathBuf, String> {
        env::var_os(DATA_HOME_VARIABLE)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| format!("{DATA_HOME_VARIABLE} is not set"))
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder
    }

    pub fn open_in_shell(path: &Path) -> Result<(), String> {
        let operation: Vec<u16> = SHELL_OPEN_OPERATION.encode_utf16().chain([0]).collect();
        let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // @SAFETY Both strings end in a null and outlive the call, and the window, the parameters and the directory may be null
        let instance = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if instance as usize > SHELL_EXECUTE_ERROR_LIMIT {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        Err(format!("cannot open {}: {error}", path.display()))
    }

    pub fn wait_for_composition(frame_started: Instant, period: Duration) {
        let flush_started = Instant::now();
        // @SAFETY DwmFlush takes no arguments and only blocks the calling thread until the DWM composes the next frame
        let flushed = unsafe { DwmFlush() } >= 0;
        if !flushed || flush_started.elapsed() < SHORTEST_COMPOSITION_WAIT {
            thread::sleep(period.saturating_sub(frame_started.elapsed()));
        }
    }

    // @PERF The main thread runs above normal priority, because at normal priority it waits whole scheduler quanta behind the busy threads of other programs, and the threads spawned later start at normal priority
    pub(super) unsafe fn prepare() {
        // @SAFETY GetCurrentThread returns a pseudo handle of this thread that needs no closing, and SetThreadPriority only changes its scheduling priority
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL) };
    }

    pub(super) unsafe fn disable_vulkan_drivers(is_display_filter_wanted: bool) -> bool {
        if !is_display_filter_wanted {
            return false;
        }
        let idle = find_idle_vulkan_drivers(&read_display_adapters());
        if idle.is_empty() {
            return false;
        }
        unsafe { env::set_var(DRIVER_FILTER_VARIABLE, idle.join(",")) };
        true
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

    pub(super) fn read_process_age_ms() -> f64 {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let read = unsafe {
            GetProcessTimes(
                GetCurrentProcess(),
                &mut creation,
                &mut exit,
                &mut kernel,
                &mut user,
            )
        };
        if read == 0 {
            return 0.0;
        }
        let created =
            (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        let since_epoch = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default();
        let now = UNIX_EPOCH_AS_FILETIME + (since_epoch.as_nanos() / 100) as u64;
        now.saturating_sub(created) as f64 / FILETIME_TICKS_PER_MS
    }

    // The release nak is a GUI program, so it joins the console of the shell that started it only for the text it prints right before it exits, because a console held while the window lives would close nak on Ctrl+C
    fn attach_and_print(print: impl FnOnce(bool)) -> bool {
        // @SAFETY GetStdHandle and GetFileType only read the standard handles of this process, and a failed AttachConsole leaves the process as it was
        let (originals, is_redirected, is_attached) = unsafe {
            let originals = PRINTED_STREAMS.map(|stream| GetStdHandle(stream));
            let is_redirected = originals.map(|handle| {
                !handle.is_null()
                    && handle != INVALID_HANDLE_VALUE
                    && GetFileType(handle) != FILE_TYPE_UNKNOWN
            });
            let is_attached = AttachConsole(ATTACH_PARENT_PROCESS) != 0;
            (originals, is_redirected, is_attached)
        };
        let console = OpenOptions::new()
            .read(true)
            .write(true)
            .open(CONSOLE_OUTPUT)
            .ok();
        let mut original_mode = None;
        let mut has_vt = true;
        if let Some(console) = &console {
            let handle = console.as_raw_handle();
            let mut mode = 0;
            // @SAFETY The CONOUT$ handle stays open until the standard handles point back at the originals, and the mode calls read and write one u32
            unsafe {
                for (stream, is_redirected) in PRINTED_STREAMS.into_iter().zip(is_redirected) {
                    if !is_redirected {
                        SetStdHandle(stream, handle);
                    }
                }
                has_vt = GetConsoleMode(handle, &mut mode) != 0
                    && (mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING != 0
                        || SetConsoleMode(handle, mode | ENABLE_VIRTUAL_TERMINAL_PROCESSING) != 0);
            }
            if has_vt && mode & ENABLE_VIRTUAL_TERMINAL_PROCESSING == 0 {
                original_mode = Some(mode);
            }
        }
        print(has_vt);
        let _ = io::stdout().flush();
        let _ = io::stderr().flush();
        // The console belongs to the parent shell, so its mode goes back, and the standard handles with it, before the console is freed
        if let Some(console) = console {
            // @SAFETY The CONOUT$ handle is still open, and the originals are the standard handles this process had on entry
            unsafe {
                if let Some(mode) = original_mode {
                    SetConsoleMode(console.as_raw_handle(), mode);
                }
                for (stream, original) in PRINTED_STREAMS.into_iter().zip(originals) {
                    SetStdHandle(stream, original);
                }
            }
        }
        if is_attached {
            unsafe { FreeConsole() };
        }
        let [_, is_error_redirected] = is_redirected;
        is_attached || is_error_redirected
    }

    #[cfg(not(debug_assertions))]
    fn show_failure(message: &str) {
        let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
        let caption: Vec<u16> = "nak".encode_utf16().chain([0]).collect();
        unsafe {
            MessageBoxW(
                ptr::null_mut(),
                text.as_ptr(),
                caption.as_ptr(),
                MB_OK | MB_ICONERROR,
            )
        };
    }

    #[cfg(debug_assertions)]
    fn show_failure(_message: &str) {}

    struct DisplayAdapter {
        vendor: Option<u16>,
        is_attached: bool,
    }

    fn read_display_adapters() -> Vec<DisplayAdapter> {
        let mut adapters = Vec::new();
        let mut device = DISPLAY_DEVICEW {
            cb: size_of::<DISPLAY_DEVICEW>() as u32,
            ..DISPLAY_DEVICEW::default()
        };
        // @SAFETY A null device name asks for the adapters, and each call writes one DISPLAY_DEVICEW whose cb holds its size
        while unsafe { EnumDisplayDevicesW(ptr::null(), adapters.len() as u32, &mut device, 0) }
            != 0
        {
            let id = &device.DeviceID;
            let len = id.iter().position(|&unit| unit == 0).unwrap_or(id.len());
            adapters.push(DisplayAdapter {
                vendor: parse_vendor(&String::from_utf16_lossy(&id[..len])),
                is_attached: device.StateFlags & DISPLAY_DEVICE_ATTACHED_TO_DESKTOP != 0,
            });
        }
        adapters
    }

    fn find_idle_vulkan_drivers(adapters: &[DisplayAdapter]) -> Vec<&'static str> {
        let is_attached = |vendor| {
            adapters
                .iter()
                .any(|adapter| adapter.vendor == Some(vendor) && adapter.is_attached)
        };
        if !VULKAN_DRIVERS_BY_VENDOR
            .iter()
            .any(|&(_, vendor)| is_attached(vendor))
        {
            return Vec::new();
        }
        VULKAN_DRIVERS_BY_VENDOR
            .iter()
            .filter(|&&(_, vendor)| !is_attached(vendor))
            .map(|&(manifest, _)| manifest)
            .collect()
    }

    fn parse_vendor(device_id: &str) -> Option<u16> {
        let prefix = device_id.get(..PCI_VENDOR_PREFIX.len())?;
        let digits =
            device_id.get(PCI_VENDOR_PREFIX.len()..PCI_VENDOR_PREFIX.len() + VENDOR_DIGITS)?;
        if !prefix.eq_ignore_ascii_case(PCI_VENDOR_PREFIX) {
            return None;
        }
        u16::from_str_radix(digits, 16).ok()
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const NVIDIA: u16 = 0x10DE;
        const AMD: u16 = 0x1002;
        const MICROSOFT: u16 = 0x1414;

        fn build_adapter(vendor: u16, is_attached: bool) -> DisplayAdapter {
            DisplayAdapter {
                vendor: Some(vendor),
                is_attached,
            }
        }

        #[test]
        fn the_drivers_of_vendors_without_a_display_are_disabled_when_another_vendor_drives_one() {
            let rtx_display = [build_adapter(NVIDIA, true), build_adapter(AMD, false)];
            assert_eq!(find_idle_vulkan_drivers(&rtx_display), ["*amd*", "igvk*"]);
            let motherboard_display = [build_adapter(NVIDIA, false), build_adapter(AMD, true)];
            assert_eq!(
                find_idle_vulkan_drivers(&motherboard_display),
                ["nv-vk*", "igvk*"]
            );
        }

        #[test]
        fn a_vendor_keeps_its_driver_while_any_of_its_cards_drives_a_display() {
            let apu_and_radeon = [build_adapter(AMD, false), build_adapter(AMD, true)];
            assert_eq!(
                find_idle_vulkan_drivers(&apu_and_radeon),
                ["nv-vk*", "igvk*"]
            );
            let two_displays = [build_adapter(NVIDIA, true), build_adapter(AMD, true)];
            assert_eq!(find_idle_vulkan_drivers(&two_displays), ["igvk*"]);
        }

        #[test]
        fn no_driver_is_disabled_when_only_an_unknown_adapter_drives_a_display() {
            let remote_desktop = [build_adapter(MICROSOFT, true), build_adapter(NVIDIA, false)];
            assert!(find_idle_vulkan_drivers(&remote_desktop).is_empty());
            let basic_display = [DisplayAdapter {
                vendor: None,
                is_attached: true,
            }];
            assert!(find_idle_vulkan_drivers(&basic_display).is_empty());
        }

        #[test]
        fn the_vendor_is_read_from_a_pci_device_id_in_either_case() {
            assert_eq!(
                parse_vendor("PCI\\VEN_10DE&DEV_2488&SUBSYS_00000000"),
                Some(NVIDIA)
            );
            assert_eq!(parse_vendor("pci\\ven_1002&dev_13c0"), Some(AMD));
            assert_eq!(parse_vendor("ROOT\\BasicDisplay"), None);
            assert_eq!(parse_vendor("PCI\\VEN_"), None);
        }
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::collections::HashMap;
    use std::env;
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::os::fd::AsRawFd;
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::Command;
    use std::sync::mpsc::{self, Receiver, Sender};
    use std::sync::{Arc, Mutex, OnceLock, PoisonError};
    use std::thread;
    use std::time::Duration;

    use winit::raw_window_handle::RawWindowHandle;
    use x11rb::connection::Connection;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::SELECTION_NOTIFY_EVENT;
    use x11rb::protocol::xproto::{
        Atom, AtomEnum, ConnectionExt, CreateWindowAux, EventMask, PropMode, SelectionNotifyEvent,
        SelectionRequestEvent, Window, WindowClass,
    };
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;
    use x11rb::{COPY_DEPTH_FROM_PARENT, COPY_FROM_PARENT, CURRENT_TIME};

    use super::DRIVER_FILTER_VARIABLE;
    use crate::scroll::ScrollPreferences;

    pub const IS_SMOOTH_SCROLL_SETTABLE: bool = false;
    const OWNER_FILE_MODE: u32 = 0o600;
    const OWNER_DIR_MODE: u32 = 0o700;
    const DATA_HOME_IN_HOME: &str = ".local/share";
    const FILE_OPENER: &str = "xdg-open";
    const CLIPBOARD_READ_TIMEOUT: Duration = Duration::from_secs(1);
    const WHOLE_PROPERTY_UNITS: u32 = u32::MAX / 4;
    const FILE_TABLE_SLOTS: u64 = 1024;
    const DRM_CLASS: &str = "/sys/class/drm";
    const VULKAN_DRIVERS_BY_KERNEL_DRIVER: [(&str, &[&str]); 6] = [
        ("*intel*", &["i915", "xe"]),
        ("*radeon*", &["amdgpu", "radeon"]),
        ("*nouveau*", &["nouveau"]),
        ("*virtio*", &["virtio_gpu"]),
        ("*gfxstream*", &["virtio_gpu"]),
        ("*nvidia*", &["nvidia"]),
    ];
    const SOFTWARE_VULKAN_DRIVER: &str = "*lvp*";
    const WRITEBACK_CONNECTOR: &str = "-Writeback-";
    const DISCONNECTED: &str = "disconnected";

    pub fn report_failure(_message: &str, print: impl FnOnce(bool)) {
        print(true);
    }

    pub fn print_to_parent_console(print: impl FnOnce(bool)) {
        print(true);
    }

    // The clipboard is the X11 CLIPBOARD selection, and on Wayland, Xwayland and the compositor pass it to and from Wayland windows
    pub fn write_clipboard(text: &str) {
        if let Some(clipboard) = Clipboard::get() {
            clipboard.write(text);
        }
    }

    pub fn read_clipboard() -> Option<String> {
        Clipboard::get()?.read()
    }

    // The glide stays off on Linux while its frames are paced on FIFO, the present path where Xwayland can freeze
    pub fn read_scroll_preferences() -> ScrollPreferences {
        ScrollPreferences::default()
    }

    pub fn find_data_home() -> Result<PathBuf, String> {
        let xdg_data_home = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        if let Some(dir) = xdg_data_home.filter(|dir| dir.is_absolute()) {
            return Ok(dir);
        }
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or("HOME is not set")?;
        Ok(home.join(DATA_HOME_IN_HOME))
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options.mode(OWNER_FILE_MODE)
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder.mode(OWNER_DIR_MODE)
    }

    pub fn open_in_shell(path: &Path) -> Result<(), String> {
        let mut opener = Command::new(FILE_OPENER)
            .arg(path)
            .spawn()
            .map_err(|error| {
                format!("cannot open {} with {FILE_OPENER}: {error}", path.display())
            })?;
        thread::spawn(move || opener.wait());
        Ok(())
    }

    pub(super) unsafe fn prepare() {
        grow_file_table();
    }

    pub(super) unsafe fn disable_vulkan_drivers(is_display_filter_wanted: bool) -> bool {
        let Some(connectors_by_kernel_driver) = read_gpu_kernel_drivers() else {
            return false;
        };
        let disabled =
            find_disabled_vulkan_drivers(&connectors_by_kernel_driver, is_display_filter_wanted);
        let manifests = [disabled.absent.as_slice(), disabled.idle.as_slice()].concat();
        if !manifests.is_empty() {
            unsafe { env::set_var(DRIVER_FILTER_VARIABLE, manifests.join(",")) };
        }
        !disabled.idle.is_empty()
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

    pub(super) fn read_process_age_ms() -> f64 {
        let mut now = libc::timespec {
            tv_sec: 0,
            tv_nsec: 0,
        };
        // The start time in /proc/self/stat has CLK_TCK resolution, 10 ms on Debian, so the age at main is the CPU time charged to the process since fork, 0.2 to 0.5 ms above the wall time on a warm start
        if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut now) } != 0 {
            return 0.0;
        }
        now.tv_sec as f64 * 1e3 + now.tv_nsec as f64 / 1e6
    }

    #[derive(Default)]
    struct Connectors {
        has_any: bool,
        has_active: bool,
    }

    impl Connectors {
        fn record(&mut self, is_active: bool) {
            self.has_any = true;
            self.has_active |= is_active;
        }

        fn are_idle(&self) -> bool {
            self.has_any && !self.has_active
        }
    }

    #[derive(Default)]
    struct DisabledDrivers {
        absent: Vec<&'static str>,
        idle: Vec<&'static str>,
    }

    struct Clipboard {
        connection: Arc<RustConnection>,
        window: Window,
        atoms: ClipboardAtoms,
        copied_text: Arc<Mutex<String>>,
        fetched_texts: Mutex<Receiver<Option<String>>>,
    }

    impl Clipboard {
        fn get() -> Option<&'static Self> {
            static CLIPBOARD: OnceLock<Option<Clipboard>> = OnceLock::new();
            CLIPBOARD.get_or_init(Self::connect).as_ref()
        }

        fn connect() -> Option<Self> {
            let (connection, screen) = x11rb::connect(None).ok()?;
            let root = connection.setup().roots[screen].root;
            let window = connection.generate_id().ok()?;
            connection
                .create_window(
                    COPY_DEPTH_FROM_PARENT,
                    window,
                    root,
                    0,
                    0,
                    1,
                    1,
                    0,
                    WindowClass::INPUT_ONLY,
                    COPY_FROM_PARENT,
                    &CreateWindowAux::new(),
                )
                .ok()?;
            let atoms = ClipboardAtoms::intern(&connection)?;
            let connection = Arc::new(connection);
            let copied_text = Arc::new(Mutex::new(String::new()));
            let (sender, receiver) = mpsc::channel();
            let served_connection = Arc::clone(&connection);
            let served_text = Arc::clone(&copied_text);
            thread::spawn(move || {
                serve_clipboard(&served_connection, window, atoms, &served_text, &sender);
            });
            Some(Self {
                connection,
                window,
                atoms,
                copied_text,
                fetched_texts: Mutex::new(receiver),
            })
        }

        fn write(&self, text: &str) {
            *self
                .copied_text
                .lock()
                .unwrap_or_else(PoisonError::into_inner) = text.to_owned();
            let _ = self.connection.set_selection_owner(
                self.window,
                self.atoms.clipboard,
                CURRENT_TIME,
            );
            let _ = self.connection.flush();
        }

        fn read(&self) -> Option<String> {
            let fetched_texts = self
                .fetched_texts
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            while fetched_texts.try_recv().is_ok() {}
            self.connection
                .convert_selection(
                    self.window,
                    self.atoms.clipboard,
                    self.atoms.utf8_string,
                    self.atoms.transfer_property,
                    CURRENT_TIME,
                )
                .ok()?;
            self.connection.flush().ok()?;
            fetched_texts.recv_timeout(CLIPBOARD_READ_TIMEOUT).ok()?
        }
    }

    #[derive(Clone, Copy)]
    struct ClipboardAtoms {
        clipboard: Atom,
        utf8_string: Atom,
        targets: Atom,
        transfer_property: Atom,
    }

    impl ClipboardAtoms {
        fn intern(connection: &RustConnection) -> Option<Self> {
            let intern = |name: &str| {
                let reply = connection.intern_atom(false, name.as_bytes()).ok()?;
                Some(reply.reply().ok()?.atom)
            };
            Some(Self {
                clipboard: intern("CLIPBOARD")?,
                utf8_string: intern("UTF8_STRING")?,
                targets: intern("TARGETS")?,
                transfer_property: intern("NAK_CLIPBOARD")?,
            })
        }
    }

    fn serve_clipboard(
        connection: &RustConnection,
        window: Window,
        atoms: ClipboardAtoms,
        copied_text: &Mutex<String>,
        fetched_texts: &Sender<Option<String>>,
    ) {
        while let Ok(event) = connection.wait_for_event() {
            match event {
                Event::SelectionRequest(request) => {
                    let copied_text = copied_text.lock().unwrap_or_else(PoisonError::into_inner);
                    answer_selection_request(connection, atoms, &request, &copied_text);
                }
                Event::SelectionNotify(_) => {
                    let _ = fetched_texts.send(read_fetched_text(connection, window, atoms));
                }
                _ => {}
            }
        }
    }

    fn answer_selection_request(
        connection: &RustConnection,
        atoms: ClipboardAtoms,
        request: &SelectionRequestEvent,
        copied_text: &str,
    ) {
        let (mode, requestor, property) = (PropMode::REPLACE, request.requestor, request.property);
        let is_stored = if request.target == atoms.targets {
            let targets = [atoms.targets, atoms.utf8_string];
            connection
                .change_property32(mode, requestor, property, AtomEnum::ATOM, &targets)
                .is_ok()
        } else if request.target == atoms.utf8_string {
            let text = copied_text.as_bytes();
            connection
                .change_property8(mode, requestor, property, atoms.utf8_string, text)
                .is_ok()
        } else {
            false
        };
        let notify = SelectionNotifyEvent {
            response_type: SELECTION_NOTIFY_EVENT,
            sequence: 0,
            time: request.time,
            requestor,
            selection: request.selection,
            target: request.target,
            property: if is_stored {
                property
            } else {
                AtomEnum::NONE.into()
            },
        };
        let _ = connection.send_event(false, requestor, EventMask::NO_EVENT, notify);
        let _ = connection.flush();
    }

    fn read_fetched_text(
        connection: &RustConnection,
        window: Window,
        atoms: ClipboardAtoms,
    ) -> Option<String> {
        let reply = connection
            .get_property(
                true,
                window,
                atoms.transfer_property,
                AtomEnum::ANY,
                0,
                WHOLE_PROPERTY_UNITS,
            )
            .ok()?
            .reply()
            .ok()?;
        if reply.type_ != atoms.utf8_string {
            return None;
        }
        String::from_utf8(reply.value).ok()
    }

    fn grow_file_table() {
        let Ok(null) = fs::File::open("/dev/null") else {
            return;
        };
        let mut limit = libc::rlimit {
            rlim_cur: 0,
            rlim_max: 0,
        };
        if unsafe { libc::getrlimit(libc::RLIMIT_NOFILE, &mut limit) } != 0 {
            return;
        }
        let highest = FILE_TABLE_SLOTS.min(limit.rlim_cur).saturating_sub(1) as libc::c_int;
        // @PERF Growing the file table to 1024 slots while main is the only thread spares the 36 ms expand_files RCU stall that hits when the Vulkan loader opens many files during vkCreateInstance
        unsafe {
            let copy = libc::fcntl(null.as_raw_fd(), libc::F_DUPFD_CLOEXEC, highest);
            if copy >= 0 {
                libc::close(copy);
            }
        }
    }

    fn find_disabled_vulkan_drivers(
        connectors_by_kernel_driver: &HashMap<String, Connectors>,
        is_display_filter_wanted: bool,
    ) -> DisabledDrivers {
        let is_display_filter_applied = is_display_filter_wanted
            && connectors_by_kernel_driver
                .values()
                .any(|connectors| !connectors.are_idle());
        let mut disabled = DisabledDrivers::default();
        for (manifest, needed) in VULKAN_DRIVERS_BY_KERNEL_DRIVER {
            let mut present = needed
                .iter()
                .filter_map(|kernel_driver| connectors_by_kernel_driver.get(*kernel_driver))
                .peekable();
            if present.peek().is_none() {
                disabled.absent.push(manifest);
            } else if is_display_filter_applied && present.all(Connectors::are_idle) {
                disabled.idle.push(manifest);
            }
        }
        if is_display_filter_applied {
            disabled.idle.push(SOFTWARE_VULKAN_DRIVER);
        }
        disabled
    }

    fn read_gpu_kernel_drivers() -> Option<HashMap<String, Connectors>> {
        let mut connectors_by_kernel_driver: HashMap<String, Connectors> = HashMap::new();
        for entry in fs::read_dir(DRM_CLASS).ok()? {
            let entry = entry.ok()?;
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if is_device_node(&name) {
                connectors_by_kernel_driver
                    .entry(read_kernel_driver(&entry.path())?)
                    .or_default();
            } else if let Some((card, _)) = name.split_once('-')
                && is_device_node(card)
                && !name.contains(WRITEBACK_CONNECTOR)
            {
                let kernel_driver = read_kernel_driver(&Path::new(DRM_CLASS).join(card))?;
                let status = fs::read_to_string(entry.path().join("status")).unwrap_or_default();
                connectors_by_kernel_driver
                    .entry(kernel_driver)
                    .or_default()
                    .record(status.trim() != DISCONNECTED);
            }
        }
        if Path::new("/sys/module/nvidia").exists() {
            connectors_by_kernel_driver
                .entry("nvidia".to_owned())
                .or_default();
        }
        connectors_by_kernel_driver
            .keys()
            .all(|kernel_driver| {
                VULKAN_DRIVERS_BY_KERNEL_DRIVER
                    .iter()
                    .any(|(_, needed)| needed.contains(&kernel_driver.as_str()))
            })
            .then_some(connectors_by_kernel_driver)
    }

    fn is_device_node(name: &str) -> bool {
        ["card", "renderD"].iter().any(|prefix| {
            name.strip_prefix(prefix).is_some_and(|number| {
                !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            })
        })
    }

    fn read_kernel_driver(device: &Path) -> Option<String> {
        let driver = fs::read_link(device.join("device/driver")).ok()?;
        Some(driver.file_name()?.to_str()?.to_owned())
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        const ACTIVE: Connectors = Connectors {
            has_any: true,
            has_active: true,
        };
        const IDLE: Connectors = Connectors {
            has_any: true,
            has_active: false,
        };
        const UNKNOWN: Connectors = Connectors {
            has_any: false,
            has_active: false,
        };
        const ABSENT_BESIDE_NVIDIA_AND_AMD: [&str; 4] =
            ["*intel*", "*nouveau*", "*virtio*", "*gfxstream*"];

        fn build_kernel_drivers<const N: usize>(
            kernel_drivers: [(&str, Connectors); N],
        ) -> HashMap<String, Connectors> {
            kernel_drivers
                .into_iter()
                .map(|(name, connectors)| (name.to_owned(), connectors))
                .collect()
        }

        #[test]
        fn the_card_without_a_display_loses_its_driver_and_lavapipe_goes_with_it() {
            let rtx_display = build_kernel_drivers([("nvidia", ACTIVE), ("amdgpu", IDLE)]);
            let disabled = find_disabled_vulkan_drivers(&rtx_display, true);
            assert_eq!(disabled.absent, ABSENT_BESIDE_NVIDIA_AND_AMD);
            assert_eq!(disabled.idle, ["*radeon*", "*lvp*"]);
            let motherboard_display = build_kernel_drivers([("nvidia", IDLE), ("amdgpu", ACTIVE)]);
            let disabled = find_disabled_vulkan_drivers(&motherboard_display, true);
            assert_eq!(disabled.idle, ["*nvidia*", "*lvp*"]);
        }

        #[test]
        fn a_kernel_driver_without_connectors_never_counts_as_idle() {
            let nvidia_without_modeset =
                build_kernel_drivers([("nvidia", UNKNOWN), ("amdgpu", ACTIVE)]);
            let disabled = find_disabled_vulkan_drivers(&nvidia_without_modeset, true);
            assert_eq!(disabled.idle, ["*lvp*"]);
        }

        #[test]
        fn only_absent_drivers_go_when_no_card_drives_a_display_or_a_gpu_is_named() {
            let lid_closed = build_kernel_drivers([("nvidia", IDLE), ("amdgpu", IDLE)]);
            let disabled = find_disabled_vulkan_drivers(&lid_closed, true);
            assert_eq!(disabled.absent, ABSENT_BESIDE_NVIDIA_AND_AMD);
            assert!(disabled.idle.is_empty());
            let rtx_display = build_kernel_drivers([("nvidia", ACTIVE), ("amdgpu", IDLE)]);
            let disabled = find_disabled_vulkan_drivers(&rtx_display, false);
            assert_eq!(disabled.absent, ABSENT_BESIDE_NVIDIA_AND_AMD);
            assert!(disabled.idle.is_empty());
        }

        #[test]
        fn a_virtual_machine_display_keeps_its_driver_and_drops_lavapipe() {
            let virtual_machine = build_kernel_drivers([("virtio_gpu", ACTIVE)]);
            let disabled = find_disabled_vulkan_drivers(&virtual_machine, true);
            assert_eq!(
                disabled.absent,
                ["*intel*", "*radeon*", "*nouveau*", "*nvidia*"]
            );
            assert_eq!(disabled.idle, ["*lvp*"]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::StartupTimer;

    // Catches the calls of the Vulkan worker printed after the calls the main thread made later
    #[test]
    fn a_merge_lists_the_calls_of_both_threads_in_the_order_they_started() {
        let mut main_timer = StartupTimer::start();
        let mut worker_timer = main_timer.split();
        assert_eq!(worker_timer.time_call("vkCreateDevice", || 7), 7);
        main_timer.time_call("surface", || ());
        main_timer.merge(worker_timer);
        let calls: Vec<_> = main_timer.calls.iter().map(|call| call.call).collect();
        assert_eq!(calls, ["vkCreateDevice", "surface"]);
    }
}
