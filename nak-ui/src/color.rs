use core::f64::consts::{PI, TAU};

const SERIES_TERMS: u32 = 24;
const ROOT_STEPS: u32 = 64;
const ROOT_TOLERANCE: f64 = 1e-15;
const SRGB_LINEAR_END: f64 = 0.003_130_8;
// Linear sRGB value for each 8-bit channel, scaled so 255 maps to u16::MAX.
static LINEAR_LIGHT: [u16; 256] = build_linear_light();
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

/// WCAG 2 contrast ratio between two colors in hundredths (100 to 2100), truncated. Alpha bytes are ignored.
#[doc(hidden)]
pub fn calculate_contrast(first: u32, second: u32) -> u32 {
    let [first, second] = [first, second].map(calculate_luminance);
    first.max(second) / (first.min(second) / 100)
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

// WCAG 2 relative luminance plus 0.05, scaled so 1.0 equals 10,000 * u16::MAX.
pub(crate) fn calculate_luminance(rgba: u32) -> u32 {
    let [red, green, blue, _] = rgba.to_be_bytes().map(|channel| {
        #[expect(clippy::indexing_slicing, reason = "LINEAR_LIGHT holds a value for each u8")]
        let light = LINEAR_LIGHT[channel as usize];
        light as u32
    });
    2126 * red + 7152 * green + 722 * blue + 500 * u16::MAX as u32
}

#[expect(
    clippy::indexing_slicing,
    reason = "the loop condition keeps channel below light.len()"
)]
const fn build_linear_light() -> [u16; 256] {
    let mut light = [0; 256];
    let mut channel = 0;
    while channel < light.len() {
        let level = channel as f64 / 255.0;
        let linear = if level <= 0.04045 {
            level / 12.92
        } else {
            calculate_power(calculate_root((level + 0.055) / 1.055, 5), 12)
        };
        light[channel] = (linear * u16::MAX as f64 + 0.5) as u16;
        channel += 1;
    }
    light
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

// 1 / 2.4 is the fifth power of the twelfth root
const fn to_srgb_byte(linear: f64) -> u8 {
    let linear = clamp_unit(linear);
    if linear <= SRGB_LINEAR_END {
        return to_byte(12.92 * linear);
    }
    to_byte(1.055 * calculate_power(calculate_root(linear, 12), 5) - 0.055)
}

// Newton's method from 1.0 converges to the nth root for every channel above the linear toe.
const fn calculate_root(value: f64, degree: u32) -> f64 {
    let mut root = 1.0;
    let mut step = 0;
    while step < ROOT_STEPS {
        let power = calculate_power(root, degree - 1);
        let next = ((degree - 1) as f64 * root + value / power) / degree as f64;
        let change = if next > root { next - root } else { root - next };
        root = next;
        if change < ROOT_TOLERANCE {
            break;
        }
        step += 1;
    }
    root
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
    extern crate std;

    use super::*;

    // Catches a form of the CSS hex syntax read with its digits in the wrong channel or with a short digit left unwidened
    #[test]
    fn hex_reads_every_css_form_into_the_channels_of_rgba() {
        assert_eq!(hex("#1E1E2E"), rgb(0x1E, 0x1E, 0x2E));
        assert_eq!(hex("#1e1e2e80"), rgba(0x1E, 0x1E, 0x2E, 0x80));
        assert_eq!(hex("#F80"), rgb(0xFF, 0x88, 0x00));
        assert_eq!(hex("#f808"), rgba(0xFF, 0x88, 0x00, 0x88));
    }

    // Catches wrong channel weights, a broken sRGB transfer curve, or table rounding past 0.01 against WCAG 2 floats.
    #[test]
    fn the_contrast_of_two_colors_is_the_one_of_wcag_to_a_hundredth() {
        let calculate_expected = |first: u32, second: u32| {
            let [first, second] = [first, second].map(|color| {
                let [red, green, blue, _] = color.to_be_bytes().map(|channel| {
                    let level = f64::from(channel) / 255.0;
                    if level <= 0.04045 {
                        level / 12.92
                    } else {
                        ((level + 0.055) / 1.055).powf(2.4)
                    }
                });
                red * 0.2126 + green * 0.7152 + blue * 0.0722 + 0.05
            });
            first.max(second) / first.min(second) * 100.0
        };
        let grays = (0..=255).map(|level| rgb(level, level, level));
        let colors = [
            hex("#F00"),
            hex("#0F0"),
            hex("#00F"),
            hex("#FACC15"),
            hex("#5B21B6"),
            hex("#1E1E2E"),
        ];
        for first in grays.chain(colors) {
            for second in colors.into_iter().chain([hex("#000"), hex("#777"), hex("#FFF")]) {
                let [got, expected] = [
                    calculate_contrast(first, second),
                    calculate_expected(first, second) as u32,
                ];
                assert!(got.abs_diff(expected) <= 1, "{first:08X} {second:08X} {got} {expected}");
            }
        }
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
