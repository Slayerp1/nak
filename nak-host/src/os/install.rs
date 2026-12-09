//! Installs nak for the current user with no administrator rights. On Windows the copy goes to
//! `%LocalAppData%\Programs\nak` with a Start Menu shortcut and an entry in the installed apps of Windows, and on Linux
//! to `~/.local/bin` with an entry in the applications menu. An install and an update replace the installed exe under a
//! lock beside it, so a cut at any step leaves a whole exe at its path.

use std::env;
use std::fs::{self, File, TryLockError};
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::Duration;

use nak_abi::update::ReleaseVersion;

use crate::APP_VERSION;
use crate::crash_report::ignore_poison;
use crate::data_dir::{
    build_home_data_dir, copy_data_dir, format_file_error, is_unused_data_dir, open_lock_file, rename_with_retries,
};
use crate::os::associations::{self, Registration};
use crate::os::files::find_data_home;

const SWAP_RENAME_RETRIES: u32 = 40;
const SWAP_RENAME_WAIT: Duration = Duration::from_millis(50);
const HELD_LOCK_ERROR: &str = "another nak process is already installing or updating this copy";
const CLOSED_GATE_ERROR: &str = "nak is closing, so the executable was not replaced";
const NOT_INSTALLED_ERROR: &str = "nak is not installed on this computer anymore";

#[cfg(feature = "update-e2e-test")]
const E2E_INSTALL_DIR_VARIABLE: &str = "NAK_E2E_INSTALL_DIR";

static EXE_PATH: OnceLock<Result<PathBuf, String>> = OnceLock::new();

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstallChoices {
    pub adds_shortcut: bool,
    pub registers: bool,
}

/// A change of the installed copy asked from `about:settings`, `about:home` or the first-run screen, executed on the
/// updater worker thread.
pub enum InstallRequest {
    Install {
        choices: InstallChoices,
        portable: Option<PathBuf>,
        /// Optional completion hook (such as recording the first-run answer) run inside the swap gate after installation.
        after_install: Option<Box<dyn FnOnce() -> Result<(), String> + Send>>,
    },
    Replace,
}

impl InstallRequest {
    // A window that closes waits for the install from the swap on, so a copy does not lose its shortcut, its apps
    // entry, half of its data or the answer of the first start
    pub fn run(self, gate: &SwapGate) -> Result<(), String> {
        match self {
            Self::Install {
                choices,
                portable,
                after_install,
            } => {
                let pass = install(choices, portable.as_deref(), gate)?;
                let answered = after_install.map_or(Ok(()), |after_install| after_install());
                drop(pass);
                answered
            }
            Self::Replace => replace_installed_copy(gate),
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq)]
pub enum Installation {
    /// The folder of the installed copy cannot be found.
    #[default]
    Unavailable,
    NotInstalled {
        exe: PathBuf,
    },
    ThisCopy {
        exe: PathBuf,
    },
    AnotherCopy {
        exe: PathBuf,
        /// The version in the file beside the installed exe, `None` when the file is missing or holds no version.
        version: Option<ReleaseVersion>,
    },
}

impl Installation {
    /// Returns the path of the installed executable, or `None` when the install folder is unavailable.
    pub fn installed_exe(&self) -> Option<&Path> {
        match self {
            Self::Unavailable => None,
            Self::NotInstalled { exe } | Self::ThisCopy { exe } | Self::AnotherCopy { exe, .. } => Some(exe),
        }
    }
}

/// The lock beside an exe, which a replace of that exe and the removal of its leftovers need.
pub struct ExeLock {
    exe: PathBuf,
    _file: File,
}

impl ExeLock {
    /// A failure leaves the exe that was there. The pass that comes back holds the gate until the caller drops it.
    pub fn replace_exe<'g>(&self, bytes: &[u8], gate: &'g SwapGate) -> Result<SwapPass<'g>, String> {
        os::replace_exe(&self.exe, bytes, rename_exe, || gate.enter())
    }

    /// Removes the `.old` and `.new` files that a cut or an older running copy left beside the exe.
    pub fn remove_leftovers(&self) {
        os::remove_leftovers(&self.exe);
    }
}

/// Synchronization gate guarding the rename phase of an executable swap. Closing the window waits for an in-progress
/// swap to finish, and any swap attempted after close is rejected so the folder is never left without its binary.
#[derive(Clone, Default)]
pub struct SwapGate {
    is_closed: Arc<Mutex<bool>>,
}

impl SwapGate {
    pub fn close(&self) {
        *ignore_poison(self.is_closed.lock()) = true;
    }

    fn enter(&self) -> Result<SwapPass<'_>, String> {
        let is_closed = ignore_poison(self.is_closed.lock());
        if *is_closed {
            return Err(CLOSED_GATE_ERROR.to_owned());
        }
        Ok(SwapPass { _is_closed: is_closed })
    }
}

pub struct SwapPass<'g> {
    _is_closed: MutexGuard<'g, bool>,
}

/// The path of the exe this process started from. `run` reads it first, since on Linux the path of a binary that an
/// update replaces later ends in ` (deleted)`.
pub fn read_exe_path() -> Result<&'static Path, String> {
    let path =
        EXE_PATH.get_or_init(|| env::current_exe().map_err(|error| format!("cannot read the path of nak: {error}")));
    path.as_deref().map_err(String::clone)
}

/// Returns the per-user installed executable path, redirected to `NAK_E2E_INSTALL_DIR` under `update-e2e-test`.
pub fn find_installed_exe() -> Result<PathBuf, String> {
    #[cfg(feature = "update-e2e-test")]
    return env::var_os(E2E_INSTALL_DIR_VARIABLE)
        .map(|dir| PathBuf::from(dir).join(os::EXE_NAME))
        .ok_or_else(|| format!("{E2E_INSTALL_DIR_VARIABLE} is not set"));
    #[cfg(not(feature = "update-e2e-test"))]
    os::find_installed_exe()
}

pub fn read_installation() -> Installation {
    let Ok(installed) = find_installed_exe() else {
        return Installation::Unavailable;
    };
    let Ok(installed_file) = fs::canonicalize(&installed) else {
        return Installation::NotInstalled { exe: installed };
    };
    let this_file = read_exe_path().ok().and_then(|exe| fs::canonicalize(exe).ok());
    if this_file.is_some_and(|this_file| this_file == installed_file) {
        Installation::ThisCopy { exe: installed }
    } else {
        let version = read_installed_version(&installed);
        Installation::AnotherCopy {
            exe: installed,
            version,
        }
    }
}

/// Takes the lock beside `exe` without a wait, `None` while another nak holds it.
pub fn lock_exe(exe: &Path) -> Result<Option<ExeLock>, String> {
    let lock_path = exe.with_file_name(os::LOCK_FILE_NAME);
    let file = open_lock_file(&lock_path)?;
    match file.try_lock() {
        Ok(()) => Ok(Some(ExeLock {
            exe: exe.to_path_buf(),
            _file: file,
        })),
        Err(TryLockError::WouldBlock) => Ok(None),
        Err(TryLockError::Error(error)) => Err(format_file_error("lock", &lock_path, &error)),
    }
}

/// The window that installs keeps running from where it started, and the shortcut and the links open the installed copy
/// from then on. `portable`, the `nak-data` folder this nak uses, is copied to the data folder of the computer when that
/// folder holds no data yet.
pub fn install<'g>(
    choices: InstallChoices,
    portable: Option<&Path>,
    gate: &'g SwapGate,
) -> Result<SwapPass<'g>, String> {
    let installed = find_installed_exe()?;
    let pass = match read_installation() {
        Installation::ThisCopy { .. } => gate.enter()?,
        _ => copy_exe(read_exe_path()?, &installed, gate)?,
    };
    // The exe is already in place, and a version file that fails here is written again when the installed copy starts
    let _ = write_installed_version(&installed, APP_VERSION);
    let installed_text = to_unicode_path(&installed)?;
    if choices.adds_shortcut {
        os::write_shortcut(installed_text)?;
    } else {
        os::remove_shortcut()?;
    }
    // The end-to-end tests leave the apps entry and the links alone, which the tests of this module and of the
    // associations cover, so a run that crashes leaves none of them behind. The shortcut follows APPDATA and
    // XDG_DATA_HOME, which those tests point at their own folder
    if cfg!(not(feature = "update-e2e-test")) {
        os::write_apps_entry(installed_text)?;
        if choices.registers {
            associations::register_exe(installed_text)?;
        }
    }
    if let Some(portable) = portable {
        copy_portable_data(portable, &build_home_data_dir(&find_data_home()?))?;
    }
    Ok(pass)
}

/// The data folder stays, and a registration of another copy of nak stays too. It fails while an install or an update
/// of the copy holds its lock.
pub fn uninstall() -> Result<(), String> {
    let installed = find_installed_exe()?;
    let installed_text = to_unicode_path(&installed)?;
    let lock = lock_existing_exe(&installed)?;
    os::remove_shortcut()?;
    if cfg!(not(feature = "update-e2e-test")) {
        if associations::read_registration_of(installed_text) == Registration::RegisteredToThisNak {
            associations::unregister_exe(installed_text)?;
        }
        os::remove_apps_entry()?;
    }
    lock.map_or(Ok(()), os::remove_exe)
}

// A copy that is not installed finds no leftover beside the path of the installed exe, so its start leaves that folder
// without a lock file of nak
pub fn remove_install_leftovers(installed: &Path) {
    if has_install_leftovers(installed)
        && let Ok(Some(lock)) = lock_exe(installed)
    {
        lock.remove_leftovers();
    }
}

/// Whether a `.old` or `.new` file that a swap or an older running copy left lies beside the installed exe.
pub fn has_install_leftovers(installed: &Path) -> bool {
    os::LEFTOVER_NAMES
        .iter()
        .any(|name| installed.with_file_name(name).exists())
}

/// Writes `version` into the file beside the installed exe, which a copy that is not installed reads, and into
/// `DisplayVersion` of an apps entry that exists. Each is written only when it holds another version.
pub fn write_installed_version(installed: &Path, version: &str) -> Result<(), String> {
    write_version_file(installed, version)?;
    // The unit tests of the updater swap a copy in a temporary folder, and the apps entry is the one of this computer
    match cfg!(any(test, feature = "update-e2e-test")) {
        true => Ok(()),
        false => os::write_apps_entry_version(version),
    }
}

pub(crate) fn to_unicode_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("the path {} is not valid Unicode", path.display()))
}

fn copy_exe<'g>(from: &Path, to: &Path, gate: &'g SwapGate) -> Result<SwapPass<'g>, String> {
    let Some(dir) = to.parent() else {
        return Err(format!("{} has no folder", to.display()));
    };
    fs::create_dir_all(dir).map_err(|error| format_file_error("create", dir, &error))?;
    let lock = lock_exe(to)?.ok_or(HELD_LOCK_ERROR)?;
    let bytes = fs::read(from).map_err(|error| format_file_error("read", from, &error))?;
    lock.replace_exe(&bytes, gate)
}

// The Start Menu shortcut, the apps entry and the registration stay as the person set them, and only the version of the
// apps entry follows the new exe. A copy that an uninstall removed gets no lock file in its folder
fn replace_installed_copy(gate: &SwapGate) -> Result<(), String> {
    let installed = find_installed_exe()?;
    if !installed.exists() && !has_install_leftovers(&installed) {
        return Err(NOT_INSTALLED_ERROR.to_owned());
    }
    let lock = lock_exe(&installed)?.ok_or(HELD_LOCK_ERROR)?;
    // A lone .old of a failed rollback takes the name of the exe back first
    lock.remove_leftovers();
    if !installed.exists() {
        return Err(NOT_INSTALLED_ERROR.to_owned());
    }
    let this_exe = read_exe_path()?;
    let bytes = fs::read(this_exe).map_err(|error| format_file_error("read", this_exe, &error))?;
    let pass = lock.replace_exe(&bytes, gate)?;
    let written = write_installed_version(&installed, APP_VERSION);
    drop(pass);
    written
}

fn write_version_file(installed: &Path, version: &str) -> Result<(), String> {
    let path = installed.with_file_name(os::VERSION_FILE_NAME);
    if fs::read_to_string(&path).is_ok_and(|written| written.trim() == version) {
        return Ok(());
    }
    fs::write(&path, format!("{version}\n")).map_err(|error| format_file_error("write", &path, &error))
}

fn read_installed_version(installed: &Path) -> Option<ReleaseVersion> {
    let text = fs::read_to_string(installed.with_file_name(os::VERSION_FILE_NAME)).ok()?;
    ReleaseVersion::parse(text.trim())
}

fn lock_existing_exe(exe: &Path) -> Result<Option<ExeLock>, String> {
    if !exe.parent().is_some_and(Path::is_dir) {
        return Ok(None);
    }
    lock_exe(exe)?.ok_or_else(|| HELD_LOCK_ERROR.to_owned()).map(Some)
}

// A scanner or an indexer that holds the new exe for a moment fails a rename with access denied or a sharing violation
fn rename_exe(from: &Path, to: &Path) -> io::Result<()> {
    rename_with_retries(from, to, SWAP_RENAME_RETRIES, SWAP_RENAME_WAIT)
}

// A copy that stops halfway is removed, so the folder of the computer still reads as unused and the next install
// copies the data again
fn copy_portable_data(portable: &Path, home_data: &Path) -> Result<(), String> {
    if !is_unused_data_dir(home_data) {
        return Ok(());
    }
    let is_new = !home_data.exists();
    copy_data_dir(portable, home_data).inspect_err(|_| {
        if is_new {
            let _ = fs::remove_dir_all(home_data);
        }
    })
}

fn remove_file(path: &Path) -> Result<bool, String> {
    match fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
        Err(error) => Err(format!("cannot remove {}: {error}", path.display())),
    }
}

#[cfg(windows)]
mod os {
    use std::env;
    use std::ffi::c_void;
    use std::fs::{self, File, OpenOptions};
    use std::io::{self, ErrorKind, Write};
    use std::os::windows::fs::OpenOptionsExt;
    use std::path::{Path, PathBuf};
    use std::process;
    use std::ptr;
    use std::time::{Duration, SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellLink;
    use windows_sys::core::{GUID, HRESULT};

    use super::{ExeLock, remove_file, rename_exe};
    use crate::APP_VERSION;
    use crate::data_dir::{format_file_error, retry_while_held};
    use crate::os::files::find_data_home;
    use crate::os::registry::{delete_key, encode_wide, read_value, write_value};

    pub(super) const LOCK_FILE_NAME: &str = "nak.exe.lock";
    pub(super) const NEW_EXE_NAME: &str = "nak.exe.new";
    pub(super) const OLD_EXE_NAME: &str = "nak.exe.old";
    pub(super) const LEFTOVER_NAMES: [&str; 2] = [NEW_EXE_NAME, OLD_EXE_NAME];
    pub(super) const VERSION_FILE_NAME: &str = "nak.version";
    const PROGRAMS_DIR_NAME: &str = "Programs";
    const INSTALL_DIR_NAME: &str = "nak";
    pub(super) const EXE_NAME: &str = "nak.exe";
    const SCANNER_WAIT_RETRIES: u32 = 600;
    const SCANNER_WAIT: Duration = Duration::from_millis(50);
    const START_MENU_VARIABLE: &str = "APPDATA";
    const START_MENU_DIR: &str = "Microsoft\\Windows\\Start Menu\\Programs";
    const SHORTCUT_NAME: &str = "NAK.lnk";
    const APPS_ENTRY_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\nak";
    const APP_NAME: &str = "NAK";
    const VERSION_VALUE_NAME: &str = "DisplayVersion";
    const IID_SHELL_LINK_W: GUID = GUID::from_u128(0x000214F9_0000_0000_C000_000000000046);
    const IID_PERSIST_FILE: GUID = GUID::from_u128(0x0000010B_0000_0000_C000_000000000046);
    const REMEMBERS_SAVED_FILE: i32 = 1;
    const WIN32_FACILITY_ERROR: u32 = 0x8007;

    // The two interfaces that windows-sys 0.61 leaves out, as far as the methods this file calls
    #[rustfmt::skip]
    #[repr(C)]
    struct ShellLinkVtbl {
        query_interface         : unsafe extern "system" fn(*mut c_void, *const GUID, *mut *mut c_void) -> HRESULT,
        add_ref                 : usize,
        release                 : unsafe extern "system" fn(*mut c_void) -> u32,
        methods_before_set_path : [usize; 17],
        set_path                : unsafe extern "system" fn(*mut c_void, *const u16) -> HRESULT,
    }

    #[rustfmt::skip]
    #[repr(C)]
    struct PersistFileVtbl {
        query_interface     : usize,
        add_ref             : usize,
        release             : unsafe extern "system" fn(*mut c_void) -> u32,
        methods_before_save : [usize; 3],
        save                : unsafe extern "system" fn(*mut c_void, *const u16, i32) -> HRESULT,
    }

    #[cfg_attr(
        feature = "update-e2e-test",
        expect(dead_code, reason = "the test of the updater installs elsewhere")
    )]
    pub fn find_installed_exe() -> Result<PathBuf, String> {
        let data_home = find_data_home()?;
        Ok(data_home.join(PROGRAMS_DIR_NAME).join(INSTALL_DIR_NAME).join(EXE_NAME))
    }

    // Windows renames an exe that runs, so the old exe moves aside under another name and the new one takes its name.
    // The wait for a scanner runs before the folder loses its exe, and the old exe returns when the new one fails to
    // take its name. The renames run inside what `enter` returns
    pub(super) fn replace_exe<G>(
        exe: &Path,
        bytes: &[u8],
        mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
        enter: impl FnOnce() -> Result<G, String>,
    ) -> Result<G, String> {
        let Some(dir) = exe.parent() else {
            return Err(format!("{} has no folder", exe.display()));
        };
        let new = dir.join(NEW_EXE_NAME);
        let old = dir.join(OLD_EXE_NAME);
        let prepared = write_new_exe(&new, bytes)
            .map_err(|error| format_file_error("write", &new, &error))
            .and_then(|()| wait_for_scanners(&new))
            .and_then(|()| enter())
            .and_then(|pass| move_exe_aside(exe, &old, &mut rename).map(|has_old| (pass, has_old)));
        let (pass, has_old) = match prepared {
            Ok(prepared) => prepared,
            Err(error) => {
                let _ = fs::remove_file(&new);
                return Err(error);
            }
        };
        if let Err(error) = rename(&new, exe) {
            let is_restored = !has_old || rename(&old, exe).is_ok();
            let _ = fs::remove_file(&new);
            if !is_restored {
                return Err(format!(
                    "cannot replace {}: {error}. The previous copy could not be restored and remains at {} \
                     (rename it back or reinstall nak)",
                    exe.display(),
                    old.display()
                ));
            }
            return Err(format_file_error("replace", exe, &error));
        }
        if has_old {
            let _ = fs::remove_file(&old);
        }
        Ok(pass)
    }

    // A .old that an older window still runs stays until a later start. A .old without the exe beside it is the only
    // copy left by a swap whose rollback failed, so it takes the name of the exe back
    pub(super) fn remove_leftovers(exe: &Path) {
        let Some(dir) = exe.parent() else {
            return;
        };
        let old = dir.join(OLD_EXE_NAME);
        match fs::exists(exe) {
            Ok(true) => {
                let _ = fs::remove_file(&old);
            }
            Ok(false) => {
                let _ = rename_exe(&old, exe);
            }
            Err(_) => return,
        }
        let _ = fs::remove_file(dir.join(NEW_EXE_NAME));
    }

    pub(super) fn write_shortcut(exe: &str) -> Result<(), String> {
        write_shortcut_at(exe, &find_shortcut()?)
    }

    pub(super) fn write_shortcut_at(exe: &str, shortcut: &Path) -> Result<(), String> {
        if let Some(dir) = shortcut.parent() {
            fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        }
        let shortcut = shortcut
            .to_str()
            .ok_or_else(|| format!("the path {} is not valid Unicode", shortcut.display()))?;
        let apartment = (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32;
        // @SAFETY The reserved pointer is null, and the thread ends its apartment below only when this call opened it
        let opened_com = unsafe { CoInitializeEx(ptr::null(), apartment) } >= 0;
        let written = save_shortcut(exe, shortcut);
        if opened_com {
            // @SAFETY This thread opened its apartment above and ends it once
            unsafe { CoUninitialize() };
        }
        written
    }

    pub(super) fn remove_shortcut() -> Result<(), String> {
        remove_file(&find_shortcut()?).map(|_| ())
    }

    pub(super) fn write_apps_entry(exe: &str) -> Result<(), String> {
        let dir = Path::new(exe).parent().and_then(Path::to_str).unwrap_or_default();
        write_value(APPS_ENTRY_KEY, "DisplayName", APP_NAME)?;
        write_value(APPS_ENTRY_KEY, "DisplayIcon", exe)?;
        write_value(APPS_ENTRY_KEY, VERSION_VALUE_NAME, APP_VERSION)?;
        write_value(APPS_ENTRY_KEY, "InstallLocation", dir)?;
        write_value(APPS_ENTRY_KEY, "UninstallString", &format!("\"{exe}\" --uninstall"))
    }

    // An entry that the uninstall removed stays removed
    pub(super) fn write_apps_entry_version(version: &str) -> Result<(), String> {
        match read_value(APPS_ENTRY_KEY, VERSION_VALUE_NAME) {
            Some(written) if written != version => write_value(APPS_ENTRY_KEY, VERSION_VALUE_NAME, version),
            _ => Ok(()),
        }
    }

    pub(super) fn remove_apps_entry() -> Result<(), String> {
        delete_key(APPS_ENTRY_KEY).map(|_| ())
    }

    // A folder that holds files of the person besides the files of nak stays. Windows refuses the delete of the lock
    // file while its handle is open, so it goes after the guard
    pub(super) fn remove_exe(lock: ExeLock) -> Result<(), String> {
        let exe = lock.exe.clone();
        let Some(dir) = exe.parent() else {
            return Ok(());
        };
        let files = [
            exe.clone(),
            dir.join(OLD_EXE_NAME),
            dir.join(NEW_EXE_NAME),
            dir.join(VERSION_FILE_NAME),
        ];
        for path in files {
            if path.exists() && fs::remove_file(&path).is_err() {
                move_out(&path)?;
            }
        }
        drop(lock);
        let _ = fs::remove_file(dir.join(LOCK_FILE_NAME));
        match fs::remove_dir(dir) {
            Err(error) if !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => {
                Err(format!("cannot remove {}: {error}", dir.display()))
            }
            _ => Ok(()),
        }
    }

    fn write_new_exe(new: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = File::create(new)?;
        file.write_all(bytes)?;
        file.sync_all()
    }

    // A scanner reads a new exe inside the first open that shares it with no other program, so that open returns once
    // the scan ends, and it fails while another program holds the file
    fn wait_for_scanners(new: &Path) -> Result<(), String> {
        let open_alone = || OpenOptions::new().read(true).share_mode(0).open(new).map(drop);
        retry_while_held(SCANNER_WAIT_RETRIES, SCANNER_WAIT, open_alone)
            .map_err(|error| format_file_error("open", new, &error))
    }

    // An older .old that a window still runs moves out of the folder first. A .old without the exe beside it is the
    // only copy that a failed rollback left, so it stays as the copy to roll back to
    fn move_exe_aside(
        exe: &Path,
        old: &Path,
        rename: &mut impl FnMut(&Path, &Path) -> io::Result<()>,
    ) -> Result<bool, String> {
        if let Some(programs) = exe.parent().and_then(Path::parent) {
            let _ = fs::remove_file(programs.join(OLD_EXE_NAME));
        }
        if matches!(fs::exists(exe), Ok(false)) && old.exists() {
            return Ok(true);
        }
        if old.exists() && fs::remove_file(old).is_err() {
            move_out(old)?;
        }
        match rename(exe, old) {
            Ok(()) => Ok(true),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(false),
            Err(error) => Err(format_file_error("rename", exe, &error)),
        }
    }

    // Windows does not delete an exe that runs, so it moves out of its folder. A rename does not cross drives, so the
    // folder of the installed programs, on the drive of the copy, takes it when the temporary folder is on another
    fn move_out(exe: &Path) -> Result<(), String> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        let temporary = env::temp_dir().join(format!("nak-{}-{stamp}.exe.old", process::id()));
        if fs::rename(exe, &temporary).is_ok() {
            return Ok(());
        }
        let programs = exe.parent().and_then(Path::parent).unwrap_or(Path::new(""));
        let old = programs.join(OLD_EXE_NAME);
        let _ = fs::remove_file(&old);
        fs::rename(exe, &old).map_err(|error| format!("cannot move {}: {error}", exe.display()))
    }

    fn find_shortcut() -> Result<PathBuf, String> {
        let roaming = env::var_os(START_MENU_VARIABLE)
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or_else(|| format!("{START_MENU_VARIABLE} is not set"))?;
        Ok(roaming.join(START_MENU_DIR).join(SHORTCUT_NAME))
    }

    fn save_shortcut(exe: &str, shortcut: &str) -> Result<(), String> {
        let check = |result: HRESULT, call: &str| {
            let code = result as u32;
            if result < 0 && code >> 16 == WIN32_FACILITY_ERROR {
                Err(format!(
                    "cannot write {shortcut}, {}",
                    io::Error::from_raw_os_error((code & 0xFFFF) as i32)
                ))
            } else if result < 0 {
                Err(format!("cannot write {shortcut}, {call} failed with 0x{code:08X}"))
            } else {
                Ok(())
            }
        };
        let mut link: *mut c_void = ptr::null_mut();
        // @SAFETY Both identifiers outlive the call, the outer object is null, and the call writes one pointer to link
        let created = unsafe {
            CoCreateInstance(
                &ShellLink,
                ptr::null_mut(),
                CLSCTX_INPROC_SERVER,
                &IID_SHELL_LINK_W,
                &mut link,
            )
        };
        check(created, "CoCreateInstance")?;
        // @SAFETY A created IShellLinkW starts with the pointer to its table of methods, in the order of ShellLinkVtbl
        let link_methods = unsafe { &**(link as *mut *const ShellLinkVtbl) };
        let target = encode_wide(exe);
        // @SAFETY The object is alive and the path is a NUL terminated UTF 16 buffer that outlives the call
        let mut written = check(unsafe { (link_methods.set_path)(link, target.as_ptr()) }, "SetPath");
        let mut file: *mut c_void = ptr::null_mut();
        if written.is_ok() {
            // @SAFETY The object is alive, the identifier outlives the call, and the call writes one pointer to file
            let queried = unsafe { (link_methods.query_interface)(link, &IID_PERSIST_FILE, &mut file) };
            written = check(queried, "QueryInterface");
        }
        if written.is_ok() {
            // @SAFETY A queried IPersistFile starts with the pointer to its table of methods, in the order of
            // PersistFileVtbl
            let file_methods = unsafe { &**(file as *mut *const PersistFileVtbl) };
            let path = encode_wide(shortcut);
            // @SAFETY The object is alive and the path is a NUL terminated UTF 16 buffer that outlives the call
            written = check(
                unsafe { (file_methods.save)(file, path.as_ptr(), REMEMBERS_SAVED_FILE) },
                "Save",
            );
            // @SAFETY The query above gave one reference, released once here
            unsafe { (file_methods.release)(file) };
        }
        // @SAFETY CoCreateInstance gave one reference, released once here
        unsafe { (link_methods.release)(link) };
        written
    }
}

#[cfg(target_os = "linux")]
mod os {
    use std::env;
    use std::fs::{self, File, OpenOptions, Permissions};
    use std::io::{self, Write};
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    use std::path::{Path, PathBuf};

    use super::{ExeLock, remove_file};
    use crate::data_dir::format_file_error;
    use crate::os::associations::{remove_menu_entry, write_menu_entry};

    pub(super) const LOCK_FILE_NAME: &str = ".nak.lock";
    pub(super) const NEW_EXE_NAME: &str = ".nak.new";
    pub(super) const LEFTOVER_NAMES: [&str; 1] = [NEW_EXE_NAME];
    pub(super) const VERSION_FILE_NAME: &str = ".nak.version";
    const BIN_DIR: &str = ".local/bin";
    pub(super) const EXE_NAME: &str = "nak";
    const EXE_MODE: u32 = 0o755;

    #[cfg_attr(
        feature = "update-e2e-test",
        expect(dead_code, reason = "the test of the updater installs elsewhere")
    )]
    pub fn find_installed_exe() -> Result<PathBuf, String> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or("HOME is not set")?;
        Ok(home.join(BIN_DIR).join(EXE_NAME))
    }

    // A rename replaces a binary that runs, where a write into it fails with ETXTBSY, and the path holds a whole binary
    // before the rename and after it. The rename runs inside what `enter` returns
    pub(super) fn replace_exe<G>(
        exe: &Path,
        bytes: &[u8],
        mut rename: impl FnMut(&Path, &Path) -> io::Result<()>,
        enter: impl FnOnce() -> Result<G, String>,
    ) -> Result<G, String> {
        let Some(dir) = exe.parent() else {
            return Err(format!("{} has no folder", exe.display()));
        };
        let new = dir.join(NEW_EXE_NAME);
        let replaced = write_new_exe(&new, bytes)
            .map_err(|error| format_file_error("write", &new, &error))
            .and_then(|()| enter())
            .and_then(|pass| {
                rename(&new, exe)
                    .map(|()| pass)
                    .map_err(|error| format_file_error("replace", exe, &error))
            });
        if replaced.is_err() {
            let _ = fs::remove_file(&new);
        }
        let pass = replaced?;
        // rename(2) keeps the entry of the folder in memory until the folder is synced, and the swap holds without it
        if let Ok(folder) = File::open(dir) {
            let _ = folder.sync_all();
        }
        Ok(pass)
    }

    pub(super) fn remove_leftovers(exe: &Path) {
        let _ = fs::remove_file(exe.with_file_name(NEW_EXE_NAME));
    }

    pub(super) fn write_shortcut(exe: &str) -> Result<(), String> {
        write_menu_entry(exe)
    }

    pub(super) fn remove_shortcut() -> Result<(), String> {
        remove_menu_entry()
    }

    pub(super) fn write_apps_entry(_exe: &str) -> Result<(), String> {
        Ok(())
    }

    pub(super) fn write_apps_entry_version(_version: &str) -> Result<(), String> {
        Ok(())
    }

    pub(super) fn remove_apps_entry() -> Result<(), String> {
        Ok(())
    }

    // The lock file goes last, so another nak cannot take a fresh lock and swap the binary back in before it is removed
    pub(super) fn remove_exe(lock: ExeLock) -> Result<(), String> {
        remove_file(&lock.exe)?;
        remove_file(&lock.exe.with_file_name(NEW_EXE_NAME))?;
        remove_file(&lock.exe.with_file_name(VERSION_FILE_NAME))?;
        remove_file(&lock.exe.with_file_name(LOCK_FILE_NAME)).map(|_| ())
    }

    // The mode at the open keeps a new file closed to writes of the group under a umask such as 002, and the mode after
    // it covers a leftover file that the open only truncates
    fn write_new_exe(new: &Path, bytes: &[u8]) -> io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(EXE_MODE)
            .open(new)?;
        file.write_all(bytes)?;
        file.set_permissions(Permissions::from_mode(EXE_MODE))?;
        file.sync_all()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_dir::tests::TempDir;

    // Catches a version file that does not read back, one that reads a version out of other text, and one that a missing
    // file turns into a version
    #[test]
    fn the_version_file_reads_back_only_a_version() {
        let root = TempDir::create("install-version");
        let installed = root.path.join("nak.exe");
        assert_eq!(read_installed_version(&installed), None);
        write_version_file(&installed, "0.98.2").unwrap();
        assert_eq!(read_installed_version(&installed), ReleaseVersion::parse("0.98.2"));
        fs::write(installed.with_file_name(os::VERSION_FILE_NAME), "not a version").unwrap();
        assert_eq!(read_installed_version(&installed), None);
    }

    // Catches a running copy that blocks the new one, the old bytes left in place of the new ones, and an uninstall that
    // leaves the copy, its lock or its version file behind
    #[test]
    fn a_second_install_replaces_the_copy_and_an_uninstall_removes_it() {
        let root = TempDir::create("install-copy");
        let [first, second] = ["first", "second"].map(|name| root.path.join(name));
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        let installed = root.path.join("Programs").join("nak").join("nak.exe");
        copy_exe(&first, &installed, &SwapGate::default()).unwrap();
        copy_exe(&second, &installed, &SwapGate::default()).unwrap();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "second");
        assert!(!installed.with_extension("exe.old").exists());
        let version_file = installed.with_file_name(os::VERSION_FILE_NAME);
        write_version_file(&installed, "0.98.2").unwrap();
        let lock = lock_existing_exe(&installed).unwrap().unwrap();
        os::remove_exe(lock).unwrap();
        assert!(!installed.exists());
        assert!(!installed.with_file_name(os::LOCK_FILE_NAME).exists());
        assert!(!version_file.exists());
        #[cfg(windows)]
        {
            assert!(!installed.parent().unwrap().exists());
            let moved = format!("nak-{}-", std::process::id());
            let entries = fs::read_dir(env::temp_dir()).unwrap().flatten();
            assert!(
                !entries
                    .into_iter()
                    .any(|entry| entry.file_name().to_string_lossy().starts_with(&moved))
            );
        }
    }

    // Catches a failed copy that leaves the folder without the copy that was there, which the shortcut and the links
    // open
    #[test]
    fn a_copy_that_fails_keeps_the_installed_copy() {
        let root = TempDir::create("install-failed-copy");
        let first = root.path.join("first");
        fs::write(&first, "first").unwrap();
        let installed = root.path.join("Programs").join("nak").join("nak.exe");
        copy_exe(&first, &installed, &SwapGate::default()).unwrap();
        let gate = SwapGate::default();
        assert!(copy_exe(&root.path.join("missing"), &installed, &gate).is_err());
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
    }

    // Catches a swap whose last rename fails and leaves the folder without the exe that was there, or with the new and
    // old files beside it
    #[test]
    fn a_rename_into_place_that_fails_leaves_the_exe_that_was_there() {
        let root = TempDir::create("install-failed-rename");
        let installed = root.path.join("nak").join("nak.exe");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, "first").unwrap();
        let mut has_refused = false;
        let rename = |from: &Path, to: &Path| {
            if to == installed && !has_refused {
                has_refused = true;
                return Err(io::Error::from(ErrorKind::PermissionDenied));
            }
            fs::rename(from, to)
        };
        assert!(os::replace_exe(&installed, b"second", rename, || Ok(())).is_err());
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
        assert_eq!(fs::read_dir(installed.parent().unwrap()).unwrap().count(), 1);
    }

    // Catches a swap that starts its renames after the window closed, which the end of the process would cut with the
    // folder left without its exe
    #[test]
    fn a_closed_gate_refuses_the_swap_and_keeps_the_exe_that_was_there() {
        let root = TempDir::create("install-closed-gate");
        let installed = root.path.join("nak").join("nak.exe");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, "first").unwrap();
        let gate = SwapGate::default();
        gate.close();
        let lock = lock_exe(&installed).unwrap().unwrap();
        assert_eq!(
            lock.replace_exe(b"second", &gate).err(),
            Some(CLOSED_GATE_ERROR.to_owned())
        );
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
        assert!(!installed.with_file_name(os::NEW_EXE_NAME).exists());
    }

    // Catches an uninstall that removes the copy while an update holds its lock, which the swap would then write back
    // without a shortcut and an apps entry, and an uninstall that fails when the folder of the copy is gone
    #[test]
    fn an_uninstall_is_refused_while_the_lock_is_held_and_needs_no_lock_without_the_folder() {
        let root = TempDir::create("install-uninstall-lock");
        let first = root.path.join("first");
        fs::write(&first, "first").unwrap();
        let installed = root.path.join("nak").join("nak.exe");
        assert!(lock_existing_exe(&installed).unwrap().is_none());
        copy_exe(&first, &installed, &SwapGate::default()).unwrap();
        let held = lock_exe(&installed).unwrap().unwrap();
        assert_eq!(lock_existing_exe(&installed).err(), Some(HELD_LOCK_ERROR.to_owned()));
        drop(held);
        assert!(lock_existing_exe(&installed).unwrap().is_some());
    }

    // Catches two windows that swap one exe at once, and a start that removes the new exe another window writes
    #[test]
    fn a_held_lock_skips_the_install_and_the_cleanup() {
        let root = TempDir::create("install-held-lock");
        let [first, second] = ["first", "second"].map(|name| root.path.join(name));
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        let installed = root.path.join("nak").join("nak.exe");
        copy_exe(&first, &installed, &SwapGate::default()).unwrap();
        let leftover = installed.with_file_name(os::NEW_EXE_NAME);
        fs::write(&leftover, "partial").unwrap();
        let held = lock_exe(&installed).unwrap().unwrap();
        assert!(lock_exe(&installed).unwrap().is_none());
        let gate = SwapGate::default();
        assert_eq!(
            copy_exe(&second, &installed, &gate).err(),
            Some(HELD_LOCK_ERROR.to_owned())
        );
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
        assert!(leftover.exists());
        drop(held);
        lock_exe(&installed).unwrap().unwrap().remove_leftovers();
        assert!(!leftover.exists());
    }

    // Catches a swap on Linux that removes the binary before the new one takes its path, which a start in between would
    // not find
    #[cfg(target_os = "linux")]
    #[test]
    fn linux_keeps_a_whole_binary_at_its_path_through_the_swap() {
        let root = TempDir::create("install-linux-swap");
        let installed = root.path.join("bin").join("nak");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, "first").unwrap();
        let rename = |from: &Path, to: &Path| -> io::Result<()> {
            assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
            fs::rename(from, to)?;
            assert_eq!(fs::read_to_string(&installed).unwrap(), "second");
            Ok(())
        };
        os::replace_exe(&installed, b"second", rename, || Ok(())).unwrap();
        assert_eq!(fs::read_dir(installed.parent().unwrap()).unwrap().count(), 1);
        let mode = std::os::unix::fs::PermissionsExt::mode(&fs::metadata(&installed).unwrap().permissions());
        assert_eq!(mode & 0o777, 0o755);
    }

    // Catches a swap whose rollback fails too, which would report a failed replace while the program is gone, a rollback
    // that waits on a new exe a scanner may hold, and a start cleanup that deletes the old copy, the only one left
    #[cfg(windows)]
    #[test]
    fn windows_puts_the_old_copy_back_at_the_next_start_when_the_rollback_fails() {
        let root = TempDir::create("install-failed-rollback");
        let installed = root.path.join("nak").join("nak.exe");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, "first").unwrap();
        let old = installed.with_file_name(os::OLD_EXE_NAME);
        let new = installed.with_file_name(os::NEW_EXE_NAME);
        let mut has_new_at_restore = None;
        let rename = |from: &Path, to: &Path| {
            if from == old {
                has_new_at_restore = Some(new.exists());
            }
            if to == installed {
                return Err(io::Error::from(ErrorKind::PermissionDenied));
            }
            fs::rename(from, to)
        };
        let error = os::replace_exe(&installed, b"second", rename, || Ok(())).unwrap_err();
        assert_eq!(has_new_at_restore, Some(true));
        assert!(error.contains(&old.display().to_string()));
        assert!(!installed.exists());
        assert_eq!(fs::read_to_string(&old).unwrap(), "first");
        lock_exe(&installed).unwrap().unwrap().remove_leftovers();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
        assert!(!old.exists());
        fs::write(&old, "older").unwrap();
        lock_exe(&installed).unwrap().unwrap().remove_leftovers();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
        assert!(!old.exists());
    }

    // Catches a second Install click after a failed rollback that removes or moves out the .old, the only copy left,
    // and leaves the folder without nak
    #[cfg(windows)]
    #[test]
    fn windows_keeps_the_old_copy_through_a_second_replace_after_a_failed_rollback() {
        let root = TempDir::create("install-second-replace");
        let installed = root.path.join("nak").join("nak.exe");
        fs::create_dir_all(installed.parent().unwrap()).unwrap();
        fs::write(&installed, "first").unwrap();
        let old = installed.with_file_name(os::OLD_EXE_NAME);
        let rename = |from: &Path, to: &Path| {
            if to == installed {
                return Err(io::Error::from(ErrorKind::PermissionDenied));
            }
            fs::rename(from, to)
        };
        assert!(os::replace_exe(&installed, b"second", rename, || Ok(())).is_err());
        assert_eq!(fs::read_to_string(&old).unwrap(), "first");
        let second_error = os::replace_exe(&installed, b"second", rename, || Ok(())).unwrap_err();
        assert_eq!(fs::read_to_string(&old).unwrap(), "first", "{second_error}");
        lock_exe(&installed).unwrap().unwrap().remove_leftovers();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
    }

    // Catches the mark that a browser puts on a downloaded exe going along to the installed copy, which the Start Menu
    // would then open behind a warning of Windows
    #[cfg(windows)]
    #[test]
    fn windows_installs_the_copy_without_the_mark_of_a_download() {
        let root = TempDir::create("install-mark-of-the-web");
        let downloaded = root.path.join("downloaded.exe");
        fs::write(&downloaded, "exe").unwrap();
        let mark = |path: &Path| {
            let mut stream = path.as_os_str().to_owned();
            stream.push(":Zone.Identifier");
            PathBuf::from(stream)
        };
        fs::write(mark(&downloaded), "[ZoneTransfer]\r\nZoneId=3\r\n").unwrap();
        let installed = root.path.join("Programs").join("nak").join("nak.exe");
        copy_exe(&downloaded, &installed, &SwapGate::default()).unwrap();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "exe");
        assert!(!mark(&installed).exists());
    }

    #[cfg(windows)]
    #[test]
    fn a_copy_of_the_data_that_stops_halfway_leaves_the_folder_of_the_computer_unused() {
        use std::os::windows::fs::OpenOptionsExt;

        let root = TempDir::create("install-data-halfway");
        let portable = root.path.join("nak-data");
        let home_data = root.path.join("home").join("nak");
        fs::create_dir_all(&portable).unwrap();
        fs::write(portable.join("a"), "copied").unwrap();
        fs::write(portable.join("b"), "held").unwrap();
        let _held = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(portable.join("b"))
            .unwrap();
        assert!(copy_portable_data(&portable, &home_data).is_err());
        assert!(is_unused_data_dir(&home_data));
    }

    // Catches a table of methods of IShellLinkW or IPersistFile out of the order Windows gives, which would call another
    // method or crash, and a path outside ANSI that the link loses
    #[cfg(windows)]
    #[test]
    fn windows_writes_the_shortcut_of_a_copy_in_a_folder_with_a_greek_name() {
        let root = TempDir::create("install-shortcut");
        let exe = root.path.join("Ζωή").join("nak.exe");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, "exe").unwrap();
        let shortcut = root.path.join("Μενού").join("NAK.lnk");
        os::write_shortcut_at(exe.to_str().unwrap(), &shortcut).unwrap();
        let bytes = fs::read(&shortcut).unwrap();
        let wide: Vec<u8> = "Ζωή".encode_utf16().flat_map(u16::to_le_bytes).collect();
        assert!(bytes.windows(wide.len()).any(|window| window == wide));
    }
}
