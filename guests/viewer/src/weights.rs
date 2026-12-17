//! Byte-level instruction cost estimator run before parsing a Markdown page.

pub const LIMIT: u32 = 140_000_000;
const PLAIN_WEIGHT: u32 = 30;
const LINE_WEIGHT: u32 = 3720;
/// Estimated instruction weight per byte: the larger of the first-frame cost and 4.7x the steady-state per-frame cost,
/// keeping subsequent frames below the hot-frame throttle threshold and the first frame within the per-frame fuel limit.
// @PERF Fitted on real documents and repeated-markup units with `measure_viewer_pages` in `nak-host`. Re-fit whenever the
// parser, node representation, or emitted UI elements change.
const WEIGHTS: [u16; 256] = build_weights(&[
    (b'\n', LINE_WEIGHT as u16),
    (b'\r', LINE_WEIGHT as u16),
    (b'<', 2700),
    (b'[', 1950),
    (b']', 1630),
    (b'|', 1500),
    (b'&', 1340),
    (b'*', 1320),
    (b'_', 1220),
    (b'>', 990),
    (b'~', 900),
    (b'!', 900),
    (b'`', 790),
    (b'=', 750),
    (b'#', 600),
    (b'\0', 520),
    (b'\\', 480),
    (b':', 130),
    (b'.', 50),
    (b'-', 40),
]);

/// Returns whether parsing and rendering `text` is expected to stay within `limit` instructions. This holds for real
/// documents and repeated single-mark patterns. Adversarial inputs designed to cost far more than their byte weights (such
/// as deeply nested list lines, or short rows under a wide table head) can still exceed fuel, in which case the Host stops
/// the viewer with the standard throttle banner.
pub fn fits_fuel(text: &str, limit: u32) -> bool {
    if text.len() as u64 * u64::from(PLAIN_WEIGHT) > u64::from(limit) {
        return false;
    }
    // `WEIGHTS` counts both `\r` and `\n` as line endings, so credit back one `LINE_WEIGHT` per `\r\n` pair.
    let is_windows_file = text.split('\n').next().is_some_and(|line| line.ends_with('\r'));
    let pairs = if is_windows_file {
        text.matches("\r\n").count()
    } else {
        0
    };
    let limit = u64::from(limit) + pairs as u64 * u64::from(LINE_WEIGHT);
    let mut weight = 0;
    text.as_bytes().chunks(4096).all(|chunk| {
        let weights = chunk.iter().map(|&byte| u32::from(WEIGHTS[usize::from(byte)]));
        weight += u64::from(weights.sum::<u32>());
        weight <= limit
    })
}

const fn build_weights(marks: &[(u8, u16)]) -> [u16; 256] {
    let mut weights = [PLAIN_WEIGHT as u16; 256];
    let mut at = 0;
    while at < marks.len() {
        weights[marks[at].0 as usize] = marks[at].1;
        at += 1;
    }
    weights
}
