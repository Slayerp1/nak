//! Host operating system boundary for the folder of user data, the file manager and the handlers of addresses.
//! Finds the data home of the platform, restricts the data folder and its files to the owner on Linux, hands a file or
//! folder to the file manager, and opens an address of the web or of mail in the handler of the system.

use std::thread;

use crate::link::external::{MAIL_SCHEME, WEB_SCHEME, is_printable_ascii};

pub use os::{find_data_home, open_in_shell, restrict_dir_to_owner, restrict_file_to_owner};
#[cfg(test)]
pub use test_opener::take_opened_urls;

const OPENER_THREAD_NAME: &str = "nak-opener";
#[cfg(any(target_os = "linux", test))]
const MISSING_TOOL_EXIT: i32 = 3;

/// Opens `url` in the handler of the system on a separate thread, which calls `done` with the result of the open. A text
/// that is not an address of the web or of mail in printable ASCII, and a thread that fails to start, return an error
/// here and do not call `done`. A test build keeps the address for `take_opened_urls` and does not call `done`.
pub fn open_external_url(
    url: &str,
    activation_token: Option<&str>,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) -> Result<(), String> {
    // @SECURITY The verb open of the shell also runs programs and opens paths, so only an address of the two schemes in
    // printable ASCII reaches it
    let is_address = [WEB_SCHEME, MAIL_SCHEME]
        .iter()
        .any(|scheme| url.starts_with(scheme))
        && url.bytes().all(is_printable_ascii);
    if !is_address {
        return Err(format!(
            "cannot open {url:?}, which is not an address of the web or of mail"
        ));
    }
    if cfg!(test) {
        #[cfg(test)]
        test_opener::record_url(url);
        return Ok(());
    }
    let open = os::prepare_open(url.to_owned(), activation_token.map(str::to_owned));
    thread::Builder::new()
        .name(OPENER_THREAD_NAME.to_owned())
        .spawn(move || done(open()))
        .map(drop)
        .map_err(|error| format!("cannot start a thread to open {url}, {error}"))
}

#[cfg(any(target_os = "linux", test))]
enum LauncherOutcome {
    NotStarted(String),
    Exited(i32),
    Signaled,
}

// The result of an open after `launcher` ended with `outcome`, or `None` when the next launcher tries the address. Only a
// launcher that did not start or that lacked a tool lets the next one try, since any other end may follow a handler that
// already opened a window
#[cfg(any(target_os = "linux", test))]
fn judge_launcher(
    launcher: &str,
    url: &str,
    outcome: LauncherOutcome,
    is_last: bool,
) -> Option<Result<(), String>> {
    let error = match outcome {
        LauncherOutcome::Exited(0) => return Some(Ok(())),
        LauncherOutcome::NotStarted(_) | LauncherOutcome::Exited(MISSING_TOOL_EXIT) if !is_last => {
            return None;
        }
        LauncherOutcome::NotStarted(error) => format!("{launcher} did not start, {error}"),
        LauncherOutcome::Exited(code) => format!("{launcher} ended with the exit code {code}"),
        LauncherOutcome::Signaled => format!("{launcher} ended by a signal"),
    };
    Some(Err(format!("cannot open {url}, {error}")))
}

#[cfg(windows)]
mod os {
    use std::env;
    use std::fs::{DirBuilder, OpenOptions};
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;

    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::{
        SEE_MASK_FLAG_LOG_USAGE, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC, SHELLEXECUTEINFOW,
        ShellExecuteExW, ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    const DATA_HOME_VARIABLE: &str = "LOCALAPPDATA";
    const SHELL_OPEN_OPERATION: &str = "open";
    const SHELL_EXECUTE_ERROR_LIMIT: usize = 32;

    pub fn find_data_home() -> Result<PathBuf, String> {
        env::var_os(DATA_HOME_VARIABLE)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| format!("{DATA_HOME_VARIABLE} is not set"))
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder
    }

    pub fn open_in_shell(path: &Path) -> Result<(), String> {
        let operation = encode_wide(SHELL_OPEN_OPERATION);
        let file: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // @SAFETY Both strings end in a null and outlive the call, and the window, the parameters and the directory may be null
        let instance = unsafe {
            ShellExecuteW(
                ptr::null_mut(),
                operation.as_ptr(),
                file.as_ptr(),
                ptr::null(),
                ptr::null(),
                SW_SHOWNORMAL,
            )
        };
        if instance as usize > SHELL_EXECUTE_ERROR_LIMIT {
            return Ok(());
        }
        let error = io::Error::last_os_error();
        Err(format!("cannot open {}: {error}", path.display()))
    }

    // A handler can take long to start, and the Outlook of the Store held the calling thread for 398 ms on a mailto. So the
    // call runs on a separate thread that opens a COM apartment, as the page of ShellExecuteW asks
    pub(super) fn prepare_open(
        url: String,
        _activation_token: Option<String>,
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        move || execute_address(&url)
    }

    fn execute_address(url: &str) -> Result<(), String> {
        let apartment = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // @SAFETY The reserved pointer is null, and the thread ends its apartment below only when this call opened it
        let opened_com = unsafe { CoInitializeEx(ptr::null(), apartment) } >= 0;
        let verb = encode_wide(SHELL_OPEN_OPERATION);
        let file = encode_wide(url);
        // SEE_MASK_NOASYNC is for a thread without a message loop that ends after the call. Windows applies it to a file
        // and does not apply it to an address, so an address opens the same way with it
        let mut info = SHELLEXECUTEINFOW {
            cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
            fMask: SEE_MASK_NOASYNC | SEE_MASK_FLAG_NO_UI | SEE_MASK_FLAG_LOG_USAGE,
            lpVerb: verb.as_ptr(),
            lpFile: file.as_ptr(),
            nShow: SW_SHOWNORMAL,
            ..SHELLEXECUTEINFOW::default()
        };
        // @SAFETY The structure names its own size, both strings end in a null and outlive the call, and every other
        // pointer and handle is null
        let is_opened = unsafe { ShellExecuteExW(&mut info) } != 0;
        let error = io::Error::last_os_error();
        if opened_com {
            // @SAFETY This thread opened its apartment above and ends it once
            unsafe { CoUninitialize() };
        }
        match (is_opened, error.raw_os_error()) {
            (true, _) => Ok(()),
            (false, Some(0) | None) => Err(format!(
                "cannot open {url}, the shell returned the code {}",
                info.hInstApp as usize
            )),
            (false, _) => Err(format!("cannot open {url}, {error}")),
        }
    }

    fn encode_wide(text: &str) -> Vec<u16> {
        text.encode_utf16().chain([0]).collect()
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::env;
    use std::fs::{DirBuilder, OpenOptions};
    use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::thread;

    use super::{LauncherOutcome, judge_launcher};
    use crate::link::external::MAIL_SCHEME;
    use crate::os::portal::{self, OpenUriError};

    const OWNER_FILE_MODE: u32 = 0o600;
    const OWNER_DIR_MODE: u32 = 0o700;
    const DATA_HOME_IN_HOME: &str = ".local/share";
    const FILE_OPENER: &str = "xdg-open";
    const MAIL_LAUNCHER: &str = "xdg-email";
    const ACTIVATION_TOKEN_VARIABLE: &str = "XDG_ACTIVATION_TOKEN";

    pub fn find_data_home() -> Result<PathBuf, String> {
        let xdg_data_home = env::var_os("XDG_DATA_HOME").map(PathBuf::from);
        if let Some(dir) = xdg_data_home.filter(|dir| dir.is_absolute()) {
            return Ok(dir);
        }
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or("HOME is not set")?;
        Ok(home.join(DATA_HOME_IN_HOME))
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options.mode(OWNER_FILE_MODE)
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder.mode(OWNER_DIR_MODE)
    }

    pub fn open_in_shell(path: &Path) -> Result<(), String> {
        let mut opener = Command::new(FILE_OPENER)
            .arg(path)
            .spawn()
            .map_err(|error| {
                format!("cannot open {} with {FILE_OPENER}: {error}", path.display())
            })?;
        thread::spawn(move || opener.wait());
        Ok(())
    }

    // The bus path and the uid are read on the calling thread, since the Vulkan worker can remove a variable while the
    // thread of the open runs
    pub(super) fn prepare_open(
        url: String,
        activation_token: Option<String>,
    ) -> impl FnOnce() -> Result<(), String> + Send + 'static {
        let bus_path = portal::find_session_bus();
        // @SAFETY getuid does not take an argument and cannot fail
        let uid = unsafe { libc::getuid() };
        move || {
            let token = activation_token.as_deref();
            let portal_error = match &bus_path {
                Some(bus_path) => match portal::open_uri(bus_path, uid, &url, token) {
                    Ok(()) => return Ok(()),
                    Err(OpenUriError::Failed(line)) => return Err(line),
                    Err(OpenUriError::Unavailable(reason)) => reason,
                },
                None => "the session bus is not set".to_owned(),
            };
            run_launchers(&url, token).map_err(|line| format!("{line}, and {portal_error}"))
        }
    }

    fn run_launchers(url: &str, activation_token: Option<&str>) -> Result<(), String> {
        let launchers: &[&str] = if url.starts_with(MAIL_SCHEME) {
            &[MAIL_LAUNCHER, FILE_OPENER]
        } else {
            &[FILE_OPENER]
        };
        for (at, launcher) in launchers.iter().enumerate() {
            let mut command = Command::new(launcher);
            command
                .arg(url)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null());
            if let Some(token) = activation_token {
                command.env(ACTIVATION_TOKEN_VARIABLE, token);
            }
            let outcome = match command.status() {
                Ok(status) => status
                    .code()
                    .map_or(LauncherOutcome::Signaled, LauncherOutcome::Exited),
                Err(error) => LauncherOutcome::NotStarted(error.to_string()),
            };
            if let Some(result) = judge_launcher(launcher, url, outcome, at + 1 == launchers.len())
            {
                return result;
            }
        }
        Err(format!(
            "cannot open {url}, a launcher of the desktop is missing"
        ))
    }
}

#[cfg(test)]
mod test_opener {
    use std::cell::RefCell;

    thread_local! {
        static OPENED_URLS: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub fn record_url(url: &str) {
        OPENED_URLS.with_borrow_mut(|urls| urls.push(url.to_owned()));
    }

    pub fn take_opened_urls() -> Vec<String> {
        OPENED_URLS.take()
    }
}

#[cfg(test)]
mod tests;
