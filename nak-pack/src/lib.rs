//! Packages an `rv32im` ELF32 binary into an Ed25519 signed `.nak` image with its title and description as signed
//! TLV records, the `.sym` symbol table of its functions and the `.nakidx` index of its assets, whose SHA-256 the signed
//! image holds, and reads the one-file `.nak` of an image with its index and its assets ([`one_file`]). The slot in a
//! `nak` binary that locates an appended app is [`bundle_slot`].
//! Rejects an ELF flagged for compressed instructions or a hardware float ABI and checks every allocatable section VMA
//! against `SectionLayout`.
#![warn(clippy::indexing_slicing)]

pub mod asset_index;
pub mod bundle_slot;
#[doc(hidden)]
pub mod header_walk;
pub mod includes;
pub mod one_file;
pub mod pages;
pub mod site;
pub mod viewer;

use std::ffi::CStr;
use std::fmt;
use std::fmt::Write as _;

use bytemuck::{Pod, Zeroable};
use ed25519_dalek::{Signature, Signer, SigningKey, VerifyingKey};
use miniz_oxide::deflate::compress_to_vec_zlib;
use miniz_oxide::inflate::stream::{InflateState, inflate};
use miniz_oxide::{DataFormat, MZFlush, MZStatus};
use sha2::{Digest, Sha256};

use nak_abi::delegation::{
    DelegationError, DelegationParams, DelegationSan, MAX_DELEGATION_CERT_BYTES, MAX_DELEGATION_TBS_BYTES,
    NO_EXPIRATION_SECS, encode_delegation_cert, encode_delegation_tbs, parse_delegation_cert,
};
use nak_abi::nak_file::{
    ARENA_CODE_OFFSET, AssetIndexRecord, EnvelopeError, HeaderError, KNOWN_MANIFEST_FLAGS, KNOWN_PERMISSIONS_MASK,
    MANIFEST_PREFERS_APP_MODE, MANIFEST_PREFETCH_ROUTE, MAX_DESCRIPTION_BYTES, MAX_SYM_BYTES, MAX_TITLE_BYTES,
    MIN_FRAME_ARENA_BYTES, MetadataTextError, NAK_MAGIC, NakEnvelope, NakHeader, NakManifestSection, OS_PAGE_BYTES,
    SIGNED_HEADER_BYTES, SIGNED_PREFIX_BYTES, SectionLayout, TLV_HEADER_BYTES, TLV_TAG_ASSET_INDEX,
    TLV_TAG_DESCRIPTION, TLV_TAG_KEY_CHAIN, TLV_TAG_PREFERS_APP_MODE, TLV_TAG_PREFETCH_ROUTE, TLV_TAG_SYM_HASH,
    TLV_TAG_TITLE, calculate_app_id, encode_build_id_hex, is_symbol_name, parse_nak_envelope, parse_padded_metadata,
    refuse_newer_abi, validate_metadata_str, write_signed_message,
};
use nak_abi::rotation::{
    ChainError, MAX_KEY_CHAIN_BYTES, MAX_KEY_ROTATIONS, MIN_KEY_CHAIN_BYTES, PublisherIdentity, build_rotation_message,
    validate_chain_signer, verify_key_chain,
};
use nak_abi::update::{
    ChangelogError, MAX_UPDATE_FILE_BYTES, MAX_UPDATE_MANIFEST_BYTES, MAX_UPDATE_MESSAGE_BYTES, MAX_UPDATE_TARGETS,
    ReleaseVersion, UpdateEndorsement, UpdateError, UpdateFields, UpdateTarget, build_endorsement_message,
    encode_update, parse_update, validate_changelog, validate_target, write_update_message,
};
use nak_abi::{ABI_VERSION, MIN_ABI_VERSION};

use crate::asset_index::{AssetIndex, AssetIndexError};
use crate::viewer::read_viewer_image;

const GUEST_TARGET: &str = "riscv32im-unknown-none-elf";
const ELF_MAGIC: [u8; 4] = [0x7F, b'E', b'L', b'F'];
const ELFCLASS32: u8 = 1;
const ELFDATA2LSB: u8 = 1;
const EM_RISCV: u16 = 243;
const EF_RISCV_RVC: u32 = 0x1;
const EF_RISCV_FLOAT_ABI: u32 = 0x6;
const SHT_SYMTAB: u32 = 2;
const SHT_NOBITS: u32 = 8;
const SHF_ALLOC: u32 = 0x2;
const STT_FUNC: u8 = 2;
const STB_LOCAL: u8 = 0;
const ALLOC_SECTIONS: [&[u8]; 4] = [b".text", b".rodata", b".data", b".bss"];
const SEED_BYTES: usize = 32;
const RUST_MANGLING_PREFIXES: [&str; 2] = ["_R", "_ZN"];
const ZLIB_LEVEL: u8 = 10;
const INFLATE_WINDOW_BYTES: usize = 1024 * 1024;
const MIB: u32 = 1024 * 1024;

pub struct Packed {
    pub image: Vec<u8>,
    /// The text of the `.sym` symbol table whose SHA-256 the image holds, or `None` for an ELF without functions.
    pub symbol_table: Option<String>,
    /// The asset index whose SHA-256 the image holds, from `PackOptions::asset_index`.
    pub asset_index: Option<Vec<u8>>,
}

/// Optional CLI title and description overrides replacing the values in the ELF `.nak_manifest` section.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, Default)]
pub struct PackOptions<'a> {
    pub title       : Option<&'a str>,
    pub description : Option<&'a str>,
    pub key_chain   : Option<&'a [u8]>,
    /// The name of the binary, whose `calculate_app_id` replaces an `app_id` of zeros in the manifest.
    pub binary_name : Option<&'a str>,
    /// The asset index of the app, which the image binds with a `TLV_TAG_ASSET_INDEX` record.
    pub asset_index : Option<&'a [u8]>,
}

impl Packed {
    pub fn header(&self) -> Option<NakHeader> {
        self.image
            .first_chunk::<{ size_of::<NakHeader>() }>()
            .map(|header_bytes| bytemuck::pod_read_unaligned(header_bytes))
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublisherKeyFile {
    pub seed: [u8; 32],
    pub chain: Vec<u8>,
    pub identity: PublisherIdentity,
}

impl PublisherKeyFile {
    pub fn key_chain(&self) -> Option<&[u8]> {
        (!self.chain.is_empty()).then_some(self.chain.as_slice())
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PackError {
    NotElf32Le,
    NotRiscv,
    CompressedInstructions,
    FloatAbi,
    UnknownAllocSection(String),
    MissingSection(&'static str),
    MissingManifest,
    MalformedElf(&'static str),
    ManifestSize(usize),
    ManifestAbiVersion(u32),
    ManifestFlags(u32),
    ManifestPermissions(u32),
    DuplicateSection(&'static str),
    InvalidEntry(u32),
    InvalidTitle(MetadataTextError),
    InvalidDescription(MetadataTextError),
    InvalidKeyChain(ChainError),
    Header(HeaderError),
    LayoutMismatch {
        section: &'static str,
        elf: u32,
        header: u32,
    },
    SymbolTableTooLarge {
        size: usize,
        limit: u64,
    },
    AssetIndex(AssetIndexError),
}

impl fmt::Display for PackError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::NotElf32Le => f.write_str("not a 32-bit little-endian ELF file"),
            Self::NotRiscv => write!(f, "not a RISC-V ELF, build for {GUEST_TARGET}"),
            Self::CompressedInstructions => write!(f, "holds compressed instructions, build for {GUEST_TARGET}"),
            Self::FloatAbi => write!(f, "uses a floating-point ABI, build for {GUEST_TARGET}"),
            Self::UnknownAllocSection(name) => {
                write!(
                    f,
                    "has the section {name}, which nak does not load, link with the link.x of nak-sdk"
                )
            }
            Self::MissingSection(name) => write!(f, "has no {name} section, link with the link.x of nak-sdk"),
            Self::MissingManifest => f.write_str("has no app manifest, declare the app with nak_sdk::nak_main!"),
            Self::MalformedElf(part) => write!(f, "is a malformed ELF file, its {part} does not parse"),
            Self::ManifestSize(size) => {
                write!(
                    f,
                    "has an app manifest of {size} bytes, which this nak-pack does not read"
                )
            }
            Self::ManifestAbiVersion(version) if MIN_ABI_VERSION == ABI_VERSION => write!(
                f,
                "was built for ABI version {version}, and this nak-pack packs ABI version {ABI_VERSION}"
            ),
            Self::ManifestAbiVersion(version) => write!(
                f,
                "was built for ABI version {version}, and this nak-pack packs ABI versions {MIN_ABI_VERSION} to {ABI_VERSION}"
            ),
            Self::ManifestFlags(flags) => {
                write!(
                    f,
                    "sets the unknown manifest flags 0x{:08x}",
                    flags & !KNOWN_MANIFEST_FLAGS
                )
            }
            Self::ManifestPermissions(permissions) => {
                write!(f, "asks for the unknown permissions 0x{permissions:08x}")
            }
            Self::DuplicateSection(name) => write!(f, "has the section {name} twice"),
            Self::InvalidEntry(entry) => {
                write!(
                    f,
                    "has its entry point at 0x{entry:08x}, outside its code or not a multiple of 4"
                )
            }
            Self::InvalidTitle(error) => write!(f, "has a title that {error}"),
            Self::InvalidDescription(error) => write!(f, "has a description that {error}"),
            Self::InvalidKeyChain(error) => write!(f, "gets a key chain that {error}"),
            Self::Header(error) => error.fmt(f),
            Self::LayoutMismatch { section, elf, header } => write!(
                f,
                "links {section} at 0x{elf:08x}, and nak places it at 0x{header:08x}, link with the link.x of nak-sdk"
            ),
            Self::SymbolTableTooLarge { size, limit } => {
                write!(f, "has a symbol table of {size} bytes, above {limit}")
            }
            Self::AssetIndex(error) => write!(f, "has an invalid asset index ({error})"),
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum VerifyError {
    Envelope(EnvelopeError),
    InvalidPublisherKey,
    BadSignature,
    InvalidKeyChain(ChainError),
}

impl fmt::Display for VerifyError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Envelope(error) => error.fmt(f),
            Self::InvalidPublisherKey => f.write_str("its publisher key is not a valid Ed25519 key"),
            Self::BadSignature => f.write_str("its signature does not verify"),
            Self::InvalidKeyChain(error) => write!(f, "its key chain {error}"),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum UpdateBuildError {
    Changelog(ChangelogError),
    ReleaseMismatch {
        release: ReleaseVersion,
        changelog: ReleaseVersion,
    },
    DuplicateTarget {
        triple: String,
    },
    FileTooLarge {
        triple: String,
    },
    NotZlib {
        triple: String,
    },
    InflatedTooLarge {
        triple: String,
        max_bytes: u32,
    },
    BytesAfterStream {
        triple: String,
        count: usize,
    },
    BadTarget {
        triple: String,
        error: UpdateError,
    },
    ChangelogTooLarge {
        changelog_zlib_bytes: usize,
        manifest_bytes: usize,
    },
    EndorsementEnded {
        not_after: u64,
    },
    ClockUnreadable {
        not_after: u64,
    },
    EndorsementOfAnotherKey,
    Format(UpdateError),
}

impl fmt::Display for UpdateBuildError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Changelog(error) => write!(f, "the changelog {error}"),
            Self::ReleaseMismatch { release, changelog } => write!(
                f,
                "the first release of the changelog is {changelog}, and the release to sign is {release}"
            ),
            Self::DuplicateTarget { triple } => write!(f, "the file of {triple} is given twice"),
            Self::FileTooLarge { triple } => {
                write!(
                    f,
                    "the file of {triple} is larger than {} MiB",
                    MAX_UPDATE_FILE_BYTES / MIB
                )
            }
            Self::NotZlib { triple } => write!(f, "the file of {triple} is not a whole zlib stream"),
            Self::InflatedTooLarge { triple, max_bytes } => {
                write!(f, "the file of {triple} inflates past {max_bytes} bytes")
            }
            Self::BytesAfterStream { triple, count } => {
                write!(f, "the file of {triple} has {count} bytes after its zlib stream")
            }
            Self::BadTarget { triple, error } => write!(f, "the file of {triple} {error}"),
            Self::ChangelogTooLarge {
                changelog_zlib_bytes,
                manifest_bytes,
            } => write!(
                f,
                "the compressed changelog of {changelog_zlib_bytes} bytes makes the manifest {manifest_bytes} bytes, \
                 above {MAX_UPDATE_MANIFEST_BYTES}"
            ),
            Self::EndorsementEnded { not_after } => write!(f, "the endorsement ended at {not_after}"),
            Self::ClockUnreadable { not_after } => write!(
                f,
                "the endorsement ends at {not_after}, and the clock of this computer cannot be read"
            ),
            Self::EndorsementOfAnotherKey => f.write_str("the endorsement is signed for another signing key"),
            Self::Format(error) => write!(f, "the manifest {error}"),
        }
    }
}

/// An image whose signature and key chain verify, with the publisher the chain names.
#[derive(Copy, Clone, Debug)]
pub struct VerifiedImage<'a> {
    pub envelope: NakEnvelope<'a>,
    pub identity: PublisherIdentity,
}

#[derive(Copy, Clone, Debug)]
pub struct UpdateFile<'a> {
    pub triple: &'a str,
    pub zlib: &'a [u8],
}

#[derive(Clone, Debug)]
pub struct UnsignedUpdate<'a> {
    version: ReleaseVersion,
    targets: Vec<UpdateTarget<'a>>,
    changelog_zlib: Vec<u8>,
    endorsement: Option<UpdateEndorsement>,
}

/// The ELF must be linked with the `link.x` of `nak-sdk`, or the layout cross-check rejects it.
pub fn pack(elf: &[u8], seed: &[u8; 32]) -> Result<Packed, PackError> {
    pack_with_options(elf, seed, PackOptions::default())
}

/// Packages and signs `elf`, applying any title or description overrides in `options`.
pub fn pack_with_options(elf: &[u8], seed: &[u8; 32], options: PackOptions<'_>) -> Result<Packed, PackError> {
    let guest = parse_elf32(elf)?;
    if guest.manifest.flags & !KNOWN_MANIFEST_FLAGS != 0 {
        return Err(PackError::ManifestFlags(guest.manifest.flags));
    }
    if guest.manifest.permissions & !KNOWN_PERMISSIONS_MASK != 0 {
        return Err(PackError::ManifestPermissions(guest.manifest.permissions));
    }
    let title = parse_padded_metadata(&guest.manifest.title).map_err(PackError::InvalidTitle)?;
    let description = parse_padded_metadata(&guest.manifest.description).map_err(PackError::InvalidDescription)?;
    let signing_key = SigningKey::from_bytes(seed);
    let app_id = match options.binary_name {
        Some(name) if guest.manifest.app_id == [0; 16] => calculate_app_id(name),
        _ => guest.manifest.app_id,
    };
    let header = build_header(&guest, signing_key.verifying_key().to_bytes(), app_id)?;
    let symbol_table = format_symbol_table(&guest.symbols)?;
    let options = PackOptions {
        title: options.title.or(title),
        description: options.description.or(description),
        ..options
    };
    let image = build_image(&header, &guest);
    let flags = [MANIFEST_PREFETCH_ROUTE, MANIFEST_PREFERS_APP_MODE].map(|flag| guest.manifest.flags & flag != 0);
    sign_app(image, flags, symbol_table, &signing_key, options)
}

/// Packages and signs the embedded Markdown viewer using `options`, deriving `app_id` from `options.binary_name`.
#[expect(
    clippy::expect_used,
    reason = "the embedded viewer parses, as a test of `viewer` checks"
)]
pub fn pack_viewer(seed: &[u8; 32], app_version: u32, options: PackOptions<'_>) -> Result<Packed, PackError> {
    let viewer = read_viewer_image();
    let envelope = parse_nak_envelope(&viewer).expect("the embedded viewer parses");
    let signing_key = SigningKey::from_bytes(seed);
    let header = NakHeader {
        app_version,
        app_id: options.binary_name.map_or([0; 16], calculate_app_id),
        pubkey: signing_key.verifying_key().to_bytes(),
        ..envelope.header
    };
    SectionLayout::from_header(&header).map_err(PackError::Header)?;
    let image = [bytemuck::bytes_of(&header), envelope.payload].concat();
    let flags = [envelope.prefetches_route, envelope.prefers_app_mode];
    sign_app(image, flags, None, &signing_key, options)
}

/// Parses `image`, checks its Ed25519 signature with `verify_strict` over the message `pack` signs, and verifies the key
/// chain of the image from the genesis key of its publisher to the key that signed it.
pub fn verify_image(image: &[u8]) -> Result<VerifiedImage<'_>, VerifyError> {
    let envelope = parse_nak_envelope(image).map_err(VerifyError::Envelope)?;
    refuse_newer_abi(&envelope.header).map_err(|error| VerifyError::Envelope(EnvelopeError::Header(error)))?;
    let key = VerifyingKey::from_bytes(&envelope.header.pubkey).map_err(|_| VerifyError::InvalidPublisherKey)?;
    let signature = Signature::from_bytes(&envelope.header.signature);
    let mut message = vec![0; SIGNED_PREFIX_BYTES + envelope.trailing_tlv.len()];
    let payload_hash = Sha256::digest(envelope.payload).into();
    write_signed_message(&envelope.header, &payload_hash, envelope.trailing_tlv, &mut message);
    key.verify_strict(&message, &signature)
        .map_err(|_| VerifyError::BadSignature)?;
    let identity = match envelope.key_chain {
        Some(chain) => verify_ed25519_chain(chain, &envelope.header.pubkey).map_err(VerifyError::InvalidKeyChain)?,
        None => PublisherIdentity::unrotated(envelope.header.pubkey),
    };
    Ok(VerifiedImage { envelope, identity })
}

pub fn is_symbol_table_of(envelope: &NakEnvelope<'_>, table: &[u8]) -> bool {
    envelope
        .sym_hash
        .is_some_and(|hash| Sha256::digest(table)[..] == hash[..])
}

/// The first `BUILD_ID_BYTES` of the signature of an image in lowercase hex, the build id of the crash banner.
pub fn format_build_id(header: &NakHeader) -> String {
    encode_build_id_hex(&header.signature)
        .into_iter()
        .map(char::from)
        .collect()
}

/// Panics when the operating system random number generator fails.
#[expect(
    clippy::expect_used,
    reason = "a key cannot come from a system without a random number generator"
)]
pub fn generate_seed() -> [u8; 32] {
    let mut seed = [0; 32];
    getrandom::fill(&mut seed).expect("the operating system random number generator failed");
    seed
}

pub fn derive_pubkey(seed: &[u8; 32]) -> [u8; 32] {
    SigningKey::from_bytes(seed).verifying_key().to_bytes()
}

pub fn format_pubkey_hex(pubkey: &[u8; 32]) -> String {
    nak_abi::encode_pubkey_hex(pubkey).into_iter().map(char::from).collect()
}

pub fn parse_pubkey_hex(text: &str) -> Result<[u8; 32], String> {
    nak_abi::decode_pubkey_hex(text).map_err(|error| match error {
        nak_abi::PubkeyHexError::WrongLength(len) => {
            format!("expected 64 hex digits for public key, got {len} in '{text}'")
        }
        nak_abi::PubkeyHexError::InvalidHexDigit => {
            format!("public key '{text}' contains a non-hex character")
        }
        _ => format!("invalid public key '{text}'"),
    })
}

/// Reads a publisher key file, which holds a seed of 32 bytes and after a rotation the key chain that ends at the key
/// of the seed. Every link of the chain is verified, so a file cut inside its chain is refused when it is read.
pub fn parse_publisher_key_file(bytes: &[u8]) -> Result<PublisherKeyFile, String> {
    let length_error = || {
        format!(
            "expected {SEED_BYTES} bytes, or {SEED_BYTES} bytes followed by a key chain of {MIN_KEY_CHAIN_BYTES} to \
             {MAX_KEY_CHAIN_BYTES} bytes, got {}",
            bytes.len()
        )
    };
    let (seed, chain) = bytes.split_first_chunk::<SEED_BYTES>().ok_or_else(length_error)?;
    let active = derive_pubkey(seed);
    let identity = if chain.is_empty() {
        PublisherIdentity::unrotated(active)
    } else {
        verify_ed25519_chain(chain, &active).map_err(|error| match error {
            ChainError::BadLength(_) | ChainError::TooManyLinks(_) => length_error(),
            ChainError::ActiveMismatch => "its key chain ends at another key than the key of its seed".to_owned(),
            _ => format!("its key chain {error}"),
        })?
    };
    Ok(PublisherKeyFile {
        seed: *seed,
        chain: chain.to_vec(),
        identity,
    })
}

pub fn build_rotated_key_file(current: &PublisherKeyFile, new_seed: &[u8; 32]) -> Result<Vec<u8>, String> {
    let links = usize::from(current.identity.chain_len);
    if links >= MAX_KEY_ROTATIONS {
        return Err(format!(
            "its key chain holds {MAX_KEY_ROTATIONS} rotations, the limit of one chain"
        ));
    }
    let new_pubkey = derive_pubkey(new_seed);
    let message = build_rotation_message(&current.identity.genesis, links as u32 + 1, &new_pubkey);
    let signature = SigningKey::from_bytes(&current.seed).sign(&message);
    let chain = current.key_chain().unwrap_or(current.identity.genesis.as_slice());
    let file = [new_seed.as_slice(), chain, &new_pubkey, &signature.to_bytes()].concat();
    parse_publisher_key_file(&file)?;
    Ok(file)
}

/// Encodes and signs a canonical X.509v3 delegation certificate (`not_before` and `not_after` are Unix seconds).
pub fn build_delegation(
    publisher_key: &[u8; 32],
    serial: u64,
    not_before: u64,
    not_after: u64,
    server_pubkey: [u8; 32],
    sans: &[DelegationSan<'_>],
) -> Result<Vec<u8>, DelegationError> {
    build_delegation_with_chain(publisher_key, serial, not_before, not_after, server_pubkey, sans, None)
}

pub fn build_delegation_with_chain(
    publisher_key: &[u8; 32],
    serial: u64,
    not_before: u64,
    not_after: u64,
    server_pubkey: [u8; 32],
    sans: &[DelegationSan<'_>],
    key_chain: Option<&[u8]>,
) -> Result<Vec<u8>, DelegationError> {
    let signing_key = SigningKey::from_bytes(publisher_key);
    let params = DelegationParams {
        serial,
        not_before,
        not_after,
        publisher_pubkey: signing_key.verifying_key().to_bytes(),
        server_pubkey,
        sans,
        key_chain,
    };
    let mut tbs = [0; MAX_DELEGATION_TBS_BYTES];
    let tbs_len = encode_delegation_tbs(&params, &mut tbs)?;
    #[expect(
        clippy::indexing_slicing,
        reason = "encode_delegation_tbs returns a length it wrote into tbs"
    )]
    let tbs = &tbs[..tbs_len];
    let signature = signing_key.sign(tbs).to_bytes();
    let mut cert = vec![0; MAX_DELEGATION_CERT_BYTES];
    let cert_len = encode_delegation_cert(tbs, &signature, &mut cert)?;
    cert.truncate(cert_len);
    parse_delegation_cert(&cert)?;
    Ok(cert)
}

pub fn build_endorsement(endorser_seed: &[u8; 32], signer: &[u8; 32], not_after: u64) -> UpdateEndorsement {
    let endorser = derive_pubkey(endorser_seed);
    let message = build_endorsement_message(&endorser, signer, not_after);
    UpdateEndorsement {
        endorser,
        not_after,
        signature: SigningKey::from_bytes(endorser_seed).sign(&message).to_bytes(),
    }
}

/// `unix_secs` is `None` when the clock cannot be read, which refuses an endorsement that ends.
pub fn build_unsigned_update<'a>(
    release: ReleaseVersion,
    files: &[UpdateFile<'a>],
    changelog: &str,
    endorsement: Option<UpdateEndorsement>,
    unix_secs: Option<u64>,
) -> Result<UnsignedUpdate<'a>, UpdateBuildError> {
    if !(1..=MAX_UPDATE_TARGETS).contains(&files.len()) {
        return Err(UpdateBuildError::Format(UpdateError::TargetCount(files.len())));
    }
    let first_release = validate_changelog(changelog).map_err(UpdateBuildError::Changelog)?;
    if first_release != release {
        return Err(UpdateBuildError::ReleaseMismatch {
            release,
            changelog: first_release,
        });
    }
    if let Some(endorsement) = &endorsement {
        if endorsement.not_after > NO_EXPIRATION_SECS {
            return Err(UpdateBuildError::Format(UpdateError::NotAfterOutOfRange(
                endorsement.not_after,
            )));
        }
        validate_endorsement_end(endorsement.not_after, unix_secs)?;
    }
    for (index, file) in files.iter().enumerate() {
        if files.iter().take(index).any(|earlier| earlier.triple == file.triple) {
            return Err(UpdateBuildError::DuplicateTarget {
                triple: file.triple.to_owned(),
            });
        }
    }
    let targets = files
        .iter()
        .map(|file| build_update_target(file, MAX_UPDATE_FILE_BYTES))
        .collect::<Result<Vec<_>, _>>()?;
    let unsigned = UnsignedUpdate {
        version: release,
        targets,
        changelog_zlib: compress_to_vec_zlib(changelog.as_bytes(), ZLIB_LEVEL),
        endorsement,
    };
    encode_unsigned_update(&unsigned, [0; 32])?;
    Ok(unsigned)
}

pub fn sign_update_manifest(unsigned: &UnsignedUpdate<'_>, seed: &[u8; 32]) -> Result<Vec<u8>, UpdateBuildError> {
    let signing_key = SigningKey::from_bytes(seed);
    let signer = signing_key.verifying_key().to_bytes();
    if let Some(endorsement) = &unsigned.endorsement
        && !is_endorsement_of(endorsement, &signer)
    {
        return Err(UpdateBuildError::EndorsementOfAnotherKey);
    }
    let mut manifest = encode_unsigned_update(unsigned, signer)?;
    let mut message = vec![0; MAX_UPDATE_MESSAGE_BYTES];
    let message_len = write_update_message(&manifest, &mut message).map_err(UpdateBuildError::Format)?;
    message.truncate(message_len);
    manifest.extend_from_slice(&signing_key.sign(&message).to_bytes());
    parse_update(&manifest).map_err(UpdateBuildError::Format)?;
    Ok(manifest)
}

#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Elf32Ehdr {
    e_ident     : [u8; 16],
    e_type      : u16,
    e_machine   : u16,
    e_version   : u32,
    e_entry     : u32,
    e_phoff     : u32,
    e_shoff     : u32,
    e_flags     : u32,
    e_ehsize    : u16,
    e_phentsize : u16,
    e_phnum     : u16,
    e_shentsize : u16,
    e_shnum     : u16,
    e_shstrndx  : u16,
}

#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Elf32Shdr {
    sh_name      : u32,
    sh_type      : u32,
    sh_flags     : u32,
    sh_addr      : u32,
    sh_offset    : u32,
    sh_size      : u32,
    sh_link      : u32,
    sh_info      : u32,
    sh_addralign : u32,
    sh_entsize   : u32,
}

#[rustfmt::skip]
#[repr(C)]
#[derive(Copy, Clone, Pod, Zeroable)]
struct Elf32Sym {
    st_name  : u32,
    st_value : u32,
    st_size  : u32,
    st_info  : u8,
    st_other : u8,
    st_shndx : u16,
}

#[derive(Copy, Clone)]
struct Section<'a> {
    addr: u32,
    size: u32,
    bytes: &'a [u8],
}

struct Symbol {
    addr: u32,
    size: u32,
    name: String,
}

#[rustfmt::skip]
struct GuestElf<'a> {
    entry       : u32,
    text        : Section<'a>,
    rodata      : Option<Section<'a>>,
    data        : Option<Section<'a>>,
    bss         : Option<Section<'a>>,
    abi_version : u16,
    manifest    : NakManifestSection,
    symbols     : Vec<Symbol>,
}

fn parse_elf32(elf: &[u8]) -> Result<GuestElf<'_>, PackError> {
    let ehdr_bytes = elf.get(..size_of::<Elf32Ehdr>()).ok_or(PackError::NotElf32Le)?;
    let ehdr: Elf32Ehdr = bytemuck::pod_read_unaligned(ehdr_bytes);
    if ehdr.e_ident[..4] != ELF_MAGIC || ehdr.e_ident[4] != ELFCLASS32 || ehdr.e_ident[5] != ELFDATA2LSB {
        return Err(PackError::NotElf32Le);
    }
    if ehdr.e_machine != EM_RISCV {
        return Err(PackError::NotRiscv);
    }
    if ehdr.e_flags & EF_RISCV_RVC != 0 {
        return Err(PackError::CompressedInstructions);
    }
    if ehdr.e_flags & EF_RISCV_FLOAT_ABI != 0 {
        return Err(PackError::FloatAbi);
    }
    if usize::from(ehdr.e_shentsize) != size_of::<Elf32Shdr>() {
        return Err(PackError::MalformedElf("section entry size"));
    }

    let headers = (0..usize::from(ehdr.e_shnum))
        .map(|i| {
            let at = ehdr.e_shoff as usize + i * size_of::<Elf32Shdr>();
            read_pod(elf, at, "section table")
        })
        .collect::<Result<Vec<Elf32Shdr>, _>>()?;
    let names = headers
        .get(usize::from(ehdr.e_shstrndx))
        .ok_or(PackError::MalformedElf("section index"))
        .and_then(|h| read_section(elf, h))?
        .bytes;
    // A guest built for a newer ABI may break any later check, so its version is read before them
    let manifest_header =
        (headers.iter()).find(|h| read_name(names, h.sh_name, "string table").is_ok_and(|n| n == b".nak_manifest"));
    let abi_version = match manifest_header {
        Some(h) => Some(parse_manifest_abi(read_section(elf, h)?.bytes)?),
        None => None,
    };

    let (mut text, mut rodata, mut data, mut bss) = (None, None, None, None);
    let mut manifest = None;
    let mut symtab = None;
    for h in &headers {
        let name = read_name(names, h.sh_name, "string table")?;
        if h.sh_flags & SHF_ALLOC != 0 && !ALLOC_SECTIONS.contains(&name) {
            return Err(PackError::UnknownAllocSection(
                String::from_utf8_lossy(name).into_owned(),
            ));
        }
        let (slot, section) = match name {
            b".text" => (&mut text, ".text"),
            b".rodata" => (&mut rodata, ".rodata"),
            b".data" => (&mut data, ".data"),
            b".bss" => (&mut bss, ".bss"),
            b".nak_manifest" => (&mut manifest, ".nak_manifest"),
            _ => {
                if h.sh_type == SHT_SYMTAB {
                    symtab = Some(h);
                }
                continue;
            }
        };
        if slot.is_some() {
            return Err(PackError::DuplicateSection(section));
        }
        *slot = Some(read_section(elf, h)?);
    }

    let text = text.ok_or(PackError::MissingSection(".text"))?;
    let symbols = match symtab {
        Some(h) => {
            let strings = headers
                .get(h.sh_link as usize)
                .ok_or(PackError::MalformedElf("section index"))
                .and_then(|s| read_section(elf, s))?;
            collect_functions(read_section(elf, h)?.bytes, strings.bytes, &text)?
        }
        None => Vec::new(),
    };
    let manifest = manifest.ok_or(PackError::MissingManifest)?;
    let abi_version = abi_version.ok_or(PackError::MissingManifest)?;
    if manifest.size as usize != size_of::<NakManifestSection>() {
        return Err(PackError::ManifestSize(manifest.size as usize));
    }
    if manifest.bytes.len() != size_of::<NakManifestSection>() {
        return Err(PackError::MalformedElf("manifest bytes"));
    }
    let entry = ehdr.e_entry;
    if entry & 3 != 0 || entry < text.addr || u64::from(entry) >= u64::from(text.addr) + u64::from(text.size) {
        return Err(PackError::InvalidEntry(entry));
    }
    Ok(GuestElf {
        entry,
        text,
        rodata,
        data,
        bss,
        abi_version,
        manifest: bytemuck::pod_read_unaligned(manifest.bytes),
        symbols,
    })
}

fn parse_manifest_abi(bytes: &[u8]) -> Result<u16, PackError> {
    let word = bytes.first_chunk().map(|word| u32::from_le_bytes(*word));
    let word = word.ok_or(PackError::ManifestSize(bytes.len()))?;
    u16::try_from(word)
        .ok()
        .filter(|version| (MIN_ABI_VERSION..=ABI_VERSION).contains(version))
        .ok_or(PackError::ManifestAbiVersion(word))
}

fn build_header(guest: &GuestElf<'_>, pubkey: [u8; 32], app_id: [u8; 16]) -> Result<NakHeader, PackError> {
    validate_vma(".text", guest.text.addr, ARENA_CODE_OFFSET)?;
    let m = guest.manifest;
    let data_size = match (guest.data, guest.bss) {
        (Some(data), Some(bss)) => bss.addr.saturating_sub(data.addr).max(data.size),
        (Some(data), None) => data.size,
        (None, _) => 0,
    };
    let header = NakHeader {
        magic: NAK_MAGIC,
        abi_version: guest.abi_version,
        flags: 0,
        permissions: m.permissions,
        app_version: m.app_version,
        app_id,
        entry_offset: guest.entry - ARENA_CODE_OFFSET,
        code_size: guest.text.size,
        rodata_size: guest.rodata.map_or(0, |s| s.size),
        data_size,
        bss_size: guest.bss.map_or(0, |s| s.size),
        stack_size: round_up_to_page(m.stack_size),
        frame_arena_size: round_up_to_page(m.frame_arena_size).max(MIN_FRAME_ARENA_BYTES),
        heap_size: round_up_to_page(m.heap_size),
        pubkey,
        signature: [0; 64],
    };
    let layout = SectionLayout::from_header(&header).map_err(PackError::Header)?;
    if let Some(rodata) = guest.rodata {
        validate_vma(".rodata", rodata.addr, layout.rodata_offset)?;
    }
    if let Some(data) = guest.data {
        validate_vma(".data", data.addr, layout.data_offset)?;
    }
    if let Some(bss) = guest.bss {
        validate_vma(".bss", bss.addr, layout.data_offset + data_size)?;
    }
    Ok(header)
}

/// Concatenates `header` with zero-padded `.text`, `.rodata`, and `.data` sections.
fn build_image(header: &NakHeader, guest: &GuestElf<'_>) -> Vec<u8> {
    let sections = [
        (Some(guest.text), header.code_size),
        (guest.rodata, header.rodata_size),
        (guest.data, header.data_size),
    ];
    let mut image = bytemuck::bytes_of(header).to_vec();
    for (section, size) in sections {
        let end = image.len() + size as usize;
        image.extend_from_slice(section.map_or(&[], |section| section.bytes));
        image.resize(end, 0);
    }
    image
}

fn format_symbol_table(symbols: &[Symbol]) -> Result<Option<String>, PackError> {
    if symbols.is_empty() {
        return Ok(None);
    }
    let mut text = String::new();
    for s in symbols {
        let _ = writeln!(text, "{:08x} {} {}", s.addr, s.size, s.name);
    }
    if text.len() as u64 > MAX_SYM_BYTES {
        return Err(PackError::SymbolTableTooLarge {
            size: text.len(),
            limit: MAX_SYM_BYTES,
        });
    }
    Ok(Some(text))
}

fn sign_app(
    mut image: Vec<u8>,
    [prefetches_route, prefers_app_mode]: [bool; 2],
    symbol_table: Option<String>,
    signing_key: &SigningKey,
    options: PackOptions<'_>,
) -> Result<Packed, PackError> {
    if let Some(title) = options.title {
        validate_metadata_str(title.as_bytes(), MAX_TITLE_BYTES).map_err(PackError::InvalidTitle)?;
    }
    if let Some(description) = options.description {
        validate_metadata_str(description.as_bytes(), MAX_DESCRIPTION_BYTES).map_err(PackError::InvalidDescription)?;
    }
    if let Some(chain) = options.key_chain {
        validate_chain_signer(chain, &signing_key.verifying_key().to_bytes()).map_err(PackError::InvalidKeyChain)?;
    }
    let asset_record = options.asset_index.map(build_asset_index_record).transpose()?;
    let tlv_start = image.len();
    let sym_hash = symbol_table.as_ref().map(Sha256::digest);
    write_tlv_record(&mut image, TLV_TAG_TITLE, options.title.map(str::as_bytes));
    write_tlv_record(&mut image, TLV_TAG_DESCRIPTION, options.description.map(str::as_bytes));
    write_tlv_record(&mut image, TLV_TAG_PREFETCH_ROUTE, prefetches_route.then_some(&[][..]));
    write_tlv_record(&mut image, TLV_TAG_SYM_HASH, sym_hash.as_deref());
    let asset_record_at = image.len() + TLV_HEADER_BYTES;
    write_tlv_record(
        &mut image,
        TLV_TAG_ASSET_INDEX,
        asset_record.as_ref().map(bytemuck::bytes_of),
    );
    write_tlv_record(
        &mut image,
        TLV_TAG_PREFERS_APP_MODE,
        prefers_app_mode.then_some(&[][..]),
    );
    write_tlv_record(&mut image, TLV_TAG_KEY_CHAIN, options.key_chain);
    if asset_record.is_some() {
        let tlv_total_bytes = ((image.len() - tlv_start) as u32).to_le_bytes();
        #[expect(
            clippy::indexing_slicing,
            reason = "the record was written at asset_record_at a moment before"
        )]
        image[asset_record_at..asset_record_at + tlv_total_bytes.len()].copy_from_slice(&tlv_total_bytes);
    }
    sign_image(&mut image, signing_key);
    Ok(Packed {
        image,
        symbol_table,
        asset_index: options.asset_index.map(<[u8]>::to_vec),
    })
}

fn write_tlv_record(image: &mut Vec<u8>, tag: u16, value: Option<&[u8]>) {
    if let Some(value) = value {
        image.extend_from_slice(&tag.to_le_bytes());
        image.extend_from_slice(&(value.len() as u32).to_le_bytes());
        image.extend_from_slice(value);
    }
}

// The `tlv_total_bytes` of the record waits for the records after it, so `sign_app` writes it in place
fn build_asset_index_record(index: &[u8]) -> Result<AssetIndexRecord, PackError> {
    let parsed = AssetIndex::parse(index).map_err(PackError::AssetIndex)?;
    Ok(AssetIndexRecord {
        tlv_total_bytes: 0,
        index_bytes: index.len() as u32,
        assets_total_bytes: parsed.assets_total_bytes(),
        index_sha256: Sha256::digest(index).into(),
    })
}

/// Signs the message of `write_signed_message`, with the payload and the TLV records as `parse_nak_envelope` finds them.
#[expect(
    clippy::expect_used,
    reason = "sign_image signs an image that nak-pack built a moment before"
)]
fn sign_image(image: &mut [u8], key: &SigningKey) {
    let envelope = parse_nak_envelope(image).expect("an image nak-pack built parses");
    let mut message = vec![0; SIGNED_PREFIX_BYTES + envelope.trailing_tlv.len()];
    let payload_hash = Sha256::digest(envelope.payload).into();
    write_signed_message(&envelope.header, &payload_hash, envelope.trailing_tlv, &mut message);
    let signature = key.sign(&message);
    #[expect(clippy::indexing_slicing, reason = "parse_nak_envelope checked the whole header")]
    image[SIGNED_HEADER_BYTES..size_of::<NakHeader>()].copy_from_slice(&signature.to_bytes());
}

fn validate_vma(section: &'static str, elf: u32, header: u32) -> Result<(), PackError> {
    if elf == header {
        Ok(())
    } else {
        Err(PackError::LayoutMismatch { section, elf, header })
    }
}

fn collect_functions(symtab: &[u8], strings: &[u8], text: &Section<'_>) -> Result<Vec<Symbol>, PackError> {
    let text_end = u64::from(text.addr) + u64::from(text.size);
    let mut functions = Vec::new();
    let mut locals = Vec::new();
    for entry in symtab.as_chunks::<{ size_of::<Elf32Sym>() }>().0 {
        let sym: Elf32Sym = bytemuck::pod_read_unaligned(entry);
        let end = u64::from(sym.st_value) + u64::from(sym.st_size);
        let is_in_text = sym.st_value >= text.addr && end <= text_end;
        if sym.st_info & 0xF != STT_FUNC || sym.st_value & 3 != 0 || sym.st_size == 0 || !is_in_text {
            continue;
        }
        let Some(name) = format_symbol_name(read_name(strings, sym.st_name, "symbol name")?) else {
            continue;
        };
        let symbol = Symbol {
            addr: sym.st_value,
            size: sym.st_size,
            name,
        };
        if sym.st_info >> 4 == STB_LOCAL {
            locals.push(symbol);
        } else {
            functions.push(symbol);
        }
    }
    functions.append(&mut locals);
    // @INVARIANT Stable sort keeps global symbols ahead of local aliases at the same address so dedup retains globals
    functions.sort_by_key(|s| s.addr);
    functions.dedup_by_key(|s| s.addr);
    Ok(functions)
}

/// The name a `.sym` line holds for the ELF symbol `raw`, demangled without the crate hashes when it is a Rust name
/// that passes `is_symbol_name`, else `raw` itself when that passes, else `None`.
fn format_symbol_name(raw: &[u8]) -> Option<String> {
    let raw = str::from_utf8(raw).ok()?;
    let is_rust_name = RUST_MANGLING_PREFIXES.iter().any(|prefix| raw.starts_with(prefix));
    let demangled = is_rust_name
        .then(|| rustc_demangle::try_demangle(raw).ok())
        .flatten()
        .map(|name| format!("{name:#}"));
    match demangled {
        Some(name) if is_symbol_name(name.as_bytes()) => Some(name),
        _ => is_symbol_name(raw.as_bytes()).then(|| raw.to_owned()),
    }
}

fn read_section<'a>(elf: &'a [u8], h: &Elf32Shdr) -> Result<Section<'a>, PackError> {
    let bytes = if h.sh_type == SHT_NOBITS {
        &[]
    } else {
        let start = h.sh_offset as usize;
        elf.get(start..start + h.sh_size as usize)
            .ok_or(PackError::MalformedElf("section bytes"))?
    };
    Ok(Section {
        addr: h.sh_addr,
        size: h.sh_size,
        bytes,
    })
}

fn read_name<'a>(strings: &'a [u8], offset: u32, what: &'static str) -> Result<&'a [u8], PackError> {
    let tail = strings.get(offset as usize..).ok_or(PackError::MalformedElf(what))?;
    CStr::from_bytes_until_nul(tail)
        .map(CStr::to_bytes)
        .map_err(|_| PackError::MalformedElf(what))
}

fn read_pod<T: Pod>(bytes: &[u8], offset: usize, what: &'static str) -> Result<T, PackError> {
    bytes
        .get(offset..offset + size_of::<T>())
        .map(bytemuck::pod_read_unaligned)
        .ok_or(PackError::MalformedElf(what))
}

fn round_up_to_page(size: u32) -> u32 {
    size.checked_next_multiple_of(OS_PAGE_BYTES).unwrap_or(size)
}

fn verify_ed25519_chain(chain: &[u8], active: &[u8; 32]) -> Result<PublisherIdentity, ChainError> {
    verify_key_chain(chain, active, |signer, message, signature| {
        let signer = VerifyingKey::from_bytes(signer).map_err(|_| ChainError::InvalidKey)?;
        signer
            .verify_strict(message, &Signature::from_bytes(signature))
            .map_err(|_| ChainError::BadSignature)
    })
}

fn is_endorsement_of(endorsement: &UpdateEndorsement, signer: &[u8; 32]) -> bool {
    let message = build_endorsement_message(&endorsement.endorser, signer, endorsement.not_after);
    VerifyingKey::from_bytes(&endorsement.endorser).is_ok_and(|endorser| {
        endorser
            .verify_strict(&message, &Signature::from_bytes(&endorsement.signature))
            .is_ok()
    })
}

fn validate_endorsement_end(not_after: u64, unix_secs: Option<u64>) -> Result<(), UpdateBuildError> {
    match unix_secs {
        _ if not_after == NO_EXPIRATION_SECS => Ok(()),
        None => Err(UpdateBuildError::ClockUnreadable { not_after }),
        Some(now) if now >= not_after => Err(UpdateBuildError::EndorsementEnded { not_after }),
        Some(_) => Ok(()),
    }
}

fn build_update_target<'a>(
    file: &UpdateFile<'a>,
    max_inflated_bytes: u32,
) -> Result<UpdateTarget<'a>, UpdateBuildError> {
    let compressed_bytes = u32::try_from(file.zlib.len()).unwrap_or(u32::MAX);
    if compressed_bytes > MAX_UPDATE_FILE_BYTES {
        return Err(UpdateBuildError::FileTooLarge {
            triple: file.triple.to_owned(),
        });
    }
    let target = UpdateTarget {
        triple: file.triple,
        sha256: Sha256::digest(file.zlib).into(),
        inflated_bytes: calculate_inflated_size(file, max_inflated_bytes)?,
        compressed_bytes,
    };
    validate_target(&target).map_err(|error| UpdateBuildError::BadTarget {
        triple: file.triple.to_owned(),
        error,
    })?;
    Ok(target)
}

/// A file that a client would refuse fails here, so a release does not ship one.
fn calculate_inflated_size(file: &UpdateFile<'_>, max_bytes: u32) -> Result<u32, UpdateBuildError> {
    let mut state = InflateState::new_boxed(DataFormat::Zlib);
    let mut window = vec![0; INFLATE_WINDOW_BYTES];
    let mut rest = file.zlib;
    let mut inflated = 0_u64;
    loop {
        let step = inflate(&mut state, rest, &mut window, MZFlush::None);
        rest = rest.get(step.bytes_consumed..).unwrap_or_default();
        inflated += step.bytes_written as u64;
        if inflated > u64::from(max_bytes) {
            return Err(UpdateBuildError::InflatedTooLarge {
                triple: file.triple.to_owned(),
                max_bytes,
            });
        }
        match step.status {
            Ok(MZStatus::StreamEnd) => break,
            Ok(_) if step.bytes_consumed + step.bytes_written > 0 => {}
            _ => {
                return Err(UpdateBuildError::NotZlib {
                    triple: file.triple.to_owned(),
                });
            }
        }
    }
    if !rest.is_empty() {
        return Err(UpdateBuildError::BytesAfterStream {
            triple: file.triple.to_owned(),
            count: rest.len(),
        });
    }
    Ok(inflated as u32)
}

fn encode_unsigned_update(unsigned: &UnsignedUpdate<'_>, signer: [u8; 32]) -> Result<Vec<u8>, UpdateBuildError> {
    let fields = UpdateFields {
        version: unsigned.version,
        targets: &unsigned.targets,
        changelog_zlib: &unsigned.changelog_zlib,
        endorsement: unsigned.endorsement,
        signer,
    };
    let mut manifest = vec![0; MAX_UPDATE_MANIFEST_BYTES];
    let signed_len = encode_update(&fields, &mut manifest).map_err(|error| match error {
        UpdateError::TooLong(manifest_bytes) => UpdateBuildError::ChangelogTooLarge {
            changelog_zlib_bytes: unsigned.changelog_zlib.len(),
            manifest_bytes,
        },
        error => UpdateBuildError::Format(error),
    })?;
    manifest.truncate(signed_len);
    Ok(manifest)
}

#[cfg(test)]
mod tests {
    use std::fs;
    use std::mem::offset_of;
    use std::path::Path;
    use std::process::Command;

    use super::*;
    use crate::asset_index::{AssetEntry, encode_asset_index, verify_asset_index};
    use nak_abi::nak_file::{MAX_HEAP_BYTES, SYM_HASH_BYTES};

    const TEST_KEY: [u8; 32] = [0x15; 32];
    const GUESTS_DIR: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../guests");
    const GUEST_BIN_DIR: &str = "target/riscv32im-unknown-none-elf/release";
    const SYM_RECORD_BYTES: usize = TLV_HEADER_BYTES + SYM_HASH_BYTES;
    // The `len` field of the first entry of an index, behind the head and the end, the width and the height of its path
    const INDEX_ENTRY_LEN_AT: usize = 16;

    #[test]
    fn pack_rejects_rvc_float_abi_unknown_alloc_sections_bad_entry_and_layout_mismatch() {
        build_guests();
        let elf = read_guest_elf("hello");
        let word = |at: usize| read_u32(&elf, at);
        let names = find_section_header(&elf, ".shstrtab");
        let manifest = find_section_header(&elf, ".nak_manifest");
        let rodata = find_section_header(&elf, ".rodata");
        let sh_name = offset_of!(Elf32Shdr, sh_name);
        let manifest_name = word(names + offset_of!(Elf32Shdr, sh_offset)) + word(manifest + sh_name);
        let manifest_bytes = word(manifest + offset_of!(Elf32Shdr, sh_offset)) as usize;
        let rodata_addr = word(rodata + offset_of!(Elf32Shdr, sh_addr));
        let e_flags = offset_of!(Elf32Ehdr, e_flags);

        let rows = [
            (
                "RVC flag",
                e_flags,
                word(e_flags) | 0x1,
                PackError::CompressedInstructions,
            ),
            ("float ABI", e_flags, word(e_flags) | 0x4, PackError::FloatAbi),
            (
                "manifest marked SHF_ALLOC",
                manifest + offset_of!(Elf32Shdr, sh_flags),
                word(manifest + offset_of!(Elf32Shdr, sh_flags)) | 0x2,
                PackError::UnknownAllocSection(".nak_manifest".into()),
            ),
            (
                "manifest renamed",
                manifest_name as usize,
                u32::from_le_bytes(*b".xak"),
                PackError::MissingManifest,
            ),
            (
                "misaligned entry",
                offset_of!(Elf32Ehdr, e_entry),
                ARENA_CODE_OFFSET + 2,
                PackError::InvalidEntry(ARENA_CODE_OFFSET + 2),
            ),
            (
                ".rodata linked one page higher",
                rodata + offset_of!(Elf32Shdr, sh_addr),
                rodata_addr + OS_PAGE_BYTES,
                PackError::LayoutMismatch {
                    section: ".rodata",
                    elf: rodata_addr + OS_PAGE_BYTES,
                    header: rodata_addr,
                },
            ),
            (
                "heap above the cap",
                manifest_bytes + offset_of!(NakManifestSection, heap_size),
                MAX_HEAP_BYTES + OS_PAGE_BYTES,
                PackError::Header(HeaderError::InvalidHeapSize(MAX_HEAP_BYTES + OS_PAGE_BYTES)),
            ),
            (
                "a manifest built against a newer ABI",
                manifest_bytes + offset_of!(NakManifestSection, abi_version),
                u32::from(ABI_VERSION) + 1,
                PackError::ManifestAbiVersion(u32::from(ABI_VERSION) + 1),
            ),
            (
                "a manifest ABI that wraps to a known one in 16 bits",
                manifest_bytes + offset_of!(NakManifestSection, abi_version),
                0x1_0000 + u32::from(ABI_VERSION),
                PackError::ManifestAbiVersion(0x1_0000 + u32::from(ABI_VERSION)),
            ),
            (
                "a manifest of ABI 0",
                manifest_bytes + offset_of!(NakManifestSection, abi_version),
                0,
                PackError::ManifestAbiVersion(0),
            ),
            (
                "a permission the Host does not know",
                manifest_bytes + offset_of!(NakManifestSection, permissions),
                1,
                PackError::ManifestPermissions(1),
            ),
            (
                "a manifest of 36 bytes",
                manifest + offset_of!(Elf32Shdr, sh_size),
                36,
                PackError::ManifestSize(36),
            ),
            (
                ".shstrtab renamed to .rodata",
                names + sh_name,
                word(rodata + sh_name),
                PackError::DuplicateSection(".rodata"),
            ),
        ];
        for (name, at, value, expected) in rows {
            let mut patched = elf.clone();
            patched[at..at + 4].copy_from_slice(&value.to_le_bytes());
            assert_eq!(pack(&patched, &TEST_KEY).err(), Some(expected), "{name}");
        }
        let newer_abi = u32::from(ABI_VERSION) + 1;
        let mut newer = elf.clone();
        let abi_at = manifest_bytes + offset_of!(NakManifestSection, abi_version);
        newer[abi_at..abi_at + 4].copy_from_slice(&newer_abi.to_le_bytes());
        let size_at = manifest + offset_of!(Elf32Shdr, sh_size);
        newer[size_at..size_at + 4].copy_from_slice(&(size_of::<NakManifestSection>() as u32 + 4).to_le_bytes());
        assert_eq!(
            pack(&newer, &TEST_KEY).err(),
            Some(PackError::ManifestAbiVersion(newer_abi)),
            "a manifest of a newer ABI and another size"
        );
        assert_eq!(
            pack(&elf[..elf.len() / 2], &TEST_KEY).err(),
            Some(PackError::MalformedElf("section table")),
            "ELF cut to half its length"
        );
    }

    #[test]
    fn a_manifest_that_asks_for_a_frame_arena_below_the_minimum_packs_the_minimum() {
        build_guests();
        let mut elf = read_guest_elf("hello");
        let manifest = read_u32(
            &elf,
            find_section_header(&elf, ".nak_manifest") + offset_of!(Elf32Shdr, sh_offset),
        );
        let arena_at = manifest as usize + offset_of!(NakManifestSection, frame_arena_size);
        elf[arena_at..arena_at + 4].copy_from_slice(&OS_PAGE_BYTES.to_le_bytes());
        let image = pack(&elf, &TEST_KEY).unwrap().image;
        let header = parse_nak_envelope(&image).unwrap().header;
        assert_eq!(header.frame_arena_size, MIN_FRAME_ARENA_BYTES);
    }

    // Verifies signed TLV emission for manifest and CLI title/description fields, plus NUL-padding and BiDi checks.
    #[test]
    fn the_title_and_the_description_of_the_manifest_or_the_options_become_signed_tlv_records() {
        build_guests();
        let mut elf = read_guest_elf("hello");
        let manifest = read_u32(
            &elf,
            find_section_header(&elf, ".nak_manifest") + offset_of!(Elf32Shdr, sh_offset),
        );
        let title_at = manifest as usize + offset_of!(NakManifestSection, title);
        let description_at = manifest as usize + offset_of!(NakManifestSection, description);
        elf[title_at..title_at + MAX_TITLE_BYTES].fill(0);
        let mut titled = elf.clone();
        titled[title_at..title_at + 5].copy_from_slice(b"Hello");
        titled[description_at..description_at + 4].copy_from_slice(b"Demo");
        let read_back = |elf: &[u8], options: PackOptions<'_>| {
            let image = pack_with_options(elf, &TEST_KEY, options).unwrap().image;
            let envelope = parse_nak_envelope(&image).unwrap();
            let titles = envelope
                .title
                .map(str::to_owned)
                .zip(envelope.description.map(str::to_owned));
            (titles, envelope.trailing_tlv.len())
        };
        assert_eq!(
            read_back(&elf, PackOptions::default()),
            (None, SYM_RECORD_BYTES),
            "an ELF without a title"
        );
        let records = 2 * TLV_HEADER_BYTES + "Hello".len() + "Demo".len() + SYM_RECORD_BYTES;
        assert_eq!(
            read_back(&titled, PackOptions::default()),
            (Some(("Hello".to_owned(), "Demo".to_owned())), records),
            "the title and the description of the manifest"
        );
        let options = PackOptions {
            title: Some("Γεια"),
            ..PackOptions::default()
        };
        let records = 2 * TLV_HEADER_BYTES + "Γεια".len() + "Demo".len() + SYM_RECORD_BYTES;
        assert_eq!(
            read_back(&titled, options),
            (Some(("Γεια".to_owned(), "Demo".to_owned())), records),
            "an option over the title of the manifest"
        );

        let mut hidden = titled.clone();
        hidden[title_at + 7] = b'x';
        assert_eq!(
            pack(&hidden, &TEST_KEY).err(),
            Some(PackError::InvalidTitle(MetadataTextError::BytesAfterNul)),
            "a byte after the zero that ends the title of the manifest"
        );
        let options = PackOptions {
            description: Some("left\u{202E}right"),
            ..PackOptions::default()
        };
        assert_eq!(
            pack_with_options(&titled, &TEST_KEY, options).err(),
            Some(PackError::InvalidDescription(MetadataTextError::ForbiddenChar(
                '\u{202E}'
            ))),
            "a BiDi override in the description of the options"
        );
        let options = PackOptions {
            title: Some("Done \u{E00B}"),
            ..PackOptions::default()
        };
        assert_eq!(
            pack_with_options(&titled, &TEST_KEY, options).err(),
            Some(PackError::InvalidTitle(MetadataTextError::ForbiddenChar('\u{E00B}'))),
            "an icon of the Host in the title of the options"
        );
    }

    #[test]
    fn an_image_packed_with_a_key_chain_carries_it_and_a_chain_of_another_signing_key_is_refused() {
        build_guests();
        let elf = read_guest_elf("hello");
        let genesis = parse_publisher_key_file(&TEST_KEY).unwrap();
        let rotated = parse_publisher_key_file(&build_rotated_key_file(&genesis, &[0x40; 32]).unwrap()).unwrap();
        let options = PackOptions {
            key_chain: rotated.key_chain(),
            ..PackOptions::default()
        };
        let image = pack_with_options(&elf, &rotated.seed, options).unwrap().image;
        let envelope = parse_nak_envelope(&image).unwrap();
        assert_eq!(envelope.key_chain, rotated.key_chain());
        assert_eq!(envelope.header.pubkey, rotated.identity.active);
        assert_eq!(
            pack_with_options(&elf, &TEST_KEY, options).err(),
            Some(PackError::InvalidKeyChain(ChainError::ActiveMismatch))
        );
    }

    // Catches a pack that drops the record of the prefetch, writes it out of the ascending order of the tags, or
    // signs a manifest flag that a reader does not know
    #[test]
    fn the_prefetch_of_the_route_packs_an_empty_record_before_the_key_chain_and_an_unknown_flag_fails() {
        build_guests();
        let mut elf = read_guest_elf("hello");
        let manifest = read_u32(
            &elf,
            find_section_header(&elf, ".nak_manifest") + offset_of!(Elf32Shdr, sh_offset),
        );
        let flags_at = manifest as usize + offset_of!(NakManifestSection, flags);
        let description_at = manifest as usize + offset_of!(NakManifestSection, description);
        let genesis = parse_publisher_key_file(&TEST_KEY).unwrap();
        let rotated = parse_publisher_key_file(&build_rotated_key_file(&genesis, &[0x40; 32]).unwrap()).unwrap();
        let options = PackOptions {
            key_chain: rotated.key_chain(),
            ..PackOptions::default()
        };
        let title_at = manifest as usize + offset_of!(NakManifestSection, title);
        elf[title_at..title_at + MAX_TITLE_BYTES].fill(0);
        elf[title_at..title_at + 5].copy_from_slice(b"Hello");
        elf[description_at..description_at + MAX_DESCRIPTION_BYTES].fill(0);
        elf[description_at..description_at + 4].copy_from_slice(b"Demo");
        let plain = pack_with_options(&elf, &rotated.seed, options).unwrap().image;
        assert!(!parse_nak_envelope(&plain).unwrap().prefetches_route);

        elf[flags_at..flags_at + 4].copy_from_slice(&MANIFEST_PREFETCH_ROUTE.to_le_bytes());
        let image = pack_with_options(&elf, &rotated.seed, options).unwrap().image;
        let envelope = parse_nak_envelope(&image).unwrap();
        assert!(envelope.prefetches_route);
        assert_eq!(image.len(), plain.len() + TLV_HEADER_BYTES);
        let tags = collect_tlv_tags(envelope.trailing_tlv);
        let expected = [
            TLV_TAG_TITLE,
            TLV_TAG_DESCRIPTION,
            TLV_TAG_PREFETCH_ROUTE,
            TLV_TAG_SYM_HASH,
            TLV_TAG_KEY_CHAIN,
        ];
        assert_eq!(tags, expected);

        let unknown = MANIFEST_PREFETCH_ROUTE | 1 << KNOWN_MANIFEST_FLAGS.trailing_ones();
        elf[flags_at..flags_at + 4].copy_from_slice(&unknown.to_le_bytes());
        assert_eq!(pack(&elf, &TEST_KEY).err(), Some(PackError::ManifestFlags(unknown)));
    }

    // Catches a record written out of the ascending order of the tags, a `tlv_total_bytes` counted before the key chain
    // behind it, a record of other bytes than the index, and an index the parse refuses that reaches the signature
    #[test]
    fn an_asset_index_packs_a_signed_record_before_the_key_chain_that_counts_every_record() {
        build_guests();
        let elf = read_guest_elf("hello");
        let (packed, index) = pack_rotated_with_index(&elf);
        assert_eq!(packed.asset_index.as_deref(), Some(&index[..]));
        let envelope = verify_image(&packed.image).unwrap().envelope;
        let record = envelope.asset_index.unwrap();
        assert_eq!(record.tlv_total_bytes as usize, envelope.trailing_tlv.len());
        assert_eq!(record.assets_total_bytes, 4096);
        assert!(verify_asset_index(&record, &index).is_ok());
        let tags = collect_tlv_tags(envelope.trailing_tlv);
        assert!(
            tags.ends_with(&[TLV_TAG_SYM_HASH, TLV_TAG_ASSET_INDEX, TLV_TAG_KEY_CHAIN]),
            "{tags:?}"
        );
        let mut other = index.clone();
        other[INDEX_ENTRY_LEN_AT] ^= 1;
        assert_eq!(
            verify_asset_index(&record, &other).err(),
            Some(AssetIndexError::NotOfImage)
        );
        let trailing = [&index[..], b"/z"].concat();
        let options = PackOptions {
            asset_index: Some(&trailing),
            ..PackOptions::default()
        };
        assert_eq!(
            pack_with_options(&elf, &TEST_KEY, options).err(),
            Some(PackError::AssetIndex(AssetIndexError::TrailingBytes(2)))
        );
    }

    // Catches a pack that drops the record of app mode, writes it out of the ascending order of the tags, or leaves it
    // out of the count of the asset index
    #[test]
    fn the_preference_for_app_mode_packs_an_empty_record_after_the_asset_index_that_the_index_counts() {
        build_guests();
        let mut elf = read_guest_elf("hello");
        let manifest = read_u32(
            &elf,
            find_section_header(&elf, ".nak_manifest") + offset_of!(Elf32Shdr, sh_offset),
        );
        let flags_at = manifest as usize + offset_of!(NakManifestSection, flags);
        let plain = pack_rotated_with_index(&elf).0.image;
        assert!(!verify_image(&plain).unwrap().envelope.prefers_app_mode);

        elf[flags_at..flags_at + 4].copy_from_slice(&MANIFEST_PREFERS_APP_MODE.to_le_bytes());
        let image = pack_rotated_with_index(&elf).0.image;
        let envelope = verify_image(&image).unwrap().envelope;
        assert!(envelope.prefers_app_mode);
        assert!(!envelope.prefetches_route);
        assert_eq!(image.len(), plain.len() + TLV_HEADER_BYTES);
        let record = envelope.asset_index.unwrap();
        assert_eq!(record.tlv_total_bytes as usize, envelope.trailing_tlv.len());
        let tags = collect_tlv_tags(envelope.trailing_tlv);
        assert!(
            tags.ends_with(&[TLV_TAG_ASSET_INDEX, TLV_TAG_PREFERS_APP_MODE, TLV_TAG_KEY_CHAIN]),
            "{tags:?}"
        );
    }

    #[test]
    fn the_signed_image_holds_the_hash_of_its_symbol_table_and_an_elf_without_functions_gets_neither() {
        build_guests();
        let elf = read_guest_elf("hello");
        let packed = pack(&elf, &TEST_KEY).unwrap();
        let table = packed.symbol_table.expect("hello has functions");
        let envelope = verify_image(&packed.image).unwrap().envelope;
        assert!(is_symbol_table_of(&envelope, table.as_bytes()));
        let renamed = table.replacen("nak_render", "nak_paint", 1);
        assert_ne!(renamed, table);
        assert!(!is_symbol_table_of(&envelope, renamed.as_bytes()));

        let mut tampered = packed.image.clone();
        *tampered.last_mut().unwrap() ^= 1;
        assert_eq!(verify_image(&tampered).err(), Some(VerifyError::BadSignature));

        let symtab = find_section_header(&elf, ".symtab");
        let mut stripped = elf.clone();
        let sh_type = symtab + offset_of!(Elf32Shdr, sh_type);
        stripped[sh_type..sh_type + 4].copy_from_slice(&0u32.to_le_bytes());
        let bare = pack(&stripped, &TEST_KEY).unwrap();
        assert_eq!(bare.symbol_table, None);
        assert_eq!(verify_image(&bare.image).unwrap().envelope.sym_hash, None);
    }

    #[test]
    fn a_symbol_table_over_the_limit_fails_the_pack() {
        let name = "n".repeat(MAX_SYM_BYTES as usize / 2);
        let symbols = [0, 4].map(|addr| Symbol {
            addr: ARENA_CODE_OFFSET + addr,
            size: 4,
            name: name.clone(),
        });
        assert!(matches!(
            format_symbol_table(&symbols),
            Err(PackError::SymbolTableTooLarge {
                limit: MAX_SYM_BYTES,
                ..
            })
        ));
    }

    #[test]
    fn a_release_file_that_a_client_would_refuse_fails_the_manifest() {
        let binary = b"nak release binary".repeat(1000);
        let zlib = compress_to_vec_zlib(&binary, ZLIB_LEVEL);
        let triple = "x86_64-unknown-linux-gnu";
        let named = || triple.to_owned();
        let inflate = |zlib: &[u8], max_bytes: u32| {
            build_update_target(&UpdateFile { triple, zlib }, max_bytes).map(|target| target.inflated_bytes)
        };
        let binary_len = binary.len() as u32;
        assert_eq!(inflate(&zlib, binary_len), Ok(binary_len));
        assert_eq!(
            inflate(&zlib, binary_len - 1),
            Err(UpdateBuildError::InflatedTooLarge {
                triple: named(),
                max_bytes: binary_len - 1,
            })
        );
        let mut bad_checksum = zlib.clone();
        *bad_checksum.last_mut().unwrap() ^= 1;
        for (name, file) in [
            ("a cut stream", &zlib[..zlib.len() - 1]),
            ("a stream with a wrong Adler-32", &bad_checksum),
            ("the binary itself", &binary),
        ] {
            assert_eq!(
                inflate(file, MAX_UPDATE_FILE_BYTES),
                Err(UpdateBuildError::NotZlib { triple: named() }),
                "{name}"
            );
        }
        assert_eq!(
            inflate(&[zlib.as_slice(), &[0]].concat(), MAX_UPDATE_FILE_BYTES),
            Err(UpdateBuildError::BytesAfterStream {
                triple: named(),
                count: 1,
            })
        );
        assert_eq!(
            inflate(&compress_to_vec_zlib(&[], ZLIB_LEVEL), MAX_UPDATE_FILE_BYTES),
            Err(UpdateBuildError::BadTarget {
                triple: named(),
                error: UpdateError::FileSize(0),
            })
        );
        let past_the_cap = vec![0; MAX_UPDATE_FILE_BYTES as usize + 1];
        assert_eq!(
            inflate(&past_the_cap, MAX_UPDATE_FILE_BYTES),
            Err(UpdateBuildError::FileTooLarge { triple: named() })
        );
    }

    #[test]
    fn an_unsigned_update_refuses_another_release_a_doubled_file_an_ended_grant_and_a_changelog_past_the_manifest() {
        let version = ReleaseVersion::parse("0.2.0").unwrap();
        let changelog = "## v0.2.0 (2026-12-08)\n\n### Added\n\n- In-app updates\n";
        let zlib = compress_to_vec_zlib(b"nak", ZLIB_LEVEL);
        let file = UpdateFile {
            triple: "x86_64-pc-windows-msvc",
            zlib: &zlib,
        };
        let not_zlib = UpdateFile {
            triple: "x86_64-pc-windows-msvc",
            zlib: b"not zlib",
        };
        let grant = build_endorsement(&[0x33; 32], &derive_pubkey(&[0x35; 32]), 1000);
        let mut items = String::new();
        let mut state = 0x15_u64;
        while items.len() < 200_000 {
            state = state.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1);
            items.push_str(&format!("- {state:016x}\n"));
        }
        let long_changelog = format!("## v0.2.0 (2026-12-08)\n\n### Added\n\n{items}");
        let rows: [(&str, ReleaseVersion, &[UpdateFile<'_>], &str, _, _); 4] = [
            (
                "another release",
                ReleaseVersion::parse("0.2.1").unwrap(),
                &[file],
                changelog,
                None,
                Some(UpdateBuildError::ReleaseMismatch {
                    release: ReleaseVersion::parse("0.2.1").unwrap(),
                    changelog: version,
                }),
            ),
            (
                "a doubled file, before any inflate",
                version,
                &[not_zlib, not_zlib],
                changelog,
                None,
                Some(UpdateBuildError::DuplicateTarget {
                    triple: not_zlib.triple.to_owned(),
                }),
            ),
            (
                "an ended grant",
                version,
                &[file],
                changelog,
                Some(grant),
                Some(UpdateBuildError::EndorsementEnded { not_after: 1000 }),
            ),
            ("the release of the changelog", version, &[file], changelog, None, None),
        ];
        for (name, release, files, text, endorsement, expected) in rows {
            let outcome = build_unsigned_update(release, files, text, endorsement, Some(2000)).err();
            assert_eq!(outcome, expected, "{name}");
        }
        let overflow = build_unsigned_update(version, &[file], &long_changelog, None, None).err();
        assert!(
            matches!(overflow, Some(UpdateBuildError::ChangelogTooLarge { manifest_bytes, .. })
                if manifest_bytes > MAX_UPDATE_MANIFEST_BYTES),
            "{overflow:?}"
        );
    }

    #[test]
    fn an_unsigned_update_checks_the_target_count_and_the_range_of_an_endorsement_end_first() {
        let version = ReleaseVersion::parse("0.2.0").unwrap();
        let changelog = "## v0.2.0 (2026-12-08)\n\n### Added\n\n- In-app updates\n";
        let triples: Vec<String> = (0..=MAX_UPDATE_TARGETS)
            .map(|index| format!("target-{index}"))
            .collect();
        let not_zlib: Vec<UpdateFile<'_>> = triples
            .iter()
            .map(|triple| UpdateFile {
                triple,
                zlib: b"not zlib",
            })
            .collect();
        assert_eq!(
            build_unsigned_update(version, &not_zlib, changelog, None, None).err(),
            Some(UpdateBuildError::Format(UpdateError::TargetCount(
                MAX_UPDATE_TARGETS + 1
            )))
        );
        let zlib = compress_to_vec_zlib(b"nak", ZLIB_LEVEL);
        let file = UpdateFile {
            triple: "x86_64-pc-windows-msvc",
            zlib: &zlib,
        };
        let past_the_range = build_endorsement(&[0x33; 32], &derive_pubkey(&[0x31; 32]), NO_EXPIRATION_SECS + 1);
        for unix_secs in [None, Some(2000)] {
            assert_eq!(
                build_unsigned_update(version, &[file], changelog, Some(past_the_range), unix_secs).err(),
                Some(UpdateBuildError::Format(UpdateError::NotAfterOutOfRange(
                    NO_EXPIRATION_SECS + 1
                ))),
                "{unix_secs:?}"
            );
        }
    }

    #[test]
    fn a_rust_name_is_demangled_without_its_hash_and_a_name_that_fails_the_rule_keeps_its_mangled_form() {
        build_guests();
        let packed = pack(&read_guest_elf("crash"), &TEST_KEY).unwrap();
        let table = packed.symbol_table.expect("crash has functions");
        let names: Vec<&str> = table.lines().filter_map(|line| line.splitn(3, ' ').nth(2)).collect();
        assert!(names.contains(&"crash::write_through_null_pointer"), "{names:?}");
        assert!(names.contains(&"nak_render"), "{names:?}");
        assert!(
            !names
                .iter()
                .any(|name| name.starts_with("_ZN") || name.starts_with("_R")),
            "{names:?}"
        );

        let rows = [
            ("_ZN5crash5trace17h0123456789abcdefE", Some("crash::trace")),
            (
                "_ZN41_$LT$app..Card$u20$as$u20$app..Widget$GT$4draw17h0123456789abcdefE",
                Some("<app::Card as app::Widget>::draw"),
            ),
            ("_RNvCs1234_7mycrate3foo", Some("mycrate::foo")),
            ("_RNvCs1234_7mycrateu7caf_dma", Some("_RNvCs1234_7mycrateu7caf_dma")),
            (
                "_ZN3app13trailing$u20$17h0123456789abcdefE",
                Some("_ZN3app13trailing$u20$17h0123456789abcdefE"),
            ),
            ("memcpy", Some("memcpy")),
            ("RC4init", Some("RC4init")),
            (
                "ZN5crash5trace17h0123456789abcdefE",
                Some("ZN5crash5trace17h0123456789abcdefE"),
            ),
            ("bad\u{7}name", None),
        ];
        for (raw, expected) in rows {
            assert_eq!(format_symbol_name(raw.as_bytes()).as_deref(), expected, "{raw}");
        }
    }

    fn build_guests() {
        let output = Command::new(env!("CARGO"))
            .current_dir(GUESTS_DIR)
            .args(["build", "--release", "--offline"])
            .env("CARGO_INCREMENTAL", "0")
            .env_remove("CARGO_TARGET_DIR")
            .env_remove("RUSTFLAGS")
            .env_remove("CARGO_ENCODED_RUSTFLAGS")
            .env_remove("CARGO_BUILD_TARGET")
            .output()
            .expect("spawn cargo for the guests workspace");
        assert!(
            output.status.success(),
            "guest build failed\n{}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn read_guest_elf(name: &str) -> Vec<u8> {
        fs::read(Path::new(GUESTS_DIR).join(GUEST_BIN_DIR).join(name)).expect("read the guest ELF, build guests/ first")
    }

    fn find_section_header(elf: &[u8], name: &str) -> usize {
        let ehdr: Elf32Ehdr = read_pod(elf, 0, "test offset").unwrap();
        let header_at = |i: usize| ehdr.e_shoff as usize + i * size_of::<Elf32Shdr>();
        let names: Elf32Shdr = read_pod(elf, header_at(usize::from(ehdr.e_shstrndx)), "section table").unwrap();
        let names = read_section(elf, &names).unwrap().bytes;
        (0..usize::from(ehdr.e_shnum))
            .map(header_at)
            .find(|&at| {
                let h: Elf32Shdr = read_pod(elf, at, "section table").unwrap();
                read_name(names, h.sh_name, "string table").unwrap() == name.as_bytes()
            })
            .unwrap_or_else(|| panic!("missing {name} section in ELF"))
    }

    fn read_u32(elf: &[u8], at: usize) -> u32 {
        read_pod(elf, at, "test offset").unwrap()
    }

    // Packs `elf` with a key rotated once from `TEST_KEY` and the asset index of one picture, and returns that index too
    fn pack_rotated_with_index(elf: &[u8]) -> (Packed, Vec<u8>) {
        let genesis = parse_publisher_key_file(&TEST_KEY).unwrap();
        let rotated = parse_publisher_key_file(&build_rotated_key_file(&genesis, &[0x40; 32]).unwrap()).unwrap();
        let entries = [AssetEntry {
            path: "/photos/1.webp",
            len: 4096,
            sha256: [7; 32],
            size: [640, 480],
        }];
        let index = encode_asset_index(&entries).unwrap();
        let options = PackOptions {
            key_chain: rotated.key_chain(),
            asset_index: Some(&index),
            ..PackOptions::default()
        };
        (pack_with_options(elf, &rotated.seed, options).unwrap(), index)
    }

    fn collect_tlv_tags(mut records: &[u8]) -> Vec<u16> {
        let mut tags = Vec::new();
        while let Some((head, rest)) = records.split_first_chunk::<TLV_HEADER_BYTES>() {
            tags.push(u16::from_le_bytes([head[0], head[1]]));
            let len = u32::from_le_bytes([head[2], head[3], head[4], head[5]]) as usize;
            records = &rest[len..];
        }
        tags
    }
}
