use std::mem::offset_of;

use bytemuck::Zeroable;
use ed25519_dalek::{Signer, SigningKey};
use sha2::{Digest, Sha256};

use nak_abi::ABI_VERSION;
use nak_abi::nak_file::{
    MIN_FRAME_ARENA_BYTES, NAK_MAGIC, OS_PAGE_BYTES, SIG_DOMAIN, SIGNED_HEADER_BYTES, TLV_TAG_KEY_CHAIN,
    TLV_TAG_SYM_HASH, TLV_TAG_TITLE, parse_nak_envelope, parse_trailing_tlv,
};
use nak_abi::rotation::{MAX_KEY_ROTATIONS, ROTATION_LINK_BYTES, build_rotation_message};
use nak_abi::update::{MAX_UPDATE_MANIFEST_BYTES, ReleaseVersion, UpdateFields, UpdateTarget, encode_update};
use nak_pack::{
    UpdateFile, build_delegation_with_chain, build_endorsement, build_unsigned_update, derive_pubkey,
    sign_update_manifest,
};

use super::*;
use crate::test_support::{
    NOT_AFTER, NOT_BEFORE, NOW, PUBLISHER_KEY, SANS, SERVER_KEY, build_leaf, build_rotated_key, build_rotated_leaf,
};

const IDENTITY_POINT: [u8; 32] = {
    let mut point = [0; 32];
    point[0] = 1;
    point
};
const GROUP_ORDER: [u8; 32] = [
    0xed, 0xd3, 0xf5, 0x5c, 0x1a, 0x63, 0x12, 0x58, 0xd6, 0x9c, 0xf7, 0xa2, 0xde, 0xf9, 0xde, 0x14, 0, 0, 0, 0, 0, 0,
    0, 0, 0, 0, 0, 0, 0, 0, 0, 0x10,
];
const DAILY_KEY: [u8; 32] = [0x31; 32];
const NEXT_DAILY_KEY: [u8; 32] = [0x32; 32];
const COLD_KEY: [u8; 32] = [0x33; 32];
const MAINTAINER_KEY: [u8; 32] = [0x35; 32];
const STOLEN_KEY: [u8; 32] = [0x36; 32];
const UPDATE_TRIPLE: &str = "x86_64-pc-windows-msvc";
/// A zlib stream of one stored block that holds the byte `x`, with its Adler-32.
const ONE_BYTE_ZLIB: [u8; 12] = [0x78, 0x01, 0x01, 0x01, 0x00, 0xFE, 0xFF, b'x', 0x00, 0x79, 0x00, 0x79];
const CHANGELOG_RELEASE: &str = "0.2.0";
const CHANGELOG: &str = "## v0.2.0 (2026-12-08)\n\n### Added\n\n- In-app updates\n\n## v0.1.0 (2026-11-30)\n\n### Added\n\n- First release\n";

#[test]
fn every_single_bit_flip_of_a_signed_delegation_is_refused() {
    for leaf in [build_leaf(), build_rotated_leaf(&build_rotated_key(1))] {
        assert!(verify_delegation(&leaf, NOW).is_ok());
        for bit in 0..leaf.len() * 8 {
            let mut flipped = leaf.clone();
            flipped[bit / 8] ^= 1 << (bit % 8);
            assert!(verify_delegation(&flipped, NOW).is_err(), "bit {bit}");
        }
    }
}

#[test]
fn a_delegation_verifies_from_its_first_second_and_refuses_a_publisher_key_off_the_curve() {
    let leaf = build_leaf();
    let verified = verify_delegation(&leaf, NOW).unwrap();
    let publisher = derive_pubkey(&PUBLISHER_KEY);
    assert_eq!(verified.delegation.publisher_pubkey, publisher);
    assert_eq!(verified.identity, PublisherIdentity::unrotated(publisher));
    assert!(verify_delegation(&leaf, NOT_BEFORE).is_ok());

    let at = leaf
        .windows(publisher.len())
        .position(|window| window == publisher)
        .unwrap();
    let mut off_curve = leaf.clone();
    off_curve[at..at + 32].copy_from_slice(&[[2].as_slice(), &[0; 31]].concat());
    assert_eq!(
        verify_delegation(&off_curve, NOW).err(),
        Some(DelegationCheckError::InvalidPublisherKey)
    );
}

#[test]
fn a_key_chain_of_1_and_of_the_most_links_passes_and_every_broken_chain_fails() {
    let seeds: Vec<[u8; 32]> = (0..MAX_KEY_ROTATIONS as u8 + 2).map(|seed| [0x60 + seed; 32]).collect();
    let key = |index: usize| derive_pubkey(&seeds[index]);
    for links in [1, MAX_KEY_ROTATIONS] {
        let chain = build_chain(&seeds[..=links]);
        let expected = PublisherIdentity {
            genesis: key(0),
            active: key(links),
            chain_len: links as u16,
        };
        assert_eq!(
            verify_publisher_identity(Some(&chain), &key(links)),
            Ok(expected),
            "{links} links"
        );
    }

    let chain = build_chain(&seeds[..3]);
    let mut flipped = chain.clone();
    *flipped.last_mut().unwrap() ^= 1;
    let mut swapped = chain.clone();
    let (first, second) = swapped[32..].split_at_mut(ROTATION_LINK_BYTES);
    first.swap_with_slice(second);
    let after_another_genesis = [&chain[32..64], &chain[32 + ROTATION_LINK_BYTES..]].concat();
    let repeated = build_chain(&[seeds[0], seeds[1], seeds[0]]);
    let too_many_links = build_chain(&seeds);
    let rows = [
        ("a flipped signature byte", flipped, key(2), ChainError::BadSignature),
        (
            "two links in each other's place",
            swapped,
            key(1),
            ChainError::BadSignature,
        ),
        (
            "a link signed for another genesis key",
            after_another_genesis,
            key(2),
            ChainError::BadSignature,
        ),
        ("a key that appears twice", repeated, key(0), ChainError::DuplicateKey),
        (
            "one link past the limit",
            too_many_links,
            key(MAX_KEY_ROTATIONS + 1),
            ChainError::TooManyLinks(MAX_KEY_ROTATIONS + 1),
        ),
        (
            "a chain that ends at another key than the signer",
            build_chain(&seeds[..2]),
            key(2),
            ChainError::ActiveMismatch,
        ),
    ];
    for (name, chain, active, expected) in rows {
        assert_eq!(
            verify_publisher_identity(Some(&chain), &active),
            Err(expected),
            "{name}"
        );
    }
}

#[test]
fn a_leaf_and_an_app_name_the_publisher_of_their_chain_and_refuse_a_chain_that_fails() {
    let key = build_rotated_key(2);
    let chain = key.key_chain().unwrap();
    let mut flipped = chain.to_vec();
    *flipped.last_mut().unwrap() ^= 1;

    let leaf = build_rotated_leaf(&key);
    assert_eq!(verify_delegation(&leaf, NOW).unwrap().identity, key.identity);
    let forged = build_delegation_with_chain(
        &key.seed,
        0x1515,
        NOT_BEFORE,
        NOT_AFTER,
        derive_pubkey(&SERVER_KEY),
        &SANS,
        Some(&flipped),
    )
    .unwrap();
    assert_eq!(
        verify_delegation(&forged, NOW).err(),
        Some(DelegationCheckError::InvalidKeyChain(ChainError::BadSignature))
    );

    for (records, expected) in [
        (build_key_chain_record(chain), Ok(key.identity)),
        (
            build_key_chain_record(&flipped),
            Err(ManifestCheckError::InvalidKeyChain(ChainError::BadSignature)),
        ),
    ] {
        let (header, payload_hash) = build_signed_header(&key.seed, &records);
        let key_chain = parse_trailing_tlv(&records).unwrap().key_chain;
        assert_eq!(
            verify_signed_manifest(&header, &payload_hash, &records, key_chain),
            expected
        );
    }
}

// Catches a delegation of the public key of the viewer that passes because the key is the first of a chain or one between
// two keys that sign today and before
#[test]
fn a_delegation_whose_chain_holds_the_key_of_the_viewer_at_any_place_is_refused() {
    let viewer = *include_bytes!("../../../nak-pack/viewer/viewer.seed");
    let [first, second] = [[0x51; 32], [0x52; 32]];
    for seeds in [
        vec![viewer],
        vec![viewer, first],
        vec![first, viewer, second],
        vec![first, viewer],
    ] {
        let chain = (seeds.len() > 1).then(|| build_chain(&seeds));
        let leaf = build_delegation_with_chain(
            seeds.last().unwrap(),
            0x1515,
            NOT_BEFORE,
            NOT_AFTER,
            derive_pubkey(&SERVER_KEY),
            &SANS,
            chain.as_deref(),
        )
        .unwrap();
        assert_eq!(
            verify_delegation(&leaf, NOW).err(),
            Some(DelegationCheckError::LocalViewerKey)
        );
    }
}

fn build_chain(seeds: &[[u8; 32]]) -> Vec<u8> {
    let genesis = derive_pubkey(&seeds[0]);
    let mut chain = genesis.to_vec();
    for (index, pair) in (1..).zip(seeds.windows(2)) {
        let new_pubkey = derive_pubkey(&pair[1]);
        let message = build_rotation_message(&genesis, index, &new_pubkey);
        chain.extend_from_slice(&new_pubkey);
        chain.extend_from_slice(&SigningKey::from_bytes(&pair[0]).sign(&message).to_bytes());
    }
    chain
}

fn build_key_chain_record(chain: &[u8]) -> Vec<u8> {
    [
        &TLV_TAG_KEY_CHAIN.to_le_bytes()[..],
        &(chain.len() as u32).to_le_bytes(),
        chain,
    ]
    .concat()
}

fn build_signed_header(seed: &[u8; 32], trailing_tlv: &[u8]) -> (NakHeader, [u8; PAYLOAD_HASH_BYTES]) {
    let payload_hash = [0x07; PAYLOAD_HASH_BYTES];
    let mut header = NakHeader::zeroed();
    header.pubkey = derive_pubkey(seed);
    let message = [
        SIG_DOMAIN.as_slice(),
        &bytemuck::bytes_of(&header)[..SIGNED_HEADER_BYTES],
        &payload_hash,
        trailing_tlv,
    ]
    .concat();
    header.signature = SigningKey::from_bytes(seed).sign(&message).to_bytes();
    (header, payload_hash)
}

#[test]
fn the_packager_and_the_client_agree_on_a_signed_image_and_on_each_tampered_part() {
    let image = build_signed_image(&PUBLISHER_KEY, None);
    let header_end = size_of::<NakHeader>();
    let check = |image: &[u8]| {
        let by_packager = nak_pack::verify_image(image).is_ok();
        let by_client = parse_nak_envelope(image).is_ok_and(|envelope| {
            let payload_hash = Sha256::digest(envelope.payload).into();
            verify_signed_manifest(
                &envelope.header,
                &payload_hash,
                envelope.trailing_tlv,
                envelope.key_chain,
            )
            .is_ok()
        });
        assert_eq!(by_packager, by_client);
        by_client
    };
    assert!(check(&image));
    let app_id = 16;
    for (part, at) in [("header", app_id), ("payload", header_end), ("TLV", image.len() - 1)] {
        let mut tampered = image.clone();
        tampered[at] ^= 1;
        assert!(!check(&tampered), "{part}");
    }

    let pubkey = offset_of!(NakHeader, pubkey);
    let signature = offset_of!(NakHeader, signature);
    let mut small_order = image.clone();
    small_order[pubkey..pubkey + 32].copy_from_slice(&IDENTITY_POINT);
    small_order[signature..signature + 64].copy_from_slice(&[IDENTITY_POINT, [0; 32]].concat());
    assert!(!check(&small_order), "small-order publisher key");
    let mut non_canonical = image.clone();
    add_group_order(&mut non_canonical[signature + 32..signature + 64]);
    assert!(!check(&non_canonical), "signature scalar above the group order");

    let seeds = [PUBLISHER_KEY, [0x40; 32]];
    let chain = build_chain(&seeds);
    assert!(
        check(&build_signed_image(&seeds[1], Some(&chain))),
        "an honest rotation"
    );
    let mut forged = chain.clone();
    *forged.last_mut().unwrap() ^= 1;
    assert!(
        !check(&build_signed_image(&seeds[1], Some(&forged))),
        "a forged key chain"
    );
}

fn build_signed_image(seed: &[u8; 32], key_chain: Option<&[u8]>) -> Vec<u8> {
    let signing_key = SigningKey::from_bytes(seed);
    let code = [0x13, 0, 0, 0];
    let mut header = NakHeader {
        magic: NAK_MAGIC,
        abi_version: ABI_VERSION,
        code_size: code.len() as u32,
        stack_size: OS_PAGE_BYTES,
        frame_arena_size: MIN_FRAME_ARENA_BYTES,
        pubkey: signing_key.verifying_key().to_bytes(),
        ..NakHeader::zeroed()
    };
    let mut tlv = Vec::new();
    for (tag, value) in [(TLV_TAG_TITLE, &b"Hello"[..]), (TLV_TAG_SYM_HASH, &[7; SYM_HASH_BYTES])] {
        tlv.extend_from_slice(&tag.to_le_bytes());
        tlv.extend_from_slice(&(value.len() as u32).to_le_bytes());
        tlv.extend_from_slice(value);
    }
    if let Some(chain) = key_chain {
        tlv.extend_from_slice(&build_key_chain_record(chain));
    }
    let mut message = vec![0; SIGNED_PREFIX_BYTES + tlv.len()];
    write_signed_message(&header, &Sha256::digest(code).into(), &tlv, &mut message);
    header.signature = signing_key.sign(&message).to_bytes();
    [bytemuck::bytes_of(&header), &code, &tlv].concat()
}

fn add_group_order(scalar: &mut [u8]) {
    let mut carry = 0;
    for (byte, order) in scalar.iter_mut().zip(GROUP_ORDER) {
        let sum = u16::from(*byte) + u16::from(order) + carry;
        *byte = sum as u8;
        carry = sum >> 8;
    }
}

#[test]
fn a_manifest_that_sign_update_writes_verifies_and_every_single_bit_flip_of_it_is_refused() {
    let compiled = [derive_pubkey(&DAILY_KEY), derive_pubkey(&COLD_KEY)];
    let key_change = build_endorsement(&COLD_KEY, &derive_pubkey(&NEXT_DAILY_KEY), NO_EXPIRATION_SECS);
    let expected_target = UpdateTarget {
        triple: UPDATE_TRIPLE,
        sha256: Sha256::digest(ONE_BYTE_ZLIB).into(),
        inflated_bytes: 1,
        compressed_bytes: ONE_BYTE_ZLIB.len() as u32,
    };
    for manifest in [
        build_update(&DAILY_KEY, None),
        build_update(&NEXT_DAILY_KEY, Some(key_change)),
    ] {
        let update = verify_update_manifest(&manifest, &compiled, &[], Some(NOW)).unwrap();
        assert_eq!(update.version, ReleaseVersion::parse(CHANGELOG_RELEASE).unwrap());
        assert_eq!(update.targets(), [expected_target]);
        for bit in 0..manifest.len() * 8 {
            let mut flipped = manifest.clone();
            flipped[bit / 8] ^= 1 << (bit % 8);
            assert!(
                verify_update_manifest(&flipped, &compiled, &[], Some(NOW)).is_err(),
                "bit {bit}"
            );
        }
    }
}

#[test]
fn the_trust_rules_accept_a_compiled_or_endorsed_signer_and_refuse_revoked_untrusted_and_ended_keys() {
    let key = derive_pubkey;
    let compiled = [key(&DAILY_KEY), key(&COLD_KEY)];
    let key_change = build_update(
        &NEXT_DAILY_KEY,
        Some(build_endorsement(&COLD_KEY, &key(&NEXT_DAILY_KEY), NO_EXPIRATION_SECS)),
    );
    let grant_end = NOW + 1;
    let grant = build_update(
        &MAINTAINER_KEY,
        Some(build_endorsement(&DAILY_KEY, &key(&MAINTAINER_KEY), grant_end)),
    );
    let by_endorsed_key = build_update(
        &STOLEN_KEY,
        Some(build_endorsement(
            &NEXT_DAILY_KEY,
            &key(&STOLEN_KEY),
            NO_EXPIRATION_SECS,
        )),
    );
    let stolen = SigningKey::from_bytes(&STOLEN_KEY);
    let reused_endorsement = build_raw_update(
        key(&STOLEN_KEY),
        Some(build_endorsement(&COLD_KEY, &key(&NEXT_DAILY_KEY), NO_EXPIRATION_SECS)),
        |message| stolen.sign(message).to_bytes(),
    );
    let daily_after_key_change = build_update(
        &DAILY_KEY,
        Some(build_endorsement(&COLD_KEY, &key(&DAILY_KEY), NO_EXPIRATION_SECS)),
    );
    let forged_after_end = build_raw_update(
        key(&MAINTAINER_KEY),
        Some(build_endorsement(&DAILY_KEY, &key(&MAINTAINER_KEY), NOW - 1)),
        |_| [0; 64],
    );
    let daily = build_update(&DAILY_KEY, None);
    let after_its_signature = [daily.as_slice(), &[0]].concat();
    let rows = [
        ("a compiled signer without a clock", daily.clone(), vec![], None, Ok(())),
        (
            "a signer outside the list",
            build_update(&NEXT_DAILY_KEY, None),
            vec![],
            Some(NOW),
            Err(UpdateCheckError::UnknownSigner),
        ),
        (
            "a key change without an end and without a clock",
            key_change.clone(),
            vec![],
            None,
            Ok(()),
        ),
        (
            "a key change on a client that revokes the new key",
            key_change.clone(),
            vec![key(&NEXT_DAILY_KEY)],
            None,
            Err(UpdateCheckError::RevokedSigner),
        ),
        (
            "a key change on a client that revokes its endorser",
            key_change,
            vec![key(&COLD_KEY)],
            None,
            Err(UpdateCheckError::RevokedEndorser),
        ),
        (
            "a compiled signer that keeps the endorsement of a revoked key",
            daily_after_key_change,
            vec![key(&COLD_KEY)],
            Some(NOW),
            Ok(()),
        ),
        (
            "a compiled signer that is revoked too",
            daily,
            vec![key(&DAILY_KEY)],
            Some(NOW),
            Err(UpdateCheckError::RevokedSigner),
        ),
        ("a grant before its end", grant.clone(), vec![], Some(NOW), Ok(())),
        (
            "a grant at its end",
            grant.clone(),
            vec![],
            Some(grant_end),
            Err(UpdateCheckError::EndorsementExpired { not_after: grant_end }),
        ),
        (
            "a grant without a clock",
            grant,
            vec![],
            None,
            Err(UpdateCheckError::ClockUnreadable { not_after: grant_end }),
        ),
        (
            "an ended grant on a manifest its key did not sign",
            forged_after_end.clone(),
            vec![],
            Some(NOW),
            Err(UpdateCheckError::BadSignature),
        ),
        (
            "a grant on a manifest its key did not sign, without a clock",
            forged_after_end,
            vec![],
            None,
            Err(UpdateCheckError::BadSignature),
        ),
        (
            "an endorsement by an endorsed key",
            by_endorsed_key,
            vec![],
            Some(NOW),
            Err(UpdateCheckError::UntrustedEndorser),
        ),
        (
            "the endorsement of another key",
            reused_endorsement,
            vec![],
            Some(NOW),
            Err(UpdateCheckError::BadEndorsement),
        ),
        (
            "a byte after the signature",
            after_its_signature,
            vec![],
            Some(NOW),
            Err(UpdateCheckError::Malformed(UpdateError::TrailingBytes(1))),
        ),
    ];
    for (name, manifest, revoked, now, expected) in rows {
        assert_eq!(
            verify_update_manifest(&manifest, &compiled, &revoked, now).map(|_| ()),
            expected,
            "{name}"
        );
    }
}

#[test]
fn a_small_order_key_is_refused_as_the_signer_and_as_the_endorser() {
    let compiled = [IDENTITY_POINT];
    let mut small_order_signature = [0; 64];
    small_order_signature[..32].copy_from_slice(&IDENTITY_POINT);
    let small_order_endorsement = UpdateEndorsement {
        endorser: IDENTITY_POINT,
        not_after: NO_EXPIRATION_SECS,
        signature: small_order_signature,
    };
    let stolen = SigningKey::from_bytes(&STOLEN_KEY);
    let rows = [
        (
            "a small-order signer on the compiled list",
            build_raw_update(IDENTITY_POINT, None, |_| small_order_signature),
            UpdateCheckError::BadSignature,
        ),
        (
            "a signer endorsed by a small-order key on the compiled list",
            build_raw_update(derive_pubkey(&STOLEN_KEY), Some(small_order_endorsement), |message| {
                stolen.sign(message).to_bytes()
            }),
            UpdateCheckError::BadEndorsement,
        ),
    ];
    for (name, manifest, expected) in rows {
        assert_eq!(
            verify_update_manifest(&manifest, &compiled, &[], Some(NOW)).map(|_| ()),
            Err(expected),
            "{name}"
        );
    }
}

// Catches the end of an endorsement shown as a count of seconds on the updates page
#[test]
fn the_end_of_an_endorsement_reads_as_a_date_in_utc() {
    let not_after = 1_795_741_140;
    for error in [
        UpdateCheckError::EndorsementExpired { not_after },
        UpdateCheckError::ClockUnreadable { not_after },
    ] {
        let text = error.to_string();
        assert!(text.contains(" 2026-11-27"), "{text}");
        assert!(!text.contains(&not_after.to_string()), "{text}");
    }
}

fn build_update(seed: &[u8; 32], endorsement: Option<UpdateEndorsement>) -> Vec<u8> {
    let file = UpdateFile {
        triple: UPDATE_TRIPLE,
        zlib: &ONE_BYTE_ZLIB,
    };
    let version = ReleaseVersion::parse(CHANGELOG_RELEASE).unwrap();
    let unsigned = build_unsigned_update(version, &[file], CHANGELOG, endorsement, Some(NOW)).unwrap();
    sign_update_manifest(&unsigned, seed).unwrap()
}

/// Encodes a manifest that `sign_update_manifest` refuses to write, with any signer, endorsement and signature.
fn build_raw_update(
    signer: [u8; 32],
    endorsement: Option<UpdateEndorsement>,
    sign: impl FnOnce(&[u8]) -> [u8; 64],
) -> Vec<u8> {
    let honest = build_update(&DAILY_KEY, None);
    let parsed = parse_update(&honest).unwrap();
    let fields = UpdateFields {
        version: parsed.version,
        targets: parsed.targets(),
        changelog_zlib: parsed.changelog_zlib,
        endorsement,
        signer,
    };
    let mut manifest = vec![0; MAX_UPDATE_MANIFEST_BYTES];
    let signed_len = encode_update(&fields, &mut manifest).unwrap();
    manifest.truncate(signed_len);
    let signature = sign(&[UPDATE_DOMAIN, &manifest].concat());
    manifest.extend_from_slice(&signature);
    manifest
}
