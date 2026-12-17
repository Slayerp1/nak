//! Key chain of a publisher, the signed handovers from its first key (the genesis key) to the key that signs today.
//! The genesis key stays the identity of the publisher, and every link is signed by the key before it.

use core::fmt;

/// The most handovers one key chain holds.
pub const MAX_KEY_ROTATIONS: usize = 128;
/// The bytes of one link, the new public key followed by the Ed25519 signature of the key before it.
pub const ROTATION_LINK_BYTES: usize = 32 + 64;
/// The bytes of a key chain with one link.
pub const MIN_KEY_CHAIN_BYTES: usize = 32 + ROTATION_LINK_BYTES;
/// The bytes of a key chain with `MAX_KEY_ROTATIONS` links.
pub const MAX_KEY_CHAIN_BYTES: usize = 32 + MAX_KEY_ROTATIONS * ROTATION_LINK_BYTES;
/// The prefix of the message that the key before a link signs.
// @SECURITY The domain keeps a link signature apart from the signatures of `.nak` images and delegations under one key
pub const ROTATION_DOMAIN: &[u8] = b"nak-rotate-v1\0";
/// The bytes of the message of one link, the domain, the genesis key, the index and the new public key.
pub const ROTATION_MESSAGE_BYTES: usize = ROTATION_DOMAIN.len() + 32 + 4 + 32;
/// Public key of the embedded Markdown viewer. Its seed is public, so it does not identify a publisher.
// @SECURITY Anyone can sign with this key. `holds_local_viewer_key` refuses it on every external image and delegation,
// and any future per-publisher storage or permissions must exclude it.
#[rustfmt::skip]
pub const LOCAL_VIEWER_KEY: [u8; 32] = [
    0x9b, 0x45, 0xc8, 0x87, 0x1f, 0xcc, 0x5c, 0x31, 0x5a, 0xf9, 0x01, 0x11, 0x3e, 0xa3, 0xd9, 0x48,
    0x61, 0x5c, 0x88, 0xc6, 0xa8, 0x6f, 0x18, 0xba, 0x53, 0x12, 0x47, 0xd8, 0x9a, 0xb6, 0x0e, 0x86,
];

/// The keys that name a publisher, its genesis key, the key that signs today and the count of handovers between them.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub struct PublisherIdentity {
    /// The first key of the publisher, its identity on every screen and in `?nak-key=`.
    pub genesis: [u8; 32],
    /// The key that signs the apps and the delegation, the last key of the chain.
    pub active: [u8; 32],
    /// The count of links in the chain, `0` for a publisher that did not rotate its key.
    pub chain_len: u16,
}

impl PublisherIdentity {
    /// The identity of a publisher whose genesis key signs today.
    pub const fn unrotated(key: [u8; 32]) -> Self {
        Self {
            genesis: key,
            active: key,
            chain_len: 0,
        }
    }
}

/// A key chain that fails its shape or its signatures.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum ChainError {
    /// The bytes do not hold a genesis key and between 1 and `MAX_KEY_ROTATIONS` whole links.
    BadLength(usize),
    /// The chain holds more links than `MAX_KEY_ROTATIONS`.
    TooManyLinks(usize),
    /// One key appears twice in the chain.
    DuplicateKey,
    /// The last key of the chain differs from the key that signed the carrier of the chain.
    ActiveMismatch,
    /// A key of the chain is not a valid Ed25519 public key.
    InvalidKey,
    /// A link signature does not verify under the key before it.
    BadSignature,
}

impl fmt::Display for ChainError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BadLength(len) => write!(
                f,
                "is {len} bytes long, which is no genesis key followed by whole links"
            ),
            Self::TooManyLinks(count) => write!(f, "holds {count} links, above {MAX_KEY_ROTATIONS}"),
            Self::DuplicateKey => f.write_str("holds one key twice"),
            Self::ActiveMismatch => f.write_str("ends at another key than the key that signed it"),
            Self::InvalidKey => f.write_str("holds a key that is not a valid Ed25519 key"),
            Self::BadSignature => f.write_str("has a link whose signature does not verify"),
        }
    }
}

/// Builds the message of link `index` (from 1), which key `index - 1` of the chain of `genesis` signs.
pub fn build_rotation_message(genesis: &[u8; 32], index: u32, new_pubkey: &[u8; 32]) -> [u8; ROTATION_MESSAGE_BYTES] {
    let mut message = [0; ROTATION_MESSAGE_BYTES];
    let (domain, rest) = message.split_at_mut(ROTATION_DOMAIN.len());
    let (genesis_bytes, rest) = rest.split_at_mut(32);
    let (index_bytes, new_key) = rest.split_at_mut(4);
    domain.copy_from_slice(ROTATION_DOMAIN);
    genesis_bytes.copy_from_slice(genesis);
    index_bytes.copy_from_slice(&index.to_le_bytes());
    new_key.copy_from_slice(new_pubkey);
    message
}

/// Checks the length of `chain` and that its keys differ from each other, and returns its genesis key and link count.
/// It does not verify a signature.
pub fn validate_chain_shape(chain: &[u8]) -> Result<([u8; 32], u16), ChainError> {
    let link_bytes = chain.len().wrapping_sub(32);
    if chain.len() < MIN_KEY_CHAIN_BYTES || !link_bytes.is_multiple_of(ROTATION_LINK_BYTES) {
        return Err(ChainError::BadLength(chain.len()));
    }
    let links = link_bytes / ROTATION_LINK_BYTES;
    if links > MAX_KEY_ROTATIONS {
        return Err(ChainError::TooManyLinks(links));
    }
    for later in 1..=links {
        let key = read_chain_key(chain, later);
        if (0..later).any(|earlier| read_chain_key(chain, earlier) == key) {
            return Err(ChainError::DuplicateKey);
        }
    }
    let genesis = read_chain_key(chain, 0).ok_or(ChainError::BadLength(chain.len()))?;
    Ok((genesis, links as u16))
}

/// Checks the shape of `chain` and that its last key is `active`, the key that signed its carrier, and returns its
/// genesis key and link count. It does not verify a signature.
pub fn validate_chain_signer(chain: &[u8], active: &[u8; 32]) -> Result<([u8; 32], u16), ChainError> {
    let (genesis, chain_len) = validate_chain_shape(chain)?;
    if read_chain_key(chain, usize::from(chain_len)) != Some(*active) {
        return Err(ChainError::ActiveMismatch);
    }
    Ok((genesis, chain_len))
}

/// Verifies every link of `chain` with `verify` and that its last key is `active`, the key that signed its carrier.
/// `verify` gets the key before a link, the message of the link and its signature, so this crate stays without crypto.
#[expect(
    clippy::expect_used,
    reason = "a link of ROTATION_LINK_BYTES holds a key of 32 bytes and a signature of 64"
)]
pub fn verify_key_chain<F>(chain: &[u8], active: &[u8; 32], mut verify: F) -> Result<PublisherIdentity, ChainError>
where
    F: FnMut(&[u8; 32], &[u8; ROTATION_MESSAGE_BYTES], &[u8; 64]) -> Result<(), ChainError>,
{
    let (genesis, chain_len) = validate_chain_signer(chain, active)?;
    let Some((_, links)) = chain.split_first_chunk::<32>() else {
        return Err(ChainError::BadLength(chain.len()));
    };
    let mut signer = genesis;
    for (link, index) in links.as_chunks::<ROTATION_LINK_BYTES>().0.iter().zip(1..) {
        let (new_pubkey, signature) = link.split_first_chunk::<32>().expect("a link of 96 bytes");
        let signature = signature.first_chunk::<64>().expect("a link of 96 bytes");
        verify(&signer, &build_rotation_message(&genesis, index, new_pubkey), signature)?;
        signer = *new_pubkey;
    }
    Ok(PublisherIdentity {
        genesis,
        active: *active,
        chain_len,
    })
}

/// Returns `true` when `key` is one of the keys of `chain`.
pub fn has_chain_key(chain: &[u8], key: &[u8; 32]) -> bool {
    (0..)
        .map_while(|index| read_chain_key(chain, index))
        .any(|chain_key| chain_key == *key)
}

/// Returns `true` if `active` or any key in `chain` (genesis, active, or intermediate) equals [`LOCAL_VIEWER_KEY`].
pub fn holds_local_viewer_key(chain: Option<&[u8]>, active: &[u8; 32]) -> bool {
    *active == LOCAL_VIEWER_KEY || chain.is_some_and(|chain| has_chain_key(chain, &LOCAL_VIEWER_KEY))
}

/// Reads key `index` of `chain`, the genesis key at `0` and the new key of link `index` after it.
pub fn read_chain_key(chain: &[u8], index: usize) -> Option<[u8; 32]> {
    let start = match index {
        0 => 0,
        _ => (index - 1).checked_mul(ROTATION_LINK_BYTES)?.checked_add(32)?,
    };
    chain.get(start..)?.first_chunk::<32>().copied()
}
