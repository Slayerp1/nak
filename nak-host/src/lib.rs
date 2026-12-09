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

#[cfg(all(feature = "update-e2e-test", not(debug_assertions)))]
compile_error!("the update-e2e-test feature serves the end-to-end test of the updater and does not build in a release");

/// Running version of `nak`, overridable via `NAK_E2E_VERSION` under the `update-e2e-test` feature.
#[cfg(not(feature = "update-e2e-test"))]
pub(crate) const APP_VERSION: &str = env!("CARGO_PKG_VERSION");
#[cfg(feature = "update-e2e-test")]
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

/// The short commit of a release build without a tag, which tells two builds of one version apart.
const BUILD_COMMIT: Option<&str> = match option_env!("NAK_COMMIT") {
    Some(commit) if !commit.is_empty() => Some(commit),
    _ => None,
};

/// The version with the release date of a tagged build or the commit of a dev build, `0.1.0 (dev 1c609489)`.
pub(crate) fn format_app_version() -> String {
    match (RELEASE_DATE, BUILD_COMMIT) {
        (Some(date), _) => format!("{APP_VERSION} ({date})"),
        (None, Some(commit)) => format!("{APP_VERSION} (dev {commit})"),
        (None, None) => APP_VERSION.to_owned(),
    }
}
