use bytemuck::Zeroable;
use ed25519_dalek::{Signer, SigningKey};

use nak_abi::nak_file::{TLV_TAG_KEY_CHAIN, parse_trailing_tlv};
use nak_abi::rotation::{MAX_KEY_ROTATIONS, ROTATION_LINK_SIZE, format_rotation_message};
use nak_pack::{build_delegation_with_chain, derive_pubkey};

use super::*;
use crate::test_support::{
    NOT_AFTER, NOT_BEFORE, NOW, PUBLISHER_KEY, SANS, SERVER_KEY, build_leaf, build_rotated_key,
    build_rotated_leaf,
};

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
    let seeds: Vec<[u8; 32]> = (0..MAX_KEY_ROTATIONS as u8 + 2)
        .map(|seed| [0x60 + seed; 32])
        .collect();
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
    let (first, second) = swapped[32..].split_at_mut(ROTATION_LINK_SIZE);
    first.swap_with_slice(second);
    let after_another_genesis = [&chain[32..64], &chain[32 + ROTATION_LINK_SIZE..]].concat();
    let repeated = build_chain(&[seeds[0], seeds[1], seeds[0]]);
    let too_many_links = build_chain(&seeds);
    let rows = [
        (
            "a flipped signature byte",
            flipped,
            key(2),
            ChainError::BadSignature,
        ),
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
        (
            "a key that appears twice",
            repeated,
            key(0),
            ChainError::DuplicateKey,
        ),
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
    assert_eq!(
        verify_delegation(&leaf, NOW).unwrap().identity,
        key.identity
    );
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
        Some(DelegationCheckError::InvalidKeyChain(
            ChainError::BadSignature
        ))
    );

    for (records, expected) in [
        (build_key_chain_record(chain), Ok(key.identity)),
        (
            build_key_chain_record(&flipped),
            Err(ManifestCheckError::InvalidKeyChain(
                ChainError::BadSignature,
            )),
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

fn build_chain(seeds: &[[u8; 32]]) -> Vec<u8> {
    let genesis = derive_pubkey(&seeds[0]);
    let mut chain = genesis.to_vec();
    for (index, pair) in (1..).zip(seeds.windows(2)) {
        let new_pubkey = derive_pubkey(&pair[1]);
        let message = format_rotation_message(&genesis, index, &new_pubkey);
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

fn build_signed_header(
    seed: &[u8; 32],
    trailing_tlv: &[u8],
) -> (NakHeader, [u8; PAYLOAD_HASH_SIZE]) {
    let payload_hash = [0x07; PAYLOAD_HASH_SIZE];
    let mut header = NakHeader::zeroed();
    header.pubkey = derive_pubkey(seed);
    let message = [
        SIG_DOMAIN.as_slice(),
        &bytemuck::bytes_of(&header)[..SIGNED_HEADER_SIZE],
        &payload_hash,
        trailing_tlv,
    ]
    .concat();
    header.signature = SigningKey::from_bytes(seed).sign(&message).to_bytes();
    (header, payload_hash)
}
