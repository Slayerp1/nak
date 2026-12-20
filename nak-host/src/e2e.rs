//! Test seams of the end-to-end tests of nak, compiled only in debug builds with the `e2e-test` feature. Ends nak with the
//! harness, keeps loads on one transport, logs the banner and the context menus of the active View and presses its
//! Updates and Reload buttons, and appends the lines that the seams of the updater log to the status log of the harness.

use std::env;
use std::fs::OpenOptions;
use std::io::{self, Write};
use std::process;
use std::sync::Mutex;
use std::sync::atomic::{AtomicU8, Ordering};
use std::thread;

use crate::crash_report::ignore_poison;
use crate::net::Transports;

const STATUS_LOG_VARIABLE: &str = "NAK_E2E_STATUS_LOG";
const AUTO_BANNER_VARIABLE: &str = "NAK_E2E_AUTO_BANNER";
const TRANSPORT_VARIABLE: &str = "NAK_E2E_TRANSPORT";

static BANNER_PRESSES: AtomicU8 = AtomicU8::new(0);
static LAST_BANNER_LINE: Mutex<String> = Mutex::new(String::new());
static LAST_WINDOW_LINE: Mutex<String> = Mutex::new(String::new());
static LAST_MENU_LINE: Mutex<String> = Mutex::new(String::new());

pub struct BannerLine<'a> {
    pub address: &'a str,
    pub view_serial: u64,
    pub banner: Option<&'a str>,
    pub has_updates: bool,
}

pub enum BannerPress {
    Updates,
    OpenFailedAddress,
    Reload,
}

/// With `NAK_E2E_STATUS_LOG`, ends nak at the end of stdin, which every OS reaches when the harness exits or is killed.
pub fn exit_at_end_of_stdin() {
    if env::var_os(STATUS_LOG_VARIABLE).is_none() {
        return;
    }
    thread::spawn(|| {
        let _ = io::copy(&mut io::stdin().lock(), &mut io::sink());
        process::exit(0);
    });
}

pub fn read_transports() -> Option<Transports> {
    match env::var(TRANSPORT_VARIABLE).ok()?.as_str() {
        "quic" => Some(Transports::QUIC_ONLY),
        "tcp" => Some(Transports::TCP_ONLY),
        _ => None,
    }
}

/// Logs the active View at each change, from the first banner on.
pub fn write_banner_line(line: &BannerLine<'_>) {
    let text = format!(
        "page={}|view={}|banner={}|updates_button={}\n",
        line.address,
        line.view_serial,
        line.banner.unwrap_or("none"),
        u8::from(line.has_updates)
    );
    append_changed_line(&LAST_BANNER_LINE, text, line.banner.is_some());
}

/// Logs the title, the tabs and the Views of the window and the rect of the active View against the window at each
/// change.
pub fn write_window_line(line: String) {
    append_changed_line(&LAST_WINDOW_LINE, line, true);
}

/// Logs the context menus of the active View and the visible parts of its elements that take the right click and of
/// its text inputs, in the pixels of the window, with the texts of those inputs and the input in edit, at each change.
pub fn write_menu_line(line: String) {
    append_changed_line(&LAST_MENU_LINE, line, true);
}

/// With `NAK_E2E_AUTO_BANNER`, presses Updates on a banner that offers it, opens the failed address on the Updates page
/// it opened and presses Reload of the first tab once that load fails too. A banner without Updates gets Reload only.
pub fn takes_banner_press(line: &BannerLine<'_>) -> Option<BannerPress> {
    env::var_os(AUTO_BANNER_VARIABLE)?;
    let is_on_updates = line.address == "about:updates";
    let (next, press) = match BANNER_PRESSES.load(Ordering::Relaxed) {
        0 if line.has_updates => (1, BannerPress::Updates),
        0 if line.banner.is_some() => (3, BannerPress::Reload),
        1 if is_on_updates && line.banner.is_none() => (2, BannerPress::OpenFailedAddress),
        2 if is_on_updates && line.banner.is_some() => (3, BannerPress::Reload),
        _ => return None,
    };
    BANNER_PRESSES.store(next, Ordering::Relaxed);
    Some(press)
}

/// Appends `line` when it differs from the line in `last`, from the first line whose subject `is_shown` on.
pub fn append_changed_line(last: &Mutex<String>, line: String, is_shown: bool) {
    let mut last = ignore_poison(last.lock());
    if *last == line || (last.is_empty() && !is_shown) {
        return;
    }
    append_line(&line);
    *last = line;
}

pub fn append_line(line: &str) {
    let Some(path) = env::var_os(STATUS_LOG_VARIABLE) else {
        return;
    };
    let written = OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
        .and_then(|mut file| file.write_all(line.as_bytes()));
    if let Err(error) = written {
        let _ = writeln!(io::stderr(), "cannot write the status log: {error}");
    }
}
