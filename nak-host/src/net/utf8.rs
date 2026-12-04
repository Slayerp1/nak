//! Code-point boundary helper shared by the network thread and `View` when slicing UTF-8 stream chunks.

/// Maximum byte length of a UTF-8 code point, the minimum read size that trims trailing incomplete code points.
pub(crate) const MAX_UTF8_LEN: u32 = 4;

/// Returns the prefix byte length ending before any trailing incomplete UTF-8 code point in the final 3 bytes of `bytes`,
/// regardless of earlier invalid bytes.
pub(crate) fn find_whole_len(bytes: &[u8]) -> usize {
    let tail_at = bytes.len().saturating_sub(MAX_UTF8_LEN as usize - 1);
    let lead_at = (tail_at..bytes.len())
        .rev()
        .find(|&at| bytes[at] & 0xC0 != 0x80);
    match lead_at.map(|at| (at, str::from_utf8(&bytes[at..]))) {
        Some((at, Err(error))) if error.error_len().is_none() => at,
        _ => bytes.len(),
    }
}
