//! Installs nak for the current user with no administrator rights. On Windows the copy goes to
//! `%LocalAppData%\Programs\nak` with a Start Menu shortcut and an entry in the installed apps of Windows, and on Linux
//! to `~/.local/bin` with an entry in the applications menu.

use std::env;
use std::fs;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};

use crate::data_dir::{build_home_data_dir, copy_data_dir, is_unused_data_dir};
use crate::os::associations::{self, Registration};
use crate::os::files::find_data_home;

pub use os::find_installed_exe;

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InstallChoices {
    pub adds_shortcut: bool,
    pub registers: bool,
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
    },
}

pub fn read_installation() -> Installation {
    let Ok(installed) = find_installed_exe() else {
        return Installation::Unavailable;
    };
    let Ok(installed_file) = fs::canonicalize(&installed) else {
        return Installation::NotInstalled { exe: installed };
    };
    let this_file = env::current_exe().and_then(fs::canonicalize);
    if this_file.is_ok_and(|this_file| this_file == installed_file) {
        Installation::ThisCopy { exe: installed }
    } else {
        Installation::AnotherCopy { exe: installed }
    }
}

/// The window that installs keeps running from where it started, and the shortcut and the links open the installed copy
/// from then on. `portable`, the `nak-data` folder this nak uses, is copied to the data folder of the computer when that
/// folder holds no data yet.
pub fn install(choices: InstallChoices, portable: Option<&Path>) -> Result<(), String> {
    let exe = env::current_exe().map_err(|error| format!("cannot read the path of nak: {error}"))?;
    let installed = find_installed_exe()?;
    if !matches!(read_installation(), Installation::ThisCopy { .. }) {
        os::copy_exe(&exe, &installed)?;
    }
    let installed_text = to_unicode_path(&installed)?;
    if choices.adds_shortcut {
        os::write_shortcut(installed_text)?;
    } else {
        os::remove_shortcut()?;
    }
    os::write_apps_entry(installed_text)?;
    if choices.registers {
        associations::register_exe(installed_text)?;
    }
    match portable {
        Some(portable) => copy_portable_data(portable, &build_home_data_dir(&find_data_home()?)),
        None => Ok(()),
    }
}

/// The data folder stays, and a registration of another copy of nak stays too.
pub fn uninstall() -> Result<(), String> {
    let installed = find_installed_exe()?;
    let installed_text = to_unicode_path(&installed)?;
    if associations::read_registration_of(installed_text) == Registration::RegisteredToThisNak {
        associations::unregister_exe(installed_text)?;
    }
    os::remove_shortcut()?;
    os::remove_apps_entry()?;
    os::remove_exe(&installed)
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

fn to_unicode_path(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("the path {} is not valid Unicode", path.display()))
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
    use std::fs;
    use std::io::{self, ErrorKind};
    use std::path::{Path, PathBuf};
    use std::process;
    use std::ptr;
    use std::time::{SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::System::Com::{
        CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx,
        CoUninitialize,
    };
    use windows_sys::Win32::UI::Shell::ShellLink;
    use windows_sys::core::{GUID, HRESULT};

    use super::remove_file;
    use crate::os::files::find_data_home;
    use crate::os::registry::{delete_key, encode_wide, write_value};

    const PROGRAMS_DIR_NAME: &str = "Programs";
    const INSTALL_DIR_NAME: &str = "nak";
    const EXE_NAME: &str = "nak.exe";
    const OLD_EXE_NAME: &str = "nak.exe.old";
    const MARK_OF_THE_WEB_STREAM: &str = ":Zone.Identifier";
    const START_MENU_VARIABLE: &str = "APPDATA";
    const START_MENU_DIR: &str = "Microsoft\\Windows\\Start Menu\\Programs";
    const SHORTCUT_NAME: &str = "NAK.lnk";
    const APPS_ENTRY_KEY: &str = "Software\\Microsoft\\Windows\\CurrentVersion\\Uninstall\\nak";
    const APP_NAME: &str = "NAK";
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

    pub fn find_installed_exe() -> Result<PathBuf, String> {
        let data_home = find_data_home()?;
        Ok(data_home.join(PROGRAMS_DIR_NAME).join(INSTALL_DIR_NAME).join(EXE_NAME))
    }

    // Windows renames an exe that runs, so an installed copy that runs makes room for the new one under the old name
    pub(super) fn copy_exe(from: &Path, to: &Path) -> Result<(), String> {
        let Some(dir) = to.parent() else {
            return Err(format!("{} has no folder", to.display()));
        };
        fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        if let Some(programs) = dir.parent() {
            let _ = fs::remove_file(programs.join(OLD_EXE_NAME));
        }
        let old = dir.join(OLD_EXE_NAME);
        if old.exists() && fs::remove_file(&old).is_err() {
            move_out(&old)?;
        }
        let has_old = match fs::rename(to, &old) {
            Ok(()) => true,
            Err(error) if error.kind() == ErrorKind::NotFound => false,
            Err(error) => return Err(format!("cannot rename {}: {error}", to.display())),
        };
        // A copy that fails leaves the shortcut and the links on the copy that was there
        if let Err(error) = fs::copy(from, to) {
            let _ = fs::remove_file(to);
            if has_old {
                let _ = fs::rename(&old, to);
            }
            return Err(format!("cannot copy {} to {}: {error}", from.display(), to.display()));
        }
        let mut mark_of_the_web = to.as_os_str().to_owned();
        mark_of_the_web.push(MARK_OF_THE_WEB_STREAM);
        let _ = fs::remove_file(mark_of_the_web);
        if has_old {
            let _ = fs::remove_file(&old);
        }
        Ok(())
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
        write_value(APPS_ENTRY_KEY, "DisplayVersion", env!("CARGO_PKG_VERSION"))?;
        write_value(APPS_ENTRY_KEY, "InstallLocation", dir)?;
        write_value(APPS_ENTRY_KEY, "UninstallString", &format!("\"{exe}\" --uninstall"))
    }

    pub(super) fn remove_apps_entry() -> Result<(), String> {
        delete_key(APPS_ENTRY_KEY).map(|_| ())
    }

    // A folder that holds files of the person besides the two copies stays
    pub(super) fn remove_exe(exe: &Path) -> Result<(), String> {
        let Some(dir) = exe.parent() else {
            return Ok(());
        };
        for path in [exe.to_path_buf(), dir.join(OLD_EXE_NAME)] {
            if path.exists() && fs::remove_file(&path).is_err() {
                move_out(&path)?;
            }
        }
        match fs::remove_dir(dir) {
            Err(error) if !matches!(error.kind(), ErrorKind::NotFound | ErrorKind::DirectoryNotEmpty) => {
                Err(format!("cannot remove {}: {error}", dir.display()))
            }
            _ => Ok(()),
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
    use std::fs::{self, Permissions};
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};

    use super::remove_file;
    use crate::os::associations::{remove_menu_entry, write_menu_entry};

    const BIN_DIR: &str = ".local/bin";
    const EXE_NAME: &str = "nak";
    const NEW_EXE_NAME: &str = ".nak.new";
    const EXE_MODE: u32 = 0o755;

    pub fn find_installed_exe() -> Result<PathBuf, String> {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|dir| dir.is_absolute())
            .ok_or("HOME is not set")?;
        Ok(home.join(BIN_DIR).join(EXE_NAME))
    }

    // A rename replaces a binary that runs, where a write into it fails with ETXTBSY
    pub(super) fn copy_exe(from: &Path, to: &Path) -> Result<(), String> {
        let Some(dir) = to.parent() else {
            return Err(format!("{} has no folder", to.display()));
        };
        fs::create_dir_all(dir).map_err(|error| format!("cannot create {}: {error}", dir.display()))?;
        let new = dir.join(NEW_EXE_NAME);
        fs::copy(from, &new)
            .map_err(|error| format!("cannot copy {} to {}: {error}", from.display(), new.display()))?;
        fs::set_permissions(&new, Permissions::from_mode(EXE_MODE))
            .map_err(|error| format!("cannot make {} executable: {error}", new.display()))?;
        fs::rename(&new, to).map_err(|error| format!("cannot replace {}: {error}", to.display()))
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

    pub(super) fn remove_apps_entry() -> Result<(), String> {
        Ok(())
    }

    pub(super) fn remove_exe(exe: &Path) -> Result<(), String> {
        remove_file(exe).map(|_| ())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::data_dir::tests::TempDir;

    // Catches a running copy that blocks the new one, the old bytes left in place of the new ones, and an uninstall that
    // leaves the copy behind
    #[test]
    fn a_second_install_replaces_the_copy_and_an_uninstall_removes_it() {
        let root = TempDir::create("install-copy");
        let [first, second] = ["first", "second"].map(|name| root.path.join(name));
        fs::write(&first, "first").unwrap();
        fs::write(&second, "second").unwrap();
        let installed = root.path.join("Programs").join("nak").join("nak.exe");
        os::copy_exe(&first, &installed).unwrap();
        os::copy_exe(&second, &installed).unwrap();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "second");
        assert!(!installed.with_extension("exe.old").exists());
        os::remove_exe(&installed).unwrap();
        assert!(!installed.exists());
        #[cfg(windows)]
        {
            assert!(!installed.parent().unwrap().exists());
            let moved = format!("nak-{}-", std::process::id());
            for entry in fs::read_dir(env::temp_dir()).unwrap().flatten() {
                if entry.file_name().to_string_lossy().starts_with(&moved) {
                    let _ = fs::remove_file(entry.path());
                }
            }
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
        os::copy_exe(&first, &installed).unwrap();
        assert!(os::copy_exe(&root.path.join("missing"), &installed).is_err());
        assert_eq!(fs::read_to_string(&installed).unwrap(), "first");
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
        os::copy_exe(&downloaded, &installed).unwrap();
        assert_eq!(fs::read_to_string(&installed).unwrap(), "exe");
        assert!(!mark(&installed).exists());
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
