use std::env;
use std::ffi::{OsStr, OsString};
use std::fmt::{self, Write as _};
use std::fs;
use std::io::{self, IsTerminal, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::thread;

use ash::vk;
use nak_abi::frame::DEFAULT_SCALE_PERMILLE;
use winit::event_loop::EventLoop;

use crate::console;
use crate::crash_report;
use crate::data_dir::{
    CRASHES_DIR_NAME, DATA_DIR_VARIABLE, DataDir, DataDirSignals, find_data_dir, find_move_target,
    read_data_dir_signals,
};
use crate::format_app_version;
use crate::frame_log::format_frame_log;
use crate::net::{NetClient, WakeProxy};
use crate::os;
use crate::os::install::{
    InstallChoices, Installation, SwapGate, find_installed_exe, read_exe_path, read_installation,
};
use crate::os::startup::StartupTimer;
use crate::pages::HostPage;
use crate::pins::PinStore;
use crate::renderer::{RendererError, VulkanBase};
use crate::sandbox;
use crate::scale::{MAX_SCALE_PERMILLE, MIN_SCALE_PERMILLE};
use crate::screenshot::{DEFAULT_PAGE_SIZE, PageSize, wait_for_load, write_screenshot};
use crate::settings::{FirstRun, HeldDataDir, Settings, SettingsState, write_first_run_answer};
use crate::shell::Shell;
use crate::typed_address::{make_absolute, parse_command_line_address};
use crate::update::UpdatePolicy;
use crate::view::history::ViewAddress;
use crate::view::{GuestAddress, ROOT_ROUTE, View};
use crate::window::{App, VulkanStartup};

const USAGE_EXIT_CODE: u8 = 2;
const DESCRIPTION: &str = "Runs .nak apps from a file, a folder or a nak:// address.";
const ADDRESS_USAGE: &str = "nak [options] [<file.nak> | <folder> | nak://host[:port]/path[?nak-key=<key>]]";
const ERROR_LABEL: &str = "error:";
const EXPERIMENTAL_LABEL: &str = "[Experimental]";
const HEADING_STYLE: &str = "1";
const FLAG_STYLE: &str = "32";
const EXPERIMENTAL_STYLE: &str = "36";
const ERROR_STYLE: &str = "1;91";
const SHORT_NAME_WIDTH: usize = 4;
const DESCRIPTION_GAP: usize = 4;
const SHORT_FLAG_CHARS: usize = 2;
const MAX_SUGGESTION_DISTANCE: usize = 2;
const PRESENT_MODES: &str = "fifo, mailbox or immediate";
const ENGINES: &str = "jit or interpreter";
const PAGE_SIZES: &str = "a size like 1280x800";
const SCALES: &str = "a factor from 0.25 to 10, like 1.25";
const WINDOW_FLAGS: [FlagId; 4] = [
    FlagId::Present,
    FlagId::FrameLog,
    FlagId::MeasureStartup,
    FlagId::MeasureResize,
];
#[rustfmt::skip]
const FLAGS: [Flag; 18] = [
    Flag { id: FlagId::App,            name: "--app",             short_name: None,       placeholder: None,             section: "OPTIONS",     is_experimental: false, description: "open the app in a window without the bars of nak" },
    Flag { id: FlagId::DataDir,        name: "--data-dir",        short_name: None,       placeholder: Some("<path>"),   section: "OPTIONS",     is_experimental: false, description: "keep settings and data here (or NAK_DATA_DIR)" },
    Flag { id: FlagId::Help,           name: "--help",            short_name: Some("-h"), placeholder: None,             section: "OPTIONS",     is_experimental: false, description: "print this help" },
    Flag { id: FlagId::Screenshot,     name: "--screenshot",      short_name: None,       placeholder: Some("<png>"),    section: "OPTIONS",     is_experimental: false, description: "write the first frame to <png>, then exit" },
    Flag { id: FlagId::Size,           name: "--size",            short_name: None,       placeholder: Some("<W>x<H>"),  section: "OPTIONS",     is_experimental: false, description: "the page size of --screenshot, 1280x800 by default" },
    Flag { id: FlagId::Scale,          name: "--scale",           short_name: None,       placeholder: Some("<factor>"), section: "OPTIONS",     is_experimental: false, description: "the display scale, the system's (1 for --screenshot)" },
    Flag { id: FlagId::Version,        name: "--version",         short_name: Some("-V"), placeholder: None,             section: "OPTIONS",     is_experimental: false, description: "print the version" },
    Flag { id: FlagId::Register,       name: "--register",        short_name: None,       placeholder: None,             section: "SYSTEM",      is_experimental: false, description: "open .nak files and nak:// links with this nak" },
    Flag { id: FlagId::Unregister,     name: "--unregister",      short_name: None,       placeholder: None,             section: "SYSTEM",      is_experimental: false, description: "undo --register" },
    Flag { id: FlagId::Install,        name: "--install",         short_name: None,       placeholder: None,             section: "SYSTEM",      is_experimental: false, description: "install for this user with a shortcut and --register" },
    Flag { id: FlagId::Uninstall,      name: "--uninstall",       short_name: None,       placeholder: None,             section: "SYSTEM",      is_experimental: false, description: "undo --install, the data folder stays" },
    Flag { id: FlagId::Gpu,            name: "--gpu",             short_name: None,       placeholder: Some("<name>"),   section: "DIAGNOSTICS", is_experimental: false, description: "use the GPU whose name contains this text" },
    Flag { id: FlagId::Present,        name: "--present",         short_name: None,       placeholder: Some("<mode>"),   section: "DIAGNOSTICS", is_experimental: false, description: "fifo, mailbox or immediate, automatic by default" },
    Flag { id: FlagId::Engine,         name: "--engine",          short_name: None,       placeholder: Some("<engine>"), section: "DIAGNOSTICS", is_experimental: false, description: "jit or interpreter, jit by default" },
    Flag { id: FlagId::FrameLog,       name: "--frame-log",       short_name: None,       placeholder: Some("<file>"),   section: "DIAGNOSTICS", is_experimental: false, description: "write the times of every frame to this file at exit" },
    Flag { id: FlagId::LogStderr,      name: "--log-stderr",      short_name: None,       placeholder: None,             section: "DIAGNOSTICS", is_experimental: false, description: "write the lines of the Console of DevTools to stderr" },
    Flag { id: FlagId::MeasureStartup, name: "--measure-startup", short_name: None,       placeholder: None,             section: "DIAGNOSTICS", is_experimental: false, description: "time the startup stages, exit after the first frame" },
    Flag { id: FlagId::MeasureResize,  name: "--measure-resize",  short_name: None,       placeholder: None,             section: "DIAGNOSTICS", is_experimental: false, description: "resize along the benchmark path for 20 s, then exit" },
];

pub fn run() -> ExitCode {
    // An update can replace the binary while this process runs, so its path is read before anything else
    let _ = read_exe_path();
    crash_report::install_panic_hook();
    let timer = StartupTimer::start();
    let mut shows_dialog = true;
    let result = match parse_options(env::args_os().skip(1).collect()) {
        Ok(Action::PrintHelp) => {
            print_text(format_help);
            return ExitCode::SUCCESS;
        }
        Ok(Action::PrintVersion) => {
            print_text(|_| format_version() + "\n");
            return ExitCode::SUCCESS;
        }
        Ok(Action::Register) => os::associations::register().and_then(|()| {
            let exe = env::current_exe().ok();
            answer_first_run_for(exe.as_deref().and_then(Path::parent))
        }),
        Ok(Action::Unregister) => os::associations::unregister(),
        Ok(Action::Install) => {
            let choices = InstallChoices {
                adds_shortcut: true,
                registers: true,
            };
            let portable = resolve_data_dir(None).filter(|dir| dir.is_portable() && find_held_signals(dir).is_none());
            let portable = portable.as_ref().map(|dir| dir.path.as_path());
            os::install::install(choices, portable, &SwapGate::default()).and_then(|_| answer_first_run_for(None))
        }
        Ok(Action::Uninstall) => os::install::uninstall(),
        Ok(Action::Open(options)) => {
            shows_dialog = options.screenshot.is_none() && !options.measure_startup && !options.measure_resize;
            crash_report::set_shows_dialog(shows_dialog);
            // @SAFETY No other thread exists yet, so the environment writes inside prepare race no reader
            let has_display_filter = unsafe { os::startup::prepare(options.name_of_gpu.is_none()) };
            let ran = open_address(options, has_display_filter, timer);
            console::finish_stderr_log();
            ran
        }
        Err(error) => {
            report_error(&error.to_string(), true, |has_colors| {
                format_usage_error(&error, has_colors)
            });
            return ExitCode::from(USAGE_EXIT_CODE);
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            report_error(&message, shows_dialog, |has_colors| {
                let label = paint(ERROR_LABEL, ERROR_STYLE, has_colors);
                format!("{label} {message}\n")
            });
            ExitCode::FAILURE
        }
    }
}

fn open_address(mut options: Options, has_display_filter: bool, mut timer: StartupTimer) -> Result<(), String> {
    if options.uses_interpreter {
        sandbox::request_interpreter();
    }
    if options.log_stderr
        && let Some(stderr) = os::startup::open_log_stderr()
    {
        console::start_stderr_log(stderr);
    }
    let address = (options.address.take())
        .map(|arg| parse_command_line_address(&arg).and_then(make_absolute))
        .transpose()?;
    if let Some(png_path) = &options.screenshot {
        return run_screenshot(&options, address, png_path, has_display_filter, timer);
    }
    os::desktop::check_display_libraries()?;
    // A nak:// address loads against the saved keys at once, so only its folder is decided before the Vulkan worker starts
    let mut early_dir = None;
    let mut is_app_mode = options.is_app_mode;
    let mut shell = match address {
        None => Shell::new(View::from_page(HostPage::Home)),
        Some(ViewAddress::Page(page)) => Shell::new(View::from_page(page)),
        Some(ViewAddress::Guest(GuestAddress::File { path, .. } | GuestAddress::Folder { folder: path, .. }))
            if options.measure_startup || options.measure_resize =>
        {
            Shell::open_local(|net| {
                let view = open_guest(&path, net, &mut timer)?;
                is_app_mode |= view.prefers_app_mode();
                Ok(view)
            })?
        }
        Some(ViewAddress::Guest(GuestAddress::File { path, .. } | GuestAddress::Folder { folder: path, .. })) => {
            Shell::open_local(|net| {
                let view = View::open_local_or_failure(&path, ROOT_ROUTE, net);
                is_app_mode |= view.prefers_app_mode();
                Ok(view)
            })?
        }
        Some(ViewAddress::Guest(GuestAddress::Remote(remote))) => {
            let window_dir = resolve_window_data_dir(options.data_dir.as_deref());
            let shell = if window_dir.held.is_some() && !is_app_mode {
                let mut shell = Shell::new(View::from_page(HostPage::Home));
                shell.hold_address(remote);
                shell
            } else {
                Shell::open_remote(remote, window_dir.data_dir.as_ref())
            };
            early_dir = Some(window_dir);
            shell
        }
    };
    if is_app_mode {
        shell.lock_to_app();
    }

    let validation = cfg!(debug_assertions) && !options.measure_startup;
    let name_of_gpu = options.name_of_gpu;
    os::desktop::start_os_watchers(shell.clone_wake());
    let mut worker_timer = timer.split();
    let worker = thread::spawn(move || {
        let base = create_vulkan_base(
            validation,
            name_of_gpu.as_deref(),
            has_display_filter,
            &mut worker_timer,
        );
        VulkanStartup {
            base,
            timer: worker_timer,
        }
    });

    let event_loop = match EventLoop::with_user_event().build() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            let _ = worker.join();
            return Err(format!("cannot open the event loop: {error}"));
        }
    };
    let WindowDataDir { data_dir, held } =
        early_dir.unwrap_or_else(|| resolve_window_data_dir(options.data_dir.as_deref()));
    let exe = env::current_exe().ok();
    let data_home = os::files::find_data_home().ok();
    let installation = read_installation();
    let is_installed = matches!(installation, Installation::ThisCopy { .. });
    // An uninstall removes the folder of the installed copy, so its data does not move there
    let exe_dir = exe.as_deref().and_then(Path::parent).filter(|_| !is_installed);
    let find_target = |dir: &DataDir| find_move_target(dir, exe_dir, data_home.as_deref());
    let move_target = data_dir.as_ref().and_then(find_target);
    let mut settings = read_settings(data_dir);
    settings.uses_system = true;
    settings.move_target = move_target;
    // The installed copy is the answer, and a run that measures itself stays comparable with the runs before the question
    let measures = options.measure_startup || options.measure_resize;
    let offer_first_run = |data_dir: Option<&DataDir>| {
        let is_named = data_dir.filter(|_| !is_installed && !measures)?.is_named();
        let install_dir = find_installed_exe().ok()?.parent()?.to_path_buf();
        let install_data_dir = find_install_data_dir(data_home.as_deref())?;
        Some(FirstRun::new(install_dir, install_data_dir, is_named))
    };
    if let Some(mut held) = held.filter(|_| !is_app_mode) {
        held.first_run = offer_first_run(Some(&held.data_dir));
        held.move_target = find_target(&held.data_dir);
        settings.held_data_dir = Some(held);
    } else if !settings.is_first_run_answered() && !is_app_mode {
        settings.first_run = offer_first_run(settings.data_dir.as_ref());
    }
    shell.set_settings(settings);
    if !is_app_mode {
        shell.set_update_policy(UpdatePolicy::of_this_build(installation, measures));
    }
    shell.install_wake(event_loop.create_proxy());
    if options.frame_log.is_some() {
        shell.start_frame_log();
    }
    let mut app = App::new(
        shell,
        worker,
        timer,
        options.present_mode,
        options.measure_startup,
        options.measure_resize,
        options.scale_permille,
    );
    let ran = event_loop.run_app(&mut app);
    let written = options
        .frame_log
        .as_deref()
        .map_or(Ok(()), |path| write_frame_log(path, &mut app));
    ran.map_err(|error| format!("the event loop failed: {error}"))?;
    app.take_failure().map_or(written, Err)
}

fn run_screenshot(
    options: &Options,
    address: Option<ViewAddress>,
    png_path: &Path,
    has_display_filter: bool,
    mut timer: StartupTimer,
) -> Result<(), String> {
    let (load_sender, loads) = mpsc::channel();
    let net = NetClient::new(load_sender, WakeProxy::default());
    let WindowDataDir { data_dir, .. } = resolve_window_data_dir(options.data_dir.as_deref());
    let mut pins = PinStore::new(data_dir.clone(), WakeProxy::default());
    let mut view = match address {
        None => View::from_page(HostPage::Home),
        Some(ViewAddress::Page(page)) => View::from_page(page),
        Some(ViewAddress::Guest(GuestAddress::File { path, .. } | GuestAddress::Folder { folder: path, .. })) => {
            open_guest(&path, &net, &mut timer)?
        }
        Some(ViewAddress::Guest(GuestAddress::Remote(remote))) => View::open_remote(remote, &net, &mut pins),
    };
    let validation = cfg!(debug_assertions);
    let name_of_gpu = options.name_of_gpu.as_deref();
    let mut base = create_vulkan_base(validation, name_of_gpu, has_display_filter, &mut timer)
        .map_err(|error| error.to_string())?;
    let mut settings = read_settings(data_dir);
    if view.is_settings_page() {
        settings.scan_crash_reports();
    }
    wait_for_load(&mut view, &loads, &mut pins);
    let size = options.page_size.unwrap_or(DEFAULT_PAGE_SIZE);
    let scale_permille = options.scale_permille.unwrap_or(DEFAULT_SCALE_PERMILLE);
    write_screenshot(&mut view, &mut base, &settings, &loads, size, scale_permille, png_path)
}

fn create_vulkan_base(
    validation: bool,
    name_of_gpu: Option<&str>,
    has_display_filter: bool,
    timer: &mut StartupTimer,
) -> Result<VulkanBase, RendererError> {
    let base = VulkanBase::create(validation, name_of_gpu, timer);
    if has_display_filter && matches!(base, Err(RendererError::NoSuitableGpu { .. })) {
        // @SAFETY The variable removed is the one prepare set before VK_LOADER_LAYERS_DISABLE, and unsetenv moves only
        // the entries after it, which only the loader reads and only on this thread. Windows also locks its environment
        // block, and glibc from 2.41 keeps getenv safe against unsetenv
        unsafe { os::startup::remove_driver_filter() };
        return VulkanBase::create(validation, name_of_gpu, timer);
    }
    base
}

fn resolve_data_dir(flag: Option<&Path>) -> Option<DataDir> {
    let exe = env::current_exe().ok();
    let data_home = os::files::find_data_home().ok();
    find_data_dir(
        flag,
        env::var_os(DATA_DIR_VARIABLE).as_deref(),
        exe.as_deref().and_then(Path::parent),
        data_home.as_deref(),
    )
}

// A nak-data folder this person did not make here reaches none of the settings, the saved keys and the crash reports
// before the answer
fn resolve_window_data_dir(flag: Option<&Path>) -> WindowDataDir {
    let data_dir = resolve_data_dir(flag);
    if let Some(signals) = data_dir.as_ref().and_then(find_held_signals) {
        let held = data_dir.map(|data_dir| HeldDataDir {
            data_dir,
            signals,
            move_target: None,
            first_run: None,
        });
        return WindowDataDir { data_dir: None, held };
    }
    if let Some(data_dir) = &data_dir {
        crash_report::set_crash_dir(data_dir.path.join(CRASHES_DIR_NAME));
    }
    WindowDataDir { data_dir, held: None }
}

// A folder named by --data-dir or NAK_DATA_DIR, and the default folder of the computer, are the choice of this person
fn find_held_signals(data_dir: &DataDir) -> Option<DataDirSignals> {
    let signals = data_dir.is_portable().then(|| read_data_dir_signals(&data_dir.path))?;
    signals.raises_question().then_some(signals)
}

fn find_install_data_dir(data_home: Option<&Path>) -> Option<PathBuf> {
    let variable = env::var_os(DATA_DIR_VARIABLE);
    find_data_dir(None, variable.as_deref(), None, data_home).map(|dir| dir.path)
}

fn answer_first_run_for(exe_dir: Option<&Path>) -> Result<(), String> {
    let data_home = os::files::find_data_home().ok();
    let variable = env::var_os(DATA_DIR_VARIABLE);
    let data_dir = find_data_dir(None, variable.as_deref(), exe_dir, data_home.as_deref());
    data_dir.map_or(Ok(()), |dir| write_first_run_answer(&dir.path))
}

fn read_settings(data_dir: Option<DataDir>) -> SettingsState {
    let os_defaults = Settings {
        scroll: os::desktop::read_scroll_preferences(),
        ..Settings::default()
    };
    SettingsState::read(os_defaults, data_dir)
}

fn open_guest(path: &Path, net: &NetClient, timer: &mut StartupTimer) -> Result<View, String> {
    // @PERF The 4 GB reservation runs before the Vulkan worker exists, so on Linux the loader's page faults
    // never wait on mmap_lock behind it
    let view = View::open_local(path, ROOT_ROUTE, net)?;
    timer.mark("verified");
    Ok(view)
}

fn write_frame_log(path: &Path, app: &mut App) -> Result<(), String> {
    let records = app.take_frame_log().unwrap_or_default();
    fs::write(path, format_frame_log(&records)).map_err(|error| format!("cannot write {}: {error}", path.display()))
}

#[rustfmt::skip]
#[derive(Default)]
struct Options {
    address          : Option<OsString>,
    is_app_mode      : bool,
    name_of_gpu      : Option<String>,
    present_mode     : Option<vk::PresentModeKHR>,
    uses_interpreter : bool,
    data_dir         : Option<PathBuf>,
    frame_log        : Option<PathBuf>,
    measure_startup  : bool,
    measure_resize   : bool,
    log_stderr       : bool,
    screenshot       : Option<PathBuf>,
    page_size        : Option<PageSize>,
    scale_permille   : Option<u16>,
}

struct WindowDataDir {
    data_dir: Option<DataDir>,
    held: Option<HeldDataDir>,
}

enum Action {
    Open(Options),
    PrintHelp,
    PrintVersion,
    Register,
    Unregister,
    Install,
    Uninstall,
}

enum UsageError {
    UnknownFlag {
        arg: OsString,
        suggestion: Option<&'static str>,
    },
    MissingValue(&'static str),
    InvalidValue {
        name_of_flag: &'static str,
        value: OsString,
        choices: &'static str,
    },
    SecondAddress(OsString),
    RepeatedFlag(&'static str),
    SystemFlagWithArguments(&'static str),
    UnsafeAddress(OsString),
    SizeWithoutScreenshot,
    WindowFlagWithScreenshot(&'static str),
    AppWithoutApp,
}

impl fmt::Display for UsageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFlag { arg, suggestion } => {
                write!(f, "unknown option '{}'", arg.display())?;
                match suggestion {
                    Some(name) => write!(f, "\n  did you mean '{name}'?"),
                    None => Ok(()),
                }
            }
            Self::MissingValue(name_of_flag) => write!(f, "{name_of_flag} needs a value"),
            Self::InvalidValue {
                name_of_flag,
                value,
                choices,
            } => write!(f, "{name_of_flag} takes {choices}, got '{}'", value.display()),
            Self::SecondAddress(arg) => write!(f, "nak opens one address, and '{}' starts a second", arg.display()),
            Self::RepeatedFlag(name_of_flag) => write!(f, "{name_of_flag} is given twice"),
            Self::SystemFlagWithArguments(name_of_flag) => {
                write!(f, "{name_of_flag} takes no other arguments")
            }
            Self::UnsafeAddress(arg) => {
                write!(f, "the address {arg:?} holds a quote or a control character")
            }
            Self::SizeWithoutScreenshot => f.write_str("--size works only with --screenshot"),
            Self::WindowFlagWithScreenshot(name_of_flag) => {
                write!(f, "{name_of_flag} needs a window, and --screenshot opens none")
            }
            Self::AppWithoutApp => {
                f.write_str("--app needs the address of an app, a .nak file, a folder or a nak:// link")
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum FlagId {
    App,
    DataDir,
    Help,
    Version,
    Register,
    Unregister,
    Install,
    Uninstall,
    Gpu,
    Present,
    Engine,
    FrameLog,
    MeasureStartup,
    MeasureResize,
    LogStderr,
    Screenshot,
    Size,
    Scale,
}

#[rustfmt::skip]
struct Flag {
    id              : FlagId,
    name            : &'static str,
    short_name      : Option<&'static str>,
    placeholder     : Option<&'static str>,
    section         : &'static str,
    is_experimental : bool,
    description     : &'static str,
}

impl Flag {
    fn calculate_width(&self) -> usize {
        let placeholder_width = self.placeholder.map_or(0, |placeholder| placeholder.len() + 1);
        self.name.len() + placeholder_width
    }
}

fn parse_options(args: Vec<OsString>) -> Result<Action, UsageError> {
    let is_alone = args.len() == 1;
    let mut args = args.into_iter().peekable();
    let mut options = Options::default();
    let mut given_flags = Vec::new();
    let mut action = None;
    let mut first_error = None;
    while let Some(arg) = args.next() {
        let result = if arg == "--" {
            // @SECURITY The registered open commands put the file or link after this sentinel, so a crafted link
            // reaches nothing but the address
            let slot = match options.address {
                Some(_) => Err(UsageError::SecondAddress(arg)),
                None => Ok(()),
            };
            args.by_ref()
                .fold(slot, |result, arg| result.and(place_address(&mut options.address, arg)))
        } else if !is_flag(&arg) {
            place_address(&mut options.address, arg)
        } else if let Some(flag) = find_flag(&arg) {
            let value = flag.placeholder.and_then(|_| args.next_if(|next| !is_flag(next)));
            if given_flags.contains(&flag.id) {
                Err(UsageError::RepeatedFlag(flag.name))
            } else {
                given_flags.push(flag.id);
                apply_flag(flag, value, is_alone, &mut options).map(|chosen| action = action.take().or(chosen))
            }
        } else {
            Err(UsageError::UnknownFlag {
                suggestion: suggest_flag(&arg),
                arg,
            })
        };
        if let Err(error) = result {
            first_error.get_or_insert(error);
        }
    }
    if let Some(action) = action {
        return Ok(action);
    }
    first_error
        .or_else(|| find_screenshot_conflict(&given_flags))
        .or_else(|| find_app_conflict(&options))
        .map_or(Ok(Action::Open(options)), Err)
}

fn find_app_conflict(options: &Options) -> Option<UsageError> {
    let address = options.address.as_deref();
    let is_page = address.is_some_and(|arg| matches!(parse_command_line_address(arg), Ok(ViewAddress::Page(_))));
    (options.is_app_mode && (address.is_none() || is_page)).then_some(UsageError::AppWithoutApp)
}

fn find_screenshot_conflict(given_flags: &[FlagId]) -> Option<UsageError> {
    if !given_flags.contains(&FlagId::Screenshot) {
        return given_flags
            .contains(&FlagId::Size)
            .then_some(UsageError::SizeWithoutScreenshot);
    }
    let window_flag = FLAGS
        .iter()
        .find(|flag| WINDOW_FLAGS.contains(&flag.id) && given_flags.contains(&flag.id))?;
    Some(UsageError::WindowFlagWithScreenshot(window_flag.name))
}

fn is_flag(arg: &OsStr) -> bool {
    arg.as_encoded_bytes().starts_with(b"-")
}

fn place_address(address: &mut Option<OsString>, arg: OsString) -> Result<(), UsageError> {
    let is_unsafe = arg
        .as_encoded_bytes()
        .iter()
        .any(|&byte| byte == b'"' || byte.is_ascii_control());
    match address {
        Some(_) => Err(UsageError::SecondAddress(arg)),
        None if is_unsafe => Err(UsageError::UnsafeAddress(arg)),
        None => {
            *address = Some(arg);
            Ok(())
        }
    }
}

fn apply_flag(
    flag: &'static Flag,
    value: Option<OsString>,
    is_alone: bool,
    options: &mut Options,
) -> Result<Option<Action>, UsageError> {
    let value = value
        .filter(|value| !value.is_empty())
        .ok_or(UsageError::MissingValue(flag.name));
    match flag.id {
        FlagId::Help => return Ok(Some(Action::PrintHelp)),
        FlagId::Version => return Ok(Some(Action::PrintVersion)),
        FlagId::Register if is_alone => return Ok(Some(Action::Register)),
        FlagId::Unregister if is_alone => return Ok(Some(Action::Unregister)),
        FlagId::Install if is_alone => return Ok(Some(Action::Install)),
        FlagId::Uninstall if is_alone => return Ok(Some(Action::Uninstall)),
        FlagId::Register | FlagId::Unregister | FlagId::Install | FlagId::Uninstall => {
            return Err(UsageError::SystemFlagWithArguments(flag.name));
        }
        FlagId::App => options.is_app_mode = true,
        FlagId::DataDir => options.data_dir = Some(PathBuf::from(value?)),
        FlagId::Gpu => options.name_of_gpu = Some(value?.to_string_lossy().into_owned()),
        FlagId::Present => {
            let value = value?;
            options.present_mode = Some(match value.to_str() {
                Some("fifo") => vk::PresentModeKHR::FIFO,
                Some("mailbox") => vk::PresentModeKHR::MAILBOX,
                Some("immediate") => vk::PresentModeKHR::IMMEDIATE,
                _ => {
                    return Err(UsageError::InvalidValue {
                        name_of_flag: flag.name,
                        value,
                        choices: PRESENT_MODES,
                    });
                }
            });
        }
        FlagId::Engine => {
            let value = value?;
            options.uses_interpreter = match value.to_str() {
                Some("interpreter") => true,
                Some("jit") => false,
                _ => {
                    return Err(UsageError::InvalidValue {
                        name_of_flag: flag.name,
                        value,
                        choices: ENGINES,
                    });
                }
            };
        }
        FlagId::FrameLog => options.frame_log = Some(PathBuf::from(value?)),
        FlagId::MeasureStartup => options.measure_startup = true,
        FlagId::MeasureResize => options.measure_resize = true,
        FlagId::LogStderr => options.log_stderr = true,
        FlagId::Screenshot => options.screenshot = Some(PathBuf::from(value?)),
        FlagId::Size => {
            let value = value?;
            options.page_size = Some(
                value
                    .to_str()
                    .and_then(PageSize::parse)
                    .ok_or(UsageError::InvalidValue {
                        name_of_flag: flag.name,
                        value,
                        choices: PAGE_SIZES,
                    })?,
            );
        }
        FlagId::Scale => {
            let value = value?;
            let permille = (value.to_str())
                .and_then(|text| text.parse::<f64>().ok())
                .map(|factor| (factor * f64::from(DEFAULT_SCALE_PERMILLE)).round())
                .filter(|permille| {
                    let [least, most] = [MIN_SCALE_PERMILLE, MAX_SCALE_PERMILLE].map(f64::from);
                    (least..=most).contains(permille)
                });
            let Some(permille) = permille else {
                return Err(UsageError::InvalidValue {
                    name_of_flag: flag.name,
                    value,
                    choices: SCALES,
                });
            };
            options.scale_permille = Some(permille as u16);
        }
    }
    Ok(None)
}

fn find_flag(arg: &OsStr) -> Option<&'static Flag> {
    FLAGS
        .iter()
        .find(|flag| arg == flag.name || flag.short_name.is_some_and(|short_name| arg == short_name))
}

fn suggest_flag(arg: &OsStr) -> Option<&'static str> {
    let arg = arg.to_str()?;
    // Every short flag is one edit away from -h, so a short flag is matched with its case ignored
    if arg.chars().count() == SHORT_FLAG_CHARS {
        return FLAGS
            .iter()
            .filter_map(|flag| flag.short_name)
            .find(|short_name| short_name.eq_ignore_ascii_case(arg));
    }
    FLAGS
        .iter()
        .map(|flag| flag.name)
        .filter(|name| calculate_edit_distance(arg, name) <= MAX_SUGGESTION_DISTANCE)
        .min_by_key(|name| calculate_edit_distance(arg, name))
}

fn calculate_edit_distance(from: &str, to: &str) -> usize {
    let to: Vec<char> = to.chars().collect();
    let mut row: Vec<usize> = (0..=to.len()).collect();
    for (i, from_char) in from.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, &to_char) in to.iter().enumerate() {
            let substitution = diagonal + usize::from(from_char != to_char);
            diagonal = row[j + 1];
            row[j + 1] = substitution.min(row[j] + 1).min(diagonal + 1);
        }
    }
    row[to.len()]
}

fn print_text(format_text: impl FnOnce(bool) -> String) {
    os::startup::print_to_parent_console(|has_vt| {
        let mut stdout = io::stdout();
        let text = format_text(has_vt && supports_colors(&stdout));
        let _ = stdout.write_all(text.as_bytes());
    });
}

fn report_error(message: &str, shows_dialog: bool, format_report: impl FnOnce(bool) -> String) {
    os::startup::report_failure(message, shows_dialog, |has_vt| {
        let mut stderr = io::stderr();
        let report = format_report(has_vt && supports_colors(&stderr));
        let _ = stderr.write_all(report.as_bytes());
    });
}

fn supports_colors(stream: &impl IsTerminal) -> bool {
    stream.is_terminal()
        && env::var_os("NO_COLOR").is_none_or(|value| value.is_empty())
        && env::var_os("TERM").is_none_or(|term| term != "dumb")
}

fn format_help(has_colors: bool) -> String {
    let mut help = format!("{}\n{DESCRIPTION}\n\n{}", format_version(), format_usage(has_colors));
    let width = FLAGS.iter().map(Flag::calculate_width).max().unwrap_or(0);
    let mut section = "";
    for flag in &FLAGS {
        if flag.section != section {
            section = flag.section;
            let _ = writeln!(help, "\n{}", paint(section, HEADING_STYLE, has_colors));
        }
        let _ = writeln!(help, "{}", format_flag_row(flag, width, has_colors));
    }
    help
}

fn format_flag_row(flag: &Flag, width: usize, has_colors: bool) -> String {
    let short_name = match flag.short_name {
        Some(short_name) => format!("{}, ", paint(short_name, FLAG_STYLE, has_colors)),
        None => " ".repeat(SHORT_NAME_WIDTH),
    };
    let placeholder = flag
        .placeholder
        .map(|placeholder| format!(" {placeholder}"))
        .unwrap_or_default();
    let label = if flag.is_experimental {
        paint(EXPERIMENTAL_LABEL, EXPERIMENTAL_STYLE, has_colors) + " "
    } else {
        String::new()
    };
    format!(
        "  {short_name}{name}{placeholder}{gap}{label}{description}",
        name = paint(flag.name, FLAG_STYLE, has_colors),
        gap = " ".repeat(width - flag.calculate_width() + DESCRIPTION_GAP),
        description = flag.description,
    )
}

fn format_usage(has_colors: bool) -> String {
    format!(
        "{heading}\n  {ADDRESS_USAGE}\n  nak {register} | {unregister} | {install} | {uninstall}\n",
        heading = paint("USAGE", HEADING_STYLE, has_colors),
        register = paint("--register", FLAG_STYLE, has_colors),
        unregister = paint("--unregister", FLAG_STYLE, has_colors),
        install = paint("--install", FLAG_STYLE, has_colors),
        uninstall = paint("--uninstall", FLAG_STYLE, has_colors),
    )
}

fn format_usage_error(error: &UsageError, has_colors: bool) -> String {
    format!(
        "{label} {error}\n\n{usage}\nRun 'nak --help' for every option.\n",
        label = paint(ERROR_LABEL, ERROR_STYLE, has_colors),
        usage = format_usage(has_colors),
    )
}

fn format_version() -> String {
    format!("nak {}", format_app_version())
}

fn paint(text: &str, style: &str, has_colors: bool) -> String {
    if has_colors {
        format!("\x1b[{style}m{text}\x1b[0m")
    } else {
        text.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::iter;
    use std::path::PathBuf;

    use super::{Action, FLAGS, Options, PageSize, UsageError, format_help, parse_options};

    const MAX_HELP_COLUMNS: usize = 80;

    fn parse(args: &[&str]) -> Result<Action, UsageError> {
        parse_options(args.iter().map(OsString::from).collect())
    }

    fn expect_options(args: &[&str]) -> Options {
        match parse(args) {
            Ok(Action::Open(options)) => options,
            _ => panic!("{args:?} opens no address"),
        }
    }

    fn find_suggestion(arg: &str) -> Option<&'static str> {
        match parse(&[arg]) {
            Err(UsageError::UnknownFlag { suggestion, .. }) => suggestion,
            _ => panic!("{arg} is a known flag"),
        }
    }

    #[test]
    fn a_link_after_the_sentinel_is_one_address_and_nothing_else() {
        let flag_as_address = expect_options(&["--", "--gpu"]);
        assert_eq!(flag_as_address.address, Some(OsString::from("--gpu")));
        assert!(flag_as_address.name_of_gpu.is_none());
        assert!(expect_options(&["--"]).address.is_none());
        assert!(matches!(
            parse(&["--", "nak://host/app", "--gpu", "x"]),
            Err(UsageError::SecondAddress(_))
        ));
        assert!(matches!(
            parse(&["hello.nak", "--", "other.nak"]),
            Err(UsageError::SecondAddress(_))
        ));
        assert!(matches!(parse(&["hello.nak", "--"]), Err(UsageError::SecondAddress(_))));
        assert!(matches!(
            parse(&["--", "nak://host/app\" --gpu \"x"]),
            Err(UsageError::UnsafeAddress(_))
        ));
        assert!(matches!(
            parse(&["--", "nak://host/app\n--gpu"]),
            Err(UsageError::UnsafeAddress(_))
        ));
    }

    #[test]
    fn a_value_or_an_address_never_starts_with_a_dash() {
        assert!(matches!(
            parse(&["--data-dir", "-x"]),
            Err(UsageError::MissingValue("--data-dir"))
        ));
        assert!(matches!(
            parse(&["--gpu", "--measure-startup"]),
            Err(UsageError::MissingValue("--gpu"))
        ));
        assert!(matches!(parse(&["-x"]), Err(UsageError::UnknownFlag { .. })));
    }

    #[test]
    fn the_app_flag_needs_the_address_of_an_app() {
        assert!(matches!(parse(&["--app"]), Err(UsageError::AppWithoutApp)));
        assert!(matches!(
            parse(&["--app", "About:Settings"]),
            Err(UsageError::AppWithoutApp)
        ));
        assert!(expect_options(&["--app", "hello.nak"]).is_app_mode);
        assert!(expect_options(&["--app", "--", "nak://host/app"]).is_app_mode);
        assert!(!expect_options(&["hello.nak"]).is_app_mode);
    }

    #[test]
    fn the_data_dir_flag_needs_a_path() {
        assert!(matches!(parse(&["--data-dir", ""]), Err(UsageError::MissingValue(_))));
        assert!(matches!(parse(&["--data-dir"]), Err(UsageError::MissingValue(_))));
        let options = expect_options(&["--data-dir", "profile", "hello.nak"]);
        assert_eq!(options.data_dir, Some(PathBuf::from("profile")));
        assert_eq!(options.address, Some(OsString::from("hello.nak")));
    }

    // Catches a frame log file or a resize run that the parser drops, a resize run that takes the address as its
    // value, a frame log with no file, and a second frame log that replaces the first.
    #[test]
    fn the_frame_log_takes_one_file_and_the_resize_run_takes_no_value() {
        let options = expect_options(&["--frame-log", "frames.tsv", "--measure-resize", "dashboard.nak"]);
        assert_eq!(options.frame_log, Some(PathBuf::from("frames.tsv")));
        assert!(options.measure_resize);
        assert_eq!(options.address, Some(OsString::from("dashboard.nak")));
        assert!(matches!(
            parse(&["--frame-log", "--measure-resize"]),
            Err(UsageError::MissingValue("--frame-log"))
        ));
        assert!(matches!(
            parse(&["--frame-log", "a.tsv", "--frame-log", "b.tsv"]),
            Err(UsageError::RepeatedFlag("--frame-log"))
        ));
    }

    // Catches a page size with a zero side, a missing side or a side past u16 that the parser takes, and a page
    // size or a window flag that a screenshot run drops without a word
    #[test]
    fn a_screenshot_takes_a_page_size_and_refuses_the_flags_of_a_window() {
        let options = expect_options(&["--screenshot", "page.png", "--size", "640x480", "hello.nak"]);
        assert_eq!(options.screenshot, Some(PathBuf::from("page.png")));
        assert_eq!(
            options.page_size,
            Some(PageSize {
                width: 640,
                height: 480
            })
        );
        assert_eq!(options.address, Some(OsString::from("hello.nak")));
        for size in ["0x480", "640x0", "640", "640x", "640x480x2", "70000x480"] {
            assert!(
                matches!(
                    parse(&["--screenshot", "page.png", "--size", size]),
                    Err(UsageError::InvalidValue {
                        name_of_flag: "--size",
                        ..
                    })
                ),
                "{size}"
            );
        }
        assert!(matches!(
            parse(&["--size", "640x480", "hello.nak"]),
            Err(UsageError::SizeWithoutScreenshot)
        ));
        assert!(matches!(
            parse(&["--measure-startup", "--screenshot", "page.png"]),
            Err(UsageError::WindowFlagWithScreenshot("--measure-startup"))
        ));
    }

    // Catches a scale the parser takes outside 0.25 to 10 or from text that is no number, a factor that loses its
    // thousandths, a scale that a run with a window refuses, an image whose size rounds down, a side past u16 that wraps,
    // and an image with a side of 0 pixels
    #[test]
    fn a_window_and_a_screenshot_take_a_display_scale_from_a_quarter_to_ten() {
        for (factor, permille) in [("1.25", 1250), ("0.25", 250), ("10", 10_000), ("1.0834", 1083)] {
            let options = expect_options(&["--screenshot", "page.png", "--scale", factor]);
            assert_eq!(options.scale_permille, Some(permille), "{factor}");
        }
        for factor in ["0.2", "10.5", "x", "NaN", "inf", "1,25"] {
            assert!(
                matches!(
                    parse(&["--screenshot", "page.png", "--scale", factor]),
                    Err(UsageError::InvalidValue {
                        name_of_flag: "--scale",
                        ..
                    })
                ),
                "{factor}"
            );
        }
        let options = expect_options(&["--scale", "1.25", "hello.nak"]);
        assert_eq!(options.scale_permille, Some(1250));
        let to_device = |[width, height]: [u16; 2], scale_permille| {
            let device = PageSize { width, height }.to_device(scale_permille);
            device.map(|size| [size.width, size.height])
        };
        assert_eq!(to_device([1282, 800], 1250), Some([1603, 1000]));
        assert_eq!(to_device([60_000, 800], 1250), None);
        assert_eq!(to_device([1, 1], 250), Some([1, 1]));
    }

    #[test]
    fn help_and_version_before_the_sentinel_win_over_any_error() {
        assert!(matches!(parse(&["--gpu", "--help"]), Ok(Action::PrintHelp)));
        assert!(matches!(parse(&["--data-dir", "-h"]), Ok(Action::PrintHelp)));
        assert!(matches!(
            parse(&["--present", "vsync", "a.nak", "b.nak", "--help"]),
            Ok(Action::PrintHelp)
        ));
        assert!(matches!(parse(&["--register", "-V"]), Ok(Action::PrintVersion)));
        assert!(matches!(
            parse(&["hello.nak", "--", "--help"]),
            Err(UsageError::SecondAddress(_))
        ));
        assert_eq!(expect_options(&["--", "-h"]).address, Some(OsString::from("-h")));
    }

    #[test]
    fn the_system_flags_act_only_when_alone() {
        assert!(matches!(parse(&["--register"]), Ok(Action::Register)));
        assert!(matches!(parse(&["--unregister"]), Ok(Action::Unregister)));
        assert!(matches!(parse(&["--install"]), Ok(Action::Install)));
        assert!(matches!(parse(&["--uninstall"]), Ok(Action::Uninstall)));
        for name_of_flag in ["--register", "--unregister", "--install", "--uninstall"] {
            assert!(matches!(
                parse(&["hello.nak", name_of_flag]),
                Err(UsageError::SystemFlagWithArguments(name)) if name == name_of_flag
            ));
        }
        assert!(matches!(parse(&["--", "--register"]), Ok(Action::Open(_))));
        assert!(matches!(parse(&["--", "--install"]), Ok(Action::Open(_))));
    }

    #[test]
    fn a_short_flag_is_matched_by_case_and_a_long_one_by_spelling() {
        assert_eq!(find_suggestion("-v"), Some("-V"));
        assert_eq!(find_suggestion("-H"), Some("-h"));
        assert_eq!(find_suggestion("-x"), None);
        assert_eq!(find_suggestion("-gpu"), Some("--gpu"));
        assert_eq!(find_suggestion("--gpuu"), Some("--gpu"));
    }

    #[test]
    fn every_line_of_the_help_fits_in_80_columns() {
        for line in format_help(false).lines() {
            assert!(line.chars().count() <= MAX_HELP_COLUMNS, "{line}");
        }
    }

    #[test]
    fn the_flag_table_names_each_flag_once_and_every_placeholder_is_read() {
        for (at, flag) in FLAGS.iter().enumerate() {
            assert!(FLAGS[..at].iter().all(|earlier| earlier.id != flag.id), "{}", flag.name);
            let args: Vec<&str> = iter::once(flag.name).chain(flag.placeholder.map(|_| "x")).collect();
            assert!(
                !matches!(parse(&args), Err(UsageError::MissingValue(_))),
                "{}",
                flag.name
            );
        }
    }
}
