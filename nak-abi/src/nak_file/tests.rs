extern crate std;

use std::borrow::ToOwned;
use std::format;

use super::*;

const PC: u32 = 0x1010;

#[test]
fn metadata_refuses_ignorable_characters_and_keeps_the_ones_emoji_and_scripts_need() {
    let refused = [
        '\u{00AD}',
        '\u{115F}',
        '\u{1160}',
        '\u{17B4}',
        '\u{180E}',
        '\u{200B}',
        '\u{2060}',
        '\u{2065}',
        '\u{206F}',
        '\u{3164}',
        '\u{FEFF}',
        '\u{FFA0}',
        '\u{FFF0}',
        '\u{FFFB}',
        '\u{1BCA0}',
        '\u{1D17A}',
        '\u{E0001}',
        '\u{E0080}',
        '\u{E01F0}',
    ];
    for ch in refused {
        let text = format!("a{ch}b");
        assert_eq!(
            validate_metadata_str(text.as_bytes(), MAX_TITLE_BYTES),
            Err(MetadataTextError::ForbiddenChar(ch)),
            "U+{:04X}",
            u32::from(ch)
        );
    }
    let kept = [
        "\u{1F469}\u{200D}\u{1F4BB}",
        "\u{2764}\u{FE0F}",
        "e\u{034F}\u{0301}",
        "\u{1820}\u{180B}",
        "\u{8FBB}\u{E0100}",
        "\u{0645}\u{06CC}\u{200C}\u{062E}\u{0648}\u{0627}\u{0647}\u{0645}",
        "\u{1F3F4}\u{E0067}\u{E0062}\u{E0065}\u{E006E}\u{E0067}\u{E007F}",
    ];
    for text in kept {
        assert_eq!(validate_metadata_str(text.as_bytes(), MAX_TITLE_BYTES), Ok(text));
    }
}

#[test]
fn only_a_printable_name_of_the_innermost_function_over_each_pc_is_found() {
    let find_all = |table: &str, pcs: &[u32]| {
        let mut found = [None; 3];
        find_symbols(table.as_bytes(), pcs, &mut found[..pcs.len()]);
        found.map(|found| found.map(|found| (found.name.to_owned(), found.offset)))
    };
    let find = |lines: &[&str]| {
        let mut table = lines.join("\n");
        table.push('\n');
        find_all(&table, &[PC])[0].clone()
    };
    let nested = ["00001000 64 outer", "00001008 16 inner", "00001010 0 empty"];
    assert_eq!(find(&nested), Some(("inner".to_owned(), 8)));
    assert_eq!(
        find_all(&nested.join("\n"), &[PC, 0x1004, 0x2000]),
        [Some(("inner".to_owned(), 8)), Some(("outer".to_owned(), 4)), None]
    );
    let crlf = nested.join("\r\n");
    assert_eq!(find_all(&crlf, &[PC])[0], Some(("inner".to_owned(), 8)));
    let trait_method = "<app::Card as app::Widget>::draw";
    assert_eq!(
        find(&[&format!("00001000 64 {trait_method}")]),
        Some((trait_method.to_owned(), 16))
    );
    assert_eq!(find(&["00001000 64 out\u{1b}[31mer"]), None);
    assert_eq!(find(&["00001000 64 out\u{202e}er"]), None);
    assert_eq!(find(&["00001000 64 out\ter"]), None);
    assert_eq!(find(&["00001000 64 out  er"]), None);
    assert_eq!(find(&["00001000 64  outer"]), None);
    assert_eq!(find(&["00001000 64 outer "]), None);
    assert_eq!(find(&["00002000 16 elsewhere"]), None);
}

#[test]
fn a_short_file_without_the_magic_is_no_image_and_one_with_it_is_cut_short() {
    let mut short_image = NAK_MAGIC.to_vec();
    short_image.extend_from_slice(b"rest");
    let rows: [(&[u8], EnvelopeError); 5] = [
        (b"", EnvelopeError::TooShort { len: 0 }),
        (b"hi\n", EnvelopeError::Header(HeaderError::BadMagic)),
        (&NAK_MAGIC[..3], EnvelopeError::TooShort { len: 3 }),
        (
            b"a short text file of a few words",
            EnvelopeError::Header(HeaderError::BadMagic),
        ),
        (&short_image, EnvelopeError::TooShort { len: 8 }),
    ];
    for (bytes, expected) in rows {
        assert_eq!(parse_nak_envelope(bytes).err(), Some(expected), "{bytes:?}");
    }
}

// Catches a record of another length taken as a record, an index of 0 bytes that a Host would fetch, and a record whose
// count of the records differs from them, which would cut the image of a one-file app in the wrong place. A tag of
// the same range after it is skipped, as a Host of an earlier version skips this one.
#[test]
fn an_asset_index_record_parses_only_at_its_length_with_an_index_and_the_bytes_of_every_record() {
    let build_records = |value: &[u8]| {
        let mut records = TLV_TAG_ASSET_INDEX.to_le_bytes().to_vec();
        records.extend_from_slice(&(value.len() as u32).to_le_bytes());
        records.extend_from_slice(value);
        records.extend_from_slice(&(!TLV_CRITICAL_BIT).to_le_bytes());
        records.extend_from_slice(&0u32.to_le_bytes());
        records
    };
    let tlv_bytes = 2 * TLV_HEADER_BYTES + ASSET_INDEX_RECORD_BYTES;
    let record = AssetIndexRecord {
        tlv_total_bytes: tlv_bytes as u32,
        index_bytes: 120,
        assets_total_bytes: 5 << 32,
        index_sha256: [9; 32],
    };
    let records = build_records(bytemuck::bytes_of(&record));
    assert_eq!(parse_trailing_tlv(&records).unwrap().asset_index, Some(record));
    let rows = [
        (
            build_records(&bytemuck::bytes_of(&record)[..ASSET_INDEX_RECORD_BYTES - 1]),
            EnvelopeError::InvalidAssetIndexSize(ASSET_INDEX_RECORD_BYTES - 1),
        ),
        (
            build_records(bytemuck::bytes_of(&AssetIndexRecord {
                index_bytes: 0,
                ..record
            })),
            EnvelopeError::InvalidAssetIndexBytes(0),
        ),
        (
            build_records(bytemuck::bytes_of(&AssetIndexRecord {
                index_bytes: MIN_ASSET_INDEX_BYTES - 1,
                ..record
            })),
            EnvelopeError::InvalidAssetIndexBytes(MIN_ASSET_INDEX_BYTES - 1),
        ),
        (
            build_records(bytemuck::bytes_of(&AssetIndexRecord {
                index_bytes: MAX_ASSET_INDEX_BYTES + 1,
                ..record
            })),
            EnvelopeError::InvalidAssetIndexBytes(MAX_ASSET_INDEX_BYTES + 1),
        ),
        (
            build_records(bytemuck::bytes_of(&AssetIndexRecord {
                tlv_total_bytes: tlv_bytes as u32 + 1,
                ..record
            })),
            EnvelopeError::AssetIndexTlvBytes {
                declared: tlv_bytes as u32 + 1,
                actual: tlv_bytes,
            },
        ),
    ];
    for (records, expected) in rows {
        assert_eq!(parse_trailing_tlv(&records).err(), Some(expected));
    }
}

#[test]
fn the_record_of_app_mode_parses_only_empty_and_its_absence_leaves_the_preference_off() {
    let build_records = |value: &[u8]| {
        let mut records = TLV_TAG_PREFERS_APP_MODE.to_le_bytes().to_vec();
        records.extend_from_slice(&(value.len() as u32).to_le_bytes());
        records.extend_from_slice(value);
        records
    };
    assert!(parse_trailing_tlv(&build_records(&[])).unwrap().prefers_app_mode);
    assert!(!parse_trailing_tlv(&[]).unwrap().prefers_app_mode);
    assert_eq!(
        parse_trailing_tlv(&build_records(&[1])).err(),
        Some(EnvelopeError::PrefersAppModeValue)
    );
    assert_eq!(TLV_TAG_PREFERS_APP_MODE & TLV_CRITICAL_BIT, 0);
    assert_eq!(
        NakManifestSection::new([0; 16]).prefers_app_mode(true).flags,
        MANIFEST_PREFERS_APP_MODE
    );
}

#[test]
fn the_app_id_of_a_name_is_its_fnv1a_128_hash_in_little_endian_bytes() {
    assert_eq!(calculate_app_id(""), FNV128_OFFSET_BASIS.to_le_bytes());
    assert_eq!(
        calculate_app_id("a"),
        0xd228_cb69_6f1a_8caf_7891_2b70_4e4a_8964_u128.to_le_bytes()
    );
}
