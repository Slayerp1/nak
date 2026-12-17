//! Signed `.nak` binary format, trailing TLV metadata records, and deterministic guest sandbox memory layout.
//!
//! Start at [`NakHeader`] and [`NakEnvelope`] for the on-disk image, [`SectionLayout`] for guest VMA placement,
//! [`NakManifestSection`] for packager metadata, and [`parse_trailing_tlv`] for signed TLV records.

use core::fmt;
use core::ops::RangeInclusive;

use bytemuck::{Pod, Zeroable};

use crate::rotation::{ChainError, validate_chain_shape};
use crate::{ABI_VERSION, CPU_CACHE_LINE_BYTES, MIN_ABI_VERSION, encode_hex_nibble};

/// Magic bytes: 0x15 (ASCII 'NAK': Negative Acknowledge) followed by "NAK".
pub const NAK_MAGIC: [u8; 4] = [0x15, b'N', b'A', b'K'];

/// Domain separation prefix of the signed message, followed by `NakHeader[0..96]`, the SHA-256 of the payload and
/// the trailing TLV.
// @SECURITY Binds every signature to format 1 of the signed message, so a signature the same key made for another
// protocol does not verify as a `.nak` image. The domain changes with the layout of that message, while a new
// `ABI_VERSION` keeps it unless that layout changes.
pub const SIG_DOMAIN: &[u8; 7] = b"nak-v1\0";

/// Leading `NakHeader` bytes covered by the signature (every field except `signature` itself).
pub const SIGNED_HEADER_BYTES: usize = 96;
/// The bytes of the SHA-256 of the payload in the signed message.
pub const PAYLOAD_HASH_BYTES: usize = 32;
/// The bytes of the signed message in front of the trailing TLV.
pub const SIGNED_PREFIX_BYTES: usize = SIG_DOMAIN.len() + SIGNED_HEADER_BYTES + PAYLOAD_HASH_BYTES;
/// The most bytes of the title of an app, in `NakManifestSection::title` and in the `TLV_TAG_TITLE` record.
pub const MAX_TITLE_BYTES: usize = 128;
/// The most bytes of the description of an app, in `NakManifestSection::description` and in the `TLV_TAG_DESCRIPTION` record.
pub const MAX_DESCRIPTION_BYTES: usize = 512;
/// The most bytes of the signed TLV records after the payload of an image.
pub const MAX_TRAILING_TLV_BYTES: usize = 512 * 1024;
/// The bytes in front of the value of a TLV record, a little endian `u16` tag and a little endian `u32` length.
pub const TLV_HEADER_BYTES: usize = size_of::<u16>() + size_of::<u32>();
/// Set in the tag of a TLV record that a Host which does not know the tag must reject. A Host skips an unknown tag without it.
pub const TLV_CRITICAL_BIT: u16 = 0x8000;
/// The tag of the TLV record that holds the title of the app in UTF-8.
pub const TLV_TAG_TITLE: u16 = 0x0001;
/// The tag of the TLV record that holds the description of the app in UTF-8.
pub const TLV_TAG_DESCRIPTION: u16 = 0x0002;
/// The tag of the empty TLV record of an app whose first frame asks for its route, so a server that holds a backend
/// for that route sends its reply behind the image.
pub const TLV_TAG_PREFETCH_ROUTE: u16 = 0x0005;
/// The tag of the TLV record that holds the SHA-256 of the `.sym` symbol table written with the image.
/// A Host without the tag skips it, and an image without the record does not take a symbol table.
pub const TLV_TAG_SYM_HASH: u16 = 0x0006;
/// The tag of the TLV record that binds the asset index of the app, an `AssetIndexRecord`.
/// A Host without the tag skips it, and an image without the record does not take an asset index.
pub const TLV_TAG_ASSET_INDEX: u16 = 0x0007;
/// The tag of the empty TLV record of an app whose publisher prefers app mode, a window without the bars of nak.
/// A Host without the tag skips it and opens the app in a tab.
pub const TLV_TAG_PREFERS_APP_MODE: u16 = 0x0008;
/// The tag of the TLV record that holds the key chain from the genesis key of the publisher to `NakHeader::pubkey`.
// @SECURITY The tag is critical, since a reader that skips the chain takes the signing key for the identity
pub const TLV_TAG_KEY_CHAIN: u16 = 0x8003;
/// The bits of `NakHeader::permissions` the Host knows. Another bit loads as not granted, and `nak-pack` refuses it.
pub const KNOWN_PERMISSIONS_MASK: u32 = 0;
/// Set in `NakManifestSection::flags` by `prefetch_route`, and packed as the `TLV_TAG_PREFETCH_ROUTE` record.
pub const MANIFEST_PREFETCH_ROUTE: u32 = 1 << 0;
/// Set in `NakManifestSection::flags` by `prefers_app_mode`, and packed as the `TLV_TAG_PREFERS_APP_MODE` record.
pub const MANIFEST_PREFERS_APP_MODE: u32 = 1 << 1;
/// The bits of `NakManifestSection::flags` that `nak-pack` knows. Another bit fails the pack.
pub const KNOWN_MANIFEST_FLAGS: u32 = MANIFEST_PREFETCH_ROUTE | MANIFEST_PREFERS_APP_MODE;

/// File extension (`.nak`) for signed NAK guest application images.
pub const NAK_FILE_SUFFIX: &str = ".nak";
/// Suffix of the symbol table beside an image.
pub const SYM_FILE_SUFFIX: &str = ".sym";
/// The bytes of the SHA-256 of a symbol table in the `TLV_TAG_SYM_HASH` record.
pub const SYM_HASH_BYTES: usize = 32;
/// The bytes of an `AssetIndexRecord`, the value of a `TLV_TAG_ASSET_INDEX` record.
pub const ASSET_INDEX_RECORD_BYTES: usize = 48;
/// The leading bytes of `NakHeader::signature` that name a build in lowercase hex, in the crash banner and in
/// `nak-pack symbolize --build`.
pub const BUILD_ID_BYTES: usize = 4;
/// Printable ASCII byte range (`0x20..=0x7E`) of a symbol name inside a `.sym` file, where `is_symbol_name` also
/// refuses a leading, trailing or doubled space.
pub const SYM_NAME_BYTE_RANGE: RangeInclusive<u8> = 0x20..=0x7E;

/// Arena section page granularity (16 KB), a multiple of both 4 KB x86-64 pages and 16 KB ARM64 pages.
/// Every section starts on a 16 KB boundary, and the stack, Frame Arena, and heap sizes are multiples of it.
pub const OS_PAGE_BYTES: u32 = 16_384;
/// The alignment of `.data + .bss`, the Frame Arena and the heap, and the least unmapped gap in front of the
/// Frame Arena and of the heap, so a Windows view at its 64 KB granularity maps each of the three by itself.
pub const SHARED_SECTION_ALIGN: u32 = 65_536;

/// Fixed Arena byte offset of the guest `.text` VMA (`0x0001_0000`). `.rodata` starts on the next page boundary after the code.
// @SECURITY The first 64 KB (`0x0000_0000 .. 0x0001_0000`) stay unmapped as a null guard, so guest pointers never
// violate LLVM `nonnull` assumptions, C null dereferences trap, and addresses wrapping past `u32::MAX` via a 12-bit
// immediate trap in both the JIT and the interpreter.
// @SECURITY `.rodata` starts on a page boundary after the code, so the MMU seals it read-only apart from any writable section.
pub const ARENA_CODE_OFFSET: u32 = 0x0001_0000;
/// The initial `sp` of every guest and the top of its Call Stack, which ends at `STACK_TOP - NakHeader::stack_size`.
// @SECURITY `[STACK_TOP .. 2^32)` stays unmapped, so `RETURN_SENTINEL_PC` and an address that wraps below 0 by a
// 12-bit immediate trap in the JIT and in the interpreter alike.
pub const STACK_TOP: u32 = 0xFFFE_0000;
/// The lowest address a Call Stack of `MAX_STACK_BYTES` reaches.
pub const STACK_REGION_OFFSET: u32 = STACK_TOP - MAX_STACK_BYTES;

/// Default Call Stack size when `nak_main!` omits `stack_size`, 256 KB.
pub const DEFAULT_STACK_BYTES: u32 = 256 * 1024;
/// Default Frame Arena size when `nak_main!` omits `frame_arena_size`, 1 MB.
pub const DEFAULT_FRAME_ARENA_BYTES: u32 = 1024 * 1024;
/// Default Persistent App Heap size when `nak_main!` omits `heap_size`, 1 MB.
pub const DEFAULT_HEAP_BYTES: u32 = 1024 * 1024;

/// Protocol hard upper limit for `.text` + `.rodata` combined (16 MB).
pub const MAX_CODE_RODATA_BYTES: u32 = 16 * 1024 * 1024;
/// Protocol hard upper limit for `.data` + `.bss` combined (4 MB).
pub const MAX_DATA_BSS_BYTES: u32 = 4 * 1024 * 1024;
/// Protocol hard upper limit for the Guest Call Stack (4 MB).
pub const MAX_STACK_BYTES: u32 = 4 * 1024 * 1024;
/// Protocol lower limit for the Ephemeral Frame Arena (64 KB). The input region takes a quarter of it, which at this
/// size holds the watches of `calculate_max_watch_entries`, a route of `MAX_ROUTE_BYTES` bytes and the room of the
/// events.
pub const MIN_FRAME_ARENA_BYTES: u32 = 64 * 1024;
/// Protocol hard upper limit for the Ephemeral Frame Arena (16 MB).
pub const MAX_FRAME_ARENA_BYTES: u32 = 16 * 1024 * 1024;
/// Protocol hard upper limit for the Persistent App Heap (64 MB).
pub const MAX_HEAP_BYTES: u32 = 64 * 1024 * 1024;
/// Maximum valid `.nak` file size in bytes across header, code/rodata, data/bss, and trailing TLV caps.
pub const MAX_IMAGE_BYTES: u64 = core::mem::size_of::<NakHeader>() as u64
    + MAX_CODE_RODATA_BYTES as u64
    + MAX_DATA_BSS_BYTES as u64
    + MAX_TRAILING_TLV_BYTES as u64;
/// Maximum valid `.sym` symbol table file size in bytes (matching `MAX_CODE_RODATA_BYTES`).
pub const MAX_SYM_BYTES: u64 = MAX_CODE_RODATA_BYTES as u64;
/// Minimum byte length of an encoded asset index, its magic and its entry count.
pub const MIN_ASSET_INDEX_BYTES: u32 = 8;
/// Maximum byte length of an encoded asset index.
pub const MAX_ASSET_INDEX_BYTES: u32 = 128 << 20;
const FNV128_OFFSET_BASIS: u128 = 0x6c62_272e_07bb_0142_62b8_2175_6295_c58d;
const FNV128_PRIME: u128 = 0x0000_0000_0100_0000_0000_0000_0000_013b;

/// ABI version, app identity, runtime sizes, title and description that `nak_main!` places in the non-alloc
/// `.nak_manifest` ELF section for `nak-pack`. The title and the description are UTF-8 padded with zero bytes, and an
/// all zero field holds none.
#[rustfmt::skip]
#[repr(C, align(4))]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NakManifestSection {
    /// The ABI the guest was built against, copied into `NakHeader::abi_version` (`MIN_ABI_VERSION..=ABI_VERSION` of
    /// the `nak-pack` that packs it).
    pub abi_version      : u32,
    /// Sixteen-byte application identifier copied into `NakHeader`.
    pub app_id           : [u8; 16],
    /// Application version number copied into `NakHeader` (must be below `0xFFFF_FFFF`).
    pub app_version      : u32,
    /// Requested capability bitmask copied into `NakHeader` (must stay within `KNOWN_PERMISSIONS_MASK`).
    pub permissions      : u32,
    /// Guest call stack size in bytes (16 KB multiple up to `MAX_STACK_BYTES`).
    pub stack_size       : u32,
    /// Guest Ephemeral Frame Arena size in bytes (16 KB multiple up to `MAX_FRAME_ARENA_BYTES`, at least
    /// `MIN_FRAME_ARENA_BYTES`).
    pub frame_arena_size : u32,
    /// Guest Persistent App Heap size in bytes (0 or 16 KB multiple up to `MAX_HEAP_BYTES`).
    pub heap_size        : u32,
    /// The `MANIFEST_*` bits of the app (must stay within `KNOWN_MANIFEST_FLAGS`).
    pub flags            : u32,
    /// UTF-8 application title padded with trailing zero bytes (all zero when unset).
    pub title            : [u8; MAX_TITLE_BYTES],
    /// UTF-8 application description padded with trailing zero bytes (all zero when unset).
    pub description      : [u8; MAX_DESCRIPTION_BYTES],
}

impl NakManifestSection {
    /// The manifest of `app_id` built against `ABI_VERSION`, with version 1, no permissions, the default sizes and no
    /// title or description.
    pub const fn new(app_id: [u8; 16]) -> Self {
        Self {
            abi_version: ABI_VERSION as u32,
            app_id,
            app_version: 1,
            permissions: 0,
            stack_size: DEFAULT_STACK_BYTES,
            frame_arena_size: DEFAULT_FRAME_ARENA_BYTES,
            heap_size: DEFAULT_HEAP_BYTES,
            flags: 0,
            title: [0; MAX_TITLE_BYTES],
            description: [0; MAX_DESCRIPTION_BYTES],
        }
    }

    /// Sets `app_version` on the manifest.
    pub const fn app_version(mut self, app_version: u32) -> Self {
        self.app_version = app_version;
        self
    }

    /// Sets the `permissions` bitmask on the manifest.
    pub const fn permissions(mut self, permissions: u32) -> Self {
        self.permissions = permissions;
        self
    }

    /// Sets the guest call `stack_size` in bytes.
    pub const fn stack_size(mut self, stack_size: u32) -> Self {
        self.stack_size = stack_size;
        self
    }

    /// Sets the guest `frame_arena_size` in bytes.
    pub const fn frame_arena_size(mut self, frame_arena_size: u32) -> Self {
        self.frame_arena_size = frame_arena_size;
        self
    }

    /// Sets the guest persistent `heap_size` in bytes.
    pub const fn heap_size(mut self, heap_size: u32) -> Self {
        self.heap_size = heap_size;
        self
    }

    /// Sets or clears `MANIFEST_PREFETCH_ROUTE`.
    pub const fn prefetch_route(mut self, is_on: bool) -> Self {
        self.flags = if is_on {
            self.flags | MANIFEST_PREFETCH_ROUTE
        } else {
            self.flags & !MANIFEST_PREFETCH_ROUTE
        };
        self
    }

    /// Sets or clears `MANIFEST_PREFERS_APP_MODE`.
    pub const fn prefers_app_mode(mut self, is_on: bool) -> Self {
        self.flags = if is_on {
            self.flags | MANIFEST_PREFERS_APP_MODE
        } else {
            self.flags & !MANIFEST_PREFERS_APP_MODE
        };
        self
    }

    /// Fails the build of the guest when `title` is empty, longer than `MAX_TITLE_BYTES` or holds a character that
    /// `is_forbidden_metadata_char` rejects.
    pub const fn title(mut self, title: &str) -> Self {
        write_padded_metadata(&mut self.title, title);
        self
    }

    /// Fails the build of the guest when `description` is empty, longer than `MAX_DESCRIPTION_BYTES` or holds a
    /// character that `is_forbidden_metadata_char` rejects.
    pub const fn description(mut self, description: &str) -> Self {
        write_padded_metadata(&mut self.description, description);
        self
    }
}

/// The value of a `TLV_TAG_ASSET_INDEX` record in little-endian bytes, which binds the asset index of an app and the
/// assets it lists to the signature of the image.
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct AssetIndexRecord {
    /// The bytes of every trailing TLV record of the image, this one included, so a reader finds where the image ends.
    pub tlv_total_bytes: u32,
    /// The bytes of the asset index, `MIN_ASSET_INDEX_BYTES..=MAX_ASSET_INDEX_BYTES`.
    pub index_bytes: u32,
    /// Total byte size across all assets in the index.
    pub assets_total_bytes: u64,
    /// The SHA-256 of the asset index.
    pub index_sha256: [u8; 32],
}

/// The `app_id` of the binary `name`, its FNV-1a 128 hash in little-endian bytes. `nak_main!` writes it for the name of
/// the Rust binary, and `nak-pack` writes it for the file stem of an ELF whose manifest holds an `app_id` of zeros.
pub const fn calculate_app_id(name: &str) -> [u8; 16] {
    let mut rest = name.as_bytes();
    let mut hash = FNV128_OFFSET_BASIS;
    while let [byte, tail @ ..] = rest {
        hash ^= *byte as u128;
        hash = hash.wrapping_mul(FNV128_PRIME);
        rest = tail;
    }
    hash.to_le_bytes()
}

/// Why a title or a description of an app fails validation.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum MetadataTextError {
    /// Metadata string had zero bytes.
    Empty,
    /// Metadata string exceeded `MAX_TITLE_BYTES` or `MAX_DESCRIPTION_BYTES` (carries byte length).
    TooLong(usize),
    /// Metadata bytes were invalid UTF-8.
    InvalidUtf8,
    /// Metadata contained a control, BiDi, separator, private-use, or invisible formatting character rejected by
    /// `is_forbidden_metadata_char`.
    ForbiddenChar(char),
    /// Zero-padded manifest field had nonzero bytes after the first NUL terminator.
    BytesAfterNul,
}

impl fmt::Display for MetadataTextError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("is empty"),
            Self::TooLong(len) => write!(f, "is {len} bytes long, above its limit"),
            Self::InvalidUtf8 => f.write_str("is not valid UTF-8"),
            Self::ForbiddenChar(ch) => write!(f, "holds the character U+{:04X}, which nak refuses", u32::from(*ch)),
            Self::BytesAfterNul => f.write_str("holds bytes after its terminating zero byte"),
        }
    }
}

/// Fixed 160-byte header at the start of every `.nak` binary image.
// @SECURITY `signature` covers `SIG_DOMAIN`, `NakHeader[0..96]` (including `permissions`, `app_id`,
// `app_version`, and all per-section sizes), the SHA-256 of the payload and the trailing TLV records.
#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Debug, PartialEq, Eq, Pod, Zeroable)]
pub struct NakHeader {
    /// Four-byte file magic, must equal `NAK_MAGIC`.
    pub magic            : [u8; 4],
    /// Guest ABI version, at least `MIN_ABI_VERSION`. Call `refuse_newer_abi` to enforce `ABI_VERSION`.
    pub abi_version      : u16,
    /// Reserved header flags bitmask, must be `0`.
    pub flags            : u16,
    /// Requested guest capability bitmask, where a bit outside `KNOWN_PERMISSIONS_MASK` is not granted.
    pub permissions      : u32,
    /// Publisher-assigned application version (`0..0xFFFF_FFFF`).
    pub app_version      : u32,
    /// Sixteen-byte application identifier.
    pub app_id           : [u8; 16],
    /// 4-byte-aligned offset of the `render()` entry point within `.text` (`< code_size`).
    pub entry_offset     : u32,
    /// Byte length of the rv32im `.text` payload (4-byte multiple, at least 4).
    pub code_size        : u32,
    /// Byte length of the read-only `.rodata` payload.
    pub rodata_size      : u32,
    /// Byte length of the initialized read-write `.data` payload.
    pub data_size        : u32,
    /// Byte length of zero-initialized `.bss` memory appended after `.data`.
    pub bss_size         : u32,
    /// Guest call stack size in bytes (`OS_PAGE_BYTES..=MAX_STACK_BYTES`, page multiple).
    pub stack_size       : u32,
    /// Ephemeral Frame Arena size in bytes (`MIN_FRAME_ARENA_BYTES..=MAX_FRAME_ARENA_BYTES`, page multiple).
    pub frame_arena_size : u32,
    /// Persistent App Heap size in bytes (`0..=MAX_HEAP_BYTES`, page multiple).
    pub heap_size        : u32,
    /// Ed25519 publisher public key that signs this image (at byte offset 64).
    pub pubkey           : [u8; 32],
    /// Ed25519 signature over `SIG_DOMAIN`, `NakHeader[0..96]`, payload SHA-256, and trailing TLV.
    pub signature        : [u8; 64],
}

/// Rejection reasons for a `NakHeader` whose sizes violate the protocol caps or alignment rules.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum HeaderError {
    /// Leading 4 bytes did not match `NAK_MAGIC`.
    BadMagic,
    /// `abi_version` fell outside `MIN_ABI_VERSION..=ABI_VERSION`.
    UnsupportedAbiVersion(u16),
    /// Header `flags` carried unknown nonzero bits.
    UnsupportedFlags(u16),
    /// Header `app_version` equaled the reserved sentinel `0xFFFF_FFFF`.
    InvalidAppVersion(u32),
    /// Combined `code_size + rodata_size` exceeded `MAX_CODE_RODATA_BYTES`.
    CodeRodataTooLarge,
    /// Combined `data_size + bss_size` exceeded `MAX_DATA_BSS_BYTES`.
    DataBssTooLarge,
    /// `code_size` was below 4 bytes or misaligned to 4 bytes.
    InvalidCodeSize(u32),
    /// `entry_offset` reached or passed `code_size` or was misaligned to 4 bytes.
    InvalidEntryOffset(u32),
    /// `stack_size` fell outside `OS_PAGE_BYTES..=MAX_STACK_BYTES` or was misaligned to `OS_PAGE_BYTES`.
    InvalidStackSize(u32),
    /// `frame_arena_size` fell outside `MIN_FRAME_ARENA_BYTES..=MAX_FRAME_ARENA_BYTES` or was misaligned to
    /// `OS_PAGE_BYTES`.
    InvalidFrameArenaSize(u32),
    /// `heap_size` exceeded `MAX_HEAP_BYTES` or was misaligned to `OS_PAGE_BYTES`.
    InvalidHeapSize(u32),
}

impl fmt::Display for HeaderError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadMagic => f.write_str("not a nak app"),
            Self::UnsupportedAbiVersion(version) if MIN_ABI_VERSION == ABI_VERSION => {
                write!(
                    f,
                    "built for ABI version {version}, and this build reads ABI version {ABI_VERSION}"
                )
            }
            Self::UnsupportedAbiVersion(version) => write!(
                f,
                "built for ABI version {version}, and this build reads ABI versions {MIN_ABI_VERSION} to {ABI_VERSION}"
            ),
            Self::UnsupportedFlags(flags) => write!(f, "its header sets the unknown flags 0x{flags:04x}"),
            Self::InvalidAppVersion(version) => write!(f, "its app version 0x{version:08x} is reserved"),
            Self::CodeRodataTooLarge => write!(f, "its code and read-only data exceed {MAX_CODE_RODATA_BYTES} bytes"),
            Self::DataBssTooLarge => write!(f, "its data and zeroed memory exceed {MAX_DATA_BSS_BYTES} bytes"),
            Self::InvalidCodeSize(size) => {
                write!(f, "its code size of {size} bytes is below 4 or is not a multiple of 4")
            }
            Self::InvalidEntryOffset(offset) => {
                write!(
                    f,
                    "its entry point at offset {offset} lies past its code or is not a multiple of 4"
                )
            }
            Self::InvalidStackSize(size) => write!(
                f,
                "its stack size of {size} bytes lies outside {OS_PAGE_BYTES} to {MAX_STACK_BYTES} or is not a multiple of {OS_PAGE_BYTES}"
            ),
            Self::InvalidFrameArenaSize(size) => write!(
                f,
                "its frame arena size of {size} bytes lies outside {MIN_FRAME_ARENA_BYTES} to {MAX_FRAME_ARENA_BYTES} or is not a multiple of {OS_PAGE_BYTES}"
            ),
            Self::InvalidHeapSize(size) => write!(
                f,
                "its heap size of {size} bytes exceeds {MAX_HEAP_BYTES} or is not a multiple of {OS_PAGE_BYTES}"
            ),
        }
    }
}

/// Why the bytes of a `.nak` image fail `parse_nak_envelope`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum EnvelopeError {
    /// Image buffer was shorter than the 160-byte `NakHeader`.
    TooShort {
        /// Actual input byte length.
        len: usize,
    },
    /// Embedded `NakHeader` failed `SectionLayout` validation.
    Header(HeaderError),
    /// Image buffer ended before the declared `code`, `.rodata`, and `.data` payload bytes.
    TruncatedPayload {
        /// Minimum byte length required by `NakHeader` section sizes.
        expected: u64,
        /// Actual input byte length.
        actual: u64,
    },
    /// Trailing TLV slice exceeded `MAX_TRAILING_TLV_BYTES`.
    TrailingTlvTooLarge(usize),
    /// A trailing TLV record was truncated mid-header or mid-value.
    MalformedTlv,
    /// A TLV record used reserved tag `0` (with or without `TLV_CRITICAL_BIT`).
    ReservedTlvTag(u16),
    /// A TLV tag was less than or equal to the preceding tag.
    NonAscendingTlvTag(u16),
    /// An unknown TLV tag set `TLV_CRITICAL_BIT` and must be rejected.
    UnsupportedCriticalTag(u16),
    /// `TLV_TAG_TITLE` payload failed metadata string validation.
    InvalidTitle(MetadataTextError),
    /// `TLV_TAG_DESCRIPTION` payload failed metadata string validation.
    InvalidDescription(MetadataTextError),
    /// `TLV_TAG_KEY_CHAIN` payload failed the shape of a key chain.
    InvalidKeyChain(ChainError),
    /// `TLV_TAG_PREFETCH_ROUTE` carried a value, where the record is empty.
    PrefetchRouteValue,
    /// `TLV_TAG_PREFERS_APP_MODE` carried a value, where the record is empty.
    PrefersAppModeValue,
    /// The value of a `TLV_TAG_SYM_HASH` record was not `SYM_HASH_BYTES` long (carries its byte length).
    InvalidSymHashSize(usize),
    /// The value of a `TLV_TAG_ASSET_INDEX` record was not `ASSET_INDEX_RECORD_BYTES` long (carries its byte length).
    InvalidAssetIndexSize(usize),
    /// A `TLV_TAG_ASSET_INDEX` record named an index outside `MIN_ASSET_INDEX_BYTES..=MAX_ASSET_INDEX_BYTES` (carries
    /// its `index_bytes`).
    InvalidAssetIndexBytes(u32),
    /// The `tlv_total_bytes` of a `TLV_TAG_ASSET_INDEX` record differed from the bytes of the trailing TLV records.
    AssetIndexTlvBytes {
        /// `AssetIndexRecord::tlv_total_bytes`.
        declared: u32,
        /// The bytes of the trailing TLV records.
        actual: usize,
    },
}

impl fmt::Display for EnvelopeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::TooShort { len: 0 } => f.write_str("an empty file"),
            Self::TooShort { len } => write!(
                f,
                "incomplete, its {len} bytes end inside a header of {} bytes",
                size_of::<NakHeader>()
            ),
            Self::Header(error) => error.fmt(f),
            Self::TruncatedPayload { expected, actual } => write!(f, "incomplete, {actual} of {expected} bytes"),
            Self::TrailingTlvTooLarge(len) => {
                write!(
                    f,
                    "its records after the code take {len} bytes, above {MAX_TRAILING_TLV_BYTES}"
                )
            }
            Self::MalformedTlv => f.write_str("incomplete, a record after its code is cut short"),
            Self::ReservedTlvTag(tag) => write!(f, "a record after its code has the reserved tag {tag}"),
            Self::NonAscendingTlvTag(tag) => write!(f, "its records after the code are out of order at tag {tag}"),
            Self::UnsupportedCriticalTag(tag) => {
                write!(
                    f,
                    "it holds a required record of tag 0x{tag:04x}, which this build does not know"
                )
            }
            Self::InvalidTitle(error) => write!(f, "its title {error}"),
            Self::InvalidDescription(error) => write!(f, "its description {error}"),
            Self::InvalidKeyChain(error) => write!(f, "its key chain {error}"),
            Self::PrefetchRouteValue => f.write_str("its prefetch record holds a value, and the format keeps it empty"),
            Self::PrefersAppModeValue => {
                f.write_str("its app mode record holds a value, and the format keeps it empty")
            }
            Self::InvalidSymHashSize(len) => {
                write!(
                    f,
                    "its symbol hash is {len} bytes long, and a symbol hash is {SYM_HASH_BYTES} bytes"
                )
            }
            Self::InvalidAssetIndexSize(len) => {
                write!(
                    f,
                    "its asset index record is {len} bytes long, and the record is {ASSET_INDEX_RECORD_BYTES} bytes"
                )
            }
            Self::InvalidAssetIndexBytes(len) => write!(
                f,
                "its asset index record names an index of {len} bytes, outside {MIN_ASSET_INDEX_BYTES} to {MAX_ASSET_INDEX_BYTES}"
            ),
            Self::AssetIndexTlvBytes { declared, actual } => write!(
                f,
                "its asset index record declares {declared} bytes of trailing TLV records, and the image has {actual}"
            ),
        }
    }
}

/// The parts of a `.nak` image that `parse_nak_envelope` checked, borrowed from the image.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
#[non_exhaustive]
pub struct NakEnvelope<'a> {
    /// Validated 160-byte `NakHeader` copied from the image prefix.
    pub header           : NakHeader,
    /// Derived 4 GB sandbox section offsets for this header.
    pub layout           : SectionLayout,
    /// Guest rv32im `.text` instruction bytes.
    pub code             : &'a [u8],
    /// Guest read-only `.rodata` bytes.
    pub rodata           : &'a [u8],
    /// Guest initialized `.data` bytes.
    pub data             : &'a [u8],
    /// The code, the `.rodata` and the `.data` bytes, whose SHA-256 the signed message holds.
    pub payload          : &'a [u8],
    /// The TLV records after the payload, signed as they are.
    pub trailing_tlv     : &'a [u8],
    /// Optional validated app title from `TLV_TAG_TITLE`.
    pub title            : Option<&'a str>,
    /// Optional validated app description from `TLV_TAG_DESCRIPTION`.
    pub description      : Option<&'a str>,
    /// Optional key chain from `TLV_TAG_KEY_CHAIN`, whose shape was checked and whose signatures were not.
    pub key_chain        : Option<&'a [u8]>,
    /// Whether the image carries `TLV_TAG_PREFETCH_ROUTE`.
    pub prefetches_route : bool,
    /// Whether the image carries `TLV_TAG_PREFERS_APP_MODE`.
    pub prefers_app_mode : bool,
    /// Optional SHA-256 of the `.sym` symbol table of this build from `TLV_TAG_SYM_HASH`.
    pub sym_hash         : Option<&'a [u8; SYM_HASH_BYTES]>,
    /// Optional asset index of the app from `TLV_TAG_ASSET_INDEX`.
    pub asset_index      : Option<AssetIndexRecord>,
}

/// Validated optional app metadata extracted from trailing TLV records by `parse_trailing_tlv`.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct TlvMetadata<'a> {
    /// App title from `TLV_TAG_TITLE`, if present.
    pub title            : Option<&'a str>,
    /// App description from `TLV_TAG_DESCRIPTION`, if present.
    pub description      : Option<&'a str>,
    /// Key chain from `TLV_TAG_KEY_CHAIN`, if present, with its shape checked and its signatures unverified.
    pub key_chain        : Option<&'a [u8]>,
    /// Whether `TLV_TAG_PREFETCH_ROUTE` is present.
    pub prefetches_route : bool,
    /// Whether `TLV_TAG_PREFERS_APP_MODE` is present.
    pub prefers_app_mode : bool,
    /// SHA-256 of the `.sym` symbol table from `TLV_TAG_SYM_HASH`, if present.
    pub sym_hash         : Option<&'a [u8; SYM_HASH_BYTES]>,
    /// Asset index of the app from `TLV_TAG_ASSET_INDEX`, if present.
    pub asset_index      : Option<AssetIndexRecord>,
}

/// The function of a `.sym` symbol table that `find_symbols` found for an address.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct FoundSymbol<'a> {
    /// The name of the function, printable ASCII that `is_symbol_name` accepts.
    pub name: &'a str,
    /// The bytes from the start of the function to the address.
    pub offset: u32,
    /// The bytes the function covers.
    pub size: u32,
}

/// Byte offsets of every guest section inside the 4 GB Arena, derived only from `NakHeader` sizes.
///
/// ```text
/// 0x0000_0000 .. 0x0001_0000          Null Guard
/// 0x0001_0000 .. rodata_offset        .text VMA (code lives in Host memory)
/// rodata_offset .. +rodata_size       .rodata (read-only)
/// [16 KB guard at least]
/// data_offset .. +data_bss_size       .data then .bss (read-write)
/// [64 KB guard at least]
/// frame_arena_offset .. +size         Ephemeral Frame Arena (FrameContext at the start)
/// [64 KB guard at least]
/// heap_offset .. +heap_size           Persistent App Heap
/// stack_offset .. STACK_TOP           Call Stack (sp starts at STACK_TOP)
/// STACK_TOP .. 2^32                   unmapped
/// ```
// @INVARIANT `.rodata` and `.data` VMAs are baked into guest code by the linker (`AUIPC`). `nak-sdk/link.x` places
// `.rodata` at `rodata_offset`, `.data` at `data_offset`, and `.bss` right after `.data` to match `SectionLayout`,
// and `nak-pack` verifies every section VMA against these offsets.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct SectionLayout {
    /// Guest virtual entry PC (`ARENA_CODE_OFFSET + entry_offset`).
    pub entry_pc           : u32,
    /// Guest virtual start address of `.rodata` (16 KB aligned).
    pub rodata_offset      : u32,
    /// Unrounded `.rodata` byte size from `NakHeader`.
    pub rodata_size        : u32,
    /// Guest virtual start address of `.data` (64 KB aligned, guarded from `.rodata`).
    pub data_offset        : u32,
    /// Combined `.data + .bss` byte size.
    pub data_bss_size      : u32,
    /// Lowest mapped guest address of the Call Stack (`STACK_TOP - stack_size`).
    pub stack_offset       : u32,
    /// Initial stack pointer and exclusive upper bound of the Call Stack (`STACK_TOP`).
    pub stack_top          : u32,
    /// Guest virtual start address of the Ephemeral Frame Arena (64 KB aligned).
    pub frame_arena_offset : u32,
    /// Ephemeral Frame Arena byte size (16 KB multiple of at least `MIN_FRAME_ARENA_BYTES`).
    pub frame_arena_size   : u32,
    /// Guest virtual start address of the Persistent App Heap (64 KB aligned).
    pub heap_offset        : u32,
    /// Persistent App Heap byte size (0 or 16 KB multiple).
    pub heap_size          : u32,
}

impl SectionLayout {
    /// Validates the fields, size caps, and alignment rules of `h`, then computes section offsets. Allows
    /// `abi_version > ABI_VERSION` so servers can serve newer apps. Callers that run, verify, or list apps also call
    /// `refuse_newer_abi`.
    pub const fn from_header(h: &NakHeader) -> Result<Self, HeaderError> {
        if !matches!(h.magic, NAK_MAGIC) {
            return Err(HeaderError::BadMagic);
        }
        if h.abi_version < MIN_ABI_VERSION {
            return Err(HeaderError::UnsupportedAbiVersion(h.abi_version));
        }
        if h.flags != 0 {
            return Err(HeaderError::UnsupportedFlags(h.flags));
        }
        if h.app_version == u32::MAX {
            return Err(HeaderError::InvalidAppVersion(h.app_version));
        }
        // @SECURITY Sums in `u64` so `code_size = 0xFFFF_F000, rodata_size = 0x2000` cannot wrap
        // a `u32` addition below the cap.
        if (h.code_size as u64) + (h.rodata_size as u64) > MAX_CODE_RODATA_BYTES as u64 {
            return Err(HeaderError::CodeRodataTooLarge);
        }
        if (h.data_size as u64) + (h.bss_size as u64) > MAX_DATA_BSS_BYTES as u64 {
            return Err(HeaderError::DataBssTooLarge);
        }
        if h.code_size < 4 || h.code_size & 3 != 0 {
            return Err(HeaderError::InvalidCodeSize(h.code_size));
        }
        if h.entry_offset >= h.code_size || h.entry_offset & 3 != 0 {
            return Err(HeaderError::InvalidEntryOffset(h.entry_offset));
        }
        if !is_page_multiple_in(h.stack_size, OS_PAGE_BYTES, MAX_STACK_BYTES) {
            return Err(HeaderError::InvalidStackSize(h.stack_size));
        }
        if !is_page_multiple_in(h.frame_arena_size, MIN_FRAME_ARENA_BYTES, MAX_FRAME_ARENA_BYTES) {
            return Err(HeaderError::InvalidFrameArenaSize(h.frame_arena_size));
        }
        if !is_page_multiple_in(h.heap_size, 0, MAX_HEAP_BYTES) {
            return Err(HeaderError::InvalidHeapSize(h.heap_size));
        }

        // @INVARIANT The caps above bound every offset below the stack under `2^27`, so this `u32` arithmetic cannot
        // overflow (proven at compile time by the worst-case header in the contract block).
        let rodata_offset = align_up(ARENA_CODE_OFFSET + h.code_size, OS_PAGE_BYTES);
        let rodata_end = rodata_offset + align_up(h.rodata_size, OS_PAGE_BYTES);
        let data_offset = align_up(rodata_end + OS_PAGE_BYTES, SHARED_SECTION_ALIGN);
        let data_bss_size = h.data_size + h.bss_size;
        let data_bss_end = data_offset + align_up(data_bss_size, OS_PAGE_BYTES);
        let frame_arena_offset = align_up(data_bss_end + SHARED_SECTION_ALIGN, SHARED_SECTION_ALIGN);
        let frame_arena_end = frame_arena_offset + h.frame_arena_size;
        let heap_offset = align_up(frame_arena_end + SHARED_SECTION_ALIGN, SHARED_SECTION_ALIGN);

        Ok(Self {
            entry_pc: ARENA_CODE_OFFSET + h.entry_offset,
            rodata_offset,
            rodata_size: h.rodata_size,
            data_offset,
            data_bss_size,
            stack_offset: STACK_TOP - h.stack_size,
            stack_top: STACK_TOP,
            frame_arena_offset,
            frame_arena_size: h.frame_arena_size,
            heap_offset,
            heap_size: h.heap_size,
        })
    }
}

/// Refuses a header whose `abi_version` is above `ABI_VERSION`. Callers that run, verify, or list apps call this
/// alongside `SectionLayout::from_header` or `parse_nak_envelope`.
pub const fn refuse_newer_abi(header: &NakHeader) -> Result<(), HeaderError> {
    if header.abi_version > ABI_VERSION {
        return Err(HeaderError::UnsupportedAbiVersion(header.abi_version));
    }
    Ok(())
}

/// Whether `ch` is a character a title or a description of an app does not hold. These are the C0 and C1 controls,
/// DEL, the line and paragraph separators, the interlinear annotation controls, the three Private Use ranges, where the
/// `icon::*` characters of the Host lie, and the `Default_Ignorable_Code_Point` characters of Unicode, which draw no
/// mark and hold the BiDi controls. The ignorable characters that emoji sequences and scripts need stay, the combining
/// grapheme joiner, the Mongolian free variation selectors, the zero width joiner and non-joiner, the variation selectors
/// and the tag characters. A check of confusable text that needs the font belongs to the display of the text.
pub const fn is_forbidden_metadata_char(ch: char) -> bool {
    matches!(
        ch,
        '\u{0000}'..='\u{001F}'
            | '\u{007F}'
            | '\u{0080}'..='\u{009F}'
            | '\u{00AD}'
            | '\u{061C}'
            | '\u{115F}'..='\u{1160}'
            | '\u{17B4}'..='\u{17B5}'
            | '\u{180E}'
            | '\u{200B}'
            | '\u{200E}'..='\u{200F}'
            | '\u{2028}'..='\u{202E}'
            | '\u{2060}'..='\u{206F}'
            | '\u{3164}'
            | '\u{FEFF}'
            | '\u{FFA0}'
            | '\u{FFF0}'..='\u{FFFB}'
            | '\u{1BCA0}'..='\u{1BCA3}'
            | '\u{1D173}'..='\u{1D17A}'
            | '\u{E0000}'..='\u{E001F}'
            | '\u{E0080}'..='\u{E00FF}'
            | '\u{E01F0}'..='\u{E0FFF}'
            | '\u{E000}'..='\u{F8FF}'
            | '\u{F0000}'..='\u{FFFFD}'
            | '\u{100000}'..='\u{10FFFD}'
    )
}

/// The text of `bytes` when it holds 1 to `max_len` bytes of UTF-8 with no character `is_forbidden_metadata_char` rejects.
pub const fn validate_metadata_str(bytes: &[u8], max_len: usize) -> Result<&str, MetadataTextError> {
    if bytes.is_empty() {
        return Err(MetadataTextError::Empty);
    }
    if bytes.len() > max_len {
        return Err(MetadataTextError::TooLong(bytes.len()));
    }
    let Ok(text) = core::str::from_utf8(bytes) else {
        return Err(MetadataTextError::InvalidUtf8);
    };
    let mut at = 0;
    while at < bytes.len() {
        let (ch, len) = decode_valid_char(bytes, at);
        if is_forbidden_metadata_char(ch) {
            return Err(MetadataTextError::ForbiddenChar(ch));
        }
        at += len;
    }
    Ok(text)
}

/// The text of a title or a description field of `NakManifestSection`, or `None` for an all zero field.
// @SECURITY Every byte after the first zero byte is zero too, so two manifests that show the same text never differ
// in hidden bytes.
#[expect(
    clippy::indexing_slicing,
    reason = "each loop condition keeps its index below field.len()"
)]
pub const fn parse_padded_metadata(field: &[u8]) -> Result<Option<&str>, MetadataTextError> {
    let mut len = 0;
    while len < field.len() && field[len] != 0 {
        len += 1;
    }
    let mut at = len;
    while at < field.len() {
        if field[at] != 0 {
            return Err(MetadataTextError::BytesAfterNul);
        }
        at += 1;
    }
    if len == 0 {
        return Ok(None);
    }
    match validate_metadata_str(field.split_at(len).0, field.len()) {
        Ok(text) => Ok(Some(text)),
        Err(error) => Err(error),
    }
}

/// Splits an untrusted `.nak` image into its header, payload sections, and trailing TLV records, checking header
/// fields, payload length, and TLV records without verifying the signature. An image with `abi_version > ABI_VERSION`
/// passes if it satisfies this build's header and TLV rules, and otherwise fails with
/// `HeaderError::UnsupportedAbiVersion`.
pub fn parse_nak_envelope(bytes: &[u8]) -> Result<NakEnvelope<'_>, EnvelopeError> {
    if bytes.iter().zip(NAK_MAGIC).any(|(byte, magic)| *byte != magic) {
        return Err(EnvelopeError::Header(HeaderError::BadMagic));
    }
    let Some((header_bytes, body)) = bytes.split_at_checked(size_of::<NakHeader>()) else {
        return Err(EnvelopeError::TooShort { len: bytes.len() });
    };
    // @SECURITY `pod_read_unaligned` copies out of the buffer, and `bytemuck::from_bytes` would panic on a network
    // buffer that is not aligned for the `u32` fields of `NakHeader`.
    let header: NakHeader = bytemuck::pod_read_unaligned(header_bytes);
    // Caps, flags, and TLV rules belong to `abi_version`, so report a newer ABI instead of this build's rule failure.
    let prefer_newer_abi = |error| refuse_newer_abi(&header).map_or_else(EnvelopeError::Header, |()| error);
    let layout = SectionLayout::from_header(&header)
        .map_err(EnvelopeError::Header)
        .map_err(prefer_newer_abi)?;
    let payload_end =
        size_of::<NakHeader>() as u64 + header.code_size as u64 + header.rodata_size as u64 + header.data_size as u64;
    let truncated = || EnvelopeError::TruncatedPayload {
        expected: payload_end,
        actual: bytes.len() as u64,
    };
    let (code, rest) = body.split_at_checked(header.code_size as usize).ok_or_else(truncated)?;
    let (rodata, rest) = rest
        .split_at_checked(header.rodata_size as usize)
        .ok_or_else(truncated)?;
    let (data, trailing_tlv) = rest.split_at_checked(header.data_size as usize).ok_or_else(truncated)?;
    let payload = body
        .get(..code.len() + rodata.len() + data.len())
        .ok_or_else(truncated)?;
    let metadata = parse_trailing_tlv(trailing_tlv).map_err(prefer_newer_abi)?;
    Ok(NakEnvelope {
        header,
        layout,
        code,
        rodata,
        data,
        payload,
        trailing_tlv,
        title: metadata.title,
        description: metadata.description,
        key_chain: metadata.key_chain,
        prefetches_route: metadata.prefetches_route,
        prefers_app_mode: metadata.prefers_app_mode,
        sym_hash: metadata.sym_hash,
        asset_index: metadata.asset_index,
    })
}

/// Parses and validates strictly ascending trailing TLV records up to `MAX_TRAILING_TLV_BYTES`, returning extracted
/// metadata.
pub fn parse_trailing_tlv(trailing_tlv: &[u8]) -> Result<TlvMetadata<'_>, EnvelopeError> {
    if trailing_tlv.len() > MAX_TRAILING_TLV_BYTES {
        return Err(EnvelopeError::TrailingTlvTooLarge(trailing_tlv.len()));
    }
    let mut metadata = TlvMetadata {
        title: None,
        description: None,
        key_chain: None,
        prefetches_route: false,
        prefers_app_mode: false,
        sym_hash: None,
        asset_index: None,
    };
    let mut previous_tag = 0;
    let mut records = trailing_tlv;
    while !records.is_empty() {
        let Some((record_header, rest)) = records.split_first_chunk::<TLV_HEADER_BYTES>() else {
            return Err(EnvelopeError::MalformedTlv);
        };
        let [tag_low, tag_high, len @ ..] = *record_header;
        let tag = u16::from_le_bytes([tag_low, tag_high]);
        let Some((value, rest)) = rest.split_at_checked(u32::from_le_bytes(len) as usize) else {
            return Err(EnvelopeError::MalformedTlv);
        };
        if (tag & !TLV_CRITICAL_BIT) == 0 {
            return Err(EnvelopeError::ReservedTlvTag(tag));
        }
        // @SECURITY Strictly ascending tags do not leave room for a second title that a reader taking the last one would show
        if tag <= previous_tag {
            return Err(EnvelopeError::NonAscendingTlvTag(tag));
        }
        previous_tag = tag;
        match tag {
            TLV_TAG_TITLE => {
                let text = validate_metadata_str(value, MAX_TITLE_BYTES);
                metadata.title = Some(text.map_err(EnvelopeError::InvalidTitle)?);
            }
            TLV_TAG_DESCRIPTION => {
                let text = validate_metadata_str(value, MAX_DESCRIPTION_BYTES);
                metadata.description = Some(text.map_err(EnvelopeError::InvalidDescription)?);
            }
            TLV_TAG_PREFETCH_ROUTE => {
                if !value.is_empty() {
                    return Err(EnvelopeError::PrefetchRouteValue);
                }
                metadata.prefetches_route = true;
            }
            TLV_TAG_SYM_HASH => {
                let hash = value.try_into();
                metadata.sym_hash = Some(hash.map_err(|_| EnvelopeError::InvalidSymHashSize(value.len()))?);
            }
            TLV_TAG_ASSET_INDEX => {
                metadata.asset_index = Some(parse_asset_index_record(value, trailing_tlv.len())?);
            }
            TLV_TAG_PREFERS_APP_MODE => {
                if !value.is_empty() {
                    return Err(EnvelopeError::PrefersAppModeValue);
                }
                metadata.prefers_app_mode = true;
            }
            TLV_TAG_KEY_CHAIN => {
                validate_chain_shape(value).map_err(EnvelopeError::InvalidKeyChain)?;
                metadata.key_chain = Some(value);
            }
            _ if (tag & TLV_CRITICAL_BIT) != 0 => {
                return Err(EnvelopeError::UnsupportedCriticalTag(tag));
            }
            _ => {}
        }
        records = rest;
    }
    Ok(metadata)
}

/// Writes the message that the Ed25519 signature of an image covers, `SIG_DOMAIN`, `header[0..96]`, `payload_hash`
/// and `trailing_tlv`, into `out`, and panics when `out` is other than `SIGNED_PREFIX_BYTES + trailing_tlv.len()` bytes.
pub fn write_signed_message(
    header: &NakHeader,
    payload_hash: &[u8; PAYLOAD_HASH_BYTES],
    trailing_tlv: &[u8],
    out: &mut [u8],
) {
    let (domain, rest) = out.split_at_mut(SIG_DOMAIN.len());
    let (signed_header, rest) = rest.split_at_mut(SIGNED_HEADER_BYTES);
    let (hash, tlv) = rest.split_at_mut(PAYLOAD_HASH_BYTES);
    domain.copy_from_slice(SIG_DOMAIN);
    #[expect(
        clippy::indexing_slicing,
        reason = "the signature of NakHeader starts at SIGNED_HEADER_BYTES"
    )]
    let header_bytes = &bytemuck::bytes_of(header)[..SIGNED_HEADER_BYTES];
    signed_header.copy_from_slice(header_bytes);
    hash.copy_from_slice(payload_hash);
    tlv.copy_from_slice(trailing_tlv);
}

/// Encodes the first `BUILD_ID_BYTES` of `signature` as lowercase ASCII hex, the build id of a crash banner.
pub fn encode_build_id_hex(signature: &[u8; 64]) -> [u8; 2 * BUILD_ID_BYTES] {
    let mut out = [0; 2 * BUILD_ID_BYTES];
    for (pair, &byte) in out.as_chunks_mut::<2>().0.iter_mut().zip(signature) {
        *pair = [encode_hex_nibble(byte >> 4), encode_hex_nibble(byte & 0xF)];
    }
    out
}

/// Whether `name` is a symbol name a `.sym` table may hold, one or more bytes of `SYM_NAME_BYTE_RANGE` with single
/// spaces between words and no space at either end.
// @SECURITY The publisher of the app writes the table, so a name with a control or BiDi byte, or with a run of spaces
// that lays out a sentence, does not reach the banner of the Host
pub fn is_symbol_name(name: &[u8]) -> bool {
    name.first().is_some_and(|&byte| byte != b' ')
        && name.last().is_some_and(|&byte| byte != b' ')
        && name.iter().all(|byte| SYM_NAME_BYTE_RANGE.contains(byte))
        && !name.windows(2).any(|pair| pair == b"  ")
}

/// Writes into `found[i]` the innermost function of a `.sym` symbol table whose range covers `pcs[i]`, or `None`, in
/// one pass over the table. A line that does not parse as `<hex addr> <dec size> <name>` with a name that
/// `is_symbol_name` accepts is skipped, and a table that is not UTF-8 finds no function. It does not check which build
/// the table belongs to, so the caller compares its SHA-256 with `NakEnvelope::sym_hash` first.
pub fn find_symbols<'a>(table: &'a [u8], pcs: &[u32], found: &mut [Option<FoundSymbol<'a>>]) {
    found.fill(None);
    let Ok(text) = core::str::from_utf8(table) else {
        return;
    };
    for symbol in text.lines().filter_map(parse_symbol_line) {
        for (&pc, kept) in pcs.iter().zip(found.iter_mut()) {
            let Some(offset) = pc.checked_sub(symbol.addr).filter(|&offset| offset < symbol.size) else {
                continue;
            };
            if kept.is_none_or(|kept| symbol.is_inside(kept.size, pc - kept.offset)) {
                *kept = Some(FoundSymbol {
                    name: symbol.name,
                    offset,
                    size: symbol.size,
                });
            }
        }
    }
}

fn parse_asset_index_record(value: &[u8], tlv_bytes: usize) -> Result<AssetIndexRecord, EnvelopeError> {
    if value.len() != ASSET_INDEX_RECORD_BYTES {
        return Err(EnvelopeError::InvalidAssetIndexSize(value.len()));
    }
    let record: AssetIndexRecord = bytemuck::pod_read_unaligned(value);
    if !(MIN_ASSET_INDEX_BYTES..=MAX_ASSET_INDEX_BYTES).contains(&record.index_bytes) {
        return Err(EnvelopeError::InvalidAssetIndexBytes(record.index_bytes));
    }
    if record.tlv_total_bytes as usize != tlv_bytes {
        return Err(EnvelopeError::AssetIndexTlvBytes {
            declared: record.tlv_total_bytes,
            actual: tlv_bytes,
        });
    }
    Ok(record)
}

const fn align_up(x: u32, alignment: u32) -> u32 {
    (x + (alignment - 1)) & !(alignment - 1)
}

const fn is_page_multiple_in(size: u32, min: u32, max: u32) -> bool {
    size >= min && size <= max && size.is_multiple_of(OS_PAGE_BYTES)
}

/// The character that starts at `bytes[at]` and its length in bytes, in text that is already valid UTF-8.
#[expect(
    clippy::indexing_slicing,
    reason = "the caller passes valid UTF-8 and the start of a character"
)]
const fn decode_valid_char(bytes: &[u8], at: usize) -> (char, usize) {
    let lead = bytes[at] as u32;
    let (len, mut code) = match lead {
        0x00..0x80 => (1, lead),
        0x80..0xE0 => (2, lead & 0x1F),
        0xE0..0xF0 => (3, lead & 0x0F),
        _ => (4, lead & 0x07),
    };
    let mut i = 1;
    while i < len {
        code = (code << 6) | (bytes[at + i] as u32 & 0x3F);
        i += 1;
    }
    match char::from_u32(code) {
        Some(ch) => (ch, len),
        None => (char::REPLACEMENT_CHARACTER, len),
    }
}

#[expect(
    clippy::panic,
    reason = "inside a const a panic fails the build of the guest with this text"
)]
#[expect(
    clippy::indexing_slicing,
    reason = "the loop condition and the test against bytes.len() bound each index"
)]
const fn write_padded_metadata(field: &mut [u8], text: &str) {
    if validate_metadata_str(text.as_bytes(), field.len()).is_err() {
        panic!(
            "metadata title or description must be non-empty UTF-8 within its byte limit and contain no control, BiDi, separator, private-use, or invisible formatting characters"
        );
    }
    let bytes = text.as_bytes();
    let mut i = 0;
    while i < field.len() {
        field[i] = if i < bytes.len() { bytes[i] } else { 0 };
        i += 1;
    }
}

#[derive(Copy, Clone)]
struct SymbolLine<'a> {
    addr: u32,
    size: u32,
    name: &'a str,
}

impl SymbolLine<'_> {
    fn is_inside(&self, other_size: u32, other_addr: u32) -> bool {
        self.size < other_size || (self.size == other_size && self.addr > other_addr)
    }
}

fn parse_symbol_line(line: &str) -> Option<SymbolLine<'_>> {
    let mut fields = line.splitn(3, ' ');
    let addr = u32::from_str_radix(fields.next()?, 16).ok()?;
    let size = fields.next()?.parse().ok().filter(|&size: &u32| size > 0)?;
    let name = fields.next().filter(|name| is_symbol_name(name.as_bytes()))?;
    Some(SymbolLine { addr, size, name })
}

#[expect(
    clippy::indexing_slicing,
    reason = "const evaluation checks every index when it builds the crate"
)]
const _: () = {
    use core::mem::{align_of, offset_of, size_of};

    // NakHeader is 160 bytes at the 4-byte alignment of its `u32` fields, with `pubkey` at 64 and `signature` at 96.
    assert!(size_of::<NakHeader>() == 160);
    assert!(align_of::<NakHeader>() == 4);
    assert!(offset_of!(NakHeader, magic) == 0);
    assert!(offset_of!(NakHeader, abi_version) == 4);
    assert!(offset_of!(NakHeader, flags) == 6);
    assert!(offset_of!(NakHeader, permissions) == 8);
    assert!(offset_of!(NakHeader, app_version) == 12);
    assert!(offset_of!(NakHeader, app_id) == 16);
    assert!(offset_of!(NakHeader, entry_offset) == 32);
    assert!(offset_of!(NakHeader, code_size) == 36);
    assert!(offset_of!(NakHeader, rodata_size) == 40);
    assert!(offset_of!(NakHeader, data_size) == 44);
    assert!(offset_of!(NakHeader, bss_size) == 48);
    assert!(offset_of!(NakHeader, stack_size) == 52);
    assert!(offset_of!(NakHeader, frame_arena_size) == 56);
    assert!(offset_of!(NakHeader, heap_size) == 60);
    assert!(offset_of!(NakHeader, pubkey) == CPU_CACHE_LINE_BYTES);
    assert!(offset_of!(NakHeader, signature) == SIGNED_HEADER_BYTES);

    // NakManifestSection is the 684 byte ELF metadata section that nak-pack reads unaligned
    assert!(size_of::<NakManifestSection>() == 684);
    assert!(align_of::<NakManifestSection>() == 4);
    assert!(offset_of!(NakManifestSection, abi_version) == 0);
    assert!(offset_of!(NakManifestSection, app_id) == 4);
    assert!(offset_of!(NakManifestSection, app_version) == 20);
    assert!(offset_of!(NakManifestSection, permissions) == 24);
    assert!(offset_of!(NakManifestSection, stack_size) == 28);
    assert!(offset_of!(NakManifestSection, frame_arena_size) == 32);
    assert!(offset_of!(NakManifestSection, heap_size) == 36);
    assert!(offset_of!(NakManifestSection, flags) == 40);
    assert!(offset_of!(NakManifestSection, title) == 44);
    assert!(offset_of!(NakManifestSection, description) == 172);
    assert!(SIGNED_PREFIX_BYTES == 135);

    // AssetIndexRecord is the 48 byte value of TLV_TAG_ASSET_INDEX, whose tag stays below the critical bit so a Host
    // of an earlier version skips it
    assert!(size_of::<AssetIndexRecord>() == ASSET_INDEX_RECORD_BYTES);
    assert!(offset_of!(AssetIndexRecord, tlv_total_bytes) == 0);
    assert!(offset_of!(AssetIndexRecord, index_bytes) == 4);
    assert!(offset_of!(AssetIndexRecord, assets_total_bytes) == 8);
    assert!(offset_of!(AssetIndexRecord, index_sha256) == 16);
    assert!(TLV_TAG_ASSET_INDEX & TLV_CRITICAL_BIT == 0);

    assert!(ARENA_CODE_OFFSET == SHARED_SECTION_ALIGN);
    assert!(SHARED_SECTION_ALIGN.is_multiple_of(OS_PAGE_BYTES));
    assert!(STACK_TOP.is_multiple_of(SHARED_SECTION_ALIGN));
    assert!(STACK_REGION_OFFSET & 0xFFF == 0);
    assert!((u32::MAX - STACK_TOP) as usize + 1 == 128 * 1024);

    // SectionLayout. The worst-case header (every cap maxed, worst 16 KB rounding of code and rodata) evaluates
    // without `u32` overflow, keeps the sections below the stack under `2^27` and clear of the stack region, and
    // three edge headers keep an unmapped page between .rodata and .data and 64 KB in front of the Frame Arena and heap.
    const fn has_unmapped_gaps(l: &SectionLayout) -> bool {
        let rodata_end = l.rodata_offset + align_up(l.rodata_size, OS_PAGE_BYTES);
        let data_bss_end = l.data_offset + align_up(l.data_bss_size, OS_PAGE_BYTES);
        let frame_arena_end = l.frame_arena_offset + l.frame_arena_size;
        l.data_offset >= rodata_end + OS_PAGE_BYTES
            && l.frame_arena_offset >= data_bss_end + SHARED_SECTION_ALIGN
            && l.heap_offset >= frame_arena_end + SHARED_SECTION_ALIGN
            && l.stack_offset >= l.heap_offset + l.heap_size + SHARED_SECTION_ALIGN
    }
    let base = NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        flags: 0,
        permissions: 0,
        app_version: 0,
        app_id: [0; 16],
        entry_offset: 0,
        code_size: 4,
        rodata_size: 0,
        data_size: 0,
        bss_size: 0,
        stack_size: OS_PAGE_BYTES,
        frame_arena_size: MIN_FRAME_ARENA_BYTES,
        heap_size: OS_PAGE_BYTES,
        pubkey: [0; 32],
        signature: [0; 64],
    };
    let max_header = NakHeader {
        rodata_size: MAX_CODE_RODATA_BYTES - 4,
        data_size: MAX_DATA_BSS_BYTES,
        stack_size: MAX_STACK_BYTES,
        frame_arena_size: MAX_FRAME_ARENA_BYTES,
        heap_size: MAX_HEAP_BYTES,
        ..base
    };
    match SectionLayout::from_header(&max_header) {
        Ok(l) => {
            assert!((l.heap_offset as u64) + (l.heap_size as u64) < (1 << 27));
            assert!(l.heap_offset + MAX_HEAP_BYTES + SHARED_SECTION_ALIGN <= STACK_REGION_OFFSET);
            assert!(l.stack_offset == STACK_REGION_OFFSET);
            assert!(has_unmapped_gaps(&l));
        }
        Err(_) => panic!("worst-case header must pass validation"),
    }
    let no_rodata = NakHeader { data_size: 4, ..base };
    let rodata_to_64k = NakHeader {
        rodata_size: 0xC000,
        data_size: 4,
        ..base
    };
    let no_data_bss = NakHeader { rodata_size: 4, ..base };
    let edges = [no_rodata, rodata_to_64k, no_data_bss];
    let mut i = 0;
    while i < edges.len() {
        match SectionLayout::from_header(&edges[i]) {
            Ok(l) => assert!(has_unmapped_gaps(&l)),
            Err(_) => panic!("every edge header must pass validation"),
        }
        i += 1;
    }
    match SectionLayout::from_header(&rodata_to_64k) {
        Ok(l) => assert!((l.rodata_offset + l.rodata_size).is_multiple_of(SHARED_SECTION_ALIGN)),
        Err(_) => panic!("the edge header must pass validation"),
    }

    assert!(MAX_IMAGE_BYTES <= u32::MAX as u64);
    assert!(MAX_SYM_BYTES <= u32::MAX as u64);
};

#[cfg(test)]
mod tests;
