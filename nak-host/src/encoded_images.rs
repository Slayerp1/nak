//! The PNG, JPEG and WebP pictures a guest hands as encoded bytes. Reads their headers in Pass 0, keeps their copies
//! outside `.rodata` for `IMAGE_CLOCK`, and decodes them into premultiplied mip chains under the limits of the Host.
#![forbid(unsafe_code)]

use std::any::Any;
use std::cell::Cell;
use std::collections::HashMap;
use std::fmt;
use std::io::Cursor;
use std::mem;
use std::panic::{self, AssertUnwindSafe};
use std::process;
use std::sync::Arc;
use std::time::Duration;

use image_webp::WebPDecoder;
use png::{BitDepth, Transformations};
use zune_jpeg::JpegDecoder;
use zune_jpeg::zune_core::bytestream::ZCursor;
use zune_jpeg::zune_core::colorspace::ColorSpace;
use zune_jpeg::zune_core::options::DecoderOptions;

use crate::sandbox::{AppendError, GuestArena};

/// The bytes of the copies of encoded files outside `.rodata` that one frame holds, and that a View keeps past the end of a
/// frame.
pub(crate) const MAX_ENCODED_BYTES: usize = 16 << 20;
pub(crate) const IMAGE_CLOCK: Duration = Duration::from_secs(60);
const IMAGE_CLOCK_US: u64 = IMAGE_CLOCK.as_micros() as u64;
pub(crate) const MAX_UNSEEN_ENTRIES: usize = 4096;
const MAX_DECODED_BYTES: u64 = 512 << 20;
const MAX_SIDE: u32 = u16::MAX as u32;
const INLINE_MAX_ENCODED_BYTES: u32 = 64 << 10;
const INLINE_MAX_SIDE: u16 = 4096;
// @PERF The slowest of the three decoders, lossy WebP, takes 8.4 to 10 ns per pixel with its levels, so 2 ms hold 200,000
const INLINE_PIXELS_PER_JOB: u64 = 200_000;
const RGBA_BYTES: usize = 4;
const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
const JPEG_SIGNATURE: &[u8] = b"\xFF\xD8\xFF";
const ORIENTATION_TAG: u16 = 0x0112;
const SHORT_TYPE: u16 = 3;
const IFD_ENTRY_BYTES: usize = 12;
const RIFF_HEADER_BYTES: usize = 12;
const CHUNK_HEADER_BYTES: usize = 8;
const ANMF_HEADER_BYTES: usize = 16;
const VP8_START_CODE: &[u8] = &[0x9D, 0x01, 0x2A];
const VP8L_SIGNATURE: u8 = 0x2F;
const WEBP_SIDE_BITS: u32 = 0x3FFF;
const JPEG_SOS: u8 = 0xDA;
const JPEG_MAX_MCU_SIDE: u32 = 32;
const JPEG_FACTOR_3_MCU_SIDE: u32 = 24;
#[cfg(feature = "panic-probe")]
const PANIC_PROBE_INSIDE: &[u8] = b"nak panic probe inside decoder code";
#[cfg(feature = "panic-probe")]
const PANIC_PROBE_OUTSIDE: &[u8] = b"nak panic probe outside decoder code";

thread_local! {
    static RUNS_DECODER_CODE: Cell<bool> = const { Cell::new(false) };
}

/// Ends the process on a panic of any thread after the message of the default hook, as `panic = "abort"` does. A panic
/// inside `guard_decoder_code` breaks the one picture it reads and leaves the process running.
pub fn install_panic_hook() {
    let print_message = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        if !RUNS_DECODER_CODE.get() {
            print_message(info);
            process::abort();
        }
    }));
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
    broken_count       : usize,
    last_generation    : u64,
    inline_pixels      : u64,
    inline_levels      : Vec<DecodedEntry>,
    dead_generations   : Vec<EncodedId>,
}

impl EncodedImages {
    /// Opens the frame of Pass 0 at `now_us` of the clock of the Shell, and drops the entries whose clock reached
    /// `IMAGE_CLOCK`. The entries the last frame held do not have a clock, whatever time passed since that frame.
    pub(crate) fn start_frame(&mut self, now_us: u64) {
        self.frame += 1;
        self.frame_us = now_us;
        self.frame_bytes = 0;
        self.frame_rodata_bytes = 0;
        self.broken_count = 0;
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
                id: EncodedId {
                    entry: [0; 2],
                    generation: 0,
                },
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
                self.broken_count += usize::from(image.header.is_none());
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
            .inspect_err(|broken| print_broken(key, broken))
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
        self.broken_count += usize::from(image.header.is_none());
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

    pub(crate) fn broken_count(&self) -> usize {
        self.broken_count
    }

    /// The bytes and the header of the picture of `id`. The bytes of `.rodata` are copied from `arena` again, and the copy
    /// of other bytes is shared.
    pub(crate) fn find_source(&self, arena: &GuestArena, id: EncodedId) -> Option<EncodedSource> {
        let image =
            (self.entries.get(&id.entry)).filter(|image| image.generation == id.generation)?;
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
        let image =
            (self.entries.get_mut(&id.entry)).filter(|image| image.generation == id.generation);
        if let Some(image) = image
            && image.header.take().is_some()
        {
            print_broken(id.entry, broken);
            self.broken_count += usize::from(image.frame == self.frame);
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
            ..Self::default()
        };
    }

    #[cfg(test)]
    pub(crate) fn count_entries(&self) -> usize {
        self.entries.len()
    }

    // A small `.rodata` picture seen for the first time decodes here while the pixels of the job stay under their budget,
    // so an icon draws in the frame that brings it
    fn decode_inline(
        &mut self,
        bytes: &[u8],
        header: ImageHeader,
        entry: [u32; 2],
    ) -> Option<ImageHeader> {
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
                    id: EncodedId {
                        entry,
                        generation: 0,
                    },
                    levels,
                });
                Some(header)
            }
            Err(broken) => {
                print_broken(entry, &broken);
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
        let image = (self.entries.remove(&key)).expect("a key of the entries holds its picture");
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
            .filter(|(_, image)| {
                (image.clock_us).is_some_and(|clock_us| clock_us + IMAGE_CLOCK_US <= now_us)
            })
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
        let seen = |key: &[u32; 2]| self.entries[key].frame;
        unseen.sort_unstable_by(|a, b| seen(a).cmp(&seen(b)).then(a.cmp(b)));
        for (rank, key) in unseen.into_iter().enumerate() {
            if rank < count {
                self.drop_entry(key);
            } else if self.held_bytes <= MAX_ENCODED_BYTES {
                return;
            } else if !self.entries[&key].is_rodata {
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

/// A picture of a frame Pass 0 read from encoded bytes, with the size its header gives and the bytes it shows. `is_path`
/// marks the slot of a picture by path, which takes the size 0 and the id 0 of a broken picture until its file arrives and
/// fits in the padding after `size_word`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct EncodedPicture {
    pub(crate) size_word: u32,
    pub(crate) is_path: bool,
    pub(crate) id: EncodedId,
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
        let [width, height] = self.size;
        if self.orientation >= 5 {
            [height, width]
        } else {
            [width, height]
        }
    }

    pub(crate) fn to_size_word(self) -> u32 {
        let [width, height] = self.oriented_size();
        u32::from(width) | u32::from(height) << 16
    }

    /// The bytes a decode of the whole picture takes with its mip chain and the memory of its decoder, whatever level it
    /// is asked for. An orientation that turns the picture fills a second chain once the decoder let go of its memory.
    pub(crate) fn calculate_decoded_bytes(&self) -> u64 {
        let chain = self.count_pixels() * RGBA_BYTES as u64 * 4 / 3;
        let with_decoder = chain + u64::from(self.decoder_bytes);
        if self.orientation == 1 {
            with_decoder
        } else {
            (2 * chain).max(with_decoder)
        }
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
    result.unwrap_or_else(|payload| Err(BrokenImage::Panic(format_panic(&*payload))))
}

/// Reads the header of the PNG, JPEG or WebP file in `bytes`, and refuses a size that would decode past
/// `MAX_DECODED_BYTES` before any pixel is decoded.
pub(crate) fn parse_header(bytes: &[u8]) -> Result<ImageHeader, BrokenImage> {
    #[cfg(feature = "panic-probe")]
    assert!(
        bytes != PANIC_PROBE_OUTSIDE,
        "the panic probe outside decoder code"
    );
    guard_decoder_code(|| {
        #[cfg(feature = "panic-probe")]
        assert!(
            bytes != PANIC_PROBE_INSIDE,
            "the panic probe inside decoder code"
        );
        if bytes.starts_with(PNG_SIGNATURE) {
            parse_png_header(bytes)
        } else if bytes.starts_with(JPEG_SIGNATURE) {
            parse_jpeg_header(bytes)
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice()) {
            parse_webp_header(bytes)
        } else {
            Err(BrokenImage::UnknownFormat)
        }
    })
}

/// Decodes the file in `bytes`, whose header `parse_header` gave, into its levels from `level` down, turned by its
/// orientation and premultiplied when it has alpha. Every buffer of the levels comes from `try_reserve_exact`.
pub(crate) fn decode_levels(
    bytes: &[u8],
    header: ImageHeader,
    level: u8,
) -> Result<DecodedLevels, BrokenImage> {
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
fn print_broken([offset, len]: [u32; 2], broken: &BrokenImage) {
    eprintln!("nak: the picture of {len} B at {offset:#010x} is broken, {broken}");
}

fn parse_png_header(bytes: &[u8]) -> Result<ImageHeader, BrokenImage> {
    let mut decoder = create_png_decoder(bytes);
    let info = decoder.read_header_info().map_err(to_bad_header)?;
    let size = check_size(info.width, info.height, 0)?;
    let reader = decoder.read_info().map_err(to_bad_header)?;
    let info = reader.info();
    let exif = info.exif_metadata.as_deref();
    Ok(ImageHeader {
        size,
        orientation: exif.map_or(1, read_exif_orientation),
        format: ImageFormat::Png,
        has_alpha: info.color_type.samples() % 2 == 0 || info.trns.is_some(),
        decoder_bytes: 0,
    })
}

// zune-jpeg 0.5.16-rc3 keeps one `Vec<i16>` of coefficients per component for the whole picture of a multi-scan file,
// grown by `resize`, which ends the process when memory runs out. An `i16` per coefficient makes the count 2 * Nf bytes
// per pixel for Nf components, over whole MCUs of 32 pixels in width and of 32 or 24 in height, for factors of 4 and 3.
// etemesi254/zune-image#506 turns the coefficients into `i32`, so the factor is read again at the version that carries
// it. The count leaves once the crate holds those bytes under a limit the Host sets
fn parse_jpeg_header(bytes: &[u8]) -> Result<ImageHeader, BrokenImage> {
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), build_jpeg_options());
    decoder.decode_headers().map_err(to_bad_header)?;
    let (width, height) = decoder.dimensions().unwrap_or_default();
    let [width, height] = [width, height].map(|side| side as u32);
    let is_multi_scan = is_multi_scan_jpeg(bytes);
    let decoder_bytes = if is_multi_scan {
        let components = decoder.info().map_or(0, |info| info.components);
        let mcu_w = width.next_multiple_of(JPEG_MAX_MCU_SIDE);
        let mcu_h = (height.next_multiple_of(JPEG_MAX_MCU_SIDE))
            .max(height.next_multiple_of(JPEG_FACTOR_3_MCU_SIDE));
        2 * u64::from(components) * u64::from(mcu_w) * u64::from(mcu_h)
    } else {
        0
    };
    Ok(ImageHeader {
        size: check_size(width, height, decoder_bytes)?,
        orientation: decoder.exif().map_or(1, |exif| read_exif_orientation(exif)),
        format: if is_multi_scan {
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
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(to_bad_header)?;
    let (width, height) = decoder.dimensions();
    if bytes.get(RIFF_HEADER_BYTES..RIFF_HEADER_BYTES + 4) == Some(b"VP8X".as_slice()) {
        let chunks = &bytes[RIFF_HEADER_BYTES..];
        if let Some([frame_w, frame_h]) = find_frame_past_canvas(chunks, [width, height], true) {
            return Err(BrokenImage::BadHeader(format!(
                "a frame of {frame_w} x {frame_h} lies past the canvas of {width} x {height}"
            )));
        }
    }
    let has_alpha = decoder.has_alpha();
    let pixels = u64::from(width) * u64::from(height);
    // image-webp 0.2.4 holds these bytes per pixel beside the buffer it writes, measured with a peak allocator at 2,048
    // by 2,048. A new version of the crate needs the measurement again, and image-rs/image-webp#211 would put one limit
    // of memory in their place
    let decoder_bytes = if decoder.is_animated() {
        8 * pixels
    } else if decoder.is_lossy() {
        if has_alpha {
            13 * pixels / 2
        } else {
            3 * pixels / 2
        }
    } else if has_alpha {
        0
    } else {
        4 * pixels
    };
    Ok(ImageHeader {
        size: check_size(width, height, decoder_bytes)?,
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

// zune-jpeg 0.5.16-rc3 keeps the components of a scan private and does not tell which path a file takes, so a walk of
// the markers up to the first scan finds a multi-scan file, and a walk that does not reach a scan counts the file as
// multi-scan. The crate skips every 00 and FF after an FF, so a walk that read a length after FF 00 would land where
// the crate does not look. The walk leaves once the crate tells which path a file takes, as etemesi254/zune-image#549
// asks and the `buffers_all_coefficients` of the pull request #550 adds, both open since 2026-11-26
fn is_multi_scan_jpeg(bytes: &[u8]) -> bool {
    let mut at = 2;
    let mut frame_marker = 0;
    let mut frame_components = 0;
    loop {
        let (Some(&0xFF), Some(&marker)) = (bytes.get(at), bytes.get(at + 1)) else {
            return true;
        };
        if marker == 0xFF {
            at += 1;
            continue;
        }
        if marker == 0 {
            return true;
        }
        let Some(&[high, low]) = bytes.get(at + 2..at + 4) else {
            return true;
        };
        let len = usize::from(u16::from_be_bytes([high, low]));
        let Some(payload) = bytes.get(at + 4..at + 2 + len) else {
            return true;
        };
        match marker {
            JPEG_SOS => {
                let Some(&scan_components) = payload.first() else {
                    return true;
                };
                return frame_marker == 0
                    || matches!(frame_marker, 0xC2 | 0xCA)
                    || scan_components < frame_components;
            }
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                frame_marker = marker;
                frame_components = payload.get(5).copied().unwrap_or_default();
            }
            _ => {}
        }
        at += 2 + len;
    }
}

// image-webp 0.2.4 allocates the planes of a lossy frame from the size in its bitstream before it compares that size
// with the canvas, so a canvas of 1 by 1 around a frame of 16,383 by 16,383 passes every limit of the header. The walk
// leaves once the crate compares first or bounds the planes by a limit of memory (image-rs/image-webp#211). The
// sub-chunks of a frame of an animation are walked at the top level only, so the walk does not recurse
fn find_frame_past_canvas(chunks: &[u8], canvas: [u32; 2], is_top: bool) -> Option<[u32; 2]> {
    let mut at = 0;
    while let Some(&[a, b, c, d, e, f, g, h]) = chunks.get(at..at + CHUNK_HEADER_BYTES) {
        let len = u32::from_le_bytes([e, f, g, h]) as usize;
        let rest = &chunks[at + CHUNK_HEADER_BYTES..];
        let payload = &rest[..len.min(rest.len())];
        let frame = match &[a, b, c, d] {
            b"VP8 " => read_vp8_size(payload),
            b"VP8L" => read_vp8l_size(payload),
            b"ANMF" if is_top => {
                let frames = payload.get(ANMF_HEADER_BYTES..).unwrap_or_default();
                find_frame_past_canvas(frames, canvas, false)
            }
            _ => None,
        };
        if let Some(frame) = frame
            && (frame[0] > canvas[0] || frame[1] > canvas[1])
        {
            return Some(frame);
        }
        at = (at + CHUNK_HEADER_BYTES)
            .saturating_add(len)
            .saturating_add(len & 1);
    }
    None
}

fn read_vp8_size(payload: &[u8]) -> Option<[u32; 2]> {
    let &[_, _, _, s0, s1, s2, w0, w1, h0, h1] = payload.get(..10)? else {
        return None;
    };
    ([s0, s1, s2] == VP8_START_CODE).then(|| {
        [[w0, w1], [h0, h1]].map(|side| u32::from(u16::from_le_bytes(side)) & WEBP_SIDE_BITS)
    })
}

fn read_vp8l_size(payload: &[u8]) -> Option<[u32; 2]> {
    let &[signature, b0, b1, b2, b3] = payload.get(..5)? else {
        return None;
    };
    let bits = u32::from_le_bytes([b0, b1, b2, b3]);
    (signature == VP8L_SIGNATURE).then(|| {
        [
            (bits & WEBP_SIDE_BITS) + 1,
            ((bits >> 14) & WEBP_SIDE_BITS) + 1,
        ]
    })
}

fn build_jpeg_options() -> DecoderOptions {
    (DecoderOptions::default())
        .set_max_width(MAX_SIDE as usize)
        .set_max_height(MAX_SIDE as usize)
        .jpeg_set_out_colorspace(ColorSpace::RGBA)
}

fn check_size(width: u32, height: u32, decoder_bytes: u64) -> Result<[u16; 2], BrokenImage> {
    let has_room = (1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) * 4 + decoder_bytes <= MAX_DECODED_BYTES;
    if has_room {
        Ok([width as u16, height as u16])
    } else {
        Err(BrokenImage::InvalidSize { width, height })
    }
}

fn read_exif_orientation(tiff: &[u8]) -> u16 {
    let is_little_endian = match tiff.get(..4) {
        Some(b"II*\0") => true,
        Some(b"MM\0*") => false,
        _ => return 1,
    };
    let read_u16 = |at: usize| {
        let pair: [u8; 2] = tiff.get(at..at.checked_add(2)?)?.try_into().ok()?;
        Some(if is_little_endian {
            u16::from_le_bytes(pair)
        } else {
            u16::from_be_bytes(pair)
        })
    };
    let read_u32 = |at: usize| {
        let quad: [u8; 4] = tiff.get(at..at.checked_add(4)?)?.try_into().ok()?;
        Some(if is_little_endian {
            u32::from_le_bytes(quad)
        } else {
            u32::from_be_bytes(quad)
        })
    };
    let Some(ifd) = read_u32(4) else {
        return 1;
    };
    let ifd = ifd as usize;
    let Some(count) = read_u16(ifd) else {
        return 1;
    };
    (0..usize::from(count))
        .map(|entry| ifd + 2 + entry * IFD_ENTRY_BYTES)
        .find(|&entry| read_u16(entry) == Some(ORIENTATION_TAG))
        .filter(|&entry| read_u16(entry + 2) == Some(SHORT_TYPE))
        .and_then(|entry| read_u16(entry + 8))
        .filter(|orientation| (1..=8).contains(orientation))
        .unwrap_or(1)
}

fn decode_png(bytes: &[u8], pixels: &mut [u8]) -> Result<(), BrokenImage> {
    let mut decoder = create_png_decoder(bytes);
    decoder.set_transformations(Transformations::normalize_to_color8());
    let mut reader = decoder.read_info().map_err(to_bad_body)?;
    let (color_type, bit_depth) = reader.output_color_type();
    let channels = color_type.samples();
    let len = pixels.len() / RGBA_BYTES * channels;
    if bit_depth != BitDepth::Eight || reader.output_buffer_size() != Some(len) {
        return Err(BrokenImage::BadBody(format!(
            "its rows decode to {color_type:?} at {bit_depth:?}"
        )));
    }
    reader.next_frame(&mut pixels[..len]).map_err(to_bad_body)?;
    expand_to_rgba(pixels, channels);
    Ok(())
}

fn decode_jpeg(bytes: &[u8], pixels: &mut [u8]) -> Result<(), BrokenImage> {
    let mut decoder = JpegDecoder::new_with_options(ZCursor::new(bytes), build_jpeg_options());
    decoder.decode_headers().map_err(to_bad_body)?;
    if decoder.output_buffer_size() != Some(pixels.len()) {
        return Err(BrokenImage::BadBody(
            "its frame differs from its header".to_owned(),
        ));
    }
    decoder.decode_into(pixels).map_err(to_bad_body)
}

fn decode_webp(bytes: &[u8], pixels: &mut [u8]) -> Result<(), BrokenImage> {
    let mut decoder = WebPDecoder::new(Cursor::new(bytes)).map_err(to_bad_body)?;
    let channels = if decoder.has_alpha() { 4 } else { 3 };
    let len = pixels.len() / RGBA_BYTES * channels;
    if decoder.output_buffer_size() != Some(len) {
        return Err(BrokenImage::BadBody(
            "its frame differs from its header".to_owned(),
        ));
    }
    decoder
        .read_image(&mut pixels[..len])
        .map_err(to_bad_body)?;
    expand_to_rgba(pixels, channels);
    Ok(())
}

// The pixels of `channels` bytes sit packed at the front, so each pixel moves out from the back and lands at or past
// the bytes it was read from
fn expand_to_rgba(pixels: &mut [u8], channels: usize) {
    if channels == RGBA_BYTES {
        return;
    }
    for index in (0..pixels.len() / RGBA_BYTES).rev() {
        let at = index * channels;
        let rgba = match channels {
            1 => [pixels[at], pixels[at], pixels[at], u8::MAX],
            2 => [pixels[at], pixels[at], pixels[at], pixels[at + 1]],
            _ => [pixels[at], pixels[at + 1], pixels[at + 2], u8::MAX],
        };
        pixels[index * RGBA_BYTES..][..RGBA_BYTES].copy_from_slice(&rgba);
    }
}

fn turn_by_orientation(
    pixels: Vec<u8>,
    header: ImageHeader,
    capacity: usize,
) -> Result<Vec<u8>, BrokenImage> {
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
            *pixel = source[at as usize];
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
    let (source, half_level) = chain.split_at_mut(half_start);
    let source = &source[start..];
    let row_bytes = width * RGBA_BYTES;
    let [fast_w, fast_h] =
        [width, height].map(|side| if side == 1 { 0 } else { side / 2 - side % 2 });
    for (y, row) in half_level.chunks_exact_mut(half_w * RGBA_BYTES).enumerate() {
        let mut x = 0;
        if y < fast_h {
            let top = &source[2 * y * row_bytes..][..fast_w * 2 * RGBA_BYTES];
            let bottom = &source[(2 * y + 1) * row_bytes..][..fast_w * 2 * RGBA_BYTES];
            let pairs = (top.as_chunks::<8>().0.iter()).zip(bottom.as_chunks::<8>().0);
            for (pixel, (top, bottom)) in row.as_chunks_mut::<RGBA_BYTES>().0.iter_mut().zip(pairs)
            {
                for channel in 0..RGBA_BYTES {
                    let sum = u16::from(top[channel])
                        + u16::from(top[channel + RGBA_BYTES])
                        + u16::from(bottom[channel])
                        + u16::from(bottom[channel + RGBA_BYTES]);
                    pixel[channel] = ((sum + 2) >> 2) as u8;
                }
            }
            x = fast_w;
        }
        for x in x..half_w {
            let pixel = &mut row[x * RGBA_BYTES..][..RGBA_BYTES];
            write_weighted_pixel(source, [width, height], [x, y], [half_w, half_h], pixel);
        }
    }
}

fn write_weighted_pixel(
    source: &[u8],
    [width, height]: [usize; 2],
    [x, y]: [usize; 2],
    [half_w, half_h]: [usize; 2],
    pixel: &mut [u8],
) {
    let (first_x, weights_x, shift_x) = find_taps(width, x, half_w);
    let (first_y, weights_y, shift_y) = find_taps(height, y, half_h);
    let shift = shift_x + shift_y;
    for (channel, out) in pixel.iter_mut().enumerate() {
        let mut sum = 0;
        for (dy, weight_y) in weights_y.iter().enumerate() {
            for (dx, weight_x) in weights_x.iter().enumerate() {
                let at = ((first_y + dy) * width + first_x + dx) * RGBA_BYTES + channel;
                sum += weight_y * weight_x * u32::from(source[at]);
            }
        }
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
        None => payload
            .downcast_ref::<String>()
            .cloned()
            .unwrap_or_default(),
    }
}

#[cfg(test)]
pub(crate) mod tests;
