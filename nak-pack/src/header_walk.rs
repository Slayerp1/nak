//! The header walks of PNG, JPEG and WebP files, which read the size of a picture from its leading bytes without a
//! decoder and refuse a header past the caps that the decoders of the Host take.

use std::ops::Range;

/// The most bytes a decoded picture may take with the memory of its decoder.
pub const MAX_DECODED_BYTES: u64 = 512 << 20;
/// The longest side of a picture in pixels.
pub const MAX_SIDE: u32 = u16::MAX as u32;
pub const PNG_SIGNATURE: &[u8] = b"\x89PNG\r\n\x1a\n";
pub const JPEG_SIGNATURE: &[u8] = b"\xFF\xD8\xFF";
pub const RIFF_HEADER_BYTES: usize = 12;
pub const CHUNK_HEADER_BYTES: usize = 8;
pub const ANMF_HEADER_BYTES: usize = 16;
pub const WEBP_SIDE_BITS: u32 = 0x3FFF;
pub const JPEG_SOS: u8 = 0xDA;
pub const JPEG_DHT: u8 = 0xC4;
pub const JPEG_DQT: u8 = 0xDB;
pub const JPEG_APP1: u8 = 0xE1;
pub const JPEG_APP2: u8 = 0xE2;
pub const EXIF_HEAD: &[u8] = b"Exif\0\0";
pub const ORIENTATION_TAG: u16 = 0x0112;
pub const SHORT_TYPE: u16 = 3;
pub const ICC_HEAD: &[u8] = b"ICC_PROFILE\0";
pub const ICC_CHUNK_FIELDS_BYTES: usize = 2;
pub const XMP_EXTENSION_HEAD: &[u8] = b"http://ns.adobe.com/xmp/extension/\0";
pub const XMP_EXTENSION_FIELDS_BYTES: usize = 40;
pub const GAIN_MAP_HEAD: &[u8] = b"urn:iso:std:iso:ts:21496:-1\0";
pub const GAIN_MAP_VERSION_BYTES: usize = 4;
pub const MAX_JPEG_SEGMENTS: usize = 4096;
pub const MAX_JPEG_HUFFMAN_TABLES: usize = 64;
pub const MAX_JPEG_QUANT_TABLES: usize = 64;
pub const MAX_JPEG_FILE_HUFFMAN_TABLES: usize = 4096;
pub const MAX_JPEG_STRAY_BYTES: usize = 64 << 10;
pub const MAX_JPEG_ICC_CHUNKS: usize = 255;
pub const MAX_JPEG_ICC_BYTES: usize = 4 << 20;
pub const MAX_JPEG_EXTENDED_XMP_SEGMENTS: usize = 1024;
pub const MAX_JPEG_EXTENDED_XMP_BYTES: usize = 32 << 20;
pub const MAX_JPEG_GAIN_MAPS: usize = 8;
pub const PNG_CHUNK_FRAME_BYTES: usize = 12;
pub const MAX_PNG_CHUNKS: usize = 4096;
pub const MAX_PNG_EXIF_BYTES: usize = 1 << 20;
pub const MAX_WEBP_CHUNKS: usize = 4096;
pub const MAX_WEBP_FRAMES: usize = 65_536;
const IFD_ENTRY_BYTES: usize = 12;
const ANMF_SIZE_OFFSET: usize = 6;
const VP8_HEADER_BYTES: usize = 10;
const VP8_START_CODE: &[u8] = &[0x9D, 0x01, 0x2A];
const VP8L_SIGNATURE: u8 = 0x2F;
const JPEG_EOI: u8 = 0xD9;
const JPEG_MAX_MCU_SIDE: u32 = 32;
const JPEG_FACTOR_3_MCU_SIDE: u32 = 24;
const JPEG_TABLE_HEAD_BITS: u8 = 0x13;
const JPEG_HUFFMAN_COUNTS: usize = 16;
const JPEG_MAX_HUFFMAN_SYMBOLS: usize = 256;
const JPEG_QUANT_VALUES: usize = 64;
const PNG_IHDR_BYTES: usize = 13;
const MAX_CHECKED_IHDR_PLTE_BYTES: usize = 768;

/// Why the header walk refuses a picture, which every decoder of the Host would refuse as well.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BrokenHeader {
    UnknownFormat,
    BadHeader(String),
    InvalidSize { width: u32, height: u32 },
}

/// What the leading bytes of a picture give.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PrefixSize {
    /// The width and the height the picture shows at, after its EXIF orientation.
    Size([u16; 2]),
    MoreBytes,
    /// A cap of the header walk or a size limit that the whole file will also reject.
    Refused(BrokenHeader),
}

/// The chunks of a PNG ahead of its image data.
pub struct PngChunks {
    reaches_image_data: bool,
    ihdr_size: Option<[u32; 2]>,
    exif: Option<Range<usize>>,
}

impl PngChunks {
    /// The EXIF orientation of the picture in `bytes`, 1 when its `eXIf` is absent or damaged.
    pub fn parse_orientation(&self, bytes: &[u8]) -> u16 {
        parse_orientation(bytes, self.exif.clone())
    }
}

pub struct PngChunk {
    pub kind: [u8; 4],
    pub len: usize,
    pub end: usize,
}

/// The segments of a JPEG up to its first scan.
#[rustfmt::skip]
pub struct JpegMarkers {
    scan_start       : Option<usize>,
    is_multi_scan    : bool,
    frame_size       : [u32; 2],
    frame_components : u8,
    huffman_tables   : usize,
    exif             : Option<Range<usize>>,
    metadata         : JpegMetadata,
}

impl JpegMarkers {
    /// A progressive JPEG, or one whose first scan leaves out a component of its frame, which zune-jpeg decodes from the
    /// coefficients of the whole picture.
    pub fn is_multi_scan(&self) -> bool {
        self.is_multi_scan
    }

    /// The EXIF orientation of the picture in `bytes`, 1 when its EXIF is absent or does not hold one.
    pub fn parse_orientation(&self, bytes: &[u8]) -> u16 {
        parse_orientation(bytes, self.exif.clone())
    }

    // @WORKAROUND zune-jpeg 0.5.16-rc3 keeps one `Vec<i16>` of coefficients per component for the whole picture of a
    // multi-scan file, grown by `resize`, which ends the process when memory runs out. An `i16` per coefficient makes
    // the count 2 * Nf bytes per pixel for Nf components, over whole MCUs of 32 pixels in width and of 32 or 24 in
    // height, for factors of 4 and 3.
    // Remove once the crate holds those bytes under a limit the Host sets.
    // Breaks with etemesi254/zune-image#506, which turns the coefficients into `i32` and doubles the bytes
    pub fn calculate_decoder_bytes(&self, [width, height]: [u32; 2]) -> u64 {
        if !self.is_multi_scan {
            return 0;
        }
        let mcu_w = width.next_multiple_of(JPEG_MAX_MCU_SIDE);
        let mcu_h = (height.next_multiple_of(JPEG_MAX_MCU_SIDE)).max(height.next_multiple_of(JPEG_FACTOR_3_MCU_SIDE));
        2 * u64::from(self.frame_components) * u64::from(mcu_w) * u64::from(mcu_h)
    }

    /// Counts the Huffman tables and the metadata that zune-jpeg reads behind the first scan of `bytes` on top of those
    /// ahead of it, and gives the cap they pass.
    pub fn check_past_first_scan(&self, bytes: &[u8]) -> Result<(), String> {
        self.check_tables_past_first_scan(bytes)?;
        self.check_metadata_past_first_scan(bytes)
    }

    // @SECURITY zune-jpeg 0.5.16-rc3 parses the DHT segments between the scans of a progressive file and behind the last
    // scan of every file without a count (`decode_mcu_ycbcr_progressive_inner` and `advance_to_next_sos` with
    // `final_scan`). Every DHT the crate reads past the first scan starts at an FF C4 there, so the tables it would parse
    // behind every such FF C4 bound what it parses, on top of the tables ahead of the scan. A segment that runs past the
    // file is one the crate fails to read
    //
    // @WORKAROUND zune-jpeg 0.5.16-rc3 builds each of those tables. Remove once a release carries
    // etemesi254/zune-image#559, which keeps one per slot
    fn check_tables_past_first_scan(&self, bytes: &[u8]) -> Result<(), String> {
        let Some(scan_start) = self.scan_start else {
            return Ok(());
        };
        let mut tables = self.huffman_tables;
        for found in memchr::memmem::find_iter(bytes.get(scan_start..).unwrap_or_default(), &[0xFF, JPEG_DHT]) {
            let len_at = scan_start + found + 2;
            let Some(&[high, low]) = bytes.get(len_at..len_at + 2) else {
                break;
            };
            let end = len_at + usize::from(u16::from_be_bytes([high, low]));
            let Some(body) = bytes.get(len_at + 2..end) else {
                continue;
            };
            tables += count_tables(body, MAX_JPEG_FILE_HUFFMAN_TABLES - tables, parse_huffman_table_len);
            if tables > MAX_JPEG_FILE_HUFFMAN_TABLES {
                return Err(format!("more than {MAX_JPEG_FILE_HUFFMAN_TABLES} Huffman tables"));
            }
        }
        Ok(())
    }

    // The crate reads an APP1 or an APP2 behind the first scan at every FF E1 and FF E2 it meets there, so the segments
    // behind every such pair bound what it keeps, on top of the metadata ahead of the scan
    fn check_metadata_past_first_scan(&self, bytes: &[u8]) -> Result<(), String> {
        let Some(scan_start) = self.scan_start else {
            return Ok(());
        };
        let mut metadata = self.metadata;
        for marker in [JPEG_APP1, JPEG_APP2] {
            for found in memchr::memmem::find_iter(bytes.get(scan_start..).unwrap_or_default(), &[0xFF, marker]) {
                let len_at = scan_start + found + 2;
                let Some(&[high, low]) = bytes.get(len_at..len_at + 2) else {
                    break;
                };
                let end = len_at + usize::from(u16::from_be_bytes([high, low]));
                let Some(payload) = bytes.get(len_at + 2..end) else {
                    continue;
                };
                metadata.record_segment(marker, payload)?;
            }
        }
        Ok(())
    }
}

/// Reads the size of a picture from its leading bytes using the walks of the header without invoking a decoder.
/// The decoders of the Host may still refuse the whole file.
pub fn parse_prefix_size(bytes: &[u8]) -> PrefixSize {
    if bytes.starts_with(PNG_SIGNATURE) {
        parse_png_prefix_size(bytes)
    } else if bytes.starts_with(JPEG_SIGNATURE) {
        parse_jpeg_prefix_size(bytes)
    } else if is_webp(bytes) {
        parse_webp_prefix_size(bytes)
    } else if bytes.len() < RIFF_HEADER_BYTES {
        PrefixSize::MoreBytes
    } else {
        PrefixSize::Refused(BrokenHeader::UnknownFormat)
    }
}

pub fn is_webp(bytes: &[u8]) -> bool {
    bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP".as_slice())
}

/// The sides of a picture as `u16`, or `InvalidSize` for a side of 0 or past `MAX_SIDE`, or for pixels that pass
/// `MAX_DECODED_BYTES` with the memory of their decoder.
pub fn validate_size(width: u32, height: u32, decoder_bytes: u64) -> Result<[u16; 2], BrokenHeader> {
    let has_room = (1..=MAX_SIDE).contains(&width)
        && (1..=MAX_SIDE).contains(&height)
        && u64::from(width) * u64::from(height) * 4 + decoder_bytes <= MAX_DECODED_BYTES;
    if has_room {
        Ok([width as u16, height as u16])
    } else {
        Err(BrokenHeader::InvalidSize { width, height })
    }
}

/// The width and the height a picture shows at, swapped for an orientation that turns it by a quarter.
pub fn orient_size([width, height]: [u16; 2], orientation: u16) -> [u16; 2] {
    if orientation >= 5 {
        [height, width]
    } else {
        [width, height]
    }
}

// @SECURITY The header parse of png 0.18.1 reads every chunk ahead of `IDAT` and buffers and clones an `eXIf`, so a file
// of 16 MiB of empty chunks took 25 ms and an `eXIf` of 16 MiB 5.4 ms. png keeps the first `eXIf` and skips the others
// after buffering them, so the cap counts the bytes of all of them, and it resets its inflater on each `fcTL`, so a
// second one fails the header. A wrong CRC of `IHDR` or `PLTE` fails the header as png fails it, and a wrong CRC of
// `eXIf` leaves the orientation at 1 as png skips the chunk
//
// @WORKAROUND png 0.18.1 cannot skip an `eXIf`. Measure the cap of its bytes again once `set_ignore_exif_chunk` ships
// (image-rs/image-png#744). Breaks if a version buffers another chunk ahead of `IDAT`
pub fn walk_png_chunks(bytes: &[u8]) -> Result<PngChunks, BrokenHeader> {
    let mut found = PngChunks {
        reaches_image_data: false,
        ihdr_size: None,
        exif: None,
    };
    let mut at = PNG_SIGNATURE.len();
    let mut chunks = 0;
    let mut exif_bytes = 0_usize;
    let mut has_frame_control = false;
    while let Some(PngChunk { kind, len, end }) = parse_png_chunk(bytes, at) {
        if matches!(&kind, b"IDAT" | b"fdAT") {
            found.reaches_image_data = true;
            break;
        }
        chunks += 1;
        if chunks > MAX_PNG_CHUNKS {
            return Err(BrokenHeader::BadHeader(format!(
                "more than {MAX_PNG_CHUNKS} chunks ahead of the image data"
            )));
        }
        match &kind {
            b"IHDR" | b"PLTE" if len <= MAX_CHECKED_IHDR_PLTE_BYTES => {
                let has_crc = has_png_crc(bytes, at, len);
                if has_crc == Some(false) {
                    let kind = String::from_utf8_lossy(&kind);
                    return Err(BrokenHeader::BadHeader(format!("invalid CRC in {kind} chunk")));
                }
                let is_first_ihdr = at == PNG_SIGNATURE.len() && &kind == b"IHDR" && len == PNG_IHDR_BYTES;
                let data = at + CHUNK_HEADER_BYTES;
                if let (true, Some(true), Some(&[w0, w1, w2, w3, h0, h1, h2, h3])) =
                    (is_first_ihdr, has_crc, bytes.get(data..data + 8))
                {
                    found.ihdr_size = Some([[w0, w1, w2, w3], [h0, h1, h2, h3]].map(u32::from_be_bytes));
                }
            }
            b"eXIf" => {
                exif_bytes = exif_bytes.saturating_add(len);
                if exif_bytes > MAX_PNG_EXIF_BYTES {
                    return Err(BrokenHeader::BadHeader(format!(
                        "eXIf chunks exceed {MAX_PNG_EXIF_BYTES} B"
                    )));
                }
                if found.exif.is_none() && has_png_crc(bytes, at, len) == Some(true) {
                    let data = at + CHUNK_HEADER_BYTES;
                    found.exif = Some(data..data + len);
                }
            }
            b"fcTL" if has_frame_control => {
                return Err(BrokenHeader::BadHeader(
                    "a second fcTL chunk ahead of the image data".to_owned(),
                ));
            }
            b"fcTL" => has_frame_control = true,
            _ => {}
        }
        at = end;
    }
    Ok(found)
}

/// The chunk of a PNG that starts at `at`, or `None` when `bytes` ends inside its length and kind.
pub fn parse_png_chunk(bytes: &[u8], at: usize) -> Option<PngChunk> {
    let &[l0, l1, l2, l3, k0, k1, k2, k3] = bytes.get(at..)?.get(..CHUNK_HEADER_BYTES)? else {
        return None;
    };
    let len = u32::from_be_bytes([l0, l1, l2, l3]) as usize;
    Some(PngChunk {
        kind: [k0, k1, k2, k3],
        len,
        end: (at + PNG_CHUNK_FRAME_BYTES).saturating_add(len),
    })
}

// @WORKAROUND zune-jpeg 0.5.16-rc3 keeps the components of a scan private and does not tell which path a file takes, so a
// walk of the markers up to the first scan finds a multi-scan file, and a walk that does not reach a scan counts the file
// as multi-scan. The walk finds the markers as `decode_headers` does, which skips every FF and 00 after an FF, takes a
// marker only when the byte before it is FF, and reads a length after every marker ahead of the scan.
// Remove the multi-scan mark once `buffers_all_coefficients` ships (etemesi254/zune-image#550).
// Breaks if `decode_headers` finds the markers another way, which lets a file past the count of its memory
//
// @SECURITY `decode_headers` took 1.42 s on 931,840 DHT tables, 79 ms on 4.2 M minimal APPn and 69 ms on 16 MiB of fill
// bytes it reads one at a time. An honest file defines up to 8 Huffman tables and 4 quantization tables and carries
// metadata of several MB in a few hundred segments, so the caps count segments, tables and the bytes between
// segments. The bytes inside a segment stay outside every cap
pub fn walk_jpeg_markers(bytes: &[u8]) -> Result<JpegMarkers, BrokenHeader> {
    let mut markers = JpegMarkers {
        scan_start: None,
        is_multi_scan: true,
        frame_size: [0; 2],
        frame_components: 0,
        huffman_tables: 0,
        exif: None,
        metadata: JpegMetadata::default(),
    };
    let mut frame_marker = 0;
    let mut segments = 0;
    let mut quant_tables = 0;
    let mut stray_bytes = 0;
    let mut at = 2;
    loop {
        // A marker starts at most the bytes left under the cap past `at`, so the gap stops at its second byte there
        let rest = bytes.get(at..).unwrap_or_default();
        let gap = rest.get(..MAX_JPEG_STRAY_BYTES - stray_bytes + 2).unwrap_or(rest);
        let found = (gap.array_windows().enumerate()).find_map(|(fill, &[first, second])| {
            (first == 0xFF && second != 0xFF && second != 0).then_some((fill, second))
        });
        let Some((fill, marker)) = found else {
            if gap.len() < rest.len() {
                return Err(BrokenHeader::BadHeader(format!(
                    "more than {MAX_JPEG_STRAY_BYTES} B outside segments ahead of the first scan"
                )));
            }
            return Ok(markers);
        };
        stray_bytes += fill;
        let code = at + fill + 1;
        if marker == JPEG_EOI {
            return Ok(markers);
        }
        let Some(&[high, low]) = bytes.get(code + 1..code + 3) else {
            return Ok(markers);
        };
        let len = usize::from(u16::from_be_bytes([high, low]));
        let Some(payload) = bytes.get(code + 3..code + 1 + len) else {
            return Ok(markers);
        };
        if marker == JPEG_SOS {
            let Some(&scan_components) = payload.first() else {
                return Ok(markers);
            };
            markers.scan_start = Some(code + 1 + len);
            markers.is_multi_scan =
                frame_marker == 0 || matches!(frame_marker, 0xC2 | 0xCA) || scan_components < markers.frame_components;
            return Ok(markers);
        }
        segments += 1;
        if segments > MAX_JPEG_SEGMENTS {
            return Err(BrokenHeader::BadHeader(format!(
                "more than {MAX_JPEG_SEGMENTS} segments ahead of the first scan"
            )));
        }
        (markers.metadata)
            .record_segment(marker, payload)
            .map_err(BrokenHeader::BadHeader)?;
        match marker {
            JPEG_DHT => {
                let most = MAX_JPEG_HUFFMAN_TABLES - markers.huffman_tables;
                markers.huffman_tables += count_tables(payload, most, parse_huffman_table_len);
                if markers.huffman_tables > MAX_JPEG_HUFFMAN_TABLES {
                    return Err(BrokenHeader::BadHeader(format!(
                        "more than {MAX_JPEG_HUFFMAN_TABLES} Huffman tables ahead of the first scan"
                    )));
                }
            }
            JPEG_DQT => {
                let most = MAX_JPEG_QUANT_TABLES - quant_tables;
                quant_tables += count_tables(payload, most, parse_quant_table_len);
                if quant_tables > MAX_JPEG_QUANT_TABLES {
                    return Err(BrokenHeader::BadHeader(format!(
                        "more than {MAX_JPEG_QUANT_TABLES} quantization tables ahead of the first scan"
                    )));
                }
            }
            JPEG_APP1 if payload.len() > EXIF_HEAD.len() && payload.starts_with(EXIF_HEAD) => {
                markers.exif = Some(code + 3 + EXIF_HEAD.len()..code + 1 + len);
            }
            0xC0..=0xCF if !matches!(marker, 0xC4 | 0xC8 | 0xCC) => {
                frame_marker = marker;
                markers.frame_components = payload.get(5).copied().unwrap_or_default();
                if let Some(&[h0, h1, w0, w1]) = payload.get(1..5) {
                    markers.frame_size = [[w0, w1], [h0, h1]].map(|side| u16::from_be_bytes(side).into());
                }
            }
            _ => {}
        }
        at = code + 1 + len;
    }
}

// @WORKAROUND image-webp 0.2.5 allocates the planes of a lossy frame from the size in its bitstream before it compares
// that size with the canvas, so a canvas of 1 by 1 around a frame of 16,383 by 16,383 passes every limit of the header.
// Remove the check of the frames once the crate compares first (image-rs/image-webp#186 or #205) or bounds the planes by
// a limit of memory (#211).
// Breaks if a version finds its frames another way, which lets such a frame past the check
//
// @SECURITY `WebPDecoder::new` enters every chunk in a map, which took 42.6 ms on 2.1 M empty EXIF chunks and 12 ms on
// 524 K frames. An honest animation holds frames by the thousand and few other chunks, so the two count apart. The
// crate reads the headers that start before the end of the RIFF plus the length of `VP8X`, so the walk stops there
pub fn walk_webp_chunks(bytes: &[u8]) -> Result<(), BrokenHeader> {
    let Some(vp8x) = parse_riff_chunk(bytes, RIFF_HEADER_BYTES) else {
        return Ok(());
    };
    let (b"VP8X", Some(canvas), Some(&[r0, r1, r2, r3])) =
        (&vp8x.kind, parse_vp8x_canvas(vp8x.payload), bytes.get(4..8))
    else {
        return Ok(());
    };
    let riff_len = u32::from_le_bytes([r0, r1, r2, r3]) as usize;
    let end = vp8x.end.saturating_add(riff_len.saturating_sub(RIFF_HEADER_BYTES));
    let mut others = 1;
    let mut frames = 0;
    let mut at = vp8x.end;
    while at < end
        && let Some(chunk) = parse_riff_chunk(bytes, at)
    {
        let frame = if &chunk.kind == b"ANMF" {
            frames += 1;
            if frames > MAX_WEBP_FRAMES {
                return Err(BrokenHeader::BadHeader(format!("more than {MAX_WEBP_FRAMES} frames")));
            }
            parse_anmf_frame_size(bytes, at)?
        } else {
            others += 1;
            if others > MAX_WEBP_CHUNKS {
                return Err(BrokenHeader::BadHeader(format!(
                    "more than {MAX_WEBP_CHUNKS} non-frame chunks"
                )));
            }
            parse_frame_size(chunk.kind, chunk.payload)
        };
        if let Some([frame_w, frame_h]) = frame
            && (frame_w > canvas[0] || frame_h > canvas[1])
        {
            let [width, height] = canvas;
            return Err(BrokenHeader::BadHeader(format!(
                "a frame of {frame_w} x {frame_h} lies past the canvas of {width} x {height}"
            )));
        }
        at = chunk.end;
    }
    Ok(())
}

// @SECURITY zune-jpeg 0.5.16-rc3 keeps every ICC chunk (`headers.rs` line 831), every Extended XMP segment (`headers.rs`
// line 750) and every gain map record of an APP2 it reads, ahead of the first scan and behind it, and joins the Extended XMP once
// more (`reassemble_extended_xmp`). A `Vec::push` that finds no memory ends the process, and tiny chunks cost an
// allocation each, so the caps bound the count and the bytes. The count of an ICC chunk is one byte, so 255 chunks hold
// a whole profile, and the largest profile of the Windows color folder, PSOuncoated_v3_FOGRA52.icc, has 2,195,580 B.
// Extended XMP carries the depth map and the original of a phone portrait in a few MB and tens of MB at most, in
// segments of up to 65,458 B, of which 32 MiB take 513. An Ultra HDR file writes one gain map record in its primary
// image and one in its gain map image
//
// @WORKAROUND zune-jpeg 0.5.16-rc3 keeps that metadata without a limit.
// Remove the caps of the bytes once `jpeg_set_max_metadata_size` ships (etemesi254/zune-image#560), and the cap of the
// gain maps once #561 ships.
// Breaks if a version keeps another kind of segment, which the caps do not count
#[rustfmt::skip]
#[derive(Clone, Copy, Default)]
struct JpegMetadata {
    icc_chunks   : usize,
    icc_bytes    : usize,
    xmp_segments : usize,
    xmp_bytes    : usize,
    gain_maps    : usize,
}

impl JpegMetadata {
    // Sorts the segment as `parse_app1` and `parse_app2` of the crate do
    fn record_segment(&mut self, marker: u8, payload: &[u8]) -> Result<(), String> {
        match marker {
            JPEG_APP2 if payload.len() > ICC_HEAD.len() + ICC_CHUNK_FIELDS_BYTES && payload.starts_with(ICC_HEAD) => {
                self.icc_chunks += 1;
                self.icc_bytes += payload.len() - ICC_HEAD.len() - ICC_CHUNK_FIELDS_BYTES;
            }
            JPEG_APP2
                if payload.len() >= GAIN_MAP_HEAD.len() + GAIN_MAP_VERSION_BYTES
                    && payload.starts_with(GAIN_MAP_HEAD) =>
            {
                self.gain_maps += 1;
            }
            JPEG_APP1
                if payload.len() >= XMP_EXTENSION_HEAD.len() + XMP_EXTENSION_FIELDS_BYTES
                    && payload.starts_with(XMP_EXTENSION_HEAD) =>
            {
                self.xmp_segments += 1;
                self.xmp_bytes += payload.len() - XMP_EXTENSION_HEAD.len() - XMP_EXTENSION_FIELDS_BYTES;
            }
            _ => return Ok(()),
        }
        let caps = [
            (self.icc_chunks, MAX_JPEG_ICC_CHUNKS, "ICC chunks"),
            (self.icc_bytes, MAX_JPEG_ICC_BYTES, "B of ICC profile"),
            (
                self.xmp_segments,
                MAX_JPEG_EXTENDED_XMP_SEGMENTS,
                "Extended XMP segments",
            ),
            (self.xmp_bytes, MAX_JPEG_EXTENDED_XMP_BYTES, "B of Extended XMP"),
            (self.gain_maps, MAX_JPEG_GAIN_MAPS, "gain map records"),
        ];
        match caps.into_iter().find(|&(count, cap, _)| count > cap) {
            Some((_, cap, what)) => Err(format!("more than {cap} {what}")),
            None => Ok(()),
        }
    }
}

struct RiffChunk<'a> {
    kind: [u8; 4],
    payload: &'a [u8],
    end: usize,
}

// Whether the CRC of the chunk at `at` holds, or `None` when `bytes` ends inside the chunk
fn has_png_crc(bytes: &[u8], at: usize, len: usize) -> Option<bool> {
    let crc_at = at + CHUNK_HEADER_BYTES + len;
    let crc = bytes.get(crc_at..crc_at + 4)?;
    let summed = bytes.get(at + 4..crc_at)?;
    Some(crc32fast::hash(summed).to_be_bytes() == crc)
}

// zune-jpeg 0.5.16-rc3 builds every table of a DHT or DQT ahead of the first one it refuses, then fails the file
fn count_tables(mut body: &[u8], most: usize, read_len: fn(&[u8]) -> Option<usize>) -> usize {
    let mut tables = 0;
    while tables <= most
        && let Some(len) = read_len(body)
    {
        tables += 1;
        body = body.get(len..).unwrap_or_default();
    }
    tables
}

fn parse_huffman_table_len(body: &[u8]) -> Option<usize> {
    let (&head, rest) = body.split_first()?;
    let counts = rest.get(..JPEG_HUFFMAN_COUNTS)?;
    let symbols: usize = counts.iter().map(|&count| usize::from(count)).sum();
    let len = 1 + JPEG_HUFFMAN_COUNTS + symbols;
    let is_table = head & !JPEG_TABLE_HEAD_BITS == 0 && symbols <= JPEG_MAX_HUFFMAN_SYMBOLS;
    (is_table && len <= body.len()).then_some(len)
}

fn parse_quant_table_len(body: &[u8]) -> Option<usize> {
    let &head = body.first()?;
    let len = 1 + JPEG_QUANT_VALUES * (usize::from(head >> 4) + 1);
    (head & !JPEG_TABLE_HEAD_BITS == 0 && len <= body.len()).then_some(len)
}

fn parse_riff_chunk(bytes: &[u8], at: usize) -> Option<RiffChunk<'_>> {
    let &[k0, k1, k2, k3, l0, l1, l2, l3] = bytes.get(at..)?.get(..CHUNK_HEADER_BYTES)? else {
        return None;
    };
    let len = u32::from_le_bytes([l0, l1, l2, l3]) as usize;
    let rest = bytes.get(at + CHUNK_HEADER_BYTES..)?;
    Some(RiffChunk {
        kind: [k0, k1, k2, k3],
        payload: rest.get(..len).unwrap_or(rest),
        end: (at + CHUNK_HEADER_BYTES).saturating_add(len).saturating_add(len & 1),
    })
}

// @WORKAROUND `read_frame` of image-webp 0.2.5 reads the sub-chunks of a frame from the file past the header
// of its `ANMF`, each cut by the length in its header, decodes the first one, and after an `ALPH` the next one as VP8
// whatever its name. A VP8 of another size than its `ANMF` panics there (image-rs/image-webp#182).
// Remove once image-rs/image-webp#186 or #205 ships
fn parse_anmf_frame_size(bytes: &[u8], anmf: usize) -> Result<Option<[u32; 2]>, BrokenHeader> {
    let header = anmf.saturating_add(CHUNK_HEADER_BYTES);
    let Some(first) = parse_riff_chunk(bytes, header.saturating_add(ANMF_HEADER_BYTES)) else {
        return Ok(None);
    };
    if &first.kind != b"ALPH" {
        return Ok(parse_frame_size(first.kind, first.payload));
    }
    let (Some(&[w0, w1, w2, h0, h1, h2]), Some(vp8)) = (
        bytes.get(header + ANMF_SIZE_OFFSET..header + ANMF_SIZE_OFFSET + 6),
        parse_riff_chunk(bytes, first.end),
    ) else {
        return Ok(None);
    };
    let frame = [[w0, w1, w2], [h0, h1, h2]].map(|[low, mid, high]| u32::from_le_bytes([low, mid, high, 0]) + 1);
    let size = parse_vp8_size(vp8.payload);
    if &vp8.kind == b"VP8 " && (size == Some(frame) || size.is_none() && vp8.payload.len() < VP8_HEADER_BYTES) {
        return Ok(size);
    }
    let [width, height] = frame;
    Err(BrokenHeader::BadHeader(format!(
        "the VP8 behind the alpha of a frame of {width} x {height} has another size"
    )))
}

fn parse_frame_size(kind: [u8; 4], payload: &[u8]) -> Option<[u32; 2]> {
    match &kind {
        b"VP8 " => parse_vp8_size(payload),
        b"VP8L" => parse_vp8l_size(payload),
        _ => None,
    }
}

// The canvas of an extended WebP, the sides in its `VP8X` chunk, which image-webp 0.2.5 gives as its dimensions
fn parse_vp8x_canvas(payload: &[u8]) -> Option<[u32; 2]> {
    let &[w0, w1, w2, h0, h1, h2] = payload.get(4..10)? else {
        return None;
    };
    Some([[w0, w1, w2], [h0, h1, h2]].map(|[low, mid, high]| u32::from_le_bytes([low, mid, high, 0]) + 1))
}

// png 0.18.1 fails a file whose first chunk is not an `IHDR` of 13 B
fn parse_png_prefix_size(bytes: &[u8]) -> PrefixSize {
    let Some(first) = parse_png_chunk(bytes, PNG_SIGNATURE.len()) else {
        return PrefixSize::MoreBytes;
    };
    if &first.kind != b"IHDR" || first.len != PNG_IHDR_BYTES {
        return PrefixSize::Refused(BrokenHeader::BadHeader("first chunk is not a 13 B IHDR".to_owned()));
    }
    let chunks = match walk_png_chunks(bytes) {
        Ok(chunks) => chunks,
        Err(broken) => return PrefixSize::Refused(broken),
    };
    let Some(size) = chunks.ihdr_size else {
        return PrefixSize::MoreBytes;
    };
    if !chunks.reaches_image_data {
        return check_size_ahead_of_data(size);
    }
    check_prefix_size(size, chunks.parse_orientation(bytes), 0)
}

// A side of 0 waits for the whole file, since zune-jpeg 0.5.16-rc3 takes the height from a DNL ahead of the scan. A
// frame that fails without decoder bytes is refused ahead of its scan, since the crate fails a second frame
fn parse_jpeg_prefix_size(bytes: &[u8]) -> PrefixSize {
    let markers = match walk_jpeg_markers(bytes) {
        Ok(markers) => markers,
        Err(broken) => return PrefixSize::Refused(broken),
    };
    if markers.frame_size.contains(&0) {
        return PrefixSize::MoreBytes;
    }
    if markers.scan_start.is_none() {
        return check_size_ahead_of_data(markers.frame_size);
    }
    let decoder_bytes = markers.calculate_decoder_bytes(markers.frame_size);
    check_prefix_size(markers.frame_size, markers.parse_orientation(bytes), decoder_bytes)
}

fn parse_webp_prefix_size(bytes: &[u8]) -> PrefixSize {
    if let Err(broken) = walk_webp_chunks(bytes) {
        return PrefixSize::Refused(broken);
    }
    let first = parse_riff_chunk(bytes, RIFF_HEADER_BYTES);
    let size = first.and_then(|chunk| match &chunk.kind {
        b"VP8X" => parse_vp8x_canvas(chunk.payload),
        _ => parse_frame_size(chunk.kind, chunk.payload),
    });
    match size {
        Some(size) => check_prefix_size(size, 1, 0),
        None => PrefixSize::MoreBytes,
    }
}

fn check_size_ahead_of_data([width, height]: [u32; 2]) -> PrefixSize {
    match validate_size(width, height, 0) {
        Ok(_) => PrefixSize::MoreBytes,
        Err(broken) => PrefixSize::Refused(broken),
    }
}

fn check_prefix_size(size: [u32; 2], orientation: u16, decoder_bytes: u64) -> PrefixSize {
    match validate_size(size[0], size[1], decoder_bytes) {
        Ok(size) => PrefixSize::Size(orient_size(size, orientation)),
        Err(broken) => PrefixSize::Refused(broken),
    }
}

fn parse_orientation(bytes: &[u8], exif: Option<Range<usize>>) -> u16 {
    exif.and_then(|exif| bytes.get(exif)).map_or(1, parse_exif_orientation)
}

fn parse_vp8_size(payload: &[u8]) -> Option<[u32; 2]> {
    let &[_, _, _, s0, s1, s2, w0, w1, h0, h1] = payload.get(..VP8_HEADER_BYTES)? else {
        return None;
    };
    ([s0, s1, s2] == VP8_START_CODE)
        .then(|| [[w0, w1], [h0, h1]].map(|side| u32::from(u16::from_le_bytes(side)) & WEBP_SIDE_BITS))
}

fn parse_vp8l_size(payload: &[u8]) -> Option<[u32; 2]> {
    let &[signature, b0, b1, b2, b3] = payload.get(..5)? else {
        return None;
    };
    let bits = u32::from_le_bytes([b0, b1, b2, b3]);
    (signature == VP8L_SIGNATURE).then(|| [(bits & WEBP_SIDE_BITS) + 1, ((bits >> 14) & WEBP_SIDE_BITS) + 1])
}

fn parse_exif_orientation(tiff: &[u8]) -> u16 {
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
    let fitting = tiff.len().saturating_sub(ifd.saturating_add(2)) / IFD_ENTRY_BYTES;
    (0..usize::from(count).min(fitting))
        .map(|entry| ifd + 2 + entry * IFD_ENTRY_BYTES)
        .find(|&entry| read_u16(entry) == Some(ORIENTATION_TAG))
        .filter(|&entry| read_u16(entry + 2) == Some(SHORT_TYPE))
        .and_then(|entry| read_u16(entry + 8))
        .filter(|orientation| (1..=8).contains(orientation))
        .unwrap_or(1)
}
