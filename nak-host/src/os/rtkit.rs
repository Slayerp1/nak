//! Host operating system boundary for the RealtimeKit daemon of a Linux desktop.
//! Asks rtkit over the system D-Bus to lower the nice of one thread and turns every failure of the bus into an error.
#![forbid(unsafe_code)]

use std::env;
use std::io::{self, Read, Write};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::time::Duration;

const SYSTEM_BUS_VARIABLE: &str = "DBUS_SYSTEM_BUS_ADDRESS";
const SYSTEM_BUS_SOCKET: &str = "/var/run/dbus/system_bus_socket";
const UNIX_PATH_PREFIX: &str = "unix:path=";
const SOCKET_TIMEOUT: Duration = Duration::from_secs(2);
const MAX_AUTH_LINE_BYTES: usize = 512;
const MAX_MESSAGE_BYTES: usize = 64 * 1024;
const MAX_MESSAGES_READ: usize = 32;
const FIXED_HEADER_BYTES: usize = 16;
const LITTLE_ENDIAN: u8 = b'l';
const BIG_ENDIAN: u8 = b'B';
const PROTOCOL_VERSION: u8 = 1;
const METHOD_CALL: u8 = 1;
const METHOD_RETURN: u8 = 2;
const ERROR: u8 = 3;
const FIELD_PATH: u8 = 1;
const FIELD_INTERFACE: u8 = 2;
const FIELD_MEMBER: u8 = 3;
const FIELD_ERROR_NAME: u8 = 4;
const FIELD_REPLY_SERIAL: u8 = 5;
const FIELD_DESTINATION: u8 = 6;
const FIELD_SIGNATURE: u8 = 8;
const HELLO_SERIAL: u32 = 1;
const CALL_SERIAL: u32 = 2;
const BUS_NAME: &str = "org.freedesktop.DBus";
const BUS_PATH: &str = "/org/freedesktop/DBus";
const RTKIT_NAME: &str = "org.freedesktop.RealtimeKit1";
const RTKIT_PATH: &str = "/org/freedesktop/RealtimeKit1";

pub fn find_system_bus() -> Option<PathBuf> {
    let Some(address) = env::var_os(SYSTEM_BUS_VARIABLE) else {
        return Some(PathBuf::from(SYSTEM_BUS_SOCKET));
    };
    let first = address.to_str()?.split(';').next()?;
    let path = first.strip_prefix(UNIX_PATH_PREFIX)?.split(',').next()?;
    Some(PathBuf::from(path))
}

// @INVARIANT The bus path comes from the caller, because the Vulkan worker can remove a variable while this thread runs
pub fn raise_thread(bus_path: &Path, uid: u32, tid: u64, nice: i32) -> io::Result<()> {
    let mut bus = UnixStream::connect(bus_path)?;
    bus.set_read_timeout(Some(SOCKET_TIMEOUT))?;
    bus.set_write_timeout(Some(SOCKET_TIMEOUT))?;
    authenticate(&mut bus, uid)?;
    let mut body = tid.to_le_bytes().to_vec();
    body.extend(nice.to_le_bytes());
    let mut calls = build_call(HELLO_SERIAL, BUS_NAME, BUS_PATH, BUS_NAME, "Hello", "", &[]);
    calls.extend(build_call(
        CALL_SERIAL,
        RTKIT_NAME,
        RTKIT_PATH,
        RTKIT_NAME,
        "MakeThreadHighPriority",
        "ti",
        &body,
    ));
    bus.write_all(&calls)?;
    for _ in 0..MAX_MESSAGES_READ {
        let header = parse_header(&read_message(&mut bus)?)?;
        match (header.kind, header.reply_serial) {
            (METHOD_RETURN, Some(CALL_SERIAL)) => return Ok(()),
            (ERROR, Some(HELLO_SERIAL | CALL_SERIAL)) => {
                return Err(io::Error::other(header.error_name.unwrap_or_default()));
            }
            _ => {}
        }
    }
    Err(create_data_error("no reply from rtkit"))
}

struct Header {
    kind: u8,
    reply_serial: Option<u32>,
    error_name: Option<String>,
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

fn build_call(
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

fn write_text_field(fields: &mut Vec<u8>, code: u8, kind: u8, text: &str) {
    pad_to(fields, 8);
    fields.extend([code, 1, kind, 0]);
    fields.extend((text.len() as u32).to_le_bytes());
    fields.extend(text.as_bytes());
    fields.push(0);
}

fn pad_to(bytes: &mut Vec<u8>, alignment: usize) {
    bytes.resize(bytes.len().next_multiple_of(alignment), 0);
}

fn read_message(bus: &mut impl Read) -> io::Result<Vec<u8>> {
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

fn parse_header(message: &[u8]) -> io::Result<Header> {
    if message.get(3) != Some(&PROTOCOL_VERSION) {
        return Err(create_data_error("a message of another protocol version"));
    }
    let mut header = Header {
        kind: read_byte(message, 1)?,
        reply_serial: None,
        error_name: None,
    };
    let end = FIXED_HEADER_BYTES.saturating_add(read_u32(message, 12)? as usize);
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
                if code == FIELD_ERROR_NAME {
                    header.error_name = Some(String::from_utf8_lossy(text).into_owned());
                }
                next
            }
            b"g" => read_signature(message, value_at)?.1,
            _ => return Err(create_data_error("a header field of an unknown type")),
        };
    }
    Ok(header)
}

fn read_byte(message: &[u8], offset: usize) -> io::Result<u8> {
    message
        .get(offset)
        .copied()
        .ok_or_else(|| create_data_error("a message cut short"))
}

fn read_u32(message: &[u8], offset: usize) -> io::Result<u32> {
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

fn read_signature(message: &[u8], offset: usize) -> io::Result<(&[u8], usize)> {
    let len = read_byte(message, offset)? as usize;
    let start = offset.saturating_add(1);
    let end = start.saturating_add(len);
    let signature = message
        .get(start..end)
        .ok_or_else(|| create_data_error("a signature cut short"))?;
    Ok((signature, end.saturating_add(1)))
}

fn read_text(message: &[u8], offset: usize) -> io::Result<(&[u8], usize)> {
    let start = align(offset, 4)?;
    let len = read_u32(message, start)? as usize;
    let text_start = start.saturating_add(4);
    let text_end = text_start.saturating_add(len);
    let text = message
        .get(text_start..text_end)
        .ok_or_else(|| create_data_error("a string cut short"))?;
    Ok((text, text_end.saturating_add(1)))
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
    use std::fs;
    use std::os::unix::fs::MetadataExt;
    use std::thread;

    use super::*;

    const RAISED_NICE: i32 = -5;
    const BELOW_RTKIT_FLOOR: i32 = -20;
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
        assert_eq!(granted.reply_serial, Some(CALL_SERIAL));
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
    }

    // Catches a call that rtkit reads wrong, through the nice the kernel reports for the thread afterwards,
    // and a refusal of rtkit that comes back as success.
    #[test]
    #[ignore = "needs rtkit on the system bus"]
    fn rtkit_lowers_the_nice_of_a_thread_and_refuses_one_below_its_floor() {
        thread::spawn(|| {
            let bus = find_system_bus().expect("a system bus address");
            let uid = fs::metadata("/proc/self")
                .expect("the process folder")
                .uid();
            let tid = read_thread_id();
            raise_thread(&bus, uid, tid, RAISED_NICE).expect("rtkit raises the thread");
            assert_eq!(read_thread_nice(), RAISED_NICE);
            let refused = raise_thread(&bus, uid, tid, BELOW_RTKIT_FLOOR)
                .expect_err("rtkit refuses a nice below its floor");
            assert!(!refused.to_string().is_empty());
        })
        .join()
        .expect("the raised thread finishes");
    }

    fn read_thread_id() -> u64 {
        let link = fs::read_link("/proc/thread-self").expect("the thread folder");
        let tid = link.file_name().and_then(|name| name.to_str());
        tid.and_then(|tid| tid.parse().ok())
            .expect("a numeric thread id")
    }

    fn read_thread_nice() -> i32 {
        let stat = fs::read_to_string("/proc/thread-self/stat").expect("the thread stat");
        let fields = stat.rsplit(')').next().expect("the fields after the name");
        let nice = fields.split_whitespace().nth(16).expect("the nice field");
        nice.parse().expect("a numeric nice")
    }
}
