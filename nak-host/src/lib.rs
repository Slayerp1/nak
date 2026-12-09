mod cli;
mod console;
mod crash_report;
mod data_dir;
mod encoded_images;
mod frame_log;
mod glyphs;
mod gpu_primitive;
mod input_region;
mod layout;
mod link;
mod net;
mod os;
mod pages;
mod pins;
mod renderer;
mod sandbox;
mod scale;
mod screenshot;
mod scroll;
mod settings;
mod shell;
mod symbols;
mod text_edit;
mod tooltip;
mod typed_address;
mod update;
mod view;
mod window;

#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzz;
#[cfg(test)]
mod measure;
#[cfg(test)]
mod pipeline;
#[cfg(test)]
mod sim_world;

#[doc(hidden)]
pub use cli::run;

pub(crate) const RELEASE_DATE: Option<&str> = match option_env!("NAK_RELEASE_DATE") {
    Some(date) if !date.is_empty() => Some(date),
    _ => None,
};

/// The target of the `nak-<target>.zlib` that this exe updates from, set by the release build. A build without it does
/// not check for updates on its own.
pub(crate) const UPDATE_TARGET: Option<&str> = match option_env!("NAK_UPDATE_TARGET") {
    Some(target) if !target.is_empty() => Some(target),
    _ => None,
};
