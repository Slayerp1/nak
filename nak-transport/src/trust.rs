//! Shared Ed25519 signature verification for `nak/1` delegation certificates, `.nak` image manifests and the key chain
//! that either one carries from the genesis key of its publisher, and for the `update-v1` manifest of a release.
//! Uses `ed25519-dalek` `verify_strict` to reject small-order public keys and signature `R` points.

use core::fmt;
use core::hint::cold_path;

use ed25519_dalek::{Signature, VerifyingKey};

use nak_abi::delegation::{DelegationError, NO_EXPIRATION_SECS, ParsedDelegation, parse_delegation_cert};
use nak_abi::nak_file::{
    MAX_DESCRIPTION_BYTES, MAX_TITLE_BYTES, NakHeader, PAYLOAD_HASH_BYTES, SIGNED_PREFIX_BYTES, SYM_HASH_BYTES,
    TLV_HEADER_BYTES, write_signed_message,
};
use nak_abi::rotation::{ChainError, PublisherIdentity, holds_local_viewer_key, verify_key_chain};
use nak_abi::update::{
    ParsedUpdate, UPDATE_DOMAIN, UpdateEndorsement, UpdateError, build_endorsement_message, parse_update,
    write_update_message,
};

use crate::tls::format_utc_date;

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
    LocalViewerKey,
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

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum UpdateCheckError {
    Malformed(UpdateError),
    RevokedSigner,
    RevokedEndorser,
    UnknownSigner,
    UntrustedEndorser,
    BadEndorsement,
    EndorsementExpired { not_after: u64 },
    ClockUnreadable { not_after: u64 },
    BadSignature,
}

impl fmt::Display for UpdateCheckError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Malformed(error) => error.fmt(f),
            Self::RevokedSigner => f.write_str("is signed by a revoked key"),
            Self::RevokedEndorser => f.write_str("has an endorsement by a revoked key"),
            Self::UnknownSigner => f.write_str("is signed by a key that this build does not trust"),
            Self::UntrustedEndorser => f.write_str("has an endorsement by a key that this build does not trust"),
            Self::BadEndorsement => f.write_str("has an endorsement whose signature does not match its keys"),
            Self::EndorsementExpired { not_after } => {
                write!(f, "has an endorsement that expired on {}", format_utc_date(*not_after))
            }
            Self::ClockUnreadable { not_after } => write!(
                f,
                "has an endorsement expiring on {}, and the system clock could not be read",
                format_utc_date(*not_after)
            ),
            Self::BadSignature => f.write_str("has a signature that does not match its contents"),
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
    if holds_local_viewer_key(delegation.key_chain, &delegation.publisher_pubkey) {
        return Err(DelegationCheckError::LocalViewerKey);
    }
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

/// Accepts a signer of `compiled_keys`, or a signer that a key of `compiled_keys` endorsed. `unix_secs` is `None` when
/// the clock cannot be read, which refuses an endorsement that ends.
pub fn verify_update_manifest<'a>(
    bytes: &'a [u8],
    compiled_keys: &[[u8; 32]],
    revoked_keys: &[[u8; 32]],
    unix_secs: Option<u64>,
) -> Result<ParsedUpdate<'a>, UpdateCheckError> {
    let update = parse_update(bytes).map_err(UpdateCheckError::Malformed)?;
    // @SECURITY A revoked signer is refused before any other check, since an endorsement without an end outlives the
    // removal of its key from the compiled list
    if revoked_keys.contains(&update.signer) {
        return Err(UpdateCheckError::RevokedSigner);
    }
    let endorsement = match compiled_keys.contains(&update.signer) {
        true => None,
        false => Some(update.endorsement.ok_or(UpdateCheckError::UnknownSigner)?),
    };
    if let Some(endorsement) = &endorsement {
        // @SECURITY The revoked endorser counts only for a signer outside the compiled list. A release of a compiled
        // key keeps the endorsement of its key change for the clients that skipped it after that endorser is revoked.
        if revoked_keys.contains(&endorsement.endorser) {
            return Err(UpdateCheckError::RevokedEndorser);
        }
        verify_endorsement(endorsement, &update.signer, compiled_keys)?;
    }
    let signer = VerifyingKey::from_bytes(&update.signer).map_err(|_| UpdateCheckError::BadSignature)?;
    let mut message = vec![0; UPDATE_DOMAIN.len() + update.signed_bytes.len()];
    write_update_message(update.signed_bytes, &mut message).map_err(UpdateCheckError::Malformed)?;
    signer
        .verify_strict(&message, &Signature::from_bytes(&update.signature))
        .map_err(|_| UpdateCheckError::BadSignature)?;
    // @SECURITY The end of an endorsement is judged after both signatures, so an ended endorsement reports a manifest
    // that its endorsed key signed and a forged one fails as a bad signature
    if let Some(endorsement) = endorsement {
        check_endorsement_end(endorsement.not_after, unix_secs)?;
    }
    Ok(update)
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

fn verify_endorsement(
    endorsement: &UpdateEndorsement,
    signer: &[u8; 32],
    compiled_keys: &[[u8; 32]],
) -> Result<(), UpdateCheckError> {
    // @SECURITY One level of endorsement, so a key outside the compiled list does not endorse another key
    if !compiled_keys.contains(&endorsement.endorser) {
        return Err(UpdateCheckError::UntrustedEndorser);
    }
    let endorser = VerifyingKey::from_bytes(&endorsement.endorser).map_err(|_| UpdateCheckError::BadEndorsement)?;
    let message = build_endorsement_message(&endorsement.endorser, signer, endorsement.not_after);
    endorser
        .verify_strict(&message, &Signature::from_bytes(&endorsement.signature))
        .map_err(|_| UpdateCheckError::BadEndorsement)
}

fn check_endorsement_end(not_after: u64, unix_secs: Option<u64>) -> Result<(), UpdateCheckError> {
    match unix_secs {
        _ if not_after == NO_EXPIRATION_SECS => Ok(()),
        None => Err(UpdateCheckError::ClockUnreadable { not_after }),
        Some(now) if now >= not_after => Err(UpdateCheckError::EndorsementExpired { not_after }),
        Some(_) => Ok(()),
    }
}

#[cfg(test)]
mod tests;
