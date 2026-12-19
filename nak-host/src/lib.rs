mod bundle;
mod cli;
mod color_field;
mod console;
mod crash_report;
mod data_dir;
#[cfg(feature = "e2e-test")]
mod e2e;
mod encoded_images;
mod frame_log;
mod glyphs;
mod gpu_primitive;
mod input_region;
mod layout;
mod link;
mod local_files;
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
mod theme;
mod tooltip;
mod typed_address;
mod update;
mod view;
mod window;

#[cfg(test)]
#[path = "../build/changelog.rs"]
mod build_changelog;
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

#[cfg(all(feature = "e2e-test", not(debug_assertions)))]
compile_error!("the e2e-test feature serves the end-to-end tests of nak and does not build in a release");

/// Running version of `nak`, overridable via `NAK_E2E_VERSION` under the `e2e-test` feature.
#[cfg(not(feature = "e2e-test"))]
pub(crate) const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(feature = "e2e-test")]
pub(crate) const APP_VERSION: &str = match option_env!("NAK_E2E_VERSION") {
    Some(version) => version,
    None => env!("CARGO_PKG_VERSION"),
};

/// The target of the `nak-<target>.zlib` that this exe updates from, set by the release build. A build without it does
/// not check for updates on its own.
pub(crate) const UPDATE_TARGET: Option<&str> = match option_env!("NAK_UPDATE_TARGET") {
    Some(target) if !target.is_empty() => Some(target),
    _ => None,
};

const RELEASE_DATE: Option<&str> = match option_env!("NAK_RELEASE_DATE") {
    Some(date) if !date.is_empty() => Some(date),
    _ => None,
};

const BUILD_COMMIT: Option<&str> = match option_env!("NAK_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};

pub(crate) fn format_app_version() -> String {
    match (RELEASE_DATE, BUILD_COMMIT) {
        (Some(date), _) => format!("{APP_VERSION} ({date})"),
        (None, Some(commit)) => format!("{APP_VERSION} (dev {commit})"),
        (None, None) => APP_VERSION.to_owned(),
    }
}
