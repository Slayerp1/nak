//! Parsers of the targets of a guest link that leave nak, an address of the web or of mail for the handler of the system.
//! Every target is rebuilt from its checked parts with its unsafe bytes escaped, so the text of a guest reaches a handler
//! only in that rebuilt form.
#![forbid(unsafe_code)]

use std::fmt::Write as _;
use std::mem;

use nak_abi::delegation::validate_dns_name;
use nak_abi::route::{decode_percent, write_percent_encoded};
use nak_abi::wire::MAX_ROUTE_BYTES;

use crate::net::parse_authority;

/// The schemes of the web, each with the port that its rebuilt address leaves out.
pub const WEB_SCHEMES: [(&str, u16); 2] = [("https://", 443), ("http://", 80)];
pub const MAIL_SCHEME: &str = "mailto:";
const MAIL_FIELDS: [&str; 4] = ["subject", "body", "cc", "bcc"];
const RECIPIENT_FIELDS: [&str; 2] = ["cc", "bcc"];
// @SECURITY A handler of the system can read the address through a command line or a shell script, so every byte that
// quotes, escapes or redirects there leaves the address as %XX
const ESCAPED_WEB_BYTES: &[u8] = b"\"'\\<>`{}|^";
const FORBIDDEN_LOCAL_BYTES: &[u8] = b"\"\\<>,@";
const KEPT_LOCAL_BYTES: &[u8] = b"._+-";

/// The address that a target of the web or of mail opens in the handler of the system, rebuilt from its parts with every
/// byte outside the printable ASCII written as `%XX`, or the reason the target is refused.
pub fn parse_external_target(target: &str) -> Result<String, String> {
    let web_scheme =
        (WEB_SCHEMES.iter()).find(|(scheme, _)| strip_scheme(target, scheme.trim_end_matches('/')).is_some());
    let url = if let Some(&(scheme, default_port)) = web_scheme {
        let Some(rest) = strip_scheme(target, scheme) else {
            let name = scheme.trim_end_matches('/');
            return Err(format!("does not hold the two slashes after {name}"));
        };
        parse_web_address(rest, target, scheme, default_port)?
    } else if let Some(rest) = strip_scheme(target, MAIL_SCHEME) {
        parse_mail_address(rest)?
    } else {
        return Err("has a scheme this Host does not open".to_owned());
    };
    if url.len() > MAX_ROUTE_BYTES {
        return Err(format!(
            "passes {MAX_ROUTE_BYTES} bytes once its characters are escaped"
        ));
    }
    Ok(url)
}

pub fn is_printable_ascii(byte: u8) -> bool {
    (0x21..0x7F).contains(&byte)
}

fn strip_scheme<'a>(target: &'a str, scheme: &str) -> Option<&'a str> {
    target
        .get(..scheme.len())
        .filter(|head| head.eq_ignore_ascii_case(scheme))
        .map(|_| &target[scheme.len()..])
}

fn parse_web_address(rest: &str, target: &str, scheme: &str, default_port: u16) -> Result<String, String> {
    let authority_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let (authority, tail) = rest.split_at(authority_end);
    if authority.contains('@') {
        return Err("holds a user name before its host".to_owned());
    }
    let (host, port) = parse_authority(authority, target)?;
    let mut url = format!("{scheme}{host}");
    if let Some(port) = port.filter(|&port| port != default_port) {
        let _ = write!(url, ":{port}");
    }
    if !tail.starts_with('/') {
        url.push('/');
    }
    let bytes = tail.as_bytes();
    for (at, &byte) in bytes.iter().enumerate() {
        let is_escape = byte == b'%'
            && bytes
                .get(at + 1..at + 3)
                .is_some_and(|pair| pair.iter().all(u8::is_ascii_hexdigit));
        let is_kept = (byte != b'%' || is_escape) && is_printable_ascii(byte) && !ESCAPED_WEB_BYTES.contains(&byte);
        write_byte(&mut url, byte, is_kept);
    }
    Ok(url)
}

fn parse_mail_address(rest: &str) -> Result<String, String> {
    if rest.contains('#') {
        return Err("holds a # in a mail address".to_owned());
    }
    let (recipients, query) = match rest.split_once('?') {
        Some((recipients, query)) => (recipients, Some(query).filter(|query| !query.is_empty())),
        None => (rest, None),
    };
    if recipients.is_empty() {
        return Err("does not name a recipient".to_owned());
    }
    let mut url = MAIL_SCHEME.to_owned();
    write_recipients(&mut url, recipients)?;
    let mut seen = [false; MAIL_FIELDS.len()];
    let mut separator = '?';
    for parameter in query.into_iter().flat_map(|query| query.split('&')) {
        let (name, value) = parameter
            .split_once('=')
            .ok_or("holds a field of a mail address without a value")?;
        let name = name.to_ascii_lowercase();
        let (_, is_seen) = (MAIL_FIELDS.iter().zip(&mut seen))
            .find(|(field, _)| **field == name)
            .ok_or_else(|| format!("holds the field '{name}' that this Host does not pass on"))?;
        if mem::replace(is_seen, true) {
            return Err(format!("holds the field '{name}' twice"));
        }
        url.push(mem::replace(&mut separator, '&'));
        url.push_str(&name);
        url.push('=');
        if RECIPIENT_FIELDS.contains(&name.as_str()) {
            write_recipients(&mut url, value)?;
        } else {
            write_mail_text(&mut url, value)?;
        }
    }
    Ok(url)
}

// @SECURITY Each recipient is decoded before its check and escaped again, so a decoded line break, a quote or a leading -
// cannot reach a mail client or the argument list of a launcher, and a ? or a & inside it cannot add a field
fn write_recipients(out: &mut String, list: &str) -> Result<(), String> {
    for (at, recipient) in list.split(',').enumerate() {
        if at > 0 {
            out.push(',');
        }
        let decoded = decode_text(recipient);
        let refused = || format!("holds a recipient that is not a mail address ({recipient})");
        let mut parts = decoded.rsplitn(2, |&byte| byte == b'@');
        let (Some(domain), Some(local)) = (parts.next(), parts.next()) else {
            return Err(refused());
        };
        let is_local_valid = !local.is_empty()
            && local.first() != Some(&b'-')
            && local
                .iter()
                .all(|&byte| is_printable_ascii(byte) && !FORBIDDEN_LOCAL_BYTES.contains(&byte));
        let domain = String::from_utf8(domain.to_ascii_lowercase()).map_err(|_| refused())?;
        if !is_local_valid || validate_dns_name(&domain).is_err() {
            return Err(refused());
        }
        for &byte in local {
            let is_kept = byte.is_ascii_alphanumeric() || KEPT_LOCAL_BYTES.contains(&byte);
            write_byte(out, byte, is_kept);
        }
        out.push('@');
        out.push_str(&domain);
    }
    Ok(())
}

fn write_mail_text(out: &mut String, value: &str) -> Result<(), String> {
    let decoded =
        String::from_utf8(decode_text(value)).map_err(|_| "holds a subject or a body that is not valid UTF-8")?;
    if decoded.contains('\0') {
        return Err("holds a subject or a body with a NUL character".to_owned());
    }
    let _ = write_percent_encoded(out, decoded.as_bytes());
    Ok(())
}

fn decode_text(raw: &str) -> Vec<u8> {
    let mut out = vec![0; raw.len()];
    let len = decode_percent(raw, &mut out).map_or(0, <[u8]>::len);
    out.truncate(len);
    out
}

fn write_byte(out: &mut String, byte: u8, is_kept: bool) {
    if is_kept {
        out.push(char::from(byte));
    } else {
        let _ = write!(out, "%{byte:02X}");
    }
}

#[cfg(test)]
mod tests;
