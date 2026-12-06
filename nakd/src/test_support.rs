#![forbid(unsafe_code)]
#![cfg_attr(fuzzing, allow(dead_code))]

use std::env;
use std::fs;
use std::mem::offset_of;
use std::path::{Path, PathBuf};
use std::process;
use std::sync::Once;
use std::sync::atomic::{AtomicU32, Ordering};

use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

use nak_abi::ABI_VERSION;
use nak_abi::nak_file::{
    MIN_FRAME_ARENA_SIZE, NAK_MAGIC, NakHeader, OS_PAGE_SIZE, SIG_DOMAIN, SIGNED_HEADER_SIZE, SYM_TAG_PREFIX,
    SYM_TAG_SIZE, TLV_TAG_KEY_CHAIN, TLV_TAG_PREFETCH_ROUTE, TLV_TAG_TITLE,
};
use nak_abi::wire::{Flight1RequestHeader, NAK1_WIRE_VERSION, REQ_FLAG_0RTT, RequestHeader, WIRE_OP_OPEN_APP};
use nak_pack::{PublisherKeyFile, parse_publisher_key_file, rotate_key};

use crate::os::raise_open_file_limit;
use crate::startup::{ServerLimits, ServerSizing};

pub(crate) const PUBLISHER_KEY: [u8; 32] = [0x15; 32];
pub(crate) const OTHER_KEY: [u8; 32] = [0x51; 32];
pub(crate) const SERVER_KEY: [u8; 32] = [0x22; 32];
pub(crate) const ROTATED_KEY: [u8; 32] = [0x40; 32];
pub(crate) const NOW: u64 = 1_795_737_600;
pub(crate) const TEST_IO_WORKERS: usize = 2;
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

/// Sizes a test server as two I/O workers, two router threads and one upstream address without an open file limit,
/// so the caps are the same on every machine.
pub(crate) fn build_test_sizing(limits: &ServerLimits) -> ServerSizing {
    build_test_sizing_for(limits, TEST_IO_WORKERS)
}

pub(crate) fn build_test_sizing_for(limits: &ServerLimits, io_workers: usize) -> ServerSizing {
    ensure_test_file_limit();
    ServerSizing::calculate(limits, 1, io_workers, 2, None, TEST_ROUTER_WORKERS, 1).unwrap()
}

pub(crate) fn build_image(key: &[u8; 32], title: Option<&str>) -> Vec<u8> {
    let app_id = create_app_id(title.unwrap_or_default());
    build_image_of_code(key, app_id, title, false, None, &NOP)
}

/// An image with the record that asks for the reply of its route, of `code_len` bytes of code.
pub(crate) fn build_prefetch_image(key: &[u8; 32], title: &str, code_len: usize) -> Vec<u8> {
    let code = NOP.repeat(code_len.div_ceil(NOP.len()));
    build_image_of_code(key, create_app_id(title), Some(title), true, None, &code)
}

pub(crate) fn build_rotated_image(key: &PublisherKeyFile, title: Option<&str>) -> Vec<u8> {
    let app_id = create_app_id(title.unwrap_or_default());
    build_image_of_code(&key.seed, app_id, title, false, key.key_chain(), &NOP)
}

pub(crate) fn build_rotated_key() -> PublisherKeyFile {
    let genesis = parse_publisher_key_file(&PUBLISHER_KEY).expect("a seed of 32 bytes reads");
    let file = rotate_key(&genesis, &ROTATED_KEY).expect("the test key rotates");
    parse_publisher_key_file(&file).expect("a rotated key file reads back")
}

pub(crate) fn build_large_image(key: &[u8; 32], code_len: usize) -> Vec<u8> {
    let code = NOP.repeat(code_len / NOP.len());
    build_image_of_code(key, create_app_id("large"), None, false, None, &code)
}

pub(crate) fn build_symbols(image: &[u8]) -> Vec<u8> {
    let header: NakHeader = bytemuck::pod_read_unaligned(&image[..size_of::<NakHeader>()]);
    let tag: String = header.signature[..SYM_TAG_SIZE]
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect();
    format!("{SYM_TAG_PREFIX}{tag}\n00000000 4 nak_render\n").into_bytes()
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
        reserved: 0,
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
    key_chain: Option<&[u8]>,
    code: &[u8],
) -> Vec<u8> {
    let signing_key = SigningKey::from_bytes(key);
    let mut header = NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        app_id,
        code_size: code.len() as u32,
        stack_size: OS_PAGE_SIZE,
        frame_arena_size: MIN_FRAME_ARENA_SIZE,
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
    if let Some(chain) = key_chain {
        tlv.extend_from_slice(&TLV_TAG_KEY_CHAIN.to_le_bytes());
        tlv.extend_from_slice(&(chain.len() as u32).to_le_bytes());
        tlv.extend_from_slice(chain);
    }
    let message = [
        &SIG_DOMAIN[..],
        &bytemuck::bytes_of(&header)[..SIGNED_HEADER_SIZE],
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
