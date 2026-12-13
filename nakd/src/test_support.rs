#![forbid(unsafe_code)]
#![cfg_attr(fuzzing, allow(dead_code))]
#![expect(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::unwrap_used,
    reason = "the setup of a test or a fuzz target fails by panicking"
)]

use std::env;
use std::fs;
use std::io::Write;
use std::mem;
use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use ed25519_dalek::{Signer, SigningKey};
use quinn_proto::TimeSource;
use rustls::time_provider::TimeProvider;
use rustls_pki_types::UnixTime;
use sha2::{Digest, Sha256};

use nak_abi::ABI_VERSION;
use nak_abi::nak_file::{
    ASSET_INDEX_RECORD_BYTES, AssetIndexRecord, MIN_FRAME_ARENA_BYTES, NAK_MAGIC, NakHeader, OS_PAGE_BYTES, SIG_DOMAIN,
    SIGNED_HEADER_BYTES, SYM_HASH_BYTES, TLV_HEADER_BYTES, TLV_TAG_ASSET_INDEX, TLV_TAG_KEY_CHAIN,
    TLV_TAG_PREFETCH_ROUTE, TLV_TAG_SYM_HASH, TLV_TAG_TITLE,
};
use nak_abi::wire::{
    Flight1RequestHeader, MUX_INITIAL_REQ_STREAM_CREDIT, NAK1_WIRE_VERSION, REQ_FLAG_0RTT, RequestHeader,
    WIRE_OP_OPEN_APP,
};
use nak_pack::asset_index::{AssetEntry, AssetIndex, encode_asset_index};
use nak_pack::{PublisherKeyFile, build_rotated_key_file, parse_publisher_key_file};

use crate::core::{AcceptedLink, BackendSetup, LinkId, LinkState, ServerConfigs, ServerCore};
use crate::limits::calculate_memory_split;
use crate::os::raise_open_file_limit;
use crate::router::Router;
use crate::startup::{BackendOptions, ServerLimits, ServerSizing};

pub(crate) const PUBLISHER_KEY: [u8; 32] = [0x15; 32];
pub(crate) const OTHER_KEY: [u8; 32] = [0x51; 32];
pub(crate) const SERVER_KEY: [u8; 32] = [0x22; 32];
pub(crate) const ROTATED_KEY: [u8; 32] = [0x40; 32];
pub(crate) const NOW: u64 = 1_795_737_600;
pub(crate) const TEST_IO_WORKERS: usize = 2;
pub(crate) const SYMBOL_TABLE: &str = "00010000 4 nak_render\n";
const TEST_ROUTER_WORKERS: usize = 2;
const NOP: [u8; 4] = [0x13, 0, 0, 0];

static NEXT_DIR: AtomicU32 = AtomicU32::new(0);
static RAISED_NOFILE: Once = Once::new();

pub(crate) struct TempDir {
    path: PathBuf,
}

impl TempDir {
    pub(crate) fn create(label: &str) -> Self {
        ensure_test_file_limit();
        let serial = NEXT_DIR.fetch_add(1, Ordering::Relaxed);
        let path = env::temp_dir().join(format!("nakd-{}-{label}-{serial}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).expect("create the test folder");
        Self { path }
    }

    pub(crate) fn path(&self) -> &Path {
        &self.path
    }

    pub(crate) fn write(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let path = self.path.join(name);
        fs::write(&path, bytes).expect("write a test file");
        path
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// The clock of the TLS configs of a test whose delegation is dated from `NOW`, which reads the same Unix second on
/// every call so the delegation stays valid whatever the date of the run.
#[derive(Debug)]
pub(crate) struct FixedClock(pub(crate) u64);

impl TimeProvider for FixedClock {
    fn current_time(&self) -> Option<UnixTime> {
        Some(UnixTime::since_unix_epoch(Duration::from_secs(self.0)))
    }
}

impl TimeSource for FixedClock {
    fn now(&self) -> SystemTime {
        UNIX_EPOCH + Duration::from_secs(self.0)
    }
}

/// A stream socket of a test core as `IoLoop` holds it, with the bytes that arrived and the readiness the loop keeps.
/// Bytes that arrive queue a read only on an edge, after a read that ended at `WouldBlock`, and a flush that asks for
/// a read queues one. `is_held` holds while the loop keeps the socket.
#[rustfmt::skip]
pub(crate) struct LoopSocket {
    id             : LinkId,
    read_room      : usize,
    arrived        : Vec<u8>,
    is_read_armed  : bool,
    wants_read     : bool,
    is_read_closed : bool,
    is_write_armed : bool,
    is_held        : bool,
}

impl LoopSocket {
    pub(crate) fn new(accepted: AcceptedLink) -> Self {
        Self {
            id: accepted.id,
            read_room: accepted.read_room,
            arrived: Vec::new(),
            is_read_armed: true,
            wants_read: false,
            is_read_closed: false,
            is_write_armed: false,
            is_held: true,
        }
    }

    pub(crate) fn id(&self) -> LinkId {
        self.id
    }

    pub(crate) fn is_held(&self) -> bool {
        self.is_held
    }

    pub(crate) fn read_room(&self) -> usize {
        self.read_room
    }

    pub(crate) fn wants_read(&self) -> bool {
        self.wants_read
    }

    pub(crate) fn unread_len(&self) -> usize {
        self.arrived.len()
    }

    /// Moves `bytes` into the receive buffer. An edge readiness fires only for a socket whose last read ended at
    /// `WouldBlock`.
    pub(crate) fn deliver(&mut self, bytes: &[u8]) {
        self.arrived.extend_from_slice(bytes);
        if !bytes.is_empty() && self.is_read_armed {
            self.is_read_armed = false;
            self.wants_read = true;
        }
    }

    /// Takes the bytes that the reads left in the receive buffer back out of it.
    pub(crate) fn take_unread(&mut self) -> Vec<u8> {
        mem::take(&mut self.arrived)
    }

    /// Resets the socket from the other end. The receive buffer drops its bytes and the read-closed event queues a read.
    pub(crate) fn reset(&mut self) {
        self.arrived.clear();
        self.is_read_closed = true;
        self.wants_read = true;
    }

    /// Runs the queued read as `read_link` does, each read sized by the room the core returned last, and returns the
    /// bytes it handed to the core. A read that the room stops waits for a flush that asks for a read, and a read that
    /// empties the buffer waits for the next edge. Once the read side closed, a room of zero or an empty buffer ends
    /// the link and the loop drops the socket.
    pub(crate) fn read(&mut self, core: &mut ServerCore, now: Instant) -> usize {
        if !mem::take(&mut self.wants_read) || !self.is_held {
            return 0;
        }
        let mut taken = 0;
        loop {
            if self.read_room == 0 {
                if !self.is_read_closed {
                    return taken;
                }
                break;
            }
            if self.arrived.is_empty() {
                if self.is_read_closed {
                    break;
                }
                self.is_read_armed = true;
                return taken;
            }
            let len = self.read_room.min(self.arrived.len());
            let read_room = core.handle_link_bytes(self.id, &self.arrived[..len], now);
            self.arrived.drain(..len);
            taken += len;
            match read_room {
                Some(read_room) => self.read_room = read_room,
                None => return taken,
            }
        }
        core.handle_link_eof(self.id, now);
        self.is_held = false;
        taken
    }

    /// Writes the link into `socket` as the loop flushes it. The read of a link that stays takes the room the flush
    /// returned, a flush that asks for a read queues one, and a blocked flush waits for the writable readiness.
    pub(crate) fn flush(&mut self, core: &mut ServerCore, socket: &mut dyn Write, now: Instant) -> LinkState {
        let state = core.poll_link_bytes(self.id, socket, now);
        match state {
            LinkState::Open(read) | LinkState::Blocked(read) => {
                self.read_room = read.room;
                self.wants_read |= read.needs_read;
                self.is_write_armed |= matches!(state, LinkState::Blocked(_));
            }
            LinkState::Closed => self.is_held = false,
        }
        state
    }

    /// Fires the writable readiness of a socket whose last flush blocked, which queues its flush.
    pub(crate) fn wake_writable(&mut self, core: &mut ServerCore) {
        if mem::take(&mut self.is_write_armed) && self.is_held {
            core.enqueue_link(self.id);
        }
    }
}

/// The limits whose counter takes `cap`, with the `max_memory_bytes` that leaves `cap` beside its request windows.
pub(crate) fn build_limits_for_cap(cap: usize) -> ServerLimits {
    let window = MUX_INITIAL_REQ_STREAM_CREDIT as usize;
    let max_memory_bytes = (0..)
        .map(|slots| cap + slots * window)
        .find(|&bytes| calculate_memory_split(bytes).counter_cap == cap)
        .expect("a count of slots leaves the cap");
    ServerLimits {
        max_memory_bytes,
        ..ServerLimits::default()
    }
}

/// Sizes a test server as two I/O workers, two router threads and one upstream address without an open file limit,
/// so the caps are the same on every machine.
pub(crate) fn build_test_sizing(limits: &ServerLimits) -> ServerSizing {
    build_test_sizing_for(limits, TEST_IO_WORKERS)
}

pub(crate) fn build_test_sizing_for(limits: &ServerLimits, io_workers: usize) -> ServerSizing {
    ensure_test_file_limit();
    ServerSizing::calculate(limits, 1, io_workers, 2, None, TEST_ROUTER_WORKERS, 1, 0).unwrap()
}

/// Builds a `Router` served as a backend on one I/O thread and two router threads, sized as the product sizes it.
pub(crate) fn build_test_backend(
    options: &BackendOptions,
    open_file_limit: Option<u64>,
    router: Router,
) -> BackendSetup {
    let limits = options.build_limits().unwrap();
    ServerConfigs::build_backend(limits, 1, open_file_limit, TEST_ROUTER_WORKERS, NOW, router).unwrap()
}

/// Takes the ready queue of `core` as `IoLoop` does, one pass over the links queued when it starts, and hands each
/// id to `flush`.
pub(crate) fn flush_ready_links(core: &mut ServerCore, mut flush: impl FnMut(&mut ServerCore, LinkId)) {
    for _ in 0..core.ready_links_len() {
        let Some(id) = core.poll_ready_link() else {
            break;
        };
        flush(core, id);
    }
}

pub(crate) fn build_image(key: &[u8; 32], title: Option<&str>) -> Vec<u8> {
    let app_id = create_app_id(title.unwrap_or_default());
    build_image_of_code(key, app_id, title, false, None, None, None, &NOP)
}

/// An image with the record that asks for the reply of its route, of `code_len` bytes of code.
pub(crate) fn build_prefetch_image(key: &[u8; 32], title: &str, code_len: usize) -> Vec<u8> {
    let code = NOP.repeat(code_len.div_ceil(NOP.len()));
    build_image_of_code(key, create_app_id(title), Some(title), true, None, None, None, &code)
}

pub(crate) fn build_rotated_image(key: &PublisherKeyFile, title: Option<&str>) -> Vec<u8> {
    let app_id = create_app_id(title.unwrap_or_default());
    build_image_of_code(&key.seed, app_id, title, false, None, None, key.key_chain(), &NOP)
}

pub(crate) fn build_rotated_key() -> PublisherKeyFile {
    let genesis = parse_publisher_key_file(&PUBLISHER_KEY).expect("a seed of 32 bytes reads");
    let file = build_rotated_key_file(&genesis, &ROTATED_KEY).expect("the test key rotates");
    parse_publisher_key_file(&file).expect("a rotated key file reads back")
}

/// The one file of an image titled `title` with the asset index of `assets` and the assets after it.
pub(crate) fn build_one_file(key: &[u8; 32], title: &str, assets: &[(&str, &[u8])]) -> Vec<u8> {
    let entries: Vec<AssetEntry<'_>> = (assets.iter())
        .map(|(path, bytes)| AssetEntry {
            path,
            len: bytes.len() as u64,
            sha256: Sha256::digest(bytes).into(),
            size: [0; 2],
        })
        .collect();
    let index = encode_asset_index(&entries).unwrap();
    let mut file = [build_image_with_assets(key, Some(title), &index), index.clone()].concat();
    for entry in AssetIndex::parse(&index).unwrap().entries() {
        let (_, bytes) = assets.iter().find(|(path, _)| *path == entry.path).unwrap();
        file.extend_from_slice(bytes);
    }
    file
}

pub(crate) fn build_image_with_symbols(key: &[u8; 32], title: Option<&str>, table: &str) -> Vec<u8> {
    let app_id = create_app_id(title.unwrap_or_default());
    build_image_of_code(key, app_id, title, false, Some(table), None, None, &NOP)
}

/// An image whose `TLV_TAG_ASSET_INDEX` record binds `index`.
pub(crate) fn build_image_with_assets(key: &[u8; 32], title: Option<&str>, index: &[u8]) -> Vec<u8> {
    let app_id = create_app_id(title.unwrap_or_default());
    build_image_of_code(key, app_id, title, false, None, Some(index), None, &NOP)
}

/// An image with the record that asks for the reply of its route and the `TLV_TAG_ASSET_INDEX` record of `index`.
pub(crate) fn build_prefetch_image_with_assets(key: &[u8; 32], title: &str, index: &[u8]) -> Vec<u8> {
    build_image_of_code(
        key,
        create_app_id(title),
        Some(title),
        true,
        None,
        Some(index),
        None,
        &NOP,
    )
}

pub(crate) fn build_large_image(key: &[u8; 32], code_len: usize) -> Vec<u8> {
    let code = NOP.repeat(code_len / NOP.len());
    build_image_of_code(key, create_app_id("large"), None, false, None, None, None, &code)
}

pub(crate) fn build_open(path: &[u8], flags: u16) -> Vec<u8> {
    build_cached_open(path, flags, [0; 32])
}

pub(crate) fn build_cached_open(path: &[u8], flags: u16, cached_nak_sha256: [u8; 32]) -> Vec<u8> {
    let header = Flight1RequestHeader {
        wire_version: NAK1_WIRE_VERSION,
        wire_op: WIRE_OP_OPEN_APP,
        flags,
        path_len: path.len() as u16,
        client_abi_version: ABI_VERSION,
        cached_nak_sha256,
    };
    [&header.to_le_bytes()[..], path].concat()
}

pub(crate) fn build_request(op: u8, slug: &[u8], path: &[u8], meta: &[u8], body_len: u32) -> Vec<u8> {
    let header = RequestHeader {
        wire_version: NAK1_WIRE_VERSION,
        wire_op: op,
        flags: 0,
        content_type: 0,
        slug_len: slug.len() as u16,
        path_len: path.len() as u16,
        meta_len: meta.len() as u16,
        body_len,
    };
    [&header.to_le_bytes()[..], slug, path, meta].concat()
}

pub(crate) fn mark_early(mut request: Vec<u8>) -> Vec<u8> {
    let flags = offset_of!(RequestHeader, flags);
    request[flags..flags + 2].copy_from_slice(&REQ_FLAG_0RTT.to_le_bytes());
    request
}

fn create_app_id(name: &str) -> [u8; 16] {
    let mut app_id = [0; 16];
    let len = name.len().min(app_id.len());
    app_id[..len].copy_from_slice(&name.as_bytes()[..len]);
    app_id
}

fn build_image_of_code(
    key: &[u8; 32],
    app_id: [u8; 16],
    title: Option<&str>,
    prefetches_route: bool,
    sym_table: Option<&str>,
    asset_index: Option<&[u8]>,
    key_chain: Option<&[u8]>,
    code: &[u8],
) -> Vec<u8> {
    let signing_key = SigningKey::from_bytes(key);
    let mut header = NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        app_id,
        code_size: code.len() as u32,
        stack_size: OS_PAGE_BYTES,
        frame_arena_size: MIN_FRAME_ARENA_BYTES,
        pubkey: signing_key.verifying_key().to_bytes(),
        ..bytemuck::Zeroable::zeroed()
    };
    let mut tlv = Vec::new();
    if let Some(title) = title {
        tlv.extend_from_slice(&TLV_TAG_TITLE.to_le_bytes());
        tlv.extend_from_slice(&(title.len() as u32).to_le_bytes());
        tlv.extend_from_slice(title.as_bytes());
    }
    if prefetches_route {
        tlv.extend_from_slice(&TLV_TAG_PREFETCH_ROUTE.to_le_bytes());
        tlv.extend_from_slice(&0u32.to_le_bytes());
    }
    if let Some(table) = sym_table {
        tlv.extend_from_slice(&TLV_TAG_SYM_HASH.to_le_bytes());
        tlv.extend_from_slice(&(SYM_HASH_BYTES as u32).to_le_bytes());
        tlv.extend_from_slice(&Sha256::digest(table));
    }
    let asset_record_at = tlv.len() + TLV_HEADER_BYTES;
    if let Some(index) = asset_index {
        let record = AssetIndexRecord {
            tlv_total_bytes: 0,
            index_bytes: index.len() as u32,
            assets_total_bytes: AssetIndex::parse(index)
                .expect("a test index parses")
                .assets_total_bytes(),
            index_sha256: Sha256::digest(index).into(),
        };
        tlv.extend_from_slice(&TLV_TAG_ASSET_INDEX.to_le_bytes());
        tlv.extend_from_slice(&(ASSET_INDEX_RECORD_BYTES as u32).to_le_bytes());
        tlv.extend_from_slice(bytemuck::bytes_of(&record));
    }
    if let Some(chain) = key_chain {
        tlv.extend_from_slice(&TLV_TAG_KEY_CHAIN.to_le_bytes());
        tlv.extend_from_slice(&(chain.len() as u32).to_le_bytes());
        tlv.extend_from_slice(chain);
    }
    if asset_index.is_some() {
        let tlv_total_bytes = (tlv.len() as u32).to_le_bytes();
        tlv[asset_record_at..asset_record_at + tlv_total_bytes.len()].copy_from_slice(&tlv_total_bytes);
    }
    let message = [
        &SIG_DOMAIN[..],
        &bytemuck::bytes_of(&header)[..SIGNED_HEADER_BYTES],
        &Sha256::digest(code),
        &tlv,
    ]
    .concat();
    header.signature = signing_key.sign(&message).to_bytes();
    [bytemuck::bytes_of(&header), code, &tlv].concat()
}

fn ensure_test_file_limit() {
    RAISED_NOFILE.call_once(|| {
        let _ = raise_open_file_limit();
    });
}
