//! Every nak process and build of the user shares this folder, so a file changes only under its lock and through an atomic rename, and a reader always meets a whole file.
#![forbid(unsafe_code)]

use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Write};
use std::path::{self, Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime};

use crate::os::files::{restrict_dir_to_owner, restrict_file_to_owner};

pub const DATA_DIR_VARIABLE: &str = "NAK_DATA_DIR";
pub const CRASHES_DIR_NAME: &str = "crashes";
pub const CRASH_REPORT_PREFIX: &str = "nak-crash-";
pub const CRASH_REPORT_SUFFIX: &str = ".txt";
const FLAG_SOURCE: &str = "Set by --data-dir";
const VARIABLE_SOURCE: &str = "Set by NAK_DATA_DIR";
const PORTABLE_SOURCE: &str = "The nak-data folder next to the program";
const DEFAULT_SOURCE: &str = "Default location";
const PORTABLE_DIR_NAME: &str = "nak-data";
const DATA_HOME_DIR_NAME: &str = "nak";
const LOCK_EXTENSION: &str = "lock";
const TEMPORARY_EXTENSION: &str = "tmp";
const RENAME_RETRIES: u32 = 3;
const RENAME_RETRY_WAIT: Duration = Duration::from_millis(20);

pub struct DataDir {
    pub path: PathBuf,
    pub source: &'static str,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FileStamp {
    modified: Option<SystemTime>,
    len: u64,
}

impl FileStamp {
    pub fn from_metadata(metadata: &Metadata) -> Self {
        Self {
            modified: metadata.modified().ok(),
            len: metadata.len(),
        }
    }
}

pub fn find_data_dir(
    flag: Option<&Path>,
    variable: Option<&OsStr>,
    exe_dir: Option<&Path>,
    data_home: Option<&Path>,
) -> Option<DataDir> {
    if let Some(path) = flag {
        return build_named_dir(path, FLAG_SOURCE);
    }
    if let Some(value) = variable.filter(|value| !value.is_empty()) {
        return build_named_dir(Path::new(value), VARIABLE_SOURCE);
    }
    let portable = exe_dir.map(|dir| dir.join(PORTABLE_DIR_NAME));
    if let Some(path) = portable.filter(|path| path.is_dir()) {
        return Some(DataDir {
            path,
            source: PORTABLE_SOURCE,
        });
    }
    data_home.map(|home| DataDir {
        path: home.join(DATA_HOME_DIR_NAME),
        source: DEFAULT_SOURCE,
    })
}

pub fn update_atomically(
    dir: &Path,
    file_name: &str,
    needs_sync: bool,
    update: impl FnOnce(Option<&[u8]>) -> Result<Vec<u8>, String>,
) -> Result<FileStamp, String> {
    let _lock = lock_file(dir, file_name)?;
    let path = dir.join(file_name);
    let current = match fs::read(&path) {
        Ok(bytes) => Some(bytes),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => return Err(format_file_error("read", &path, &error)),
    };
    let bytes = update(current.as_deref())?;
    let temporary_path = dir.join(format!("{file_name}.{TEMPORARY_EXTENSION}"));
    write_temporary_file(&temporary_path, &bytes, needs_sync)
        .map_err(|error| format_file_error("write", &temporary_path, &error))?;
    rename_with_retries(&temporary_path, &path)
        .map_err(|error| format_file_error("replace", &path, &error))?;
    let metadata = fs::metadata(&path).map_err(|error| format_file_error("read", &path, &error))?;
    Ok(FileStamp::from_metadata(&metadata))
}

/// Renames `file_name` to the name `pick_name` returns for its path, under the lock of the file. `None` leaves the file.
pub fn rename_under_lock(
    dir: &Path,
    file_name: &str,
    pick_name: impl FnOnce(&Path) -> Option<String>,
) -> Result<(), String> {
    let _lock = lock_file(dir, file_name)?;
    let path = dir.join(file_name);
    let Some(name) = pick_name(&path) else {
        return Ok(());
    };
    rename_with_retries(&path, &dir.join(name))
        .map_err(|error| format_file_error("rename", &path, &error))
}

pub fn create_data_dir(dir: &Path) -> Result<(), String> {
    restrict_dir_to_owner(DirBuilder::new().recursive(true))
        .create(dir)
        .map_err(|error| format_file_error("create", dir, &error))
}

pub fn format_file_error(action: &str, path: &Path, error: &io::Error) -> String {
    format!("cannot {action} {}: {error}", path.display())
}

pub(crate) fn lock_file(dir: &Path, file_name: &str) -> Result<File, String> {
    create_data_dir(dir)?;
    let lock_path = dir.join(format!("{file_name}.{LOCK_EXTENSION}"));
    let lock = restrict_file_to_owner(OpenOptions::new().create(true).write(true).truncate(false))
        .open(&lock_path)
        .map_err(|error| format_file_error("open", &lock_path, &error))?;
    lock.lock()
        .map_err(|error| format_file_error("lock", &lock_path, &error))?;
    Ok(lock)
}

fn build_named_dir(path: &Path, source: &'static str) -> Option<DataDir> {
    let path = path::absolute(path).ok()?;
    Some(DataDir { path, source })
}

fn write_temporary_file(path: &Path, bytes: &[u8], needs_sync: bool) -> io::Result<()> {
    match fs::remove_file(path) {
        Err(error) if error.kind() != ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut file =
        restrict_file_to_owner(OpenOptions::new().write(true).create_new(true)).open(path)?;
    file.write_all(bytes)?;
    if needs_sync {
        file.sync_all()?;
    }
    Ok(())
}

fn rename_with_retries(from: &Path, to: &Path) -> io::Result<()> {
    for _ in 0..RENAME_RETRIES {
        match fs::rename(from, to) {
            Err(error) if error.kind() == ErrorKind::PermissionDenied => {
                thread::sleep(RENAME_RETRY_WAIT);
            }
            result => return result,
        }
    }
    fs::rename(from, to)
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::env;
    use std::fs::TryLockError;
    use std::process;

    use super::*;

    pub(crate) struct TempDir {
        pub(crate) path: PathBuf,
    }

    impl TempDir {
        pub(crate) fn create(test_name: &str) -> Self {
            let path = env::temp_dir().join(format!("nak-{test_name}-{}", process::id()));
            let _ = fs::remove_dir_all(&path);
            fs::create_dir_all(&path).unwrap();
            Self { path }
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.path);
        }
    }

    fn read_file_names(dir: &Path) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().into_string().unwrap())
            .collect();
        names.sort();
        names
    }

    #[test]
    fn the_first_source_that_names_a_folder_wins_and_an_empty_variable_names_none() {
        let exe = TempDir::create("data-dir-order");
        let flag = exe.path.join("flag");
        let variable = exe.path.join("variable");
        let empty = OsStr::new("");
        let home = exe.path.join("home");
        let find = |flag: Option<&Path>, variable: &OsStr| {
            find_data_dir(flag, Some(variable), Some(&exe.path), Some(&home)).unwrap()
        };
        let found = find(Some(&flag), variable.as_os_str());
        assert_eq!(found.path, flag);
        assert_eq!(found.source, FLAG_SOURCE);
        let found = find(None, variable.as_os_str());
        assert_eq!(found.path, variable);
        assert_eq!(found.source, VARIABLE_SOURCE);
        let found = find(None, empty);
        assert_eq!(found.path, home.join("nak"));
        assert_eq!(found.source, DEFAULT_SOURCE);
        fs::create_dir(exe.path.join("nak-data")).unwrap();
        let found = find(None, empty);
        assert_eq!(found.path, exe.path.join("nak-data"));
        assert_eq!(found.source, PORTABLE_SOURCE);
        assert_eq!(find(Some(&flag), empty).path, flag);
        assert!(find_data_dir(None, Some(empty), None, None).is_none());
    }

    #[test]
    fn a_relative_folder_becomes_absolute_against_the_working_directory() {
        let working_dir = env::current_dir().unwrap();
        let from_flag = find_data_dir(Some(Path::new("profile")), None, None, None).unwrap();
        assert_eq!(from_flag.path, working_dir.join("profile"));
        let from_variable = find_data_dir(None, Some(OsStr::new("profile")), None, None).unwrap();
        assert_eq!(from_variable.path, working_dir.join("profile"));
    }

    #[test]
    fn an_update_creates_its_folder_and_leaves_only_the_file_and_its_lock() {
        let root = TempDir::create("update-atomically");
        let dir = root.path.join("data");
        let first = update_atomically(&dir, "state.cfg", false, |current| {
            assert!(current.is_none());
            Ok(b"one".to_vec())
        })
        .unwrap();
        assert_eq!(read_file_names(&dir), ["state.cfg", "state.cfg.lock"]);
        let path = dir.join("state.cfg");
        assert_eq!(
            first,
            FileStamp::from_metadata(&fs::metadata(&path).unwrap())
        );
        fs::write(dir.join("state.cfg.tmp"), b"half").unwrap();
        let second = update_atomically(&dir, "state.cfg", true, |current| {
            assert_eq!(current, Some(&b"one"[..]));
            Ok(b"three".to_vec())
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"three");
        assert_ne!(second, first);
        assert_eq!(
            second,
            FileStamp::from_metadata(&fs::metadata(&path).unwrap())
        );
        assert_eq!(read_file_names(&dir), ["state.cfg", "state.cfg.lock"]);
    }

    #[test]
    fn an_update_holds_the_lock_of_its_file_until_it_returns() {
        let root = TempDir::create("update-lock");
        let lock_path = root.path.join("state.cfg.lock");
        update_atomically(&root.path, "state.cfg", false, |_| {
            let second = File::open(&lock_path).unwrap();
            assert!(matches!(second.try_lock(), Err(TryLockError::WouldBlock)));
            Ok(Vec::new())
        })
        .unwrap();
        File::open(&lock_path).unwrap().try_lock().unwrap();
    }

    #[test]
    fn a_file_that_cannot_be_read_is_never_replaced() {
        let root = TempDir::create("update-unreadable");
        fs::create_dir(root.path.join("state.cfg")).unwrap();
        let is_updated = Cell::new(false);
        let result = update_atomically(&root.path, "state.cfg", false, |_| {
            is_updated.set(true);
            Ok(Vec::new())
        });
        assert!(result.is_err());
        assert!(!is_updated.get());
        assert!(root.path.join("state.cfg").is_dir());
        assert_eq!(read_file_names(&root.path), ["state.cfg", "state.cfg.lock"]);
    }
}
