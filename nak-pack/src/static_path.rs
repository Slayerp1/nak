//! The rules of a path that a server serves from a folder of static files, which `nakd` applies to every request and
//! `nak-pack` to every file of an asset index.

use nak_abi::route::split_route;

const DEVICE_NAMES: [&str; 6] = ["CON", "PRN", "AUX", "NUL", "CONIN$", "CONOUT$"];
const NUMBERED_DEVICE_PREFIXES: [&str; 2] = ["COM", "LPT"];
const DEVICE_NUMBERS: [&str; 12] = ["1", "2", "3", "4", "5", "6", "7", "8", "9", "¹", "²", "³"];

/// Whether a route path such as `/photos/1.webp` names a file a folder of static files serves, a valid route without a
/// query or a fragment whose segments pass `is_safe_segment` and whose file name passes `is_forbidden_file_name`.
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

/// A segment of a static path, which refuses `..`, `\`, NUL, colon, `~`, an empty segment, a dotfile, a trailing `.` or
/// space, and a Windows device name.
// @SECURITY Reject `~` alongside `.` prefixes so Unix `realpath` over NTFS, DrvFS, FAT, or SMB mounts cannot
// resolve DOS 8.3 or Samba short-name aliases (`GIT~1`, `HIDDEN~1`, `KEY~1`) to hidden dotfiles or backup files
pub fn is_safe_segment(seg: &str) -> bool {
    !seg.is_empty()
        && !seg.starts_with('.')
        && !seg.ends_with(['.', ' '])
        && !seg.bytes().any(|byte| matches!(byte, b'\\' | 0 | b':' | b'~'))
        && !is_windows_device_name(seg)
}

/// A file name that a folder of static files does not serve, a key, a certificate, an app image, its symbol table and
/// its asset index.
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
    for ext in parts {
        if matches!(ext, "KEY" | "PEM") {
            return true;
        }
        last = Some(ext);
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
