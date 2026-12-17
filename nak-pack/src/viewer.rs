//! Embedded Markdown viewer compiled from `guests/viewer` and compressed by `scripts/viewer.py`.

use miniz_oxide::inflate::decompress_to_vec_zlib;

const PACKED_VIEWER: &[u8] = include_bytes!("../viewer/viewer.nak.zlib");

/// Inflates and returns the embedded viewer `.nak` image signed with [`nak_abi::rotation::LOCAL_VIEWER_KEY`].
pub fn read_viewer_image() -> Vec<u8> {
    // A damaged file gives an empty image, which the verification of the Host refuses
    decompress_to_vec_zlib(PACKED_VIEWER).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use nak_abi::nak_file::parse_nak_envelope;
    use nak_abi::rotation::LOCAL_VIEWER_KEY;

    use super::*;
    use crate::derive_pubkey;

    // Catches a key in `nak-abi` that differs from the one the script signs with, which would let an app signed with the
    // public seed pass every refusal, and a committed file that does not inflate to a signed image
    #[test]
    #[allow(clippy::unwrap_used, reason = "a panic fails the test")]
    fn the_committed_viewer_is_signed_with_the_public_seed() {
        assert_eq!(derive_pubkey(include_bytes!("../viewer/viewer.seed")), LOCAL_VIEWER_KEY);
        let image = read_viewer_image();
        let envelope = parse_nak_envelope(&image).unwrap();
        assert_eq!(envelope.header.pubkey, LOCAL_VIEWER_KEY);
        assert!(envelope.key_chain.is_none() && envelope.title.is_none());
    }
}
