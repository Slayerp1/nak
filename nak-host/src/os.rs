#[cfg(not(any(windows, target_os = "linux")))]
compile_error!("nak builds for Windows and Linux");

pub mod associations;
pub mod clipboard;
pub mod desktop;
pub mod files;
pub mod startup;
