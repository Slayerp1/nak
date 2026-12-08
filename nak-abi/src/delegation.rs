//! Canonical DER encoder and parser for the X.509v3 leaf delegating a server TLS key under an offline publisher key.
//! Parsing round-trips against the encoder so every valid delegation has one unique byte representation.

use core::fmt;
use core::num::NonZeroU64;

use crate::rotation::{ChainError, MAX_KEY_CHAIN_BYTES, validate_chain_signer};

/// Maximum Subject Alternative Name entries allowed in one delegation certificate.
pub const MAX_DELEGATION_SANS: usize = 8;
/// Maximum byte length of a DNS name in a delegation SAN (RFC 1035 limit).
pub const MAX_DNS_NAME_BYTES: usize = 253;
/// Maximum `tbsCertificate` byte length, sized to hold eight max-length DNS SANs and a key chain of
/// `MAX_KEY_ROTATIONS` links in its extension.
pub const MAX_DELEGATION_TBS_BYTES: usize = 2656 + MAX_KEY_CHAIN_BYTES;
/// Maximum DER byte length of a signed delegation certificate, covering `MAX_DELEGATION_TBS_BYTES` and signature
/// wrapper.
pub const MAX_DELEGATION_CERT_BYTES: usize = MAX_DELEGATION_TBS_BYTES + 128;
/// UTF-8 issuer Common Name embedded in every delegation certificate.
// @SECURITY Distinct issuer CN separates delegations from `.nak` signatures (`SIG_DOMAIN`) under the same publisher key
pub const DELEGATION_ISSUER_CN: &[u8] = b"nak-delegation-v1";
/// Exclusive end (`not_after`) of a delegation that does not expire, the last second of the year 9999 in UTC
/// (`99991231235959Z` in RFC 5280). `nak-pack delegate` writes it without `--days`, and `nakd --key` signs it.
/// It is also the highest timestamp a delegation accepts. Higher values fail with `DelegationError::TimeOutOfRange`.
pub const NO_EXPIRATION_SECS: u64 = 253_402_300_799;

const MAX_DNS_LABEL_BYTES: usize = 63;
const FIRST_GENERALIZED_TIME_YEAR: u64 = 2050;
const SECS_PER_DAY: u64 = 86_400;
const TAG_INTEGER: u8 = 0x02;
const TAG_OCTET_STRING: u8 = 0x04;
const TAG_UTC_TIME: u8 = 0x17;
const TAG_GENERALIZED_TIME: u8 = 0x18;
const TAG_SEQUENCE: u8 = 0x30;
const TAG_EXTENSIONS: u8 = 0xA3;
const TAG_DNS_NAME: u8 = 0x82;
const TAG_IP_ADDRESS: u8 = 0x87;
const VERSION_V3: [u8; 5] = [0xA0, 0x03, TAG_INTEGER, 0x01, 0x02];
const ED25519_ALGORITHM: [u8; 7] = [TAG_SEQUENCE, 0x05, 0x06, 0x03, 0x2B, 0x65, 0x70];
const ISSUER_PREFIX: [u8; 13] = [
    TAG_SEQUENCE,
    0x1C,
    0x31,
    0x1A,
    TAG_SEQUENCE,
    0x18,
    0x06,
    0x03,
    0x55,
    0x04,
    0x03,
    0x0C,
    0x11,
];
const EMPTY_SUBJECT: [u8; 2] = [TAG_SEQUENCE, 0x00];
const ED25519_SPKI_PREFIX: [u8; 12] = [
    TAG_SEQUENCE,
    0x2A,
    TAG_SEQUENCE,
    0x05,
    0x06,
    0x03,
    0x2B,
    0x65,
    0x70,
    0x03,
    0x21,
    0x00,
];
const SAN_OID_AND_CRITICAL: [u8; 8] = [0x06, 0x03, 0x55, 0x1D, 0x11, 0x01, 0x01, 0xFF];
const AKI_PREFIX: [u8; 13] = [
    TAG_SEQUENCE,
    0x2B,
    0x06,
    0x03,
    0x55,
    0x1D,
    0x23,
    TAG_OCTET_STRING,
    0x24,
    TAG_SEQUENCE,
    0x22,
    0x80,
    0x20,
];
// The OID 2.25.99354029547267441069601160263402906978 of the key chain extension, under the UUID arc of ITU-T X.667.
// The extension is non-critical, so rustls-webpki 0.103.17 accepts the leaf when nakd builds its TLS config.
const KEY_CHAIN_OID: [u8; 22] = [
    0x06, 0x14, 0x69, 0x81, 0x95, 0xBE, 0xF1, 0xF6, 0xDF, 0x9E, 0xC2, 0xAB, 0xE7, 0xB6, 0xB2, 0x9C, 0x9C, 0xB9, 0x9E,
    0xA7, 0xCA, 0x62,
];
const SIGNATURE_PREFIX: [u8; 3] = [0x03, 0x41, 0x00];
const UTC_TIME_DIGITS: usize = 12;
const GENERALIZED_TIME_DIGITS: usize = 14;
const SAN_FILLER: DelegationSan<'static> = DelegationSan::Ipv4([0; 4]);

/// Subject Alternative Name entry in a delegation certificate (DNS names match only `Dns`, IP literals match `Ipv4` or `Ipv6`).
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DelegationSan<'a> {
    /// Lowercase ASCII DNS hostname validated by `validate_dns_name`, encoded with DER tag `0x82`.
    Dns(&'a str),
    /// Four-octet IPv4 address literal, encoded with DER tag `0x87`.
    Ipv4([u8; 4]),
    /// Sixteen-octet IPv6 address literal, encoded with DER tag `0x87`.
    Ipv6([u8; 16]),
}

impl DelegationSan<'_> {
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Dns(name) => name.as_bytes(),
            Self::Ipv4(octets) => octets,
            Self::Ipv6(octets) => octets,
        }
    }
}

/// Parameters for encoding a delegation `tbsCertificate` (timestamps are Unix seconds since 1970-01-01 UTC).
#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
pub struct DelegationParams<'a> {
    /// Nonzero certificate serial number encoded as a minimal big-endian DER integer.
    pub serial           : u64,
    /// Inclusive start of the validity window in Unix seconds since 1970-01-01 UTC.
    pub not_before       : u64,
    /// Exclusive end of the validity window in Unix seconds since 1970-01-01 UTC (must exceed `not_before`).
    pub not_after        : u64,
    /// Offline Ed25519 publisher public key written into the `authorityKeyIdentifier` extension.
    pub publisher_pubkey : [u8; 32],
    /// Online Ed25519 server public key written into `subjectPublicKeyInfo` for TLS 1.3 handshakes.
    pub server_pubkey    : [u8; 32],
    /// Between 1 and `MAX_DELEGATION_SANS` Subject Alternative Names bound to the server key.
    pub sans             : &'a [DelegationSan<'a>],
    /// The key chain from the genesis key to `publisher_pubkey`, written after `authorityKeyIdentifier` when present.
    pub key_chain        : Option<&'a [u8]>,
}

/// Parsed delegation fields whose publisher signature has not been verified yet.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParsedDelegation<'a> {
    /// Nonzero certificate serial number parsed from the `tbsCertificate` integer field.
    pub serial           : u64,
    /// Inclusive start of the validity window in Unix seconds since 1970-01-01 UTC.
    pub not_before       : u64,
    /// Exclusive end of the validity window in Unix seconds since 1970-01-01 UTC.
    pub not_after        : u64,
    /// Offline publisher public key (`authorityKeyIdentifier`) that signed `tbs_der`.
    pub publisher_pubkey : [u8; 32],
    /// Ephemeral or online server public key (`subjectPublicKeyInfo`) that signs TLS 1.3 handshakes.
    pub server_pubkey    : [u8; 32],
    /// Raw 64-byte Ed25519 signature over `tbs_der` extracted from the outer certificate.
    pub publisher_sig    : [u8; 64],
    /// Exact canonical DER slice of `tbsCertificate` that callers verify with `publisher_pubkey` and `publisher_sig`.
    pub tbs_der          : &'a [u8],
    /// The key chain from the genesis key to `publisher_pubkey`, whose shape and last key the parse checked.
    /// Callers verify its signatures before they trust its genesis key.
    pub key_chain        : Option<&'a [u8]>,
    sans                 : [DelegationSan<'a>; MAX_DELEGATION_SANS],
    san_count            : usize,
}

impl<'a> ParsedDelegation<'a> {
    /// Returns the parsed Subject Alternative Name slice (1 to `MAX_DELEGATION_SANS` entries).
    #[expect(
        clippy::indexing_slicing,
        reason = "the parse keeps san_count at most MAX_DELEGATION_SANS"
    )]
    pub fn sans(&self) -> &[DelegationSan<'a>] {
        &self.sans[..self.san_count]
    }

    /// Returns `true` when `unix_secs` (Unix seconds UTC) lies in `[not_before, not_after)`.
    pub const fn is_valid_at(&self, unix_secs: u64) -> bool {
        self.not_before <= unix_secs && unix_secs < self.not_after
    }
}

/// Validation or DER encoding failure returned while building or parsing a delegation certificate.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum DelegationError {
    /// Output slice lacked space for the encoded DER bytes.
    BufferTooSmall,
    /// Certificate serial number was zero.
    SerialZero,
    /// Validity window had `not_before >= not_after`.
    InvalidValidity,
    /// Unix timestamp exceeded the X.509 `GeneralizedTime` ceiling (year 9999 UTC).
    TimeOutOfRange(u64),
    /// Subject Alternative Name count was zero or exceeded `MAX_DELEGATION_SANS`.
    SanCount(usize),
    /// DNS SAN failed lowercase LDH syntax, length bounds, or numeric final-label checks.
    InvalidDnsName,
    /// Input or encoded `tbsCertificate` exceeded `MAX_DELEGATION_TBS_BYTES` or `MAX_DELEGATION_CERT_BYTES`.
    TooLong(usize),
    /// DER tags, minimal length encoding, fixed Ed25519 OIDs, or field boundaries failed parsing.
    Malformed,
    /// The DER parsed, but re-encoding its fields produces different bytes.
    NotCanonical,
    /// The key chain fails its shape or ends at another key than `publisher_pubkey`.
    InvalidKeyChain(ChainError),
}

impl fmt::Display for DelegationError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall => f.write_str("does not fit its buffer"),
            Self::SerialZero => f.write_str("has the serial number 0"),
            Self::InvalidValidity => f.write_str("starts at or after the time it ends"),
            Self::TimeOutOfRange(unix_secs) => write!(f, "has the time {unix_secs}, past the year 9999"),
            Self::SanCount(count) => write!(f, "names {count} hosts, outside 1 to {MAX_DELEGATION_SANS}"),
            Self::InvalidDnsName => f.write_str("names a host that is not a lowercase DNS name"),
            Self::TooLong(len) => write!(f, "is {len} bytes long, above its limit"),
            Self::Malformed => f.write_str("is not a delegation certificate"),
            Self::NotCanonical => f.write_str("is not in the one DER form nak writes"),
            Self::InvalidKeyChain(error) => write!(f, "holds a key chain that {error}"),
        }
    }
}

/// Checks that `name` is a lowercase ASCII LDH DNS name within `MAX_DNS_NAME_BYTES` bytes whose final label
/// cannot parse as an IPv4 literal.
// @SECURITY Reject all-digit or `0x`-prefixed final labels (such as `0177.0.0.1` or `127.1`) that some resolvers parse
// as IPv4 literals
pub fn validate_dns_name(name: &str) -> Result<(), DelegationError> {
    let bytes = name.as_bytes();
    if bytes.is_empty() || bytes.len() > MAX_DNS_NAME_BYTES {
        return Err(DelegationError::InvalidDnsName);
    }
    let mut last_label: &[u8] = &[];
    for label in bytes.split(|&byte| byte == b'.') {
        let is_ldh = label
            .iter()
            .all(|&byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
        let is_dash_at_edge = label.first() == Some(&b'-') || label.last() == Some(&b'-');
        if label.is_empty() || label.len() > MAX_DNS_LABEL_BYTES || !is_ldh || is_dash_at_edge {
            return Err(DelegationError::InvalidDnsName);
        }
        last_label = label;
    }
    if last_label.iter().all(u8::is_ascii_digit) || last_label.starts_with(b"0x") {
        return Err(DelegationError::InvalidDnsName);
    }
    Ok(())
}

/// Encodes canonical DER `tbsCertificate` bytes from `params` into `out` and returns the written byte length.
pub fn encode_delegation_tbs(params: &DelegationParams<'_>, out: &mut [u8]) -> Result<usize, DelegationError> {
    let Some(serial) = NonZeroU64::new(params.serial) else {
        return Err(DelegationError::SerialZero);
    };
    if params.not_before >= params.not_after {
        return Err(DelegationError::InvalidValidity);
    }
    if !(1..=MAX_DELEGATION_SANS).contains(&params.sans.len()) {
        return Err(DelegationError::SanCount(params.sans.len()));
    }
    let mut names_len = 0;
    for san in params.sans {
        if let DelegationSan::Dns(name) = san {
            validate_dns_name(name)?;
        }
        names_len += calculate_tlv_size(san.as_bytes().len());
    }
    let serial = SerialBytes::new(serial);
    let not_before = DerTime::new(params.not_before)?;
    let not_after = DerTime::new(params.not_after)?;
    let validity_len = calculate_tlv_size(not_before.bytes().len()) + calculate_tlv_size(not_after.bytes().len());
    let san_octets_len = calculate_tlv_size(names_len);
    let san_len = SAN_OID_AND_CRITICAL.len() + calculate_tlv_size(san_octets_len);
    let aki_len = AKI_PREFIX.len() + 32;
    let key_chain_len = match params.key_chain {
        Some(chain) => {
            validate_chain_signer(chain, &params.publisher_pubkey).map_err(DelegationError::InvalidKeyChain)?;
            calculate_tlv_size(KEY_CHAIN_OID.len() + calculate_tlv_size(chain.len()))
        }
        None => 0,
    };
    let extensions_len = calculate_tlv_size(san_len) + aki_len + key_chain_len;
    let tbs_len = VERSION_V3.len()
        + calculate_tlv_size(serial.bytes().len())
        + ED25519_ALGORITHM.len()
        + ISSUER_PREFIX.len()
        + DELEGATION_ISSUER_CN.len()
        + calculate_tlv_size(validity_len)
        + EMPTY_SUBJECT.len()
        + ED25519_SPKI_PREFIX.len()
        + 32
        + calculate_tlv_size(calculate_tlv_size(extensions_len));
    if calculate_tlv_size(tbs_len) > MAX_DELEGATION_TBS_BYTES {
        return Err(DelegationError::TooLong(calculate_tlv_size(tbs_len)));
    }

    let mut writer = DerWriter { out, at: 0 };
    writer.write_header(TAG_SEQUENCE, tbs_len)?;
    writer.write_bytes(&VERSION_V3)?;
    writer.write_header(TAG_INTEGER, serial.bytes().len())?;
    writer.write_bytes(serial.bytes())?;
    writer.write_bytes(&ED25519_ALGORITHM)?;
    writer.write_bytes(&ISSUER_PREFIX)?;
    writer.write_bytes(DELEGATION_ISSUER_CN)?;
    writer.write_header(TAG_SEQUENCE, validity_len)?;
    for time in [not_before, not_after] {
        writer.write_header(time.tag, time.bytes().len())?;
        writer.write_bytes(time.bytes())?;
    }
    writer.write_bytes(&EMPTY_SUBJECT)?;
    writer.write_bytes(&ED25519_SPKI_PREFIX)?;
    writer.write_bytes(&params.server_pubkey)?;
    writer.write_header(TAG_EXTENSIONS, calculate_tlv_size(extensions_len))?;
    writer.write_header(TAG_SEQUENCE, extensions_len)?;
    writer.write_header(TAG_SEQUENCE, san_len)?;
    writer.write_bytes(&SAN_OID_AND_CRITICAL)?;
    writer.write_header(TAG_OCTET_STRING, san_octets_len)?;
    writer.write_header(TAG_SEQUENCE, names_len)?;
    for san in params.sans {
        let tag = match san {
            DelegationSan::Dns(_) => TAG_DNS_NAME,
            DelegationSan::Ipv4(_) | DelegationSan::Ipv6(_) => TAG_IP_ADDRESS,
        };
        writer.write_header(tag, san.as_bytes().len())?;
        writer.write_bytes(san.as_bytes())?;
    }
    writer.write_bytes(&AKI_PREFIX)?;
    writer.write_bytes(&params.publisher_pubkey)?;
    if let Some(chain) = params.key_chain {
        writer.write_header(TAG_SEQUENCE, KEY_CHAIN_OID.len() + calculate_tlv_size(chain.len()))?;
        writer.write_bytes(&KEY_CHAIN_OID)?;
        writer.write_header(TAG_OCTET_STRING, chain.len())?;
        writer.write_bytes(chain)?;
    }
    Ok(writer.at)
}

/// Wraps canonical `tbs_der` and its 64-byte Ed25519 `publisher_sig` into a complete X.509v3 DER certificate in `out`.
/// Returns the written byte length.
pub fn encode_delegation_cert(
    tbs_der: &[u8],
    publisher_sig: &[u8; 64],
    out: &mut [u8],
) -> Result<usize, DelegationError> {
    if tbs_der.len() > MAX_DELEGATION_TBS_BYTES {
        return Err(DelegationError::TooLong(tbs_der.len()));
    }
    if tbs_der.first() != Some(&TAG_SEQUENCE) {
        return Err(DelegationError::Malformed);
    }
    let cert_len = tbs_der.len() + ED25519_ALGORITHM.len() + SIGNATURE_PREFIX.len() + publisher_sig.len();
    let mut writer = DerWriter { out, at: 0 };
    writer.write_header(TAG_SEQUENCE, cert_len)?;
    writer.write_bytes(tbs_der)?;
    writer.write_bytes(&ED25519_ALGORITHM)?;
    writer.write_bytes(&SIGNATURE_PREFIX)?;
    writer.write_bytes(publisher_sig)?;
    Ok(writer.at)
}

/// Parses a DER X.509v3 delegation certificate and re-encodes `tbsCertificate` to enforce canonical encoding.
/// Callers must verify `publisher_sig` over `tbs_der` with `publisher_pubkey` before trusting the result.
// @SECURITY Re-encoding `tbsCertificate` rejects non-canonical lengths, duplicate or unknown extensions, and unexpected tags
pub fn parse_delegation_cert(der: &[u8]) -> Result<ParsedDelegation<'_>, DelegationError> {
    if der.len() > MAX_DELEGATION_CERT_BYTES {
        return Err(DelegationError::TooLong(der.len()));
    }
    let mut cert = DerReader { rest: der };
    let mut outer = cert.read_nested(TAG_SEQUENCE)?;
    cert.finish()?;
    let tbs = outer.read_element()?;
    if tbs.tag != TAG_SEQUENCE {
        return Err(DelegationError::Malformed);
    }
    outer.expect_bytes(&ED25519_ALGORITHM)?;
    outer.expect_bytes(&SIGNATURE_PREFIX)?;
    let publisher_sig = outer.read_array::<64>()?;
    outer.finish()?;

    let mut fields = DerReader { rest: tbs.value };
    fields.expect_bytes(&VERSION_V3)?;
    let serial = parse_serial(fields.read_value(TAG_INTEGER)?)?;
    fields.expect_bytes(&ED25519_ALGORITHM)?;
    fields.expect_bytes(&ISSUER_PREFIX)?;
    fields.expect_bytes(DELEGATION_ISSUER_CN)?;
    let mut validity = fields.read_nested(TAG_SEQUENCE)?;
    let not_before = parse_der_time(validity.read_element()?)?;
    let not_after = parse_der_time(validity.read_element()?)?;
    validity.finish()?;
    fields.expect_bytes(&EMPTY_SUBJECT)?;
    fields.expect_bytes(&ED25519_SPKI_PREFIX)?;
    let server_pubkey = fields.read_array::<32>()?;
    let mut extensions_wrapper = fields.read_nested(TAG_EXTENSIONS)?;
    fields.finish()?;
    let mut extensions = extensions_wrapper.read_nested(TAG_SEQUENCE)?;
    extensions_wrapper.finish()?;
    let mut san = extensions.read_nested(TAG_SEQUENCE)?;
    san.expect_bytes(&SAN_OID_AND_CRITICAL)?;
    let mut san_octets = san.read_nested(TAG_OCTET_STRING)?;
    san.finish()?;
    let mut names = san_octets.read_nested(TAG_SEQUENCE)?;
    san_octets.finish()?;
    let mut sans = [SAN_FILLER; MAX_DELEGATION_SANS];
    let mut san_count = 0;
    while !names.rest.is_empty() {
        let Some(slot) = sans.get_mut(san_count) else {
            return Err(DelegationError::SanCount(san_count + 1));
        };
        *slot = parse_san(names.read_element()?)?;
        san_count += 1;
    }
    extensions.expect_bytes(&AKI_PREFIX)?;
    let publisher_pubkey = extensions.read_array::<32>()?;
    let key_chain = if extensions.rest.is_empty() {
        None
    } else {
        let mut key_chain_extension = extensions.read_nested(TAG_SEQUENCE)?;
        key_chain_extension.expect_bytes(&KEY_CHAIN_OID)?;
        let chain = key_chain_extension.read_value(TAG_OCTET_STRING)?;
        key_chain_extension.finish()?;
        Some(chain)
    };
    extensions.finish()?;

    let parsed = ParsedDelegation {
        serial,
        not_before,
        not_after,
        publisher_pubkey,
        server_pubkey,
        publisher_sig,
        tbs_der: tbs.encoded,
        key_chain,
        sans,
        san_count,
    };
    let params = DelegationParams {
        serial,
        not_before,
        not_after,
        publisher_pubkey,
        server_pubkey,
        sans: parsed.sans(),
        key_chain,
    };
    let mut canonical = [0; MAX_DELEGATION_TBS_BYTES];
    let canonical_len = encode_delegation_tbs(&params, &mut canonical)?;
    if canonical.get(..canonical_len) != Some(tbs.encoded) {
        return Err(DelegationError::NotCanonical);
    }
    Ok(parsed)
}

struct DerWriter<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl DerWriter<'_> {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), DelegationError> {
        let end = self.at + bytes.len();
        let Some(destination) = self.out.get_mut(self.at..end) else {
            return Err(DelegationError::BufferTooSmall);
        };
        destination.copy_from_slice(bytes);
        self.at = end;
        Ok(())
    }

    /// SAN count and length caps keep every TLV value under 64 KiB (at most two DER length octets).
    fn write_header(&mut self, tag: u8, len: usize) -> Result<(), DelegationError> {
        let [_, _, high, low] = (len as u32).to_be_bytes();
        match len {
            0..0x80 => self.write_bytes(&[tag, low]),
            0x80..0x100 => self.write_bytes(&[tag, 0x81, low]),
            _ => self.write_bytes(&[tag, 0x82, high, low]),
        }
    }
}

struct DerReader<'a> {
    rest: &'a [u8],
}

struct DerElement<'a> {
    tag: u8,
    value: &'a [u8],
    encoded: &'a [u8],
}

impl<'a> DerReader<'a> {
    /// Reads one DER TLV element, enforcing minimal-length encoding.
    fn read_element(&mut self) -> Result<DerElement<'a>, DelegationError> {
        let bytes = self.rest;
        let (&tag, after_tag) = bytes.split_first().ok_or(DelegationError::Malformed)?;
        let (&first, after_first) = after_tag.split_first().ok_or(DelegationError::Malformed)?;
        let (len, after_len) = match first {
            0..=0x7F => (usize::from(first), after_first),
            0x81 => match after_first.split_first() {
                Some((&len, rest)) if len >= 0x80 => (usize::from(len), rest),
                _ => return Err(DelegationError::Malformed),
            },
            0x82 => match after_first.split_first_chunk::<2>() {
                Some((&[high, low], rest)) if high != 0 => (usize::from(u16::from_be_bytes([high, low])), rest),
                _ => return Err(DelegationError::Malformed),
            },
            _ => return Err(DelegationError::Malformed),
        };
        let value = after_len.get(..len).ok_or(DelegationError::Malformed)?;
        let header_len = bytes.len() - after_len.len();
        let (encoded, rest) = bytes.split_at(header_len + len);
        self.rest = rest;
        Ok(DerElement { tag, value, encoded })
    }

    fn read_value(&mut self, tag: u8) -> Result<&'a [u8], DelegationError> {
        let element = self.read_element()?;
        if element.tag != tag {
            return Err(DelegationError::Malformed);
        }
        Ok(element.value)
    }

    fn read_nested(&mut self, tag: u8) -> Result<DerReader<'a>, DelegationError> {
        Ok(DerReader {
            rest: self.read_value(tag)?,
        })
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<(), DelegationError> {
        match self.rest.strip_prefix(expected) {
            Some(rest) => {
                self.rest = rest;
                Ok(())
            }
            None => Err(DelegationError::Malformed),
        }
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], DelegationError> {
        let (array, rest) = self.rest.split_first_chunk::<N>().ok_or(DelegationError::Malformed)?;
        self.rest = rest;
        Ok(*array)
    }

    fn finish(self) -> Result<(), DelegationError> {
        if self.rest.is_empty() {
            Ok(())
        } else {
            Err(DelegationError::Malformed)
        }
    }
}

struct SerialBytes {
    bytes: [u8; 9],
    start: usize,
}

impl SerialBytes {
    #[expect(
        clippy::indexing_slicing,
        reason = "a nonzero serial has at most 63 leading zeros, so start stays at most 8"
    )]
    fn new(serial: NonZeroU64) -> Self {
        let mut bytes = [0; 9];
        bytes[1..].copy_from_slice(&serial.get().to_be_bytes());
        let mut start = 1 + serial.leading_zeros() as usize / 8;
        if bytes[start] & 0x80 != 0 {
            start -= 1;
        }
        Self { bytes, start }
    }

    #[expect(clippy::indexing_slicing, reason = "new keeps start at most 8")]
    fn bytes(&self) -> &[u8] {
        &self.bytes[self.start..]
    }
}

/// Encoded X.509 time (`UTCTime` through 2049, `GeneralizedTime` from 2050 onward, in whole UTC seconds).
#[derive(Copy, Clone)]
struct DerTime {
    tag: u8,
    text: [u8; GENERALIZED_TIME_DIGITS + 1],
    len: usize,
}

impl DerTime {
    #[expect(
        clippy::indexing_slicing,
        reason = "at most seven two digit fields and the Z fill the 15 byte text"
    )]
    fn new(unix_secs: u64) -> Result<Self, DelegationError> {
        if unix_secs > NO_EXPIRATION_SECS {
            return Err(DelegationError::TimeOutOfRange(unix_secs));
        }
        let time = CivilTime::from_unix_secs(unix_secs);
        let is_utc = time.year < FIRST_GENERALIZED_TIME_YEAR;
        let fields = [
            time.year / 100,
            time.year % 100,
            time.month,
            time.day,
            time.hour,
            time.minute,
            time.second,
        ];
        let fields = if is_utc { &fields[1..] } else { &fields[..] };
        let mut text = [0; GENERALIZED_TIME_DIGITS + 1];
        let mut len = 0;
        for value in fields {
            text[len] = b'0' + (value / 10) as u8;
            text[len + 1] = b'0' + (value % 10) as u8;
            len += 2;
        }
        text[len] = b'Z';
        Ok(Self {
            tag: if is_utc { TAG_UTC_TIME } else { TAG_GENERALIZED_TIME },
            text,
            len: len + 1,
        })
    }

    #[expect(clippy::indexing_slicing, reason = "new keeps len within text")]
    fn bytes(&self) -> &[u8] {
        &self.text[..self.len]
    }
}

#[rustfmt::skip]
#[derive(Copy, Clone)]
struct CivilTime {
    year   : u64,
    month  : u64,
    day    : u64,
    hour   : u64,
    minute : u64,
    second : u64,
}

impl CivilTime {
    /// Converts Unix seconds since 1970-01-01 UTC to civil date-time via Howard Hinnant's `civil_from_days`.
    fn from_unix_secs(unix_secs: u64) -> Self {
        let days = unix_secs / SECS_PER_DAY;
        let second_of_day = unix_secs % SECS_PER_DAY;
        let shifted = days + 719_468;
        let era = shifted / 146_097;
        let day_of_era = shifted - era * 146_097;
        let year_of_era = (day_of_era - day_of_era / 1460 + day_of_era / 36_524 - day_of_era / 146_096) / 365;
        let day_of_year = day_of_era - (365 * year_of_era + year_of_era / 4 - year_of_era / 100);
        let month_from_march = (5 * day_of_year + 2) / 153;
        let day = day_of_year - (153 * month_from_march + 2) / 5 + 1;
        let month = if month_from_march < 10 {
            month_from_march + 3
        } else {
            month_from_march - 9
        };
        let year = year_of_era + era * 400 + u64::from(month <= 2);
        Self {
            year,
            month,
            day,
            hour: second_of_day / 3600,
            minute: second_of_day / 60 % 60,
            second: second_of_day % 60,
        }
    }

    /// Converts a civil date-time (1970 or later) to Unix seconds via Howard Hinnant's `days_from_civil`.
    fn calculate_unix_secs(&self) -> u64 {
        let year = if self.month <= 2 { self.year - 1 } else { self.year };
        let era = year / 400;
        let year_of_era = year - era * 400;
        let month_from_march = (self.month + 9) % 12;
        let day_of_year = (153 * month_from_march + 2) / 5 + self.day - 1;
        let day_of_era = year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + day_of_year;
        let days = era * 146_097 + day_of_era - 719_468;
        days * SECS_PER_DAY + self.hour * 3600 + self.minute * 60 + self.second
    }
}

fn calculate_tlv_size(content_len: usize) -> usize {
    let len_size = match content_len {
        0..0x80 => 1,
        0x80..0x100 => 2,
        _ => 3,
    };
    1 + len_size + content_len
}

#[expect(clippy::indexing_slicing, reason = "the match keeps digits at 1 to 8 bytes")]
fn parse_serial(value: &[u8]) -> Result<u64, DelegationError> {
    let digits = match value {
        [0, rest @ ..] if rest.len() == 8 => rest,
        _ if (1..=8).contains(&value.len()) => value,
        _ => return Err(DelegationError::Malformed),
    };
    let mut bytes = [0; 8];
    bytes[8 - digits.len()..].copy_from_slice(digits);
    Ok(u64::from_be_bytes(bytes))
}

fn parse_der_time(element: DerElement<'_>) -> Result<u64, DelegationError> {
    let digit_count = match element.tag {
        TAG_UTC_TIME => UTC_TIME_DIGITS,
        TAG_GENERALIZED_TIME => GENERALIZED_TIME_DIGITS,
        _ => return Err(DelegationError::Malformed),
    };
    let Some((digits, b"Z")) = element.value.split_at_checked(digit_count) else {
        return Err(DelegationError::Malformed);
    };
    if !digits.iter().all(u8::is_ascii_digit) {
        return Err(DelegationError::Malformed);
    }
    let mut values = digits
        .as_chunks::<2>()
        .0
        .iter()
        .map(|&[high, low]| u64::from(high - b'0') * 10 + u64::from(low - b'0'));
    let mut next = || values.next().ok_or(DelegationError::Malformed);
    let year = if digit_count == UTC_TIME_DIGITS {
        match next()? {
            short @ 0..50 => 2000 + short,
            short => 1900 + short,
        }
    } else {
        next()? * 100 + next()?
    };
    let time = CivilTime {
        year,
        month: next()?,
        day: next()?,
        hour: next()?,
        minute: next()?,
        second: next()?,
    };
    // @INVARIANT Year, month, and nonzero day checks prevent underflow in `calculate_unix_secs`, while canonical
    // re-encoding rejects out-of-range calendar dates like February 30
    if time.year < 1970 || !(1..=12).contains(&time.month) || time.day == 0 {
        return Err(DelegationError::Malformed);
    }
    Ok(time.calculate_unix_secs())
}

fn parse_san(element: DerElement<'_>) -> Result<DelegationSan<'_>, DelegationError> {
    match (element.tag, element.value.len()) {
        (TAG_DNS_NAME, _) => core::str::from_utf8(element.value)
            .map(DelegationSan::Dns)
            .map_err(|_| DelegationError::InvalidDnsName),
        (TAG_IP_ADDRESS, 4) => {
            let mut octets = [0; 4];
            octets.copy_from_slice(element.value);
            Ok(DelegationSan::Ipv4(octets))
        }
        (TAG_IP_ADDRESS, 16) => {
            let mut octets = [0; 16];
            octets.copy_from_slice(element.value);
            Ok(DelegationSan::Ipv6(octets))
        }
        _ => Err(DelegationError::Malformed),
    }
}

const _: () = {
    assert!(MAX_DELEGATION_CERT_BYTES <= u16::MAX as usize);
    assert!(DELEGATION_ISSUER_CN.len() == 0x11);
};

#[cfg(test)]
mod tests;
