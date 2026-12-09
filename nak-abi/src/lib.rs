//! Shared `#![no_std]` binary contract between NAK guests, the packager (`nak-pack`), the server (`nakd`), and the Host.
//! Every type uses fixed little-endian integer layouts with zero floating-point fields so guests target `rv32im`.
//!
//! Modules in reading order start with the per-frame UI and input contract, followed by packaging, networking, and tables.
//!
//! - [`element`] defines the 64-byte `UiElement` node, container and layout flags, font bits, and ext records.
//! - [`frame`] defines `FrameContext` at the start of the Frame Arena, `WatchEntry`, `TextSplice`, and the input region.
//! - [`event`] defines `InputEvent` and the decoded payload structs for keys, pointers, wheels, environment, and dismissals.
//! - [`queue`] defines the `Sqe` requests a guest writes for the Host and the `Cqe` completions it receives back.
//! - [`nak_file`] defines the `.nak` image (`NakHeader`, `NakEnvelope`, TLV records, `NakManifestSection`, `SectionLayout`).
//! - [`route`] splits the route of an app into path, query and fragment, cuts its slug, and checks its text.
//! - [`wire`] defines the `nak/1` wire headers, status codes, catalog and metadata parsers, and TCP mux frame kinds.
//! - [`delegation`] encodes and parses canonical DER X.509v3 delegations binding a server TLS key to a publisher key.
//! - [`rotation`] defines the key chain of a publisher, its signed handovers from the genesis key, and `PublisherIdentity`.
//! - [`update`] encodes and parses the canonical `update-v1` self-update manifest and the strict `CHANGELOG.md` grammar.
//! - [`key`] holds USB HID keyboard scancodes, modifier masks, and logical key flags.
//! - [`icon`] holds built-in Private Use Area icon characters and `COUNT`.
//! - [`id`] holds the ids of elements, which the Host also reads out of a `#name` fragment.
//!
//! The crate root holds `ABI_VERSION`, `MIN_ABI_VERSION` and the Ed25519 hex key helpers.
#![no_std]
#![deny(missing_docs)]
#![warn(clippy::indexing_slicing)]

pub mod delegation;
pub mod element;
pub mod event;
pub mod frame;
pub mod icon;
pub mod id;
pub mod key;
pub mod nak_file;
pub mod queue;
pub mod rotation;
pub mod route;
pub mod update;
pub mod wire;

#[cfg(any(test, fuzzing))]
#[doc(hidden)]
pub mod fuzz;

/// The oldest `abi_version` in [`nak_file`] (`NakHeader`) that the `nak` client runs.
pub const MIN_ABI_VERSION: u16 = 1;
/// The newest `abi_version` in [`nak_file`] (`NakHeader`) that the `nak` client runs and `nak-pack` writes. The caps and
/// the text rules an image meets are those of its `abi_version`, so a later `nak-pack` and `nakd` keep the rules of
/// version 1 for an image of version 1.
pub const ABI_VERSION: u16 = 1;

/// Hex string length (`64` ASCII bytes) of a 32-byte Ed25519 public key.
pub const PUBKEY_HEX_LEN: usize = 64;

/// Hardware L1 data cache line size (x86-64 / ARM64 / RISC-V).
pub(crate) const CPU_CACHE_LINE_BYTES: usize = 64;

/// Failure returned by `decode_pubkey_hex` when parsing a hex-encoded Ed25519 public key.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum PubkeyHexError {
    /// Input length differed from `PUBKEY_HEX_LEN` (carries actual byte length).
    WrongLength(usize),
    /// Input contained a byte outside ASCII hexadecimal digits.
    InvalidHexDigit,
}

/// Encodes a 32-byte Ed25519 public key as 64 lowercase ASCII hex bytes.
pub fn encode_pubkey_hex(pubkey: &[u8; 32]) -> [u8; PUBKEY_HEX_LEN] {
    let mut out = [0; PUBKEY_HEX_LEN];
    for (pair, &byte) in out.as_chunks_mut::<2>().0.iter_mut().zip(pubkey) {
        *pair = [encode_hex_nibble(byte >> 4), encode_hex_nibble(byte & 0xF)];
    }
    out
}

/// Decodes a 64-character ASCII hex string into a 32-byte Ed25519 public key.
pub fn decode_pubkey_hex(text: &str) -> Result<[u8; 32], PubkeyHexError> {
    let digits = text.as_bytes();
    if digits.len() != PUBKEY_HEX_LEN {
        return Err(PubkeyHexError::WrongLength(text.len()));
    }
    let read_digit = |digit: u8| char::from(digit).to_digit(16);
    let mut pubkey = [0; 32];
    for (byte, &[high, low]) in pubkey.iter_mut().zip(digits.as_chunks::<2>().0) {
        let (Some(high), Some(low)) = (read_digit(high), read_digit(low)) else {
            return Err(PubkeyHexError::InvalidHexDigit);
        };
        *byte = (high << 4 | low) as u8;
    }
    Ok(pubkey)
}

pub(crate) const fn encode_hex_nibble(nibble: u8) -> u8 {
    if nibble < 10 { b'0' + nibble } else { b'a' + nibble - 10 }
}

const _: () = assert!(cfg!(target_endian = "little"));
