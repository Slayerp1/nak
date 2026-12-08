//! Shared Ed25519 signature verification for `nak/1` delegation certificates, `.nak` image manifests and the key chain
//! that either one carries from the genesis key of its publisher.
//! Uses `ed25519-dalek` `verify_strict` to reject small-order public keys and signature `R` points.

use core::fmt;
use core::hint::cold_path;

use ed25519_dalek::{Signature, VerifyingKey};

use nak_abi::delegation::{DelegationError, ParsedDelegation, parse_delegation_cert};
use nak_abi::nak_file::{
    MAX_DESCRIPTION_BYTES, MAX_TITLE_BYTES, NakHeader, PAYLOAD_HASH_BYTES, SIGNED_PREFIX_BYTES, SYM_HASH_BYTES,
    TLV_HEADER_BYTES, write_signed_message,
};
use nak_abi::rotation::{ChainError, PublisherIdentity, verify_key_chain};

const SIGNED_MESSAGE_STACK_BYTES: usize = 1024;

const _: () = assert!(
    SIGNED_PREFIX_BYTES + 4 * TLV_HEADER_BYTES + MAX_TITLE_BYTES + MAX_DESCRIPTION_BYTES + SYM_HASH_BYTES
        <= SIGNED_MESSAGE_STACK_BYTES,
    "the signed message of an app with the longest title and description, the prefetch record and a symbol hash fits the stack buffer"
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

impl fmt::Display for ManifestCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidPublisherKey => f.write_str("has a publisher key that is not a valid Ed25519 key"),
            Self::BadSignature => f.write_str("has a signature that does not match its contents"),
            Self::InvalidKeyChain(error) => write!(f, "has a key chain that {error}"),
        }
    }
}

#[derive(Copy, Clone, Debug)]
pub struct VerifiedDelegation<'a> {
    pub delegation: ParsedDelegation<'a>,
    pub identity: PublisherIdentity,
}

pub fn verify_delegation(der: &[u8], unix_secs: u64) -> Result<VerifiedDelegation<'_>, DelegationCheckError> {
    let delegation = parse_delegation_cert(der).map_err(DelegationCheckError::Malformed)?;
    let publisher = VerifyingKey::from_bytes(&delegation.publisher_pubkey)
        .map_err(|_| DelegationCheckError::InvalidPublisherKey)?;
    let signature = Signature::from_bytes(&delegation.publisher_sig);
    publisher
        .verify_strict(delegation.tbs_der, &signature)
        .map_err(|_| DelegationCheckError::BadSignature)?;
    if unix_secs < delegation.not_before {
        return Err(DelegationCheckError::NotYetValid {
            not_before: delegation.not_before,
        });
    }
    if unix_secs >= delegation.not_after {
        return Err(DelegationCheckError::Expired {
            not_after: delegation.not_after,
        });
    }
    let identity = verify_publisher_identity(delegation.key_chain, &delegation.publisher_pubkey)
        .map_err(DelegationCheckError::InvalidKeyChain)?;
    Ok(VerifiedDelegation { delegation, identity })
}

/// `key_chain` is the `TLV_TAG_KEY_CHAIN` record inside `trailing_tlv`, which the caller parsed.
pub fn verify_signed_manifest(
    header: &NakHeader,
    payload_hash: &[u8; PAYLOAD_HASH_BYTES],
    trailing_tlv: &[u8],
    key_chain: Option<&[u8]>,
) -> Result<PublisherIdentity, ManifestCheckError> {
    let key = VerifyingKey::from_bytes(&header.pubkey).map_err(|_| ManifestCheckError::InvalidPublisherKey)?;
    let signature = Signature::from_bytes(&header.signature);
    // @PERF Verify manifests with the longest title, description and symbol hash on the stack, allocating for larger TLVs
    let mut on_stack = [0; SIGNED_MESSAGE_STACK_BYTES];
    let mut on_heap = Vec::new();
    let message_len = SIGNED_PREFIX_BYTES + trailing_tlv.len();
    let message = match on_stack.get_mut(..message_len) {
        Some(message) => message,
        None => {
            cold_path();
            on_heap.resize(message_len, 0);
            &mut on_heap[..]
        }
    };
    write_signed_message(header, payload_hash, trailing_tlv, message);
    key.verify_strict(message, &signature)
        .map_err(|_| ManifestCheckError::BadSignature)?;
    verify_publisher_identity(key_chain, &header.pubkey).map_err(ManifestCheckError::InvalidKeyChain)
}

fn verify_publisher_identity(key_chain: Option<&[u8]>, active: &[u8; 32]) -> Result<PublisherIdentity, ChainError> {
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
