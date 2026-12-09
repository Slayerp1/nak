extern crate std;

use std::format;
use std::string::String;
use std::vec;
use std::vec::Vec;

use super::*;

const SIGNER: [u8; 32] = [0xA1; 32];
const SIGNATURE: [u8; 64] = [0xC3; 64];
const VERSION: ReleaseVersion = ReleaseVersion {
    major: 1,
    minor: 20,
    patch: 300,
};
const CHANGELOG_ZLIB: &[u8] = b"\x78\x9c compressed changelog";
const ENDORSEMENT: UpdateEndorsement = UpdateEndorsement {
    endorser: [0xB2; 32],
    not_after: NO_EXPIRATION_SECS,
    signature: [0xD4; 64],
};
const TRIPLE_AT: usize = UPDATE_MAGIC.len() + 2 + 3 * 2 + 1 + 1;
const RELEASE: &str = "## v0.1.0 (2026-12-08)";

#[test]
fn a_manifest_reads_back_every_field_and_matches_an_independent_encoding() {
    let longest_triple = "a".repeat(MAX_TARGET_TRIPLE_BYTES);
    let triples: Vec<String> = (0..MAX_UPDATE_TARGETS)
        .map(|index| match index {
            0 => String::from("x86_64-pc-windows-msvc"),
            _ if index == MAX_UPDATE_TARGETS - 1 => longest_triple.clone(),
            _ => format!("t{index}.a_B-c"),
        })
        .collect();
    for target_count in [1, MAX_UPDATE_TARGETS] {
        for endorsement in [None, Some(ENDORSEMENT)] {
            let targets: Vec<UpdateTarget<'_>> = triples[..target_count]
                .iter()
                .enumerate()
                .map(|(index, triple)| match index {
                    0 => build_target(triple, MAX_UPDATE_FILE_BYTES, 1),
                    _ => build_target(triple, 1000 + index as u32, 500 + index as u32),
                })
                .collect();
            let fields = UpdateFields {
                version: VERSION,
                targets: &targets,
                changelog_zlib: CHANGELOG_ZLIB,
                endorsement,
                signer: SIGNER,
            };
            let (manifest, signed_len) = encode_signed(&fields).unwrap();
            assert_eq!(manifest, build_manifest_by_hand(&targets, CHANGELOG_ZLIB, endorsement));
            let parsed = parse_update(&manifest).unwrap();
            assert_eq!((parsed.version, parsed.targets()), (VERSION, targets.as_slice()));
            assert_eq!(
                (parsed.changelog_zlib, parsed.endorsement),
                (CHANGELOG_ZLIB, endorsement)
            );
            assert_eq!((parsed.signer, parsed.signature), (SIGNER, SIGNATURE));
            assert_eq!(parsed.signed_bytes, &manifest[..signed_len]);
            for target in &targets {
                assert_eq!(parsed.find_target(target.triple), Some(target));
            }
            assert_eq!(parsed.find_target("riscv32im-unknown-none-elf"), None);
        }
    }
}

#[test]
fn the_encoder_refuses_a_buffer_one_byte_short_of_the_signature() {
    let targets = two_targets();
    let fields = fields_of(&targets);
    let manifest_len = build_manifest_by_hand(&targets, CHANGELOG_ZLIB, None).len();
    let mut out = vec![0; manifest_len];
    assert_eq!(
        encode_update(&fields, &mut out[..manifest_len - 1]),
        Err(UpdateError::BufferTooSmall)
    );
    assert_eq!(encode_update(&fields, &mut out), Ok(manifest_len - 64));
}

#[test]
fn every_cut_of_a_manifest_fails_and_bytes_after_the_signature_fail() {
    let manifest = build_manifest_by_hand(&two_targets(), CHANGELOG_ZLIB, Some(ENDORSEMENT));
    assert!(parse_update(&manifest).is_ok());
    for cut in 0..manifest.len() {
        assert_eq!(
            parse_update(&manifest[..cut]),
            Err(UpdateError::Truncated),
            "cut at {cut}"
        );
    }
    for extra in [1, 64] {
        let mut longer = manifest.clone();
        longer.extend(vec![0; extra]);
        assert_eq!(parse_update(&longer), Err(UpdateError::TrailingBytes(extra)));
    }
}

#[test]
fn a_manifest_past_64_kib_fails_and_one_of_64_kib_parses() {
    let targets = two_targets();
    let base_len = build_manifest_by_hand(&targets, &[], None).len();
    for (manifest_len, is_accepted) in [
        (MAX_UPDATE_MANIFEST_BYTES, true),
        (MAX_UPDATE_MANIFEST_BYTES + 1, false),
    ] {
        let changelog = vec![0x5A; manifest_len - base_len];
        let manifest = build_manifest_by_hand(&targets, &changelog, None);
        let fields = UpdateFields {
            changelog_zlib: &changelog,
            ..fields_of(&targets)
        };
        if is_accepted {
            assert_eq!(parse_update(&manifest).unwrap().changelog_zlib, changelog.as_slice());
            assert_eq!(encode_signed(&fields).unwrap().0, manifest);
        } else {
            assert_eq!(parse_update(&manifest), Err(UpdateError::TooLong(manifest_len)));
            assert_eq!(encode_signed(&fields), Err(UpdateError::TooLong(manifest_len)));
        }
    }
}

#[test]
fn a_file_size_of_zero_or_past_64_mib_fails_in_the_parse_and_the_encoder() {
    let past_limit = MAX_UPDATE_FILE_BYTES + 1;
    for (inflated_bytes, compressed_bytes, refused) in [
        (0, 1, 0),
        (1, 0, 0),
        (past_limit, 1, past_limit),
        (1, past_limit, past_limit),
    ] {
        let targets = [build_target(
            "x86_64-unknown-linux-gnu",
            inflated_bytes,
            compressed_bytes,
        )];
        let expected = UpdateError::FileSize(refused);
        assert_eq!(
            parse_update(&build_manifest_by_hand(&targets, CHANGELOG_ZLIB, None)),
            Err(expected)
        );
        assert_eq!(encode_signed(&fields_of(&targets)), Err(expected));
    }
}

#[test]
fn a_target_count_of_0_or_17_fails_in_the_parse_and_the_encoder() {
    let triples: Vec<String> = (0..=MAX_UPDATE_TARGETS).map(|index| format!("t{index}")).collect();
    for count in [0, MAX_UPDATE_TARGETS + 1] {
        let targets: Vec<UpdateTarget<'_>> = triples[..count]
            .iter()
            .map(|triple| build_target(triple, 2, 1))
            .collect();
        let expected = UpdateError::TargetCount(count);
        assert_eq!(
            parse_update(&build_manifest_by_hand(&targets, CHANGELOG_ZLIB, None)),
            Err(expected)
        );
        assert_eq!(encode_signed(&fields_of(&targets)), Err(expected));
    }
}

#[test]
fn a_triple_of_0_or_65_bytes_or_outside_its_characters_fails_and_so_does_a_repeated_one() {
    let too_long = "a".repeat(MAX_TARGET_TRIPLE_BYTES + 1);
    let refused = [
        "",
        too_long.as_str(),
        "x86_64/../evil",
        "x86_64 linux",
        "x86_64-\u{e9}",
        "x86_64\0",
        ".",
        "..",
        ".x86_64",
        "x86_64.",
        "x86_64..linux",
    ];
    for triple in refused {
        let targets = [build_target(triple, 2, 1)];
        let manifest = build_manifest_by_hand(&targets, CHANGELOG_ZLIB, None);
        assert_eq!(parse_update(&manifest), Err(UpdateError::BadTriple), "{triple:?}");
        assert_eq!(encode_signed(&fields_of(&targets)), Err(UpdateError::BadTriple));
    }
    assert!(encode_signed(&fields_of(&[build_target("x86_64-unknown-freebsd13.2", 2, 1)])).is_ok());
    let mut manifest = build_manifest_by_hand(&[build_target("x86_64", 2, 1)], CHANGELOG_ZLIB, None);
    manifest[TRIPLE_AT] = 0xFF;
    assert_eq!(parse_update(&manifest), Err(UpdateError::BadTriple));
    let mut repeated = two_targets();
    repeated[1].triple = repeated[0].triple;
    let manifest = build_manifest_by_hand(&repeated, CHANGELOG_ZLIB, None);
    assert_eq!(parse_update(&manifest), Err(UpdateError::DuplicateTarget));
    assert_eq!(encode_signed(&fields_of(&repeated)), Err(UpdateError::DuplicateTarget));
}

#[test]
fn a_header_an_endorsement_mark_or_a_not_after_outside_format_1_fails() {
    let manifest = build_manifest_by_hand(&two_targets(), CHANGELOG_ZLIB, None);
    let mark_at = manifest.len() - 64 - 32 - 1;
    for (at, value, expected) in [
        (0, b'X', UpdateError::BadHeader),
        (4, 2, UpdateError::BadHeader),
        (mark_at, 2, UpdateError::BadEndorsementMark(2)),
    ] {
        let mut changed = manifest.clone();
        changed[at] = value;
        assert_eq!(parse_update(&changed), Err(expected));
    }
    let late = UpdateEndorsement {
        not_after: NO_EXPIRATION_SECS + 1,
        ..ENDORSEMENT
    };
    let expected = UpdateError::NotAfterOutOfRange(NO_EXPIRATION_SECS + 1);
    let targets = two_targets();
    let manifest = build_manifest_by_hand(&targets, CHANGELOG_ZLIB, Some(late));
    assert_eq!(parse_update(&manifest), Err(expected));
    let fields = UpdateFields {
        endorsement: Some(late),
        ..fields_of(&targets)
    };
    assert_eq!(encode_signed(&fields), Err(expected));
}

#[test]
fn the_signed_messages_are_their_literal_domains_followed_by_their_fields() {
    let signed_bytes = b"every byte before the signature";
    let expected = [b"nak-update-v1\0".as_slice(), signed_bytes].concat();
    let mut out = vec![0; expected.len()];
    assert_eq!(
        write_update_message(signed_bytes, &mut out[..expected.len() - 1]),
        Err(UpdateError::BufferTooSmall)
    );
    assert_eq!(write_update_message(signed_bytes, &mut out), Ok(expected.len()));
    assert_eq!(out, expected);
    let endorser = [0x11; 32];
    let not_after: u64 = 0x0102_0304_0506_0708;
    let expected = [
        b"nak-update-key-v1\0".as_slice(),
        &endorser,
        &SIGNER,
        &not_after.to_le_bytes(),
    ]
    .concat();
    assert_eq!(
        build_endorsement_message(&endorser, &SIGNER, not_after).as_slice(),
        expected
    );
}

#[test]
fn every_kind_of_changelog_line_parses() {
    let version = |major, minor, patch| ReleaseVersion { major, minor, patch };
    let lines = [
        ("", ChangelogLine::Blank),
        (
            "## v0.1.0 (2026-12-08)",
            ChangelogLine::Release {
                version: version(0, 1, 0),
                date: "2026-12-08",
            },
        ),
        (
            "## v65535.10.0 (2028-02-29)",
            ChangelogLine::Release {
                version: version(65535, 10, 0),
                date: "2028-02-29",
            },
        ),
        ("### Fixed", ChangelogLine::Section("Fixed")),
        (
            "- A `nak://` link opens in a new tab",
            ChangelogLine::Item("A `nak://` link opens in a new tab"),
        ),
        (
            "- \u{3b1}\u{3bb}\u{3bb}\u{3b1}\u{3b3}\u{3ae}",
            ChangelogLine::Item("\u{3b1}\u{3bb}\u{3bb}\u{3b1}\u{3b3}\u{3ae}"),
        ),
    ];
    for (line, expected) in lines {
        assert_eq!(parse_changelog_line(line), Some(expected), "{line:?}");
    }
}

#[test]
fn a_line_outside_the_changelog_grammar_fails() {
    let lines = [
        " ",
        "text",
        "# Changelog",
        "#### Deep",
        "## 0.1.0 (2026-12-08)",
        "## v0.1 (2026-12-08)",
        "## v0.1.0.1 (2026-12-08)",
        "## v01.0.0 (2026-12-08)",
        "## v65536.0.0 (2026-12-08)",
        "## v+1.0.0 (2026-12-08)",
        "## v0.1.0 (2026-13-01)",
        "## v0.1.0 (2026-02-29)",
        "## v0.1.0 (2026-04-31)",
        "## v0.1.0 (2026-12-00)",
        "## v0.1.0 (2026-1-08)",
        "## v0.1.0 (2026-12-08) ",
        "## v0.1.0 2026-12-08",
        "### ",
        "###Fixed",
        "### Fixed ",
        "- ",
        "-item",
        "-  item",
        "* item",
        "- tab\there",
        "- carriage return\r",
        "- right to left \u{202E}txt.exe",
        "- isolate \u{2067}a\u{2069}",
        "### mark\u{200F}",
        "- arabic letter mark \u{061C}x",
    ];
    for line in lines {
        assert_eq!(parse_changelog_line(line), None, "{line:?}");
    }
}

#[test]
fn a_changelog_returns_its_first_release_and_refuses_a_line_out_of_place() {
    let text = "## v0.10.0 (2027-01-10)\n\n### Added\n- One\n- Two\n\n## v0.9.0 (2026-12-08)\n### Fixed\n- Three\n";
    let first = ReleaseVersion {
        major: 0,
        minor: 10,
        patch: 0,
    };
    assert_eq!(validate_changelog(text), Ok(first));
    assert_eq!(validate_changelog(&text.replace('\n', "\r\n")), Ok(first));
    let refused = [
        ("", ChangelogError::NoRelease),
        ("\n\n", ChangelogError::NoRelease),
        (
            "### Added\n## v0.1.0 (2026-12-08)",
            ChangelogError::SectionOutsideRelease(1),
        ),
        ("## v0.1.0 (2026-12-08)\n- One", ChangelogError::ItemOutsideSection(2)),
        (
            "## v0.2.0 (2027-01-10)\n### Added\n- One\n## v0.1.0 (2026-12-08)\n- Two",
            ChangelogError::ItemOutsideSection(5),
        ),
        (
            "## v0.1.0 (2026-12-09)\n### Added\n- One\n## v0.1.0 (2026-12-08)\n### Added\n- Two",
            ChangelogError::VersionNotDescending(4),
        ),
        (
            "## v0.9.0 (2026-12-08)\n### Added\n- One\n\n## v0.10.0 (2027-01-10)\n### Added\n- Two",
            ChangelogError::VersionNotDescending(5),
        ),
        (
            "## v0.1.0 (2026-12-08)\n### Added\n- One\nOne more",
            ChangelogError::BadLine(4),
        ),
        ("## v0.1.0 (2026-12-08)\n\n", ChangelogError::HeadingWithoutItem(1)),
        (
            "## v0.2.0 (2027-01-10)\n## v0.1.0 (2026-12-08)\n### Added\n- One",
            ChangelogError::HeadingWithoutItem(1),
        ),
        (
            "## v0.1.0 (2026-12-08)\n### Added\n### Fixed\n- One",
            ChangelogError::HeadingWithoutItem(2),
        ),
        (
            "## v0.2.0 (2027-01-10)\n### Added\n- One\n### Fixed\n## v0.1.0 (2026-12-08)\n### Added\n- Two",
            ChangelogError::HeadingWithoutItem(4),
        ),
        (
            "## v0.1.0 (2026-12-08)\n### Added\n- One\n### Fixed\n",
            ChangelogError::HeadingWithoutItem(4),
        ),
    ];
    for (text, expected) in refused {
        assert_eq!(validate_changelog(text), Err(expected), "{text:?}");
    }
}

#[test]
fn a_changelog_past_1_mib_fails_and_one_of_1_mib_passes() {
    let frame_len = format!("{RELEASE}\n### Added\n- \n").len();
    for (text_len, is_accepted) in [(MAX_CHANGELOG_BYTES, true), (MAX_CHANGELOG_BYTES + 1, false)] {
        let item = "x".repeat(text_len - frame_len);
        let text = format!("{RELEASE}\n### Added\n- {item}\n");
        assert_eq!(text.len(), text_len);
        let expected = match is_accepted {
            true => Ok(ReleaseVersion {
                major: 0,
                minor: 1,
                patch: 0,
            }),
            false => Err(ChangelogError::TooLong(text_len)),
        };
        assert_eq!(validate_changelog(&text), expected);
    }
}

fn build_target(triple: &str, inflated_bytes: u32, compressed_bytes: u32) -> UpdateTarget<'_> {
    let sha_byte = triple
        .bytes()
        .fold(0_u8, |hash, byte| hash.wrapping_mul(31).wrapping_add(byte));
    UpdateTarget {
        triple,
        sha256: [sha_byte; 32],
        inflated_bytes,
        compressed_bytes,
    }
}

fn two_targets() -> Vec<UpdateTarget<'static>> {
    vec![
        build_target("x86_64-pc-windows-msvc", 8_370_000, 4_480_000),
        build_target("x86_64-unknown-linux-gnu", 9_000_000, 4_700_000),
    ]
}

fn fields_of<'a>(targets: &'a [UpdateTarget<'a>]) -> UpdateFields<'a> {
    UpdateFields {
        version: VERSION,
        targets,
        changelog_zlib: CHANGELOG_ZLIB,
        endorsement: None,
        signer: SIGNER,
    }
}

fn encode_signed(fields: &UpdateFields<'_>) -> Result<(Vec<u8>, usize), UpdateError> {
    let mut out = vec![0; MAX_UPDATE_MANIFEST_BYTES + 1];
    let signed_len = encode_update(fields, &mut out)?;
    let manifest_len = signed_len + 64;
    out[signed_len..manifest_len].copy_from_slice(&SIGNATURE);
    out.truncate(manifest_len);
    Ok((out, signed_len))
}

fn build_manifest_by_hand(
    targets: &[UpdateTarget<'_>],
    changelog: &[u8],
    endorsement: Option<UpdateEndorsement>,
) -> Vec<u8> {
    let mut bytes = b"NAKU\x01\x00".to_vec();
    for number in [VERSION.major, VERSION.minor, VERSION.patch] {
        bytes.extend(number.to_le_bytes());
    }
    bytes.push(targets.len() as u8);
    for target in targets {
        bytes.push(target.triple.len() as u8);
        bytes.extend(target.triple.as_bytes());
        bytes.extend(target.sha256);
        bytes.extend(target.inflated_bytes.to_le_bytes());
        bytes.extend(target.compressed_bytes.to_le_bytes());
    }
    bytes.extend((changelog.len() as u32).to_le_bytes());
    bytes.extend(changelog);
    match endorsement {
        Some(endorsement) => {
            bytes.push(1);
            bytes.extend(endorsement.endorser);
            bytes.extend(endorsement.not_after.to_le_bytes());
            bytes.extend(endorsement.signature);
        }
        None => bytes.push(0),
    }
    bytes.extend(SIGNER);
    bytes.extend(SIGNATURE);
    bytes
}
