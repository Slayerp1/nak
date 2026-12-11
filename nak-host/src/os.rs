#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("nak builds for Windows and Linux");

pub mod associations;
pub mod clipboard;
#[cfg(target_os = "linux")]
mod dbus;
pub mod desktop;
pub mod environment;
pub mod files;
pub mod fonts;
pub mod install;
pub mod pacer;
pub mod picture_window;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(windows)]
mod registry;
#[cfg(target_os = "linux")]
mod rtkit;
pub mod socket;
pub mod startup;
pub mod thread_time;
