use std::array;
use std::iter;
use std::ops::Range;

use miniz_oxide::deflate::compress_to_vec_zlib;
use miniz_oxide::inflate::decompress_to_vec_zlib;

use super::*;
use crate::crash_report::tests::{prepare_crashing_child, run_crashing_child};
use crate::layout::tests::{TestArena, build_column_root, build_encoded_picture};
use crate::layout::{LayoutError, LayoutSolver};
use nak_abi::element::UiElement;
use nak_pack::header_walk::{
    ANMF_HEADER_BYTES, CHUNK_HEADER_BYTES, EXIF_HEAD, GAIN_MAP_HEAD, GAIN_MAP_VERSION_BYTES, ICC_CHUNK_FIELDS_BYTES,
    ICC_HEAD, JPEG_APP1, JPEG_APP2, JPEG_DHT, JPEG_DQT, JPEG_SOS, MAX_JPEG_EXTENDED_XMP_BYTES,
    MAX_JPEG_EXTENDED_XMP_SEGMENTS, MAX_JPEG_FILE_HUFFMAN_TABLES, MAX_JPEG_GAIN_MAPS, MAX_JPEG_HUFFMAN_TABLES,
    MAX_JPEG_ICC_BYTES, MAX_JPEG_ICC_CHUNKS, MAX_JPEG_QUANT_TABLES, MAX_JPEG_SEGMENTS, MAX_JPEG_STRAY_BYTES,
    MAX_PNG_CHUNKS, MAX_PNG_EXIF_BYTES, MAX_WEBP_CHUNKS, MAX_WEBP_FRAMES, ORIENTATION_TAG, PNG_CHUNK_FRAME_BYTES,
    PrefixSize, RIFF_HEADER_BYTES, SHORT_TYPE, WEBP_SIDE_BITS, XMP_EXTENSION_FIELDS_BYTES, XMP_EXTENSION_HEAD,
    parse_prefix_size,
};

pub(crate) const PNG: &[u8] = include_bytes!("../../test-images/pattern.png");
const JPEG: &[u8] = include_bytes!("../../test-images/pattern.jpg");
const WEBP: &[u8] = include_bytes!("../../test-images/pattern.webp");
const LOSSY_WEBP: &[u8] = include_bytes!("../../test-images/pattern-lossy.webp");
const LOSSY_ALPHA_WEBP: &[u8] = include_bytes!("../../test-images/pattern-lossy-alpha.webp");
const OPAQUE_WEBP: &[u8] = include_bytes!("../../test-images/pattern-opaque.webp");
const ANIMATED_WEBP: &[u8] = include_bytes!("../../test-images/pattern-animated.webp");
const PROGRESSIVE_JPEG: &[u8] = include_bytes!("../../test-images/pattern-progressive.jpg");
const SUBSAMPLED_JPEG: &[u8] = include_bytes!("../../test-images/pattern-420.jpg");
const GRAY_JPEG: &[u8] = include_bytes!("../../test-images/pattern-gray.jpg");
/// The four test files, each 6 by 4 pixels.
pub(crate) const FILES: [&[u8]; 4] = [PNG, JPEG, WEBP, LOSSY_WEBP];
const PNG_SIGNATURE_BYTES: usize = 8;
const IHDR_END: usize = 33;
const PATTERN_SIZE: [u16; 2] = [6, 4];
const TAIL_BYTES: u32 = 4 << 20;
const TAIL_PICTURE_BYTES: u32 = 7 << 19;
const LARGE_TAIL_BYTES: u32 = 7 << 20;
const LARGE_PICTURE_BYTES: u32 = 6 << 20;
const NEW_PICTURES_PER_FRAME: usize = 8;
const SECOND_US: u64 = 1_000_000;
const DESTRUCTOR_PANIC_TEXT: &str = "a destructor panicked while a decoder panic unwound";
const PATTERN_ROWS: [[u8; 3]; 4] = [[255, 0, 0], [170, 0, 85], [85, 0, 170], [0, 0, 255]];
const PATTERN_ALPHAS: [u8; 6] = [64, 85, 106, 128, 149, 170];
const GRAY_ROWS: [u8; 4] = [255, 170, 85, 0];
// The colors `magick` decodes from the lossy files. The first frame of the animation splits each row at column 4, and the
// JPEG of halved chroma is one color
const JPEG_ROWS: [[u8; 3]; 4] = [[254, 0, 0], [170, 2, 89], [86, 0, 171], [0, 0, 251]];
const LOSSY_WEBP_ROWS: [[u8; 3]; 4] = [[212, 9, 41], [166, 3, 81], [83, 0, 166], [37, 0, 204]];
const LOSSY_ALPHA_WEBP_ROWS: [[u8; 3]; 4] = [[219, 11, 45], [167, 2, 81], [83, 3, 174], [32, 0, 210]];
const ANIMATED_WEBP_ROWS: [[[u8; 3]; 2]; 4] = [
    [[224, 9, 39], [224, 9, 41]],
    [[173, 4, 77], [173, 4, 79]],
    [[83, 2, 163], [83, 1, 165]],
    [[33, 0, 203], [33, 0, 205]],
];
const ANIMATED_SPLIT_COLUMN: usize = 4;
const SUBSAMPLED_COLOR: [u8; 3] = [199, 40, 120];
const OPAQUE_ALPHAS: [u8; 6] = [u8::MAX; 6];
const TURNED_SIZE: [u16; 2] = [3, 2];
// Each orientation with the size it shows and the pixels of the 3 by 2 source a b c over d e f in the order it shows
// them, as EXIF defines the eight
#[rustfmt::skip]
const TURNS: [(u16, [u16; 2], [usize; 6]); 8] = [
    (1, [3, 2], [0, 1, 2, 3, 4, 5]),
    (2, [3, 2], [2, 1, 0, 5, 4, 3]),
    (3, [3, 2], [5, 4, 3, 2, 1, 0]),
    (4, [3, 2], [3, 4, 5, 0, 1, 2]),
    (5, [2, 3], [0, 3, 1, 4, 2, 5]),
    (6, [2, 3], [3, 0, 4, 1, 5, 2]),
    (7, [2, 3], [5, 2, 4, 1, 3, 0]),
    (8, [2, 3], [2, 5, 1, 4, 0, 3]),
];
const MIP_SOURCE_SIZE: [u16; 2] = [7, 5];
const FORMATS: [(ImageFormat, bool, u32); 4] = [
    (ImageFormat::Png, true, 0),
    (ImageFormat::Jpeg, false, 0),
    (ImageFormat::WebP, true, 0),
    (ImageFormat::WebP, false, 36),
];
const ANIMATION_FLAG: u8 = 0x02;
const JPEG_SOF2: u8 = 0xC2;
const JPEG_SOF0: u8 = 0xC0;
const JPEG_APP0: u8 = 0xE0;
const JPEG_APP15: u8 = 0xEF;
const JPEG_DNL: u8 = 0xDC;
const OWN_JPEG_SEGMENTS: usize = 8;
const OWN_JPEG_TABLES: usize = 4;
const OWN_JPEG_QUANT_TABLES: usize = 2;
const NOISE_BYTES_PER_TABLE: usize = 64;
const EMPTY_STORED_BLOCK: [u8; 5] = [0, 0, 0, 0xFF, 0xFF];
const EMPTY_FIXED_AND_STORED_BLOCKS: [u8; 6] = [0x02, 0, 0, 0, 0xFF, 0xFF];
const STORED_LEVEL: u8 = 0;
const WIDE_SIDE: u32 = 256;
const TALL_HEIGHT: u32 = 65_528;
const OWN_WEBP_CHUNKS: usize = 3;
const OWN_WEBP_FRAMES: usize = 2;
const PRIVATE_PNG_CHUNK: [u8; 4] = *b"zzZz";
const UNKNOWN_WEBP_CHUNK: [u8; 4] = *b"zzzz";

// Catches a header read of one format that swaps the two sides or takes the size of another chunk, and an alpha taken
// from the wrong field of a PNG or a WebP.
#[test]
fn the_header_of_a_png_a_jpeg_and_both_kinds_of_webp_gives_their_size_their_format_and_their_alpha() {
    let expected = FORMATS.map(|(format, has_alpha, decoder_bytes)| {
        Ok(ImageHeader {
            size: [6, 4],
            orientation: 1,
            format,
            has_alpha,
            decoder_bytes,
        })
    });
    assert_eq!(FILES.map(parse_header), expected);
}

// Catches an orientation read from the wrong byte order or the wrong field of its entry, an orientation past 8 taken as
// it is, a quarter turn that leaves the sides as they are, and an orientation of 5 to 8 that keeps them.
#[test]
fn each_exif_orientation_turns_a_jpeg_and_a_png_and_5_to_8_swap_their_sides() {
    for orientation in 1..=9 {
        let shown = if (5..=8).contains(&orientation) { [4, 6] } else { [6, 4] };
        let jpeg = insert_jpeg_exif(&build_tiff(orientation, true));
        let png = insert_png_chunk(*b"eXIf", &build_tiff(orientation, false));
        for file in [jpeg, png] {
            let header = parse_header(&file).unwrap();
            assert_eq!(header.orientation, if orientation == 9 { 1 } else { orientation });
            assert_eq!(header.oriented_size(), shown);
        }
    }
    let mut long_type = build_tiff(6, true);
    long_type[12..14].copy_from_slice(&4u16.to_le_bytes());
    assert_eq!(parse_header(&insert_jpeg_exif(&long_type)).unwrap().orientation, 1);
}

// Catches a level counted from the bytes of its own level alone or past the bytes it may take, and bytes too few for 1 by
// 1 that leave a picture without a level.
#[test]
fn the_level_within_some_bytes_is_the_first_whose_chain_fits_down_to_1_by_1() {
    let levels = [124, 123, 28, 27, 4, 3, 0].map(|bytes| find_level_within(PATTERN_SIZE, bytes));
    assert_eq!(levels, [0, 1, 1, 2, 2, 2, 2]);
}

// Catches a turned picture counted at the bytes of one buffer, while its turn fills a second one beside the first, an
// upright picture counted without the levels a decode past level 0 copies out beside its chain, an upright picture
// counted at two chains, and a turned picture whose decoder holds more than its chain counted at the two chains, below
// the chain and the decoder it holds before the turn.
#[test]
fn a_turned_picture_counts_two_chains_and_an_upright_one_its_chain_and_the_levels_a_decode_copies_out() {
    let upright = parse_header(PNG).unwrap();
    let copied_out = decode_levels(PNG, upright, 1).unwrap().bytes.len() as u64;
    assert_eq!(copied_out, 28);
    let counted = (1..=8).map(|orientation| {
        let header = ImageHeader { orientation, ..upright };
        header.calculate_decoded_bytes()
    });
    assert_eq!(
        Vec::from_iter(counted),
        [124 + copied_out, 248, 248, 248, 248, 248, 248, 248]
    );
    let decoding = ImageHeader {
        orientation: 6,
        decoder_bytes: 1000,
        ..upright
    };
    assert_eq!(decoding.calculate_decoded_bytes(), 124 + 1000);
}

// Catches an extended WebP whose canvas hides a larger frame, which image-webp allocates from the frame, for a lossy
// frame, a lossless one and the frame of an animation, and a walk of the chunks that refuses a valid extended file. The
// frame of an animation also hides behind an ALPH, where the crate decodes the next chunk as VP8 whatever its name, and
// past the end of its ANMF, where an odd ALPH puts the last byte of that chunk on the pad byte.
#[test]
fn an_extended_webp_with_a_frame_past_its_canvas_is_a_broken_image() {
    let lossy_frame = [0x10, 0, 0, 0x9D, 0x01, 0x2A, 0xFF, 0x3F, 0xFF, 0x3F];
    let vp8 = build_riff_chunk(*b"VP8 ", &lossy_frame);
    let lossless_sides = 99u32 | (99 << 14);
    let vp8l = build_riff_chunk(*b"VP8L", &[&[0x2F_u8][..], &lossless_sides.to_le_bytes()].concat());
    let anim = build_riff_chunk(*b"ANIM", &[0; 6]);
    let anmf = build_riff_chunk(*b"ANMF", &[&[0_u8; 16][..], &vp8].concat());
    let behind_alph = [
        &[0; ANMF_HEADER_BYTES][..],
        &build_riff_chunk(*b"ALPH", &[0]),
        &build_riff_chunk(UNKNOWN_WEBP_CHUNK, &lossy_frame),
    ]
    .concat();
    let frames_behind_alph = [behind_alph.len(), behind_alph.len() - 1].map(|len| {
        let anmf = [&b"ANMF"[..], &(len as u32).to_le_bytes(), &behind_alph].concat();
        build_extended_webp(ANIMATION_FLAG, &[&anim[..], &anmf].concat())
    });
    let files = [
        build_extended_webp(0, &vp8),
        build_extended_webp(0, &vp8l),
        build_extended_webp(ANIMATION_FLAG, &[anim, anmf].concat()),
    ];
    for file in files.into_iter().chain(frames_behind_alph) {
        assert!(matches!(parse_header(&file), Err(BrokenImage::BadHeader(_))));
    }
    for file in [LOSSY_ALPHA_WEBP, ANIMATED_WEBP] {
        assert_eq!(parse_header(file).unwrap().size, PATTERN_SIZE);
    }
}

// Catches the panic of image-webp 0.2.5 on a VP8 behind an ALPH that differs from its frame (image-rs/image-webp#182)
#[test]
fn a_vp8_behind_the_alpha_of_a_frame_of_another_size_is_a_broken_image() {
    let build_file = |[width, height]: [u8; 2]| {
        let vp8x = build_riff_chunk(*b"VP8X", &[ANIMATION_FLAG | 0x10, 0, 0, 0, 3, 0, 0, 3, 0, 0]);
        let anim = build_riff_chunk(*b"ANIM", &[0; 6]);
        let frame_header = [&[0_u8; 6][..], &[1, 0, 0, 1, 0, 0], &[0; 4]].concat();
        let alph = build_riff_chunk(*b"ALPH", &[0; 5]);
        let vp8 = build_riff_chunk(*b"VP8 ", &[0x10, 0, 0, 0x9D, 0x01, 0x2A, width, 0, height, 0]);
        let anmf = build_riff_chunk(*b"ANMF", &[frame_header, alph, vp8].concat());
        build_webp(&[vp8x, anim, anmf].concat())
    };
    for size in [[2, 0], [0, 2], [4, 4], [1, 1]] {
        let file = build_file(size);
        assert!(
            matches!(parse_header(&file), Err(BrokenImage::BadHeader(_))),
            "{size:?}"
        );
        assert!(
            matches!(
                parse_prefix_size(&file),
                PrefixSize::Refused(BrokenHeader::BadHeader(_))
            ),
            "{size:?}"
        );
    }
    assert!(parse_header(&build_file([2, 2])).is_ok());
}

// Catches a header parse or a decode that inflates the ICC profile or reads the text chunks of a PNG, which the png
// crate holds up to its limit of 64 MiB. The crate drops the error of a profile past the limit, so the size of a profile
// does not show the skip and the test reads the decoder.
#[test]
fn the_png_decoder_skips_the_icc_profile_and_the_text_chunks() {
    let profile = [&b"icc\0\0"[..], &compress_to_vec_zlib(&[0; 1024], 6)].concat();
    let with_profile = insert_png_chunk(*b"iCCP", &profile);
    let png = insert_chunk_into(&with_profile, *b"tEXt", b"Comment\0a text");
    let reader = create_png_decoder(&png).read_info().unwrap();
    assert_eq!(reader.info().icc_profile, None);
    assert!(reader.info().uncompressed_latin1_text.is_empty());
    let header = parse_header(&png).unwrap();
    assert_eq!(header.size, PATTERN_SIZE);
    assert!(decode_levels(&png, header, 0).is_ok());
}

// Catches a multi-scan JPEG counted at the bytes of its pixels only, beside which zune-jpeg grows its coefficients
// through `resize`, sides counted short of the whole MCUs of a factor of 4 or of a vertical factor of 3, a baseline file
// whose first scan leaves out a component counted as a plain one, and a plain JPEG counted with coefficients.
#[test]
fn a_multi_scan_jpeg_counts_two_bytes_per_pixel_and_component_beside_its_pixels() {
    assert_eq!(
        parse_header(&with_jpeg_side(PROGRESSIVE_JPEG, 11_585)),
        Err(BrokenImage::InvalidSize {
            width: 11_585,
            height: 11_585
        })
    );
    let progressive = with_jpeg_side(PROGRESSIVE_JPEG, 4000);
    let baseline = with_one_component_scan(&progressive);
    for file in [progressive, baseline] {
        let header = parse_header(&file).unwrap();
        assert_eq!(header.format, ImageFormat::MultiScanJpeg);
        assert_eq!(header.decoder_bytes, 2 * 4 * 4000 * 4008);
        assert_eq!(
            header.calculate_decoded_bytes(),
            calculate_chain_bytes([4000; 2], 0) as u64 + 128_256_000
        );
    }
    let past_an_mcu = parse_header(&with_jpeg_side(PROGRESSIVE_JPEG, 4001)).unwrap();
    assert_eq!(past_an_mcu.decoder_bytes, 2 * 4 * 4032 * 4032);
    let plain = parse_header(JPEG).unwrap();
    assert_eq!(plain.format, ImageFormat::Jpeg);
    assert_eq!(plain.decoder_bytes, 0);
    assert!(decode_levels(PROGRESSIVE_JPEG, parse_header(PROGRESSIVE_JPEG).unwrap(), 0).is_ok());
}

// Catches a walk that reads a length after FF 00, where zune-jpeg skips the 00 and reads the progressive frame behind
// the next FF. That walk lands in an APP segment past the frame, on a baseline frame and a scan of every component.
#[test]
fn a_frame_marker_behind_a_stuffed_byte_counts_the_jpeg_as_multi_scan_past_a_decoy_in_an_app_segment() {
    let frame = find_jpeg_segment(PROGRESSIVE_JPEG, JPEG_SOF2);
    let scan = find_jpeg_segment(PROGRESSIVE_JPEG, JPEG_SOS);
    let mut decoy_frame = PROGRESSIVE_JPEG[frame.clone()].to_vec();
    decoy_frame[1] = JPEG_SOF0;
    let stuffed = [0, 0xFF];
    let walk_lands_at = frame.start + 2 + usize::from(u16::from_be_bytes([0xFF, JPEG_SOF2]));
    let app_payload_at = frame.end + stuffed.len() + 4;
    let filler = vec![0; walk_lands_at - app_payload_at];
    let payload = [&filler[..], &decoy_frame, &PROGRESSIVE_JPEG[scan]].concat();
    let app_len = (payload.len() as u16 + 2).to_be_bytes();
    let app = [&[0xFF, JPEG_APP15][..], &app_len, &payload].concat();
    let crafted = [
        &PROGRESSIVE_JPEG[..frame.start + 1],
        &stuffed,
        &PROGRESSIVE_JPEG[frame.start + 1..frame.end],
        &app,
        &PROGRESSIVE_JPEG[frame.end..],
    ]
    .concat();
    let header = parse_header(&crafted).unwrap();
    assert_eq!(header.format, ImageFormat::MultiScanJpeg);
    assert_eq!(header.decoder_bytes, 2 * 4 * 32 * 32);
    let decode = |file| decode_levels(file, parse_header(file).unwrap(), 0).unwrap();
    assert_eq!(decode(&crafted), decode(PROGRESSIVE_JPEG));
}

// Catches a cap of the marker walk off by one, a count that leaves out the segments or the tables of the file, and fill,
// stuffing or stray bytes between segments that pass the cap.
#[test]
fn a_jpeg_past_a_cap_of_its_header_walk_is_a_broken_image() {
    let app15 = build_jpeg_segment(JPEG_APP15, &[]);
    let with_segments = |count: usize| with_jpeg_segments(&app15.repeat(count - OWN_JPEG_SEGMENTS));
    let table = build_one_symbol_table();
    let with_tables = |count: usize| {
        let added = count - OWN_JPEG_TABLES;
        let segments = [added / 2, added - added / 2].map(|tables| build_jpeg_segment(JPEG_DHT, &table.repeat(tables)));
        with_jpeg_segments(&segments.concat())
    };
    let quant_table = [&[0][..], &[1; 64]].concat();
    let with_quant_tables = |count: usize| {
        let added = quant_table.repeat(count - OWN_JPEG_QUANT_TABLES);
        with_jpeg_segments(&build_jpeg_segment(JPEG_DQT, &added))
    };
    let app0_end = find_jpeg_segment(JPEG, JPEG_APP0).end;
    let with_gap = |gap: &[u8]| [&JPEG[..app0_end], gap, &JPEG[app0_end..]].concat();
    let with_fill = |len: usize| [&JPEG[..2], &vec![0xFF; len], &JPEG[2..]].concat();
    let with_stuffing = |len: usize| with_gap(&vec![0; len]);
    let with_stray = |len: usize| with_gap(&[[1].repeat(len % 3), [0xFF, 0, 1].repeat(len / 3)].concat());
    assert_cap(with_segments, MAX_JPEG_SEGMENTS);
    assert_cap(with_tables, MAX_JPEG_HUFFMAN_TABLES);
    assert_cap(with_quant_tables, MAX_JPEG_QUANT_TABLES);
    assert_cap(with_fill, MAX_JPEG_STRAY_BYTES);
    assert_cap(with_stuffing, MAX_JPEG_STRAY_BYTES);
    assert_cap(with_stray, MAX_JPEG_STRAY_BYTES);
}

// Catches a cap of the chunk walk off by one, a count that leaves out IHDR, and eXIf chunks past their cap together.
#[test]
fn a_png_past_a_cap_of_its_header_walk_is_a_broken_image() {
    let empty = build_png_chunk(PRIVATE_PNG_CHUNK, &[]);
    let with_chunks = |count: usize| with_png_chunks(&empty.repeat(count - 1));
    let tiff = build_tiff(6, true);
    let with_exif = |len: usize| {
        let mut first = tiff.clone();
        first.resize(len / 2, 0x5A);
        let second = vec![0x5A; len - len / 2];
        let chunks = [first, second].map(|data| build_png_chunk(*b"eXIf", &data));
        with_png_chunks(&chunks.concat())
    };
    assert_cap(with_chunks, MAX_PNG_CHUNKS);
    assert_cap(with_exif, MAX_PNG_EXIF_BYTES);
}

// Catches a decode that inflates image data past its rows by more than a quarter, where fdeflate builds a table for
// every empty dynamic block, a bound off by one, and rows counted short, at 4 bytes a pixel for an incompressible picture
// of 16 bits or without the passes of an interlaced picture of 1 bit.
#[test]
fn a_png_whose_image_data_passes_its_rows_by_a_quarter_breaks_at_its_decode() {
    let decode = |file: &[u8]| decode_levels(file, parse_header(file).unwrap(), 0).map(|levels| levels.size);
    let image_data = find_png_chunk(PNG, *b"IDAT").unwrap();
    let stream = &PNG[image_data.start + CHUNK_HEADER_BYTES..image_data.end - 4];
    let rows = decompress_to_vec_zlib(stream).unwrap();
    let most = rows.len() * 5 / 4 + MAX_PNG_IMAGE_DATA_SLACK as usize;
    let with_image_data = |len: usize| {
        let chunk = build_png_chunk(*b"IDAT", &build_padded_stream(&rows, len));
        [&PNG[..image_data.start], &chunk, &PNG[image_data.end..]].concat()
    };
    assert_eq!(decode(&with_image_data(most)), Ok(PATTERN_SIZE));
    let past_most = decode(&with_image_data(most + 1));
    assert!(matches!(past_most, Err(BrokenImage::BadBody(_))), "{past_most:?}");
    let wide_row_bytes = WIDE_SIDE as usize * 8;
    let wide_rows: Vec<u8> = (build_noise(WIDE_SIDE as usize * wide_row_bytes).chunks(wide_row_bytes))
        .flat_map(|row| [&[0][..], row].concat())
        .collect();
    let wide = build_stored_png([WIDE_SIDE, WIDE_SIDE], [16, 6, 0], &wide_rows);
    let pass_lines = TALL_HEIGHT as usize / 8 * 15;
    let tall_rows: Vec<u8> = (build_noise(pass_lines).into_iter())
        .flat_map(|byte| [0, byte])
        .collect();
    let tall = build_stored_png([8, TALL_HEIGHT], [1, 0, 1], &tall_rows);
    assert_eq!(decode(&wide), Ok([WIDE_SIDE as u16; 2]));
    assert_eq!(decode(&tall), Ok([8, TALL_HEIGHT as u16]));
}

// Catches a walk that lets png reset its inflater for a second fcTL ahead of the image data, and one that refuses the
// fcTL of an animation whose first frame is the image.
#[test]
fn a_png_with_a_second_fctl_ahead_of_its_image_data_is_a_broken_image() {
    let animation = build_png_chunk(*b"acTL", &[0, 0, 0, 2, 0, 0, 0, 0]);
    let one = with_png_chunks(&[animation.clone(), build_frame_control(0)].concat());
    assert_eq!(parse_header(&one).map(|header| header.size), Ok(PATTERN_SIZE));
    let frames = [animation, build_frame_control(0), build_frame_control(1)];
    let two = parse_header(&with_png_chunks(&frames.concat()));
    assert!(matches!(two, Err(BrokenImage::BadHeader(_))), "{two:?}");
}

// Catches a decode that parses the tables behind the scan of a JPEG without a count, and a count that leaves out the
// tables of the header. Catches too a count of bytes that zune-jpeg does not read as tables, an FF C4 inside an APP
// segment ahead of the scan and noise behind the end of the image, which refuses an honest file.
#[test]
fn a_jpeg_past_the_huffman_tables_a_file_may_hold_breaks_at_its_decode() {
    let table = build_one_symbol_table();
    let end = JPEG.len() - 2;
    let with_tables = |count: usize| {
        let added = count - OWN_JPEG_TABLES;
        let segments: Vec<u8> = (0..added)
            .step_by(3000)
            .flat_map(|first| build_jpeg_segment(JPEG_DHT, &table.repeat((added - first).min(3000))))
            .collect();
        [&JPEG[..end], &segments, &JPEG[end..]].concat()
    };
    let decode = |file: &[u8]| decode_levels(file, parse_header(file).unwrap(), 0).map(|levels| levels.size);
    assert_eq!(decode(&with_tables(MAX_JPEG_FILE_HUFFMAN_TABLES)), Ok(PATTERN_SIZE));
    let past_cap = decode(&with_tables(MAX_JPEG_FILE_HUFFMAN_TABLES + 1));
    assert!(matches!(past_cap, Err(BrokenImage::BadBody(_))), "{past_cap:?}");
    let mut decoy = vec![0xFF, JPEG_DHT, 0xFF, 0xFF];
    decoy.resize(usize::from(u16::MAX) - 2, 0);
    let with_decoys = with_jpeg_segments(&build_jpeg_segment(JPEG_APP15, &decoy).repeat(2));
    let noise = build_noise(NOISE_BYTES_PER_TABLE * (MAX_JPEG_FILE_HUFFMAN_TABLES + 1));
    let with_noise: Vec<u8> = (noise.chunks(NOISE_BYTES_PER_TABLE))
        .flat_map(|draws| [&[0xFF, JPEG_DHT][..], draws].concat())
        .collect();
    for file in [with_decoys, [JPEG, &with_noise].concat()] {
        assert_eq!(decode(&file), Ok(PATTERN_SIZE));
    }
}

// Catches a walk that takes the byte after FF 00 for a marker, where zune-jpeg reads a stray byte and goes on, so a fake
// scan there would end the walk ahead of the frame.
#[test]
fn a_scan_marker_behind_ff_00_is_a_stray_byte_as_zune_jpeg_reads_it() {
    let app0_end = find_jpeg_segment(JPEG, JPEG_APP0).end;
    let fake_scan = [0xFF, 0, JPEG_SOS, 0, 8, 1, 1, 0, 0, 63, 0];
    let file = [&JPEG[..app0_end], &fake_scan, &JPEG[app0_end..]].concat();
    assert_eq!(parse_header(&file), parse_header(JPEG));
    assert_eq!(parse_prefix_size(&file), parse_prefix_size(JPEG));
}

// Catches a header parse with the CRC off that takes a damaged IHDR, PLTE or orientation, a walk that refuses a damaged
// chunk png skips, and a decode that lost its CRC check.
#[test]
fn the_png_header_checks_the_crc_of_ihdr_plte_and_exif_and_the_decode_checks_every_chunk() {
    let damage = |png: &[u8], kind: [u8; 4]| {
        let mut damaged = png.to_vec();
        damaged[find_png_chunk(png, kind).unwrap().end - 1] ^= 0xFF;
        damaged
    };
    let palette = (build_forms().into_iter())
        .map(|form| form.file)
        .find(|file| file.starts_with(PNG_SIGNATURE) && find_png_chunk(file, *b"PLTE").is_some())
        .unwrap();
    for file in [damage(PNG, *b"IHDR"), damage(&palette, *b"PLTE")] {
        assert!(matches!(parse_header(&file), Err(BrokenImage::BadHeader(_))));
    }
    let exif = insert_png_chunk(*b"eXIf", &build_tiff(6, true));
    assert_eq!(parse_header(&damage(&exif, *b"eXIf")).unwrap().orientation, 1);
    let private = damage(&insert_png_chunk(PRIVATE_PNG_CHUNK, b"data"), PRIVATE_PNG_CHUNK);
    assert!(decode_levels(&private, parse_header(&private).unwrap(), 0).is_ok());
    let image_data = damage(PNG, *b"IDAT");
    assert!(matches!(
        decode_levels(&image_data, parse_header(&image_data).unwrap(), 0),
        Err(BrokenImage::BadBody(_))
    ));
}

// Catches a cap of the chunk walk off by one, frames counted with the other chunks, and bytes past the end of the RIFF
// counted as chunks, which image-webp does not read.
#[test]
fn a_webp_past_a_cap_of_its_chunks_is_a_broken_image() {
    let unknown = build_riff_chunk(UNKNOWN_WEBP_CHUNK, &[]);
    let vp8x_end = CHUNK_HEADER_BYTES + 10;
    let (vp8x, image) = LOSSY_ALPHA_WEBP[RIFF_HEADER_BYTES..].split_at(vp8x_end);
    let with_chunks = |count: usize| build_webp(&[vp8x, &unknown.repeat(count - OWN_WEBP_CHUNKS), image].concat());
    let frame = build_riff_chunk(*b"ANMF", &[&[0; ANMF_HEADER_BYTES][..], &unknown].concat());
    let with_frames = |count: usize| {
        let animation = &ANIMATED_WEBP[RIFF_HEADER_BYTES..];
        build_webp(&[animation, &frame.repeat(count - OWN_WEBP_FRAMES)].concat())
    };
    assert_cap(with_chunks, MAX_WEBP_CHUNKS);
    assert_cap(with_frames, MAX_WEBP_FRAMES);
    let past_end = [LOSSY_ALPHA_WEBP, &[0; 40 << 10]].concat();
    assert_eq!(parse_header(&past_end).map(|header| header.size), Ok(PATTERN_SIZE));
}

// Catches a prefix size that swaps the sides or misses the orientation, a walk that reads another SOF, IHDR or canvas
// than the crates, a refusal of a prefix whose whole file parses, a frame past the limits that waits for its scan or its
// image data, and a frame judged with the bytes of a multi-scan decoder ahead of its scan. A walk that panics on a cut or
// a change fails it, since `parse_prefix_size` runs outside the guard.
#[test]
fn the_size_of_a_prefix_matches_the_header_of_the_whole_file() {
    let sof = find_jpeg_segment(JPEG, JPEG_SOF0);
    let mut huge = JPEG.to_vec();
    huge[sof.start + 5..sof.start + 9].fill(0xFF);
    let refused = parse_prefix_size(&huge[..sof.end]);
    assert!(
        matches!(refused, PrefixSize::Refused(BrokenHeader::InvalidSize { .. })),
        "{refused:?}"
    );
    assert!(parse_header(&huge).is_err());
    let side = 11_585_u16.to_be_bytes();
    let mut large = JPEG.to_vec();
    large[sof.start + 5..sof.start + 9].copy_from_slice(&[side, side].concat());
    assert_eq!(parse_prefix_size(&large[..sof.end]), PrefixSize::MoreBytes);
    let large_size = parse_header(&large).unwrap().oriented_size();
    assert_eq!(parse_prefix_size(&large), PrefixSize::Size(large_size));
    let multi_scan = with_jpeg_side(PROGRESSIVE_JPEG, 11_585);
    let multi_scan_frame = find_jpeg_segment(&multi_scan, JPEG_SOF2);
    let multi_scan_scan = find_jpeg_segment(&multi_scan, JPEG_SOS);
    assert_eq!(
        parse_prefix_size(&multi_scan[..multi_scan_frame.end]),
        PrefixSize::MoreBytes
    );
    assert_eq!(
        parse_prefix_size(&multi_scan[..multi_scan_scan.end]),
        PrefixSize::Refused(BrokenHeader::InvalidSize {
            width: 11_585,
            height: 11_585
        })
    );
    let dnl = build_dnl_jpeg();
    assert_eq!(parse_header(&dnl).map(|header| header.size), Ok(PATTERN_SIZE));
    for len in 0..=dnl.len() {
        assert_eq!(parse_prefix_size(&dnl[..len]), PrefixSize::MoreBytes, "{len} B");
    }
    let png_bomb = with_png_size(20_000, 20_000);
    assert_eq!(
        parse_prefix_size(&png_bomb[..IHDR_END]),
        PrefixSize::Refused(BrokenHeader::InvalidSize {
            width: 20_000,
            height: 20_000
        })
    );
    let ihdr = find_png_chunk(PNG, *b"IHDR").unwrap();
    let ihdr_data = &PNG[ihdr.start + CHUNK_HEADER_BYTES..ihdr.end - 4];
    let image_data_first = [PNG_SIGNATURE, &build_png_chunk(*b"IDAT", ihdr_data)].concat();
    assert!(parse_header(&image_data_first).is_err());
    let read = parse_prefix_size(&image_data_first);
    assert!(matches!(read, PrefixSize::Refused(_)), "{read:?}");
    assert_eq!(
        parse_prefix_size(b"GIF89a\0\0\0\0\0\0"),
        PrefixSize::Refused(BrokenHeader::UnknownFormat)
    );
    assert_eq!(parse_prefix_size(b"GIF89a"), PrefixSize::MoreBytes);
    let lossless_size = parse_header(WEBP).unwrap().oriented_size();
    let lossless_sides_end = RIFF_HEADER_BYTES + CHUNK_HEADER_BYTES + 5;
    assert_eq!(
        parse_prefix_size(&WEBP[..lossless_sides_end]),
        PrefixSize::Size(lossless_size)
    );
    for (field, size) in [
        (WEBP_SIDE_BITS, [16_384, PATTERN_SIZE[1]]),
        (WEBP_SIDE_BITS << 14, [PATTERN_SIZE[0], 16_384]),
    ] {
        let mut largest = WEBP.to_vec();
        let sides = &mut largest[lossless_sides_end - 4..lossless_sides_end];
        let fields = u32::from_le_bytes(sides.try_into().unwrap()) | field;
        sides.copy_from_slice(&fields.to_le_bytes());
        let header = parse_header(&largest).unwrap();
        assert_eq!(header.size, size);
        assert_eq!(parse_prefix_size(&largest), PrefixSize::Size(header.oriented_size()));
    }
    let turned = [
        insert_jpeg_exif(&build_tiff(6, false)),
        insert_png_chunk(*b"eXIf", &build_tiff(6, true)),
    ];
    let files: Vec<Vec<u8>> = (build_forms().into_iter().map(|form| form.file))
        .chain([PROGRESSIVE_JPEG.to_vec()])
        .chain(turned)
        .collect();
    for file in &files {
        let size = parse_header(file).unwrap().oriented_size();
        assert_eq!(parse_prefix_size(file), PrefixSize::Size(size));
        for len in 0..file.len() {
            let read = parse_prefix_size(&file[..len]);
            assert!(
                read == PrefixSize::MoreBytes || read == PrefixSize::Size(size),
                "{read:?} at {len} B"
            );
        }
        for at in 0..file.len() {
            for flip in [0x01, 0x80, 0xFF] {
                let mut changed = file.clone();
                changed[at] ^= flip;
                match (parse_prefix_size(&changed), parse_header(&changed)) {
                    (PrefixSize::Size(read), Ok(header)) => {
                        assert_eq!(read, header.oriented_size(), "byte {at} ^ {flip:#04x}");
                    }
                    (PrefixSize::Refused(_), parsed) => {
                        assert!(parsed.is_err(), "byte {at} ^ {flip:#04x}");
                    }
                    _ => {}
                }
            }
        }
    }
}

// Catches a WebP counted at the bytes of its pixels only, beside which its decoder holds planes, an alpha plane, a
// buffer of RGBA or the frame of an animation.
#[test]
fn each_kind_of_webp_counts_the_bytes_its_decoder_holds() {
    let files = [WEBP, LOSSY_WEBP, LOSSY_ALPHA_WEBP, OPAQUE_WEBP, ANIMATED_WEBP];
    let counted = files.map(|file| parse_header(file).unwrap().decoder_bytes);
    assert_eq!(counted, [0, 36, 156, 96, 192]);
}

// Catches a size checked after the header of a PNG asks for its row buffer, which fails a short file as malformed, and a
// bomb of any of the three formats that passes.
#[test]
fn a_bomb_is_refused_by_the_size_in_its_header_before_its_pixels_are_read() {
    let png_bomb = with_png_size(20_000, 20_000);
    let mut jpeg_bomb = JPEG.to_vec();
    let sof = JPEG.windows(2).position(|pair| pair == [0xFF, 0xC0]).unwrap();
    jpeg_bomb[sof + 5..sof + 9].fill(0xFF);
    let mut webp_bomb = LOSSY_WEBP.to_vec();
    let start_code = LOSSY_WEBP
        .windows(3)
        .position(|code| code == [0x9D, 0x01, 0x2A])
        .unwrap();
    webp_bomb[start_code + 3..start_code + 7].copy_from_slice(&[0xFF, 0x3F, 0xFF, 0x3F]);
    let sides = [[20_000, 20_000], [65_535, 65_535], [16_383, 16_383]];
    for (bomb, [width, height]) in [png_bomb, jpeg_bomb, webp_bomb].iter().zip(sides) {
        assert_eq!(parse_header(bomb), Err(BrokenImage::InvalidSize { width, height }));
    }
    let largest = with_png_size(i32::MAX as u32, i32::MAX as u32);
    assert_eq!(
        parse_header(&largest),
        Err(BrokenImage::InvalidSize {
            width: i32::MAX as u32,
            height: i32::MAX as u32
        })
    );
    let widest = with_png_size(65_536, 1);
    assert_eq!(
        parse_header(&widest),
        Err(BrokenImage::InvalidSize {
            width: 65_536,
            height: 1
        })
    );
    assert!(parse_header(&with_png_size(65_535, 2_048)).is_ok());
}

// Catches bytes of another format sent to a decoder, and a header that fails as an error that leaves the guard.
#[test]
fn bytes_that_are_not_a_known_format_and_a_malformed_header_give_a_broken_picture() {
    assert_eq!(parse_header(b"GIF89a"), Err(BrokenImage::UnknownFormat));
    assert_eq!(parse_header(&[]), Err(BrokenImage::UnknownFormat));
    let cut_png = &PNG[..PNG_SIGNATURE_BYTES + 4];
    assert!(matches!(parse_header(cut_png), Err(BrokenImage::BadHeader(_))));
}

// Catches a guard that lets a panic through, keeps the flag of the panic hook set after it, or drops the message.
#[test]
fn a_panic_inside_the_guard_gives_a_broken_picture_with_its_message() {
    let fixed = guard_decoder_code::<()>(|| panic!("a decoder fell over"));
    assert_eq!(fixed, Err(BrokenImage::Panic("a decoder fell over".to_owned())));
    let formatted = guard_decoder_code::<()>(|| panic!("byte {}", 7));
    assert_eq!(formatted, Err(BrokenImage::Panic("byte 7".to_owned())));
    assert!(!RUNS_DECODER_CODE.get());
    assert_eq!(guard_decoder_code(|| Ok(5)), Ok(5));
}

// Catches a panic of a destructor while a decoder panic unwinds, which ends the process without a report.
#[test]
fn a_second_panic_while_a_decoder_panic_unwinds_writes_a_report() {
    if prepare_crashing_child() {
        let _ = guard_decoder_code::<()>(|| {
            let _destructor = PanicOnDrop;
            panic!("a decoder fell over");
        });
    }
    let report =
        run_crashing_child("encoded_images::tests::a_second_panic_while_a_decoder_panic_unwinds_writes_a_report");
    assert!(report.contains(&format!("message {DESTRUCTOR_PANIC_TEXT}")), "{report}");
}

// Catches a decoder that panics out of the guard or reads past its slice on any prefix of a file of each form, and on any
// of three changes to any one of its bytes.
#[test]
fn every_truncation_and_three_changes_of_each_byte_end_inside_the_guard() {
    let mut outcomes = [0; 4];
    let mut count = |result: Result<ImageHeader, BrokenImage>| {
        let outcome = match result {
            Ok(_) => 0,
            Err(BrokenImage::UnknownFormat | BrokenImage::BadHeader(_)) => 1,
            Err(BrokenImage::InvalidSize { .. }) => 2,
            Err(BrokenImage::Panic(_) | BrokenImage::BadBody(_) | BrokenImage::NoMemory(_)) => 3,
        };
        outcomes[outcome] += 1;
    };
    let forms = build_forms();
    let files: Vec<&[u8]> = (forms.iter().map(|form| form.file.as_slice()))
        .chain([PROGRESSIVE_JPEG])
        .collect();
    for &file in &files {
        for len in 0..file.len() {
            count(parse_header(&file[..len]));
        }
        for at in 0..file.len() {
            for flip in [0x01, 0x80, 0xFF] {
                let mut changed = file.to_vec();
                changed[at] ^= flip;
                count(parse_header(&changed));
            }
        }
    }
    let total: usize = files.iter().map(|file| file.len() * 4).sum();
    assert_eq!(outcomes.iter().sum::<usize>(), total);
    assert!(outcomes[1] > 0);
}

// Catches a premultiply left out or run on a picture without alpha, channels in another order, rows of fewer channels
// expanded to the wrong bytes, a form of a format that decodes to other pixels or fails, and a chain short of its 1 by 1
// level. Each file decodes to the pixels `magick` gives.
#[test]
fn every_form_of_the_three_formats_decodes_to_its_pixels_with_its_colors_premultiplied() {
    for (index, form) in build_forms().iter().enumerate() {
        let (color, alphas) = (form.color, form.alphas);
        let expected: Vec<u8> = (0..PATTERN_ROWS.len())
            .flat_map(|row| {
                (0..alphas.len()).flat_map(move |column| {
                    let alpha = alphas[column];
                    let premultiplied = color(row, column).map(|channel| divide_by_255(channel, alpha));
                    premultiplied.into_iter().chain([alpha])
                })
            })
            .collect();
        let file = &form.file;
        let levels = decode_levels(file, parse_header(file).unwrap(), 0).unwrap();
        assert_eq!(
            [levels.size, [count_levels(levels.size).into(), 0]],
            [PATTERN_SIZE, [3, 0]],
            "form {index}"
        );
        assert_eq!(
            levels.bytes.len(),
            calculate_chain_bytes(PATTERN_SIZE, 0),
            "form {index}"
        );
        assert_eq!(levels.bytes[..expected.len()], expected, "form {index}");
    }
}

// Catches the steps of two orientations swapped, a mirror left out of 2, 4, 5 or 7, and a quarter turn the wrong way
// round.
#[test]
fn each_orientation_lays_the_pixels_out_as_exif_turns_and_mirrors_them() {
    let source: Vec<[u8; 4]> = (0..6)
        .map(|index| [40 * index as u8, 200 - 30 * index as u8, 7, u8::MAX])
        .collect();
    let png = encode_png(TURNED_SIZE, source.as_flattened());
    for (orientation, size, order) in TURNS {
        let file = insert_chunk_into(&png, *b"eXIf", &build_tiff(orientation, true));
        let header = parse_header(&file).unwrap();
        let levels = decode_levels(&file, header, 0).unwrap();
        assert_eq!(levels.size, size, "orientation {orientation}");
        let shown = &levels.bytes[..calculate_level_bytes(size)];
        assert_eq!(
            shown,
            order.map(|index| source[index]).as_flattened(),
            "orientation {orientation}"
        );
    }
}

// Catches a premultiply that rounds down, rounds the half the other way from a division by 255, or leaves the alpha
// out of a channel.
#[test]
fn the_premultiply_rounds_every_color_at_every_alpha_as_a_division_by_255() {
    for alpha in 0..=u8::MAX {
        let mut pixels: Vec<u8> = (0..=u8::MAX).flat_map(|color| [color, color, color, alpha]).collect();
        premultiply(&mut pixels);
        for (color, pixel) in (0..=u8::MAX).zip(pixels.as_chunks::<4>().0) {
            let expected = divide_by_255(color, alpha);
            assert_eq!(*pixel, [expected, expected, expected, alpha]);
        }
    }
}

// Catches a level that rounds a side up, a sum rounded up past the half, an odd last column or row dropped or weighed
// 1 and 1, a corner taken from the wrong pixels, a color past its alpha on any level, and a decode that keeps the levels
// above the one asked.
#[test]
fn each_level_halves_its_sides_weighs_an_odd_edge_one_two_one_and_keeps_every_color_under_its_alpha() {
    let [width, height] = MIP_SOURCE_SIZE.map(usize::from);
    let mut seed = 0x2545_F491_u32;
    let mut chain: Vec<u8> = (0..width * height)
        .flat_map(|_| {
            seed ^= seed << 13;
            seed ^= seed >> 17;
            seed ^= seed << 5;
            let alpha = (seed >> 24) as u8;
            let [red, green, blue, _] = seed.to_le_bytes().map(|color| divide_by_255(color, alpha));
            [red, green, blue, alpha]
        })
        .collect();
    // An opaque block whose red sums to 1 at the first pixel tells a sum rounded at the half from one rounded up
    for at in [0, 1, width, width + 1] {
        let red = u8::from(at == 0);
        chain[at * 4..at * 4 + 4].copy_from_slice(&[red, 0, 0, u8::MAX]);
    }
    let source = chain.clone();
    append_half_level(&mut chain, 0, MIP_SOURCE_SIZE);
    append_half_level(&mut chain, source.len(), [3, 2]);
    assert_eq!(chain.len(), calculate_chain_bytes(MIP_SOURCE_SIZE, 0));
    let pixels = chain.as_chunks::<4>().0;
    assert!(
        pixels
            .iter()
            .all(|pixel| pixel[..3].iter().all(|&color| color <= pixel[3]))
    );
    let half = &pixels[width * height..];
    let source = source.as_chunks::<4>().0;
    let weigh = |columns: &[(usize, u32)], rows: &[(usize, u32)], shift: u32| -> [u8; 4] {
        array::from_fn(|channel| {
            let sum: u32 = (rows.iter())
                .flat_map(|&(y, row_weight)| {
                    (columns.iter()).map(move |&(x, weight)| (y * width + x, row_weight * weight))
                })
                .map(|(at, weight)| weight * u32::from(source[at][channel]))
                .sum();
            ((sum + (1 << shift >> 1)) >> shift) as u8
        })
    };
    let pairs = |first: usize| [(first, 1), (first + 1, 1)];
    let odd_edge = |first: usize| [(first, 1), (first + 1, 2), (first + 2, 1)];
    assert_eq!(half[0], weigh(&pairs(0), &pairs(0), 2));
    assert_eq!(half[2], weigh(&odd_edge(4), &pairs(0), 3));
    assert_eq!(half[3], weigh(&pairs(0), &odd_edge(2), 3));
    assert_eq!(half[5], weigh(&odd_edge(4), &odd_edge(2), 4));
    let second = decode_levels(PNG, parse_header(PNG).unwrap(), 1).unwrap();
    let whole = decode_levels(PNG, parse_header(PNG).unwrap(), 0).unwrap();
    assert_eq!([second.size, [count_levels(second.size).into(), 0]], [[3, 2], [2, 0]]);
    assert_eq!(second.bytes, whole.bytes[calculate_level_bytes(PATTERN_SIZE)..]);
}

// Catches a decoder that panics out of the guard or reads past its slice on a body of any form cut short or changed, and
// a body that fails as anything but a broken picture.
#[test]
fn every_truncation_and_three_changes_of_each_byte_decode_inside_the_guard() {
    let mut outcomes = [0; 3];
    let mut count = |input: &[u8]| {
        let Ok(header) = parse_header(input) else {
            return;
        };
        let outcome = match decode_levels(input, header, 0) {
            Ok(levels) => {
                assert_eq!(levels.bytes.len(), calculate_chain_bytes(header.oriented_size(), 0));
                0
            }
            Err(BrokenImage::Panic(_)) => 2,
            Err(_) => 1,
        };
        outcomes[outcome] += 1;
    };
    let forms = build_forms();
    let files = (forms.iter().map(|form| form.file.as_slice())).chain([PROGRESSIVE_JPEG]);
    for file in files {
        for len in 0..file.len() {
            count(&file[..len]);
        }
        for at in 0..file.len() {
            for flip in [0x01, 0x80, 0xFF] {
                let mut changed = file.to_vec();
                changed[at] ^= flip;
                count(&changed);
            }
        }
    }
    assert!(outcomes[1] > 0);
}

// Catches an inline decode of a picture outside .rodata, past 64 KB, seen in a frame before, with a side past 4096 or past
// the pixels left in the budget of the job, or of a multi-scan JPEG, and a small .rodata picture seen first that waits for
// a decode thread.
#[test]
fn a_small_rodata_picture_seen_first_decodes_in_its_job_under_each_of_its_conditions() {
    let rows = (INLINE_PIXELS_PER_JOB - 24) / 1024;
    let budget = encode_png([1024, rows as u16], &vec![u8::MAX; 1024 * rows as usize * 4]);
    let row = encode_png([1024, 1], &[u8::MAX; 1024 * 4]);
    let wide = with_png_size(u32::from(INLINE_MAX_SIDE) + 1, 1);
    assert!(budget.len() <= INLINE_MAX_ENCODED_BYTES as usize);
    let mut arena = TestArena::with_rodata_size(256 << 10);
    let rodata = arena.layout.rodata_offset;
    let heap = arena.layout.heap_offset;
    let [progressive_at, padded, wide_at, budget_at, row_at] = [8, 16, 96, 128, 192].map(|kb| rodata + (kb << 10));
    for (offset, bytes) in [
        (rodata, PNG),
        (heap, PNG),
        (padded, PNG),
        (wide_at, &wide),
        (budget_at, &budget),
        (row_at, &row),
        (progressive_at, PROGRESSIVE_JPEG),
    ] {
        arena.write_bytes(offset, bytes);
    }
    let elements = [
        build_column_root(),
        build_encoded_picture(rodata, PNG),
        build_encoded_picture(heap, PNG),
        UiElement {
            text_len: INLINE_MAX_ENCODED_BYTES + 1,
            ..build_encoded_picture(padded, PNG)
        },
        build_encoded_picture(wide_at, &wide),
        build_encoded_picture(budget_at, &budget),
        build_encoded_picture(row_at, &row),
        build_encoded_picture(progressive_at, PROGRESSIVE_JPEG),
    ];
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    for decoded_entries in [vec![rodata, budget_at], vec![]] {
        arena
            .capture_with_images(&mut solver, &elements, 0, &mut images)
            .unwrap();
        let decoded = images.take_inline_levels();
        let entries: Vec<_> = decoded.iter().map(|decoded| decoded.id.entry[0]).collect();
        assert_eq!(entries, decoded_entries);
        assert!(solver.encoded_pictures().iter().all(|picture| picture.size_word != 0));
    }
}

// Catches room made by dropping every copy a frame left out, which throws out the copies of pictures that return a frame
// later, newer copies dropped before older ones, and a .rodata entry dropped for room, though it holds zero bytes.
#[test]
fn the_copies_past_the_limit_leave_at_the_end_of_the_frame_oldest_first_and_a_rodata_entry_stays() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let start = layout.frame_arena_offset + layout.frame_arena_size - TAIL_BYTES;
    arena.write_bytes(layout.rodata_offset, PNG);
    arena.write_bytes(start, PNG);
    let icon = build_encoded_picture(layout.rodata_offset, PNG);
    let copy = |shorter: u32| UiElement {
        text_len: TAIL_PICTURE_BYTES - shorter,
        ..build_encoded_picture(start, PNG)
    };
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let mut capture = |pictures: &[UiElement], images: &mut EncodedImages| {
        let elements: Vec<_> = iter::once(build_column_root())
            .chain(pictures.iter().copied())
            .collect();
        arena
            .capture_with_images(&mut solver, &elements, TAIL_BYTES, images)
            .unwrap();
        let generations = solver.encoded_pictures().iter().map(|picture| picture.id.generation);
        generations.collect::<Vec<_>>()
    };
    let first = capture(&[icon, copy(0)], &mut images);
    assert_eq!(images.take_inline_levels().len(), 1);
    let kept: Vec<u64> = (1..4)
        .flat_map(|shorter| capture(&[copy(shorter)], &mut images))
        .collect();
    capture(&[copy(4)], &mut images);
    let dropped = EncodedId {
        entry: [start, TAIL_PICTURE_BYTES],
        generation: first[1],
    };
    assert_eq!(images.take_dead_generations(), [dropped]);
    let returned = capture(&[icon, copy(1), copy(2), copy(3)], &mut images);
    assert_eq!(returned, [[0].as_slice(), &kept].concat());
    assert!(images.take_inline_levels().is_empty());
    assert!(images.take_dead_generations().is_empty());
}

// Catches a clock that runs from the last frame that held an entry, a frame that holds an entry again and leaves its
// clock running, a clock started again by every frame that leaves the entry out, and a check of the clocks that forgets
// the next end once it drops an entry.
#[test]
fn a_picture_held_again_leaves_60_s_after_the_first_frame_that_leaves_it_out() {
    let mut frames = EntryFrames::new();
    let [a, b] = frames.write_two_heap_pictures();
    let first = frames.capture(&[a, b], 0);
    frames.capture(&[b], 10 * SECOND_US);
    assert_eq!(frames.capture(&[a, b], 20 * SECOND_US), first);
    assert_eq!(frames.capture(&[a], 75 * SECOND_US), first[..1]);
    frames.capture(&[], 80 * SECOND_US);
    let [b_end, a_end] = [135 * SECOND_US, 140 * SECOND_US];
    for (now_us, entries) in [(b_end - 1, 2), (b_end, 1), (a_end - 1, 1), (a_end, 0)] {
        frames.capture(&[], now_us);
        assert_eq!(frames.images.count_entries(), entries);
    }
}

// Catches a clock that runs from the last frame that held an entry, which drops a picture that comes back within a
// minute of the frame that left it out when the frame before lies further back.
#[test]
fn a_picture_that_returns_59_s_after_the_frame_that_left_it_out_keeps_its_generation_after_a_gap_of_100_s() {
    let mut frames = EntryFrames::new();
    let [a, _] = frames.write_two_heap_pictures();
    let first = frames.capture(&[a], 0);
    frames.capture(&[], 100 * SECOND_US);
    assert_eq!(frames.capture(&[a], 159 * SECOND_US), first);
}

// Catches an entry left out before a time without frames that outlives its clock, one that leaves without its
// generation dead, and a check that compares the counts of two frames, which misses a frame that swaps its pictures for
// as many others.
#[test]
fn an_entry_left_out_before_a_gap_leaves_at_the_first_frame_after_it() {
    let mut frames = EntryFrames::new();
    let [a, b] = frames.write_two_heap_pictures();
    let left_out = frames.capture(&[b], 0);
    let held = frames.capture(&[a], SECOND_US);
    assert_eq!(frames.capture(&[a], 301 * SECOND_US), held);
    let dropped = EncodedId {
        entry: [b.text_offset, b.text_len],
        generation: left_out[0],
    };
    assert_eq!(frames.images.take_dead_generations(), [dropped]);
    assert_eq!(frames.images.count_entries(), 1);
}

// Catches room for a new copy made in the middle of Pass 0 from an entry the frame shows further on, which still holds the
// frame before, so that picture gets a new generation a few elements later and loses its image.
#[test]
fn a_copy_never_drops_an_entry_the_frame_being_read_shows_further_on() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let start = layout.frame_arena_offset + layout.frame_arena_size - LARGE_TAIL_BYTES;
    arena.write_bytes(start, PNG);
    let [a, b, c] = [0, 1, 2].map(|shorter| UiElement {
        text_len: LARGE_PICTURE_BYTES - shorter,
        ..build_encoded_picture(start, PNG)
    });
    assert!(2 * LARGE_PICTURE_BYTES as usize <= MAX_ENCODED_BYTES);
    assert!(3 * (LARGE_PICTURE_BYTES as usize - 2) > MAX_ENCODED_BYTES);
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let mut capture = |pictures: &[UiElement], images: &mut EncodedImages| {
        let elements: Vec<_> = iter::once(build_column_root())
            .chain(pictures.iter().copied())
            .collect();
        (arena.capture_with_images(&mut solver, &elements, LARGE_TAIL_BYTES, images)).unwrap();
        let pictures = solver.encoded_pictures().iter();
        pictures.map(|picture| picture.id.generation).collect::<Vec<_>>()
    };
    let first = capture(&[a, b], &mut images);
    let second = capture(&[c, a], &mut images);
    assert_eq!(second[1], first[0]);
    let dropped = EncodedId {
        entry: [b.text_offset, b.text_len],
        generation: first[1],
    };
    assert_eq!(images.take_dead_generations(), [dropped]);
    assert_eq!(images.count_entries(), 2);
}

// Catches a copy the frame already holds that counts its bytes past MAX_ENCODED_BYTES, after a new copy earlier in the
// frame took room, which leaves the room of the next new copy below zero.
#[test]
fn a_held_copy_that_passes_the_copies_of_its_frame_fails_the_frame() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let start = layout.frame_arena_offset + layout.frame_arena_size - LARGE_TAIL_BYTES;
    arena.write_bytes(start, PNG);
    let [a, b, c] = [0, 1, 2].map(|shorter| UiElement {
        text_len: LARGE_PICTURE_BYTES - shorter,
        ..build_encoded_picture(start, PNG)
    });
    assert!(3 * (LARGE_PICTURE_BYTES as usize - 2) > MAX_ENCODED_BYTES);
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let mut capture = |pictures: &[UiElement]| {
        let elements: Vec<_> = iter::once(build_column_root())
            .chain(pictures.iter().copied())
            .collect();
        arena.capture_with_images(&mut solver, &elements, LARGE_TAIL_BYTES, &mut images)
    };
    assert_eq!(capture(&[a, b]), Ok(()));
    assert_eq!(capture(&[c, a, b]), Err(LayoutError::EncodedImageOverflow));
}

// Catches a guest that names new bytes in every frame and grows the entries of its View for `IMAGE_CLOCK`, and a cap
// that drops newer entries before older ones.
#[test]
fn a_guest_that_names_new_pictures_in_every_frame_keeps_the_entries_at_the_cap_plus_the_pictures_of_the_frame() {
    let mut arena = TestArena::new();
    let layout = arena.layout;
    let start = layout.frame_arena_offset + layout.frame_arena_size - TAIL_BYTES;
    arena.write_bytes(start, PNG);
    let frames = MAX_UNSEEN_ENTRIES / NEW_PICTURES_PER_FRAME + 4;
    let mut images = EncodedImages::default();
    let mut solver = LayoutSolver::new();
    let mut dead = Vec::new();
    for frame in 0..frames {
        let pictures = (0..NEW_PICTURES_PER_FRAME).map(|index| UiElement {
            text_len: (PNG.len() + frame * NEW_PICTURES_PER_FRAME + index) as u32,
            ..build_encoded_picture(start, PNG)
        });
        let elements: Vec<_> = iter::once(build_column_root()).chain(pictures).collect();
        arena
            .capture_with_images(&mut solver, &elements, TAIL_BYTES, &mut images)
            .unwrap();
        assert!(images.count_entries() <= MAX_UNSEEN_ENTRIES + NEW_PICTURES_PER_FRAME);
        dead.extend(images.take_dead_generations().iter().map(|dead| dead.generation));
    }
    assert_eq!(images.count_entries(), MAX_UNSEEN_ENTRIES + NEW_PICTURES_PER_FRAME);
    let dropped = frames * NEW_PICTURES_PER_FRAME - images.count_entries();
    assert_eq!(dead, (1..=dropped as u64).collect::<Vec<_>>());
}

// A file with the straight color of each pixel at its row and its column, and the alpha of each column
struct DecodedForm {
    file: Vec<u8>,
    color: fn(usize, usize) -> [u8; 3],
    alphas: [u8; 6],
}

// Frames of heap pictures through Pass 0 at the times a test gives, with one `EncodedImages` over all of them
struct EntryFrames {
    arena: TestArena,
    solver: LayoutSolver,
    images: EncodedImages,
}

impl EntryFrames {
    fn new() -> Self {
        Self {
            arena: TestArena::new(),
            solver: LayoutSolver::new(),
            images: EncodedImages::default(),
        }
    }

    // The same file in the heap under two lengths, so two entries
    fn write_two_heap_pictures(&mut self) -> [UiElement; 2] {
        let heap = self.arena.layout.heap_offset;
        self.arena.write_bytes(heap, PNG);
        [0, 1].map(|longer| UiElement {
            text_len: PNG.len() as u32 + longer,
            ..build_encoded_picture(heap, PNG)
        })
    }

    fn capture(&mut self, pictures: &[UiElement], now_us: u64) -> Vec<u64> {
        let elements: Vec<_> = iter::once(build_column_root())
            .chain(pictures.iter().copied())
            .collect();
        (self.arena)
            .capture_at(&mut self.solver, &elements, 0, now_us, &mut self.images)
            .unwrap();
        let pictures = self.solver.encoded_pictures().iter();
        pictures.map(|picture| picture.id.generation).collect()
    }
}

fn build_riff_chunk(kind: [u8; 4], payload: &[u8]) -> Vec<u8> {
    let pad: &[u8] = if payload.len() % 2 == 1 { &[0] } else { &[] };
    [&kind[..], &(payload.len() as u32).to_le_bytes(), payload, pad].concat()
}

// A canvas of 1 by 1 around `chunks`
fn build_extended_webp(flags: u8, chunks: &[u8]) -> Vec<u8> {
    let vp8x = build_riff_chunk(*b"VP8X", &[flags, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
    build_webp(&[vp8x.as_slice(), chunks].concat())
}

fn build_webp(chunks: &[u8]) -> Vec<u8> {
    let body = [&b"WEBP"[..], chunks].concat();
    [&b"RIFF"[..], &(body.len() as u32).to_le_bytes(), &body].concat()
}

fn build_one_symbol_table() -> Vec<u8> {
    [&[0x10, 1][..], &[0; 15], &[0x11]].concat()
}

fn build_jpeg_segment(marker: u8, body: &[u8]) -> Vec<u8> {
    let len = u16::try_from(body.len() + 2).unwrap();
    [&[0xFF, marker][..], &len.to_be_bytes(), body].concat()
}

fn with_jpeg_segments(segments: &[u8]) -> Vec<u8> {
    [&JPEG[..2], segments, &JPEG[2..]].concat()
}

fn with_jpeg_side(jpeg: &[u8], side: u16) -> Vec<u8> {
    let mut sized = jpeg.to_vec();
    let sof = find_jpeg_marker(jpeg, JPEG_SOF2);
    sized[sof + 5..sof + 9].copy_from_slice(&[side.to_be_bytes(), side.to_be_bytes()].concat());
    sized
}

// The same frame marked baseline, whose first scan holds its first component only
fn with_one_component_scan(jpeg: &[u8]) -> Vec<u8> {
    let mut baseline = jpeg.to_vec();
    baseline[find_jpeg_marker(jpeg, JPEG_SOF2) + 1] = JPEG_SOF0;
    let sos = find_jpeg_marker(jpeg, JPEG_SOS);
    let len = usize::from(u16::from_be_bytes([jpeg[sos + 2], jpeg[sos + 3]]));
    let [component, tables] = [jpeg[sos + 5], jpeg[sos + 6]];
    let scan = [0xFF, JPEG_SOS, 0, 8, 1, component, tables, 0, 63, 0];
    baseline.splice(sos..sos + 2 + len, scan);
    baseline
}

fn find_jpeg_marker(jpeg: &[u8], marker: u8) -> usize {
    jpeg.windows(2).position(|pair| pair == [0xFF, marker]).unwrap()
}

fn find_jpeg_segment(jpeg: &[u8], marker: u8) -> Range<usize> {
    let at = find_jpeg_marker(jpeg, marker);
    at..at + 2 + usize::from(u16::from_be_bytes([jpeg[at + 2], jpeg[at + 3]]))
}

fn build_tiff(orientation: u16, is_little_endian: bool) -> Vec<u8> {
    let u16_bytes = |value: u16| {
        if is_little_endian {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let u32_bytes = |value: u32| {
        if is_little_endian {
            value.to_le_bytes()
        } else {
            value.to_be_bytes()
        }
    };
    let order: &[u8] = if is_little_endian { b"II*\0" } else { b"MM\0*" };
    [
        order,
        &u32_bytes(8),
        &u16_bytes(1),
        &u16_bytes(ORIENTATION_TAG),
        &u16_bytes(SHORT_TYPE),
        &u32_bytes(1),
        &u16_bytes(orientation),
        &[0, 0],
        &u32_bytes(0),
    ]
    .concat()
}

fn insert_jpeg_exif(tiff: &[u8]) -> Vec<u8> {
    with_jpeg_segments(&build_jpeg_segment(JPEG_APP1, &[EXIF_HEAD, tiff].concat()))
}

fn insert_png_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    insert_chunk_into(PNG, kind, data)
}

fn insert_chunk_into(png: &[u8], kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    [&png[..IHDR_END], &build_png_chunk(kind, data), &png[IHDR_END..]].concat()
}

fn with_png_chunks(chunks: &[u8]) -> Vec<u8> {
    [&PNG[..IHDR_END], chunks, &PNG[IHDR_END..]].concat()
}

fn build_png_chunk(kind: [u8; 4], data: &[u8]) -> Vec<u8> {
    let crc = crc32fast::hash(&[&kind[..], data].concat());
    [&(data.len() as u32).to_be_bytes()[..], &kind, data, &crc.to_be_bytes()].concat()
}

fn build_frame_control(sequence: u32) -> Vec<u8> {
    let [width, height] = PATTERN_SIZE.map(u32::from);
    let placement = [sequence, width, height, 0, 0].map(u32::to_be_bytes);
    build_png_chunk(*b"fcTL", &[&placement.concat()[..], &[0; 6]].concat())
}

fn build_stored_png([width, height]: [u32; 2], [depth, color, interlace]: [u8; 3], rows: &[u8]) -> Vec<u8> {
    let sides = [width, height].map(u32::to_be_bytes).concat();
    let header = [&sides[..], &[depth, color, 0, 0, interlace]].concat();
    let image_data = compress_to_vec_zlib(rows, STORED_LEVEL);
    [
        PNG_SIGNATURE,
        &build_png_chunk(*b"IHDR", &header),
        &build_png_chunk(*b"IDAT", &image_data),
        &build_png_chunk(*b"IEND", &[]),
    ]
    .concat()
}

fn build_padded_stream(rows: &[u8], len: usize) -> Vec<u8> {
    let stream = compress_to_vec_zlib(rows, 6);
    let padding = len - stream.len();
    let [stored_len, fixed_len] = [EMPTY_STORED_BLOCK.len(), EMPTY_FIXED_AND_STORED_BLOCKS.len()];
    let fixed = (0..stored_len)
        .find(|fixed| (padding - fixed * fixed_len).is_multiple_of(stored_len))
        .unwrap();
    let stored = (padding - fixed * fixed_len) / stored_len;
    [
        &stream[..2],
        &EMPTY_FIXED_AND_STORED_BLOCKS.repeat(fixed),
        &EMPTY_STORED_BLOCK.repeat(stored),
        &stream[2..],
    ]
    .concat()
}

fn find_png_chunk(png: &[u8], kind: [u8; 4]) -> Option<Range<usize>> {
    let mut at = PNG_SIGNATURE_BYTES;
    while let Some(header) = png.get(at..at + CHUNK_HEADER_BYTES) {
        let len = u32::from_be_bytes(header[..4].try_into().unwrap()) as usize;
        let end = at + PNG_CHUNK_FRAME_BYTES + len;
        if header[4..] == kind {
            return Some(at..end);
        }
        at = end;
    }
    None
}

// Catches ICC chunks, Extended XMP segments and gain map records past their caps that reach zune-jpeg, which keeps each
// of them ahead of the first scan and behind it, and a cap that refuses a file at it.
#[test]
fn the_metadata_of_a_jpeg_stops_at_its_caps_ahead_of_and_behind_the_scan() {
    let icc = |payload: usize| build_jpeg_segment(JPEG_APP2, &[ICC_HEAD, &[1, 1], &vec![7; payload]].concat());
    let xmp = |payload: usize| {
        let fields = [0; XMP_EXTENSION_FIELDS_BYTES];
        build_jpeg_segment(JPEG_APP1, &[XMP_EXTENSION_HEAD, &fields, &vec![7; payload]].concat())
    };
    let gain_map = |_| build_jpeg_segment(JPEG_APP2, &[GAIN_MAP_HEAD, &[0; GAIN_MAP_VERSION_BYTES]].concat());
    let largest_icc = u16::MAX as usize - 2 - ICC_HEAD.len() - ICC_CHUNK_FIELDS_BYTES;
    let largest_xmp = u16::MAX as usize - 2 - XMP_EXTENSION_HEAD.len() - XMP_EXTENSION_FIELDS_BYTES;
    let build_bytes = |build: &dyn Fn(usize) -> Vec<u8>, total: usize, largest: usize| {
        let full = total / largest;
        let mut segments: Vec<u8> = (0..full).flat_map(|_| build(largest)).collect();
        segments.extend(build(total - full * largest));
        segments
    };
    let build_count = |build: &dyn Fn(usize) -> Vec<u8>, count: usize, payload: usize| {
        (0..count).flat_map(|_| build(payload)).collect::<Vec<u8>>()
    };
    let build = |name: &str, count: usize| match name {
        "ICC chunks" => build_count(&icc, count, 1),
        "ICC bytes" => build_bytes(&icc, count, largest_icc),
        "XMP segments" => build_count(&xmp, count, 0),
        "XMP bytes" => build_bytes(&xmp, count, largest_xmp),
        _ => build_count(&gain_map, count, 0),
    };
    let caps = [
        ("ICC chunks", MAX_JPEG_ICC_CHUNKS),
        ("ICC bytes", MAX_JPEG_ICC_BYTES),
        ("XMP segments", MAX_JPEG_EXTENDED_XMP_SEGMENTS),
        ("XMP bytes", MAX_JPEG_EXTENDED_XMP_BYTES),
        ("gain maps", MAX_JPEG_GAIN_MAPS),
    ];
    let eoi = JPEG.len() - 2;
    for (name, cap) in caps {
        for (count, is_kept) in [(cap, true), (cap + 1, false)] {
            let segments = build(name, count);
            let ahead = with_jpeg_segments(&segments);
            assert_eq!(parse_header(&ahead).is_ok(), is_kept, "{name} {count} ahead");
            let behind = [&JPEG[..eoi], &segments, &JPEG[eoi..]].concat();
            let header = parse_header(&behind).unwrap();
            let decoded = decode_levels(&behind, header, 0);
            assert_eq!(decoded.is_ok(), is_kept, "{name} {count} behind");
        }
    }
}

/// The JPEG of the pattern with a height of 0 in its frame and the height in a DNL ahead of its scan, so only the whole
/// file gives its size.
pub(crate) fn build_dnl_jpeg() -> Vec<u8> {
    let sof = find_jpeg_segment(JPEG, JPEG_SOF0);
    let mut without_height = JPEG.to_vec();
    without_height[sof.start + 5..sof.start + 7].fill(0);
    let scan_at = find_jpeg_marker(JPEG, JPEG_SOS);
    let line_count = build_jpeg_segment(JPEG_DNL, &PATTERN_SIZE[1].to_be_bytes());
    [&without_height[..scan_at], &line_count, &without_height[scan_at..]].concat()
}

pub(crate) fn encode_png(size: [u16; 2], rgba: &[u8]) -> Vec<u8> {
    encode_png_as(size, png::ColorType::Rgba, BitDepth::Eight, rgba, None)
}

// A palette comes with the alpha of each of its colors
fn encode_png_as(
    size: [u16; 2],
    color_type: png::ColorType,
    depth: BitDepth,
    data: &[u8],
    palette: Option<(&[u8], &[u8])>,
) -> Vec<u8> {
    let mut bytes = Vec::new();
    let mut encoder = png::Encoder::new(&mut bytes, size[0].into(), size[1].into());
    encoder.set_color(color_type);
    encoder.set_depth(depth);
    if let Some((colors, alphas)) = palette {
        encoder.set_palette(colors);
        encoder.set_trns(alphas);
    }
    let mut writer = encoder.write_header().unwrap();
    writer.write_image_data(data).unwrap();
    writer.finish().unwrap();
    bytes
}

// The test files and the other forms of the formats, each 6 by 4 pixels, with the WebP files beside the test files, a JPEG
// of halved chroma, a grayscale JPEG, and PNG files in gray, gray with alpha, a palette with tRNS and 16 bits
fn build_forms() -> Vec<DecodedForm> {
    let form = |file: &[u8], color: fn(usize, usize) -> [u8; 3], alphas| DecodedForm {
        file: file.to_vec(),
        color,
        alphas,
    };
    let pattern = |row: usize, _| PATTERN_ROWS[row];
    let gray = |row: usize, _| [GRAY_ROWS[row]; 3];
    let pixels = || (0..PATTERN_ROWS.len()).flat_map(|row| (0..PATTERN_ALPHAS.len()).map(move |column| [row, column]));
    let encode =
        |color_type, depth, data: Vec<u8>, palette| encode_png_as(PATTERN_SIZE, color_type, depth, &data, palette);
    let gray_png = encode(
        png::ColorType::Grayscale,
        BitDepth::Eight,
        pixels().map(|[row, _]| GRAY_ROWS[row]).collect(),
        None,
    );
    let gray_alpha_png = encode(
        png::ColorType::GrayscaleAlpha,
        BitDepth::Eight,
        pixels()
            .flat_map(|[row, column]| [GRAY_ROWS[row], PATTERN_ALPHAS[column]])
            .collect(),
        None,
    );
    let colors: Vec<u8> = pixels().flat_map(|[row, _]| PATTERN_ROWS[row]).collect();
    let alphas: Vec<u8> = pixels().map(|[_, column]| PATTERN_ALPHAS[column]).collect();
    let palette_png = encode(
        png::ColorType::Indexed,
        BitDepth::Eight,
        (0..alphas.len() as u8).collect(),
        Some((&colors, &alphas)),
    );
    let wide_png = encode(
        png::ColorType::Rgba,
        BitDepth::Sixteen,
        (pixels())
            .flat_map(|[row, column]| {
                let [red, green, blue] = PATTERN_ROWS[row];
                [red, green, blue, PATTERN_ALPHAS[column]]
            })
            .flat_map(|channel| (u16::from(channel) * 257).to_be_bytes())
            .collect(),
        None,
    );
    vec![
        form(PNG, pattern, PATTERN_ALPHAS),
        form(JPEG, |row, _| JPEG_ROWS[row], OPAQUE_ALPHAS),
        form(WEBP, pattern, PATTERN_ALPHAS),
        form(LOSSY_WEBP, |row, _| LOSSY_WEBP_ROWS[row], OPAQUE_ALPHAS),
        form(OPAQUE_WEBP, pattern, OPAQUE_ALPHAS),
        form(LOSSY_ALPHA_WEBP, |row, _| LOSSY_ALPHA_WEBP_ROWS[row], PATTERN_ALPHAS),
        form(
            ANIMATED_WEBP,
            |row, column| ANIMATED_WEBP_ROWS[row][usize::from(column >= ANIMATED_SPLIT_COLUMN)],
            PATTERN_ALPHAS,
        ),
        form(SUBSAMPLED_JPEG, |_, _| SUBSAMPLED_COLOR, OPAQUE_ALPHAS),
        form(GRAY_JPEG, gray, OPAQUE_ALPHAS),
        form(&gray_png, gray, OPAQUE_ALPHAS),
        form(&gray_alpha_png, gray, PATTERN_ALPHAS),
        form(&palette_png, pattern, PATTERN_ALPHAS),
        form(&wide_png, pattern, PATTERN_ALPHAS),
    ]
}

fn assert_cap(build: impl Fn(usize) -> Vec<u8>, cap: usize) {
    let at_cap = parse_header(&build(cap)).map(|header| header.size);
    assert_eq!(at_cap, Ok(PATTERN_SIZE), "at {cap}");
    let past_cap = build(cap + 1);
    let parsed = parse_header(&past_cap);
    assert!(
        matches!(parsed, Err(BrokenImage::BadHeader(_))),
        "{parsed:?} past {cap}"
    );
    let read = parse_prefix_size(&past_cap);
    assert!(
        matches!(read, PrefixSize::Refused(BrokenHeader::BadHeader(_))),
        "{read:?} past {cap}"
    );
}

fn build_noise(len: usize) -> Vec<u8> {
    let mut state = 0x9E37_79B9_7F4A_7C15_u64;
    let mut draw = || {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state >> 24) as u8
    };
    iter::repeat_with(&mut draw).take(len).collect()
}

fn divide_by_255(color: u8, alpha: u8) -> u8 {
    ((u32::from(color) * u32::from(alpha) + 127) / 255) as u8
}

pub(crate) fn with_png_size(width: u32, height: u32) -> Vec<u8> {
    let mut png = PNG.to_vec();
    png[16..20].copy_from_slice(&width.to_be_bytes());
    png[20..24].copy_from_slice(&height.to_be_bytes());
    let crc = crc32fast::hash(&png[12..29]);
    png[29..33].copy_from_slice(&crc.to_be_bytes());
    png
}

struct PanicOnDrop;

impl Drop for PanicOnDrop {
    fn drop(&mut self) {
        panic!("{DESTRUCTOR_PANIC_TEXT}");
    }
}
