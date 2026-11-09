#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

pub mod atlas;
pub mod layout;
pub mod os_startup;
pub mod renderer;
pub mod sandbox;
pub mod shell;
pub mod view;
pub mod window;

#[cfg(test)]
mod measure;
#[cfg(test)]
mod pipeline;

use std::env;
use std::ffi::OsString;
use std::fs;
use std::path::PathBuf;
use std::process::ExitCode;
use std::thread;

use ash::vk;
use winit::event_loop::{ControlFlow, EventLoop};

use crate::os_startup::StartupTimer;
use crate::renderer::VulkanBase;
use crate::sandbox::{NakInstance, verify_nak};
use crate::shell::Shell;
use crate::view::{View, read_symbols};
use crate::window::{App, VulkanStartup};

const USAGE: &str = "usage: nak <file.nak> [--present fifo|mailbox|immediate] [--measure-startup]";
const USAGE_EXIT_CODE: u8 = 2;

fn main() -> ExitCode {
    let timer = StartupTimer::start();
    // @SAFETY No other thread exists yet, so the environment writes inside prepare race no reader
    unsafe { os_startup::prepare() };
    let Some(options) = parse_options(env::args_os().skip(1)) else {
        eprintln!("{USAGE}");
        os_startup::show_failure(USAGE);
        return ExitCode::from(USAGE_EXIT_CODE);
    };
    match run(options, timer) {
        Ok(()) => ExitCode::SUCCESS,
        Err(message) => {
            eprintln!("nak: {message}");
            os_startup::show_failure(&message);
            ExitCode::FAILURE
        }
    }
}

fn run(options: Options, mut timer: StartupTimer) -> Result<(), String> {
    let image = fs::read(&options.path)
        .map_err(|error| format!("cannot read {}: {error}", options.path.display()))?;
    let verified = verify_nak(&image)
        .map_err(|error| format!("{} fails verification: {error:?}", options.path.display()))?;
    timer.mark("verified");
    // @PERF The 4 GB reservation runs before the Vulkan worker exists, so on Linux the loader's page faults never wait on mmap_lock behind it
    let instance = NakInstance::new(&verified)
        .map_err(|error| format!("cannot reserve the guest sandbox: {error}"))?;

    let validation = cfg!(debug_assertions) && !options.measure_startup;
    let mut worker_timer = timer.split();
    let worker = thread::spawn(move || VulkanStartup {
        base: VulkanBase::create(validation, &mut worker_timer),
        timer: worker_timer,
    });
    let view = View::new(image, instance, read_symbols(&options.path));
    let file_name = options
        .path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    let shell = Shell::new(view, file_name);

    let event_loop = match EventLoop::new() {
        Ok(event_loop) => event_loop,
        Err(error) => {
            let _ = worker.join();
            return Err(format!("cannot open the event loop: {error}"));
        }
    };
    event_loop.set_control_flow(ControlFlow::Wait);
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

struct Options {
    path: PathBuf,
    present_mode: vk::PresentModeKHR,
    measure_startup: bool,
}

fn parse_options(mut args: impl Iterator<Item = OsString>) -> Option<Options> {
    let mut path = None;
    let mut present_mode = vk::PresentModeKHR::MAILBOX;
    let mut measure_startup = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("--measure-startup") => measure_startup = true,
            Some("--present") => {
                present_mode = match args.next()?.to_str()? {
                    "fifo" => vk::PresentModeKHR::FIFO,
                    "mailbox" => vk::PresentModeKHR::MAILBOX,
                    "immediate" => vk::PresentModeKHR::IMMEDIATE,
                    _ => return None,
                }
            }
            Some(flag) if flag.starts_with('-') => return None,
            _ if path.is_none() => path = Some(PathBuf::from(arg)),
            _ => return None,
        }
    }
    Some(Options {
        path: path?,
        present_mode,
        measure_startup,
    })
}
