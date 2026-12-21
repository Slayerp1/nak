//! Static asset resolver and chunked file reader for the `QUERY` and `STREAM` jobs of `StaticFiles` on local storage.
//! Enforces canonical containment inside each app's asset root and reads regular files off `mio` threads, and serves
//! the assets of an app packed as one file from that file.
#![forbid(unsafe_code)]

use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;

use nak_abi::wire::{CONTENT_BYTES, MAX_RESPONSE_BYTES, OUTCOME_OK, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED};
use nak_pack::one_file::OneFileAssets;
use nak_pack::site::{SiteFile, find_relative_path, is_inside_canonical, open_regular_file, try_resolve_site_file};

use crate::catalog::AppFiles;
use crate::core::{BodyOutcome, Completion, ExchangeId};
use crate::limits::{FailureKind, OpenFileGuard, SharedLimits};
use crate::upstream::{format_app_suffix, is_under_prefix};

pub(crate) const STATIC_CHUNK_BYTES: usize = 64 * 1024;

#[derive(Debug)]
pub(crate) enum StaticOpenError {
    NotFound,
    ClosedFolder { path: String, error: io::Error },
    Failed(io::Error),
    Oversized { len: u64, limit: u32 },
}

impl StaticOpenError {
    // Client requests can target missing paths or directories, so both map silently to `NotFound`
    fn from_open(error: io::Error) -> Self {
        match error.kind() {
            ErrorKind::NotFound | ErrorKind::InvalidInput => Self::NotFound,
            _ => Self::Failed(error),
        }
    }

    fn build_outcome(&self) -> BodyOutcome {
        match self {
            Self::NotFound => BodyOutcome::Failed(TRANSPORT_ERR_NOT_FOUND),
            Self::ClosedFolder { .. } | Self::Failed(_) => BodyOutcome::FileError,
            Self::Oversized { .. } => BodyOutcome::Failed(TRANSPORT_ERR_OVERSIZED),
        }
    }

    fn record(&self, request: &StaticRequest, shared: &SharedLimits) {
        let (kind, subject, text) = match self {
            Self::NotFound => return,
            Self::ClosedFolder { path, error } => {
                let subject = format!("static folder {path}{}", format_app_suffix(&request.slug));
                (FailureKind::File, subject, format_file_error(error))
            }
            Self::Failed(error) => (FailureKind::File, request.format_subject(), format_file_error(error)),
            Self::Oversized { len, limit } => {
                let text = format!("size {len} bytes exceeds {limit}");
                (FailureKind::Oversized, request.format_subject(), text)
            }
        };
        shared.record_failure(kind, subject, text, Instant::now());
    }
}

pub(crate) struct OpenedStatic {
    pub(crate) total_len: u32,
    first_chunk: Bytes,
    reader: Option<StaticReader>,
}

pub(crate) struct StaticReader {
    source: ChunkSource,
    remaining: usize,
    subject: String,
    guard: OpenFileGuard,
}

impl StaticReader {
    fn read_next_chunk(mut self) -> BodyOutcome {
        let chunk = match self.source.read_chunk(self.remaining.min(STATIC_CHUNK_BYTES)) {
            Ok(chunk) => chunk,
            Err(error) => {
                let error = format_file_error(&error);
                (self.guard.shared()).record_failure(FailureKind::File, self.subject, error, Instant::now());
                return BodyOutcome::Aborted;
            }
        };
        self.remaining -= chunk.len();
        let next = (self.remaining > 0).then_some(self);
        BodyOutcome::Chunk { chunk, next }
    }
}

pub(crate) struct StaticRequest {
    pub(crate) slug: Box<str>,
    pub(crate) route: Box<str>,
    pub(crate) files: AppFiles,
}

impl StaticRequest {
    pub(crate) fn heap_len(&self) -> usize {
        self.slug.len() + self.route.len()
    }

    fn path(&self) -> &str {
        self.route.split_once('?').map_or(&*self.route, |(path, _)| path)
    }

    fn format_subject(&self) -> String {
        format!("static file {}{}", self.path(), format_app_suffix(&self.slug))
    }
}

pub(crate) enum DiskRequest {
    Open {
        exchange_id: ExchangeId,
        request: StaticRequest,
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
                request,
                guard,
            } => {
                let shared = Arc::clone(guard.shared());
                let outcome = match static_files.open_and_read_first(&request, guard) {
                    Ok(opened) => BodyOutcome::Head {
                        outcome: OUTCOME_OK,
                        content_type: CONTENT_BYTES,
                        code: 0,
                        total_len: opened.total_len,
                        chunk: opened.first_chunk,
                        next: opened.reader,
                    },
                    Err(error) => {
                        error.record(&request, &shared);
                        error.build_outcome()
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
}

/// A folder that the upstream of the app `slug` takes over, closed to the static reader.
#[derive(Clone)]
pub(crate) struct HiddenFolder {
    pub(crate) slug: Box<str>,
    pub(crate) folder: PathBuf,
}

#[rustfmt::skip]
pub(crate) struct StaticFiles {
    pub(crate) max_file_len : u32,
    files_folder      : PathBuf,
    excluded_key      : PathBuf,
    hidden_folders    : Vec<HiddenFolder>,
    static_folders    : Vec<StaticFolder>,
    startup_canon_key : Option<PathBuf>,
    #[cfg(unix)]
    startup_key_inode : Option<(u64, u64)>,
}

impl StaticFiles {
    pub(crate) fn new(
        files_folder: PathBuf,
        excluded_key: PathBuf,
        hidden_folders: Vec<HiddenFolder>,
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
        request: &StaticRequest,
        guard: OpenFileGuard,
    ) -> Result<OpenedStatic, StaticOpenError> {
        let StaticRequest { slug, files, .. } = request;
        let raw_path = request.path();
        if let AppFiles::OneFile(assets) = files {
            return self.open_one_file_asset(request, assets, guard);
        }
        let static_folder = self
            .static_folders
            .iter()
            .find(|folder| folder.slug == *slug && is_under_prefix(&folder.prefix, raw_path));
        // A path under a `--static` prefix of the app or in its signed index opens in the folders that its own upstream
        // takes over, and the folders that the upstreams of other apps take over stay closed to it
        let opens_own_folders = static_folder.is_some() || files.is_indexed(raw_path);
        let SiteFile {
            canon_folder: canon_base,
            canon_file,
        } = try_resolve_site_file(&self.files_folder, slug, raw_path).map_err(|error| match error.kind() {
            ErrorKind::PermissionDenied => {
                (self.find_closed_folder(slug, raw_path, opens_own_folders)).map_or(StaticOpenError::NotFound, |path| {
                    StaticOpenError::ClosedFolder { path, error }
                })
            }
            _ => StaticOpenError::NotFound,
        })?;
        if let Some(static_folder) = static_folder
            && !is_inside(&canon_file, &static_folder.folder, &canon_base)
        {
            return Err(StaticOpenError::NotFound);
        }
        if self.startup_canon_key.as_deref() == Some(canon_file.as_path())
            || fs::canonicalize(&self.excluded_key).is_ok_and(|canon_key| canon_key == canon_file)
        {
            return Err(StaticOpenError::NotFound);
        }
        if self.is_hidden(&canon_file, &canon_base, slug, opens_own_folders) {
            return Err(StaticOpenError::NotFound);
        }

        let (mut file, post_meta) = open_regular_file(&canon_file).map_err(StaticOpenError::from_open)?;
        #[cfg(unix)]
        {
            if self.is_excluded_inode((post_meta.dev(), post_meta.ino())) {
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
        let first_chunk = read_full_chunk(&mut file, first_target).map_err(StaticOpenError::Failed)?;
        if first_chunk.len() < first_target {
            return Ok(OpenedStatic {
                total_len: first_chunk.len() as u32,
                first_chunk,
                reader: None,
            });
        }
        let remaining = total_usize - first_chunk.len();
        let reader = (remaining > 0).then_some(StaticReader {
            source: ChunkSource::File(file),
            remaining,
            subject: request.format_subject(),
            guard,
        });
        Ok(OpenedStatic {
            total_len: total_len as u32,
            first_chunk,
            reader,
        })
    }

    /// Finds the path in the app of the deepest folder of `raw_path` that still resolves, which is the one that refused
    /// the rest of the path. Returns `None` for a folder outside the app and for one that an upstream takes over, whose
    /// files are closed on purpose.
    fn find_closed_folder(&self, slug: &str, raw_path: &str, opens_own_folders: bool) -> Option<String> {
        let canon_base = fs::canonicalize(&self.files_folder).ok()?;
        let canon_root = fs::canonicalize(self.files_folder.join(slug)).ok()?;
        let requested = canon_root.join(find_relative_path(raw_path)?);
        let folder = (requested.ancestors().skip(1)).find_map(|folder| fs::canonicalize(folder).ok())?;
        let is_in_app = folder == canon_root || is_inside_canonical(&folder, &canon_root);
        if !is_in_app || self.is_hidden(&folder, &canon_base, slug, opens_own_folders) {
            return None;
        }
        let relative = folder.strip_prefix(&canon_root).ok()?;
        Some(format!("/{}", relative.display()).replace('\\', "/"))
    }

    // The client checks the bytes against the index the image signs, so the server reads them as they lie in the file
    fn open_one_file_asset(
        &self,
        request: &StaticRequest,
        assets: &Arc<OneFileAssets>,
        guard: OpenFileGuard,
    ) -> Result<OpenedStatic, StaticOpenError> {
        let asset = assets.find(request.path()).ok_or(StaticOpenError::NotFound)?;
        if asset.len > u64::from(self.max_file_len) {
            return Err(StaticOpenError::Oversized {
                len: asset.len,
                limit: self.max_file_len,
            });
        }
        let mut source = ChunkSource::OneFile {
            assets: Arc::clone(assets),
            offset: asset.offset,
        };
        let total_len = asset.len as usize;
        let first_chunk = (source.read_chunk(total_len.min(STATIC_CHUNK_BYTES))).map_err(StaticOpenError::Failed)?;
        let remaining = total_len - first_chunk.len();
        let reader = (remaining > 0).then_some(StaticReader {
            source,
            remaining,
            subject: request.format_subject(),
            guard,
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

    // @SECURITY Every open checks every hidden folder of the other apps, since the root app has `<dir>` as its root and an
    // app folder that is a link reaches a hidden folder under another name. `realpath` keeps the case that a request
    // wrote on a casefold mount (`ext4 +F`, APFS), so the folder and the ancestors of the file compare by inode. A folder
    // that does not exist hides zero files.
    #[cfg(unix)]
    fn is_hidden(&self, canon_file: &Path, canon_base: &Path, slug: &str, opens_own_folders: bool) -> bool {
        let hidden: Vec<(u64, u64)> = self
            .hidden_folders
            .iter()
            .filter(|hidden| !(opens_own_folders && *hidden.slug == *slug))
            .filter_map(|hidden| fs::metadata(&hidden.folder).ok())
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
    fn is_hidden(&self, canon_file: &Path, _canon_base: &Path, slug: &str, opens_own_folders: bool) -> bool {
        self.hidden_folders
            .iter()
            .filter(|hidden| !(opens_own_folders && *hidden.slug == *slug))
            .any(|hidden| {
                fs::canonicalize(&hidden.folder).is_ok_and(|canon_hidden| canon_file.starts_with(canon_hidden))
            })
    }
}

// A one file stays open for the run of the server and each chunk reads at its offset, so the reads of several requests do
// not share a cursor
enum ChunkSource {
    File(File),
    OneFile { assets: Arc<OneFileAssets>, offset: u64 },
}

impl ChunkSource {
    fn read_chunk(&mut self, target: usize) -> io::Result<Bytes> {
        let mut chunk = vec![0; target];
        match self {
            Self::File(file) => file.read_exact(&mut chunk)?,
            Self::OneFile { assets, offset } => {
                assets.read_exact_at(*offset, &mut chunk)?;
                *offset += target as u64;
            }
        }
        Ok(Bytes::from(chunk))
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

fn format_file_error(error: &io::Error) -> String {
    match error.kind() {
        ErrorKind::UnexpectedEof => "file shrank while being served".to_owned(),
        _ => error.to_string(),
    }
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
