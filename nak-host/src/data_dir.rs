//! Every nak process and build of the user shares this folder, so a file changes only under its lock and through an
//! atomic rename, and a reader always meets a whole file.
#![forbid(unsafe_code)]

use std::env;
use std::ffi::OsStr;
use std::fs::{self, DirBuilder, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind, Read, Write};
use std::path::{self, Path, PathBuf};
use std::thread;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use crate::os::files::{
    FolderOwner, find_downloads_dir, find_marked_files, is_sharing_violation, read_dir_owner, restrict_dir_to_owner,
    restrict_file_to_owner,
};

pub const DATA_DIR_VARIABLE: &str = "NAK_DATA_DIR";
pub const CRASHES_DIR_NAME: &str = "crashes";
pub const THEMES_DIR_NAME: &str = "themes";
pub const DRAFTS_DIR_NAME: &str = "drafts";
pub const CRASH_REPORT_PREFIX: &str = "nak-crash-";
pub const CRASH_REPORT_SUFFIX: &str = ".txt";
pub const FILE_STAMP_BYTES: usize = 8 + 1 + 8 + 4;
const FLAG_SOURCE: &str = "Set by --data-dir";
const VARIABLE_SOURCE: &str = "Set by NAK_DATA_DIR";
const PORTABLE_SOURCE: &str = "The nak-data folder next to the program";
const DEFAULT_SOURCE: &str = "Default location";
const PORTABLE_DIR_NAME: &str = "nak-data";
const DATA_HOME_DIR_NAME: &str = "nak";
const LOCK_EXTENSION: &str = "lock";
const TEMPORARY_EXTENSION: &str = "tmp";
const OLD_SUFFIX: &str = ".old";
const RENAME_RETRIES: u32 = 3;
const RENAME_RETRY_WAIT: Duration = Duration::from_millis(20);
const NANOS_PER_SEC: u32 = 1_000_000_000;

#[derive(Clone, Debug, PartialEq)]
pub struct DataDir {
    pub path: PathBuf,
    pub source: &'static str,
}

impl DataDir {
    pub fn is_portable(&self) -> bool {
        self.source == PORTABLE_SOURCE
    }

    pub fn is_named(&self) -> bool {
        self.source == FLAG_SOURCE || self.source == VARIABLE_SOURCE
    }

    /// Creates the folder before a write of a file into it. The `nak-data` folder beside the program is made only by a
    /// choice of the person, so a write into one that another window moved away fails and does not bring it back where
    /// the next start finds it first.
    pub fn create_unless_portable(&self) -> Result<(), String> {
        match self.is_portable() {
            true => Ok(()),
            false => create_data_dir(&self.path),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum DownloadPlace {
    Downloads,
    Temporary,
}

#[derive(Clone, Debug, PartialEq)]
pub struct DataDirSignals {
    pub owner: FolderOwner,
    pub has_mark_of_web: bool,
    pub place: Option<DownloadPlace>,
}

impl DataDirSignals {
    pub fn raises_question(&self) -> bool {
        self.asks_at_every_start() || self.has_mark_of_web
    }

    /// Only the Mark of the Web goes with the answer `Use this folder`.
    pub fn asks_at_every_start(&self) -> bool {
        matches!(self.owner, FolderOwner::OtherAccount(_)) || self.place.is_some()
    }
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

    /// A modified time before 1970 encodes as unread, so it does not match itself after a decode.
    pub fn encode(&self) -> [u8; FILE_STAMP_BYTES] {
        let since_epoch = self.modified.and_then(|time| time.duration_since(UNIX_EPOCH).ok());
        let mut bytes = [0; FILE_STAMP_BYTES];
        let (len, rest) = bytes.split_at_mut(8);
        let (mark, rest) = rest.split_at_mut(1);
        let (secs, nanos) = rest.split_at_mut(8);
        len.copy_from_slice(&self.len.to_le_bytes());
        if let Some(since_epoch) = since_epoch {
            mark.fill(1);
            secs.copy_from_slice(&since_epoch.as_secs().to_le_bytes());
            nanos.copy_from_slice(&since_epoch.subsec_nanos().to_le_bytes());
        }
        bytes
    }

    pub fn decode(bytes: &[u8; FILE_STAMP_BYTES]) -> Option<Self> {
        let (len, rest) = bytes.split_first_chunk::<8>()?;
        let (&mark, rest) = rest.split_first()?;
        let (secs, rest) = rest.split_first_chunk::<8>()?;
        let nanos = u32::from_le_bytes(*rest.first_chunk::<4>()?);
        let (len, secs) = (u64::from_le_bytes(*len), u64::from_le_bytes(*secs));
        let modified = match mark {
            0 if secs == 0 && nanos == 0 => None,
            1 if nanos < NANOS_PER_SEC => Some(UNIX_EPOCH.checked_add(Duration::new(secs, nanos))?),
            _ => return None,
        };
        Some(Self { modified, len })
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum SeenFile {
    #[default]
    Unread,
    Missing,
    Present(FileStamp),
}

impl SeenFile {
    pub fn read(path: &Path) -> Self {
        match fs::metadata(path) {
            Ok(metadata) => Self::Present(FileStamp::from_metadata(&metadata)),
            Err(error) if error.kind() == ErrorKind::NotFound => Self::Missing,
            Err(_) => Self::Unread,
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
    let portable = exe_dir.map(build_portable_dir);
    if let Some(path) = portable.filter(|path| path.is_dir()) {
        return Some(DataDir {
            path,
            source: PORTABLE_SOURCE,
        });
    }
    data_home.map(|home| DataDir {
        path: build_home_data_dir(home),
        source: DEFAULT_SOURCE,
    })
}

/// The folder a move of `data_dir` goes to, the default folder of the computer for the `nak-data` folder beside the
/// program and that `nak-data` folder for the default one. A folder named by `--data-dir` or `NAK_DATA_DIR` does not
/// move.
pub fn find_move_target(data_dir: &DataDir, exe_dir: Option<&Path>, data_home: Option<&Path>) -> Option<DataDir> {
    match data_dir.source {
        PORTABLE_SOURCE => data_home.map(|home| DataDir {
            path: build_home_data_dir(home),
            source: DEFAULT_SOURCE,
        }),
        DEFAULT_SOURCE => exe_dir.map(|dir| DataDir {
            path: build_portable_dir(dir),
            source: PORTABLE_SOURCE,
        }),
        _ => None,
    }
}

pub fn build_portable_dir(exe_dir: &Path) -> PathBuf {
    exe_dir.join(PORTABLE_DIR_NAME)
}

pub fn build_home_data_dir(data_home: &Path) -> PathBuf {
    data_home.join(DATA_HOME_DIR_NAME)
}

/// A folder that is not there, or that holds lock files and temporary files only, holds no data.
pub fn is_unused_data_dir(dir: &Path) -> bool {
    match fs::read_dir(dir) {
        Ok(entries) => entries.flatten().all(|entry| is_working_file(&entry.file_name())),
        Err(error) => error.kind() == ErrorKind::NotFound,
    }
}

pub fn read_data_dir_signals(dir: &Path) -> DataDirSignals {
    DataDirSignals {
        owner: read_dir_owner(dir),
        has_mark_of_web: !find_marked_files(dir).is_empty(),
        place: find_download_place(dir, find_downloads_dir().as_deref(), &env::temp_dir()),
    }
}

/// Returns the first error after trying every file.
pub fn remove_mark_of_web(dir: &Path) -> Result<(), String> {
    let mut first_error = None;
    for stream in find_marked_files(dir) {
        if let Err(error) = fs::remove_file(&stream) {
            first_error.get_or_insert_with(|| format_file_error("remove", &stream, &error));
        }
    }
    first_error.map_or(Ok(()), Err)
}

/// Copies the files and folders of `from` into `to`, past the lock files and temporary files, and replaces a file of
/// the same name in `to`.
pub fn copy_data_dir(from: &Path, to: &Path) -> Result<(), String> {
    create_data_dir(to)?;
    let entries = fs::read_dir(from).map_err(|error| format_file_error("read", from, &error))?;
    for entry in entries {
        let entry = entry.map_err(|error| format_file_error("read", from, &error))?;
        let name = entry.file_name();
        if is_working_file(&name) {
            continue;
        }
        let [source, target] = [from, to].map(|dir| dir.join(&name));
        let file_type = entry
            .file_type()
            .map_err(|error| format_file_error("read", &source, &error))?;
        if file_type.is_dir() {
            copy_data_dir(&source, &target)?;
        } else {
            fs::copy(&source, &target).map_err(|error| format_file_error("copy", &source, &error))?;
        }
    }
    Ok(())
}

/// Replaces `file_name` under its lock with the bytes `update` makes of it. The folder is not created here, so the
/// caller decides whether a missing folder comes back.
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
    rename_with_retries(&temporary_path, &path, RENAME_RETRIES, RENAME_RETRY_WAIT)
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
    rename_with_retries(&path, &dir.join(name), RENAME_RETRIES, RENAME_RETRY_WAIT)
        .map_err(|error| format_file_error("rename", &path, &error))
}

/// Renames the folder to its name with `.old` at the end and returns that path, which the caller deletes. Windows
/// refuses the rename while another nak holds one of its files open, so the folder is not half removed.
pub fn move_data_dir_aside(dir: &Path) -> Result<PathBuf, String> {
    let mut old = dir.as_os_str().to_owned();
    old.push(OLD_SUFFIX);
    let old = PathBuf::from(old);
    let _ = fs::remove_dir_all(&old);
    fs::rename(dir, &old).map_err(|error| format_file_error("remove", dir, &error))?;
    Ok(old)
}

pub fn create_data_dir(dir: &Path) -> Result<(), String> {
    restrict_dir_to_owner(DirBuilder::new().recursive(true))
        .create(dir)
        .map_err(|error| format_file_error("create", dir, &error))
}

pub fn read_stamped_file(path: &Path, max_bytes: u64) -> io::Result<Option<(Vec<u8>, FileStamp)>> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(error) if error.kind() == ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error),
    };
    let stamp = FileStamp::from_metadata(&file.metadata()?);
    let mut bytes = Vec::new();
    file.take(max_bytes).read_to_end(&mut bytes)?;
    Ok(Some((bytes, stamp)))
}

pub fn format_file_error(action: &str, path: &Path, error: &io::Error) -> String {
    format!("cannot {action} {}: {error}", path.display())
}

pub(crate) fn lock_file(dir: &Path, file_name: &str) -> Result<File, String> {
    let lock_path = dir.join(format!("{file_name}.{LOCK_EXTENSION}"));
    let lock = open_lock_file(&lock_path)?;
    lock.lock()
        .map_err(|error| format_file_error("lock", &lock_path, &error))?;
    Ok(lock)
}

/// Opens the file of a lock, created when missing and left as it is when present.
pub(crate) fn open_lock_file(path: &Path) -> Result<File, String> {
    restrict_file_to_owner(OpenOptions::new().create(true).write(true).truncate(false))
        .open(path)
        .map_err(|error| format_file_error("open", path, &error))
}

pub(crate) fn rename_with_retries(from: &Path, to: &Path, retries: u32, wait: Duration) -> io::Result<()> {
    retry_while_held(retries, wait, || fs::rename(from, to))
}

/// Another process that holds the file for a moment (a scanner, an indexer, a nak that reads it) makes a rename or an
/// open fail with access denied or a sharing violation on Windows, so `attempt` runs again `retries` times, `wait` apart.
pub(crate) fn retry_while_held<T>(
    retries: u32,
    wait: Duration,
    mut attempt: impl FnMut() -> io::Result<T>,
) -> io::Result<T> {
    for _ in 0..retries {
        match attempt() {
            Err(error) if error.kind() == ErrorKind::PermissionDenied || is_sharing_violation(&error) => {
                thread::sleep(wait);
            }
            result => return result,
        }
    }
    attempt()
}

fn find_download_place(dir: &Path, downloads_dir: Option<&Path>, temporary_dir: &Path) -> Option<DownloadPlace> {
    // A temporary folder can come as a short 8.3 name, which only the full path of both sides compares
    let dir = canonicalize_or_keep(dir);
    if downloads_dir.is_some_and(|downloads| dir.starts_with(canonicalize_or_keep(downloads))) {
        return Some(DownloadPlace::Downloads);
    }
    dir.starts_with(canonicalize_or_keep(temporary_dir))
        .then_some(DownloadPlace::Temporary)
}

fn canonicalize_or_keep(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf())
}

fn is_working_file(name: &OsStr) -> bool {
    let extension = Path::new(name).extension();
    extension.is_some_and(|extension| extension == LOCK_EXTENSION || extension == TEMPORARY_EXTENSION)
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
    let mut file = restrict_file_to_owner(OpenOptions::new().write(true).create_new(true)).open(path)?;
    file.write_all(bytes)?;
    if needs_sync {
        file.sync_all()?;
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::cell::Cell;
    use std::env;
    use std::fs::TryLockError;
    use std::process;
    use std::time::Instant;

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

    /// A data folder named by `--data-dir`, which a write creates when it is missing.
    pub(crate) fn build_named_data_dir(path: &Path) -> DataDir {
        build_named_dir(path, FLAG_SOURCE).unwrap()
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

    // Catches a move that leaves a folder named by --data-dir, a move of the nak-data folder that does not go to the
    // computer, and a move of the default folder that does not go beside the program
    #[test]
    fn the_nak_data_folder_and_the_default_folder_move_to_each_other_and_a_named_folder_stays() {
        let exe = Path::new("program");
        let home = Path::new("home");
        let portable = DataDir {
            path: build_portable_dir(exe),
            source: PORTABLE_SOURCE,
        };
        let target = find_move_target(&portable, Some(exe), Some(home)).unwrap();
        assert_eq!(
            (target.path.as_path(), target.source),
            (home.join("nak").as_path(), DEFAULT_SOURCE)
        );
        let target = find_move_target(&target, Some(exe), Some(home)).unwrap();
        assert_eq!((target.path, target.source), (portable.path, PORTABLE_SOURCE));
        for source in [FLAG_SOURCE, VARIABLE_SOURCE] {
            let named = DataDir {
                path: PathBuf::from("profile"),
                source,
            };
            assert!(find_move_target(&named, Some(exe), Some(home)).is_none());
        }
    }

    // Catches a copy that leaves a nested folder behind, that copies the lock and temporary files of a running nak, or
    // that keeps the old bytes of a file the target already had, and a folder with data that reads as unused
    #[test]
    fn a_copy_of_a_data_folder_takes_every_file_and_folder_past_the_lock_and_temporary_files() {
        let root = TempDir::create("data-dir-copy");
        let [from, to] = ["from", "to"].map(|name| root.path.join(name));
        assert!(is_unused_data_dir(&from));
        fs::create_dir_all(from.join("crashes")).unwrap();
        for (name, bytes) in [
            ("settings.cfg", "address_bar=always\n"),
            ("settings.cfg.lock", ""),
            ("known_origins.bin.tmp", "half"),
            ("crashes/nak-crash-1-1.txt", "report"),
        ] {
            fs::write(from.join(name), bytes).unwrap();
        }
        fs::create_dir_all(&to).unwrap();
        fs::write(to.join("settings.cfg.lock"), "").unwrap();
        assert!(is_unused_data_dir(&to));
        fs::write(to.join("settings.cfg"), "tab_dots=off\n").unwrap();
        assert!(!is_unused_data_dir(&to));
        copy_data_dir(&from, &to).unwrap();
        assert_eq!(read_file_names(&to), ["crashes", "settings.cfg", "settings.cfg.lock"]);
        assert_eq!(
            fs::read_to_string(to.join("settings.cfg")).unwrap(),
            "address_bar=always\n"
        );
        assert_eq!(
            fs::read_to_string(to.join("crashes/nak-crash-1-1.txt")).unwrap(),
            "report"
        );
    }

    // Catches a row of the table of the plan that asks when it should open, or the reverse
    #[test]
    fn another_account_a_download_and_a_folder_of_downloads_raise_the_question() {
        let signals = |owner, has_mark_of_web, place| DataDirSignals {
            owner,
            has_mark_of_web,
            place,
        };
        let other = || FolderOwner::OtherAccount("PC\\maria".to_owned());
        let rows = vec![
            (1, signals(FolderOwner::Person, false, None), false, false),
            (2, signals(FolderOwner::Unreadable, false, None), false, false),
            (3, signals(FolderOwner::UnknownAccount, false, None), false, false),
            (4, signals(other(), false, None), true, true),
            (6, signals(FolderOwner::Person, true, None), true, false),
            (
                7,
                signals(FolderOwner::Person, false, Some(DownloadPlace::Downloads)),
                true,
                true,
            ),
            (
                8,
                signals(FolderOwner::Person, false, Some(DownloadPlace::Temporary)),
                true,
                true,
            ),
            (9, signals(other(), false, None), true, true),
            (10, signals(FolderOwner::Person, false, None), false, false),
        ];
        #[cfg(windows)]
        let rows = [
            rows,
            vec![(5, signals(FolderOwner::Administrators, false, None), false, false)],
        ]
        .concat();
        for (row, signals, asks, asks_again) in rows {
            assert_eq!(signals.raises_question(), asks, "row {row}");
            assert_eq!(signals.asks_at_every_start(), asks_again, "row {row}");
        }
    }

    #[test]
    fn a_folder_inside_downloads_or_the_temporary_folder_is_a_place_of_downloads() {
        let root = TempDir::create("data-dir-place");
        let [downloads, temporary, home] = ["downloads", "temporary", "home"].map(|name| root.path.join(name));
        let nested = downloads.join("nak").join("nak-data");
        for dir in [&nested, &temporary.join("nak-data"), &home.join("nak-data")] {
            fs::create_dir_all(dir).unwrap();
        }
        let find = |dir: &Path, downloads: Option<&Path>| find_download_place(dir, downloads, &temporary);
        assert_eq!(find(&nested, Some(&downloads)), Some(DownloadPlace::Downloads));
        assert_eq!(
            find(&temporary.join("nak-data"), Some(&downloads)),
            Some(DownloadPlace::Temporary)
        );
        assert_eq!(find(&home.join("nak-data"), Some(&downloads)), None);
        assert_eq!(find(&nested, None), None);
    }

    // Catches a read of the settings file only and a walk that skips subfolders
    #[cfg(windows)]
    #[test]
    fn the_mark_of_the_web_on_any_file_of_the_folder_is_found_and_removed() {
        let root = TempDir::create("data-dir-mark");
        for marked in ["settings.cfg", "pins/known_origins.bin"] {
            let dir = root.path.join(marked.replace(['/', '.'], "-"));
            fs::create_dir_all(dir.join("pins")).unwrap();
            fs::write(dir.join("crashes.txt"), "report").unwrap();
            assert!(find_marked_files(&dir).is_empty());
            fs::write(dir.join(marked), "data").unwrap();
            fs::write(
                format!("{}:Zone.Identifier", dir.join(marked).display()),
                "[ZoneTransfer]",
            )
            .unwrap();
            assert_eq!(find_marked_files(&dir).len(), 1, "{marked}");
            remove_mark_of_web(&dir).unwrap();
            assert!(find_marked_files(&dir).is_empty(), "{marked}");
            assert_eq!(fs::read_to_string(dir.join(marked)).unwrap(), "data");
        }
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
    fn an_update_leaves_only_the_file_and_its_lock_and_does_not_create_its_folder() {
        let root = TempDir::create("update-atomically");
        let dir = root.path.join("data");
        assert!(update_atomically(&dir, "state.cfg", false, |_| Ok(b"one".to_vec())).is_err());
        assert!(!dir.exists());
        create_data_dir(&dir).unwrap();
        let first = update_atomically(&dir, "state.cfg", false, |current| {
            assert!(current.is_none());
            Ok(b"one".to_vec())
        })
        .unwrap();
        assert_eq!(read_file_names(&dir), ["state.cfg", "state.cfg.lock"]);
        let path = dir.join("state.cfg");
        assert_eq!(first, FileStamp::from_metadata(&fs::metadata(&path).unwrap()));
        fs::write(dir.join("state.cfg.tmp"), b"half").unwrap();
        let second = update_atomically(&dir, "state.cfg", true, |current| {
            assert_eq!(current, Some(&b"one"[..]));
            Ok(b"three".to_vec())
        })
        .unwrap();
        assert_eq!(fs::read(&path).unwrap(), b"three");
        assert_ne!(second, first);
        assert_eq!(second, FileStamp::from_metadata(&fs::metadata(&path).unwrap()));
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
        // A process another test spawns in the moment between its fork and its exec holds a copy of every open
        // descriptor, the lock file included, so the lock frees once that child execs
        let after_return = File::open(&lock_path).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        loop {
            match after_return.try_lock() {
                Ok(()) => break,
                Err(TryLockError::WouldBlock) if Instant::now() < deadline => thread::sleep(Duration::from_millis(1)),
                Err(error) => panic!("the lock is held after the update returned {error:?}"),
            }
        }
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
