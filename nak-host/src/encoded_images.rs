//! The PNG, JPEG and WebP pictures a guest hands as encoded bytes. Reads their headers in Pass 0, keeps their copies
//! outside `.rodata` for `IMAGE_CLOCK`, and decodes them into premultiplied mip chains under the limits of the Host.
#![forbid(unsafe_code)]
#![warn(clippy::indexing_slicing)]

use std::any::Any;
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::io::Cursor;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::time::Duration;

use image_webp::WebPDecoder;
use png::{BitDepth, Transformations};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use nak_pack::header_walk::{
    BrokenHeader, JPEG_SIGNATURE, MAX_DECODED_BYTES, MAX_SIDE, PNG_SIGNATURE, is_webp, orient_size, parse_png_chunk,
    validate_size, walk_jpeg_markers, walk_png_chunks, walk_webp_chunks,
};

use crate::sandbox::{AppendError, GuestArena};

/// The bytes of the copies of encoded files outside `.rodata` that one frame holds, and that a View keeps past the end of a
/// frame.
pub(crate) const MAX_ENCODED_BYTES: usize = 16 << 20;
pub(crate) const IMAGE_CLOCK: Duration = Duration::from_secs(60);
const IMAGE_CLOCK_US: u64 = IMAGE_CLOCK.as_micros() as u64;
pub(crate) const MAX_UNSEEN_ENTRIES: usize = 4096;
const INLINE_MAX_ENCODED_BYTES: u32 = 64 << 10;
const INLINE_MAX_SIDE: u16 = 4096;
// @PERF The slowest of the three decoders, lossy WebP, takes 8.4 to 10 ns per pixel with its levels, so 2 ms hold 200,000
const INLINE_PIXELS_PER_JOB: u64 = 200_000;
pub(crate) const RGBA_BYTES: usize = 4;
const MAX_PNG_IMAGE_DATA_SLACK: u64 = 64 << 10;
#[rustfmt::skip]
const ADAM7_PASSES: [Adam7Pass; 7] = [
    Adam7Pass { x_offset: 0, x_step: 8, y_offset: 0, y_step: 8 },
    Adam7Pass { x_offset: 4, x_step: 8, y_offset: 0, y_step: 8 },
    Adam7Pass { x_offset: 0, x_step: 4, y_offset: 4, y_step: 8 },
    Adam7Pass { x_offset: 2, x_step: 4, y_offset: 0, y_step: 4 },
    Adam7Pass { x_offset: 0, x_step: 2, y_offset: 2, y_step: 4 },
    Adam7Pass { x_offset: 1, x_step: 2, y_offset: 0, y_step: 2 },
    Adam7Pass { x_offset: 0, x_step: 1, y_offset: 1, y_step: 2 },
];
#[cfg(feature = "panic-probe")]
const PANIC_PROBE_INSIDE: &[u8] = b"nak panic probe inside decoder code";
#[cfg(feature = "panic-probe")]
const PANIC_PROBE_OUTSIDE: &[u8] = b"nak panic probe outside decoder code";

thread_local! {
    static RUNS_DECODER_CODE: Cell<bool> = const { Cell::new(false) };
    static HAS_DECODER_PANIC: Cell<bool> = const { Cell::new(false) };
}

/// Whether a panic of this thread unwinds to `guard_decoder_code`. Only the first one of a run of the guard does, so a
/// panic of a destructor while it unwinds ends the process with a report.
pub(crate) fn claim_decoder_panic() -> bool {
    RUNS_DECODER_CODE.get() && !HAS_DECODER_PANIC.replace(true)
}

/// The pictures of a View that a guest hands as the bytes of a PNG, JPEG or WebP file, keyed by the offset and the
/// length of those bytes, each with the header it gave and a copy of the bytes outside `.rodata`. It goes with the View
/// into each render job, so Pass 0 reads the header of a picture once. A picture that frames leave out keeps its entry
/// for `IMAGE_CLOCK` from the first frame that leaves it out, so its GPU image serves it when it returns.
#[rustfmt::skip]
#[derive(Default)]
pub struct EncodedImages {
    entries            : HashMap<[u32; 2], EncodedImage>,
    held_bytes         : usize,
    frame_bytes        : usize,
    frame_rodata_bytes : u32,
    frame              : u64,
    frame_us           : u64,
    expiry_us          : Option<u64>,
    frame_keys         : Vec<[u32; 2]>,
    last_frame_keys    : Vec<[u32; 2]>,
    last_generation    : u64,
    inline_pixels      : u64,
    inline_levels      : Vec<DecodedEntry>,
    dead_generations   : Vec<EncodedId>,
    broken_lines       : Vec<String>,
}

impl EncodedImages {
    /// Opens the frame of Pass 0 at `now_us` of the clock of the Shell, and drops the entries whose clock reached
    /// `IMAGE_CLOCK`. The entries the last frame held do not have a clock, whatever time passed since that frame.
    pub(crate) fn start_frame(&mut self, now_us: u64) {
        self.frame += 1;
        self.frame_us = now_us;
        self.frame_bytes = 0;
        self.frame_rodata_bytes = 0;
        self.inline_pixels = 0;
        if self.expiry_us.is_some_and(|expiry_us| expiry_us <= now_us) {
            self.drop_expired();
        }
    }

    /// The index in `pictures` of the picture in the `len` bytes at `offset`, which a frame that shows the same bytes
    /// twice pushes once. Bytes in `.rodata` are parsed once, and other bytes are parsed again once they differ from the
    /// copy. A copy counts against the copies this frame holds, so a picture the frame shows further on keeps its entry.
    /// The new `.rodata` entries of one frame copy at most the bytes of `.rodata`, so keys that cut one file many ways
    /// stay bounded.
    pub(crate) fn capture(
        &mut self,
        arena: &GuestArena,
        offset: u32,
        len: u32,
        readable_tail: u32,
        pictures: &mut Vec<EncodedPicture>,
    ) -> Result<u32, AppendError> {
        if len == 0 {
            pictures.push(EncodedPicture {
                size_word: 0,
                is_path: false,
                id: EncodedId::BROKEN,
            });
            return Ok(pictures.len() as u32 - 1);
        }
        let key = [offset, len];
        let frame = self.frame;
        if let Some(image) = self.entries.get_mut(&key) {
            if image.frame == frame {
                return Ok(image.picture);
            }
            if image.is_rodata || arena.is_equal(offset, len, readable_tail, &image.bytes) {
                if image.bytes.len() > MAX_ENCODED_BYTES - self.frame_bytes {
                    return Err(AppendError::OutputFull);
                }
                image.frame = frame;
                image.clock_us = None;
                image.picture = push_picture(pictures, key, image);
                self.frame_keys.push(key);
                self.frame_bytes += image.bytes.len();
                return Ok(image.picture);
            }
            self.drop_entry(key);
        }
        let is_rodata = arena.is_rodata(offset, len);
        let room = if is_rodata {
            if len > arena.rodata_size() - self.frame_rodata_bytes {
                return Err(AppendError::OutputFull);
            }
            self.frame_rodata_bytes += len;
            len as usize
        } else {
            MAX_ENCODED_BYTES - self.frame_bytes
        };
        let mut bytes = Vec::new();
        arena.append_slice(offset, len, readable_tail, room, &mut bytes)?;
        let mut header = (parse_header(&bytes))
            .inspect_err(|broken| self.broken_lines.push(format_broken(key, broken)))
            .ok();
        let generation = if is_rodata {
            0
        } else {
            self.last_generation += 1;
            self.last_generation
        };
        if is_rodata {
            header = header.and_then(|header| self.decode_inline(&bytes, header, key));
            bytes = Vec::new();
        }
        self.held_bytes += bytes.len();
        self.frame_bytes += bytes.len();
        let mut image = EncodedImage {
            bytes: Arc::new(bytes),
            is_rodata,
            header,
            generation,
            frame,
            clock_us: None,
            picture: 0,
        };
        image.picture = push_picture(pictures, key, &image);
        self.frame_keys.push(key);
        let picture = image.picture;
        self.entries.insert(key, image);
        Ok(picture)
    }

    /// Ends the frame that Pass 0 just read. An entry the frame before held and this frame left out starts its clock at
    /// the time of this frame. Past `MAX_UNSEEN_ENTRIES` entries the frame left out, or past `MAX_ENCODED_BYTES` of
    /// copies, the oldest seen leave.
    pub(crate) fn finish_frame(&mut self) {
        if self.entries.is_empty() {
            return;
        }
        if self.frame_keys != self.last_frame_keys {
            self.start_clocks();
        }
        mem::swap(&mut self.frame_keys, &mut self.last_frame_keys);
        self.frame_keys.clear();
        let unseen = self.entries.len() - self.last_frame_keys.len();
        if unseen > MAX_UNSEEN_ENTRIES || self.held_bytes > MAX_ENCODED_BYTES {
            self.drop_oldest_unseen(unseen.saturating_sub(MAX_UNSEEN_ENTRIES));
        }
    }

    /// The bytes and the header of the picture of `id`. The bytes of `.rodata` are copied from `arena` again, and the copy
    /// of other bytes is shared.
    pub(crate) fn find_source(&self, arena: &GuestArena, id: EncodedId) -> Option<EncodedSource> {
        let image = (self.entries.get(&id.entry)).filter(|image| image.generation == id.generation)?;
        let header = image.header?;
        let bytes = if image.is_rodata {
            let [offset, len] = id.entry;
            let mut bytes = Vec::new();
            (arena.append_slice(offset, len, 0, len as usize, &mut bytes)).ok()?;
            Arc::new(bytes)
        } else {
            Arc::clone(&image.bytes)
        };
        Some(EncodedSource { header, bytes })
    }

    /// Makes the picture of `id` broken after its pixels failed to decode, so every later Pass 0 gives it the size 0 by 0.
    pub(crate) fn break_entry(&mut self, id: EncodedId, broken: &BrokenImage) {
        let image = (self.entries.get_mut(&id.entry)).filter(|image| image.generation == id.generation);
        if let Some(image) = image
            && image.header.take().is_some()
        {
            self.broken_lines.push(format_broken(id.entry, broken));
        }
    }

    /// The levels of the small `.rodata` pictures the render job decoded, which the View takes when it adopts the job.
    pub(crate) fn take_inline_levels(&mut self) -> Vec<DecodedEntry> {
        mem::take(&mut self.inline_levels)
    }

    /// The generations whose bytes changed or left, which the View takes when it adopts the job, so the table retires
    /// their images.
    pub(crate) fn take_dead_generations(&mut self) -> Vec<EncodedId> {
        mem::take(&mut self.dead_generations)
    }

    pub(crate) fn take_broken_lines(&mut self) -> Vec<String> {
        mem::take(&mut self.broken_lines)
    }

    /// Drops every picture after a failed Pass 0. The generations go on counting, so a picture of a later frame does not
    /// take the key of a GPU image of an earlier one.
    pub(crate) fn clear(&mut self) {
        let dropped = (self.entries.iter())
            .filter(|(_, image)| !image.is_rodata)
            .map(|(&entry, image)| EncodedId {
                entry,
                generation: image.generation,
            });
        self.dead_generations.extend(dropped);
        *self = Self {
            last_generation: self.last_generation,
            dead_generations: mem::take(&mut self.dead_generations),
            broken_lines: mem::take(&mut self.broken_lines),
            ..Self::default()
        };
    }

    #[cfg(test)]
    pub(crate) fn count_entries(&self) -> usize {
        self.entries.len()
    }

    // A small `.rodata` picture seen for the first time decodes here while the pixels of the job stay under their budget,
    // so an icon draws in the frame that brings it
    fn decode_inline(&mut self, bytes: &[u8], header: ImageHeader, entry: [u32; 2]) -> Option<ImageHeader> {
        let pixels = header.count_pixels();
        let is_small = entry[1] <= INLINE_MAX_ENCODED_BYTES
            && header.format != ImageFormat::MultiScanJpeg
            && header.size.iter().all(|&side| side <= INLINE_MAX_SIDE)
            && self.inline_pixels + pixels <= INLINE_PIXELS_PER_JOB;
        if !is_small {
            return Some(header);
        }
        self.inline_pixels += pixels;
        match decode_levels(bytes, header, 0) {
            Ok(levels) => {
                self.inline_levels.push(DecodedEntry {
                    id: EncodedId { entry, generation: 0 },
                    levels,
                });
                Some(header)
            }
            Err(broken) => {
                self.broken_lines.push(format_broken(entry, &broken));
                None
            }
        }
    }

    fn start_clocks(&mut self) {
        let Self {
            entries,
            frame,
            frame_us,
            expiry_us,
            last_frame_keys,
            ..
        } = self;
        for key in last_frame_keys.iter() {
            if let Some(image) = entries.get_mut(key)
                && image.frame != *frame
            {
                image.clock_us = Some(*frame_us);
                expiry_us.get_or_insert(*frame_us + IMAGE_CLOCK_US);
            }
        }
    }

    fn drop_entry(&mut self, key: [u32; 2]) {
        let Some(image) = self.entries.remove(&key) else {
            return;
        };
        self.held_bytes -= image.bytes.len();
        if !image.is_rodata {
            self.dead_generations.push(EncodedId {
                entry: key,
                generation: image.generation,
            });
        }
    }

    #[cold]
    #[inline(never)]
    fn drop_expired(&mut self) {
        let now_us = self.frame_us;
        let expired: Vec<[u32; 2]> = (self.entries.iter())
            .filter(|(_, image)| (image.clock_us).is_some_and(|clock_us| clock_us + IMAGE_CLOCK_US <= now_us))
            .map(|(&key, _)| key)
            .collect();
        for key in expired {
            self.drop_entry(key);
        }
        self.expiry_us = (self.entries.values())
            .filter_map(|image| image.clock_us)
            .min()
            .map(|clock_us| clock_us + IMAGE_CLOCK_US);
    }

    // The `count` entries the frame left out that were seen longest ago leave, then the copies outside `.rodata` after
    // them while the held bytes pass MAX_ENCODED_BYTES
    #[cold]
    #[inline(never)]
    fn drop_oldest_unseen(&mut self, count: usize) {
        let frame = self.frame;
        let mut unseen: Vec<[u32; 2]> = (self.entries.iter())
            .filter(|(_, image)| image.frame != frame)
            .map(|(&key, _)| key)
            .collect();
        let seen = |key: &[u32; 2]| self.entries.get(key).map(|image| image.frame);
        unseen.sort_unstable_by(|a, b| seen(a).cmp(&seen(b)).then(a.cmp(b)));
        for (rank, key) in unseen.into_iter().enumerate() {
            if rank < count {
                self.drop_entry(key);
            } else if self.held_bytes <= MAX_ENCODED_BYTES {
                return;
            } else if self.entries.get(&key).is_some_and(|image| !image.is_rodata) {
                self.drop_entry(key);
            }
        }
    }
}

/// The bytes of the entry `[offset, len]` of `EncodedImages` while they hold `generation`. A generation outside `.rodata`
/// whose bytes changed or left does not come back, and every generation of `.rodata` is 0.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct EncodedId {
    pub entry: [u32; 2],
    pub generation: u64,
}

impl EncodedId {
    pub(crate) const BROKEN: Self = Self {
        entry: [0; 2],
        generation: 0,
    };
}

/// A picture of a frame Pass 0 read from encoded bytes, with the size its header gives and the bytes it shows. `is_path`
/// marks the slot of a picture by path, which takes the size 0 and the id 0 of a broken picture until its file arrives and
/// fits in the padding after `size_word`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncodedPicture {
    pub(crate) size_word: u32,
    pub(crate) is_path: bool,
    pub(crate) id: EncodedId,
}

impl EncodedPicture {
    pub(crate) fn is_pending_path(&self) -> bool {
        self.is_path && self.size_word == 0 && self.id.generation != 0
    }
}

pub(crate) struct EncodedSource {
    pub(crate) header: ImageHeader,
    pub(crate) bytes: Arc<Vec<u8>>,
}

pub(crate) struct DecodedEntry {
    pub(crate) id: EncodedId,
    pub(crate) levels: DecodedLevels,
}

/// The pixels of a picture from one level of its mip chain down to 1 by 1, each level a run of whole rows of
/// premultiplied RGBA right after the level above it.
pub(crate) struct DecodedLevels {
    pub(crate) size: [u16; 2],
    pub(crate) bytes: Vec<u8>,
    /// Takes the bytes of the levels off the count of the decode threads when the levels drop.
    pub(crate) budget_guard: Option<Box<dyn Send>>,
}

impl PartialEq for DecodedLevels {
    fn eq(&self, other: &Self) -> bool {
        (self.size, &self.bytes) == (other.size, &other.bytes)
    }
}

impl Eq for DecodedLevels {}

impl fmt::Debug for DecodedLevels {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        (f.debug_struct("DecodedLevels"))
            .field("size", &self.size)
            .field("bytes", &self.bytes)
            .finish_non_exhaustive()
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) enum ImageFormat {
    Png,
    Jpeg,
    /// A progressive JPEG, or one whose first scan leaves out a component of its frame, which zune-jpeg decodes from
    /// the coefficients of the whole picture.
    MultiScanJpeg,
    WebP,
}

#[rustfmt::skip]
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub(crate) struct ImageHeader {
    size          : [u16; 2],
    orientation   : u16,
    format        : ImageFormat,
    has_alpha     : bool,
    /// The bytes the decoder holds beside the pixels it writes into the buffer of the decode.
    decoder_bytes : u32,
}

impl ImageHeader {
    /// The width and the height the picture shows at, swapped for an orientation that turns it by a quarter.
    pub(crate) fn oriented_size(&self) -> [u16; 2] {
        orient_size(self.size, self.orientation)
    }

    pub(crate) fn to_size_word(self) -> u32 {
        build_size_word(self.oriented_size())
    }

    /// The bytes a decode of the whole picture takes with its mip chain and the memory of its decoder, whatever level it
    /// is asked for. Once the decoder let go of its memory, a decode past level 0 copies the levels it keeps out of the
    /// chain, and an orientation that turns the picture fills a second chain.
    pub(crate) fn calculate_decoded_bytes(&self) -> u64 {
        let size = self.oriented_size();
        let chain = calculate_chain_bytes(size, 0) as u64;
        let after_decoder = if self.orientation == 1 {
            chain + calculate_chain_bytes(size, 1) as u64
        } else {
            2 * chain
        };
        (chain + u64::from(self.decoder_bytes)).max(after_decoder)
    }

    fn count_pixels(&self) -> u64 {
        let [width, height] = self.size.map(u64::from);
        width * height
    }
}

/// Why a picture draws as the broken image, which has the natural size 0 by 0 and shows its `bg_color` in its box.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum BrokenImage {
    UnknownFormat,
    BadHeader(String),
    InvalidSize { width: u32, height: u32 },
    BadBody(String),
    NoMemory(usize),
    Panic(String),
}

impl From<BrokenHeader> for BrokenImage {
    fn from(broken: BrokenHeader) -> Self {
        match broken {
            BrokenHeader::UnknownFormat => Self::UnknownFormat,
            BrokenHeader::BadHeader(error) => Self::BadHeader(error),
            BrokenHeader::InvalidSize { width, height } => Self::InvalidSize { width, height },
        }
    }
}

impl fmt::Display for BrokenImage {
    #[cold]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnknownFormat => write!(f, "its bytes are not a PNG, JPEG or WebP file"),
            Self::BadHeader(error) => write!(f, "its header is malformed ({error})"),
            Self::InvalidSize { width, height } => write!(
                f,
                "its {width} x {height} pixels have a side of 0 or past {MAX_SIDE}, or with the memory of their decoder pass the {} MiB a decoded picture may take",
                MAX_DECODED_BYTES >> 20
            ),
            Self::BadBody(error) => write!(f, "its pixels are malformed ({error})"),
            Self::NoMemory(bytes) => write!(
                f,
                "its {} MiB of decoded pixels did not find free memory",
                bytes.div_ceil(1 << 20)
            ),
            Self::Panic(message) => write!(f, "its decoder panicked ({message})"),
        }
    }
}

/// Runs `run` over bytes a guest controls. A panic inside it gives `BrokenImage::Panic`, and the panic hook leaves the
/// process running for it.
fn guard_decoder_code<T>(run: impl FnOnce() -> Result<T, BrokenImage>) -> Result<T, BrokenImage> {
    RUNS_DECODER_CODE.set(true);
    let result = panic::catch_unwind(AssertUnwindSafe(run));
    RUNS_DECODER_CODE.set(false);
    HAS_DECODER_PANIC.set(false);
    result.unwrap_or_else(|payload| Err(BrokenImage::Panic(format_panic(&*payload))))
}

/// Reads the header of the PNG, JPEG or WebP file in `bytes`, and refuses a size that would decode past
/// `MAX_DECODED_BYTES` before any pixel is decoded.
pub(crate) fn parse_header(bytes: &[u8]) -> Result<ImageHeader, BrokenImage> {
    #[cfg(feature = "panic-probe")]
    assert!(bytes != PANIC_PROBE_OUTSIDE, "the panic probe outside decoder code");
    guard_decoder_code(|| {
        #[cfg(feature = "panic-probe")]
        assert!(bytes != PANIC_PROBE_INSIDE, "the panic probe inside decoder code");
        if bytes.starts_with(PNG_SIGNATURE) {
            parse_png_header(bytes)
        } else if bytes.starts_with(JPEG_SIGNATURE) {
            parse_jpeg_header(bytes)
        } else if is_webp(bytes) {
            parse_webp_header(bytes)
        } else {
            Err(BrokenImage::UnknownFormat)
        }
    })
}

/// Decodes the file in `bytes`, whose header `parse_header` gave, into its levels from `level` down, turned by its
/// orientation and premultiplied when it has alpha. Every buffer of the levels comes from `try_reserve_exact`.
pub(crate) fn decode_levels(bytes: &[u8], header: ImageHeader, level: u8) -> Result<DecodedLevels, BrokenImage> {
    guard_decoder_code(|| {
        let size = header.oriented_size();
        let levels = count_levels(size);
        let chain_bytes = calculate_chain_bytes(size, 0);
        let level_bytes = header.count_pixels() as usize * RGBA_BYTES;
        // A picture that turns fills a second buffer with its chain, so the first holds level 0
        let mut pixels = reserve_bytes(if header.orientation == 1 {
            chain_bytes
        } else {
            level_bytes
        })?;
        pixels.resize(level_bytes, 0);
        match header.format {
            ImageFormat::Png => decode_png(bytes, &mut pixels)?,
            ImageFormat::Jpeg | ImageFormat::MultiScanJpeg => decode_jpeg(bytes, &mut pixels)?,
            ImageFormat::WebP => decode_webp(bytes, &mut pixels)?,
        }
        let mut chain = turn_by_orientation(pixels, header, chain_bytes)?;
        if header.has_alpha {
            premultiply(&mut chain);
        }
        let mut level_size = size;
        let mut level_start = 0;
        for _ in 1..levels {
            append_half_level(&mut chain, level_start, level_size);
            level_start += calculate_level_bytes(level_size);
            level_size = calculate_level_size(level_size, 1);
        }
        let level = level.min(levels - 1);
        if level == 0 {
            return Ok(DecodedLevels {
                size,
                bytes: chain,
                budget_guard: None,
            });
        }
        let kept_start = chain_bytes - calculate_chain_bytes(size, level);
        let mut kept = reserve_bytes(chain_bytes - kept_start)?;
        #[expect(
            clippy::indexing_slicing,
            reason = "the chain holds chain_bytes and kept_start sits below them"
        )]
        kept.extend_from_slice(&chain[kept_start..]);
        Ok(DecodedLevels {
            size: calculate_level_size(size, level),
            bytes: kept,
            budget_guard: None,
        })
    })
}

/// The count of levels of a mip chain whose largest level has `size`, down to 1 by 1.
pub(crate) fn count_levels(size: [u16; 2]) -> u8 {
    (u16::BITS - size[0].max(size[1]).max(1).leading_zeros()) as u8
}

pub(crate) fn calculate_level_size(size: [u16; 2], level: u8) -> [u16; 2] {
    size.map(|side| (side >> level).max(1))
}

/// The first level of the chain whose largest level has `size` whose levels down to 1 by 1 take at most `bytes`, or the
/// level of 1 by 1 when none does.
pub(crate) fn find_level_within(size: [u16; 2], bytes: u64) -> u8 {
    let last = count_levels(size) - 1;
    (0..last)
        .find(|&level| calculate_chain_bytes(size, level) as u64 <= bytes)
        .unwrap_or(last)
}

/// The bytes of the levels of a chain whose largest level has `size`, from `level` down.
pub(crate) fn calculate_chain_bytes(size: [u16; 2], level: u8) -> usize {
    (level..count_levels(size))
        .map(|level| calculate_level_bytes(calculate_level_size(size, level)))
        .sum()
}

pub(crate) fn calculate_level_bytes(size: [u16; 2]) -> usize {
    usize::from(size[0]) * usize::from(size[1]) * RGBA_BYTES
}

pub(crate) fn build_size_word([width, height]: [u16; 2]) -> u32 {
    u32::from(width) | u32::from(height) << 16
}

#[rustfmt::skip]
struct EncodedImage {
    bytes      : Arc<Vec<u8>>,
    is_rodata  : bool,
    header     : Option<ImageHeader>,
    generation : u64,
    frame      : u64,
    clock_us   : Option<u64>,
    picture    : u32,
}

fn push_picture(pictures: &mut Vec<EncodedPicture>, entry: [u32; 2], image: &EncodedImage) -> u32 {
    pictures.push(EncodedPicture {
        size_word: image.header.map_or(0, ImageHeader::to_size_word),
        is_path: false,
        id: EncodedId {
            entry,
            generation: image.generation,
        },
    });
    pictures.len() as u32 - 1
}

#[cold]
fn format_broken([offset, len]: [u32; 2], broken: &BrokenImage) -> String {
    format!("the picture of {len} B at {offset:#010x} is broken, {broken}")
}

struct Adam7Pass {
    x_offset: u32,
    x_step: u32,
    y_offset: u32,
    y_step: u32,
}

fn parse_png_header(bytes: &[u8]) -> Result<ImageHeader, BrokenImage> {
    let chunks = walk_png_chunks(bytes)?;
    let mut decoder = create_png_decoder(bytes);
    // `walk_png_chunks` checks the CRC of `IHDR`, `PLTE` and `eXIf`, so the header parse leaves the checksums off
    decoder.ignore_checksums(true);
    let info = decoder.read_header_info().map_err(to_bad_header)?;
    let size = validate_size(info.width, info.height, 0)?;
    let reader = decoder.read_info().map_err(to_bad_header)?;
    let info = reader.info();
    Ok(ImageHeader {
        size,
        orientation: chunks.parse_orientation(bytes),
        format: ImageFormat::Png,
        has_alpha: info.color_type.samples() % 2 == 0 || info.trns.is_some(),
        decoder_bytes: 0,
    })
}

fn parse_jpeg_header(bytes: &[u8]) -> Result<ImageHeader, BrokenImage> {
    let markers = walk_jpeg_markers(bytes)?;
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), build_jpeg_options());
    decoder.decode_headers().map_err(to_bad_header)?;
    let (width, height) = decoder.dimensions().unwrap_or_default();
    let [width, height] = [width, height].map(|side| side as u32);
    let decoder_bytes = markers.calculate_decoder_bytes([width, height]);
    Ok(ImageHeader {
        size: validate_size(width, height, decoder_bytes)?,
        orientation: markers.parse_orientation(bytes),
        format: if markers.is_multi_scan() {
            ImageFormat::MultiScanJpeg
        } else {
            ImageFormat::Jpeg
        },
        has_alpha: false,
        decoder_bytes: decoder_bytes as u32,
    })
}

// A browser ignores the EXIF of a WebP file, so its orientation is 1
fn parse_webp_header(bytes: &[u8]) -> Result<ImageHeader, BrokenImage> {
    walk_webp_chunks(bytes)?;
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(to_bad_header)?;
    let (width, height) = decoder.dimensions();
    let has_alpha = decoder.has_alpha();
    let pixels = u64::from(width) * u64::from(height);
    // @WORKAROUND The memory limit of image-webp 0.2.5 covers the metadata only, and the crate holds these bytes per
    // pixel beside the buffer it writes, measured with a peak allocator at 2,048 by 2,048.
    // Remove once that limit covers the planes (image-rs/image-webp#211).
    // Breaks at a version that holds more, so a new version needs the measurement again
    let decoder_bytes = if decoder.is_animated() {
        8 * pixels
    } else if decoder.is_lossy() {
        if has_alpha { 13 * pixels / 2 } else { 3 * pixels / 2 }
    } else if has_alpha {
        0
    } else {
        4 * pixels
    };
    Ok(ImageHeader {
        size: validate_size(width, height, decoder_bytes)?,
        orientation: 1,
        format: ImageFormat::WebP,
        has_alpha,
        decoder_bytes: decoder_bytes as u32,
    })
}

// png 0.18.1 inflates the ICC profile inside `read_info` up to its limit of 64 MiB, beside every limit of the Host, and
// drops every error of it, and it buffers the text chunks against the same limit, so the decoder skips both. The skip
// can stay at a new version, since the Host reads neither
fn create_png_decoder(bytes: &[u8]) -> png::Decoder<Cursor<&[u8]>> {
    let mut decoder = png::Decoder::new(Cursor::new(bytes));
    decoder.set_ignore_iccp_chunk(true);
    decoder.set_ignore_text_chunk(true);
    decoder
}

fn build_jpeg_options() -> DecoderOptions {
    (DecoderOptions::default())
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
}

fn decode_png(bytes: &[u8], pixels: &mut [u8]) -> Result<(), BrokenImage> {
    let mut decoder = create_png_decoder(bytes);
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(to_bad_body)?;
    validate_png_image_data(bytes, reader.info())?;
    let (color_type, bit_depth) = reader.output_color_type();
    let channels = color_type.samples();
    let len = pixels.len() / RGBA_BYTES * channels;
    if bit_depth != BitDepth::Eight || reader.output_buffer_size() != Some(len) {
        return Err(BrokenImage::BadBody(format!(
            "its rows decode to {color_type:?} at {bit_depth:?}"
        )));
    }
    #[expect(clippy::indexing_slicing, reason = "len counts the pixels in at most 4 channels")]
    reader.next_frame(&mut pixels[..len]).map_err(to_bad_body)?;
    expand_to_rgba(pixels, channels);
    Ok(())
}

// @SECURITY fdeflate 0.3.7 builds its table of 4096 entries for every dynamic block (`build_tables`), so 16 MiB of empty
// dynamic blocks in the `IDAT` of a picture of 1 by 1 took 765 ms, 46 ns a byte against 3.5 ns for a real picture. zlib
// stays under its raw rows plus 0.03 % and a fixed Huffman encoder under 12.5 %, so the `IDAT` chunks may hold a quarter
// more than the rows and 64 KiB. The `fdAT` chunks of the other frames stay out, so an animation of many frames passes
fn validate_png_image_data(bytes: &[u8], info: &png::Info) -> Result<(), BrokenImage> {
    let raw_bytes = calculate_png_raw_bytes(info);
    let most = raw_bytes * 5 / 4 + MAX_PNG_IMAGE_DATA_SLACK;
    let mut image_data = 0;
    let mut at = PNG_SIGNATURE.len();
    while let Some(chunk) = parse_png_chunk(bytes, at) {
        match &chunk.kind {
            b"IEND" => break,
            b"IDAT" => image_data += chunk.len as u64,
            _ => {}
        }
        if image_data > most {
            return Err(BrokenImage::BadBody(format!(
                "image data exceeds {most} B for {raw_bytes} B of raw rows"
            )));
        }
        at = chunk.end;
    }
    Ok(())
}

fn calculate_png_raw_bytes(info: &png::Info) -> u64 {
    let count_rows = |width: u32, lines: u32| {
        if width == 0 {
            0
        } else {
            u64::from(lines) * info.raw_row_length_from_width(width) as u64
        }
    };
    if !info.interlaced {
        return count_rows(info.width, info.height);
    }
    (ADAM7_PASSES.iter())
        .map(|pass| {
            let width = info.width.saturating_sub(pass.x_offset).div_ceil(pass.x_step);
            let lines = info.height.saturating_sub(pass.y_offset).div_ceil(pass.y_step);
            count_rows(width, lines)
        })
        .sum()
}

fn decode_jpeg(bytes: &[u8], pixels: &mut [u8]) -> Result<(), BrokenImage> {
    let markers = walk_jpeg_markers(bytes)?;
    markers.check_past_first_scan(bytes).map_err(BrokenImage::BadBody)?;
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), build_jpeg_options());
    decoder.decode_headers().map_err(to_bad_body)?;
    if decoder.output_buffer_size() != Some(pixels.len()) {
        return Err(BrokenImage::BadBody("its frame differs from its header".to_owned()));
    }
    decoder.decode_into(pixels).map_err(to_bad_body)
}

fn decode_webp(bytes: &[u8], pixels: &mut [u8]) -> Result<(), BrokenImage> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(to_bad_body)?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let len = pixels.len() / RGBA_BYTES * channels;
    if decoder.output_buffer_size() != Some(len) {
        return Err(BrokenImage::BadBody("its frame differs from its header".to_owned()));
    }
    #[expect(clippy::indexing_slicing, reason = "len counts the pixels in 3 or 4 channels")]
    decoder.read_image(&mut pixels[..len]).map_err(to_bad_body)?;
    expand_to_rgba(pixels, channels);
    Ok(())
}

fn expand_to_rgba(pixels: &mut [u8], channels: usize) {
    match channels {
        1 => expand_pixels(pixels, |[gray]: [u8; 1]| [gray, gray, gray, u8::MAX]),
        2 => expand_pixels(pixels, |[gray, alpha]: [u8; 2]| [gray, gray, gray, alpha]),
        3 => expand_pixels(pixels, |[red, green, blue]: [u8; 3]| [red, green, blue, u8::MAX]),
        _ => {}
    }
}

// The pixels of `CHANNELS` bytes sit packed at the front. Each round expands the back pixels whose packed bytes lie in
// front of the bytes they fill, and the last pixels, at most 3, expand from a copy of their packed bytes
fn expand_pixels<const CHANNELS: usize>(pixels: &mut [u8], to_rgba: impl Fn([u8; CHANNELS]) -> [u8; RGBA_BYTES]) {
    let mut count = pixels.len() / RGBA_BYTES;
    loop {
        let split = (count * CHANNELS).div_ceil(RGBA_BYTES);
        let Some((front, back)) = pixels.split_at_mut_checked(split * RGBA_BYTES) else {
            return;
        };
        if split == count {
            break;
        }
        let packed = front.as_chunks::<CHANNELS>().0.iter().skip(split);
        for (pixel, packed) in back
            .as_chunks_mut::<RGBA_BYTES>()
            .0
            .iter_mut()
            .zip(packed)
            .take(count - split)
        {
            *pixel = to_rgba(*packed);
        }
        count = split;
    }
    let mut copy = [0; 3 * RGBA_BYTES];
    for (copied, byte) in copy.iter_mut().zip(&*pixels) {
        *copied = *byte;
    }
    let packed = copy.as_chunks::<CHANNELS>().0;
    for (pixel, packed) in pixels
        .as_chunks_mut::<RGBA_BYTES>()
        .0
        .iter_mut()
        .zip(packed)
        .take(count)
    {
        *pixel = to_rgba(*packed);
    }
}

fn turn_by_orientation(pixels: Vec<u8>, header: ImageHeader, capacity: usize) -> Result<Vec<u8>, BrokenImage> {
    let [width, height] = header.size.map(|side| side as isize);
    let (start, step_x, step_y) = match header.orientation {
        2 => (width - 1, -1, width),
        3 => (width * height - 1, -1, -width),
        4 => ((height - 1) * width, 1, -width),
        5 => (0, width, 1),
        6 => ((height - 1) * width, -width, 1),
        7 => (width * height - 1, -width, -1),
        8 => (width - 1, width, -1),
        _ => return Ok(pixels),
    };
    let [turned_w, _] = header.oriented_size().map(usize::from);
    let source = pixels.as_chunks::<RGBA_BYTES>().0;
    let mut turned = reserve_bytes(capacity)?;
    turned.resize(pixels.len(), 0);
    for (y, row) in turned.chunks_exact_mut(turned_w * RGBA_BYTES).enumerate() {
        let mut at = start + y as isize * step_y;
        for pixel in row.as_chunks_mut::<RGBA_BYTES>().0 {
            #[expect(
                clippy::indexing_slicing,
                reason = "the start and the steps of each orientation walk the pixels of source"
            )]
            let from = source[at as usize];
            *pixel = from;
            at += step_x;
        }
    }
    Ok(turned)
}

fn premultiply(pixels: &mut [u8]) {
    for pixel in pixels.as_chunks_mut::<RGBA_BYTES>().0 {
        let alpha = u16::from(pixel[3]);
        for channel in &mut pixel[..3] {
            let product = u16::from(*channel) * alpha + 128;
            *channel = ((product + (product >> 8)) >> 8) as u8;
        }
    }
}

// The level below `size` takes the half of each side, at least 1. Each of its pixels averages a 2 by 2 block, and on a
// side of odd length the last pixel takes three pixels at weights 1, 2 and 1, so the odd last column and row run outside
// the loop the compiler vectorizes
fn append_half_level(chain: &mut Vec<u8>, start: usize, size: [u16; 2]) {
    let [width, height] = size.map(usize::from);
    let half = calculate_level_size(size, 1);
    let [half_w, half_h] = half.map(usize::from);
    let half_start = chain.len();
    chain.resize(half_start + calculate_level_bytes(half), 0);
    let (levels, half_level) = chain.split_at_mut(half_start);
    let source = levels.as_chunks::<RGBA_BYTES>().0.split_at(start / RGBA_BYTES).1;
    let [fast_w, fast_h] = [width, height].map(|side| if side == 1 { 0 } else { side / 2 - side % 2 });
    let mut row_pairs = source.chunks_exact(2 * width);
    for (y, row) in half_level
        .as_chunks_mut::<RGBA_BYTES>()
        .0
        .chunks_exact_mut(half_w)
        .enumerate()
    {
        let mut x = 0;
        if y < fast_h
            && let Some(pair) = row_pairs.next()
        {
            let (top, bottom) = pair.split_at(width);
            let blocks = (top.as_chunks::<2>().0.iter())
                .zip(bottom.as_chunks::<2>().0)
                .take(fast_w);
            for (pixel, ([top_left, top_right], [bottom_left, bottom_right])) in row.iter_mut().zip(blocks) {
                let corners = top_left.iter().zip(top_right).zip(bottom_left).zip(bottom_right);
                for (out, (((top_left, top_right), bottom_left), bottom_right)) in pixel.iter_mut().zip(corners) {
                    let sum = u16::from(*top_left)
                        + u16::from(*top_right)
                        + u16::from(*bottom_left)
                        + u16::from(*bottom_right);
                    *out = ((sum + 2) >> 2) as u8;
                }
            }
            x = fast_w;
        }
        for (x, pixel) in row.iter_mut().enumerate().skip(x) {
            write_weighted_pixel(source, [width, height], [x, y], [half_w, half_h], pixel);
        }
    }
}

fn write_weighted_pixel(
    source: &[[u8; RGBA_BYTES]],
    [width, height]: [usize; 2],
    [x, y]: [usize; 2],
    [half_w, half_h]: [usize; 2],
    pixel: &mut [u8; RGBA_BYTES],
) {
    let (first_x, weights_x, shift_x) = find_taps(width, x, half_w);
    let (first_y, weights_y, shift_y) = find_taps(height, y, half_h);
    let shift = shift_x + shift_y;
    let mut sums = [0; RGBA_BYTES];
    for (line, weight_y) in source.chunks_exact(width).skip(first_y).zip(weights_y) {
        for (from, weight_x) in line.iter().skip(first_x).zip(weights_x) {
            for (sum, channel) in sums.iter_mut().zip(from) {
                *sum += weight_y * weight_x * u32::from(*channel);
            }
        }
    }
    for (out, sum) in pixel.iter_mut().zip(sums) {
        *out = ((sum + (1 << shift >> 1)) >> shift) as u8;
    }
}

fn find_taps(side: usize, index: usize, half_side: usize) -> (usize, &'static [u32], u32) {
    if side == 1 {
        (0, &[1], 0)
    } else if side % 2 == 1 && index == half_side - 1 {
        (2 * index, &[1, 2, 1], 2)
    } else {
        (2 * index, &[1, 1], 1)
    }
}

fn reserve_bytes(len: usize) -> Result<Vec<u8>, BrokenImage> {
    let mut bytes = Vec::new();
    (bytes.try_reserve_exact(len)).map_err(|_| BrokenImage::NoMemory(len))?;
    Ok(bytes)
}

fn to_bad_header(error: impl fmt::Display) -> BrokenImage {
    BrokenImage::BadHeader(error.to_string())
}

fn to_bad_body(error: impl fmt::Display) -> BrokenImage {
    BrokenImage::BadBody(error.to_string())
}

fn format_panic(payload: &(dyn Any + Send)) -> String {
    match payload.downcast_ref::<&str>() {
        Some(message) => (*message).to_owned(),
        None => payload.downcast_ref::<String>().cloned().unwrap_or_default(),
    }
}

#[cfg(any(test, fuzzing))]
pub(crate) mod fuzz;
#[cfg(test)]
pub(crate) mod tests;
