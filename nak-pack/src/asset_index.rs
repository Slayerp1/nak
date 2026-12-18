//! The asset index of an app, the length, the SHA-256 and the picture size of every file of its asset folder by route
//! path, and the walk of that folder by the rules of a folder of static files.

use std::cmp::Ordering;
use std::fmt;
use std::fs::{self, File};
use std::io::{self, ErrorKind, Read};
use std::path::{Path, PathBuf};

use sha2::{Digest, Sha256};

use nak_abi::nak_file::{AssetIndexRecord, MAX_ASSET_INDEX_BYTES, MIN_ASSET_INDEX_BYTES};
use nak_abi::route::{split_route, write_encoded_file_path};
use nak_abi::wire::MAX_ROUTE_BYTES;

use crate::header_walk::{PrefixSize, parse_prefix_size};
use crate::site::{is_forbidden_file_name, is_inside_canonical, is_safe_segment, is_static_path};

/// Suffix of the asset index beside an image.
pub const ASSET_INDEX_FILE_SUFFIX: &str = ".nakidx";
/// Route path (`"/.nakidx"`) under an app's slug where `nakd` serves that app's signed asset index over `QUERY`.
pub const ASSET_INDEX_ROUTE: &str = "/.nakidx";
/// The leading bytes of an asset index.
pub const ASSET_INDEX_MAGIC: [u8; 4] = [0x15, b'I', b'D', b'X'];
/// The bytes of one entry of an asset index.
pub const ASSET_ENTRY_BYTES: usize = 48;
/// Maximum entry count in an asset index.
pub const MAX_ASSET_ENTRIES: usize = 1 << 20;
const INDEX_HEAD_BYTES: usize = MIN_ASSET_INDEX_BYTES as usize;
const MAX_INDEX_BYTES: usize = MAX_ASSET_INDEX_BYTES as usize;
const READ_CHUNK_BYTES: usize = 1 << 20;
// The walk of a JPEG reads its metadata up to its first scan, which an honest file keeps under a few MB
const MAX_SIZED_PREFIX_BYTES: usize = 64 << 20;

/// One file of an asset index.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct AssetEntry<'a> {
    /// Route path of the file, such as `/photos/1.webp`, or `/` for a site's home page.
    pub path: &'a str,
    pub len: u64,
    pub sha256: [u8; 32],
    /// The width and the height the picture shows at after its EXIF orientation, 0 by 0 when the header walk does not
    /// size the file.
    pub size: [u16; 2],
}

/// An asset index whose every entry `AssetIndex::parse` checked, borrowed from its bytes.
///
/// The index holds `ASSET_INDEX_MAGIC`, the count of entries as a little-endian `u32`, one entry of `ASSET_ENTRY_BYTES`
/// per file in the order of their paths, then the UTF-8 paths back to back. An entry holds the end of its path in the
/// paths as a `u32`, the width and the height of the picture as `u16`, the length of the file as a `u64` and its
/// SHA-256, all little-endian. The fixed entries let a reader find a path by binary search.
#[derive(Copy, Clone, Debug)]
pub struct AssetIndex<'a> {
    entries: &'a [u8],
    paths: &'a [u8],
    assets_total_bytes: u64,
}

impl<'a> AssetIndex<'a> {
    /// Checks every length, path and size of an untrusted index, the order of its paths and the sum of its lengths.
    pub fn parse(bytes: &'a [u8]) -> Result<Self, AssetIndexError> {
        if bytes.len() > MAX_INDEX_BYTES {
            return Err(AssetIndexError::TooLarge(bytes.len()));
        }
        let Some((head, rest)) = bytes.split_first_chunk::<INDEX_HEAD_BYTES>() else {
            return Err(AssetIndexError::Truncated);
        };
        let [m0, m1, m2, m3, c0, c1, c2, c3] = *head;
        if [m0, m1, m2, m3] != ASSET_INDEX_MAGIC {
            return Err(AssetIndexError::BadMagic);
        }
        let count = u32::from_le_bytes([c0, c1, c2, c3]) as usize;
        if count > MAX_ASSET_ENTRIES {
            return Err(AssetIndexError::TooManyEntries(count));
        }
        let (entries, paths) = rest
            .split_at_checked(count * ASSET_ENTRY_BYTES)
            .ok_or(AssetIndexError::Truncated)?;
        let mut index = Self {
            entries,
            paths,
            assets_total_bytes: 0,
        };
        let mut path_start = 0;
        let mut previous: Option<&str> = None;
        for at in 0..count {
            let (path_end, entry) = index
                .read_entry(at, path_start)
                .ok_or(AssetIndexError::BadPathEnd(at))?;
            if entry.path != "/" && !is_static_path(entry.path) {
                return Err(AssetIndexError::RefusedPath(at));
            }
            if previous.is_some_and(|previous| previous >= entry.path) {
                return Err(AssetIndexError::Unsorted(at));
            }
            if entry.size.contains(&0) && entry.size != [0; 2] {
                return Err(AssetIndexError::OneSidedSize(at));
            }
            index.assets_total_bytes = (index.assets_total_bytes)
                .checked_add(entry.len)
                .ok_or(AssetIndexError::TotalOverflow)?;
            previous = Some(entry.path);
            path_start = path_end;
        }
        if path_start != paths.len() {
            return Err(AssetIndexError::TrailingBytes(paths.len() - path_start));
        }
        Ok(index)
    }

    pub fn len(&self) -> usize {
        self.entries.len() / ASSET_ENTRY_BYTES
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// Total byte size across all entries in the index.
    pub fn assets_total_bytes(&self) -> u64 {
        self.assets_total_bytes
    }

    /// The entry of the route path `path`, by binary search over the sorted paths.
    pub fn find(&self, path: &str) -> Option<AssetEntry<'a>> {
        self.find_with_position(path).map(|(_, entry)| entry)
    }

    /// The entry of the route path `path` and its position among the entries, the order of the assets of a one file.
    pub fn find_with_position(&self, path: &str) -> Option<(usize, AssetEntry<'a>)> {
        let (mut low, mut high) = (0, self.len());
        while low < high {
            let middle = low + (high - low) / 2;
            let entry = self.entry_at(middle)?;
            match entry.path.cmp(path) {
                Ordering::Less => low = middle + 1,
                Ordering::Greater => high = middle,
                Ordering::Equal => return Some((middle, entry)),
            }
        }
        None
    }

    /// The entries in the order of their paths.
    pub fn entries(&self) -> impl Iterator<Item = AssetEntry<'a>> + use<'a> {
        let index = *self;
        (0..self.len()).filter_map(move |at| index.entry_at(at))
    }

    fn entry_at(&self, at: usize) -> Option<AssetEntry<'a>> {
        let path_start = match at.checked_sub(1) {
            Some(before) => self.read_path_end(before)?,
            None => 0,
        };
        self.read_entry(at, path_start).map(|(_, entry)| entry)
    }

    fn read_path_end(&self, at: usize) -> Option<usize> {
        let field = self.entries.get(at * ASSET_ENTRY_BYTES..)?.first_chunk::<4>()?;
        Some(u32::from_le_bytes(*field) as usize)
    }

    // The entry at `at` whose path starts at `path_start`, and the end of its path, or `None` when that path ends
    // before it starts, past the paths or inside a UTF-8 character
    fn read_entry(&self, at: usize, path_start: usize) -> Option<(usize, AssetEntry<'a>)> {
        let field = self
            .entries
            .get(at * ASSET_ENTRY_BYTES..)?
            .first_chunk::<ASSET_ENTRY_BYTES>()?;
        let (path_end, rest) = field.split_first_chunk::<4>()?;
        let (width, rest) = rest.split_first_chunk::<2>()?;
        let (height, rest) = rest.split_first_chunk::<2>()?;
        let (len, rest) = rest.split_first_chunk::<8>()?;
        let sha256 = *rest.first_chunk::<32>()?;
        let path_end = u32::from_le_bytes(*path_end) as usize;
        let path = std::str::from_utf8(self.paths.get(path_start..path_end)?).ok()?;
        let entry = AssetEntry {
            path,
            len: u64::from_le_bytes(*len),
            sha256,
            size: [u16::from_le_bytes(*width), u16::from_le_bytes(*height)],
        };
        Some((path_end, entry))
    }
}

/// Owned asset index verified against an image's `AssetIndexRecord`.
#[derive(Clone, Debug)]
pub struct VerifiedAssetIndex {
    bytes: Vec<u8>,
    entries_end: usize,
    assets_total_bytes: u64,
}

impl VerifiedAssetIndex {
    /// Hashes `bytes` and checks them against `record` as `verify_asset_index` does.
    pub fn verify(record: &AssetIndexRecord, bytes: Vec<u8>) -> Result<Self, AssetIndexError> {
        let sha256 = Sha256::digest(&bytes).into();
        Self::verify_hashed(record, bytes, sha256)
    }

    /// Checks `bytes` against `record` with `sha256`, their SHA-256 that the reader took as they arrived.
    pub fn verify_hashed(record: &AssetIndexRecord, bytes: Vec<u8>, sha256: [u8; 32]) -> Result<Self, AssetIndexError> {
        if bytes.len() != record.index_bytes as usize || sha256 != record.index_sha256 {
            return Err(AssetIndexError::NotOfImage);
        }
        let index = AssetIndex::parse(&bytes)?;
        if index.assets_total_bytes != record.assets_total_bytes {
            return Err(AssetIndexError::NotOfImage);
        }
        let entries_end = INDEX_HEAD_BYTES + index.entries.len();
        let assets_total_bytes = index.assets_total_bytes;
        Ok(Self {
            bytes,
            entries_end,
            assets_total_bytes,
        })
    }

    /// The index over the bytes this value holds.
    pub fn index(&self) -> AssetIndex<'_> {
        AssetIndex {
            entries: self.bytes.get(INDEX_HEAD_BYTES..self.entries_end).unwrap_or_default(),
            paths: self.bytes.get(self.entries_end..).unwrap_or_default(),
            assets_total_bytes: self.assets_total_bytes,
        }
    }

    /// The bytes of the index, as a server sends them.
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    /// The bytes of the index, as a server sends them.
    pub fn into_bytes(self) -> Vec<u8> {
        self.bytes
    }
}

/// Why an asset index fails `AssetIndex::parse` or `encode_asset_index`. Variants carrying usize report the
/// zero-based entry index, apart from `TooLarge`, `TooManyEntries` and `TrailingBytes`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum AssetIndexError {
    /// Carries the byte length of the index.
    TooLarge(usize),
    Truncated,
    BadMagic,
    /// Carries the entry count.
    TooManyEntries(usize),
    /// The path of the entry ends before it starts, past the paths or inside a UTF-8 character.
    BadPathEnd(usize),
    /// The path of the entry is neither `/` nor a valid static asset path.
    RefusedPath(usize),
    /// The path of the entry does not come after the path of the entry before it.
    Unsorted(usize),
    /// The picture of the entry has one side of 0 and the other above 0.
    OneSidedSize(usize),
    TotalOverflow,
    /// Carries the count of bytes after the last path.
    TrailingBytes(usize),
    /// The index is not the one the `AssetIndexRecord` of the image binds, by its length, its SHA-256 or its total.
    NotOfImage,
}

impl fmt::Display for AssetIndexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooLarge(len) => write!(f, "it is {len} bytes long, above {MAX_INDEX_BYTES}"),
            Self::Truncated => f.write_str("it ends inside its head or its entries"),
            Self::BadMagic => f.write_str("it does not start with the magic of an asset index"),
            Self::TooManyEntries(count) => write!(f, "it holds {count} entries, above {MAX_ASSET_ENTRIES}"),
            Self::BadPathEnd(at) => write!(f, "the path of entry {at} does not lie inside the paths"),
            Self::RefusedPath(at) => write!(f, "the path of entry {at} is not a valid static asset path"),
            Self::Unsorted(at) => write!(f, "the path of entry {at} does not come after the path before it"),
            Self::OneSidedSize(at) => write!(f, "the picture of entry {at} has one side of 0"),
            Self::TotalOverflow => f.write_str("its files take more bytes than a u64 holds"),
            Self::TrailingBytes(len) => write!(f, "{len} bytes follow the last path"),
            Self::NotOfImage => f.write_str("does not match its .nak, it comes from another build or is damaged"),
        }
    }
}

/// Why `build_folder_index` or `index_assets` cannot index files.
#[derive(Debug)]
pub enum AssetFolderError {
    Read { path: PathBuf, error: io::Error },
    Index(AssetIndexError),
}

impl fmt::Display for AssetFolderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read { path, error } => write!(f, "cannot read {}: {error}", path.display()),
            Self::Index(error) => write!(f, "its asset index is invalid ({error})"),
        }
    }
}

/// Writes the index of `entries` in the order of their paths, and refuses what `AssetIndex::parse` refuses.
pub fn encode_asset_index(entries: &[AssetEntry<'_>]) -> Result<Vec<u8>, AssetIndexError> {
    if entries.len() > MAX_ASSET_ENTRIES {
        return Err(AssetIndexError::TooManyEntries(entries.len()));
    }
    let mut sorted: Vec<&AssetEntry<'_>> = entries.iter().collect();
    sorted.sort_unstable_by_key(|entry| entry.path);
    let paths_len = (sorted.iter()).fold(0_usize, |sum, entry| sum.saturating_add(entry.path.len()));
    let len = (sorted.len() * ASSET_ENTRY_BYTES)
        .saturating_add(INDEX_HEAD_BYTES)
        .saturating_add(paths_len);
    if len > MAX_INDEX_BYTES {
        return Err(AssetIndexError::TooLarge(len));
    }
    let mut index = Vec::with_capacity(len);
    index.extend_from_slice(&ASSET_INDEX_MAGIC);
    index.extend_from_slice(&(sorted.len() as u32).to_le_bytes());
    let mut path_end = 0;
    for entry in &sorted {
        path_end += entry.path.len();
        index.extend_from_slice(&(path_end as u32).to_le_bytes());
        index.extend_from_slice(&entry.size[0].to_le_bytes());
        index.extend_from_slice(&entry.size[1].to_le_bytes());
        index.extend_from_slice(&entry.len.to_le_bytes());
        index.extend_from_slice(&entry.sha256);
    }
    for entry in &sorted {
        index.extend_from_slice(entry.path.as_bytes());
    }
    AssetIndex::parse(&index)?;
    Ok(index)
}

/// Reads the `.nakidx` beside the image at `image_path` and verifies it against `record`, as a server of a folder does.
/// The error is the reason that server gives when it skips the image.
pub fn read_asset_index_file(image_path: &Path, record: &AssetIndexRecord) -> Result<VerifiedAssetIndex, String> {
    let index_path = image_path.with_extension(ASSET_INDEX_FILE_SUFFIX.trim_start_matches('.'));
    let name = index_path
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
        .unwrap_or_default();
    if !index_path.is_file() {
        return Err(format!("its .nak signs an asset index and {name} is missing beside it"));
    }
    let mut index = Vec::new();
    File::open(&index_path)
        .and_then(|file| file.take(u64::from(record.index_bytes) + 1).read_to_end(&mut index))
        .map_err(|error| format!("cannot read {name}: {error}"))?;
    match VerifiedAssetIndex::verify(record, index) {
        Ok(verified) => Ok(verified),
        Err(AssetIndexError::NotOfImage) => Err(format!("{name} {}", AssetIndexError::NotOfImage)),
        Err(error) => Err(format!("{name} does not parse, {error}")),
    }
}

/// Checks that `index` is the one `record` binds to a signed image, then parses it.
pub fn verify_asset_index<'a>(record: &AssetIndexRecord, index: &'a [u8]) -> Result<AssetIndex<'a>, AssetIndexError> {
    if index.len() != record.index_bytes as usize || Sha256::digest(index)[..] != record.index_sha256[..] {
        return Err(AssetIndexError::NotOfImage);
    }
    let parsed = AssetIndex::parse(index)?;
    if parsed.assets_total_bytes() != record.assets_total_bytes {
        return Err(AssetIndexError::NotOfImage);
    }
    Ok(parsed)
}

/// Walks `folder` by the rules of a folder of static files and writes the index of every file it serves. A name that
/// `is_safe_segment` or `is_forbidden_file_name` refuses, a name that is not UTF-8, a link that leaves the folder and
/// anything other than a file or a folder stay out of the index.
pub fn build_folder_index(folder: &Path) -> Result<Vec<u8>, AssetFolderError> {
    index_folder(folder, MAX_ASSET_ENTRIES)
}

/// Builds an asset index from `files`, each yielding `(route, display_path, reader)`.
pub fn index_assets<'a, R: Read>(
    files: impl Iterator<Item = (&'a str, &'a Path, io::Result<R>)>,
) -> Result<Vec<u8>, AssetFolderError> {
    let mut chunk = vec![0; READ_CHUNK_BYTES];
    let mut entries = Vec::new();
    for (route, path, reader) in files {
        let entry = reader.and_then(|reader| summarize_asset(route, reader, &mut chunk));
        entries.push(entry.map_err(|error| to_read_error(path, error))?);
    }
    encode_asset_index(&entries).map_err(AssetFolderError::Index)
}

// The count of files is checked against `max_entries` before the first file is read, so a folder past the cap fails
// without hashing its files
fn index_folder(folder: &Path, max_entries: usize) -> Result<Vec<u8>, AssetFolderError> {
    let mut walk = FolderWalk {
        max_entries: usize::MAX,
        ..FolderWalk::default()
    };
    walk.collect_files(folder)?;
    let files = walk.files;
    if files.len() > max_entries {
        return Err(AssetFolderError::Index(AssetIndexError::TooManyEntries(files.len())));
    }
    index_assets((files.iter()).map(|file| (&*file.route, &*file.path, File::open(&file.path))))
}

pub(crate) struct FolderFile {
    pub route: String,
    pub path: PathBuf,
}

#[rustfmt::skip]
#[derive(Default)]
pub(crate) struct FolderWalk {
    pub skipped_folders : &'static [&'static str],
    /// Maximum directory entries scanned across all folders. Excess entries are skipped with `is_truncated` set.
    pub max_entries     : usize,
    /// Percent-encodes route-forbidden filenames, skips unreadable folders, and caps recursion at `max_depth`,
    /// whereas asset indexing skips unencodable names and fails on unreadable folders.
    pub for_menu        : bool,
    pub max_depth       : usize,
    pub files           : Vec<FolderFile>,
    pub is_truncated    : bool,
    folders             : Vec<PathBuf>,
    entries             : usize,
}

impl FolderWalk {
    pub fn collect_files(&mut self, folder: &Path) -> Result<(), AssetFolderError> {
        let root = fs::canonicalize(folder).map_err(|error| to_read_error(folder, error))?;
        self.folders.push(root);
        self.walk_last_folder("")
    }

    // Follows a symlink or junction only when its canonical target stays inside `root` via safe segments, matching
    // `nakd` request checks. Ancestor folders already on `self.folders` are skipped to break cycles.
    // @PERF Only symlinks and junctions call `fs::canonicalize`, which opens the file and makes walking 10x slower on
    // Windows. Regular entries of a canonical directory already have canonical paths.
    fn walk_last_folder(&mut self, route: &str) -> Result<(), AssetFolderError> {
        let Some(folder) = self.folders.last().cloned() else {
            return Ok(());
        };
        let left = self.max_entries - self.entries;
        let read = fs::read_dir(&folder).and_then(|entries| entries.take(left).collect::<Result<Vec<_>, _>>());
        let mut children = match read {
            Ok(children) => children,
            Err(_) if self.for_menu => return Ok(()),
            Err(error) => return Err(to_read_error(&folder, error)),
        };
        self.entries += children.len();
        self.is_truncated |= self.entries == self.max_entries;
        children.sort_by_key(|child| child.file_name());
        for child in children {
            let Some(name) = child.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let mut child_route = format!("{route}/");
            if self.for_menu {
                let _ = write_encoded_file_path(&mut child_route, &name);
            } else {
                child_route.push_str(&name);
            }
            if !is_safe_segment(&name) || child_route.len() > MAX_ROUTE_BYTES || !is_route_path(&child_route) {
                continue;
            }
            let Ok(mut file_type) = child.file_type() else {
                continue;
            };
            let mut target = child.path();
            if file_type.is_symlink() {
                let Ok(followed) = fs::canonicalize(&target) else {
                    continue;
                };
                if !self
                    .folders
                    .first()
                    .is_some_and(|root| is_inside_canonical(&followed, root))
                {
                    continue;
                }
                let Ok(meta) = fs::metadata(&followed) else {
                    continue;
                };
                file_type = meta.file_type();
                target = followed;
            }
            if file_type.is_dir() && !self.folders.contains(&target) && !self.skipped_folders.contains(&name.as_str()) {
                let is_too_deep = self.for_menu && self.folders.len() > self.max_depth;
                self.is_truncated |= is_too_deep;
                if is_too_deep || self.entries == self.max_entries {
                    continue;
                }
                self.folders.push(target);
                self.walk_last_folder(&child_route)?;
                self.folders.pop();
            } else if file_type.is_file()
                && target
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| !is_forbidden_file_name(name))
                && is_static_path(&child_route)
            {
                self.files.push(FolderFile {
                    route: child_route,
                    path: target,
                });
            }
        }
        Ok(())
    }
}

fn to_read_error(path: &Path, error: io::Error) -> AssetFolderError {
    AssetFolderError::Read {
        path: path.to_owned(),
        error,
    }
}

// The first read is walked as it is. A file that needs more bytes keeps a prefix of at most `MAX_SIZED_PREFIX_BYTES`,
// walked again each time the prefix doubles and once at the end of the file, so the walks of a file stay linear in its
// prefix
fn summarize_asset<'a>(path: &'a str, mut reader: impl Read, chunk: &mut [u8]) -> io::Result<AssetEntry<'a>> {
    let mut hasher = Sha256::new();
    let mut prefix = Vec::new();
    let mut size = None;
    let mut walked = 0;
    let mut len = 0_u64;
    loop {
        let read = match reader.read(chunk) {
            Ok(0) => break,
            Ok(read) => read,
            Err(error) if error.kind() == ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        let bytes = chunk.get(..read).unwrap_or_default();
        hasher.update(bytes);
        let is_first_read = len == 0;
        len += read as u64;
        if size.is_some() {
            continue;
        }
        if is_first_read {
            size = resolve_prefix_size(bytes);
            if size.is_some() {
                continue;
            }
        }
        let room = MAX_SIZED_PREFIX_BYTES - prefix.len();
        prefix.extend_from_slice(bytes.get(..room).unwrap_or(bytes));
        if is_first_read {
            walked = prefix.len();
        } else if prefix.len() >= (2 * walked).min(MAX_SIZED_PREFIX_BYTES) && prefix.len() > walked {
            size = resolve_prefix_size(&prefix);
            walked = prefix.len();
        }
    }
    if size.is_none() && prefix.len() > walked {
        size = resolve_prefix_size(&prefix);
    }
    Ok(AssetEntry {
        path,
        len,
        sha256: hasher.finalize().into(),
        size: size.unwrap_or([0; 2]),
    })
}

fn resolve_prefix_size(prefix: &[u8]) -> Option<[u16; 2]> {
    match parse_prefix_size(prefix) {
        PrefixSize::Size(size) => Some(size),
        PrefixSize::Refused(_) => Some([0; 2]),
        PrefixSize::MoreBytes => None,
    }
}

fn is_route_path(route: &str) -> bool {
    let parts = split_route(route);
    parts.path.len() == route.len() && parts.validate().is_ok()
}

#[cfg(test)]
mod tests;
