//! TCP daemon for the `nak` wire protocol.
//! Preloads and validates `.nak` images from disk at startup and serves them from memory under connection deadlines and a concurrency cap.
#![forbid(unsafe_code)]

use std::collections::HashMap;
use std::fmt::Write as _;
use std::fs::{self, File};
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use nak_abi::{
    MAX_IMAGE_BYTES, MAX_SYM_BYTES, MAX_WIRE_NAME_SIZE, NAK_FILE_SUFFIX, NAK_MAGIC,
    NAK_WIRE_VERSION, NakHeader, SYM_FILE_SUFFIX, SectionLayout, WIRE_STATUS_NOT_FOUND,
    WIRE_STATUS_OK, WIRE_STATUS_UNSUPPORTED_VERSION, WireRequest, WireResponse, strip_sym_tag,
};

pub const MAX_ACTIVE_CONNECTIONS: usize = 256;
pub const IO_TIMEOUT: Duration = Duration::from_secs(5);
const CONNECTION_STACK_BYTES: usize = 64 * 1024;
const HEADER_BYTES: usize = size_of::<NakHeader>();
const REQUEST_BYTES: usize = size_of::<WireRequest>();

pub struct Server {
    listener: TcpListener,
    catalog: Arc<Catalog>,
    max_connections: usize,
    io_timeout: Duration,
}

impl Server {
    pub fn bind(
        dir: &Path,
        addr: SocketAddr,
        max_connections: usize,
        io_timeout: Duration,
    ) -> io::Result<Self> {
        let listener = TcpListener::bind(addr).map_err(|error| {
            io::Error::new(error.kind(), format!("cannot bind {addr}: {error}"))
        })?;
        let local_addr = listener.local_addr()?;
        let catalog = load_catalog(dir, local_addr).map_err(|error| {
            io::Error::new(
                error.kind(),
                format!("cannot read {}: {error}", dir.display()),
            )
        })?;
        let plural = if catalog.images.len() == 1 { "" } else { "s" };
        println!(
            "[nakd] Listening on nak://{local_addr} ({} image{plural})",
            catalog.images.len()
        );
        Ok(Self {
            listener,
            catalog: Arc::new(catalog),
            max_connections,
            io_timeout,
        })
    }

    pub fn read_local_addr(&self) -> io::Result<SocketAddr> {
        self.listener.local_addr()
    }

    pub fn serve(self) -> ! {
        let active = Arc::new(AtomicUsize::new(0));
        loop {
            let stream = match self.listener.accept() {
                Ok((stream, _)) => stream,
                Err(error) => {
                    eprintln!("[nakd] accept failed: {error}");
                    continue;
                }
            };
            let Some(slot) = ConnectionSlot::claim(&active, self.max_connections) else {
                continue;
            };
            let deadline = Instant::now() + self.io_timeout;
            let catalog = Arc::clone(&self.catalog);
            let io_timeout = self.io_timeout;
            let spawned = thread::Builder::new()
                .stack_size(CONNECTION_STACK_BYTES)
                .spawn(move || {
                    let _slot = slot;
                    answer_request(stream, &catalog, deadline, io_timeout);
                });
            if let Err(error) = spawned {
                eprintln!("[nakd] cannot start a connection thread: {error}");
            }
        }
    }
}

struct ConnectionSlot {
    active: Arc<AtomicUsize>,
}

impl ConnectionSlot {
    fn claim(active: &Arc<AtomicUsize>, max_connections: usize) -> Option<Self> {
        let previous = active.fetch_add(1, Ordering::Relaxed);
        let slot = Self {
            active: Arc::clone(active),
        };
        (previous < max_connections).then_some(slot)
    }
}

impl Drop for ConnectionSlot {
    fn drop(&mut self) {
        self.active.fetch_sub(1, Ordering::Relaxed);
    }
}

struct Catalog {
    images: HashMap<Vec<u8>, Vec<u8>>,
    symbols: HashMap<Vec<u8>, Vec<u8>>,
}

impl Catalog {
    fn find_response(&self, name: &[u8]) -> Option<&Vec<u8>> {
        match name.strip_suffix(SYM_FILE_SUFFIX.as_bytes()) {
            Some(stem) => self.symbols.get(stem),
            None => {
                let stem = name
                    .strip_suffix(NAK_FILE_SUFFIX.as_bytes())
                    .unwrap_or(name);
                self.images.get(stem)
            }
        }
    }
}

fn load_catalog(dir: &Path, local_addr: SocketAddr) -> io::Result<Catalog> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(dir)? {
        let path = entry?.path();
        if path.is_file() && path.extension().is_some_and(|extension| extension == "nak") {
            paths.push(path);
        }
    }
    paths.sort();
    let mut catalog = Catalog {
        images: HashMap::new(),
        symbols: HashMap::new(),
    };
    for path in paths {
        let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
            println!("[nakd] Skipped {} (the name is not UTF-8)", path.display());
            continue;
        };
        let stem = name.strip_suffix(NAK_FILE_SUFFIX).unwrap_or(name);
        let loaded = if name.len() > usize::from(MAX_WIRE_NAME_SIZE) {
            Err(format!("the name is over {MAX_WIRE_NAME_SIZE} bytes"))
        } else if stem.ends_with(SYM_FILE_SUFFIX) {
            Err(format!(
                "{SYM_FILE_SUFFIX} at the end of a name is kept for symbol tables"
            ))
        } else {
            read_image(&path)
        };
        let image = match loaded {
            Ok(image) => image,
            Err(reason) => {
                println!("[nakd] Skipped {name} ({reason})");
                continue;
            }
        };
        let header: NakHeader = bytemuck::pod_read_unaligned(&image[..HEADER_BYTES]);
        println!(
            "[nakd] Loaded {name} ({} B) nak://{local_addr}/{name}#{}",
            image.len(),
            format_hex(&header.pubkey)
        );
        catalog
            .images
            .insert(stem.as_bytes().to_vec(), build_ok_response(&image));
        let sym_path = path.with_extension("sym");
        if !sym_path.is_file() {
            continue;
        }
        match read_symbol_table(&sym_path, &header.signature) {
            Ok(table) => {
                println!("[nakd] Loaded {stem}{SYM_FILE_SUFFIX} ({} B)", table.len());
                catalog
                    .symbols
                    .insert(stem.as_bytes().to_vec(), build_ok_response(&table));
            }
            Err(reason) => println!("[nakd] Skipped {stem}{SYM_FILE_SUFFIX} ({reason})"),
        }
    }
    Ok(catalog)
}

fn read_image(path: &Path) -> Result<Vec<u8>, String> {
    let size = fs::metadata(path).map_err(|error| error.to_string())?.len();
    if size > MAX_IMAGE_BYTES {
        return Err(format!(
            "{size} B and the largest valid image is {MAX_IMAGE_BYTES} B"
        ));
    }
    let image = fs::read(path).map_err(|error| error.to_string())?;
    if image.len() < HEADER_BYTES {
        return Err(format!("{} B is shorter than the header", image.len()));
    }
    let header: NakHeader = bytemuck::pod_read_unaligned(&image[..HEADER_BYTES]);
    SectionLayout::from_header(&header).map_err(|error| format!("{error:?}"))?;
    let expected = HEADER_BYTES as u64
        + u64::from(header.code_size)
        + u64::from(header.rodata_size)
        + u64::from(header.data_size);
    if image.len() as u64 != expected {
        return Err(format!(
            "{} B and the header gives {expected} B",
            image.len()
        ));
    }
    Ok(image)
}

fn read_symbol_table(path: &Path, signature: &[u8; 64]) -> Result<Vec<u8>, String> {
    let mut table = Vec::new();
    File::open(path)
        .and_then(|file| file.take(MAX_SYM_BYTES + 1).read_to_end(&mut table))
        .map_err(|error| error.to_string())?;
    if table.len() as u64 > MAX_SYM_BYTES {
        return Err(format!(
            "over the largest symbol table of {MAX_SYM_BYTES} B"
        ));
    }
    if strip_sym_tag(&table, signature).is_none() {
        return Err("the tag line is missing or belongs to another build".to_owned());
    }
    Ok(table)
}

fn build_ok_response(body: &[u8]) -> Vec<u8> {
    let header = WireResponse {
        magic: NAK_MAGIC,
        version: NAK_WIRE_VERSION,
        status: WIRE_STATUS_OK,
        body_size: body.len() as u32,
    };
    [bytemuck::bytes_of(&header), body].concat()
}

fn build_empty_response(status: u16) -> WireResponse {
    WireResponse {
        magic: NAK_MAGIC,
        version: NAK_WIRE_VERSION,
        status,
        body_size: 0,
    }
}

fn format_hex(bytes: &[u8]) -> String {
    let mut text = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        write!(text, "{byte:02x}").expect("writing to a String");
    }
    text
}

fn answer_request(
    mut stream: TcpStream,
    catalog: &Catalog,
    deadline: Instant,
    io_timeout: Duration,
) {
    let configured = stream
        .set_nodelay(true)
        .and_then(|()| stream.set_write_timeout(Some(io_timeout)));
    if configured.is_err() {
        return;
    }
    let mut request = [0u8; REQUEST_BYTES];
    if !read_exact_before(&mut stream, &mut request, deadline) {
        return;
    }
    let request: WireRequest = bytemuck::pod_read_unaligned(&request);
    if request.magic != NAK_MAGIC
        || request.name_size == 0
        || request.name_size > MAX_WIRE_NAME_SIZE
    {
        return;
    }
    let mut name = [0u8; MAX_WIRE_NAME_SIZE as usize];
    let name = &mut name[..usize::from(request.name_size)];
    if !read_exact_before(&mut stream, name, deadline) {
        return;
    }
    let empty;
    let reply: &[u8] = if request.version != NAK_WIRE_VERSION {
        empty = build_empty_response(WIRE_STATUS_UNSUPPORTED_VERSION);
        bytemuck::bytes_of(&empty)
    } else if let Some(response) = catalog.find_response(name) {
        response
    } else {
        empty = build_empty_response(WIRE_STATUS_NOT_FOUND);
        bytemuck::bytes_of(&empty)
    };
    let _ = stream.write_all(reply);
}

fn read_exact_before(stream: &mut TcpStream, buffer: &mut [u8], deadline: Instant) -> bool {
    let mut filled = 0;
    while filled < buffer.len() {
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() || stream.set_read_timeout(Some(remaining)).is_err() {
            return false;
        }
        match stream.read(&mut buffer[filled..]) {
            Ok(0) => return false,
            Ok(size) => filled += size,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(_) => return false,
        }
    }
    true
}

#[cfg(test)]
mod tests {
    use std::env;
    use std::path::PathBuf;
    use std::process;
    use std::time::Instant;

    use super::*;
    use nak_abi::{NAK_ABI_VERSION, OS_PAGE_BYTES};

    const CLIENT_TIMEOUT: Duration = Duration::from_secs(2);
    const SHORT_IO_TIMEOUT: Duration = Duration::from_millis(200);
    const SLOT_RETRY_PAUSE: Duration = Duration::from_millis(10);
    const SERVED_NAME: &[u8] = b"hello.nak";
    const REQUEST: WireRequest = WireRequest {
        magic: NAK_MAGIC,
        version: NAK_WIRE_VERSION,
        name_size: SERVED_NAME.len() as u16,
    };

    #[test]
    fn hostile_requests_get_a_silent_close_or_a_header_only_reply_from_the_real_server() {
        let dir = create_image_dir("hostile");
        let addr = start_server(&dir, MAX_ACTIVE_CONNECTIONS, SHORT_IO_TIMEOUT);

        let silent = [
            WireRequest {
                magic: *b"\x15NAX",
                ..REQUEST
            },
            WireRequest {
                name_size: 0,
                ..REQUEST
            },
            WireRequest {
                name_size: MAX_WIRE_NAME_SIZE + 1,
                ..REQUEST
            },
        ];
        for request in silent {
            assert_eq!(send_request(addr, request, b""), [], "{request:?}");
        }

        let not_found = build_empty_response(WIRE_STATUS_NOT_FOUND);
        for name in [&b"../hello.nak"[..], b"broken.nak", b"notes.txt"] {
            let request = WireRequest {
                name_size: name.len() as u16,
                ..REQUEST
            };
            assert_eq!(
                send_request(addr, request, name),
                bytemuck::bytes_of(&not_found),
                "{}",
                String::from_utf8_lossy(name)
            );
        }

        let future = WireRequest {
            version: NAK_WIRE_VERSION + 1,
            ..REQUEST
        };
        assert_eq!(
            send_request(addr, future, SERVED_NAME),
            bytemuck::bytes_of(&build_empty_response(WIRE_STATUS_UNSUPPORTED_VERSION))
        );

        assert_eq!(
            send_request(addr, REQUEST, SERVED_NAME),
            build_ok_response(&build_test_image())
        );
        fs::remove_dir_all(dir).expect("remove the test directory");
    }

    // Catches a table served as an image or an image as a table, a table served beside an image that failed to load or of another build, and a .sym.nak image served under the name of a table.
    #[test]
    fn a_name_ending_in_sym_reaches_the_symbol_table_of_its_image_and_nothing_else() {
        let dir = create_image_dir("symbols");
        let table = format!("sig {}\n00000000 4 nak_render\n", "00".repeat(16)).into_bytes();
        let stale = format!("sig {}\n00000000 4 nak_render\n", "ff".repeat(16));
        fs::write(dir.join("hello.sym"), &table).expect("write hello.sym");
        fs::write(dir.join("broken.sym"), &table).expect("write broken.sym");
        fs::write(dir.join("stale.nak"), build_test_image()).expect("write stale.nak");
        fs::write(dir.join("stale.sym"), stale).expect("write stale.sym");
        fs::write(dir.join("notes.sym.nak"), build_test_image()).expect("write notes.sym.nak");
        let addr = start_server(&dir, MAX_ACTIVE_CONNECTIONS, SHORT_IO_TIMEOUT);
        let fetch = |name: &[u8]| {
            let request = WireRequest {
                name_size: name.len() as u16,
                ..REQUEST
            };
            send_request(addr, request, name)
        };

        assert_eq!(fetch(b"hello.sym"), build_ok_response(&table));
        assert_eq!(fetch(b"stale"), build_ok_response(&build_test_image()));
        assert_eq!(fetch(b"hello"), build_ok_response(&build_test_image()));
        let not_found = bytemuck::bytes_of(&build_empty_response(WIRE_STATUS_NOT_FOUND)).to_vec();
        for name in [
            &b"broken.sym"[..],
            b"hello.sym.nak",
            b"notes.sym",
            b"notes.sym.nak",
            b"stale.sym",
        ] {
            assert_eq!(fetch(name), not_found, "{}", String::from_utf8_lossy(name));
        }
        fs::remove_dir_all(dir).expect("remove the test directory");
    }

    #[test]
    fn a_client_sending_one_byte_at_a_time_is_closed_at_the_request_deadline() {
        let dir = create_image_dir("dribble");
        let addr = start_server(&dir, MAX_ACTIVE_CONNECTIONS, SHORT_IO_TIMEOUT);
        let request = [bytemuck::bytes_of(&REQUEST), SERVED_NAME].concat();
        let pause = SHORT_IO_TIMEOUT / 4;
        let whole_request = pause * request.len() as u32;

        let mut stream = connect(addr);
        let mut writer = stream.try_clone().expect("clone the client socket");
        let started = Instant::now();
        thread::spawn(move || {
            for byte in request.chunks(1) {
                if writer.write_all(byte).is_err() {
                    return;
                }
                thread::sleep(pause);
            }
        });
        assert_eq!(read_until_closed(&mut stream), []);
        let elapsed = started.elapsed();
        assert!(
            elapsed >= SHORT_IO_TIMEOUT / 2 && elapsed < whole_request / 2,
            "closed after {elapsed:?} with a deadline of {SHORT_IO_TIMEOUT:?}"
        );
        fs::remove_dir_all(dir).expect("remove the test directory");
    }

    #[test]
    fn a_connection_over_the_limit_is_closed_at_accept_and_the_slot_returns_after_the_held_one() {
        let dir = create_image_dir("limit");
        let addr = start_server(&dir, 1, IO_TIMEOUT);
        let request = [bytemuck::bytes_of(&REQUEST), SERVED_NAME].concat();
        let served = build_ok_response(&build_test_image());

        let mut held = connect(addr);
        held.write_all(&request[..REQUEST_BYTES / 2])
            .expect("send half of the header");
        let mut rejected = connect(addr);
        assert_eq!(read_until_closed(&mut rejected), []);

        held.write_all(&request[REQUEST_BYTES / 2..])
            .expect("send the rest of the request");
        assert_eq!(read_until_closed(&mut held), served);
        drop(held);

        let give_up = Instant::now() + CLIENT_TIMEOUT;
        while send_request(addr, REQUEST, SERVED_NAME) != served {
            assert!(
                Instant::now() < give_up,
                "the slot of the served connection never returned"
            );
            thread::sleep(SLOT_RETRY_PAUSE);
        }
        fs::remove_dir_all(dir).expect("remove the test directory");
    }

    fn build_test_image() -> Vec<u8> {
        let header = NakHeader {
            magic: NAK_MAGIC,
            abi_version: NAK_ABI_VERSION,
            flags: 0,
            permissions: 0,
            app_version: 1,
            app_id: [0; 16],
            entry_offset: 0,
            code_size: 4,
            rodata_size: 0,
            data_size: 0,
            bss_size: 0,
            stack_size: OS_PAGE_BYTES,
            frame_arena_size: OS_PAGE_BYTES,
            heap_size: 0,
            pubkey: [7; 32],
            signature: [0; 64],
        };
        [bytemuck::bytes_of(&header), &[0x13, 0, 0, 0]].concat()
    }

    fn create_image_dir(label: &str) -> PathBuf {
        let dir = env::temp_dir().join(format!("nakd-{}-{label}", process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).expect("create the test directory");
        let image = build_test_image();
        let mut broken = image.clone();
        broken[3] = b'X';
        fs::write(dir.join("hello.nak"), &image).expect("write hello.nak");
        fs::write(dir.join("broken.nak"), broken).expect("write broken.nak");
        fs::write(dir.join("notes.txt"), &image).expect("write notes.txt");
        dir
    }

    fn start_server(dir: &Path, max_connections: usize, io_timeout: Duration) -> SocketAddr {
        let addr = "127.0.0.1:0".parse().expect("a loopback address");
        let server = Server::bind(dir, addr, max_connections, io_timeout).expect("bind nakd");
        let addr = server.read_local_addr().expect("read the bound address");
        thread::spawn(move || server.serve());
        addr
    }

    fn connect(addr: SocketAddr) -> TcpStream {
        let stream = TcpStream::connect(addr).expect("connect to nakd");
        stream
            .set_read_timeout(Some(CLIENT_TIMEOUT))
            .expect("set the client read timeout");
        stream
    }

    fn send_request(addr: SocketAddr, request: WireRequest, name: &[u8]) -> Vec<u8> {
        let mut stream = connect(addr);
        stream
            .write_all(&[bytemuck::bytes_of(&request), name].concat())
            .expect("send the request");
        read_until_closed(&mut stream)
    }

    fn read_until_closed(stream: &mut TcpStream) -> Vec<u8> {
        let mut received = Vec::new();
        let mut buffer = [0u8; 4096];
        loop {
            match stream.read(&mut buffer) {
                Ok(0) => return received,
                Ok(size) => received.extend_from_slice(&buffer[..size]),
                Err(error)
                    if matches!(
                        error.kind(),
                        io::ErrorKind::ConnectionReset | io::ErrorKind::ConnectionAborted
                    ) =>
                {
                    return received;
                }
                Err(error) => panic!("nakd kept the connection open: {error}"),
            }
        }
    }
}
