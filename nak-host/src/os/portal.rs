//! Host operating system boundary for the Settings portal and the OpenURI portal of a Linux desktop.
//! Reads the color scheme, the contrast and the animation setting of the user over the session D-Bus once, then follows
//! their `SettingChanged` signals, for the environment of the guests, and asks OpenURI to open an address in its handler.
#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, AtomicU32, Ordering};
use std::time::{Duration, Instant};

use nak_abi::event::{ENV_DARK, ENV_HIGH_CONTRAST, ENV_REDUCED_MOTION};

use super::dbus::{self, ERROR, METHOD_RETURN, SIGNAL};

const SESSION_BUS_VARIABLE: &str = "DBUS_SESSION_BUS_ADDRESS";
const RUNTIME_DIR_VARIABLE: &str = "XDG_RUNTIME_DIR";
const RUNTIME_BUS_NAME: &str = "bus";
const CALL_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_SETUP_MESSAGES: usize = 64;
const PORTAL_NAME: &str = "org.freedesktop.portal.Desktop";
const PORTAL_PATH: &str = "/org/freedesktop/portal/desktop";
const SETTINGS_INTERFACE: &str = "org.freedesktop.portal.Settings";
const SETTING_CHANGED: &str = "SettingChanged";
const APPEARANCE: &str = "org.freedesktop.appearance";
const GNOME_INTERFACE: &str = "org.gnome.desktop.interface";
// @PERF A rule per namespace keeps the changes of every other setting of the desktop off this socket
const MATCH_RULES: [&str; 2] = [
    "type='signal',interface='org.freedesktop.portal.Settings',member='SettingChanged',arg0='org.freedesktop.appearance'",
    "type='signal',interface='org.freedesktop.portal.Settings',member='SettingChanged',arg0='org.gnome.desktop.interface'",
];
const FIRST_MATCH_SERIAL: u32 = 2;
const FIRST_READ_SERIAL: u32 = FIRST_MATCH_SERIAL + MATCH_RULES.len() as u32;
// GNOME 48 ships the portal 1.20, which has no reduced-motion, so the animation switch of GNOME stands in for it
#[rustfmt::skip]
const WATCHED: [(&str, &str); 4] = [
    (APPEARANCE,      "color-scheme"),
    (APPEARANCE,      "contrast"),
    (APPEARANCE,      "reduced-motion"),
    (GNOME_INTERFACE, "enable-animations"),
];
const COLOR_SCHEME: usize = 0;
const CONTRAST: usize = 1;
const REDUCED_MOTION: usize = 2;
const ENABLE_ANIMATIONS: usize = 3;
const PREFER_DARK: u32 = 1;
const HIGH_CONTRAST: u32 = 1;
const REDUCE_MOTION: u32 = 1;
const ANIMATIONS_OFF: u32 = 0;
const OPEN_URI_INTERFACE: &str = "org.freedesktop.portal.OpenURI";
const REQUEST_PATH_PREFIX: &str = "/org/freedesktop/portal/desktop/request/";
const RESPONSE: &str = "Response";
const OPEN_URI_SIGNATURE: &str = "ssa{sv}";
const HANDLE_TOKEN_PREFIX: &str = "nak_";
const REQUEST_MATCH_SERIAL: u32 = 2;
const OPEN_URI_SERIAL: u32 = 3;
const HANDLE_MATCH_SERIAL: u32 = 4;
// The portal may show its chooser of apps once OpenURI returns, so the Response can follow the click by a long time
const RESPONSE_TIMEOUT: Duration = Duration::from_secs(120);
const RESPONSE_SUCCESS: u32 = 0;
const RESPONSE_CANCELLED: u32 = 1;

static ENV_FLAGS: AtomicU16 = AtomicU16::new(0);
static NEXT_HANDLE_TOKEN: AtomicU32 = AtomicU32::new(0);

pub enum OpenUriError {
    /// The portal did not take the call, so a launcher can try the address.
    Unavailable(String),
    /// The portal took the call and may have started a handler, so the address does not go to a launcher.
    Failed(String),
}

/// The socket path of the session bus, from `DBUS_SESSION_BUS_ADDRESS` or `$XDG_RUNTIME_DIR/bus`.
pub fn find_session_bus() -> Option<PathBuf> {
    if let Some(address) = env::var_os(SESSION_BUS_VARIABLE) {
        return dbus::find_unix_path(address.to_str()?);
    }
    let runtime_dir = env::var_os(RUNTIME_DIR_VARIABLE)?;
    (!runtime_dir.is_empty()).then(|| PathBuf::from(runtime_dir).join(RUNTIME_BUS_NAME))
}

/// The `ENV_*` flags of the settings the portal reported last, 0 before it answers and on a desktop without it.
pub fn read_env_flags() -> u16 {
    ENV_FLAGS.load(Ordering::Relaxed)
}

/// Reads the watched settings, then follows their changes on this thread until the bus closes, and calls `on_change`
/// after every change of the flags.
// @INVARIANT The bus path comes from the caller, because the Vulkan worker can remove a variable while this thread runs
pub fn watch_settings(bus_path: &Path, uid: u32, on_change: impl Fn()) -> io::Result<()> {
    let mut bus = dbus::connect(bus_path, uid, CALL_TIMEOUT)?;
    let mut calls = Vec::new();
    for (serial, rule) in (FIRST_MATCH_SERIAL..).zip(MATCH_RULES) {
        let body = dbus::build_text_body(&[rule]);
        calls.extend(dbus::build_call(
            serial,
            dbus::BUS_NAME,
            dbus::BUS_PATH,
            dbus::BUS_NAME,
            "AddMatch",
            "s",
            &body,
        ));
    }
    for (serial, (namespace, key)) in (FIRST_READ_SERIAL..).zip(WATCHED) {
        let body = dbus::build_text_body(&[namespace, key]);
        calls.extend(dbus::build_call(
            serial,
            PORTAL_NAME,
            PORTAL_PATH,
            SETTINGS_INTERFACE,
            "ReadOne",
            "ss",
            &body,
        ));
    }
    bus.write_all(&calls)?;
    let mut settings = [None; WATCHED.len()];
    let mut answers = 0;
    for _ in 0..MAX_SETUP_MESSAGES {
        if answers == WATCHED.len() {
            break;
        }
        let message = dbus::read_message(&mut bus)?;
        if let Ok(Some((index, value))) = read_setting_reply(&message, FIRST_READ_SERIAL) {
            settings[index] = value;
            answers += 1;
        } else if let Ok(Some((index, value))) = read_setting_changed(&message) {
            settings[index] = Some(value);
        }
    }
    publish(&settings, &on_change);
    bus.set_read_timeout(None)?;
    loop {
        if let Ok(Some((index, value))) = read_setting_changed(&dbus::read_message(&mut bus)?) {
            settings[index] = Some(value);
            publish(&settings, &on_change);
        }
    }
}

/// Asks the OpenURI portal over the session bus at `bus_path` to open `url` in the handler the person chose, without the
/// chooser of apps, and waits for the Response of the request. A cancel by the person counts as done.
pub fn open_uri(
    bus_path: &Path,
    uid: u32,
    url: &str,
    activation_token: Option<&str>,
) -> Result<(), OpenUriError> {
    let unavailable =
        |error: io::Error| OpenUriError::Unavailable(format!("the portal is unavailable, {error}"));
    let mut bus = dbus::connect(bus_path, uid, CALL_TIMEOUT).map_err(unavailable)?;
    let unique_name = read_unique_name(&mut bus).map_err(unavailable)?;
    let handle_token = format!(
        "{HANDLE_TOKEN_PREFIX}{}",
        NEXT_HANDLE_TOKEN.fetch_add(1, Ordering::Relaxed)
    );
    let request_path = format_request_path(&unique_name, &handle_token);
    let mut calls = build_response_match(REQUEST_MATCH_SERIAL, &request_path);
    calls.extend(dbus::build_call(
        OPEN_URI_SERIAL,
        PORTAL_NAME,
        PORTAL_PATH,
        OPEN_URI_INTERFACE,
        "OpenURI",
        OPEN_URI_SIGNATURE,
        &build_open_uri_body(url, &handle_token, activation_token),
    ));
    bus.write_all(&calls).map_err(unavailable)?;
    // @INVARIANT Once OpenURI is written the portal may have started a handler, so every error from here on is a failure
    // that is reported, and a launcher does not open the address a second time
    let failed =
        |error: io::Error| OpenUriError::Failed(format!("the portal did not open {url}, {error}"));
    let mut early_code = None;
    let mut handle = None;
    for _ in 0..MAX_SETUP_MESSAGES {
        let message = read_portal_message(&mut bus).map_err(failed)?;
        let header = dbus::parse_header(&message).map_err(failed)?;
        if let Some(code) = read_response_code(&message, &request_path).map_err(failed)? {
            early_code = Some(code);
        }
        if header.reply_serial != Some(OPEN_URI_SERIAL) {
            continue;
        }
        match header.kind {
            METHOD_RETURN => {
                let (path, _) = dbus::read_text(&message, header.body_at).map_err(failed)?;
                handle = Some(String::from_utf8_lossy(path).into_owned());
                break;
            }
            ERROR => {
                let name = header.error_name.unwrap_or_default();
                return Err(OpenUriError::Unavailable(format!(
                    "the portal refused OpenURI with {name}"
                )));
            }
            _ => {}
        }
    }
    let handle = handle.ok_or_else(|| failed(create_timeout_error()))?;
    if handle != request_path {
        bus.write_all(&build_response_match(HANDLE_MATCH_SERIAL, &handle))
            .map_err(failed)?;
        early_code = None;
    }
    let code = match early_code {
        Some(code) => code,
        None => wait_for_response(&mut bus, &handle).map_err(failed)?,
    };
    match code {
        RESPONSE_SUCCESS | RESPONSE_CANCELLED => Ok(()),
        code => Err(OpenUriError::Failed(format!(
            "the portal could not open {url}, Response {code}"
        ))),
    }
}

fn publish(settings: &[Option<u32>; WATCHED.len()], on_change: &impl Fn()) {
    let flags = calculate_env_flags(settings);
    if ENV_FLAGS.swap(flags, Ordering::Relaxed) != flags {
        on_change();
    }
}

fn calculate_env_flags(settings: &[Option<u32>; WATCHED.len()]) -> u16 {
    let is_dark = settings[COLOR_SCHEME] == Some(PREFER_DARK);
    let is_high_contrast = settings[CONTRAST] == Some(HIGH_CONTRAST);
    let is_reduced_motion = match settings[REDUCED_MOTION] {
        Some(value) => value == REDUCE_MOTION,
        None => settings[ENABLE_ANIMATIONS] == Some(ANIMATIONS_OFF),
    };
    [
        (is_dark, ENV_DARK),
        (is_high_contrast, ENV_HIGH_CONTRAST),
        (is_reduced_motion, ENV_REDUCED_MOTION),
    ]
    .into_iter()
    .filter(|(is_set, _)| *is_set)
    .fold(0, |flags, (_, flag)| flags | flag)
}

// A reply to the ReadOne calls that start at first_serial, as the index of its setting in WATCHED and the number in its
// variant, and an error with no number, since a portal without the key answers NotFound
fn read_setting_reply(
    message: &[u8],
    first_serial: u32,
) -> io::Result<Option<(usize, Option<u32>)>> {
    let header = dbus::parse_header(message)?;
    let index = (header.reply_serial)
        .and_then(|serial| serial.checked_sub(first_serial))
        .map(|index| index as usize)
        .filter(|&index| index < WATCHED.len());
    let Some(index) = index else {
        return Ok(None);
    };
    match header.kind {
        METHOD_RETURN => Ok(Some((
            index,
            dbus::read_variant_number(message, header.body_at)?,
        ))),
        ERROR => Ok(Some((index, None))),
        _ => Ok(None),
    }
}

// A SettingChanged of a watched setting, as its index in WATCHED and the number in its variant
fn read_setting_changed(message: &[u8]) -> io::Result<Option<(usize, u32)>> {
    let header = dbus::parse_header(message)?;
    if header.kind != SIGNAL || header.member.as_deref() != Some(SETTING_CHANGED) {
        return Ok(None);
    }
    let (namespace, key_at) = dbus::read_text(message, header.body_at)?;
    let (key, value_at) = dbus::read_text(message, key_at)?;
    let Some(index) = WATCHED
        .iter()
        .position(|&(watched_namespace, watched_key)| {
            namespace == watched_namespace.as_bytes() && key == watched_key.as_bytes()
        })
    else {
        return Ok(None);
    };
    Ok(dbus::read_variant_number(message, value_at)?.map(|value| (index, value)))
}

fn read_unique_name(bus: &mut impl Read) -> io::Result<String> {
    for _ in 0..MAX_SETUP_MESSAGES {
        let message = read_portal_message(bus)?;
        let header = dbus::parse_header(&message)?;
        if header.reply_serial != Some(dbus::HELLO_SERIAL) {
            continue;
        }
        if header.kind != METHOD_RETURN {
            return Err(io::Error::other("the bus refused Hello"));
        }
        let (name, _) = dbus::read_text(&message, header.body_at)?;
        return Ok(String::from_utf8_lossy(name).into_owned());
    }
    Err(create_timeout_error())
}

// The portal builds the path of a request from the unique name of the caller without its colon and with each dot as an
// underscore, then the handle token, so the match rule for its Response goes out before the call
fn format_request_path(unique_name: &str, handle_token: &str) -> String {
    let sender = unique_name.trim_start_matches(':').replace('.', "_");
    format!("{REQUEST_PATH_PREFIX}{sender}/{handle_token}")
}

fn build_response_match(serial: u32, path: &str) -> Vec<u8> {
    let rule = format!(
        "type='signal',interface='org.freedesktop.portal.Request',member='{RESPONSE}',path='{path}'"
    );
    dbus::build_call(
        serial,
        dbus::BUS_NAME,
        dbus::BUS_PATH,
        dbus::BUS_NAME,
        "AddMatch",
        "s",
        &dbus::build_text_body(&[&rule]),
    )
}

// @INVARIANT The body starts at an offset of the message that is a multiple of 8, and the length of the array counts the
// bytes from its first entry, so the padding to 8 after the length stays out of it whatever the length of the address
fn build_open_uri_body(url: &str, handle_token: &str, activation_token: Option<&str>) -> Vec<u8> {
    let mut body = dbus::build_text_body(&["", url]);
    dbus::pad_to(&mut body, 4);
    let length_at = body.len();
    body.extend(0u32.to_le_bytes());
    dbus::pad_to(&mut body, 8);
    let entries_at = body.len();
    write_text_entry(&mut body, "handle_token", handle_token);
    dbus::pad_to(&mut body, 8);
    body.extend(dbus::build_text_body(&["ask"]));
    body.extend([1, b'b', 0]);
    dbus::pad_to(&mut body, 4);
    body.extend(0u32.to_le_bytes());
    if let Some(token) = activation_token {
        write_text_entry(&mut body, "activation_token", token);
    }
    let length = (body.len() - entries_at) as u32;
    body[length_at..length_at + 4].copy_from_slice(&length.to_le_bytes());
    body
}

fn write_text_entry(body: &mut Vec<u8>, key: &str, value: &str) {
    dbus::pad_to(body, 8);
    body.extend(dbus::build_text_body(&[key]));
    body.extend([1, b's', 0]);
    dbus::pad_to(body, 4);
    body.extend((value.len() as u32).to_le_bytes());
    body.extend(value.as_bytes());
    body.push(0);
}

fn read_response_code(message: &[u8], handle: &str) -> io::Result<Option<u32>> {
    let header = dbus::parse_header(message)?;
    let is_response = header.kind == SIGNAL
        && header.member.as_deref() == Some(RESPONSE)
        && header.path.as_deref() == Some(handle);
    if !is_response {
        return Ok(None);
    }
    dbus::read_u32(message, header.body_at).map(Some)
}

fn wait_for_response(bus: &mut UnixStream, handle: &str) -> io::Result<u32> {
    let deadline = Instant::now() + RESPONSE_TIMEOUT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            return Err(create_timeout_error());
        }
        bus.set_read_timeout(Some(left))?;
        let message = read_portal_message(bus)?;
        if let Some(code) = read_response_code(&message, handle)? {
            return Ok(code);
        }
    }
}

// A read of a socket that passes its timeout ends with WouldBlock on Linux, whose text names a busy resource, so the
// Console line names the timeout of the portal
fn read_portal_message(bus: &mut impl Read) -> io::Result<Vec<u8>> {
    dbus::read_message(bus).map_err(|error| match error.kind() {
        io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut => create_timeout_error(),
        _ => error,
    })
}

fn create_timeout_error() -> io::Error {
    io::Error::new(io::ErrorKind::TimedOut, "the portal did not answer in time")
}

#[cfg(test)]
mod tests {
    use super::*;

    const BIT_FLIPS: [u8; 3] = [0x01, 0x80, 0xff];
    const RECORDED_REPLY_SERIAL: u32 = 0x065b;
    #[rustfmt::skip]
    const READ_ONE_REPLY: &[u8] = &[
        0x6c, 0x02, 0x01, 0x01, 0x08, 0x00, 0x00, 0x00, 0x2b, 0x05, 0x00, 0x00, 0x2e, 0x00, 0x00,
        0x00, 0x06, 0x01, 0x73, 0x00, 0x05, 0x00, 0x00, 0x00, 0x3a, 0x31, 0x2e, 0x37, 0x30, 0x00,
        0x00, 0x00, 0x08, 0x01, 0x67, 0x00, 0x01, 0x76, 0x00, 0x00, 0x05, 0x01, 0x75, 0x00, 0x5b,
        0x06, 0x00, 0x00, 0x07, 0x01, 0x73, 0x00, 0x05, 0x00, 0x00, 0x00, 0x3a, 0x31, 0x2e, 0x38,
        0x38, 0x00, 0x00, 0x00, 0x01, 0x75, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00,
    ];
    #[rustfmt::skip]
    const DARK_SETTING_CHANGED: &[u8] = &[
        0x6c, 0x04, 0x01, 0x01, 0x38, 0x00, 0x00, 0x00, 0x84, 0x00, 0x00, 0x00, 0x8f, 0x00, 0x00,
        0x00, 0x01, 0x01, 0x6f, 0x00, 0x1f, 0x00, 0x00, 0x00, 0x2f, 0x6f, 0x72, 0x67, 0x2f, 0x66,
        0x72, 0x65, 0x65, 0x64, 0x65, 0x73, 0x6b, 0x74, 0x6f, 0x70, 0x2f, 0x70, 0x6f, 0x72, 0x74,
        0x61, 0x6c, 0x2f, 0x64, 0x65, 0x73, 0x6b, 0x74, 0x6f, 0x70, 0x00, 0x02, 0x01, 0x73, 0x00,
        0x24, 0x00, 0x00, 0x00, 0x6f, 0x72, 0x67, 0x2e, 0x66, 0x72, 0x65, 0x65, 0x64, 0x65, 0x73,
        0x6b, 0x74, 0x6f, 0x70, 0x2e, 0x69, 0x6d, 0x70, 0x6c, 0x2e, 0x70, 0x6f, 0x72, 0x74, 0x61,
        0x6c, 0x2e, 0x53, 0x65, 0x74, 0x74, 0x69, 0x6e, 0x67, 0x73, 0x00, 0x00, 0x00, 0x00, 0x08,
        0x01, 0x67, 0x00, 0x03, 0x73, 0x73, 0x76, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
        0x03, 0x01, 0x73, 0x00, 0x0e, 0x00, 0x00, 0x00, 0x53, 0x65, 0x74, 0x74, 0x69, 0x6e, 0x67,
        0x43, 0x68, 0x61, 0x6e, 0x67, 0x65, 0x64, 0x00, 0x00, 0x07, 0x01, 0x73, 0x00, 0x06, 0x00,
        0x00, 0x00, 0x3a, 0x31, 0x2e, 0x31, 0x30, 0x31, 0x00, 0x00, 0x1a, 0x00, 0x00, 0x00, 0x6f,
        0x72, 0x67, 0x2e, 0x66, 0x72, 0x65, 0x65, 0x64, 0x65, 0x73, 0x6b, 0x74, 0x6f, 0x70, 0x2e,
        0x61, 0x70, 0x70, 0x65, 0x61, 0x72, 0x61, 0x6e, 0x63, 0x65, 0x00, 0x00, 0x0c, 0x00, 0x00,
        0x00, 0x63, 0x6f, 0x6c, 0x6f, 0x72, 0x2d, 0x73, 0x63, 0x68, 0x65, 0x6d, 0x65, 0x00, 0x01,
        0x75, 0x00, 0x01, 0x00, 0x00, 0x00,
    ];

    // Catches a reply of ReadOne or a SettingChanged of the portal read as another setting or another value, and a
    // short or damaged message that panics the watcher thread.
    #[test]
    fn a_portal_reply_and_signal_give_their_setting_and_a_damaged_one_never_panics() {
        assert_eq!(
            read_setting_reply(READ_ONE_REPLY, RECORDED_REPLY_SERIAL)
                .expect("the reply the portal sent"),
            Some((COLOR_SCHEME, Some(PREFER_DARK)))
        );
        assert_eq!(
            read_setting_reply(READ_ONE_REPLY, RECORDED_REPLY_SERIAL + 1)
                .expect("the reply the portal sent"),
            None
        );
        assert_eq!(
            read_setting_changed(DARK_SETTING_CHANGED).expect("the signal the portal sent"),
            Some((COLOR_SCHEME, PREFER_DARK))
        );
        for message in [READ_ONE_REPLY, DARK_SETTING_CHANGED] {
            for len in 0..message.len() {
                let _ = read_setting_reply(&message[..len], RECORDED_REPLY_SERIAL);
                let _ = read_setting_changed(&message[..len]);
            }
            for index in 0..message.len() {
                for flip in BIT_FLIPS {
                    let mut damaged = message.to_vec();
                    damaged[index] ^= flip;
                    let _ = read_setting_reply(&damaged, RECORDED_REPLY_SERIAL);
                    let _ = read_setting_changed(&damaged);
                }
            }
        }
        assert_eq!(
            calculate_env_flags(&[Some(PREFER_DARK), None, Some(0), Some(ANIMATIONS_OFF)]),
            ENV_DARK
        );
        assert_eq!(
            calculate_env_flags(&[None, Some(HIGH_CONTRAST), None, Some(ANIMATIONS_OFF)]),
            ENV_HIGH_CONTRAST | ENV_REDUCED_MOTION
        );
    }

    // Catches options of OpenURI that sit off the 8-byte boundary for half of the lengths of an address, an array length
    // that counts the padding before its first entry, a request path built from the raw unique name, and a Response read
    // from the wrong place or taken from another request.
    #[test]
    fn the_open_uri_call_meets_both_alignments_and_a_response_counts_only_on_its_path() {
        for url in ["https://a.org/", "https://a.org/abcd"] {
            let body = build_open_uri_body(url, "nak_7", Some("token-1"));
            let message = dbus::build_call(
                OPEN_URI_SERIAL,
                PORTAL_NAME,
                PORTAL_PATH,
                OPEN_URI_INTERFACE,
                "OpenURI",
                OPEN_URI_SIGNATURE,
                &body,
            );
            let header = dbus::parse_header(&message).unwrap();
            let (parent, next) = dbus::read_text(&message, header.body_at).unwrap();
            let (uri, next) = dbus::read_text(&message, next).unwrap();
            assert_eq!((parent, uri), (&b""[..], url.as_bytes()));
            let length_at = next.next_multiple_of(4);
            let length = dbus::read_u32(&message, length_at).unwrap() as usize;
            let mut entry_at = (length_at + 4).next_multiple_of(8);
            assert_eq!(entry_at + length, message.len());
            let mut entries = Vec::new();
            while entry_at < message.len() {
                let (key, value_at) = dbus::read_text(&message, entry_at).unwrap();
                let value = match message[value_at + 1] {
                    b's' => {
                        let (text, next) = dbus::read_text(&message, value_at + 3).unwrap();
                        entry_at = next;
                        String::from_utf8_lossy(text).into_owned()
                    }
                    b'b' => {
                        entry_at = (value_at + 3).next_multiple_of(4) + 4;
                        let flag = dbus::read_variant_number(&message, value_at).unwrap();
                        flag.unwrap().to_string()
                    }
                    other => panic!("a variant of the type {other}"),
                };
                entries.push((String::from_utf8_lossy(key).into_owned(), value));
                entry_at = entry_at.next_multiple_of(8);
            }
            let expected = [
                ("handle_token", "nak_7"),
                ("ask", "0"),
                ("activation_token", "token-1"),
            ];
            assert_eq!(
                entries,
                expected.map(|(key, value)| (key.to_owned(), value.to_owned()))
            );
        }

        let path = format_request_path(":1.42", "nak_3");
        assert_eq!(path, "/org/freedesktop/portal/desktop/request/1_42/nak_3");
        let response = |path: &str, code: u32| {
            let body = [code.to_le_bytes(), 0u32.to_le_bytes()].concat();
            let mut message = dbus::build_call(
                9,
                ":1.42",
                path,
                "org.freedesktop.portal.Request",
                RESPONSE,
                "ua{sv}",
                &body,
            );
            message[1] = SIGNAL;
            message
        };
        for code in [RESPONSE_SUCCESS, RESPONSE_CANCELLED, 2] {
            assert_eq!(
                read_response_code(&response(&path, code), &path).unwrap(),
                Some(code)
            );
        }
        let other = format_request_path(":1.42", "nak_4");
        assert_eq!(
            read_response_code(&response(&other, 0), &path).unwrap(),
            None
        );
    }

    // Catches a read of the bus past its timeout that reaches the Console as a busy resource.
    #[test]
    fn a_read_of_the_portal_past_its_timeout_names_the_timeout() {
        struct StalledBus;
        impl Read for StalledBus {
            fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
                Err(io::ErrorKind::WouldBlock.into())
            }
        }
        let error = read_portal_message(&mut StalledBus).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
        let error = read_unique_name(&mut StalledBus).unwrap_err();
        assert_eq!(error.kind(), io::ErrorKind::TimedOut);
    }
}
