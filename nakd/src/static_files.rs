//! Static asset resolver and chunked file reader for the `QUERY` and `STREAM` jobs of `StaticFiles` on local storage.
//! Enforces canonical containment inside each app's asset root and reads regular files off `mio` threads.
#![forbid(unsafe_code)]

use std::fs::{self, File, OpenOptions};
use std::io::{self, ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;

use nak_abi::wire::{CONTENT_BYTES, MAX_RESPONSE_BYTES, OUTCOME_OK, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED};

use crate::catalog::is_windows_device_name;
use crate::core::{BodyOutcome, Completion, ExchangeId, RequestHead};
use crate::limits::OpenFileGuard;
use crate::upstream::{format_app_suffix, is_under_prefix};

pub(crate) const STATIC_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum StaticOpenError {
    NotFound,
    Oversized { len: u64, limit: u32 },
}

impl StaticOpenError {
    fn transport_code(self) -> u32 {
        match self {
            Self::NotFound => TRANSPORT_ERR_NOT_FOUND,
            Self::Oversized { .. } => TRANSPORT_ERR_OVERSIZED,
        }
    }
}

pub(crate) struct OpenedStatic {
    pub(crate) total_len: u32,
    first_chunk: Bytes,
    reader: Option<StaticReader>,
}

pub(crate) struct StaticReader {
    file: File,
    remaining: usize,
    _guard: OpenFileGuard,
}

impl StaticReader {
    fn read_next_chunk(mut self) -> BodyOutcome {
        let target = self.remaining.min(STATIC_CHUNK_BYTES);
        let Ok(chunk) = read_full_chunk(&mut self.file, target) else {
            return BodyOutcome::Aborted;
        };
        if chunk.len() < target {
            return BodyOutcome::Aborted;
        }
        self.remaining -= chunk.len();
        let next = (self.remaining > 0).then_some(self);
        BodyOutcome::Chunk { chunk, next }
    }
}

pub(crate) enum DiskRequest {
    Open {
        exchange_id: ExchangeId,
        head: RequestHead,
        guard: OpenFileGuard,
    },
    ReadChunk {
        exchange_id: ExchangeId,
        reader: StaticReader,
    },
}

impl DiskRequest {
    pub(crate) fn execute(self, static_files: &StaticFiles) -> Completion {
        match self {
            Self::Open {
                exchange_id,
                head,
                guard,
            } => {
                let shared = Arc::clone(guard.shared());
                let outcome = match static_files.open_and_read_first(&head.slug, &head.route, guard) {
                    Ok(opened) => BodyOutcome::Head {
                        outcome: OUTCOME_OK,
                        content_type: CONTENT_BYTES,
                        code: 0,
                        total_len: opened.total_len,
                        chunk: opened.first_chunk,
                        next: opened.reader,
                    },
                    Err(error) => {
                        if let StaticOpenError::Oversized { len, limit } = error {
                            let path = head.route.split_once('?').map_or(&*head.route, |(path, _)| path);
                            let text = format!(
                                "the static file {path}{} is {len} bytes, above {limit}",
                                format_app_suffix(&head.slug)
                            );
                            shared.record_reply_failure(text, Instant::now());
                        }
                        BodyOutcome::Failed(error.transport_code())
                    }
                };
                Completion::Disk { exchange_id, outcome }
            }
            Self::ReadChunk { exchange_id, reader } => Completion::Disk {
                exchange_id,
                outcome: reader.read_next_chunk(),
            },
        }
    }
}

#[derive(Clone)]
pub(crate) struct StaticFolder {
    pub(crate) slug: Box<str>,
    pub(crate) prefix: Box<str>,
    pub(crate) folder: PathBuf,
    pub(crate) hidden_app_folder: Option<PathBuf>,
}

#[rustfmt::skip]
pub(crate) struct StaticFiles {
    pub(crate) max_file_len : u32,
    files_folder      : PathBuf,
    excluded_key      : PathBuf,
    hidden_folders    : Vec<PathBuf>,
    static_folders    : Vec<StaticFolder>,
    startup_canon_key : Option<PathBuf>,
    #[cfg(unix)]
    startup_key_inode : Option<(u64, u64)>,
}

impl StaticFiles {
    pub(crate) fn new(
        files_folder: PathBuf,
        excluded_key: PathBuf,
        hidden_folders: Vec<PathBuf>,
        static_folders: Vec<StaticFolder>,
    ) -> Self {
        let startup_canon_key = fs::canonicalize(&excluded_key).ok();
        #[cfg(unix)]
        let startup_key_inode = fs::metadata(&excluded_key).ok().map(|meta| (meta.dev(), meta.ino()));
        Self {
            max_file_len: MAX_RESPONSE_BYTES,
            files_folder,
            excluded_key,
            hidden_folders,
            static_folders,
            startup_canon_key,
            #[cfg(unix)]
            startup_key_inode,
        }
    }

    pub(crate) fn open_and_read_first(
        &self,
        slug: &str,
        route: &str,
        guard: OpenFileGuard,
    ) -> Result<OpenedStatic, StaticOpenError> {
        let raw_path = route.split_once('?').map_or(route, |(path, _)| path);
        let rel_sub = validate_raw_relative_path(raw_path)?;
        let app_root = if slug.is_empty() {
            self.files_folder.clone()
        } else {
            self.files_folder.join(slug)
        };
        let candidate = app_root.join(&rel_sub);

        // Layer 2 resolves 8.3 short names, case, trailing Win32 characters, and symlinks
        let canon_base = fs::canonicalize(&self.files_folder).map_err(|_| StaticOpenError::NotFound)?;
        let canon_file = fs::canonicalize(&candidate).map_err(|_| StaticOpenError::NotFound)?;

        // @SECURITY Layer 3 checks containment against `canon_base` first so `<dir>/<slug>` symlinks cannot escape
        // `<dir>` or target hidden dotdirs inside `<dir>`
        validate_canonical_relative(&canon_file, &canon_base)?;
        if !slug.is_empty() {
            let canon_slug = fs::canonicalize(&app_root).map_err(|_| StaticOpenError::NotFound)?;
            validate_canonical_relative(&canon_file, &canon_slug)?;
        }
        let static_folder = self
            .static_folders
            .iter()
            .find(|folder| *folder.slug == *slug && is_under_prefix(&folder.prefix, raw_path));
        if let Some(static_folder) = static_folder
            && !is_inside(&canon_file, &static_folder.folder, &canon_base)
        {
            return Err(StaticOpenError::NotFound);
        }

        let file_name = canon_file
            .file_name()
            .and_then(|name| name.to_str())
            .ok_or(StaticOpenError::NotFound)?;
        if is_forbidden_file_name(file_name) {
            return Err(StaticOpenError::NotFound);
        }
        if self.startup_canon_key.as_deref() == Some(canon_file.as_path())
            || fs::canonicalize(&self.excluded_key).is_ok_and(|canon_key| canon_key == canon_file)
        {
            return Err(StaticOpenError::NotFound);
        }
        let passed_folder = static_folder.and_then(|folder| folder.hidden_app_folder.as_deref());
        if self.is_hidden(&canon_file, &canon_base, passed_folder) {
            return Err(StaticOpenError::NotFound);
        }

        // @SECURITY Layer 4 verifies a regular file via `symlink_metadata` before non-blocking open and re-checks the fd
        let pre_meta = fs::symlink_metadata(&canon_file).map_err(|_| StaticOpenError::NotFound)?;
        if !pre_meta.file_type().is_file() {
            return Err(StaticOpenError::NotFound);
        }
        let mut file = open_nonblocking_regular(&canon_file).map_err(|_| StaticOpenError::NotFound)?;
        let post_meta = file.metadata().map_err(|_| StaticOpenError::NotFound)?;
        if !post_meta.file_type().is_file() {
            return Err(StaticOpenError::NotFound);
        }
        #[cfg(unix)]
        {
            let file_id = (post_meta.dev(), post_meta.ino());
            if (pre_meta.dev(), pre_meta.ino()) != file_id || self.is_excluded_inode(file_id) {
                return Err(StaticOpenError::NotFound);
            }
        }

        let total_len = post_meta.len();
        if total_len > u64::from(self.max_file_len) {
            return Err(StaticOpenError::Oversized {
                len: total_len,
                limit: self.max_file_len,
            });
        }

        let total_usize = total_len as usize;
        let first_target = total_usize.min(STATIC_CHUNK_BYTES);
        let first_chunk = read_full_chunk(&mut file, first_target).map_err(|_| StaticOpenError::NotFound)?;
        if first_chunk.len() < first_target {
            return Ok(OpenedStatic {
                total_len: first_chunk.len() as u32,
                first_chunk,
                reader: None,
            });
        }
        let remaining = total_usize - first_chunk.len();
        let reader = (remaining > 0).then_some(StaticReader {
            file,
            remaining,
            _guard: guard,
        });
        Ok(OpenedStatic {
            total_len: total_len as u32,
            first_chunk,
            reader,
        })
    }

    #[cfg(unix)]
    fn is_excluded_inode(&self, file_id: (u64, u64)) -> bool {
        self.startup_key_inode == Some(file_id)
            || fs::metadata(&self.excluded_key)
                .ok()
                .is_some_and(|meta| (meta.dev(), meta.ino()) == file_id)
    }

    // @SECURITY Every open checks every hidden folder, since the root app has `<dir>` as its root and an app folder that
    // is a link reaches a hidden folder under another name. `realpath` keeps the case that a request wrote on a casefold
    // mount (`ext4 +F`, APFS), so the folder and the ancestors of the file compare by inode. A folder that does not
    // exist hides zero files.
    #[cfg(unix)]
    fn is_hidden(&self, canon_file: &Path, canon_base: &Path, passed: Option<&Path>) -> bool {
        let hidden: Vec<(u64, u64)> = self
            .hidden_folders
            .iter()
            .filter(|folder| Some(folder.as_path()) != passed)
            .filter_map(|folder| fs::metadata(folder).ok())
            .map(|meta| (meta.dev(), meta.ino()))
            .collect();
        !hidden.is_empty()
            && canon_file
                .ancestors()
                .take_while(|ancestor| *ancestor != canon_base)
                .any(|ancestor| {
                    fs::symlink_metadata(ancestor).is_ok_and(|meta| hidden.contains(&(meta.dev(), meta.ino())))
                })
    }

    #[cfg(not(unix))]
    fn is_hidden(&self, canon_file: &Path, _canon_base: &Path, passed: Option<&Path>) -> bool {
        self.hidden_folders
            .iter()
            .filter(|folder| Some(folder.as_path()) != passed)
            .any(|folder| fs::canonicalize(folder).is_ok_and(|canon_hidden| canon_file.starts_with(canon_hidden)))
    }
}

// @SECURITY A file under a `--static` prefix is served only from inside the folder of the prefix, which a link inside
// it cannot leave. The ancestors compare by inode for the same reason as in `is_hidden`.
#[cfg(unix)]
fn is_inside(canon_file: &Path, folder: &Path, canon_base: &Path) -> bool {
    let Ok(meta) = fs::metadata(folder) else {
        return false;
    };
    let folder_id = (meta.dev(), meta.ino());
    canon_file
        .ancestors()
        .take_while(|ancestor| *ancestor != canon_base)
        .any(|ancestor| fs::symlink_metadata(ancestor).is_ok_and(|meta| (meta.dev(), meta.ino()) == folder_id))
}

#[cfg(not(unix))]
fn is_inside(canon_file: &Path, folder: &Path, _canon_base: &Path) -> bool {
    fs::canonicalize(folder).is_ok_and(|canon_folder| canon_file.starts_with(canon_folder))
}

/// Layer 1 raw segment check rejecting `..`, `\`, NUL, colon, `~`, empty segments, dotfiles, trailing `.`/`' '`, and devices.
fn validate_raw_relative_path(raw_path: &str) -> Result<PathBuf, StaticOpenError> {
    let rel = raw_path.strip_prefix('/').ok_or(StaticOpenError::NotFound)?;
    let mut out = PathBuf::new();
    let mut last_seg = "";
    for seg in rel.split('/') {
        if !is_safe_segment(seg) {
            return Err(StaticOpenError::NotFound);
        }
        last_seg = seg;
        out.push(seg);
    }
    if is_forbidden_file_name(last_seg) {
        return Err(StaticOpenError::NotFound);
    }
    Ok(out)
}

fn validate_canonical_relative(canon_file: &Path, canon_root: &Path) -> Result<(), StaticOpenError> {
    let rel = canon_file
        .strip_prefix(canon_root)
        .map_err(|_| StaticOpenError::NotFound)?;
    let mut has_segment = false;
    for component in rel.components() {
        let Component::Normal(os_name) = component else {
            return Err(StaticOpenError::NotFound);
        };
        let name = os_name.to_str().ok_or(StaticOpenError::NotFound)?;
        if !is_safe_segment(name) {
            return Err(StaticOpenError::NotFound);
        }
        has_segment = true;
    }
    if !has_segment {
        return Err(StaticOpenError::NotFound);
    }
    Ok(())
}

// @SECURITY Reject `~` alongside `.` prefixes so Unix `realpath` over NTFS, DrvFS, FAT, or SMB mounts cannot
// resolve DOS 8.3 or Samba short-name aliases (`GIT~1`, `HIDDEN~1`, `KEY~1`) to hidden dotfiles or backup files
pub(crate) fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && !seg.ends_with(['.', ' '])
        && !seg.bytes().any(|byte| matches!(byte, b'\\' | 0 | b':' | b'~'))
        && !is_windows_device_name(seg)
}

// @SECURITY Fold each character through lowercase then uppercase so Unicode casefold mounts (`ext4 +F`, APFS)
// map both Kelvin `U+212A` and long-s `U+017F` to ASCII `K` and `S` without directory scans, and block `.key.`
// or `.pem.` backup names (`dev.key.bak`, `privkey.pem.1`) alongside terminal `.key`, `.pem`, `.nak`, and `.sym`
fn is_forbidden_file_name(file_name: &str) -> bool {
    let folded: String = file_name
        .chars()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .collect();
    let mut parts = folded.split('.');
    let _stem = parts.next();
    let mut last = None;
    for ext in parts {
        if matches!(ext, "KEY" | "PEM") {
            return true;
        }
        last = Some(ext);
    }
    matches!(last, Some("NAK" | "SYM"))
}

#[cfg(unix)]
fn open_nonblocking_regular(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NONBLOCK | libc::O_NOFOLLOW)
        .open(path)
}

#[cfg(not(unix))]
fn open_nonblocking_regular(path: &Path) -> io::Result<File> {
    OpenOptions::new().read(true).open(path)
}

fn read_full_chunk(file: &mut File, target: usize) -> io::Result<Bytes> {
    if target == 0 {
        return Ok(Bytes::new());
    }
    let mut buf = vec![0u8; target];
    let mut filled = 0;
    while filled < target {
        #[expect(clippy::indexing_slicing, reason = "filled < target, the length of buf")]
        let read = file.read(&mut buf[filled..]);
        match read {
            Ok(0) => break,
            Ok(n) => filled += n,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    buf.truncate(filled);
    Ok(Bytes::from(buf))
}

#[cfg(test)]
impl StaticFiles {
    pub(crate) fn with_max_file_len(&self, max_file_len: u32) -> Self {
        Self {
            max_file_len,
            files_folder: self.files_folder.clone(),
            excluded_key: self.excluded_key.clone(),
            hidden_folders: self.hidden_folders.clone(),
            static_folders: self.static_folders.clone(),
            startup_canon_key: self.startup_canon_key.clone(),
            #[cfg(unix)]
            startup_key_inode: self.startup_key_inode,
        }
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
