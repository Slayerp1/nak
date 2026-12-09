//! Canonical `#![no_std]` binary format for `nak`'s `update-v1` self-update manifest and the strict `CHANGELOG.md` line
//! grammar shared by `nak-pack`, `nak-host/build.rs`, and the `about:updates` page.
//!
//! `nak` compiles two Ed25519 trust anchors (a daily release key and a cold offline backup) plus a compiled revoked-key
//! list. A manifest is accepted when its signer is listed, or when a listed key endorsed that signer at a single level
//! with [`UpdateEndorsement`] (using [`NO_EXPIRATION_SECS`] to disable clock expiry, or a finite Unix timestamp for a
//! temporary maintainer grant).
//!
//! [`parse_update`] borrows the input slice and validates canonical binary layout and bounds only. Callers (such as
//! `nak-transport`) must verify the Ed25519 manifest signature, any endorsement signature, and the compiled and revoked
//! key lists before trusting any parsed field.

use core::fmt;

use crate::delegation::NO_EXPIRATION_SECS;

/// Four-byte ASCII magic prefix (`"NAKU"`) at the start of every `update-v1` manifest.
pub const UPDATE_MAGIC: [u8; 4] = *b"NAKU";
/// Binary format version (`1`) following [`UPDATE_MAGIC`], matching the release asset name `update-v1`.
pub const UPDATE_FORMAT_VERSION: u16 = 1;
/// Domain-separation prefix prepended to a manifest's signed bytes before Ed25519 signing and verification.
// @SECURITY The domain keeps the signature of a manifest apart from the other signatures of the same key
pub const UPDATE_DOMAIN: &[u8] = b"nak-update-v1\0";
/// Domain-separation prefix prepended to `(endorser, signer, not_after_le)` in a one-level key endorsement.
// @SECURITY The domain keeps an endorsement apart from the signature of a manifest under the same key
pub const ENDORSEMENT_DOMAIN: &[u8] = b"nak-update-key-v1\0";
/// Exact byte length of the fixed message produced by [`build_endorsement_message`].
pub const ENDORSEMENT_MESSAGE_BYTES: usize = ENDORSEMENT_DOMAIN.len() + 32 + 32 + 8;
/// Maximum byte length of the signed message buffer written by [`write_update_message`].
pub const MAX_UPDATE_MESSAGE_BYTES: usize = UPDATE_DOMAIN.len() + MAX_UPDATE_MANIFEST_BYTES - 64;
/// Maximum number of per-target entries allowed in a single `update-v1` manifest.
pub const MAX_UPDATE_TARGETS: usize = 16;
/// Maximum byte length of a single ASCII target triple in [`UpdateTarget::triple`].
pub const MAX_TARGET_TRIPLE_BYTES: usize = 64;
/// Maximum allowed byte size (`64 MiB`) for either a compressed `.zlib` release asset or its inflated binary.
pub const MAX_UPDATE_FILE_BYTES: u32 = 64 * 1024 * 1024;
/// Maximum allowed byte length (`64 KiB`) of an entire `update-v1` manifest, including its 64-byte signature.
pub const MAX_UPDATE_MANIFEST_BYTES: usize = 64 * 1024;
/// Maximum allowed byte length (`1 MiB`) of an inflated `CHANGELOG.md` document.
pub const MAX_CHANGELOG_BYTES: usize = 1024 * 1024;
/// Exact byte length (`104`) of an encoded [`UpdateEndorsement`] (`endorser || not_after_le || signature`).
pub const ENDORSEMENT_BYTES: usize = 32 + 8 + 64;

const ENDORSEMENT_ABSENT: u8 = 0;
const ENDORSEMENT_PRESENT: u8 = 1;
const FIXED_FIELD_BYTES: usize = UPDATE_MAGIC.len() + 2 + 3 * 2 + 1 + 4 + 1 + 32 + 64;
const TARGET_FIELD_BYTES: usize = 1 + 32 + 4 + 4;
const TARGET_FILLER: UpdateTarget<'static> = UpdateTarget {
    triple: "",
    sha256: [0; 32],
    inflated_bytes: 0,
    compressed_bytes: 0,
};

/// Three-part release version (`major.minor.patch`), ordered lexicographically by `major`, then `minor`, then `patch`.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct ReleaseVersion {
    /// Major release component (`0..=65535`).
    pub major: u16,
    /// Minor release component (`0..=65535`).
    pub minor: u16,
    /// Patch release component (`0..=65535`).
    pub patch: u16,
}

impl ReleaseVersion {
    /// Parses a strict `X.Y.Z` version string of three decimal `u16` numbers without leading zeros.
    pub fn parse(text: &str) -> Option<Self> {
        let mut numbers = text.split('.');
        let version = Self {
            major: parse_version_number(numbers.next()?)?,
            minor: parse_version_number(numbers.next()?)?,
            patch: parse_version_number(numbers.next()?)?,
        };
        numbers.next().is_none().then_some(version)
    }
}

impl fmt::Display for ReleaseVersion {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

/// Per-target release binary metadata describing the compressed `nak-<triple>.zlib` asset.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct UpdateTarget<'a> {
    /// Target triple (`1..=MAX_TARGET_TRIPLE_BYTES` bytes, restricted to ASCII letters, digits, `-`, `_`, and `.`
    /// because it is placed directly into the `nak-<triple>.zlib` filename and release URL path segment).
    pub triple: &'a str,
    /// SHA-256 digest of the compressed `.zlib` asset, verified before any bytes are inflated.
    pub sha256: [u8; 32],
    /// Exact byte length of the uncompressed binary after inflation (`1..=MAX_UPDATE_FILE_BYTES`).
    pub inflated_bytes: u32,
    /// Exact byte length of the compressed `.zlib` asset (`1..=MAX_UPDATE_FILE_BYTES`).
    pub compressed_bytes: u32,
}

/// One-level Ed25519 endorsement allowing a compiled-in key to authorize the manifest's `signer` key.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct UpdateEndorsement {
    /// Ed25519 public key of the endorsing trust anchor (must be present in the compiled key list and not revoked).
    pub endorser: [u8; 32],
    /// Exclusive Unix timestamp (seconds) after which the endorsement expires, or [`NO_EXPIRATION_SECS`] to disable
    /// clock expiry for permanent key rotation.
    pub not_after: u64,
    /// Ed25519 signature of `endorser` over [`build_endorsement_message`] covering `(endorser, signer, not_after)`.
    pub signature: [u8; 64],
}

impl UpdateEndorsement {
    /// Encodes this endorsement in canonical little-endian wire layout (`endorser || not_after_le || signature`),
    /// matching the bytes stored after the manifest's endorsement presence byte and in standalone endorsement files.
    pub fn to_bytes(&self) -> [u8; ENDORSEMENT_BYTES] {
        let mut bytes = [0; ENDORSEMENT_BYTES];
        let (endorser, rest) = bytes.split_at_mut(32);
        let (not_after, signature) = rest.split_at_mut(8);
        endorser.copy_from_slice(&self.endorser);
        not_after.copy_from_slice(&self.not_after.to_le_bytes());
        signature.copy_from_slice(&self.signature);
        bytes
    }

    /// Decodes a canonical [`ENDORSEMENT_BYTES`] endorsement buffer, rejecting any `not_after` above
    /// [`NO_EXPIRATION_SECS`] without verifying its Ed25519 signature.
    pub fn from_bytes(bytes: &[u8; ENDORSEMENT_BYTES]) -> Result<Self, UpdateError> {
        let mut reader = ByteReader { rest: bytes };
        let endorsement = Self {
            endorser: reader.read_array::<32>()?,
            not_after: u64::from_le_bytes(reader.read_array::<8>()?),
            signature: reader.read_array::<64>()?,
        };
        validate_not_after(endorsement.not_after)?;
        Ok(endorsement)
    }
}

/// Unencoded fields passed to [`encode_update`], covering every manifest field preceding the 64-byte signature.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug)]
pub struct UpdateFields<'a> {
    /// Version of the release, matching the first heading of the embedded changelog.
    pub version        : ReleaseVersion,
    /// `1..=MAX_UPDATE_TARGETS` per-target binary entries, each with a distinct [`UpdateTarget::triple`].
    pub targets        : &'a [UpdateTarget<'a>],
    /// Zlib-compressed bytes of the full `CHANGELOG.md` document.
    pub changelog_zlib : &'a [u8],
    /// Optional one-level endorsement of `signer` by a compiled-in key, present when `signer` is outside the compiled list.
    pub endorsement    : Option<UpdateEndorsement>,
    /// Ed25519 public key of the manifest signer.
    pub signer         : [u8; 32],
}

/// Decoded `update-v1` manifest borrowing from the input buffer.
///
/// [`parse_update`] checks canonical wire layout and bounds only. Callers must verify `signature` (over
/// [`UPDATE_DOMAIN`] followed by `signed_bytes`), any `endorsement`, and the compiled and revoked key lists before
/// trusting any field.
#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub struct ParsedUpdate<'a> {
    /// Release version encoded in the manifest.
    pub version        : ReleaseVersion,
    /// Zlib-compressed `CHANGELOG.md` payload borrowed from the manifest bytes.
    pub changelog_zlib : &'a [u8],
    /// Optional one-level key endorsement carried by the manifest.
    pub endorsement    : Option<UpdateEndorsement>,
    /// Ed25519 public key of the manifest signer.
    pub signer         : [u8; 32],
    /// Ed25519 signature of `signer` over [`UPDATE_DOMAIN`] concatenated with `signed_bytes`.
    pub signature      : [u8; 64],
    /// Exact contiguous prefix of the manifest preceding `signature`.
    pub signed_bytes   : &'a [u8],
    targets            : [UpdateTarget<'a>; MAX_UPDATE_TARGETS],
    target_count       : usize,
}

impl<'a> ParsedUpdate<'a> {
    /// Returns the slice of `1..=MAX_UPDATE_TARGETS` per-target entries decoded from the manifest.
    #[expect(
        clippy::indexing_slicing,
        reason = "the parse keeps target_count at most MAX_UPDATE_TARGETS"
    )]
    pub fn targets(&self) -> &[UpdateTarget<'a>] {
        &self.targets[..self.target_count]
    }

    /// Returns the target entry whose [`UpdateTarget::triple`] matches `triple`, if present.
    pub fn find_target(&self, triple: &str) -> Option<&UpdateTarget<'a>> {
        self.targets().iter().find(|target| target.triple == triple)
    }
}

/// Structural or bounds failure returned by [`encode_update`], [`parse_update`], or [`write_update_message`].
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum UpdateError {
    /// Caller-supplied output slice is too small to hold the encoded manifest (plus its 64-byte signature) or message.
    BufferTooSmall,
    /// Encoded or received manifest exceeds [`MAX_UPDATE_MANIFEST_BYTES`] (carries the actual byte length).
    TooLong(usize),
    /// Input ended before a complete manifest field could be read.
    Truncated,
    /// Leading magic or format version did not match [`UPDATE_MAGIC`] and [`UPDATE_FORMAT_VERSION`].
    BadHeader,
    /// Target count was `0` or exceeded [`MAX_UPDATE_TARGETS`] (carries the count).
    TargetCount(usize),
    /// A target triple was empty, exceeded [`MAX_TARGET_TRIPLE_BYTES`], or contained bytes outside ASCII letters,
    /// digits, `-`, `_`, and `.`.
    BadTriple,
    /// Two target entries shared the same triple, which would make target selection depend on list order.
    DuplicateTarget,
    /// A target's `inflated_bytes` or `compressed_bytes` was `0` or exceeded [`MAX_UPDATE_FILE_BYTES`] (carries the
    /// offending size).
    FileSize(u32),
    /// Endorsement presence byte was neither `0` (absent) nor `1` (present) (carries the raw byte).
    BadEndorsementMark(u8),
    /// Endorsement `not_after` exceeded [`NO_EXPIRATION_SECS`], which has no defined trust rule (carries the value).
    NotAfterOutOfRange(u64),
    /// Extra bytes followed the 64-byte signature, breaking canonical single-form encoding (carries the trailing count).
    TrailingBytes(usize),
}

impl fmt::Display for UpdateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall => f.write_str("does not fit its buffer"),
            Self::TooLong(len) => write!(f, "is {len} bytes long, above {MAX_UPDATE_MANIFEST_BYTES}"),
            Self::Truncated => f.write_str("ends inside a field"),
            Self::BadHeader => f.write_str("does not start with the header of update-v1"),
            Self::TargetCount(count) => write!(f, "lists {count} targets, outside 1 to {MAX_UPDATE_TARGETS}"),
            Self::BadTriple => f.write_str("names a target that is not a short ASCII target triple"),
            Self::DuplicateTarget => f.write_str("lists one target twice"),
            Self::FileSize(size) => write!(
                f,
                "gives a file size of {size} bytes, outside 1 to {MAX_UPDATE_FILE_BYTES}"
            ),
            Self::BadEndorsementMark(mark) => write!(f, "marks its endorsement with {mark}, outside 0 and 1"),
            Self::NotAfterOutOfRange(not_after) => {
                write!(f, "has an endorsement ending at {not_after}, past the year 9999")
            }
            Self::TrailingBytes(count) => write!(f, "has {count} bytes after its signature"),
        }
    }
}

/// One parsed line of `CHANGELOG.md` in the strict Markdown subset shared by `nak-pack`, `nak-host/build.rs`, and
/// `about:updates`.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ChangelogLine<'a> {
    /// Release heading `## vX.Y.Z (YYYY-MM-DD)` with a valid [`ReleaseVersion`] and calendar date.
    Release {
        /// Parsed release version from the heading.
        version: ReleaseVersion,
        /// Validated calendar date slice in `YYYY-MM-DD` form.
        date: &'a str,
    },
    /// Section heading `### Title`, trimmed and free of control and bidi format characters.
    Section(&'a str),
    /// Bullet entry `- text`, trimmed and free of control and bidi format characters.
    Item(&'a str),
    /// Empty line.
    Blank,
}

/// Grammar or structural failure returned by [`validate_changelog`], carrying 1-based line numbers where applicable.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChangelogError {
    /// Line did not match a release heading, section heading, bullet item, or blank line (carries the 1-based line).
    BadLine(usize),
    /// Section heading appeared before the first release heading (carries the 1-based line).
    SectionOutsideRelease(usize),
    /// Bullet item appeared before the first section heading of its release (carries the 1-based line).
    ItemOutsideSection(usize),
    /// Release version was equal to or greater than the preceding release heading, breaking the rule that the first
    /// heading is always the highest version used as the manifest version (carries the 1-based line).
    VersionNotDescending(usize),
    /// A release heading or section heading had no bullet item before the next heading or end of file (carries the
    /// 1-based line of the empty heading).
    HeadingWithoutItem(usize),
    /// Document contained no release heading.
    NoRelease,
    /// Document exceeded [`MAX_CHANGELOG_BYTES`] (carries the byte length).
    TooLong(usize),
}

impl fmt::Display for ChangelogError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadLine(line) => write!(
                f,
                "has line {line}, which is not a release heading, a section, an item or an empty line"
            ),
            Self::SectionOutsideRelease(line) => write!(f, "has a section before the first release, line {line}"),
            Self::ItemOutsideSection(line) => write!(f, "has an item outside a section, line {line}"),
            Self::VersionNotDescending(line) => {
                write!(f, "has a release at or above the release before it, line {line}")
            }
            Self::HeadingWithoutItem(line) => write!(f, "has a heading without an item under it, line {line}"),
            Self::NoRelease => f.write_str("does not hold a release heading"),
            Self::TooLong(len) => write!(f, "is {len} bytes long, above {MAX_CHANGELOG_BYTES}"),
        }
    }
}

/// Encodes `fields` in canonical little-endian `update-v1` order into `out` without allocation, returning the length of
/// the signed prefix while verifying `out` has room for the 64-byte signature immediately following it.
pub fn encode_update(fields: &UpdateFields<'_>, out: &mut [u8]) -> Result<usize, UpdateError> {
    let targets = fields.targets;
    if !(1..=MAX_UPDATE_TARGETS).contains(&targets.len()) {
        return Err(UpdateError::TargetCount(targets.len()));
    }
    for (index, target) in targets.iter().enumerate() {
        validate_target(target)?;
        if targets
            .iter()
            .take(index)
            .any(|earlier| earlier.triple == target.triple)
        {
            return Err(UpdateError::DuplicateTarget);
        }
    }
    if let Some(endorsement) = fields.endorsement {
        validate_not_after(endorsement.not_after)?;
    }
    let triple_bytes: usize = targets.iter().map(|target| target.triple.len()).sum();
    let endorsement_bytes = fields.endorsement.map_or(0, |_| ENDORSEMENT_BYTES);
    let manifest_len = FIXED_FIELD_BYTES
        + targets.len() * TARGET_FIELD_BYTES
        + triple_bytes
        + fields.changelog_zlib.len()
        + endorsement_bytes;
    if manifest_len > MAX_UPDATE_MANIFEST_BYTES {
        return Err(UpdateError::TooLong(manifest_len));
    }
    if out.len() < manifest_len {
        return Err(UpdateError::BufferTooSmall);
    }

    let mut writer = ByteWriter { out, at: 0 };
    writer.write_bytes(&UPDATE_MAGIC)?;
    writer.write_bytes(&UPDATE_FORMAT_VERSION.to_le_bytes())?;
    for number in [fields.version.major, fields.version.minor, fields.version.patch] {
        writer.write_bytes(&number.to_le_bytes())?;
    }
    writer.write_bytes(&[targets.len() as u8])?;
    for target in targets {
        writer.write_bytes(&[target.triple.len() as u8])?;
        writer.write_bytes(target.triple.as_bytes())?;
        writer.write_bytes(&target.sha256)?;
        writer.write_bytes(&target.inflated_bytes.to_le_bytes())?;
        writer.write_bytes(&target.compressed_bytes.to_le_bytes())?;
    }
    writer.write_bytes(&(fields.changelog_zlib.len() as u32).to_le_bytes())?;
    writer.write_bytes(fields.changelog_zlib)?;
    match fields.endorsement {
        Some(endorsement) => {
            writer.write_bytes(&[ENDORSEMENT_PRESENT])?;
            writer.write_bytes(&endorsement.to_bytes())?;
        }
        None => writer.write_bytes(&[ENDORSEMENT_ABSENT])?,
    }
    writer.write_bytes(&fields.signer)?;
    Ok(writer.at)
}

/// Parses an `update-v1` manifest and checks its canonical wire layout, bounds, and target uniqueness without verifying
/// any Ed25519 signature. Callers must verify the manifest signature and any endorsement before trusting the result.
// @SECURITY Bytes after the signature fail, so a manifest has one byte form and the signature covers all of it
pub fn parse_update(bytes: &[u8]) -> Result<ParsedUpdate<'_>, UpdateError> {
    if bytes.len() > MAX_UPDATE_MANIFEST_BYTES {
        return Err(UpdateError::TooLong(bytes.len()));
    }
    let mut reader = ByteReader { rest: bytes };
    if reader.read_array::<4>()? != UPDATE_MAGIC || reader.read_u16()? != UPDATE_FORMAT_VERSION {
        return Err(UpdateError::BadHeader);
    }
    let version = ReleaseVersion {
        major: reader.read_u16()?,
        minor: reader.read_u16()?,
        patch: reader.read_u16()?,
    };
    let target_count = usize::from(reader.read_u8()?);
    if !(1..=MAX_UPDATE_TARGETS).contains(&target_count) {
        return Err(UpdateError::TargetCount(target_count));
    }
    let mut targets = [TARGET_FILLER; MAX_UPDATE_TARGETS];
    for index in 0..target_count {
        let triple_len = usize::from(reader.read_u8()?);
        let triple = reader.read_bytes(triple_len)?;
        let triple = core::str::from_utf8(triple).map_err(|_| UpdateError::BadTriple)?;
        let target = UpdateTarget {
            triple,
            sha256: reader.read_array::<32>()?,
            inflated_bytes: reader.read_u32()?,
            compressed_bytes: reader.read_u32()?,
        };
        validate_target(&target)?;
        if targets.iter().take(index).any(|earlier| earlier.triple == triple) {
            return Err(UpdateError::DuplicateTarget);
        }
        if let Some(slot) = targets.get_mut(index) {
            *slot = target;
        }
    }
    let changelog_len = reader.read_u32()? as usize;
    let changelog_zlib = reader.read_bytes(changelog_len)?;
    let endorsement = match reader.read_u8()? {
        ENDORSEMENT_ABSENT => None,
        ENDORSEMENT_PRESENT => Some(UpdateEndorsement::from_bytes(
            &reader.read_array::<ENDORSEMENT_BYTES>()?,
        )?),
        mark => return Err(UpdateError::BadEndorsementMark(mark)),
    };
    let signer = reader.read_array::<32>()?;
    let signed_len = bytes.len() - reader.rest.len();
    let signature = reader.read_array::<64>()?;
    if !reader.rest.is_empty() {
        return Err(UpdateError::TrailingBytes(reader.rest.len()));
    }
    let (signed_bytes, _) = bytes.split_at(signed_len);
    Ok(ParsedUpdate {
        version,
        changelog_zlib,
        endorsement,
        signer,
        signature,
        signed_bytes,
        targets,
        target_count,
    })
}

/// Writes the manifest signing message (`UPDATE_DOMAIN` followed by `signed_bytes`) into `out`, returning its byte
/// length.
pub fn write_update_message(signed_bytes: &[u8], out: &mut [u8]) -> Result<usize, UpdateError> {
    let message_len = UPDATE_DOMAIN.len() + signed_bytes.len();
    let Some(message) = out.get_mut(..message_len) else {
        return Err(UpdateError::BufferTooSmall);
    };
    let (domain, rest) = message.split_at_mut(UPDATE_DOMAIN.len());
    domain.copy_from_slice(UPDATE_DOMAIN);
    rest.copy_from_slice(signed_bytes);
    Ok(message_len)
}

/// Builds the fixed-size endorsement signing message (`ENDORSEMENT_DOMAIN || endorser || signer || not_after_le`).
pub fn build_endorsement_message(
    endorser: &[u8; 32],
    signer: &[u8; 32],
    not_after: u64,
) -> [u8; ENDORSEMENT_MESSAGE_BYTES] {
    let mut message = [0; ENDORSEMENT_MESSAGE_BYTES];
    let (domain, rest) = message.split_at_mut(ENDORSEMENT_DOMAIN.len());
    let (endorser_bytes, rest) = rest.split_at_mut(32);
    let (signer_bytes, not_after_bytes) = rest.split_at_mut(32);
    domain.copy_from_slice(ENDORSEMENT_DOMAIN);
    endorser_bytes.copy_from_slice(endorser);
    signer_bytes.copy_from_slice(signer);
    not_after_bytes.copy_from_slice(&not_after.to_le_bytes());
    message
}

/// Validates a single [`UpdateTarget`]'s triple syntax and compressed/inflated byte bounds (`1..=MAX_UPDATE_FILE_BYTES`)
/// using the exact rules enforced by [`encode_update`] and [`parse_update`].
pub fn validate_target(target: &UpdateTarget<'_>) -> Result<(), UpdateError> {
    let triple = target.triple.as_bytes();
    let is_triple_byte = |byte: &u8| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.');
    let has_stray_dot =
        triple.starts_with(b".") || triple.ends_with(b".") || triple.windows(2).any(|pair| pair == b"..");
    if triple.is_empty()
        || triple.len() > MAX_TARGET_TRIPLE_BYTES
        || !triple.iter().all(is_triple_byte)
        || has_stray_dot
    {
        return Err(UpdateError::BadTriple);
    }
    for size in [target.inflated_bytes, target.compressed_bytes] {
        if !(1..=MAX_UPDATE_FILE_BYTES).contains(&size) {
            return Err(UpdateError::FileSize(size));
        }
    }
    Ok(())
}

/// Parses one line of `CHANGELOG.md` (with line endings already stripped) in the strict Markdown subset, returning
/// `None` if the line falls outside the grammar or carries an invalid date, control or bidi format characters, or
/// outer whitespace.
pub fn parse_changelog_line(line: &str) -> Option<ChangelogLine<'_>> {
    if line.is_empty() {
        return Some(ChangelogLine::Blank);
    }
    if let Some(heading) = line.strip_prefix("## v") {
        let (version, date) = heading.split_once(" (")?;
        let date = date.strip_suffix(')')?;
        let version = ReleaseVersion::parse(version)?;
        return is_valid_date(date).then_some(ChangelogLine::Release { version, date });
    }
    if let Some(title) = line.strip_prefix("### ") {
        return is_changelog_text(title).then_some(ChangelogLine::Section(title));
    }
    let item = line.strip_prefix("- ")?;
    is_changelog_text(item).then_some(ChangelogLine::Item(item))
}

/// Validates an entire `CHANGELOG.md` document against [`MAX_CHANGELOG_BYTES`], structural hierarchy, non-empty
/// headings, and strictly descending release versions, returning the first (highest) [`ReleaseVersion`].
pub fn validate_changelog(text: &str) -> Result<ReleaseVersion, ChangelogError> {
    if text.len() > MAX_CHANGELOG_BYTES {
        return Err(ChangelogError::TooLong(text.len()));
    }
    let mut first_release = None;
    let mut last_release: Option<ReleaseVersion> = None;
    let mut is_in_section = false;
    let mut empty_release = None;
    let mut empty_section = None;
    for (line, number) in text.lines().zip(1..) {
        match parse_changelog_line(line).ok_or(ChangelogError::BadLine(number))? {
            ChangelogLine::Release { version, .. } => {
                if let Some(heading) = empty_section.or(empty_release) {
                    return Err(ChangelogError::HeadingWithoutItem(heading));
                }
                if last_release.is_some_and(|last| version >= last) {
                    return Err(ChangelogError::VersionNotDescending(number));
                }
                first_release = first_release.or(Some(version));
                last_release = Some(version);
                is_in_section = false;
                empty_release = Some(number);
            }
            ChangelogLine::Section(_) if last_release.is_none() => {
                return Err(ChangelogError::SectionOutsideRelease(number));
            }
            ChangelogLine::Section(_) => {
                if let Some(heading) = empty_section {
                    return Err(ChangelogError::HeadingWithoutItem(heading));
                }
                is_in_section = true;
                empty_section = Some(number);
            }
            ChangelogLine::Item(_) if !is_in_section => return Err(ChangelogError::ItemOutsideSection(number)),
            ChangelogLine::Item(_) => {
                empty_release = None;
                empty_section = None;
            }
            ChangelogLine::Blank => {}
        }
    }
    if let Some(heading) = empty_section.or(empty_release) {
        return Err(ChangelogError::HeadingWithoutItem(heading));
    }
    first_release.ok_or(ChangelogError::NoRelease)
}

struct ByteWriter<'a> {
    out: &'a mut [u8],
    at: usize,
}

impl ByteWriter<'_> {
    fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), UpdateError> {
        let end = self.at + bytes.len();
        let Some(destination) = self.out.get_mut(self.at..end) else {
            return Err(UpdateError::BufferTooSmall);
        };
        destination.copy_from_slice(bytes);
        self.at = end;
        Ok(())
    }
}

struct ByteReader<'a> {
    rest: &'a [u8],
}

impl<'a> ByteReader<'a> {
    fn read_bytes(&mut self, len: usize) -> Result<&'a [u8], UpdateError> {
        let Some((bytes, rest)) = self.rest.split_at_checked(len) else {
            return Err(UpdateError::Truncated);
        };
        self.rest = rest;
        Ok(bytes)
    }

    fn read_array<const N: usize>(&mut self) -> Result<[u8; N], UpdateError> {
        let (array, rest) = self.rest.split_first_chunk::<N>().ok_or(UpdateError::Truncated)?;
        self.rest = rest;
        Ok(*array)
    }

    fn read_u8(&mut self) -> Result<u8, UpdateError> {
        Ok(u8::from_le_bytes(self.read_array::<1>()?))
    }

    fn read_u16(&mut self) -> Result<u16, UpdateError> {
        Ok(u16::from_le_bytes(self.read_array::<2>()?))
    }

    fn read_u32(&mut self) -> Result<u32, UpdateError> {
        Ok(u32::from_le_bytes(self.read_array::<4>()?))
    }
}

fn validate_not_after(not_after: u64) -> Result<(), UpdateError> {
    if not_after > NO_EXPIRATION_SECS {
        return Err(UpdateError::NotAfterOutOfRange(not_after));
    }
    Ok(())
}

fn parse_version_number(text: &str) -> Option<u16> {
    let is_decimal = !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit());
    let has_leading_zero = text.len() > 1 && text.starts_with('0');
    if !is_decimal || has_leading_zero {
        return None;
    }
    text.parse().ok()
}

fn is_valid_date(date: &str) -> bool {
    let Ok([y0, y1, y2, y3, b'-', m0, m1, b'-', d0, d1]) = <[u8; 10]>::try_from(date.as_bytes()) else {
        return false;
    };
    let digits = [y0, y1, y2, y3, m0, m1, d0, d1];
    if !digits.iter().all(u8::is_ascii_digit) {
        return false;
    }
    let read_number = |digits: &[u8]| {
        digits
            .iter()
            .fold(0_u32, |value, &digit| value * 10 + u32::from(digit - b'0'))
    };
    let year = read_number(&[y0, y1, y2, y3]);
    let month = read_number(&[m0, m1]);
    let day = read_number(&[d0, d1]);
    let is_leap_year = year.is_multiple_of(4) && (!year.is_multiple_of(100) || year.is_multiple_of(400));
    let days_in_month = match month {
        2 if is_leap_year => 29,
        2 => 28,
        4 | 6 | 9 | 11 => 30,
        1..=12 => 31,
        _ => return false,
    };
    (1..=days_in_month).contains(&day)
}

// @SECURITY A bidi format character reorders the text around it on screen, so a line cannot show other words than
// the bytes the release signed
fn is_changelog_text(text: &str) -> bool {
    let is_trimmed = text.chars().next().is_some_and(|first| !first.is_whitespace())
        && text.chars().last().is_some_and(|last| !last.is_whitespace());
    is_trimmed && !text.chars().any(|c| c.is_control() || is_bidi_format(c))
}

fn is_bidi_format(c: char) -> bool {
    matches!(c, '\u{200E}' | '\u{200F}' | '\u{061C}' | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}')
}

#[cfg(test)]
mod tests;
