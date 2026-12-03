//! Host operating system boundary for a D-Bus connection of a Linux desktop, on the system bus or the session bus.
//! Writes method calls and reads replies and signals in the wire format of the D-Bus specification, and turns every
//! damaged message into an error.
#![forbid(unsafe_code)]

use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub const METHOD_RETURN: u8 = 2;
pub const ERROR: u8 = 3;
pub const SIGNAL: u8 = 4;
pub const HELLO_SERIAL: u32 = 1;
pub const BUS_NAME: &str = "org.freedesktop.DBus";
pub const BUS_PATH: &str = "/org/freedesktop/DBus";
const UNIX_PATH_PREFIX: &str = "unix:path=";
const MAX_AUTH_LINE_BYTES: usize = 512;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const FIXED_HEADER_BYTES: usize = 16;
const LITTLE_ENDIAN: u8 = b'l';
const BIG_ENDIAN: u8 = b'B';
const PROTOCOL_VERSION: u8 = 1;
const METHOD_CALL: u8 = 1;
const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SIGNATURE: u8 = 8;

#[rustfmt::skip]
pub struct Header {
    pub kind         : u8,
    pub reply_serial : Option<u32>,
    pub error_name   : Option<String>,
    pub member       : Option<String>,
    pub path         : Option<String>,
    /// Where the body starts in the message, after the header fields and their padding.
    pub body_at      : usize,
}

/// The socket path of a bus address, the first `unix:path=` entry of its list.
pub fn find_unix_path(address: &str) -> Option<PathBuf> {
    address
        .split(';')
        .find_map(|entry| entry.strip_prefix(UNIX_PATH_PREFIX)?.split(',').next())
        .filter(|path| !path.is_empty())
        .map(PathBuf::from)
}

/// Opens the bus at `path` as `uid` and sends `Hello` with `HELLO_SERIAL`, so the next call can follow at once.
pub fn connect(path: &Path, uid: u32, timeout: Duration) -> io::Result<UnixStream> {
    let mut bus = UnixStream::connect(path)?;
    bus.set_read_timeout(Some(timeout))?;
    bus.set_write_timeout(Some(timeout))?;
    authenticate(&mut bus, uid)?;
    bus.write_all(&build_call(
        HELLO_SERIAL,
        BUS_NAME,
        BUS_PATH,
        BUS_NAME,
        "Hello",
        "",
        &[],
    ))?;
    Ok(bus)
}

pub fn build_call(
    serial: u32,
    destination: &str,
    path: &str,
    interface: &str,
    member: &str,
    signature: &str,
    body: &[u8],
) -> Vec<u8> {
    // @INVARIANT The fields start at offset 16 of the message, so an alignment inside this vector is the same
    // alignment in the message
    let mut fields = Vec::new();
    write_text_field(&mut fields, FIELD_PATH, b'o', path);
    write_text_field(&mut fields, FIELD_DESTINATION, b's', destination);
    write_text_field(&mut fields, FIELD_INTERFACE, b's', interface);
    write_text_field(&mut fields, FIELD_MEMBER, b's', member);
    if !signature.is_empty() {
        pad_to(&mut fields, 8);
        fields.extend([FIELD_SIGNATURE, 1, b'g', 0, signature.len() as u8]);
        fields.extend(signature.as_bytes());
        fields.push(0);
    }
    let mut message = vec![LITTLE_ENDIAN, METHOD_CALL, 0, PROTOCOL_VERSION];
    message.extend((body.len() as u32).to_le_bytes());
    message.extend(serial.to_le_bytes());
    message.extend((fields.len() as u32).to_le_bytes());
    message.extend(fields);
    pad_to(&mut message, 8);
    message.extend(body);
    message
}

/// The body of a call whose arguments are all strings, `s` once per text in the signature.
pub fn build_text_body(texts: &[&str]) -> Vec<u8> {
    let mut body = Vec::new();
    for text in texts {
        pad_to(&mut body, 4);
        body.extend((text.len() as u32).to_le_bytes());
        body.extend(text.as_bytes());
        body.push(0);
    }
    body
}

pub fn read_message(bus: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut message = vec![0; FIXED_HEADER_BYTES];
    bus.read_exact(&mut message)?;
    let body_len = read_u32(&message, 4)? as usize;
    let fields_len = read_u32(&message, 12)? as usize;
    let total = FIXED_HEADER_BYTES
        .checked_add(fields_len)
        .and_then(|header| header.checked_next_multiple_of(8))
        .and_then(|header| header.checked_add(body_len))
        .filter(|&total| total <= MAX_MESSAGE_BYTES)
        .ok_or_else(|| create_data_error("a message past the size limit"))?;
    message.resize(total, 0);
    let rest = message
        .get_mut(FIXED_HEADER_BYTES..)
        .ok_or_else(|| create_data_error("a message shorter than its header"))?;
    bus.read_exact(rest)?;
    Ok(message)
}

pub fn parse_header(message: &[u8]) -> io::Result<Header> {
    if message.get(3) != Some(&PROTOCOL_VERSION) {
        return Err(create_data_error("a message of another protocol version"));
    }
    let end = FIXED_HEADER_BYTES.saturating_add(read_u32(message, 12)? as usize);
    let mut header = Header {
        kind: read_byte(message, 1)?,
        reply_serial: None,
        error_name: None,
        member: None,
        path: None,
        body_at: align(end, 8)?,
    };
    let mut cursor = FIXED_HEADER_BYTES;
    while cursor < end {
        let field = align(cursor, 8)?;
        let code = read_byte(message, field)?;
        let (kind, value_at) = read_signature(message, field.saturating_add(1))?;
        cursor = match kind {
            b"u" => {
                let at = align(value_at, 4)?;
                let value = read_u32(message, at)?;
                if code == FIELD_REPLY_SERIAL {
                    header.reply_serial = Some(value);
                }
                at.saturating_add(4)
            }
            b"s" | b"o" => {
                let (text, next) = read_text(message, value_at)?;
                let text = || Some(String::from_utf8_lossy(text).into_owned());
                match code {
                    FIELD_ERROR_NAME => header.error_name = text(),
                    FIELD_MEMBER => header.member = text(),
                    FIELD_PATH => header.path = text(),
                    _ => {}
                }
                next
            }
            b"g" => read_signature(message, value_at)?.1,
            _ => return Err(create_data_error("a header field of an unknown type")),
        };
    }
    Ok(header)
}

/// A string of the body at `offset`, and the offset after it.
pub fn read_text(message: &[u8], offset: usize) -> io::Result<(&[u8], usize)> {
    let start = align(offset, 4)?;
    let len = read_u32(message, start)? as usize;
    let text_start = start.saturating_add(4);
    let text_end = text_start.saturating_add(len);
    let text = message
        .get(text_start..text_end)
        .ok_or_else(|| create_data_error("a string cut short"))?;
    Ok((text, text_end.saturating_add(1)))
}

/// The number inside a variant at `offset`, for a variant of a `u`, `b` or `i`, and `None` for any other type.
pub fn read_variant_number(message: &[u8], offset: usize) -> io::Result<Option<u32>> {
    let (signature, value_at) = read_signature(message, offset)?;
    match signature {
        b"u" | b"b" | b"i" => read_u32(message, align(value_at, 4)?).map(Some),
        _ => Ok(None),
    }
}

pub fn read_u32(message: &[u8], offset: usize) -> io::Result<u32> {
    let bytes: [u8; 4] = message
        .get(offset..offset.saturating_add(4))
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| create_data_error("a message cut short"))?;
    match message.first() {
        Some(&LITTLE_ENDIAN) => Ok(u32::from_le_bytes(bytes)),
        Some(&BIG_ENDIAN) => Ok(u32::from_be_bytes(bytes)),
        _ => Err(create_data_error("a message of an unknown byte order")),
    }
}

/// Pads `bytes` with zeros to a multiple of `alignment`, which is the alignment in the message for a body that starts at
/// offset 0 of `bytes`.
pub fn pad_to(bytes: &mut Vec<u8>, alignment: usize) {
    bytes.resize(bytes.len().next_multiple_of(alignment), 0);
}

fn authenticate(bus: &mut UnixStream, uid: u32) -> io::Result<()> {
    let hex_uid: String = uid
        .to_string()
        .bytes()
        .map(|digit| format!("{digit:02x}"))
        .collect();
    bus.write_all(format!("\0AUTH EXTERNAL {hex_uid}\r\n").as_bytes())?;
    if !read_auth_line(bus)?.starts_with(b"OK ") {
        return Err(create_data_error("the bus refused the EXTERNAL handshake"));
    }
    bus.write_all(b"BEGIN\r\n")
}

// @INVARIANT The handshake line is read one byte at a time because the first binary message follows it on the same socket
fn read_auth_line(bus: &mut impl Read) -> io::Result<Vec<u8>> {
    let mut line = Vec::new();
    let mut byte = [0];
    while !line.ends_with(b"\r\n") {
        if line.len() >= MAX_AUTH_LINE_BYTES {
            return Err(create_data_error("a handshake line past the size limit"));
        }
        bus.read_exact(&mut byte)?;
        line.extend(byte);
    }
    Ok(line)
}

fn write_text_field(fields: &mut Vec<u8>, code: u8, kind: u8, text: &str) {
    pad_to(fields, 8);
    fields.extend([code, 1, kind, 0]);
    fields.extend((text.len() as u32).to_le_bytes());
    fields.extend(text.as_bytes());
    fields.push(0);
}

fn read_byte(message: &[u8], offset: usize) -> io::Result<u8> {
    message
        .get(offset)
        .copied()
        .ok_or_else(|| create_data_error("a message cut short"))
}

fn read_signature(message: &[u8], offset: usize) -> io::Result<(&[u8], usize)> {
    let len = read_byte(message, offset)? as usize;
    let start = offset.saturating_add(1);
    let end = start.saturating_add(len);
    let signature = message
        .get(start..end)
        .ok_or_else(|| create_data_error("a signature cut short"))?;
    Ok((signature, end.saturating_add(1)))
}

fn align(offset: usize, alignment: usize) -> io::Result<usize> {
    offset
        .checked_next_multiple_of(alignment)
        .ok_or_else(|| create_data_error("a message past the size limit"))
}

fn create_data_error(reason: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(test)]
mod tests {
    use super::*;

    const RTKIT_CALL_SERIAL: u32 = 2;
    const BIT_FLIPS: [u8; 3] = [0x01, 0x80, 0xff];
    const METHOD_RETURN_FROM_RTKIT: &[u8] = &[
        0x6c, 0x02, 0x01, 0x01, 0x00, 0x00, 0x00, 0x00, 0xe8, 0x14, 0x00, 0x00, 0x26, 0x00, 0x00,
        0x00, 0x06, 0x01, 0x73, 0x00, 0x07, 0x00, 0x00, 0x00, 0x3a, 0x31, 0x2e, 0x32, 0x39, 0x33,
        0x39, 0x00, 0x05, 0x01, 0x75, 0x00, 0x02, 0x00, 0x00, 0x00, 0x07, 0x01, 0x73, 0x00, 0x05,
        0x00, 0x00, 0x00, 0x3a, 0x31, 0x2e, 0x32, 0x38, 0x00, 0x00, 0x00,
    ];
    #[rustfmt::skip]
    const ERROR_FROM_RTKIT: &[u8] = &[
        0x6c, 0x03, 0x01, 0x01, 0x1c, 0x00, 0x00, 0x00, 0xec, 0x14, 0x00, 0x00, 0x5e, 0x00, 0x00,
        0x00, 0x06, 0x01, 0x73, 0x00, 0x07, 0x00, 0x00, 0x00, 0x3a, 0x31, 0x2e, 0x32, 0x39, 0x34,
        0x30, 0x00, 0x04, 0x01, 0x73, 0x00, 0x27, 0x00, 0x00, 0x00, 0x6f, 0x72, 0x67, 0x2e, 0x66,
        0x72, 0x65, 0x65, 0x64, 0x65, 0x73, 0x6b, 0x74, 0x6f, 0x70, 0x2e, 0x44, 0x42, 0x75, 0x73,
        0x2e, 0x45, 0x72, 0x72, 0x6f, 0x72, 0x2e, 0x41, 0x63, 0x63, 0x65, 0x73, 0x73, 0x44, 0x65,
        0x6e, 0x69, 0x65, 0x64, 0x00, 0x05, 0x01, 0x75, 0x00, 0x02, 0x00, 0x00, 0x00, 0x08, 0x01,
        0x67, 0x00, 0x01, 0x73, 0x00, 0x00, 0x07, 0x01, 0x73, 0x00, 0x05, 0x00, 0x00, 0x00, 0x3a,
        0x31, 0x2e, 0x32, 0x38, 0x00, 0x00, 0x00, 0x17, 0x00, 0x00, 0x00, 0x4f, 0x70, 0x65, 0x72,
        0x61, 0x74, 0x69, 0x6f, 0x6e, 0x20, 0x6e, 0x6f, 0x74, 0x20, 0x70, 0x65, 0x72, 0x6d, 0x69,
        0x74, 0x74, 0x65, 0x64, 0x00,
    ];

    // Catches an index or a length in the reader of bus replies that panics on a short or damaged message,
    // which the panic hook turns into the end of the whole process.
    #[test]
    fn a_reply_cut_short_or_damaged_on_the_bus_fails_with_an_error_and_never_a_panic() {
        let granted = parse_header(METHOD_RETURN_FROM_RTKIT).expect("the reply rtkit sent");
        assert_eq!(granted.kind, METHOD_RETURN);
        assert_eq!(granted.reply_serial, Some(RTKIT_CALL_SERIAL));
        let refused = parse_header(ERROR_FROM_RTKIT).expect("the refusal rtkit sent");
        assert_eq!(refused.kind, ERROR);
        assert_eq!(
            refused.error_name.as_deref(),
            Some("org.freedesktop.DBus.Error.AccessDenied")
        );
        for message in [METHOD_RETURN_FROM_RTKIT, ERROR_FROM_RTKIT] {
            for len in 0..message.len() {
                let cut = &message[..len];
                assert!(read_message(&mut &cut[..]).is_err());
                let _ = parse_header(cut);
            }
            for index in 0..message.len() {
                for flip in BIT_FLIPS {
                    let mut damaged = message.to_vec();
                    damaged[index] ^= flip;
                    if let Ok(read) = read_message(&mut damaged.as_slice()) {
                        let _ = parse_header(&read);
                    }
                    let _ = parse_header(&damaged);
                }
            }
        }
        assert_eq!(
            find_unix_path("unix:abstract=/tmp/a;unix:path=/run/user/1000/bus,guid=1"),
            Some(PathBuf::from("/run/user/1000/bus"))
        );
        assert_eq!(find_unix_path("unix:path=,guid=1"), None);
    }
}
