//! Crash reports of the Host, for a panic outside decoder code and for a fault the JIT cannot hand to its guest. A
//! release build runs without a console, so the report file and its dialog are the one trace a crash leaves.

#![forbid(unsafe_code)]

use std::cell::Cell;
use std::env;
use std::fs::{self, DirBuilder, OpenOptions};
use std::io::{self, Write};
use std::panic::{self, PanicHookInfo};
use std::path::{Path, PathBuf};
use std::process;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{LockResult, Mutex, PoisonError};
use std::thread;
use std::time::{SystemTime, UNIX_EPOCH};

use crate::data_dir::{CRASH_REPORT_PREFIX, CRASH_REPORT_SUFFIX};
use crate::encoded_images;
use crate::format_app_version;
use crate::os::files::{restrict_dir_to_owner, restrict_file_to_owner};

const ISSUES_URL: &str = "https://github.com/nak-labs/nak/issues";

static CRASH_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);
static IS_REPORT_CLAIMED: AtomicBool = AtomicBool::new(false);
static SHOWS_DIALOG: AtomicBool = AtomicBool::new(true);

thread_local! {
    static WRITES_REPORT: Cell<bool> = const { Cell::new(false) };
}

pub fn set_crash_dir(dir: PathBuf) {
    *ignore_poison(CRASH_DIR.lock()) = Some(dir);
}

pub fn set_shows_dialog(shows_dialog: bool) {
    SHOWS_DIALOG.store(shows_dialog, Ordering::Relaxed);
}

/// Ends the process on a panic of any thread once it wrote a crash report and printed the message of the default hook.
/// A panic inside `guard_decoder_code` breaks the one picture it reads and leaves the process running.
pub fn install_panic_hook() {
    let print_message = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if encoded_images::claim_decoder_panic() {
            return;
        }
        claim_report();
        let report = format_panic_report(info);
        // The file comes first, since the message of the default hook blocks on a stderr that nobody reads
        let written = write_report_file(&report);
        show_report_and_abort(written, &report, || print_message(info));
    }));
}

#[cfg(target_arch = "x86_64")]
pub fn abort_with_report(report: &str) -> ! {
    claim_report();
    let written = write_report_file(report);
    show_report_and_abort(written, report, || {})
}

/// The guard of a lock or of a wait on a condition variable, also after a holder panicked. A panic outside decoder code
/// ends the process before another thread sees the lock again, and decoder code does not take a lock of the Host.
pub fn ignore_poison<G>(locked: LockResult<G>) -> G {
    locked.unwrap_or_else(PoisonError::into_inner)
}

/// A second panic on the thread that writes a report ends the process at once, and a crash of another thread waits
/// while the first one writes its report and ends the process.
fn claim_report() {
    if WRITES_REPORT.replace(true) {
        process::abort();
    }
    if IS_REPORT_CLAIMED.swap(true, Ordering::SeqCst) {
        loop {
            thread::park();
        }
    }
}

fn write_report_file(report: &str) -> Result<PathBuf, String> {
    let seconds = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |since| since.as_secs());
    let process_id = process::id();
    let file_name = format!("{CRASH_REPORT_PREFIX}{seconds}-{process_id}{CRASH_REPORT_SUFFIX}");
    // A crash while the folder is set again writes to the temporary folder, so the report does not wait on the lock
    let crash_dir = CRASH_DIR.try_lock().ok().and_then(|dir| dir.clone());
    crash_dir
        .and_then(|dir| write_report(&dir, &file_name, report).ok())
        .map_or_else(|| write_report(&env::temp_dir(), &file_name, report), Ok)
}

fn write_report(dir: &Path, file_name: &str, report: &str) -> Result<PathBuf, String> {
    let path = dir.join(file_name);
    // @SECURITY The name is predictable inside a shared temp folder, so the report does not follow a planted symlink
    // or replace a file
    let describe = |error: io::Error| format!("could not write the report to {}: {error}", path.display());
    let mut file = restrict_dir_to_owner(DirBuilder::new().recursive(true))
        .create(dir)
        .and_then(|()| restrict_file_to_owner(OpenOptions::new().write(true).create_new(true)).open(&path))
        .map_err(describe)?;
    if let Err(error) = file.write_all(report.as_bytes()) {
        drop(file);
        let _ = fs::remove_file(&path);
        return Err(describe(error));
    }
    Ok(path)
}

fn show_report_and_abort(written: Result<PathBuf, String>, report: &str, print_message: impl FnOnce()) -> ! {
    let message = match written {
        Ok(path) => format!(
            "nak has crashed. A report was written to {}. Please attach this file to a bug report at {ISSUES_URL}.",
            path.display()
        ),
        Err(error) => format!("nak has crashed and {error}\n{report}"),
    };
    let shows_dialog = SHOWS_DIALOG.load(Ordering::Relaxed);
    crate::os::startup::report_failure(&message, shows_dialog, |_| {
        print_message();
        let _ = writeln!(io::stderr(), "{message}");
    });
    process::abort()
}

fn format_panic_report(info: &PanicHookInfo<'_>) -> String {
    let thread = thread::current();
    let location = info.location().map_or_else(
        || "unknown".to_owned(),
        |location| format!("{}:{}:{}", location.file(), location.line(), location.column()),
    );
    [
        format!("nak {}", format_app_version()),
        format!("os {} {}", env::consts::OS, env::consts::ARCH),
        format!("thread {}", thread.name().unwrap_or("without a name")),
        format!("panic at {location}"),
        format!("message {}", info.payload_as_str().unwrap_or("a panic without a text")),
    ]
    .join("\n")
}

#[cfg(test)]
pub(crate) mod tests {
    use std::fs;
    use std::process::Command;

    use super::*;
    use crate::data_dir::tests::TempDir;

    const CHILD_CRASH_DIR: &str = "NAK_TEST_CRASH_DIR";
    const TEST_PATH: &str = "crash_report::tests::a_panic_outside_decoder_code_writes_one_report_and_ends_the_process";
    const PANIC_TEXT: &str = "a panic of the crash report test";

    pub(crate) fn prepare_crashing_child() -> bool {
        let Some(dir) = env::var_os(CHILD_CRASH_DIR) else {
            return false;
        };
        set_crash_dir(PathBuf::from(dir));
        set_shows_dialog(false);
        install_panic_hook();
        true
    }

    pub(crate) fn run_crashing_child(test_path: &str) -> String {
        let dir = TempDir::create(&test_path.replace("::", "-"));
        let child = Command::new(env::current_exe().unwrap())
            .args([test_path, "--exact", "--nocapture", "--test-threads=1"])
            .env(CHILD_CRASH_DIR, &dir.path)
            .output()
            .unwrap();
        assert!(!child.status.success());
        let reports: Vec<PathBuf> = fs::read_dir(&dir.path)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .collect();
        assert_eq!(reports.len(), 1);
        fs::read_to_string(&reports[0]).unwrap()
    }

    // Catches a panic in a release build that ends the process without a report, or a report that loses the thread,
    // the location or the message of the panic.
    #[test]
    fn a_panic_outside_decoder_code_writes_one_report_and_ends_the_process() {
        if prepare_crashing_child() {
            panic!("{PANIC_TEXT}");
        }
        let report = run_crashing_child(TEST_PATH);
        assert!(report.contains(&format!("thread {TEST_PATH}")), "{report}");
        assert!(report.contains(&format!("panic at {}", file!())), "{report}");
        assert!(report.contains(&format!("message {PANIC_TEXT}")), "{report}");
    }
}
