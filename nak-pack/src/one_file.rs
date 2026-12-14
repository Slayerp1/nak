//! Reader for bare and one-file `.nak` apps (`[image][index][assets]`), whole or inside a range such as a bundle.
//! Delimits the image via its signed [`AssetIndexRecord`] and checks every range before exposing the image or assets.

use std::fmt;
use std::fs::{self, File};
use std::io;
use std::path::Path;

use sha2::{Digest, Sha256};

use nak_abi::nak_file::{
    ASSET_INDEX_RECORD_BYTES, AssetIndexRecord, EnvelopeError, MAX_TRAILING_TLV_BYTES, NAK_MAGIC, NakHeader,
    SectionLayout, TLV_HEADER_BYTES, TLV_TAG_ASSET_INDEX, parse_nak_envelope,
};

use crate::asset_index::{AssetIndex, AssetIndexError, VerifiedAssetIndex};
use crate::site::open_regular_file;

const HEADER_BYTES: u64 = size_of::<NakHeader>() as u64;
const HASH_CHUNK_BYTES: u64 = 1 << 20;

/// The image of a `.nak` file and, for the one file, the assets after it.
#[derive(Debug)]
pub struct NakFile {
    /// The bytes of the image, the bare `.nak` byte for byte. Its signature is not checked yet.
    pub image: Vec<u8>,
    /// The index and the assets after the image of a one file, absent for a bare `.nak`.
    pub assets: Option<OneFileAssets>,
}

/// The asset index of a one file, checked against the `AssetIndexRecord` of its image, and the file its assets stay in.
#[derive(Debug)]
pub struct OneFileAssets {
    file: File,
    index: VerifiedAssetIndex,
    /// The offset in the file of each asset, in the order of the entries.
    starts: Vec<u64>,
}

/// One asset of a one file, where it lies in the file and what its entry in the index gives.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct OneFileAsset {
    /// The offset of the first byte of the asset in the file.
    pub offset: u64,
    /// The length of the asset in bytes, as its entry in the index gives it.
    pub len: u64,
    /// The SHA-256 of the asset that its entry in the signed index gives.
    pub sha256: [u8; 32],
    /// The width and the height of the picture, 0 by 0 when `nak-pack` did not size the file.
    pub size: [u16; 2],
}

/// Why `read_nak_file` refuses a file.
#[derive(Debug)]
pub enum NakFileError {
    /// The file does not open as a regular file or a read of it fails.
    Read(io::Error),
    /// The header or the signed records of the image do not parse.
    Envelope(EnvelopeError),
    /// The file ends before the end that the signed lengths give.
    Cut { expected: u64, actual: u64 },
    /// Bytes follow the end that the signed lengths give.
    Trailing { expected: u64, actual: u64 },
    /// The signed lengths of the image, its index and its assets add up past the largest offset of a file.
    TotalOverflow,
    /// The index after the image is not the one the image signs, or it does not parse.
    Index(AssetIndexError),
}

impl fmt::Display for NakFileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Read(error) => write!(f, "cannot be read, {error}"),
            Self::Envelope(error) => error.fmt(f),
            Self::Cut { expected, actual } => write!(
                f,
                "it is {actual} bytes long and ends before byte {expected}, where its signed lengths end it"
            ),
            Self::Trailing { expected, actual } => write!(
                f,
                "{} bytes follow byte {expected}, where its signed lengths end it",
                actual - expected
            ),
            Self::TotalOverflow => f.write_str("its signed lengths add up past the largest offset of a file"),
            Self::Index(AssetIndexError::NotOfImage) => {
                f.write_str("the asset index after its image is not the one the image signs")
            }
            Self::Index(error) => write!(f, "the asset index after its image does not parse, {error}"),
        }
    }
}

impl OneFileAssets {
    /// The bytes of the asset index after the image, the ones its `AssetIndexRecord` signs.
    pub fn index_bytes(&self) -> &[u8] {
        self.index.bytes()
    }

    /// The parsed asset index after the image.
    pub fn index(&self) -> AssetIndex<'_> {
        self.index.index()
    }

    /// The asset index after the image, verified against the `AssetIndexRecord` of the image.
    pub fn verified_index(&self) -> &VerifiedAssetIndex {
        &self.index
    }

    /// The asset of the route `route`, whose `?query` and `#fragment` the lookup cuts as a server of static files does.
    pub fn find(&self, route: &str) -> Option<OneFileAsset> {
        let path = route.split(['?', '#']).next().unwrap_or_default();
        let (at, entry) = self.index().find_with_position(path)?;
        Some(OneFileAsset {
            offset: *self.starts.get(at)?,
            len: entry.len,
            sha256: entry.sha256,
            size: entry.size,
        })
    }

    /// The route path and the place of every asset, in the order of the file.
    pub fn assets(&self) -> impl Iterator<Item = (&str, OneFileAsset)> + '_ {
        self.index().entries().zip(&self.starts).map(|(entry, &offset)| {
            let asset = OneFileAsset {
                offset,
                len: entry.len,
                sha256: entry.sha256,
                size: entry.size,
            };
            (entry.path, asset)
        })
    }

    /// Fills `buf` with the bytes of the file at `offset`, without moving a cursor, so several threads read at once.
    pub fn read_exact_at(&self, offset: u64, buf: &mut [u8]) -> io::Result<()> {
        read_exact_at(&self.file, offset, buf)
    }

    /// The SHA-256 of the bytes of `asset` in the file, read a chunk at a time.
    pub fn calculate_sha256(&self, asset: &OneFileAsset) -> io::Result<[u8; 32]> {
        let mut hasher = Sha256::new();
        let mut chunk = vec![0; HASH_CHUNK_BYTES.min(asset.len) as usize];
        let mut done = 0;
        while done < asset.len {
            let len = (asset.len - done).min(chunk.len() as u64) as usize;
            let bytes = chunk.get_mut(..len).unwrap_or_default();
            self.read_exact_at(asset.offset + done, bytes)?;
            hasher.update(&*bytes);
            done += len as u64;
        }
        Ok(hasher.finalize().into())
    }
}

/// Reads the image of the `.nak` file at `path`, and for the one file its asset index, checked against the record of the
/// image. A file with the record whose length ends at its image is a bare `.nak` with its index beside it. The caller
/// checks the signature of the image before it uses a byte of the file.
// @SECURITY The file opens as a regular file through `open_regular_file`, so a FIFO at `path` fails at once and does not
// hold the reader
pub fn read_nak_file(path: &Path) -> Result<NakFile, NakFileError> {
    let canonical = fs::canonicalize(path).map_err(NakFileError::Read)?;
    let (file, metadata) = open_regular_file(&canonical).map_err(NakFileError::Read)?;
    let len = metadata.len();
    read_nak_from_file(file, 0, len)
}

/// Reads the `.nak` file that lies in `file` from `offset` for `len` bytes, as `read_nak_file` reads a whole file.
/// Every read stays inside that range, the lengths of an error count from its start, and the offsets of the assets
/// count from the start of `file`.
pub fn read_nak_from_file(file: File, offset: u64, len: u64) -> Result<NakFile, NakFileError> {
    let file_len = file.metadata().map_err(NakFileError::Read)?.len();
    let range_end = offset.checked_add(len).ok_or(NakFileError::TotalOverflow)?;
    if range_end > file_len {
        return Err(NakFileError::Cut {
            expected: len,
            actual: file_len.saturating_sub(offset),
        });
    }
    let mut image = vec![0; len.min(HEADER_BYTES) as usize];
    read_exact_at(&file, offset, &mut image).map_err(NakFileError::Read)?;
    let Some(payload_end) = calculate_payload_end(&image) else {
        return Err(NakFileError::Envelope(find_envelope_error(&image)));
    };
    let window_end = len.min(payload_end + MAX_TRAILING_TLV_BYTES as u64);
    image.resize(window_end as usize, 0);
    let window = image.get_mut(HEADER_BYTES as usize..).unwrap_or_default();
    read_exact_at(&file, offset + HEADER_BYTES, window).map_err(NakFileError::Read)?;
    let records = image.get(payload_end as usize..).unwrap_or_default();
    let Some(record) = find_asset_record(records) else {
        let tlv_bytes = len.saturating_sub(payload_end);
        if tlv_bytes > MAX_TRAILING_TLV_BYTES as u64 {
            let tlv_bytes = usize::try_from(tlv_bytes).unwrap_or(usize::MAX);
            return Err(NakFileError::Envelope(EnvelopeError::TrailingTlvTooLarge(tlv_bytes)));
        }
        parse_nak_envelope(&image).map_err(NakFileError::Envelope)?;
        return Ok(NakFile { image, assets: None });
    };
    let image_len = payload_end + u64::from(record.tlv_total_bytes);
    if record.tlv_total_bytes as usize > MAX_TRAILING_TLV_BYTES {
        let error = EnvelopeError::TrailingTlvTooLarge(record.tlv_total_bytes as usize);
        return Err(NakFileError::Envelope(error));
    }
    if image_len > len {
        return Err(NakFileError::Cut {
            expected: image_len,
            actual: len,
        });
    }
    image.truncate(image_len as usize);
    image.shrink_to_fit();
    parse_nak_envelope(&image).map_err(NakFileError::Envelope)?;
    if len == image_len {
        return Ok(NakFile { image, assets: None });
    }
    // @SECURITY The envelope parse above holds `index_bytes` inside `MAX_ASSET_INDEX_BYTES`, which bounds the buffer below
    let region = image_len + u64::from(record.index_bytes);
    let expected = (region.checked_add(record.assets_total_bytes)).ok_or(NakFileError::TotalOverflow)?;
    if len < expected {
        return Err(NakFileError::Cut { expected, actual: len });
    }
    if len > expected {
        return Err(NakFileError::Trailing { expected, actual: len });
    }
    let mut index = vec![0; record.index_bytes as usize];
    read_exact_at(&file, offset + image_len, &mut index).map_err(NakFileError::Read)?;
    let index = VerifiedAssetIndex::verify(&record, index).map_err(NakFileError::Index)?;
    let starts = calculate_starts(index.index(), offset + region);
    Ok(NakFile {
        image,
        assets: Some(OneFileAssets { file, index, starts }),
    })
}

fn calculate_starts(parsed: AssetIndex<'_>, region: u64) -> Vec<u64> {
    let mut starts = Vec::with_capacity(parsed.len());
    let mut offset = region;
    for entry in parsed.entries() {
        starts.push(offset);
        offset += entry.len;
    }
    starts
}

// The end of `.data` in the file, when the header of `head` has the magic and sizes that `SectionLayout` accepts
fn calculate_payload_end(head: &[u8]) -> Option<u64> {
    let header: NakHeader = bytemuck::pod_read_unaligned(head.first_chunk::<{ size_of::<NakHeader>() }>()?);
    if header.magic != NAK_MAGIC || SectionLayout::from_header(&header).is_err() {
        return None;
    }
    Some(HEADER_BYTES + u64::from(header.code_size) + u64::from(header.rodata_size) + u64::from(header.data_size))
}

// The parse of a head without a valid header ends at the header, and a parse that passes it stops at the payload
fn find_envelope_error(head: &[u8]) -> EnvelopeError {
    match parse_nak_envelope(head) {
        Err(error) => error,
        Ok(_) => EnvelopeError::TooShort { len: head.len() },
    }
}

// The walk stops at the first record past `TLV_TAG_ASSET_INDEX`, since the tags ascend, and at a record that does not
// fit. A record found here only places the end of the image, and `parse_nak_envelope` checks every record after it
fn find_asset_record(mut records: &[u8]) -> Option<AssetIndexRecord> {
    while let Some((head, rest)) = records.split_first_chunk::<TLV_HEADER_BYTES>() {
        let [tag_low, tag_high, len @ ..] = *head;
        let tag = u16::from_le_bytes([tag_low, tag_high]);
        if tag > TLV_TAG_ASSET_INDEX {
            return None;
        }
        let (value, after) = rest.split_at_checked(u32::from_le_bytes(len) as usize)?;
        if tag == TLV_TAG_ASSET_INDEX {
            return (value.len() == ASSET_INDEX_RECORD_BYTES).then(|| bytemuck::pod_read_unaligned(value));
        }
        records = after;
    }
    None
}

#[cfg(unix)]
fn read_exact_at(file: &File, offset: u64, buf: &mut [u8]) -> io::Result<()> {
    std::os::unix::fs::FileExt::read_exact_at(file, buf, offset)
}

#[cfg(windows)]
fn read_exact_at(file: &File, mut offset: u64, mut buf: &mut [u8]) -> io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !buf.is_empty() {
        match file.seek_read(buf, offset) {
            Ok(0) => return Err(io::Error::from(io::ErrorKind::UnexpectedEof)),
            Ok(read) => {
                buf = buf.get_mut(read..).unwrap_or_default();
                offset += read as u64;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}
