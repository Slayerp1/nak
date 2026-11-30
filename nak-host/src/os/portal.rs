//! Host operating system boundary for the Settings portal of a Linux desktop.
//! Reads the color scheme, the contrast and the animation setting of the user over the session D-Bus once, then follows
//! their `SettingChanged` signals, for the environment of the guests.
#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU16, Ordering};
use std::time::Duration;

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

static ENV_FLAGS: AtomicU16 = AtomicU16::new(0);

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
}
