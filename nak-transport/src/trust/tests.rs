use nak_pack::derive_pubkey;

use super::*;
use crate::test_support::{NOT_BEFORE, NOW, PUBLISHER_KEY, build_leaf};

#[test]
fn a_delegation_verifies_from_its_first_second_and_refuses_a_publisher_key_off_the_curve() {
    let leaf = build_leaf();
    let delegation = verify_delegation(&leaf, NOW).unwrap();
    assert_eq!(delegation.publisher_pubkey, derive_pubkey(&PUBLISHER_KEY));
    assert!(verify_delegation(&leaf, NOT_BEFORE).is_ok());

    let publisher = derive_pubkey(&PUBLISHER_KEY);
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
