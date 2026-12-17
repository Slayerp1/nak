//! The text a person types into the address bar or hands to the command line, read as a page, a `.nak` file or a
//! folder, a nak address or a search, before any access to the disk or the network. The bar refuses shares and devices on that text.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::env;
use std::ffi::OsStr;
use std::net::{Ipv4Addr, Ipv6Addr};
use std::path::{Path, PathBuf};

use nak_abi::delegation::validate_dns_name;
use nak_abi::nak_file::NAK_FILE_SUFFIX;
use nak_abi::route::{decode_percent, split_route};

use crate::net::{RemoteAddress, is_nak_address};
use crate::pages::{ABOUT_SCHEME, HostPage};
use crate::view::history::ViewAddress;
use crate::view::{GuestAddress, is_document_path};
use tlds::TLDS;

mod tlds;

const NAK_ADDRESS_START: &str = "nak://";
const NAK_LINK_SCHEME: &str = "nak:";
const FILE_SCHEME: &str = "file://";
const SCHEME_SLASHES: &str = "//";
const REFUSED_SCHEMES: [&str; 4] = ["mailto:", "javascript:", "data:", "file:"];
const LOCALHOST: &str = "localhost";
const ESCAPED_SEPARATORS: [&str; 2] = ["%2f", "%5c"];
const DEVICE_NAMESPACE: &str = "\\\\.\\";
const NAK_LINK_HINT: &str = "nak:/ works in links only, write nak://host/chat";
const SCHEME_HINT: &str = "nak opens nak:// addresses, .nak files, .md files and folders";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TypedAddress {
    pub address: ViewAddress,
    /// The text typed for a host without `/`, a port, a query or a fragment, which a failed lookup offers to search.
    pub typed_host: Option<String>,
}

impl From<ViewAddress> for TypedAddress {
    fn from(address: ViewAddress) -> Self {
        Self {
            address,
            typed_host: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BarTarget {
    Open(TypedAddress),
    Search(String),
}

/// Reads the text of the address bar by its rules, in their order. `Ok(None)` is an empty text or a `?` without a text
/// after it, which leaves the edit open. A file path comes back as typed, for `make_absolute`.
pub fn parse_bar_text(text: &str) -> Result<Option<BarTarget>, String> {
    let text = strip_path_quotes(text.trim());
    if text.is_empty() {
        return Ok(None);
    }
    if let Some(query) = text.strip_prefix('?') {
        let query = query.trim();
        return Ok((!query.is_empty()).then(|| BarTarget::Search(query.to_owned())));
    }
    if starts_with_ignore_case(text, ABOUT_SCHEME) {
        return HostPage::find(text).map(|page| Some(open(ViewAddress::Page(page))));
    }
    if is_nak_address(text) {
        return RemoteAddress::parse(text).map(|remote| Some(open(remote_address(remote))));
    }
    if let Some(hint) = find_drive_root_hint(text) {
        return Err(hint);
    }
    if let Some(path) = find_local_path(text)? {
        return Ok(Some(open(ViewAddress::Guest(GuestAddress::file(path)))));
    }
    // A drive path reads as a path above, and the hint for a `.nak` name below skips a text with a colon before its first
    // slash, so one check refuses the link form and the other schemes here
    if let Some(hint) = find_scheme_refusal(text) {
        return Err(hint.to_owned());
    }
    if text.contains(char::is_whitespace) {
        return Ok(Some(BarTarget::Search(text.to_owned())));
    }
    if has_nak_suffix(text.as_bytes()) && !has_colon_before_path(text) {
        return Err(format!("write ./{text} for a file in this folder"));
    }
    if let Some(hint) = find_document_hint(text) {
        return Err(hint);
    }
    if let Some(hint) = find_drive_or_scheme_hint(text) {
        return Err(hint);
    }
    match parse_typed_host(text) {
        Some(typed) => typed.map(|typed| Some(BarTarget::Open(typed))),
        None => Ok(Some(BarTarget::Search(text.to_owned()))),
    }
}

/// Reads an argument of the command line as a page, a nak address or a path as it was typed, which the open of the file
/// resolves. A path on a share stays, since the file manager hands such a path over a double click.
pub fn parse_command_line_address(arg: &OsStr) -> Result<ViewAddress, String> {
    if let Some(text) = arg.to_str() {
        if starts_with_ignore_case(text, ABOUT_SCHEME) {
            return HostPage::find(text).map(ViewAddress::Page);
        }
        if is_nak_address(text) {
            return RemoteAddress::parse(text).map(remote_address);
        }
        if let Some(hint) = find_scheme_refusal(text) {
            return Err(hint.to_owned());
        }
    }
    Ok(ViewAddress::Guest(GuestAddress::file(PathBuf::from(arg))))
}

/// The path of a file made absolute against the working folder without a read of the disk, and a page or a nak address
/// as it is. A result in the device namespace of Windows is refused when the path did not name it, since Windows before
/// 11 reads a file name like `CON.nak` as a device.
pub fn make_absolute(address: ViewAddress) -> Result<ViewAddress, String> {
    let ViewAddress::Guest(GuestAddress::File { path, route }) = address else {
        return Ok(address);
    };
    let absolute = std::path::absolute(&path).map_err(|error| format!("{}: {error}", path.display()))?;
    if is_new_device_path(&path, &absolute) {
        return Err(format!("{} names a device of Windows", path.display()));
    }
    Ok(ViewAddress::Guest(GuestAddress::File { path: absolute, route }))
}

pub(crate) fn has_nak_suffix(bytes: &[u8]) -> bool {
    let suffix = NAK_FILE_SUFFIX.as_bytes();
    (bytes.len().checked_sub(suffix.len()))
        .and_then(|start| bytes.get(start..))
        .is_some_and(|tail| tail.eq_ignore_ascii_case(suffix))
}

fn strip_path_quotes(text: &str) -> &str {
    match text.strip_prefix('"').and_then(|rest| rest.strip_suffix('"')) {
        Some(inside)
            if !inside.contains('"')
                && (is_path_form(inside)
                    || is_shared_or_device_path(inside)
                    || starts_with_ignore_case(inside, FILE_SCHEME)) =>
        {
            inside
        }
        _ => text,
    }
}

fn parse_typed_host(text: &str) -> Option<Result<TypedAddress, String>> {
    let parts = split_route(text);
    let (authority, path) = parts.path.split_at(parts.path.find('/').unwrap_or(parts.path.len()));
    let form = find_host_form(authority)?;
    let is_bare = path.is_empty() && parts.query.is_none() && parts.fragment.is_none();
    let typed_host = (is_bare && form == HostForm::ListedName).then(|| text.to_owned());
    let address = RemoteAddress::parse(&format!("{NAK_ADDRESS_START}{text}"));
    Some(address.map(|remote| TypedAddress {
        address: remote_address(remote),
        typed_host,
    }))
}

// A name without a port names a host only when its last label is a top-level domain of IANA, so `index.html` and `v0.1`
// search without a lookup
fn find_host_form(authority: &str) -> Option<HostForm> {
    if let Some(inside) = authority.strip_prefix('[') {
        let (address, _) = inside.split_once(']')?;
        return address.parse::<Ipv6Addr>().is_ok().then_some(HostForm::Explicit);
    }
    let (host, port) = match authority.split_once(':') {
        Some((host, port)) => (host, Some(port)),
        None => (authority, None),
    };
    if port.is_some_and(|port| !is_port(port)) {
        return None;
    }
    if host.eq_ignore_ascii_case(LOCALHOST) || host.parse::<Ipv4Addr>().is_ok() {
        return Some(HostForm::Explicit);
    }
    let name = host.strip_suffix('.').unwrap_or(host).to_ascii_lowercase();
    validate_dns_name(&name).ok()?;
    if port.is_some() {
        return Some(HostForm::Explicit);
    }
    let (_, last) = name.rsplit_once('.')?;
    TLDS.binary_search(&last).is_ok().then_some(HostForm::ListedName)
}

// The digits test comes first, since a `u16` parses from `+80`
fn is_port(text: &str) -> bool {
    text.bytes().all(|byte| byte.is_ascii_digit()) && text.parse::<u16>().is_ok_and(|port| port != 0)
}

fn find_local_path(text: &str) -> Result<Option<PathBuf>, String> {
    let path = match strip_prefix_ignore_case(text, FILE_SCHEME) {
        Some(rest) => decode_file_path(rest, text)?,
        None if text.starts_with('~') && is_path_form(text) => expand_home_path(text, env::home_dir().as_deref())?,
        None if is_path_form(text) || is_shared_or_device_path(text) => text.to_owned(),
        None => return Ok(None),
    };
    // @SECURITY Windows sends the name of the user and a hash of the password to the server of a share it opens, and a
    // device path reaches a device, so the bar refuses both on the text before any access to the disk
    if is_shared_or_device_path(&path) {
        return Err(format!(
            "{text} is a network path or a device, which the address bar does not open"
        ));
    }
    Ok(Some(PathBuf::from(path)))
}

// @SECURITY The path after `~` is added as text, since a join drops the home folder before a tail that starts a share
fn expand_home_path(text: &str, home: Option<&Path>) -> Result<String, String> {
    let home = home
        .filter(|home| home.is_absolute())
        .and_then(Path::to_str)
        .ok_or_else(|| format!("{text} starts at the home folder, which is not set"))?;
    let tail = text.strip_prefix('~').unwrap_or(text);
    Ok(format!("{}{tail}", home.trim_end_matches(std::path::is_separator)))
}

fn decode_file_path(rest: &str, text: &str) -> Result<String, String> {
    let path = if rest.starts_with('/') {
        rest
    } else {
        match strip_prefix_ignore_case(rest, LOCALHOST) {
            Some(path) if path.starts_with('/') => path,
            _ => {
                return Err(format!(
                    "{text} names a file on another computer, which the address bar does not open"
                ));
            }
        }
    };
    let path = match path.as_bytes() {
        [b'/', drive, b':', separator, ..]
            if cfg!(windows) && drive.is_ascii_alphabetic() && is_separator(*separator) =>
        {
            &path[1..]
        }
        _ => path,
    };
    let refusal = || format!("{text} is not a file address that nak opens");
    let has_escaped_separator = ESCAPED_SEPARATORS.iter().any(|escape| {
        (path.as_bytes().windows(escape.len())).any(|window| window.eq_ignore_ascii_case(escape.as_bytes()))
    });
    if has_escaped_separator {
        return Err(refusal());
    }
    let mut out = vec![0; path.len()];
    let Some(decoded) = decode_percent(path, &mut out) else {
        return Err(refusal());
    };
    if decoded.contains(&0) {
        return Err(refusal());
    }
    String::from_utf8(decoded.to_vec()).map_err(|_| refusal())
}

fn find_drive_root_hint(text: &str) -> Option<String> {
    let rest = text.strip_prefix(['/', '\\'])?;
    if !cfg!(windows) || rest.is_empty() || is_shared_or_device_path(text) {
        return None;
    }
    let in_folder = format!("write .{text} for a file or folder in this folder");
    Some(match std::path::absolute(text) {
        Ok(root) => format!("{in_folder}, or {} for the root of the drive", root.display()),
        Err(_) => in_folder,
    })
}

// `.md` is an IANA top-level domain, so a bare `notes.md` is ambiguous between a local file and a remote host.
fn find_document_hint(text: &str) -> Option<String> {
    let path = split_route(text).path;
    let (authority, rest) = path.split_at(path.find('/').unwrap_or(path.len()));
    if !is_document_path(Path::new(path)) || path.ends_with('/') || authority.contains([':', '@']) {
        return None;
    }
    let is_host = find_host_form(authority).is_some();
    let in_folder = format!("write ./{path} for a file in this folder");
    match (is_host, rest.is_empty()) {
        (true, true) => Some(format!("{in_folder}, or nak://{text} for a server")),
        (true, false) => None,
        (false, _) => Some(in_folder),
    }
}

fn find_scheme_refusal(text: &str) -> Option<&'static str> {
    let has_whitespace = text.contains(char::is_whitespace);
    if starts_with_ignore_case(text, NAK_LINK_SCHEME) && !has_whitespace {
        return Some(NAK_LINK_HINT);
    }
    let (scheme, rest) = text.split_once(':')?;
    (is_scheme_name(scheme) && rest.starts_with(SCHEME_SLASHES)).then_some(SCHEME_HINT)
}

fn find_drive_or_scheme_hint(text: &str) -> Option<String> {
    if let [letter, b':', ..] = text.as_bytes()
        && letter.is_ascii_alphabetic()
    {
        let hint = if cfg!(windows) {
            format!("write {}:\\{} for a file or folder", char::from(*letter), &text[2..])
        } else {
            SCHEME_HINT.to_owned()
        };
        return Some(hint);
    }
    let is_refused = REFUSED_SCHEMES
        .iter()
        .any(|scheme| starts_with_ignore_case(text, scheme));
    is_refused.then(|| SCHEME_HINT.to_owned())
}

fn is_path_form(text: &str) -> bool {
    let starts_with_any = |prefixes: &[&str]| prefixes.iter().any(|prefix| text.starts_with(prefix));
    let is_windows_form = match text.as_bytes() {
        [drive, b':', separator, ..] => drive.is_ascii_alphabetic() && is_separator(*separator),
        _ => starts_with_any(&["\\", ".\\", "..\\", "~\\"]),
    };
    starts_with_any(&["/", "./", "../", "~/"]) || (cfg!(windows) && is_windows_form)
}

// The `\??\` prefix of a device starts with one separator
fn is_shared_or_device_path(path: &str) -> bool {
    match path.as_bytes() {
        [first, second, ..] if is_separator(*first) && is_separator(*second) => true,
        [first, b'?', b'?', fourth, ..] => is_separator(*first) && is_separator(*fourth),
        _ => false,
    }
}

fn is_new_device_path(given: &Path, absolute: &Path) -> bool {
    let is_device = |path: &Path| (path.as_os_str().as_encoded_bytes()).starts_with(DEVICE_NAMESPACE.as_bytes());
    is_device(absolute) && !is_device(given)
}

fn has_colon_before_path(text: &str) -> bool {
    text.split('/').next().is_some_and(|authority| authority.contains(':'))
}

// One letter before a colon is a drive of Windows
fn is_scheme_name(scheme: &str) -> bool {
    scheme.len() > 1
        && scheme.starts_with(|ch: char| ch.is_ascii_alphabetic())
        && (scheme.bytes()).all(|byte| byte.is_ascii_alphanumeric() || b"+-.".contains(&byte))
}

fn is_separator(byte: u8) -> bool {
    byte == b'/' || byte == b'\\'
}

fn starts_with_ignore_case(text: &str, prefix: &str) -> bool {
    strip_prefix_ignore_case(text, prefix).is_some()
}

fn strip_prefix_ignore_case<'a>(text: &'a str, prefix: &str) -> Option<&'a str> {
    text.get(..prefix.len())
        .filter(|start| start.eq_ignore_ascii_case(prefix))
        .map(|_| &text[prefix.len()..])
}

fn open(address: ViewAddress) -> BarTarget {
    BarTarget::Open(address.into())
}

fn remote_address(remote: RemoteAddress) -> ViewAddress {
    ViewAddress::Guest(GuestAddress::Remote(remote))
}

#[derive(Copy, Clone, PartialEq, Eq)]
enum HostForm {
    Explicit,
    ListedName,
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
pub(crate) mod tests;
