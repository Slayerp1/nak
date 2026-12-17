//! Host operating system boundary for the folder of user data, the file manager and the handlers of addresses.
//! Finds the data home and the downloads folder of the platform, reads the account that owns a folder, restricts the data
//! folder and its files to the owner on Linux, tells a sharing violation of Windows from other file errors, hands a file
//! or folder to the file manager, and opens an address of the web or of mail in the handler of the system.

use std::thread;

use crate::link::external::{MAIL_SCHEME, WEB_SCHEMES, is_printable_ascii};

pub use os::{
    find_data_home, find_downloads_dir, find_marked_files, is_sharing_violation, open_in_shell, read_dir_owner,
    restrict_dir_to_owner, restrict_file_to_owner,
};
#[cfg(test)]
pub use test_opener::take_opened_urls;

const OPENER_THREAD_NAME: &str = "nak-opener";
#[cfg(any(target_os = "linux", test))]
const MISSING_TOOL_EXIT: i32 = 3;

#[derive(Clone, Debug, PartialEq)]
pub enum FolderOwner {
    Person,
    /// `BUILTIN\Administrators`, which owns what an elevated nak creates.
    #[cfg(windows)]
    Administrators,
    OtherAccount(String),
    UnknownAccount,
    /// The read failed.
    Unreadable,
}

/// Opens `url` in the handler of the system on a separate thread, which calls `done` with the result of the open. A text
/// that is not an address of the web or of mail in printable ASCII, and a thread that fails to start, return an error
/// here and do not call `done`. A test build keeps the address for `take_opened_urls` and does not call `done`.
pub fn open_external_url(
    url: &str,
    activation_token: Option<&str>,
    done: impl FnOnce(Result<(), String>) + Send + 'static,
) -> Result<(), String> {
    // @SECURITY The verb open of the shell also runs programs and opens paths, so only an address of the three schemes in
    // printable ASCII reaches it
    let has_known_scheme =
        url.starts_with(MAIL_SCHEME) || WEB_SCHEMES.iter().any(|(scheme, _)| url.starts_with(scheme));
    let is_address = has_known_scheme && url.bytes().all(is_printable_ascii);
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
fn judge_launcher(launcher: &str, url: &str, outcome: LauncherOutcome, is_last: bool) -> Option<Result<(), String>> {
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
    use std::ffi::OsString;
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::io;
    use std::os::windows::ffi::{OsStrExt, OsStringExt};
    use std::path::{Path, PathBuf};
    use std::{ptr, slice};

    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_SHARING_VIOLATION, LocalFree};
    use windows_sys::Win32::Security::Authorization::{GetNamedSecurityInfoW, SE_FILE_OBJECT};
    use windows_sys::Win32::Security::{
        EqualSid, GetLengthSid, GetTokenInformation, IsWellKnownSid, LookupAccountSidW, OWNER_SECURITY_INFORMATION,
        PSID, SidTypeUser, TOKEN_QUERY, TOKEN_USER, TokenUser, WinBuiltinAdministratorsSid,
    };
    use windows_sys::Win32::System::Com::{
        COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx, CoTaskMemFree, CoUninitialize,
    };
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcessToken};
    use windows_sys::Win32::UI::Shell::{
        FOLDERID_Downloads, SE_ERR_NOASSOC, SEE_MASK_FLAG_LOG_USAGE, SEE_MASK_FLAG_NO_UI, SEE_MASK_NOASYNC,
        SHELLEXECUTEINFOW, SHGetKnownFolderPath, ShellExecuteExW, ShellExecuteW,
    };
    use windows_sys::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;

    use super::FolderOwner;
    use crate::os::registry::encode_wide;

    const DATA_HOME_VARIABLE: &str = "LOCALAPPDATA";
    const SHELL_OPEN_OPERATION: &str = "open";
    const SHELL_EXECUTE_ERROR_LIMIT: usize = 32;
    const WIN32_SHELL_CODES: [usize; 5] = [2, 3, 5, 8, 11];
    const ACCOUNT_NAME_CAPACITY: usize = 256;
    // TOKEN_USER and a SID of the largest size, 68 bytes, fit in 16 words of 8 bytes
    const TOKEN_USER_BUFFER_WORDS: usize = 16;
    // Explorer writes this stream on every file it extracts from a downloaded zip
    const MARK_OF_WEB_STREAM: &str = ":Zone.Identifier";

    /// A SID copied out of the memory of the call that returned it, in words so its pointer has the alignment of a SID.
    pub(in super::super) struct Sid {
        words: Vec<u32>,
    }

    impl Sid {
        /// # Safety
        ///
        /// `sid` points at a valid SID.
        unsafe fn copy_from(sid: PSID) -> Self {
            // @SAFETY The caller passes a valid SID, whose length GetLengthSid reads from its header
            let len = unsafe { GetLengthSid(sid) } as usize;
            let mut words = vec![0; len.div_ceil(size_of::<u32>())];
            // @SAFETY The SID holds len bytes and the words hold at least len bytes, and the two do not overlap
            unsafe { ptr::copy_nonoverlapping(sid.cast::<u8>(), words.as_mut_ptr().cast::<u8>(), len) };
            Self { words }
        }

        fn as_psid(&self) -> PSID {
            self.words.as_ptr().cast_mut().cast()
        }
    }

    pub fn find_data_home() -> Result<PathBuf, String> {
        env::var_os(DATA_HOME_VARIABLE)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| format!("{DATA_HOME_VARIABLE} is not set"))
    }

    pub fn find_downloads_dir() -> Option<PathBuf> {
        let mut path = ptr::null_mut();
        // @SAFETY The folder id outlives the call, a null token names the user of the process, and the path the call
        // allocates is freed below whatever the result
        let result = unsafe { SHGetKnownFolderPath(&FOLDERID_Downloads, 0, ptr::null_mut(), &mut path) };
        let dir = (result >= 0 && !path.is_null()).then(|| {
            // @SAFETY A call that passed wrote a path that ends in a null, and the length stops before that null
            let wide = unsafe {
                let len = (0..).take_while(|&at| *path.add(at) != 0).count();
                slice::from_raw_parts(path, len)
            };
            PathBuf::from(OsString::from_wide(wide))
        });
        // @SAFETY The call above allocated the path, and a null pointer is accepted
        unsafe { CoTaskMemFree(path.cast()) };
        dir
    }

    pub fn read_dir_owner(dir: &Path) -> FolderOwner {
        match (read_owner_sid(dir), read_user_sid()) {
            (Some(owner), Some(user)) => classify_owner(&owner, &user),
            _ => FolderOwner::Unreadable,
        }
    }

    /// The streams of the Mark of the Web on the files of `dir` and of its subfolders.
    pub fn find_marked_files(dir: &Path) -> Vec<PathBuf> {
        let mut streams = Vec::new();
        collect_marked_files(dir, &mut streams);
        streams
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder
    }

    /// std leaves a sharing violation without a kind, so only its code tells it apart.
    pub fn is_sharing_violation(error: &io::Error) -> bool {
        error.raw_os_error() == Some(ERROR_SHARING_VIOLATION as i32)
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
        match instance as usize {
            code if code > SHELL_EXECUTE_ERROR_LIMIT => Ok(()),
            code if code == SE_ERR_NOASSOC as usize => Err(format!(
                "cannot open {}, no program is set to open this kind of file",
                path.display()
            )),
            code if WIN32_SHELL_CODES.contains(&code) => Err(format!(
                "cannot open {}: {}",
                path.display(),
                io::Error::from_raw_os_error(code as i32)
            )),
            0 => Err(format!(
                "cannot open {}, the computer ran out of memory",
                path.display()
            )),
            code => Err(format!(
                "cannot open {}, the shell returned the code {code}",
                path.display()
            )),
        }
    }

    pub(in super::super) fn classify_owner(owner: &Sid, user: &Sid) -> FolderOwner {
        // @SAFETY Both SIDs are valid copies that outlive the calls
        if unsafe { EqualSid(owner.as_psid(), user.as_psid()) } != 0 {
            return FolderOwner::Person;
        }
        // @SAFETY The SID is a valid copy that outlives the call
        if unsafe { IsWellKnownSid(owner.as_psid(), WinBuiltinAdministratorsSid) } != 0 {
            return FolderOwner::Administrators;
        }
        find_account_name(owner).map_or(FolderOwner::UnknownAccount, FolderOwner::OtherAccount)
    }

    pub(in super::super) fn read_user_sid() -> Option<Sid> {
        let mut token = ptr::null_mut();
        // @SAFETY The pseudo handle of the process needs no closing, and the token handle is closed below
        if unsafe { OpenProcessToken(GetCurrentProcess(), TOKEN_QUERY, &mut token) } == 0 {
            return None;
        }
        let mut buffer = [0u64; TOKEN_USER_BUFFER_WORDS];
        let mut len = 0;
        // @SAFETY The buffer holds the size given and has the alignment of TOKEN_USER
        let is_read = unsafe {
            GetTokenInformation(
                token,
                TokenUser,
                buffer.as_mut_ptr().cast(),
                size_of_val(&buffer) as u32,
                &mut len,
            )
        } != 0;
        // @SAFETY OpenProcessToken opened the handle above, and it is closed once
        unsafe { CloseHandle(token) };
        // @SAFETY A call that passed wrote a TOKEN_USER whose SID points inside the buffer
        is_read.then(|| unsafe { Sid::copy_from((*buffer.as_ptr().cast::<TOKEN_USER>()).User.Sid) })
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
            (false, Some(0) | None) if info.hInstApp as usize == SE_ERR_NOASSOC as usize => Err(format!(
                "cannot open {url}, no program is set to open this kind of address"
            )),
            (false, Some(0) | None) => Err(format!(
                "cannot open {url}, the shell returned the code {}",
                info.hInstApp as usize
            )),
            (false, _) => Err(format!("cannot open {url}, {error}")),
        }
    }

    fn read_owner_sid(dir: &Path) -> Option<Sid> {
        let path: Vec<u16> = dir.as_os_str().encode_wide().chain([0]).collect();
        let mut owner = ptr::null_mut();
        let mut descriptor = ptr::null_mut();
        // @SAFETY The path ends in a null, the owner points inside the descriptor, and the descriptor is freed below
        let status = unsafe {
            GetNamedSecurityInfoW(
                path.as_ptr(),
                SE_FILE_OBJECT,
                OWNER_SECURITY_INFORMATION,
                &mut owner,
                ptr::null_mut(),
                ptr::null_mut(),
                ptr::null_mut(),
                &mut descriptor,
            )
        };
        if status != 0 {
            return None;
        }
        // @SAFETY A call that passed wrote an owner that is null or a valid SID inside the descriptor
        let sid = (!owner.is_null()).then(|| unsafe { Sid::copy_from(owner) });
        // @SAFETY The call above allocated the descriptor with LocalAlloc, and the copy no longer points into it
        unsafe { LocalFree(descriptor) };
        sid
    }

    // A volume without owners, as FAT32, exFAT and CDFS, gives Everyone as the owner, and SYSTEM owns what a service
    // makes, so only a user account counts as another person. Every failure reads as an account this computer does not
    // know.
    fn find_account_name(sid: &Sid) -> Option<String> {
        let mut name = [0u16; ACCOUNT_NAME_CAPACITY];
        let mut domain = [0u16; ACCOUNT_NAME_CAPACITY];
        let [mut name_len, mut domain_len] = [ACCOUNT_NAME_CAPACITY as u32; 2];
        let mut kind = 0;
        // @SAFETY The SID is a valid copy, and each buffer holds the number of characters given with it
        let is_found = unsafe {
            LookupAccountSidW(
                ptr::null(),
                sid.as_psid(),
                name.as_mut_ptr(),
                &mut name_len,
                domain.as_mut_ptr(),
                &mut domain_len,
                &mut kind,
            )
        } != 0;
        if !is_found || kind != SidTypeUser {
            return None;
        }
        let [name, domain] = [(&name, name_len), (&domain, domain_len)]
            .map(|(text, len)| String::from_utf16_lossy(&text[..len as usize]));
        Some(if domain.is_empty() {
            name
        } else {
            format!("{domain}\\{name}")
        })
    }

    // A link to a folder reads as a file here, so the walk does not follow it
    fn collect_marked_files(dir: &Path, streams: &mut Vec<PathBuf>) {
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            match entry.file_type() {
                Ok(file_type) if file_type.is_dir() => collect_marked_files(&path, streams),
                Ok(_) => {
                    let mut stream = path.into_os_string();
                    stream.push(MARK_OF_WEB_STREAM);
                    let stream = PathBuf::from(stream);
                    if fs::symlink_metadata(&stream).is_ok() {
                        streams.push(stream);
                    }
                }
                Err(_) => {}
            }
        }
    }

    #[cfg(test)]
    pub(in super::super) fn parse_sid(text: &str) -> Sid {
        use windows_sys::Win32::Security::Authorization::ConvertStringSidToSidW;

        let text = encode_wide(text);
        let mut sid = ptr::null_mut();
        // @SAFETY The text ends in a null, and the SID the call allocates is freed below
        assert_ne!(unsafe { ConvertStringSidToSidW(text.as_ptr(), &mut sid) }, 0);
        // @SAFETY A call that passed wrote a valid SID
        let copy = unsafe { Sid::copy_from(sid) };
        // @SAFETY The call above allocated the SID with LocalAlloc
        unsafe { LocalFree(sid) };
        copy
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::ffi::CStr;
    use std::fs::{self, DirBuilder, OpenOptions};
    use std::io;
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt};
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::{env, mem, ptr, thread};

    use super::{FolderOwner, LauncherOutcome, judge_launcher};
    use crate::link::external::MAIL_SCHEME;
    use crate::os::portal::{self, OpenUriError};

    const OWNER_FILE_MODE: u32 = 0o600;
    const OWNER_DIR_MODE: u32 = 0o700;
    const DATA_HOME_IN_HOME: &str = ".local/share";
    const CONFIG_HOME_IN_HOME: &str = ".config";
    const DOWNLOADS_IN_HOME: &str = "Downloads";
    const USER_DIRS_FILE: &str = "user-dirs.dirs";
    const DOWNLOAD_DIR_VARIABLE: &str = "XDG_DOWNLOAD_DIR";
    const HOME_IN_USER_DIRS: &str = "$HOME";
    const PASSWD_BUFFER_BYTES: usize = 16384;
    const FILE_OPENER: &str = "xdg-open";
    const MAIL_LAUNCHER: &str = "xdg-email";
    const ACTIVATION_TOKEN_VARIABLE: &str = "XDG_ACTIVATION_TOKEN";

    pub fn find_data_home() -> Result<PathBuf, String> {
        if let Some(dir) = read_absolute_variable("XDG_DATA_HOME") {
            return Ok(dir);
        }
        let home = read_absolute_variable("HOME").ok_or("HOME is not set")?;
        Ok(home.join(DATA_HOME_IN_HOME))
    }

    pub fn find_downloads_dir() -> Option<PathBuf> {
        let home = read_absolute_variable("HOME")?;
        let dir = read_absolute_variable(DOWNLOAD_DIR_VARIABLE).unwrap_or_else(|| {
            let config = read_absolute_variable("XDG_CONFIG_HOME").unwrap_or_else(|| home.join(CONFIG_HOME_IN_HOME));
            let named = fs::read_to_string(config.join(USER_DIRS_FILE))
                .ok()
                .and_then(|text| parse_downloads_dir(&text, &home));
            named.unwrap_or_else(|| home.join(DOWNLOADS_IN_HOME))
        });
        // xdg-user-dirs names the home folder for a folder that is turned off, and a whole home is no place of downloads
        Some(dir).filter(|dir| *dir != home)
    }

    /// NTFS on Windows keeps the Mark of the Web, and on Linux a name with `:Zone.Identifier` is an ordinary file.
    pub fn find_marked_files(_dir: &Path) -> Vec<PathBuf> {
        Vec::new()
    }

    pub fn read_dir_owner(dir: &Path) -> FolderOwner {
        let Ok(metadata) = fs::metadata(dir) else {
            return FolderOwner::Unreadable;
        };
        // @SAFETY geteuid does not take an argument and cannot fail
        let user = unsafe { libc::geteuid() };
        classify_owner(metadata.uid(), user)
    }

    pub fn restrict_file_to_owner(options: &mut OpenOptions) -> &mut OpenOptions {
        options.mode(OWNER_FILE_MODE)
    }

    pub fn restrict_dir_to_owner(builder: &mut DirBuilder) -> &mut DirBuilder {
        builder.mode(OWNER_DIR_MODE)
    }

    pub fn is_sharing_violation(_error: &io::Error) -> bool {
        false
    }

    pub fn open_in_shell(path: &Path) -> Result<(), String> {
        let mut opener = Command::new(FILE_OPENER)
            .arg(path)
            .spawn()
            .map_err(|error| format!("cannot open {} with {FILE_OPENER}: {error}", path.display()))?;
        thread::spawn(move || opener.wait());
        Ok(())
    }

    pub(in super::super) fn classify_owner(owner: u32, user: u32) -> FolderOwner {
        if owner == user {
            return FolderOwner::Person;
        }
        find_account_name(owner).map_or(FolderOwner::UnknownAccount, FolderOwner::OtherAccount)
    }

    pub(in super::super) fn parse_downloads_dir(text: &str, home: &Path) -> Option<PathBuf> {
        let value = text.lines().find_map(|line| {
            let value = line.trim().strip_prefix(DOWNLOAD_DIR_VARIABLE)?;
            value.strip_prefix('=')
        })?;
        let value = value.trim().trim_matches('"');
        match value.strip_prefix(HOME_IN_USER_DIRS) {
            Some(rest) => Some(home.join(rest.trim_start_matches('/'))),
            None => Some(PathBuf::from(value)).filter(|dir| dir.is_absolute()),
        }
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
                Ok(status) => status.code().map_or(LauncherOutcome::Signaled, LauncherOutcome::Exited),
                Err(error) => LauncherOutcome::NotStarted(error.to_string()),
            };
            if let Some(result) = judge_launcher(launcher, url, outcome, at + 1 == launchers.len()) {
                return result;
            }
        }
        Err(format!("cannot open {url}, a launcher of the desktop is missing"))
    }

    fn read_absolute_variable(name: &str) -> Option<PathBuf> {
        env::var_os(name).map(PathBuf::from).filter(|dir| dir.is_absolute())
    }

    fn find_account_name(uid: u32) -> Option<String> {
        let mut buffer = vec![0; PASSWD_BUFFER_BYTES];
        // @SAFETY A passwd of null pointers and zero numbers is valid, and the call below fills it
        let mut entry: libc::passwd = unsafe { mem::zeroed() };
        let mut found = ptr::null_mut();
        // @SAFETY The entry and the buffer outlive the call, the length is the length of the buffer, and the call writes the
        // strings of the entry into that buffer
        let status = unsafe { libc::getpwuid_r(uid, &mut entry, buffer.as_mut_ptr(), buffer.len(), &mut found) };
        if status != 0 || found.is_null() {
            return None;
        }
        // @SAFETY A call that found the account wrote a name that ends in a null inside the buffer
        Some(unsafe { CStr::from_ptr(entry.pw_name) }.to_string_lossy().into_owned())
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
