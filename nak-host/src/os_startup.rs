use std::env;
use std::time::Instant;

use winit::dpi::PhysicalPosition;
use winit::raw_window_handle::RawWindowHandle;

#[cfg(windows)]
pub use os::wait_for_composition;
pub use os::{read_clipboard, show_failure, write_clipboard};

#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("nak builds for Windows and Linux");

const IMPLICIT_LAYER_VARIABLES: [&str; 3] = [
    "VK_LOADER_LAYERS_DISABLE",
    "VK_LOADER_LAYERS_ENABLE",
    "ENABLE_VULKAN_RENDERDOC_CAPTURE",
];

pub struct StartupTimer {
    origin: Instant,
    origin_ms: f64,
    marks: Vec<StageMark>,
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
        }
    }

    pub fn split(&self) -> Self {
        Self {
            origin: self.origin,
            origin_ms: self.origin_ms,
            marks: Vec::new(),
        }
    }

    pub fn mark(&mut self, stage: &'static str) {
        let ms = self.origin_ms + self.origin.elapsed().as_secs_f64() * 1e3;
        self.marks.push(StageMark { stage, ms });
    }

    pub fn merge(&mut self, other: Self) {
        self.marks.extend(other.marks);
        self.marks.sort_by(|a, b| a.ms.total_cmp(&b.ms));
    }

    pub fn print(&self) {
        for mark in &self.marks {
            eprintln!("{}\t{:.2}", mark.stage, mark.ms);
        }
    }
}

pub(crate) unsafe fn prepare() {
    unsafe {
        os::prepare();
        disable_implicit_vulkan_layers();
    }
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
    use std::ptr;
    use std::slice;
    use std::thread;
    use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::Foundation::{FILETIME, GlobalFree, POINT};
    use windows_sys::Win32::Graphics::Dwm::{
        DWMWA_TRANSITIONS_FORCEDISABLED, DwmFlush, DwmSetWindowAttribute,
    };
    use windows_sys::Win32::Graphics::Gdi::ScreenToClient;
    use windows_sys::Win32::System::DataExchange::{
        CloseClipboard, EmptyClipboard, GetClipboardData, OpenClipboard, SetClipboardData,
    };
    use windows_sys::Win32::System::Memory::{
        GMEM_MOVEABLE, GlobalAlloc, GlobalLock, GlobalSize, GlobalUnlock,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, GetProcessTimes};
    use windows_sys::Win32::UI::WindowsAndMessaging::GetCursorPos;
    #[cfg(not(debug_assertions))]
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};
    use windows_sys::core::BOOL;
    use winit::raw_window_handle::RawWindowHandle;

    const CF_UNICODETEXT: u32 = 13;
    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    const FILETIME_TICKS_PER_MS: f64 = 10_000.0;
    const SHORTEST_COMPOSITION_WAIT: Duration = Duration::from_millis(1);

    #[cfg(not(debug_assertions))]
    pub fn show_failure(message: &str) {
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
    pub fn show_failure(_message: &str) {}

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

    pub fn wait_for_composition(frame_started: Instant, period: Duration) {
        let flush_started = Instant::now();
        // @SAFETY DwmFlush takes no arguments and only blocks the calling thread until the DWM composes the next frame
        let flushed = unsafe { DwmFlush() } >= 0;
        if !flushed || flush_started.elapsed() < SHORTEST_COMPOSITION_WAIT {
            thread::sleep(period.saturating_sub(frame_started.elapsed()));
        }
    }

    pub(super) unsafe fn prepare() {}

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
}

#[cfg(target_os = "linux")]
mod os {
    use std::collections::HashSet;
    use std::env;
    use std::fs;
    use std::os::fd::AsRawFd;
    use std::path::Path;

    use winit::raw_window_handle::RawWindowHandle;
    use x11rb::protocol::xproto::ConnectionExt;

    const FILE_TABLE_SLOTS: u64 = 1024;
    const VULKAN_DRIVERS_BY_KERNEL_DRIVER: [(&str, &[&str]); 6] = [
        ("*intel*", &["i915", "xe"]),
        ("*radeon*", &["amdgpu", "radeon"]),
        ("*nouveau*", &["nouveau"]),
        ("*virtio*", &["virtio_gpu"]),
        ("*gfxstream*", &["virtio_gpu"]),
        ("*nvidia*", &["nvidia"]),
    ];
    const LOADER_DRIVER_VARIABLES: [&str; 5] = [
        "VK_LOADER_DRIVERS_SELECT",
        "VK_LOADER_DRIVERS_DISABLE",
        "VK_DRIVER_FILES",
        "VK_ICD_FILENAMES",
        "VK_ADD_DRIVER_FILES",
    ];

    pub fn show_failure(_message: &str) {}

    pub fn write_clipboard(_text: &str) {}

    pub fn read_clipboard() -> Option<String> {
        None
    }

    pub(super) unsafe fn prepare() {
        grow_file_table();
        unsafe { disable_absent_vulkan_drivers() };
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
        // @PERF The start time in /proc/self/stat has CLK_TCK resolution, 10 ms on Debian, so the age at main is the CPU time charged to the process since fork, 0.2 to 0.5 ms above the wall time on a warm start
        if unsafe { libc::clock_gettime(libc::CLOCK_PROCESS_CPUTIME_ID, &mut now) } != 0 {
            return 0.0;
        }
        now.tv_sec as f64 * 1e3 + now.tv_nsec as f64 / 1e6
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

    unsafe fn disable_absent_vulkan_drivers() {
        if LOADER_DRIVER_VARIABLES
            .iter()
            .any(|variable| env::var_os(variable).is_some())
        {
            return;
        }
        let Some(kernel_drivers) = read_gpu_kernel_drivers() else {
            return;
        };
        let absent: Vec<&str> = VULKAN_DRIVERS_BY_KERNEL_DRIVER
            .iter()
            .filter(|(_, needed)| {
                !needed
                    .iter()
                    .any(|kernel_driver| kernel_drivers.contains(*kernel_driver))
            })
            .map(|(manifest, _)| *manifest)
            .collect();
        if !absent.is_empty() {
            unsafe { env::set_var("VK_LOADER_DRIVERS_DISABLE", absent.join(",")) };
        }
    }

    fn read_gpu_kernel_drivers() -> Option<HashSet<String>> {
        let mut kernel_drivers = HashSet::new();
        for entry in fs::read_dir("/sys/class/drm").ok()? {
            let entry = entry.ok()?;
            let name = entry.file_name();
            let is_device = ["card", "renderD"].iter().any(|prefix| {
                name.to_str()
                    .and_then(|name| name.strip_prefix(prefix))
                    .is_some_and(|number| {
                        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
                    })
            });
            if is_device {
                let driver = fs::read_link(entry.path().join("device/driver")).ok()?;
                kernel_drivers.insert(driver.file_name()?.to_str()?.to_owned());
            }
        }
        if Path::new("/sys/module/nvidia").exists() {
            kernel_drivers.insert("nvidia".to_owned());
        }
        kernel_drivers
            .iter()
            .all(|kernel_driver| {
                VULKAN_DRIVERS_BY_KERNEL_DRIVER
                    .iter()
                    .any(|(_, needed)| needed.contains(&kernel_driver.as_str()))
            })
            .then_some(kernel_drivers)
    }
}
