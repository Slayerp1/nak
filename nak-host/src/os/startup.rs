//! Host operating system boundary for process startup and the console of the parent shell.
//! Filters idle Vulkan drivers and implicit layers, raises the main thread, and times the startup stages from process birth.

use std::env;
use std::ffi::OsString;
use std::path::Path;
use std::process::Command;
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

pub use os::{lower_thread_priority, open_log_stderr, print_to_parent_console, report_failure};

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
#[cfg(not(debug_assertions))]
const DEFAULT_DIALOG_CAPTION: &str = "nak";

static DIALOG_CAPTION: OnceLock<String> = OnceLock::new();
static OWNS_DRIVER_FILTER: AtomicBool = AtomicBool::new(false);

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
        self.calls.push(CallTime { call, started_ms, ms });
    }

    pub fn merge(&mut self, other: Self) {
        self.marks.extend(other.marks);
        self.marks.sort_by(|a, b| a.ms.total_cmp(&b.ms));
        self.calls.extend(other.calls);
        self.calls.sort_by(|a, b| a.started_ms.total_cmp(&b.started_ms));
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
    OWNS_DRIVER_FILTER.store(is_driver_filter_allowed, Ordering::Relaxed);
    unsafe {
        let has_display_filter = is_driver_filter_allowed && os::disable_vulkan_drivers(is_display_filter_wanted);
        disable_implicit_vulkan_layers();
        // @INVARIANT The environment writes come first because the Linux prepare can start the thread that asks rtkit
        os::prepare();
        has_display_filter
    }
}

pub(crate) unsafe fn remove_driver_filter() {
    unsafe { env::remove_var(DRIVER_FILTER_VARIABLE) };
}

/// Starts `exe` as an independent process, dropping any driver filter set by this process so the new run picks the
/// current display GPU.
pub(crate) fn start_nak(exe: &Path, args: &[OsString]) -> Result<(), String> {
    let mut command = Command::new(exe);
    command.args(args);
    if OWNS_DRIVER_FILTER.load(Ordering::Relaxed) {
        command.env_remove(DRIVER_FILTER_VARIABLE);
    }
    command
        .spawn()
        .map(drop)
        .map_err(|error| format!("cannot start {}: {error}", exe.display()))
}

/// Names the failure dialogs of the process after the app of a bundle, set once when the start of the bundle is known.
pub(crate) fn set_dialog_caption(caption: String) {
    let _ = DIALOG_CAPTION.set(caption);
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
    // @PERF Overlay DLLs that load as implicit layers cost 2 to 6 ms in vkCreateInstance, and any of the three variables
    // keeps them because a user who set one chose layers, RenderDoc included since it loads as an implicit layer
    unsafe { env::set_var("VK_LOADER_LAYERS_DISABLE", "~implicit~") };
}

#[cfg(not(debug_assertions))]
fn read_dialog_caption() -> &'static str {
    DIALOG_CAPTION.get().map_or(DEFAULT_DIALOG_CAPTION, String::as_str)
}

#[cfg(windows)]
mod os {
    use std::env;
    use std::fs::{File, OpenOptions};
    use std::io::{self, Write};
    use std::os::windows::io::{AsHandle, AsRawHandle};
    use std::ptr;
    use std::time::{SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::Foundation::{FILETIME, INVALID_HANDLE_VALUE};
    use windows_sys::Win32::Graphics::Gdi::{DISPLAY_DEVICE_ATTACHED_TO_DESKTOP, DISPLAY_DEVICEW, EnumDisplayDevicesW};
    use windows_sys::Win32::Storage::FileSystem::{FILE_TYPE_UNKNOWN, GetFileType};
    use windows_sys::Win32::System::Console::{
        ATTACH_PARENT_PROCESS, AttachConsole, ENABLE_VIRTUAL_TERMINAL_PROCESSING, FreeConsole, GetConsoleMode,
        GetStdHandle, STD_ERROR_HANDLE, STD_HANDLE, STD_OUTPUT_HANDLE, SetConsoleCtrlHandler, SetConsoleMode,
        SetStdHandle, WriteConsoleW,
    };
    use windows_sys::Win32::System::Threading::{
        GetCurrentProcess, GetCurrentThread, GetProcessTimes, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL,
        THREAD_PRIORITY_BELOW_NORMAL,
    };
    #[cfg(not(debug_assertions))]
    use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

    use super::DRIVER_FILTER_VARIABLE;

    const CONSOLE_OUTPUT: &str = "CONOUT$";
    const PRINTED_STREAMS: [STD_HANDLE; 2] = [STD_OUTPUT_HANDLE, STD_ERROR_HANDLE];
    const UNIX_EPOCH_AS_FILETIME: u64 = 116_444_736_000_000_000;
    const FILETIME_TICKS_PER_MS: f64 = 10_000.0;
    const VULKAN_DRIVERS_BY_VENDOR: [(&str, u16); 3] = [("*amd*", 0x1002), ("nv-vk*", 0x10DE), ("igvk*", 0x8086)];
    const PCI_VENDOR_PREFIX: &str = "PCI\\VEN_";
    const VENDOR_DIGITS: usize = 4;

    pub fn report_failure(message: &str, shows_dialog: bool, print: impl FnOnce(bool)) {
        if !attach_and_print(print) && shows_dialog {
            show_failure(message);
        }
    }

    pub fn print_to_parent_console(print: impl FnOnce(bool)) {
        attach_and_print(print);
    }

    /// The stderr of `--log-stderr`, on a separate handle, so a full pipe does not hold the lock of `io::stderr` that
    /// every `eprintln!` takes. A stderr that the shell sent to a file or a pipe keeps going there. Otherwise the
    /// process joins the console of the shell for as long as it runs and ignores Ctrl+C there, so nak closes through its
    /// window and writes `--frame-log` and the last lines. A console gets the text through `WriteConsoleW`, since it reads
    /// the bytes of `WriteFile` in its code page.
    pub fn open_log_stderr() -> Option<Box<dyn Write + Send>> {
        // @SAFETY GetStdHandle and GetFileType only read the standard handles of this process
        let is_open = unsafe {
            let handle = GetStdHandle(STD_ERROR_HANDLE);
            !handle.is_null() && handle != INVALID_HANDLE_VALUE && GetFileType(handle) != FILE_TYPE_UNKNOWN
        };
        let file = if is_open {
            File::from(io::stderr().as_handle().try_clone_to_owned().ok()?)
        } else {
            // @SAFETY a failed AttachConsole leaves the process as it was
            if unsafe { AttachConsole(ATTACH_PARENT_PROCESS) } == 0 {
                return None;
            }
            // @SAFETY a null routine with TRUE only makes this process ignore Ctrl+C
            unsafe { SetConsoleCtrlHandler(None, 1) };
            OpenOptions::new().write(true).open(CONSOLE_OUTPUT).ok()?
        };
        let mut mode = 0;
        // @SAFETY GetConsoleMode writes one u32 for a console handle and fails for any other handle
        if unsafe { GetConsoleMode(file.as_raw_handle(), &mut mode) } != 0 {
            return Some(Box::new(ConsoleText(file)));
        }
        Some(Box::new(file))
    }

    pub fn lower_thread_priority() {
        // @SAFETY GetCurrentThread returns a pseudo handle of this thread that does not need closing, and SetThreadPriority
        // only changes its scheduling priority
        unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL) };
    }

    // @PERF The main thread runs above normal priority, because at normal priority it waits whole scheduler quanta
    // behind the busy threads of other programs, and the threads spawned later start at normal priority
    pub(super) unsafe fn prepare() {
        // @SAFETY GetCurrentThread returns a pseudo handle of this thread that needs no closing, and SetThreadPriority
        // only changes its scheduling priority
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

    pub(super) fn read_process_age_ms() -> f64 {
        let mut creation = FILETIME::default();
        let mut exit = FILETIME::default();
        let mut kernel = FILETIME::default();
        let mut user = FILETIME::default();
        let read = unsafe { GetProcessTimes(GetCurrentProcess(), &mut creation, &mut exit, &mut kernel, &mut user) };
        if read == 0 {
            return 0.0;
        }
        let created = (u64::from(creation.dwHighDateTime) << 32) | u64::from(creation.dwLowDateTime);
        let since_epoch = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default();
        let now = UNIX_EPOCH_AS_FILETIME + (since_epoch.as_nanos() / 100) as u64;
        now.saturating_sub(created) as f64 / FILETIME_TICKS_PER_MS
    }

    // The release nak is a GUI program, so it joins the console of the shell that started it only for the text it
    // prints right before it exits, because a console held while the window lives would close nak on Ctrl+C
    fn attach_and_print(print: impl FnOnce(bool)) -> bool {
        // @SAFETY GetStdHandle and GetFileType only read the standard handles of this process, and a failed
        // AttachConsole leaves the process as it was
        let (originals, is_redirected, is_attached) = unsafe {
            let originals = PRINTED_STREAMS.map(|stream| GetStdHandle(stream));
            let is_redirected = originals.map(|handle| {
                !handle.is_null() && handle != INVALID_HANDLE_VALUE && GetFileType(handle) != FILE_TYPE_UNKNOWN
            });
            let is_attached = AttachConsole(ATTACH_PARENT_PROCESS) != 0;
            (originals, is_redirected, is_attached)
        };
        let console = OpenOptions::new().read(true).write(true).open(CONSOLE_OUTPUT).ok();
        let mut original_mode = None;
        let mut has_vt = true;
        if let Some(console) = &console {
            let handle = console.as_raw_handle();
            let mut mode = 0;
            // @SAFETY The CONOUT$ handle stays open until the standard handles point back at the originals, and the mode
            // calls read and write one u32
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
        // The console belongs to the parent shell, so its mode goes back, and the standard handles with it,
        // before the console is freed. A console that `--log-stderr` joined before counts as one this call joined
        let has_console = console.is_some();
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
        has_console || is_error_redirected
    }

    #[cfg(not(debug_assertions))]
    fn show_failure(message: &str) {
        let text: Vec<u16> = message.encode_utf16().chain([0]).collect();
        let caption: Vec<u16> = super::read_dialog_caption().encode_utf16().chain([0]).collect();
        unsafe { MessageBoxW(ptr::null_mut(), text.as_ptr(), caption.as_ptr(), MB_OK | MB_ICONERROR) };
    }

    #[cfg(debug_assertions)]
    fn show_failure(_message: &str) {}

    struct ConsoleText(File);

    impl Write for ConsoleText {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            let text: Vec<u16> = String::from_utf8_lossy(bytes).encode_utf16().collect();
            let mut at = 0;
            while at < text.len() {
                let mut written = 0;
                // @SAFETY the handle is the open console of `self`, the pointer and the count name the rest of `text`,
                // and WriteConsoleW writes one u32 to `written`
                let is_done = unsafe {
                    WriteConsoleW(
                        self.0.as_raw_handle(),
                        text[at..].as_ptr(),
                        (text.len() - at) as u32,
                        &mut written,
                        ptr::null(),
                    )
                };
                if is_done == 0 {
                    return Err(io::Error::last_os_error());
                }
                if written == 0 {
                    return Err(io::ErrorKind::WriteZero.into());
                }
                at += written as usize;
            }
            Ok(bytes.len())
        }

        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }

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
        while unsafe { EnumDisplayDevicesW(ptr::null(), adapters.len() as u32, &mut device, 0) } != 0 {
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
        if !VULKAN_DRIVERS_BY_VENDOR.iter().any(|&(_, vendor)| is_attached(vendor)) {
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
        let digits = device_id.get(PCI_VENDOR_PREFIX.len()..PCI_VENDOR_PREFIX.len() + VENDOR_DIGITS)?;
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
            assert_eq!(find_idle_vulkan_drivers(&motherboard_display), ["nv-vk*", "igvk*"]);
        }

        #[test]
        fn a_vendor_keeps_its_driver_while_any_of_its_cards_drives_a_display() {
            let apu_and_radeon = [build_adapter(AMD, false), build_adapter(AMD, true)];
            assert_eq!(find_idle_vulkan_drivers(&apu_and_radeon), ["nv-vk*", "igvk*"]);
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
            assert_eq!(parse_vendor("PCI\\VEN_10DE&DEV_2488&SUBSYS_00000000"), Some(NVIDIA));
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
    use std::fs;
    use std::io::{self, IsTerminal, Write};
    use std::os::fd::{AsFd, AsRawFd};
    use std::os::unix::fs::FileTypeExt;
    use std::path::Path;
    #[cfg(not(debug_assertions))]
    use std::process::Command;
    use std::thread;

    use super::DRIVER_FILTER_VARIABLE;
    use crate::os::rtkit;

    const FILE_TABLE_SLOTS: u64 = 1024;
    const MAIN_THREAD_NICE: libc::c_int = -5;
    const LOWERED_THREAD_NICE: libc::c_int = 10;
    const DRM_CLASS: &str = "/sys/class/drm";
    #[rustfmt::skip]
    const VULKAN_DRIVERS_BY_KERNEL_DRIVER: [(&str, &[&str]); 6] = [
        ("*intel*",     &["i915", "xe"]),
        ("*radeon*",    &["amdgpu", "radeon"]),
        ("*nouveau*",   &["nouveau"]),
        ("*virtio*",    &["virtio_gpu"]),
        ("*gfxstream*", &["virtio_gpu"]),
        ("*nvidia*",    &["nvidia"]),
    ];
    const SOFTWARE_VULKAN_DRIVER: &str = "*lvp*";
    const WRITEBACK_CONNECTOR: &str = "-Writeback-";
    const DISCONNECTED: &str = "disconnected";
    const DISPLAY_VARIABLES: [&str; 2] = ["DISPLAY", "WAYLAND_DISPLAY"];
    const STDERR_LINK: &str = "/proc/self/fd/2";

    pub fn report_failure(message: &str, shows_dialog: bool, print: impl FnOnce(bool)) {
        print(true);
        if shows_dialog && has_display() && !has_stderr_reader() {
            show_failure(message);
        }
    }

    pub fn print_to_parent_console(print: impl FnOnce(bool)) {
        print(true);
    }

    // A separate handle keeps a full pipe from holding the lock of `io::stderr` that every `eprintln!` takes
    pub fn open_log_stderr() -> Option<Box<dyn Write + Send>> {
        let stderr = io::stderr().as_fd().try_clone_to_owned().ok()?;
        Some(Box::new(fs::File::from(stderr)))
    }

    pub fn lower_thread_priority() {
        let batch = libc::sched_param { sched_priority: 0 };
        // @SAFETY These calls read the id of this thread and change the scheduling of this thread, with the sched_param on
        // the stack
        unsafe {
            libc::sched_setscheduler(0, libc::SCHED_BATCH, &batch);
            libc::setpriority(libc::PRIO_PROCESS, libc::gettid() as libc::id_t, LOWERED_THREAD_NICE);
        }
    }

    pub(super) unsafe fn prepare() {
        grow_file_table();
        raise_main_thread();
    }

    pub(super) unsafe fn disable_vulkan_drivers(is_display_filter_wanted: bool) -> bool {
        let Some(connectors_by_kernel_driver) = read_gpu_kernel_drivers() else {
            return false;
        };
        let disabled = find_disabled_vulkan_drivers(&connectors_by_kernel_driver, is_display_filter_wanted);
        let manifests = [disabled.absent.as_slice(), disabled.idle.as_slice()].concat();
        if !manifests.is_empty() {
            unsafe { env::set_var(DRIVER_FILTER_VARIABLE, manifests.join(",")) };
        }
        !disabled.idle.is_empty()
    }

    pub(super) fn read_process_age_ms() -> f64 {
        let mut now = libc::timespec { tv_sec: 0, tv_nsec: 0 };
        // The start time in /proc/self/stat has CLK_TCK resolution, 10 ms on Debian, so the age at main is the CPU time
        // charged to the process since fork, 0.2 to 0.5 ms above the wall time on a warm start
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

    fn has_display() -> bool {
        DISPLAY_VARIABLES
            .iter()
            .any(|name| env::var_os(name).is_some_and(|value| !value.is_empty()))
    }

    fn has_stderr_reader() -> bool {
        io::stderr().is_terminal()
            || fs::metadata(STDERR_LINK).is_ok_and(|metadata| {
                let file_type = metadata.file_type();
                let has_terminal = io::stdin().is_terminal() || io::stdout().is_terminal();
                file_type.is_fifo() || (file_type.is_file() && has_terminal)
            })
    }

    #[cfg(not(debug_assertions))]
    fn show_failure(message: &str) {
        let text = format!("--text={message}");
        let title = format!("--title={}", super::read_dialog_caption());
        let zenity = Command::new("zenity")
            .args(["--error", "--no-markup", &title, &text])
            .status();
        if zenity.is_err() {
            let _ = Command::new("kdialog")
                .args([title.as_str(), "--error", message])
                .status();
        }
    }

    #[cfg(debug_assertions)]
    fn show_failure(_message: &str) {}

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
        // @PERF Growing the file table to 1024 slots while main is the only thread spares the 36 ms expand_files RCU
        // stall that hits when the Vulkan loader opens many files during vkCreateInstance
        unsafe {
            let copy = libc::fcntl(null.as_raw_fd(), libc::F_DUPFD_CLOEXEC, highest);
            if copy >= 0 {
                libc::close(copy);
            }
        }
    }

    // @PERF The main thread runs at nice -5, because at nice 0 it waits whole scheduler slices behind the busy threads
    // of other programs, and a thread asks rtkit when the nice limit of the session refuses the setpriority
    fn raise_main_thread() {
        // @SAFETY These calls read the ids of this thread and of the user and change the scheduling of this thread,
        // with the sched_param on the stack
        let tid = unsafe { libc::gettid() };
        let who = tid as libc::id_t;
        let is_untouched = unsafe { libc::sched_getscheduler(0) } == libc::SCHED_OTHER
            && unsafe { libc::getpriority(libc::PRIO_PROCESS, who) } == 0;
        if !is_untouched {
            return;
        }
        let normal = libc::sched_param { sched_priority: 0 };
        let policy = libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK;
        // @INVARIANT Reset on fork goes on before the nice drops, so every thread spawned later starts at nice 0,
        // the render workers that run guest code included
        if unsafe { libc::sched_setscheduler(0, policy, &normal) } != 0 {
            return;
        }
        if unsafe { libc::setpriority(libc::PRIO_PROCESS, who, MAIN_THREAD_NICE) } == 0 {
            return;
        }
        let Some(bus_path) = rtkit::find_system_bus() else {
            return;
        };
        let uid = unsafe { libc::getuid() };
        let _ = thread::Builder::new()
            .name("rtkit".to_owned())
            .spawn(move || rtkit::raise_thread(&bus_path, uid, tid as u64, MAIN_THREAD_NICE));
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
            connectors_by_kernel_driver.entry("nvidia".to_owned()).or_default();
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
            name.strip_prefix(prefix)
                .is_some_and(|number| !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit()))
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
        const ABSENT_BESIDE_NVIDIA_AND_AMD: [&str; 4] = ["*intel*", "*nouveau*", "*virtio*", "*gfxstream*"];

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
            let nvidia_without_modeset = build_kernel_drivers([("nvidia", UNKNOWN), ("amdgpu", ACTIVE)]);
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
            assert_eq!(disabled.absent, ["*intel*", "*radeon*", "*nouveau*", "*nvidia*"]);
            assert_eq!(disabled.idle, ["*lvp*"]);
        }

        // Catches a raise that leaves reset on fork off, so the render workers spawned later run untrusted guest code
        // at the raised nice, and a raise of a thread the user started with another nice or policy.
        #[test]
        fn the_raise_sets_reset_on_fork_on_an_untouched_thread_and_leaves_any_other_alone() {
            thread::spawn(|| {
                // @SAFETY These calls read the scheduling of this thread
                let tid = unsafe { libc::gettid() } as libc::id_t;
                let policy_before = unsafe { libc::sched_getscheduler(0) };
                let is_untouched =
                    policy_before == libc::SCHED_OTHER && unsafe { libc::getpriority(libc::PRIO_PROCESS, tid) } == 0;
                raise_main_thread();
                let policy_after = unsafe { libc::sched_getscheduler(0) };
                if is_untouched {
                    assert_eq!(policy_after, libc::SCHED_OTHER | libc::SCHED_RESET_ON_FORK);
                } else {
                    assert_eq!(policy_after, policy_before);
                }
            })
            .join()
            .expect("the raised thread finishes");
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
