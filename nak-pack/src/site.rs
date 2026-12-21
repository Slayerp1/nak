//! Path validation and regular-file resolution for a served site folder, shared by nakd, nak-pack asset indexing, and
//! local folder origins in the Host. Resolves routes to regular files inside each app's folder while excluding
//! dotfiles, Windows device names, keys, and .nak, .sym, and .nakidx files.

use std::ffi::OsStr;
use std::fmt;
use std::fs::{self, File, Metadata, OpenOptions};
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::path::{Component, Path, PathBuf};

use nak_abi::route::{decode_percent, split_route};
use nak_abi::wire::is_valid_slug;

/// File stem ("index") of the root app in a site folder.
pub const ROOT_STEM: &str = "index";
const DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
const NUMBERED_DEVICE_PREFIXES: [&str; 2] = ["COM", "LPT"];
const DEVICE_NUMBERS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"];

/// Canonical site root and canonical file path resolved by [`resolve_site_file`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SiteFile {
    /// The canonical path of the site folder.
    pub canon_folder: PathBuf,
    /// The canonical path of the file inside it.
    pub canon_file: PathBuf,
}

/// The place a request path of a site folder leads to, found by [`find_site_route`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SiteRoute<'a> {
    /// The app of this slug, empty for the root app.
    App(&'a str),
    /// The list of the apps of a folder without a root app, at `/`.
    Catalog,
    NotFound,
}

/// The reason a site folder does not serve an app file of a stem, found by [`find_app_slug`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AppStemError {
    InvalidSlug,
    DeviceName,
}

impl fmt::Display for AppStemError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::InvalidSlug => "invalid slug, expected 1..=64 ASCII lowercase letters, digits, '-', or '_'",
            Self::DeviceName => "Windows reserved device name",
        })
    }
}

/// Routes `path`, a request path without its query, as a site folder serves it. Its first segment names the app of
/// that slug when `has_app` holds for the segment, any other path goes to the root app when `has_app("")` holds, and
/// `/` of a folder without a root app gives [`SiteRoute::Catalog`].
pub fn find_site_route(path: &str, has_app: impl Fn(&str) -> bool) -> SiteRoute<'_> {
    let segment = (path.strip_prefix('/'))
        .and_then(|rest| rest.split('/').next())
        .unwrap_or_default();
    if !segment.is_empty() && has_app(segment) {
        SiteRoute::App(segment)
    } else if has_app("") {
        SiteRoute::App("")
    } else if path == "/" {
        SiteRoute::Catalog
    } else {
        SiteRoute::NotFound
    }
}

/// The slug a site folder serves the app file of stem `stem` at, empty for [`ROOT_STEM`].
pub fn find_app_slug(stem: &str) -> Result<&str, AppStemError> {
    if stem == ROOT_STEM {
        return Ok("");
    }
    if stem.is_empty() || !is_valid_slug(stem.as_bytes()) {
        return Err(AppStemError::InvalidSlug);
    }
    if is_windows_device_name(stem) {
        return Err(AppStemError::DeviceName);
    }
    Ok(stem)
}

/// Resolves `raw_path` (a request path with any `?query` already stripped) inside `folder` for `slug` (empty for the
/// root app). Returns `None` on traversal, links escaping either folder, dotfiles, device names, forbidden file
/// names, or a segment that names an entry in another case, another normalization or by a short name.
pub fn resolve_site_file(folder: &Path, slug: &str, raw_path: &str) -> Option<SiteFile> {
    try_resolve_site_file(folder, slug, raw_path).ok()
}

/// Resolves `raw_path` like [`resolve_site_file`] while preserving filesystem I/O errors so callers can distinguish
/// permission failures from missing files. Paths rejected by policy return `ErrorKind::NotFound`.
pub fn try_resolve_site_file(folder: &Path, slug: &str, raw_path: &str) -> io::Result<SiteFile> {
    let relative = find_relative_path(raw_path).ok_or(ErrorKind::NotFound)?;
    // Layer 2 resolves 8.3 short names, case, trailing Win32 characters, and symlinks
    let canon_folder = fs::canonicalize(folder)?;
    let canon_app_root = match slug.is_empty() {
        true => canon_folder.clone(),
        false => fs::canonicalize(folder.join(slug))?,
    };
    let canon_file = resolve_exact_names(&canon_folder, &canon_app_root, &relative)?;
    // @SECURITY Layer 3 checks containment against `canon_folder` first so `<dir>/<slug>` symlinks cannot escape
    // `<dir>` or target hidden dotdirs inside `<dir>`
    let is_inside =
        is_inside_canonical(&canon_file, &canon_folder) && is_inside_canonical(&canon_file, &canon_app_root);
    let file_name = canon_file.file_name().and_then(OsStr::to_str);
    if !is_inside || file_name.is_none_or(is_forbidden_file_name) {
        return Err(ErrorKind::NotFound.into());
    }
    Ok(SiteFile {
        canon_folder,
        canon_file,
    })
}

/// Percent-decodes a route path (`raw_path`) into a `/`-separated file path for [`resolve_site_file`] and
/// [`find_relative_path`], returning `None` on malformed `%XX` escapes, non-UTF-8 bytes, or encoded path separators.
// @SECURITY Split on `/` before decoding each segment once, and refuse decoded `/` or `\`, so every segment check
// runs on the exact text that reaches the filesystem
pub fn decode_file_path(raw_path: &str) -> Option<String> {
    let mut path = String::with_capacity(raw_path.len());
    for (index, segment) in raw_path.split('/').enumerate() {
        let has_whole_escapes = (segment.split('%').skip(1)).all(|rest| {
            (rest.as_bytes().first_chunk::<2>()).is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit))
        });
        let mut bytes = vec![0; segment.len()];
        let decoded = str::from_utf8(decode_percent(segment, &mut bytes)?).ok()?;
        if !has_whole_escapes || decoded.contains(['/', '\\']) {
            return None;
        }
        if index > 0 {
            path.push('/');
        }
        path.push_str(decoded);
    }
    Some(path)
}

/// Returns true when `path` (such as `/photos/1.webp`) is a route without a query or fragment whose segments pass
/// [`is_safe_segment`] and whose file name is not refused by [`is_forbidden_file_name`].
pub fn is_static_path(path: &str) -> bool {
    let Some(relative) = path.strip_prefix('/') else {
        return false;
    };
    let route = split_route(path);
    route.path.len() == path.len()
        && route.validate().is_ok()
        && relative.split('/').all(is_safe_segment)
        && relative
            .rsplit('/')
            .next()
            .is_some_and(|name| !is_forbidden_file_name(name))
}

/// Opens `canon_file` without blocking after checking through `symlink_metadata` and the metadata of the open file (plus
/// the device and inode on Unix) that it is a regular file, so a FIFO swapped into its path does not block the read.
// @SECURITY Layer 4 verifies a regular file via `symlink_metadata` before a non-blocking open and checks the open file
pub fn open_regular_file(canon_file: &Path) -> io::Result<(File, Metadata)> {
    let not_regular = || io::Error::new(ErrorKind::InvalidInput, "not a regular file");
    let pre_meta = fs::symlink_metadata(canon_file)?;
    if !pre_meta.file_type().is_file() {
        return Err(not_regular());
    }
    let file = open_nonblocking_regular(canon_file)?;
    let post_meta = file.metadata()?;
    if !post_meta.file_type().is_file() {
        return Err(not_regular());
    }
    #[cfg(unix)]
    {
        if (pre_meta.dev(), pre_meta.ino()) != (post_meta.dev(), post_meta.ino()) {
            return Err(not_regular());
        }
    }
    Ok((file, post_meta))
}

/// Layer 1 raw segment check rejecting `..`, `\`, NUL, colon, `~`, empty segments, dotfiles, trailing `.`/`' '`, and devices.
pub fn find_relative_path(raw_path: &str) -> Option<PathBuf> {
    let relative = raw_path.strip_prefix('/')?;
    let mut out = PathBuf::new();
    let mut last_segment = "";
    for segment in relative.split('/') {
        if !is_safe_segment(segment) {
            return None;
        }
        last_segment = segment;
        out.push(segment);
    }
    (!is_forbidden_file_name(last_segment)).then_some(out)
}

/// Whether `canon_file` lies below `canon_root` through names that each pass `is_safe_segment`.
pub fn is_inside_canonical(canon_file: &Path, canon_root: &Path) -> bool {
    let Ok(relative) = canon_file.strip_prefix(canon_root) else {
        return false;
    };
    let mut has_segment = false;
    for component in relative.components() {
        let Component::Normal(os_name) = component else {
            return false;
        };
        if !os_name.to_str().is_some_and(is_safe_segment) {
            return false;
        }
        has_segment = true;
    }
    has_segment
}

/// Returns true when `segment` is a non-empty path component without a leading dot, a trailing dot or space, a
/// backslash, NUL, colon or tilde, and is not a Windows reserved device name.
// @SECURITY Reject `~` alongside `.` prefixes so Unix `realpath` over NTFS, DrvFS, FAT, or SMB mounts cannot
// resolve DOS 8.3 or Samba short-name aliases (`GIT~1`, `HIDDEN~1`, `KEY~1`) to hidden dotfiles or backup files
pub fn is_safe_segment(segment: &str) -> bool {
    !segment.is_empty()
        && !segment.starts_with('.')
        && !segment.ends_with(['.', ' '])
        && !segment.bytes().any(|byte| matches!(byte, b'\\' | 0 | b':' | b'~'))
        && !is_windows_device_name(segment)
}

/// Returns true when `file_name` is a key, certificate, app image, symbol table or asset index, which static serving
/// excludes.
// @SECURITY Fold each character through lowercase then uppercase so Unicode casefold mounts (`ext4 +F`, APFS)
// map both Kelvin `U+212A` and long-s `U+017F` to ASCII `K` and `S` without directory scans, and block `.key.`
// or `.pem.` backup names (`dev.key.bak`, `privkey.pem.1`) alongside terminal `.key`, `.pem`, `.nak`, `.sym` and `.nakidx`
pub fn is_forbidden_file_name(file_name: &str) -> bool {
    let folded: String = file_name
        .chars()
        .flat_map(char::to_lowercase)
        .flat_map(char::to_uppercase)
        .collect();
    let mut parts = folded.split('.');
    let _stem = parts.next();
    let mut last = None;
    for extension in parts {
        if matches!(extension, "KEY" | "PEM") {
            return true;
        }
        last = Some(extension);
    }
    matches!(last, Some("NAK" | "SYM" | "NAKIDX"))
}

/// Matches Windows reserved device names on the prefix before the first `.` after trimming trailing spaces and dots
/// (matching Go `filepath.IsLocal` and CPython `ntpath.isreserved`).
pub fn is_windows_device_name(name: &str) -> bool {
    let stem = name.split('.').next().unwrap_or_default().trim_end_matches([' ', '.']);
    if DEVICE_NAMES.iter().any(|device| stem.eq_ignore_ascii_case(device)) {
        return true;
    }
    let (Some(prefix), Some(number)) = (stem.get(..3), stem.get(3..)) else {
        return false;
    };
    NUMBERED_DEVICE_PREFIXES
        .iter()
        .any(|device| prefix.eq_ignore_ascii_case(device))
        && DEVICE_NUMBERS.contains(&number)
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

// @SECURITY A segment that is not a link opens only under the name its entry has on the disk, byte for byte. A
// case-insensitive volume (NTFS, APFS) or a normalizing one (APFS) opens `/DATA/NOTE.TXT` as `/data/note.txt`, and
// the path that reaches the guest then misses the check of the asset index that lists the file. A link is followed to
// its canonical target, which stays inside `canon_folder` through safe segments, and the walk goes on from there. A
// canonical path equal to the request names every entry as the disk does, so only another path pays for the walk
fn resolve_exact_names(canon_folder: &Path, canon_app_root: &Path, relative: &Path) -> io::Result<PathBuf> {
    let canon_file = fs::canonicalize(canon_app_root.join(relative))?;
    if (canon_file.strip_prefix(canon_app_root)).is_ok_and(|rest| rest.components().eq(relative.components())) {
        return Ok(canon_file);
    }
    let mut current = canon_app_root.to_path_buf();
    for component in relative.components() {
        let Component::Normal(name) = component else {
            return Err(ErrorKind::NotFound.into());
        };
        let entry = current.join(name);
        let is_link = fs::symlink_metadata(&entry)?.file_type().is_symlink();
        current = fs::canonicalize(&entry)?;
        let is_exact = match is_link {
            true => is_inside_canonical(&current, canon_folder),
            false => current.file_name() == Some(name),
        };
        if !is_exact {
            return Err(ErrorKind::NotFound.into());
        }
    }
    Ok(current)
}

#[cfg(test)]
pub(crate) mod tests;
