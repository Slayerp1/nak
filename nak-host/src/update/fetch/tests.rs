use std::io::Cursor;
use std::net::Ipv4Addr;
use std::rc::Rc;

use miniz_oxide::deflate::compress_to_vec_zlib;

use super::*;

const BINARY: &[u8] = b"the bytes of a nak binary, the bytes of a nak binary";
const RECORD_BYTES: u64 = 16 * 1024;
const PADDED_LINE_BYTES: usize = 1021;
const VERSION: ReleaseVersion = ReleaseVersion {
    major: 0,
    minor: 1,
    patch: 0,
};

/// A socket from memory that hands out `chunk` bytes per read and moves the clock of the test by `step`.
#[rustfmt::skip]
struct TrickleSocket {
    bytes        : Cursor<Vec<u8>>,
    chunk        : usize,
    step         : Duration,
    now          : Rc<Cell<Instant>>,
    last_timeout : Rc<Cell<Duration>>,
}

impl Read for TrickleSocket {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.now.set(self.now.get() + self.step);
        let count = buf.len().min(self.chunk);
        self.bytes.read(&mut buf[..count])
    }
}

impl Write for TrickleSocket {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

impl TimedSocket for TrickleSocket {
    fn set_timeouts(&self, timeout: Duration) -> io::Result<()> {
        self.last_timeout.set(timeout);
        Ok(())
    }
}

/// A layer that returns plaintext only per whole record, as TLS does.
struct WholeRecords<R> {
    inner: R,
    record: Cursor<Vec<u8>>,
}

impl<R: Read> Read for WholeRecords<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.record.position() == self.record.get_ref().len() as u64 {
            let mut record = Vec::new();
            (&mut self.inner).take(RECORD_BYTES).read_to_end(&mut record)?;
            self.record = Cursor::new(record);
        }
        self.record.read(buf)
    }
}

fn build_target(zlib: &[u8], inflated_bytes: usize) -> UpdateTarget<'static> {
    UpdateTarget {
        triple: "x86_64-pc-windows-msvc",
        sha256: Sha256::digest(zlib).into(),
        inflated_bytes: inflated_bytes as u32,
        compressed_bytes: zlib.len() as u32,
    }
}

fn build_clock(now: &Rc<Cell<Instant>>) -> Box<dyn Fn() -> Instant> {
    let now = Rc::clone(now);
    Box::new(move || now.get())
}

fn build_ticking_clock(now: &Rc<Cell<Instant>>, tick: Duration) -> Box<dyn Fn() -> Instant> {
    let now = Rc::clone(now);
    Box::new(move || {
        now.set(now.get() + tick);
        now.get()
    })
}

fn build_trickle(bytes: Vec<u8>, chunk: usize, step: Duration, now: &Rc<Cell<Instant>>) -> TrickleSocket {
    TrickleSocket {
        bytes: Cursor::new(bytes),
        chunk,
        step,
        now: Rc::clone(now),
        last_timeout: Rc::new(Cell::new(Duration::ZERO)),
    }
}

fn run_fetch(responses: &[&[u8]]) -> (Result<Vec<u8>, FetchError>, Vec<String>) {
    let mut hops = Vec::new();
    let mut responses = responses.iter();
    let result = fetch_manifest(
        |url, _| {
            hops.push(url.to_string());
            Ok(Cursor::new(responses.next().copied().unwrap_or_default()))
        },
        MANIFEST_URL,
    );
    (result, hops)
}

#[test]
fn a_wrong_sha256_or_size_fails_before_the_inflate() {
    let zlib = compress_to_vec_zlib(BINARY, 6);
    assert_eq!(
        check_download(&zlib, &build_target(&zlib, BINARY.len())).unwrap(),
        BINARY
    );
    let not_zlib = vec![0xFF; zlib.len()];
    let signed_for_other = build_target(&zlib, BINARY.len());
    assert!(matches!(
        check_download(&not_zlib, &signed_for_other),
        Err(FetchError::WrongHash)
    ));
    let longer = [zlib.as_slice(), &[0]].concat();
    assert!(matches!(
        check_download(&longer, &signed_for_other),
        Err(FetchError::WrongSize)
    ));
}

#[test]
fn the_inflate_holds_to_the_signed_size_and_one_zlib_stream() {
    let zlib = compress_to_vec_zlib(BINARY, 6);
    let check = |zlib: &[u8], size: usize| check_download(zlib, &build_target(zlib, size));
    assert!(matches!(
        check(&zlib, BINARY.len() - 1),
        Err(FetchError::InflatesPastSize)
    ));
    assert!(matches!(
        check(&zlib, BINARY.len() + 1),
        Err(FetchError::InflatesShortOfSize)
    ));
    let trailing = [zlib.as_slice(), &[0]].concat();
    assert!(matches!(
        check(&trailing, BINARY.len()),
        Err(FetchError::BytesAfterStream)
    ));
    let cut = zlib.get(..zlib.len() - 4).unwrap();
    assert!(matches!(check(cut, BINARY.len()), Err(FetchError::NotZlib)));
    let changelog = "## v0.1.0 (2026-12-08)\n";
    assert_eq!(
        inflate_changelog(&compress_to_vec_zlib(changelog.as_bytes(), 6)).unwrap(),
        changelog
    );
    let past_limit = compress_to_vec_zlib(&vec![b'-'; MAX_CHANGELOG_BYTES + 1], 6);
    assert!(matches!(
        inflate_changelog(&past_limit),
        Err(FetchError::InflatesPastSize)
    ));
}

#[test]
fn the_fetch_follows_the_redirects_of_github_to_https_only() {
    let first =
        b"HTTP/1.1 302 Found\r\nLocation: https://github.com/nak-labs/nak/releases/download/v0.1.0/update-v1\r\n\
                  Content-Length: 0\r\n\r\n";
    let second = b"HTTP/1.1 302 Found\r\nLocation: https://release-assets.githubusercontent.com/a?sig=b%2Fc\r\n\
                   Content-Length: 0\r\n\r\n";
    let asset = b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nNAKU";
    let (result, hops) = run_fetch(&[first, second, asset]);
    assert_eq!(result.unwrap(), b"NAKU");
    assert_eq!(
        hops,
        [
            MANIFEST_URL,
            "https://github.com/nak-labs/nak/releases/download/v0.1.0/update-v1",
            "https://release-assets.githubusercontent.com/a?sig=b%2Fc",
        ]
    );
    let insecure = b"HTTP/1.1 302 Found\r\nLocation: http://github.com/a\r\n\r\n";
    let (result, _) = run_fetch(&[insecure]);
    assert!(matches!(result, Err(FetchError::Http(HttpError::InsecureLocation))));
    let again: &[u8] = b"HTTP/1.1 307 Temporary Redirect\r\nLocation: /again\r\n\r\n";
    let (result, hops) = run_fetch(&[again; MAX_REDIRECTS + 2]);
    assert!(matches!(result, Err(FetchError::TooManyRedirects)));
    assert_eq!(hops.len(), MAX_REDIRECTS + 1);
    let missing = b"HTTP/1.1 404 Not Found\r\nContent-Length: 9\r\n\r\nNot Found";
    let (result, _) = run_fetch(&[missing]);
    assert!(matches!(result, Err(FetchError::Status(404))));
}

#[test]
fn a_trickle_under_a_tls_record_ends_at_the_deadline_of_the_check() {
    let now = Rc::new(Cell::new(Instant::now()));
    let start = now.get();
    let pacer = Pacer::for_check(build_clock(&now));
    let response = [
        b"HTTP/1.1 200 OK\r\nContent-Length: 500\r\n\r\n".as_slice(),
        &[b'x'; 500],
    ]
    .concat();
    let trickle = build_trickle(response, 1, Duration::from_secs(1), &now);
    let last_timeout = Rc::clone(&trickle.last_timeout);
    let mut trickle = Some(trickle);
    let result = fetch_manifest(
        |_, _| {
            let socket = trickle.take().unwrap();
            Ok(WholeRecords {
                inner: PacedSocket::new(socket, &pacer),
                record: Cursor::new(Vec::new()),
            })
        },
        MANIFEST_URL,
    );
    assert!(matches!(result, Err(FetchError::Timeout)), "{result:?}");
    assert_eq!(now.get() - start, CHECK_DEADLINE);
    assert_eq!(last_timeout.get(), Duration::from_secs(1));
}

#[test]
fn a_download_stalls_on_a_trickle_and_passes_a_slow_setup_of_three_hops() {
    let zlib = compress_to_vec_zlib(&vec![7; 300_000], 1);
    let target = build_target(&zlib, 300_000);
    let asset = [
        format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n", zlib.len()).as_bytes(),
        &zlib,
    ]
    .concat();
    let hops = [
        b"HTTP/1.1 302 Found\r\nLocation: /second\r\nContent-Length: 0\r\n\r\n".to_vec(),
        b"HTTP/1.1 302 Found\r\nLocation: https://assets.example/third\r\nContent-Length: 0\r\n\r\n".to_vec(),
        asset.clone(),
    ];
    let now = Rc::new(Cell::new(Instant::now()));
    let pacer = Pacer::for_download(build_clock(&now));
    let mut hops = hops.into_iter();
    let result = download_target(
        |_, _| {
            now.set(now.get() + Duration::from_secs(20));
            let socket = build_trickle(hops.next().unwrap(), usize::MAX, Duration::ZERO, &now);
            Ok(PacedSocket::new(socket, &pacer))
        },
        RELEASE_DOWNLOAD_URL,
        VERSION,
        &target,
    );
    assert_eq!(result.unwrap().len(), 300_000);
    let pacer = Pacer::for_download(build_clock(&now));
    let mut trickle = Some(build_trickle(asset, 1, Duration::from_secs(1), &now));
    let result = download_target(
        |_, _| Ok(PacedSocket::new(trickle.take().unwrap(), &pacer)),
        RELEASE_DOWNLOAD_URL,
        VERSION,
        &target,
    );
    assert!(matches!(result, Err(FetchError::Stalled)), "{result:?}");
}

#[test]
fn a_check_past_its_deadline_tries_no_further_address() {
    let now = Rc::new(Cell::new(Instant::now()));
    let pacer = Pacer::for_check(build_clock(&now));
    now.set(now.get() + CHECK_DEADLINE);
    let result = connect_first(&[IpAddr::V4(Ipv4Addr::LOCALHOST)], 0, &pacer);
    assert!(matches!(result, Err(FetchError::Timeout)), "{result:?}");
}

#[test]
fn the_timeout_of_a_socket_call_is_above_zero_until_the_deadline_refuses() {
    for tick in 1..=10 {
        let now = Rc::new(Cell::new(Instant::now()));
        let pacer = Pacer::for_check(build_ticking_clock(&now, Duration::from_secs(tick)));
        let timeouts: Vec<_> = (0..100).map_while(|_| pacer.find_timeout(IO_TIMEOUT).ok()).collect();
        assert!(
            timeouts.iter().all(|timeout| !timeout.is_zero()),
            "tick {tick}: {timeouts:?}"
        );
        assert!(matches!(pacer.find_timeout(IO_TIMEOUT), Err(PaceRefusal::Timeout)));
    }
}

#[test]
fn a_hop_after_a_slow_hop_connects_inside_its_own_stall_window() {
    let now = Rc::new(Cell::new(Instant::now()));
    let pacer = Pacer::for_download(build_ticking_clock(&now, Duration::from_secs(10)));
    pacer.record(1024).unwrap();
    let dead = [IpAddr::V4(Ipv4Addr::LOCALHOST); 4];
    pacer.start_window();
    let result = connect_first(&dead[..2], 0, &pacer);
    assert!(matches!(result, Err(FetchError::Connect(_))), "{result:?}");
    pacer.start_window();
    let result = connect_first(&dead, 0, &pacer);
    assert!(matches!(result, Err(FetchError::Stalled)), "{result:?}");
}

#[test]
fn a_redirect_to_a_private_address_or_localhost_resolves_to_no_address() {
    let base = HttpsUrl::parse(MANIFEST_URL).unwrap();
    let private = [
        "127.0.0.1",
        "10.0.0.1",
        "100.64.0.1",
        "[::ffff:127.0.0.1]",
        "[::127.0.0.1]",
        "[64:ff9b::7f00:1]",
        "[fd00::1]",
        "localhost",
    ];
    for host in private {
        let location = format!("https://{host}/a");
        let resolved = (base.join(location.as_bytes()))
            .map_err(FetchError::from)
            .and_then(|url| resolve_public_addresses(url.host()));
        assert!(resolved.is_err(), "{host} resolves to {resolved:?}");
    }
    let public = base.join(b"https://8.8.8.8/a").unwrap();
    let addresses = resolve_public_addresses(public.host()).unwrap();
    assert_eq!(addresses, [IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))]);
}

#[test]
fn a_tls_error_inside_an_io_error_reads_as_a_tls_error() {
    let error = io::Error::new(io::ErrorKind::InvalidData, rustls::Error::DecryptError);
    assert!(matches!(
        map_io_error(error),
        FetchError::Tls(rustls::Error::DecryptError)
    ));
}

// Catches a certificate for another host whose names, a list the server chose, reach the error line of the updates page
#[test]
fn a_certificate_for_another_name_reads_as_a_fixed_text_without_its_names() {
    let names: Vec<String> = (0..200).map(|index| format!("host-{index}.attacker.example")).collect();
    let mismatch = rustls::Error::InvalidCertificate(CertificateError::NotValidForNameContext {
        expected: ServerName::try_from("github.com").unwrap(),
        presented: names,
    });
    let text = FetchError::Tls(mismatch).to_string();
    assert_eq!(text, "TLS error: server certificate is not valid for this host");
    assert!(!text.contains("attacker"), "{text}");
}

// Catches framing that pulls many times the signed size past the reader before the sha256 runs, a real 4.48 MB
// nak-*.zlib becoming about 4.6 GB on the wire, with each size line padded by the spaces httparse takes after its digits
#[test]
fn padded_chunk_size_lines_fail_at_the_total_of_the_extensions() {
    let binary: Vec<u8> = (0..4096_u32)
        .map(|index| (index.wrapping_mul(2_654_435_761) >> 13) as u8)
        .collect();
    let zlib = compress_to_vec_zlib(&binary, 1);
    let target = build_target(&zlib, binary.len());
    let mut response = b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
    let padding = vec![b' '; PADDED_LINE_BYTES - 3];
    for &byte in &zlib {
        response.push(b'1');
        response.extend_from_slice(&padding);
        response.extend_from_slice(b"\r\n");
        response.push(byte);
        response.extend_from_slice(b"\r\n");
    }
    response.extend_from_slice(b"0\r\n\r\n");
    let mut wire = Some(response);
    let result = download_target(
        |_, _| Ok(Cursor::new(wire.take().unwrap())),
        RELEASE_DOWNLOAD_URL,
        VERSION,
        &target,
    );
    assert!(
        matches!(result, Err(FetchError::Http(HttpError::ExtensionsTooLarge))),
        "{:?}",
        result.map(|bytes| bytes.len())
    );
}

// Catches a 200 without a length that the network cuts, which read as a whole body of the wrong size, a file that
// differs from its signed target, and kept Install off for that release
#[test]
fn a_cut_close_delimited_download_is_a_failure_a_retry_can_pass() {
    let zlib = compress_to_vec_zlib(BINARY, 6);
    let target = build_target(&zlib, BINARY.len());
    let download = |body: &[u8]| {
        let mut wire = Some([b"HTTP/1.1 200 OK\r\nConnection: close\r\n\r\n".as_slice(), body].concat());
        download_target(
            |_, _| Ok(Cursor::new(wire.take().unwrap())),
            RELEASE_DOWNLOAD_URL,
            VERSION,
            &target,
        )
    };
    let error = download(&zlib[..zlib.len() / 2]).unwrap_err();
    assert!(matches!(error, FetchError::Http(HttpError::Truncated)), "{error:?}");
    assert!(!error.is_bad_download());
    assert_eq!(download(&zlib).unwrap(), BINARY);
}
