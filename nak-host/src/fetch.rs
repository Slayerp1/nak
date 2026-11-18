//! Client implementation of the `nak` TCP wire protocol and `RemoteAddress` link parser.
//! Fetches remote images and symbol tables on background threads under connect, read, and total deadlines, enforces wire version and payload size bounds before buffering untrusted bytes, and wakes the event loop with ticketed results.
#![forbid(unsafe_code)]

use std::fmt;
use std::io::{ErrorKind, Read, Write};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs};
use std::sync::mpsc::Sender;
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use winit::event_loop::EventLoopProxy;

use crate::sandbox::NakVerifyError;
use crate::view::calculate_elapsed_us;
use nak_abi::{
    MAX_IMAGE_BYTES, MAX_SYM_BYTES, MAX_WIRE_NAME_SIZE, NAK_DEFAULT_PORT, NAK_FILE_SUFFIX,
    NAK_MAGIC, NAK_WIRE_VERSION, SYM_FILE_SUFFIX, WIRE_STATUS_NOT_FOUND, WIRE_STATUS_OK,
    WIRE_STATUS_UNSUPPORTED_VERSION, WireRequest, WireResponse,
};

const NAK_SCHEME: &str = "nak://";
const CONNECT_TIMEOUT: Duration = Duration::from_secs(3);
const READ_TIMEOUT: Duration = Duration::from_secs(5);
const TOTAL_DEADLINE: Duration = Duration::from_secs(30);
const KEY_BYTES: usize = 32;
const KEY_HEX_DIGITS: usize = 2 * KEY_BYTES;
const RESPONSE_BYTES: usize = size_of::<WireResponse>();

pub type WakeProxy = Arc<Mutex<Option<EventLoopProxy<()>>>>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteAddress {
    host: String,
    port: u16,
    name: String,
    key: Option<[u8; KEY_BYTES]>,
}

impl RemoteAddress {
    pub fn parse(text: &str) -> Result<Self, String> {
        let rest =
            strip_scheme(text).ok_or_else(|| format!("{text} does not start with {NAK_SCHEME}"))?;
        let Some((authority, path)) = rest.split_once('/') else {
            return Err(format!("{text} names no file after the host"));
        };
        let (name, key) = match path.split_once('#') {
            Some((name, key)) => (name, Some(parse_key(key)?)),
            None => (path, None),
        };
        if name.is_empty() {
            return Err(format!("{text} names no file after the host"));
        }
        if name.len() > usize::from(MAX_WIRE_NAME_SIZE) {
            return Err(format!(
                "the file name in {text} is over {MAX_WIRE_NAME_SIZE} bytes"
            ));
        }
        let (host, port) = match authority.strip_prefix('[') {
            Some(bracketed) => {
                let Some((host, after)) = bracketed.split_once(']') else {
                    return Err(format!(
                        "{text} opens a [ around the host and never closes it"
                    ));
                };
                let port = match after {
                    "" => None,
                    _ => Some(
                        after
                            .strip_prefix(':')
                            .ok_or_else(|| format!("{text} has {after} after the host"))?,
                    ),
                };
                (host, port)
            }
            None => match authority.split_once(':') {
                Some((host, port)) => (host, Some(port)),
                None => (authority, None),
            },
        };
        if host.is_empty() {
            return Err(format!("{text} names no host"));
        }
        let port = match port {
            None => NAK_DEFAULT_PORT,
            Some(port) => port
                .parse()
                .ok()
                .filter(|&port| port != 0)
                .ok_or_else(|| format!("{port} in {text} is no port"))?,
        };
        Ok(Self {
            host: host.to_owned(),
            port,
            name: name.to_owned(),
            key,
        })
    }

    pub fn get_name(&self) -> &str {
        &self.name
    }

    pub fn get_key(&self) -> Option<&[u8; KEY_BYTES]> {
        self.key.as_ref()
    }

    pub fn format_without_key(&self) -> String {
        let mut text = String::new();
        self.write_location(&mut text).expect("writing to a String");
        text
    }

    fn write_location(&self, out: &mut impl fmt::Write) -> fmt::Result {
        out.write_str(NAK_SCHEME)?;
        if self.host.contains(':') {
            write!(out, "[{}]", self.host)?;
        } else {
            out.write_str(&self.host)?;
        }
        if self.port != NAK_DEFAULT_PORT {
            write!(out, ":{}", self.port)?;
        }
        write!(out, "/{}", self.name)
    }
}

impl fmt::Display for RemoteAddress {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.write_location(f)?;
        if let Some(key) = &self.key {
            f.write_str("#")?;
            for byte in key {
                write!(f, "{byte:02x}")?;
            }
        }
        Ok(())
    }
}

#[derive(Copy, Clone, Debug)]
pub struct LoadTimings {
    pub connect_us: f64,
    pub first_byte_us: f64,
    pub total_us: f64,
}

#[derive(Debug)]
pub struct FetchedBody {
    pub body: Vec<u8>,
    pub timings: LoadTimings,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LoadError {
    File(String),
    TooLarge(u64),
    Resolve(String),
    Connect(String),
    Io(String),
    TimedOut,
    Truncated,
    BadMagic,
    NotFound,
    UnsupportedVersion(u16),
    UnknownStatus(u16),
    Verify(NakVerifyError),
    KeyMismatch,
    Sandbox(String),
}

impl fmt::Display for LoadError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::File(error) => write!(f, "cannot read the file: {error}"),
            Self::TooLarge(size) => write!(
                f,
                "the image is {size} bytes and the largest valid image is {MAX_IMAGE_BYTES} bytes"
            ),
            Self::Resolve(error) => write!(f, "cannot resolve the host: {error}"),
            Self::Connect(error) => write!(f, "cannot connect to the server: {error}"),
            Self::Io(error) => write!(f, "the connection failed: {error}"),
            Self::TimedOut => f.write_str("the server did not send the image in time"),
            Self::Truncated => {
                f.write_str("the server closed the connection before the whole image arrived")
            }
            Self::BadMagic => f.write_str("the server does not speak nak://"),
            Self::NotFound => f.write_str("the server has no image of that name"),
            Self::UnsupportedVersion(version) => write!(
                f,
                "the server speaks wire version {version} and this client speaks {NAK_WIRE_VERSION}"
            ),
            Self::UnknownStatus(status) => {
                write!(f, "the server answered with the unknown status {status}")
            }
            Self::Verify(error) => write!(f, "the image fails verification with {error:?}"),
            Self::KeyMismatch => {
                f.write_str("the image is signed by another key than the one in the link")
            }
            Self::Sandbox(error) => write!(f, "cannot reserve the guest sandbox: {error}"),
        }
    }
}

pub struct LoadResult {
    pub ticket: u64,
    pub payload: LoadPayload,
}

pub enum LoadPayload {
    Image(Result<FetchedBody, LoadError>),
    Symbol(Option<Vec<u8>>),
}

pub fn is_nak_address(text: &str) -> bool {
    strip_scheme(text).is_some()
}

pub fn spawn_fetch(
    remote: RemoteAddress,
    ticket: u64,
    load_sender: Sender<LoadResult>,
    wake: WakeProxy,
) {
    spawn_load(ticket, load_sender, wake, move || {
        LoadPayload::Image(fetch_body(
            &remote,
            &remote.name,
            MAX_IMAGE_BYTES,
            CONNECT_TIMEOUT,
            READ_TIMEOUT,
            TOTAL_DEADLINE,
        ))
    });
}

pub fn spawn_symbol_fetch(
    remote: RemoteAddress,
    ticket: u64,
    load_sender: Sender<LoadResult>,
    wake: WakeProxy,
) {
    spawn_load(ticket, load_sender, wake, move || {
        LoadPayload::Symbol(fetch_symbol_table(&remote))
    });
}

fn spawn_load(
    ticket: u64,
    load_sender: Sender<LoadResult>,
    wake: WakeProxy,
    load: impl FnOnce() -> LoadPayload + Send + 'static,
) {
    thread::spawn(move || {
        let payload = load();
        let _ = load_sender.send(LoadResult { ticket, payload });
        if let Some(proxy) = &*wake.lock().unwrap_or_else(PoisonError::into_inner) {
            let _ = proxy.send_event(());
        }
    });
}

fn fetch_symbol_table(remote: &RemoteAddress) -> Option<Vec<u8>> {
    let stem = remote
        .name
        .strip_suffix(NAK_FILE_SUFFIX)
        .unwrap_or(&remote.name);
    let name = format!("{stem}{SYM_FILE_SUFFIX}");
    if name.len() > usize::from(MAX_WIRE_NAME_SIZE) {
        return None;
    }
    let fetched = fetch_body(
        remote,
        &name,
        MAX_SYM_BYTES,
        CONNECT_TIMEOUT,
        READ_TIMEOUT,
        TOTAL_DEADLINE,
    );
    fetched.ok().map(|fetched| fetched.body)
}

fn fetch_body(
    remote: &RemoteAddress,
    name: &str,
    max_body_bytes: u64,
    connect_timeout: Duration,
    read_timeout: Duration,
    total_deadline: Duration,
) -> Result<FetchedBody, LoadError> {
    let started = Instant::now();
    let deadline = started + total_deadline;
    let mut addrs: Vec<SocketAddr> = (remote.host.as_str(), remote.port)
        .to_socket_addrs()
        .map_err(|error| LoadError::Resolve(error.to_string()))?
        .collect();
    addrs.sort_by_key(SocketAddr::is_ipv6);
    let mut stream = connect_any(&addrs, connect_timeout, deadline)?;
    let connect_us = calculate_elapsed_us(started);
    stream
        .set_nodelay(true)
        .and_then(|()| stream.set_write_timeout(Some(read_timeout)))
        .map_err(|error| LoadError::Io(error.to_string()))?;
    let request = WireRequest {
        magic: NAK_MAGIC,
        version: NAK_WIRE_VERSION,
        name_size: name.len() as u16,
    };
    stream
        .write_all(&[bytemuck::bytes_of(&request), name.as_bytes()].concat())
        .map_err(|error| LoadError::Io(error.to_string()))?;
    let mut header = [0u8; RESPONSE_BYTES];
    read_exact_until(&mut stream, &mut header[..1], read_timeout, deadline)?;
    let first_byte_us = calculate_elapsed_us(started);
    read_exact_until(&mut stream, &mut header[1..], read_timeout, deadline)?;
    let response: WireResponse = bytemuck::pod_read_unaligned(&header);
    check_response(&response, max_body_bytes)?;
    let mut body = vec![0; response.body_size as usize];
    read_exact_until(&mut stream, &mut body, read_timeout, deadline)?;
    Ok(FetchedBody {
        body,
        timings: LoadTimings {
            connect_us,
            first_byte_us,
            total_us: calculate_elapsed_us(started),
        },
    })
}

fn strip_scheme(text: &str) -> Option<&str> {
    text.get(..NAK_SCHEME.len())
        .filter(|scheme| scheme.eq_ignore_ascii_case(NAK_SCHEME))
        .map(|_| &text[NAK_SCHEME.len()..])
}

fn parse_key(text: &str) -> Result<[u8; KEY_BYTES], String> {
    if text.len() != KEY_HEX_DIGITS || !text.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return Err(format!(
            "the key after # is {KEY_HEX_DIGITS} hex digits and {text} is not"
        ));
    }
    let mut key = [0; KEY_BYTES];
    for (index, byte) in key.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&text[2 * index..2 * index + 2], 16)
            .expect("two checked hex digits");
    }
    Ok(key)
}

fn connect_any(
    addrs: &[SocketAddr],
    connect_timeout: Duration,
    deadline: Instant,
) -> Result<TcpStream, LoadError> {
    let mut last_error = None;
    for addr in addrs {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(LoadError::TimedOut);
        }
        match TcpStream::connect_timeout(addr, connect_timeout.min(remaining)) {
            Ok(stream) => return Ok(stream),
            Err(error) => last_error = Some(error),
        }
    }
    Err(match last_error {
        Some(error) => LoadError::Connect(error.to_string()),
        None => LoadError::Resolve("the host resolves to no address".to_owned()),
    })
}

fn check_response(response: &WireResponse, max_body_bytes: u64) -> Result<(), LoadError> {
    if response.magic != NAK_MAGIC {
        return Err(LoadError::BadMagic);
    }
    match response.status {
        WIRE_STATUS_OK if response.version != NAK_WIRE_VERSION => {
            return Err(LoadError::UnsupportedVersion(response.version));
        }
        WIRE_STATUS_OK => {}
        WIRE_STATUS_NOT_FOUND => return Err(LoadError::NotFound),
        WIRE_STATUS_UNSUPPORTED_VERSION => {
            return Err(LoadError::UnsupportedVersion(response.version));
        }
        status => return Err(LoadError::UnknownStatus(status)),
    }
    let body_size = u64::from(response.body_size);
    if body_size > max_body_bytes {
        return Err(LoadError::TooLarge(body_size));
    }
    Ok(())
}

fn read_exact_until(
    stream: &mut TcpStream,
    buffer: &mut [u8],
    read_timeout: Duration,
    deadline: Instant,
) -> Result<(), LoadError> {
    let mut filled = 0;
    while filled < buffer.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(LoadError::TimedOut);
        }
        stream
            .set_read_timeout(Some(read_timeout.min(remaining)))
            .map_err(|error| LoadError::Io(error.to_string()))?;
        match stream.read(&mut buffer[filled..]) {
            Ok(0) => return Err(LoadError::Truncated),
            Ok(size) => filled += size,
            Err(error) if error.kind() == ErrorKind::Interrupted => {}
            Err(error) if matches!(error.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                return Err(LoadError::TimedOut);
            }
            Err(error) => return Err(LoadError::Io(error.to_string())),
        }
    }
    Ok(())
}

#[cfg(test)]
pub(crate) mod tests {
    use std::net::TcpListener;

    use super::*;

    const TEST_CONNECT_TIMEOUT: Duration = Duration::from_secs(1);
    const TEST_READ_TIMEOUT: Duration = Duration::from_millis(200);
    const TEST_DEADLINE: Duration = Duration::from_secs(2);
    const HOLD_OPEN: Duration = Duration::from_secs(2);
    const DRIBBLE_PAUSE: Duration = Duration::from_millis(150);
    const SERVED_NAME: &str = "hello.nak";

    #[test]
    fn a_hostile_server_fails_the_fetch_with_the_error_of_its_reply() {
        let expect = |reply: Vec<u8>, holds_open: bool, expected: LoadError| {
            let addr = serve_reply(reply, holds_open);
            assert_eq!(fetch_from(addr, None).err(), Some(expected));
        };
        expect(
            build_header(*b"HTTP", NAK_WIRE_VERSION, WIRE_STATUS_OK, 0),
            true,
            LoadError::BadMagic,
        );
        let future = NAK_WIRE_VERSION + 1;
        expect(
            build_header(NAK_MAGIC, future, WIRE_STATUS_OK, 0),
            true,
            LoadError::UnsupportedVersion(future),
        );
        expect(
            build_header(NAK_MAGIC, future, WIRE_STATUS_UNSUPPORTED_VERSION, 0),
            true,
            LoadError::UnsupportedVersion(future),
        );
        expect(
            build_header(NAK_MAGIC, NAK_WIRE_VERSION, WIRE_STATUS_NOT_FOUND, 0),
            true,
            LoadError::NotFound,
        );
        let oversized = MAX_IMAGE_BYTES as u32 + 1;
        expect(
            build_header(NAK_MAGIC, NAK_WIRE_VERSION, WIRE_STATUS_OK, oversized),
            true,
            LoadError::TooLarge(u64::from(oversized)),
        );
        let mut truncated = build_header(NAK_MAGIC, NAK_WIRE_VERSION, WIRE_STATUS_OK, 100);
        truncated.extend_from_slice(&[0; 10]);
        expect(truncated, false, LoadError::Truncated);
        expect(Vec::new(), true, LoadError::TimedOut);
    }

    #[test]
    fn a_server_sending_one_byte_at_a_time_runs_into_the_total_deadline() {
        let mut reply = build_header(NAK_MAGIC, NAK_WIRE_VERSION, WIRE_STATUS_OK, 100);
        reply.extend_from_slice(&[0; 100]);
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the test server");
        let addr = listener.local_addr().expect("read the test server address");
        thread::spawn(move || {
            let (mut stream, _) = listener.accept().expect("accept the client");
            for byte in reply.chunks(1) {
                if stream.write_all(byte).is_err() {
                    return;
                }
                thread::sleep(DRIBBLE_PAUSE);
            }
        });
        let started = Instant::now();
        assert_eq!(fetch_from(addr, None).err(), Some(LoadError::TimedOut));
        let elapsed = started.elapsed();
        assert!(
            elapsed >= TEST_DEADLINE - DRIBBLE_PAUSE && elapsed < TEST_DEADLINE + TEST_READ_TIMEOUT,
            "the fetch ended after {elapsed:?} with a deadline of {TEST_DEADLINE:?}"
        );
    }

    #[test]
    fn a_link_key_is_all_64_hex_digits_or_the_link_does_not_parse() {
        let plain = RemoteAddress::parse("nak://127.0.0.1/hello.nak").unwrap();
        assert_eq!((plain.port, plain.get_key()), (NAK_DEFAULT_PORT, None));
        assert_eq!(plain.to_string(), "nak://127.0.0.1/hello.nak");

        let upper = format!("NAK://[::1]:9100/hello.nak#{}", "AB".repeat(KEY_BYTES));
        let keyed = RemoteAddress::parse(&upper).unwrap();
        assert_eq!(keyed.get_key(), Some(&[0xAB; KEY_BYTES]));
        assert_eq!(
            keyed.to_string(),
            format!("nak://[::1]:9100/hello.nak#{}", "ab".repeat(KEY_BYTES))
        );

        let digits = "ab".repeat(KEY_BYTES);
        for rejected in [
            format!("nak://host/hello.nak#{}", &digits[1..]),
            format!("nak://host/hello.nak#{digits}0"),
            format!("nak://host/hello.nak#{}g", &digits[1..]),
            "nak://host/hello.nak#".to_owned(),
            "nak://host".to_owned(),
            "nak://host/".to_owned(),
            "nak:///hello.nak".to_owned(),
            "nak://host:0/hello.nak".to_owned(),
            "nak://host:65536/hello.nak".to_owned(),
            format!(
                "nak://host/{}",
                "n".repeat(usize::from(MAX_WIRE_NAME_SIZE) + 1)
            ),
        ] {
            assert!(RemoteAddress::parse(&rejected).is_err(), "{rejected}");
        }
    }

    pub(crate) fn build_header(
        magic: [u8; 4],
        version: u16,
        status: u16,
        body_size: u32,
    ) -> Vec<u8> {
        bytemuck::bytes_of(&WireResponse {
            magic,
            version,
            status,
            body_size,
        })
        .to_vec()
    }

    pub(crate) fn serve_reply(reply: Vec<u8>, holds_open: bool) -> SocketAddr {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind the test server");
        let addr = listener.local_addr().expect("read the test server address");
        thread::spawn(move || {
            for stream in listener.incoming() {
                let mut stream = stream.expect("accept the client");
                let mut request = [0u8; size_of::<WireRequest>() + SERVED_NAME.len()];
                stream.read_exact(&mut request).expect("read the request");
                stream.write_all(&reply).expect("write the reply");
                if holds_open {
                    thread::sleep(HOLD_OPEN);
                }
            }
        });
        addr
    }

    pub(crate) fn parse_link(addr: SocketAddr, key: Option<&[u8; KEY_BYTES]>) -> RemoteAddress {
        let fragment = key.map_or_else(String::new, |key| {
            key.iter()
                .fold("#".to_owned(), |text, byte| format!("{text}{byte:02x}"))
        });
        RemoteAddress::parse(&format!("nak://{addr}/{SERVED_NAME}{fragment}")).expect("a test link")
    }

    fn fetch_from(
        addr: SocketAddr,
        key: Option<&[u8; KEY_BYTES]>,
    ) -> Result<FetchedBody, LoadError> {
        let remote = parse_link(addr, key);
        fetch_body(
            &remote,
            &remote.name,
            MAX_IMAGE_BYTES,
            TEST_CONNECT_TIMEOUT,
            TEST_READ_TIMEOUT,
            TEST_DEADLINE,
        )
    }
}
