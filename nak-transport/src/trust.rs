//! Shared Ed25519 signature verification for `nak/1` delegation certificates, `.nak` image manifests and the key chain
//! that either one carries from the genesis key of its publisher.
//! Uses `ed25519-dalek` `verify_strict` to reject small-order public keys and signature `R` points.

use core::hint::cold_path;

use ed25519_dalek::{Signature, VerifyingKey};

use nak_abi::delegation::{DelegationError, ParsedDelegation, parse_delegation_cert};
use nak_abi::nak_file::{
    MAX_DESCRIPTION_SIZE, MAX_TITLE_SIZE, NakHeader, PAYLOAD_HASH_SIZE, SIG_DOMAIN,
    SIGNED_HEADER_SIZE, SIGNED_PREFIX_SIZE, TLV_HEADER_SIZE,
};
use nak_abi::rotation::{ChainError, PublisherIdentity, verify_key_chain};

const SIGNED_MESSAGE_STACK_SIZE: usize = 1024;

const _: () = assert!(
    SIGNED_PREFIX_SIZE + 2 * TLV_HEADER_SIZE + MAX_TITLE_SIZE + MAX_DESCRIPTION_SIZE
        <= SIGNED_MESSAGE_STACK_SIZE,
    "the signed message of an app with the longest title and description fits the stack buffer"
);

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum DelegationCheckError {
    Malformed(DelegationError),
    InvalidPublisherKey,
    BadSignature,
    NotYetValid { not_before: u64 },
    Expired { not_after: u64 },
    InvalidKeyChain(ChainError),
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum ManifestCheckError {
    InvalidPublisherKey,
    BadSignature,
    InvalidKeyChain(ChainError),
}

#[derive(Copy, Clone, Debug)]
pub struct VerifiedDelegation<'a> {
    pub delegation: ParsedDelegation<'a>,
    pub identity: PublisherIdentity,
}

pub fn verify_delegation(
    der: &[u8],
    now_secs: u64,
) -> Result<VerifiedDelegation<'_>, DelegationCheckError> {
    let delegation = parse_delegation_cert(der).map_err(DelegationCheckError::Malformed)?;
    let publisher = VerifyingKey::from_bytes(&delegation.publisher_pubkey)
        .map_err(|_| DelegationCheckError::InvalidPublisherKey)?;
    let signature = Signature::from_bytes(&delegation.publisher_sig);
    publisher
        .verify_strict(delegation.tbs_der, &signature)
        .map_err(|_| DelegationCheckError::BadSignature)?;
    if now_secs < delegation.not_before {
        return Err(DelegationCheckError::NotYetValid {
            not_before: delegation.not_before,
        });
    }
    if now_secs >= delegation.not_after {
        return Err(DelegationCheckError::Expired {
            not_after: delegation.not_after,
        });
    }
    let identity = verify_publisher_identity(delegation.key_chain, &delegation.publisher_pubkey)
        .map_err(DelegationCheckError::InvalidKeyChain)?;
    Ok(VerifiedDelegation {
        delegation,
        identity,
    })
}

/// `key_chain` is the `TLV_TAG_KEY_CHAIN` record inside `trailing_tlv`, which the caller parsed.
pub fn verify_signed_manifest(
    header: &NakHeader,
    payload_hash: &[u8; PAYLOAD_HASH_SIZE],
    trailing_tlv: &[u8],
    key_chain: Option<&[u8]>,
) -> Result<PublisherIdentity, ManifestCheckError> {
    let key = VerifyingKey::from_bytes(&header.pubkey)
        .map_err(|_| ManifestCheckError::InvalidPublisherKey)?;
    let signature = Signature::from_bytes(&header.signature);
    // @PERF Verify manifests with max-length titles and descriptions on the stack, allocating only for larger custom TLVs
    let mut on_stack = [0; SIGNED_MESSAGE_STACK_SIZE];
    let mut on_heap = Vec::new();
    let message_len = SIGNED_PREFIX_SIZE + trailing_tlv.len();
    let message = match on_stack.get_mut(..message_len) {
        Some(message) => message,
        None => {
            cold_path();
            on_heap.resize(message_len, 0);
            &mut on_heap[..]
        }
    };
    let (domain, rest) = message.split_at_mut(SIG_DOMAIN.len());
    let (signed_header, rest) = rest.split_at_mut(SIGNED_HEADER_SIZE);
    let (hash, tlv) = rest.split_at_mut(PAYLOAD_HASH_SIZE);
    domain.copy_from_slice(SIG_DOMAIN);
    signed_header.copy_from_slice(&bytemuck::bytes_of(header)[..SIGNED_HEADER_SIZE]);
    hash.copy_from_slice(payload_hash);
    tlv.copy_from_slice(trailing_tlv);
    key.verify_strict(message, &signature)
        .map_err(|_| ManifestCheckError::BadSignature)?;
    verify_publisher_identity(key_chain, &header.pubkey)
        .map_err(ManifestCheckError::InvalidKeyChain)
}

fn verify_publisher_identity(
    key_chain: Option<&[u8]>,
    active: &[u8; 32],
) -> Result<PublisherIdentity, ChainError> {
    let Some(chain) = key_chain else {
        return Ok(PublisherIdentity::unrotated(*active));
    };
    verify_key_chain(chain, active, |signer, message, signature| {
        let signer = VerifyingKey::from_bytes(signer).map_err(|_| ChainError::InvalidKey)?;
        signer
            .verify_strict(message, &Signature::from_bytes(signature))
            .map_err(|_| ChainError::BadSignature)
    })
}

#[cfg(test)]
mod tests;
