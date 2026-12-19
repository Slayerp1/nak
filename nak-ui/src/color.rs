use core::f64::consts::{PI, TAU};

const SERIES_TERMS: u32 = 24;
const ROOT_STEPS: u32 = 64;
const ROOT_TOLERANCE: f64 = 1e-15;
const SRGB_LINEAR_END: f64 = 0.003_130_8;
/// The bytes of the longest text of a hex field of `Ui::color_picker`, `#RRGGBBAA`.
pub const HEX_COLOR_BYTES: usize = 9;
const HEX_DIGITS: &[u8; 16] = b"0123456789ABCDEF";

/// The color `r`, `g`, `b` as an opaque `0xRRGGBBAA`.
#[inline]
pub const fn rgb(r: u8, g: u8, b: u8) -> u32 {
    rgba(r, g, b, 0xFF)
}

/// The color `r`, `g`, `b` with the alpha `a` out of 255, as a straight-alpha `0xRRGGBBAA`.
#[inline]
pub const fn rgba(r: u8, g: u8, b: u8, a: u8) -> u32 {
    (r as u32) << 24 | (g as u32) << 16 | (b as u32) << 8 | a as u32
}

/// The color of a CSS hex string `#RGB`, `#RGBA`, `#RRGGBB` or `#RRGGBBAA` as `0xRRGGBBAA`, opaque when the string does not
/// give an alpha. Inside a `const` a string of another shape fails the build, and at run time it panics.
#[expect(
    clippy::indexing_slicing,
    reason = "the loop condition keeps index below bytes.len()"
)]
pub const fn hex(text: &str) -> u32 {
    let bytes = text.as_bytes();
    let digits = bytes.len().wrapping_sub(1);
    assert!(
        matches!(bytes, [b'#', ..]) && matches!(digits, 3 | 4 | 6 | 8),
        "a hex color is a `#` and 3, 4, 6 or 8 hex digits"
    );
    let mut value = 0;
    let mut index = 1;
    while index < bytes.len() {
        value = value << 4 | parse_hex_digit(bytes[index]);
        index += 1;
    }
    match digits {
        3 => widen_short_hex(value << 4 | 0xF),
        4 => widen_short_hex(value),
        6 => value << 8 | 0xFF,
        _ => value,
    }
}

pub(crate) fn parse_hex_color(text: &str, rgba: u32, has_alpha: bool) -> Option<u32> {
    let digits = text.strip_prefix('#')?;
    let mut value = 0;
    for digit in digits.chars() {
        value = value << 4 | digit.to_digit(16)?;
    }
    match digits.len() {
        6 => Some(value << 8 | rgba & 0xFF),
        8 if has_alpha => Some(value),
        _ => None,
    }
}

pub(crate) fn write_hex_color(rgba: u32, has_alpha: bool, text: &mut [u8; HEX_COLOR_BYTES]) -> &str {
    let len = if has_alpha && rgba & 0xFF != 0xFF {
        HEX_COLOR_BYTES
    } else {
        7
    };
    let mut shift = u32::BITS;
    for byte in text.iter_mut() {
        *byte = if shift == u32::BITS {
            b'#'
        } else {
            HEX_DIGITS.get((rgba >> shift & 0xF) as usize).copied().unwrap_or(b'0')
        };
        shift = shift.saturating_sub(4);
    }
    str::from_utf8(text.get(..len).unwrap_or_default()).unwrap_or_default()
}

/// The color `oklch(l c h)` of CSS as an opaque `0xRRGGBBAA`, worked out in a `const` block so the guest does not run
/// floating-point code. `l` runs from 0 to 1, `c` from 0 to about 0.4 and `h` is in degrees.
#[macro_export]
macro_rules! oklch {
    ($l:expr, $c:expr, $h:expr) => {
        const { $crate::__oklch_to_rgba($l, $c, $h, 1.0) }
    };
}

/// The color `oklch(l c h / a)` of CSS as `0xRRGGBBAA`, as `oklch!` works it out, with the alpha `a` from 0 to 1.
#[macro_export]
macro_rules! oklcha {
    ($l:expr, $c:expr, $h:expr, $a:expr) => {
        const { $crate::__oklch_to_rgba($l, $c, $h, $a) }
    };
}

/// The conversion behind `oklch!` and `oklcha!`, which run it inside a `const` block.
#[doc(hidden)]
pub const fn __oklch_to_rgba(lightness: f64, chroma: f64, hue: f64, alpha: f64) -> u32 {
    let hue = reduce_angle(hue * PI / 180.0);
    let a = chroma * calculate_cosine(hue);
    let b = chroma * calculate_sine(hue);
    let l = calculate_cube(lightness + 0.396_337_777_4 * a + 0.215_803_757_3 * b);
    let m = calculate_cube(lightness - 0.105_561_345_8 * a - 0.063_854_172_8 * b);
    let s = calculate_cube(lightness - 0.089_484_177_5 * a - 1.291_485_548_0 * b);
    let red = 4.076_741_662_1 * l - 3.307_711_591_3 * m + 0.230_969_929_2 * s;
    let green = -1.268_438_004_6 * l + 2.609_757_401_1 * m - 0.341_319_396_5 * s;
    let blue = -0.004_196_086_3 * l - 0.703_418_614_7 * m + 1.707_614_701_0 * s;
    rgba(
        to_srgb_byte(red),
        to_srgb_byte(green),
        to_srgb_byte(blue),
        to_byte(alpha),
    )
}

#[expect(
    clippy::panic,
    reason = "inside a const a panic fails the build of the guest with this text, and hex documents its panic"
)]
const fn parse_hex_digit(byte: u8) -> u32 {
    let digit = match byte {
        b'0'..=b'9' => byte - b'0',
        b'a'..=b'f' => byte - b'a' + 10,
        b'A'..=b'F' => byte - b'A' + 10,
        _ => panic!("a hex color holds a character that is not a hex digit"),
    };
    digit as u32
}

const fn widen_short_hex(value: u32) -> u32 {
    let widen = 0x11;
    rgba(
        ((value >> 12 & 0xF) * widen) as u8,
        ((value >> 8 & 0xF) * widen) as u8,
        ((value >> 4 & 0xF) * widen) as u8,
        ((value & 0xF) * widen) as u8,
    )
}

const fn reduce_angle(mut angle: f64) -> f64 {
    while angle > PI {
        angle -= TAU;
    }
    while angle < -PI {
        angle += TAU;
    }
    angle
}

const fn calculate_sine(angle: f64) -> f64 {
    let mut term = angle;
    let mut sum = angle;
    let mut k = 1;
    while k < SERIES_TERMS {
        term *= -angle * angle / ((2 * k) as f64 * (2 * k + 1) as f64);
        sum += term;
        k += 1;
    }
    sum
}

const fn calculate_cosine(angle: f64) -> f64 {
    let mut term = 1.0;
    let mut sum = 1.0;
    let mut k = 1;
    while k < SERIES_TERMS {
        term *= -angle * angle / ((2 * k - 1) as f64 * (2 * k) as f64);
        sum += term;
        k += 1;
    }
    sum
}

const fn calculate_cube(value: f64) -> f64 {
    value * value * value
}

// 1 / 2.4 is the fifth power of the twelfth root, which Newton steps reach from 1 for every channel past the linear part
const fn to_srgb_byte(linear: f64) -> u8 {
    let linear = clamp_unit(linear);
    if linear <= SRGB_LINEAR_END {
        return to_byte(12.92 * linear);
    }
    let mut root = 1.0;
    let mut step = 0;
    while step < ROOT_STEPS {
        let power = calculate_power(root, 11);
        let next = (11.0 * root + linear / power) / 12.0;
        let change = if next > root { next - root } else { root - next };
        root = next;
        if change < ROOT_TOLERANCE {
            break;
        }
        step += 1;
    }
    to_byte(1.055 * calculate_power(root, 5) - 0.055)
}

const fn calculate_power(base: f64, exponent: u32) -> f64 {
    let mut result = 1.0;
    let mut count = 0;
    while count < exponent {
        result *= base;
        count += 1;
    }
    result
}

const fn clamp_unit(value: f64) -> f64 {
    if value < 0.0 {
        0.0
    } else if value > 1.0 {
        1.0
    } else {
        value
    }
}

const fn to_byte(unit: f64) -> u8 {
    (clamp_unit(unit) * 255.0 + 0.5) as u8
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a form of the CSS hex syntax read with its digits in the wrong channel or with a short digit left unwidened
    #[test]
    fn hex_reads_every_css_form_into_the_channels_of_rgba() {
        assert_eq!(hex("#1E1E2E"), rgb(0x1E, 0x1E, 0x2E));
        assert_eq!(hex("#1e1e2e80"), rgba(0x1E, 0x1E, 0x2E, 0x80));
        assert_eq!(hex("#F80"), rgb(0xFF, 0x88, 0x00));
        assert_eq!(hex("#f808"), rgba(0xFF, 0x88, 0x00, 0x88));
    }

    // Catches digits read into the wrong channel, six digits that drop the alpha of the picker, another text read as
    // a color, eight digits read or written for a picker without alpha, and a color written in another form
    #[test]
    fn a_typed_hex_reads_as_its_color_in_either_case_and_any_other_text_as_none() {
        for has_alpha in [false, true] {
            assert_eq!(parse_hex_color("#c084fc", 0x0000_0080, has_alpha), Some(0xC084_FC80));
        }
        assert_eq!(parse_hex_color("#C084FC40", 0x0000_00FF, true), Some(0xC084_FC40));
        assert_eq!(parse_hex_color("#C084FC40", 0x0000_00FF, false), None);
        for text in ["", "#", "C084FC", "#C08", "#C084F", "#C084FC4", "#C084FG", "#+084FC"] {
            assert_eq!(parse_hex_color(text, 0xFF, true), None, "{text}");
        }
        let mut text = [0; HEX_COLOR_BYTES];
        assert_eq!(write_hex_color(0xC084_FCFF, true, &mut text), "#C084FC");
        assert_eq!(write_hex_color(0x0A0B_0C0D, true, &mut text), "#0A0B0C0D");
        assert_eq!(write_hex_color(0x0A0B_0C0D, false, &mut text), "#0A0B0C");
    }

    // Catches a matrix entry, a hue in the wrong unit or a transfer curve that drifts from the CSS conversion of OKLCH, which
    // gives these sRGB colors
    #[test]
    fn oklch_gives_the_srgb_color_css_gives() {
        let cases = [
            (oklch!(1.0, 0.0, 0.0), rgb(255, 255, 255)),
            (oklch!(0.0, 0.0, 0.0), rgb(0, 0, 0)),
            (oklch!(0.627_955, 0.257_683, 29.233_9), rgb(255, 0, 0)),
            (oklch!(0.866_440, 0.294_827, 142.495_3), rgb(0, 255, 0)),
            (oklch!(0.452_014, 0.313_214, 264.052), rgb(0, 0, 255)),
            (oklch!(0.6, 0.0, 0.0), rgb(128, 128, 128)),
            (oklch!(0.627_955, 0.257_683, 389.233_9), rgb(255, 0, 0)),
            (oklcha!(0.627_955, 0.257_683, -330.766_1, 0.5), rgba(255, 0, 0, 128)),
        ];
        for (index, (color, expected)) in cases.into_iter().enumerate() {
            for shift in [24, 16, 8, 0] {
                let [got, want] = [color, expected].map(|rgba| (rgba >> shift & 0xFF) as i32);
                assert!((got - want).abs() <= 1, "case {index} channel {shift}: {got} {want}");
            }
        }
    }
}
