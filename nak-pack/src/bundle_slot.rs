//! The little-endian slot in a `nak` binary that locates an appended app, written by `nak-pack bundle` and read at
//! startup. The magic stays masked here so only the runtime's own slot holds the plain bytes.

use nak_abi::{ABI_VERSION, MIN_ABI_VERSION};

pub const BUNDLE_SLOT_BYTES: usize = 40;
pub const BUNDLE_SLOT_VERSION: u32 = 1;
pub const BUNDLE_MAGIC_BYTES: usize = 16;
pub const BUNDLE_MAGIC_MASK: u8 = 0xA5;
pub const BUNDLE_MAGIC_MASKED: [u8; BUNDLE_MAGIC_BYTES] = [
    0xEB, 0xE4, 0xEE, 0xFA, 0xE7, 0xF0, 0xEB, 0xE1, 0xE9, 0xE0, 0xFA, 0xF6, 0xE9, 0xEA, 0xF1, 0x94,
];

const VERSION_AT: usize = BUNDLE_MAGIC_BYTES;
const MIN_ABI_AT: usize = VERSION_AT + 4;
const MAX_ABI_AT: usize = MIN_ABI_AT + 2;
const OFFSET_AT: usize = MAX_ABI_AT + 2;
const LEN_AT: usize = OFFSET_AT + 8;
const _: () = assert!(LEN_AT + 8 == BUNDLE_SLOT_BYTES);

#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct BundleSlot {
    pub slot_version    : u32,
    pub min_abi_version : u16,
    pub max_abi_version : u16,
    /// The offset of the app in the file of the runtime, 0 in a plain `nak`.
    pub payload_offset  : u64,
    /// The length of the app, 0 in a plain `nak`.
    pub payload_len     : u64,
}

impl BundleSlot {
    pub fn parse(bytes: &[u8; BUNDLE_SLOT_BYTES]) -> Self {
        Self {
            slot_version: u32::from_le_bytes(read_array(bytes, VERSION_AT)),
            min_abi_version: u16::from_le_bytes(read_array(bytes, MIN_ABI_AT)),
            max_abi_version: u16::from_le_bytes(read_array(bytes, MAX_ABI_AT)),
            payload_offset: u64::from_le_bytes(read_array(bytes, OFFSET_AT)),
            payload_len: u64::from_le_bytes(read_array(bytes, LEN_AT)),
        }
    }

    pub fn is_plain(&self) -> bool {
        self.payload_offset == 0 && self.payload_len == 0
    }
}

/// The magic with its mask taken off. `nak` calls it while it compiles, so the static of its slot is the one plain
/// copy, and `nak-pack` calls it at run time with a mask the compiler cannot see.
pub const fn unmask_bundle_magic(mask: u8) -> [u8; BUNDLE_MAGIC_BYTES] {
    let [m0, m1, m2, m3, m4, m5, m6, m7, m8, m9, m10, m11, m12, m13, m14, m15] = BUNDLE_MAGIC_MASKED;
    [
        m0 ^ mask,
        m1 ^ mask,
        m2 ^ mask,
        m3 ^ mask,
        m4 ^ mask,
        m5 ^ mask,
        m6 ^ mask,
        m7 ^ mask,
        m8 ^ mask,
        m9 ^ mask,
        m10 ^ mask,
        m11 ^ mask,
        m12 ^ mask,
        m13 ^ mask,
        m14 ^ mask,
        m15 ^ mask,
    ]
}

pub const fn build_plain_slot() -> [u8; BUNDLE_SLOT_BYTES] {
    let [m0, m1, m2, m3, m4, m5, m6, m7, m8, m9, m10, m11, m12, m13, m14, m15] = unmask_bundle_magic(BUNDLE_MAGIC_MASK);
    let [v0, v1, v2, v3] = BUNDLE_SLOT_VERSION.to_le_bytes();
    let [min0, min1] = MIN_ABI_VERSION.to_le_bytes();
    let [max0, max1] = ABI_VERSION.to_le_bytes();
    #[rustfmt::skip]
    let slot = [
        m0, m1, m2, m3, m4, m5, m6, m7, m8, m9, m10, m11, m12, m13, m14, m15,
        v0, v1, v2, v3,
        min0, min1,
        max0, max1,
        0, 0, 0, 0, 0, 0, 0, 0,
        0, 0, 0, 0, 0, 0, 0, 0,
    ];
    slot
}

pub fn write_payload_range(slot: &mut [u8; BUNDLE_SLOT_BYTES], payload_offset: u64, payload_len: u64) {
    let (_, tail) = slot.split_at_mut(OFFSET_AT);
    let (offset, len) = tail.split_at_mut(8);
    offset.copy_from_slice(&payload_offset.to_le_bytes());
    len.copy_from_slice(&payload_len.to_le_bytes());
}

fn read_array<const N: usize>(bytes: &[u8; BUNDLE_SLOT_BYTES], at: usize) -> [u8; N] {
    let mut out = [0; N];
    if let Some(field) = bytes.get(at..at + N) {
        out.copy_from_slice(field);
    }
    out
}
