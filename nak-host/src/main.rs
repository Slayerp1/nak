#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod atlas;
pub mod data_dir;
pub mod fetch;
pub mod layout;
pub mod os_associations;
pub mod os_startup;
pub mod pages;
pub mod renderer;
pub mod sandbox;
pub mod scroll;
pub mod settings;
pub mod shell;
pub mod symbols;
pub mod text_edit;
pub mod view;
pub mod window;

#[cfg(test)]
mod measure;
#[cfg(test)]
mod pipeline;

use std::env;
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::thread;

use ash::vk;
use winit::event_loop::EventLoop;

use crate::data_dir::{CRASHES_DIR_NAME, DATA_DIR_VARIABLE, find_data_dir};
use crate::os_startup::StartupTimer;
use crate::pages::HostPage;
use crate::renderer::{RendererError, VulkanBase};
use crate::settings::{Settings, SettingsState};
use crate::shell::Shell;
use crate::view::{GuestAddress, View};
use crate::window::{App, VulkanStartup};

const USAGE: &str = "usage: nak [file.nak | nak://host[:port]/name[#key]] [--gpu <part of the name>] [--present fifo|mailbox|immediate] [--engine interpreter|jit] [--data-dir <path>] [--measure-startup]\n       nak --register | --unregister";
const USAGE_EXIT_CODE: u8 = 2;

fn main() -> ExitCode {
    let timer = StartupTimer::start();
    let args: Vec<OsString> = env::args_os().skip(1).collect();
    let result = match args.as_slice() {
        [flag] if flag == "--register" => os_associations::register(),
        [flag] if flag == "--unregister" => os_associations::unregister(),
        _ => {
            let Some(options) = parse_options(args.into_iter()) else {
                eprintln!("{USAGE}");
                os_startup::show_failure(USAGE);
                return ExitCode::from(USAGE_EXIT_CODE);
            };
            // @SAFETY No other thread exists yet, so the environment writes inside prepare race no reader
            let has_display_filter = unsafe { os_startup::prepare(options.name_of_gpu.is_none()) };
            run(options, has_display_filter, timer)
        }
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("nak: {message}");
            os_startup::show_failure(&message);
            ExitCode::FAILURE
        }
    }
}

fn run(options: Options, has_display_filter: bool, mut timer: StartupTimer) -> Result<(), String> {
    if options.uses_interpreter {
        sandbox::request_interpreter();
    }
    let address = options
        .address
        .map(|arg| match arg.to_str() {
            Some(text) => GuestAddress::parse(text),
            None => Ok(GuestAddress::File(PathBuf::from(arg))),
        })
        .transpose()?;
    let mut shell = match address {
        None => Shell::new(View::from_page(HostPage::Home)),
        Some(GuestAddress::File(path)) => Shell::new(open_guest(&path, &mut timer)?),
        Some(GuestAddress::Remote(remote)) => Shell::open_remote(remote),
    };

    let validation = cfg!(debug_assertions) && !options.measure_startup;
    let name_of_gpu = options.name_of_gpu;
    let mut worker_timer = timer.split();
    let worker = thread::spawn(move || {
        let mut base = VulkanBase::create(validation, name_of_gpu.as_deref(), &mut worker_timer);
        if has_display_filter && matches!(base, Err(RendererError::NoSuitableGpu { .. })) {
            // @SAFETY The variable removed is the one prepare set before VK_LOADER_LAYERS_DISABLE, and unsetenv moves only the entries after it, which only the loader reads and only on this thread. Windows also locks its environment block, and glibc from 2.41 keeps getenv safe against unsetenv
            unsafe { os_startup::remove_driver_filter() };
            base = VulkanBase::create(validation, name_of_gpu.as_deref(), &mut worker_timer);
        }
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
    let exe = env::current_exe().ok();
    let data_home = os_startup::find_data_home().ok();
    let data_dir = find_data_dir(
        options.data_dir.as_deref(),
        env::var_os(DATA_DIR_VARIABLE).as_deref(),
        exe.as_deref().and_then(Path::parent),
        data_home.as_deref(),
    );
    if let Some(data_dir) = &data_dir {
        sandbox::set_crash_dir(data_dir.path.join(CRASHES_DIR_NAME));
    }
    let os_defaults = Settings {
        scroll: os_startup::read_scroll_preferences(),
        ..Settings::default()
    };
    let mut settings = SettingsState::read(os_defaults, data_dir);
    settings.reads_os_registration = true;
    shell.set_settings(settings);
    shell.install_wake(event_loop.create_proxy());
    let mut app = App::new(
        shell,
        worker,
        timer,
        options.present_mode,
        options.measure_startup,
    );
    event_loop
        .run_app(&mut app)
        .map_err(|error| format!("the event loop failed: {error}"))?;
    app.take_failure().map_or(Ok(()), Err)
}

fn open_guest(path: &Path, timer: &mut StartupTimer) -> Result<View, String> {
    // @PERF The 4 GB reservation runs before the Vulkan worker exists, so on Linux the loader's page faults never wait on mmap_lock behind it
    let view = View::open_file(path)?;
    timer.mark("verified");
    Ok(view)
}

struct Options {
    address: Option<OsString>,
    name_of_gpu: Option<String>,
    present_mode: Option<vk::PresentModeKHR>,
    uses_interpreter: bool,
    data_dir: Option<PathBuf>,
    measure_startup: bool,
}

fn parse_options(mut args: impl Iterator<Item = OsString>) -> Option<Options> {
    let mut address = None;
    let mut name_of_gpu = None;
    let mut present_mode = None;
    let mut uses_interpreter = false;
    let mut data_dir = None;
    let mut measure_startup = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--measure-startup") => measure_startup = true,
            Some("--gpu") => name_of_gpu = Some(args.next()?.into_string().ok()?),
            Some("--present") => {
                present_mode = Some(match args.next()?.to_str()? {
                    "fifo" => vk::PresentModeKHR::FIFO,
                    "mailbox" => vk::PresentModeKHR::MAILBOX,
                    "immediate" => vk::PresentModeKHR::IMMEDIATE,
                    _ => return None,
                })
            }
            Some("--engine") => {
                uses_interpreter = match args.next()?.to_str()? {
                    "interpreter" => true,
                    "jit" => false,
                    _ => return None,
                }
            }
            Some("--data-dir") => {
                data_dir = Some(PathBuf::from(args.next().filter(|path| !path.is_empty())?))
            }
            // @SECURITY The registered open commands put the file or link after this sentinel, so a crafted link reaches nothing but the address
            Some("--") if address.is_none() => {
                address = args.next();
                if args.next().is_some() {
                    return None;
                }
            }
            Some(flag) if flag.starts_with('-') => return None,
            _ if address.is_none() => address = Some(arg),
            _ => return None,
        }
    }
    let is_unsafe_address = |arg: &OsString| {
        let bytes = arg.as_encoded_bytes();
        bytes
            .iter()
            .any(|&byte| byte == b'"' || byte.is_ascii_control())
    };
    if address.as_ref().is_some_and(is_unsafe_address) {
        return None;
    }
    Some(Options {
        address,
        name_of_gpu,
        present_mode,
        uses_interpreter,
        data_dir,
        measure_startup,
    })
}

#[cfg(test)]
mod tests {
    use std::ffi::OsString;
    use std::path::PathBuf;

    use super::{Options, parse_options};

    fn parse(args: &[&str]) -> Option<Options> {
        parse_options(args.iter().map(OsString::from))
    }

    #[test]
    fn a_link_after_the_sentinel_is_one_address_and_nothing_else() {
        let flag_as_address = parse(&["--", "--gpu"]).unwrap();
        assert_eq!(flag_as_address.address, Some(OsString::from("--gpu")));
        assert!(flag_as_address.name_of_gpu.is_none());
        assert!(parse(&["--", "nak://host/app", "--gpu", "x"]).is_none());
        assert!(parse(&["hello.nak", "--", "other.nak"]).is_none());
        assert!(parse(&["hello.nak", "--"]).is_none());
        assert!(parse(&["--", "nak://host/app\" --gpu \"x"]).is_none());
        assert!(parse(&["--", "nak://host/app\n--gpu"]).is_none());
    }

    #[test]
    fn the_data_dir_flag_needs_a_path() {
        assert!(parse(&["--data-dir", ""]).is_none());
        assert!(parse(&["--data-dir"]).is_none());
        let options = parse(&["--data-dir", "profile", "hello.nak"]).unwrap();
        assert_eq!(options.data_dir, Some(PathBuf::from("profile")));
        assert_eq!(options.address, Some(OsString::from("hello.nak")));
    }
}
