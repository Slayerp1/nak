//! Static asset resolver and chunked file reader for the `QUERY` and `STREAM` jobs of `StaticFiles` on local storage.
//! Enforces canonical containment inside each app's asset root and reads regular files off `mio` threads, and serves
//! the assets of an app packed as one file from that file.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
#[cfg(unix)]
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use bytes::Bytes;

use nak_abi::wire::{CONTENT_BYTES, MAX_RESPONSE_BYTES, OUTCOME_OK, TRANSPORT_ERR_NOT_FOUND, TRANSPORT_ERR_OVERSIZED};
use nak_pack::asset_index::VerifiedAssetIndex;
use nak_pack::one_file::OneFileAssets;
use nak_pack::site::{SiteFile, is_static_path, open_regular_file, resolve_site_file};

use crate::catalog::is_indexed_route;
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
    source: ChunkSource,
    remaining: usize,
    _guard: OpenFileGuard,
}

impl StaticReader {
    fn read_next_chunk(mut self) -> BodyOutcome {
        let target = self.remaining.min(STATIC_CHUNK_BYTES);
        let Ok(chunk) = self.source.read_chunk(target) else {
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
    /// The apps served from a one file by their slug, whose static answers come from the file and from no folder.
    one_files         : HashMap<Box<str>, Arc<OneFileAssets>>,
    /// The asset indexes of the apps served from the folder by their slug.
    folder_indexes    : HashMap<Box<str>, Arc<VerifiedAssetIndex>>,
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
        one_files: HashMap<Box<str>, Arc<OneFileAssets>>,
        folder_indexes: HashMap<Box<str>, Arc<VerifiedAssetIndex>>,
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
            one_files,
            folder_indexes,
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
        if let Some(assets) = self.one_files.get(slug) {
            return self.open_one_file_asset(assets, raw_path, guard);
        }
        let SiteFile {
            canon_folder: canon_base,
            canon_file,
        } = resolve_site_file(&self.files_folder, slug, raw_path).ok_or(StaticOpenError::NotFound)?;
        let static_folder = self
            .static_folders
            .iter()
            .find(|folder| *folder.slug == *slug && is_under_prefix(&folder.prefix, raw_path));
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
        // A path under a `--static` prefix of the app or in its signed index opens in the folders that its own upstream
        // takes over, and the folders that the upstreams of other apps take over stay closed to it
        let opens_own_folders = static_folder.is_some()
            || (self.folder_indexes.get(slug)).is_some_and(|index| is_indexed_route(index, raw_path));
        if self.is_hidden(&canon_file, &canon_base, slug, opens_own_folders) {
            return Err(StaticOpenError::NotFound);
        }

        let (mut file, post_meta) = open_regular_file(&canon_file).map_err(|_| StaticOpenError::NotFound)?;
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
            source: ChunkSource::File(file),
            remaining,
            _guard: guard,
        });
        Ok(OpenedStatic {
            total_len: total_len as u32,
            first_chunk,
            reader,
        })
    }

    // The client checks the bytes against the index the image signs, so the server reads them as they lie in the file
    fn open_one_file_asset(
        &self,
        assets: &Arc<OneFileAssets>,
        path: &str,
        guard: OpenFileGuard,
    ) -> Result<OpenedStatic, StaticOpenError> {
        let asset = (assets.find(path))
            .filter(|_| is_static_path(path))
            .ok_or(StaticOpenError::NotFound)?;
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
        let first_chunk =
            (source.read_chunk(total_len.min(STATIC_CHUNK_BYTES))).map_err(|_| StaticOpenError::NotFound)?;
        let remaining = total_len - first_chunk.len();
        let reader = (remaining > 0).then_some(StaticReader {
            source,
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
        match self {
            Self::File(file) => read_full_chunk(file, target),
            Self::OneFile { assets, offset } => {
                let mut chunk = vec![0; target];
                assets.read_exact_at(*offset, &mut chunk)?;
                *offset += target as u64;
                Ok(Bytes::from(chunk))
            }
        }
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
            one_files: self.one_files.clone(),
            folder_indexes: self.folder_indexes.clone(),
            startup_canon_key: self.startup_canon_key.clone(),
            #[cfg(unix)]
            startup_key_inode: self.startup_key_inode,
        }
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
