//! The color model of an `EXT_COLOR_FIELD`, shared by Pass 4 and the Shell.

use nak_abi::element::{COLOR_FIELD_HUE, COLOR_FIELD_SQUARE};

use crate::layout::MAX_PERMILLE;

// One step for each byte step of a channel in each of the six sectors, so a color at full saturation keeps its bytes
pub const HUE_TURN: u16 = 6 * 255;
const MAX_BYTE: i64 = 255;
const HUE_SECTORS: i64 = 6;

#[derive(Copy, Clone)]
pub struct ColorMemory {
    pub id: u64,
    pub hue: u16,
    pub saturation: u16,
}

/// A hue in steps of `HUE_TURN`, with a saturation and a value in thousandths.
#[derive(Copy, Clone, Debug, Default, PartialEq, Eq)]
pub struct Hsv {
    pub hue: u16,
    pub saturation: u16,
    pub value: u16,
}

impl Hsv {
    pub fn to_rgba(self) -> u32 {
        let full = i64::from(MAX_PERMILLE);
        let [saturation, value] = [self.saturation, self.value].map(|part| i64::from(part.min(MAX_PERMILLE)));
        let rgb = calculate_hue_channels(self.hue).iter().fold(0, |rgb, channel| {
            let tinted = MAX_BYTE * full - (MAX_BYTE - channel) * saturation;
            let byte = (tinted * value + full * full / 2) / (full * full);
            rgb << 8 | byte as u32
        });
        rgb << 8 | 0xFF
    }

    fn from_rgb(rgb: u32) -> Self {
        let [red, green, blue] = [rgb >> 16, rgb >> 8, rgb].map(|channel| i64::from(channel as u8));
        let most = red.max(green).max(blue);
        let spread = most - red.min(green).min(blue);
        if spread == 0 {
            return Self {
                value: to_share(most, MAX_BYTE, MAX_PERMILLE),
                ..Self::default()
            };
        }
        let (sector, offset) = if most == red {
            (0, green - blue)
        } else if most == green {
            (2, blue - red)
        } else {
            (4, red - green)
        };
        let turn = i64::from(HUE_TURN) * spread;
        let hue = ((sector * spread + offset) * MAX_BYTE + spread / 2).rem_euclid(turn) / spread;
        Self {
            hue: hue as u16,
            saturation: to_share(spread, most, MAX_PERMILLE),
            value: to_share(most, MAX_BYTE, MAX_PERMILLE),
        }
    }

    fn is_within_a_step_of(self, rgb: u32) -> bool {
        let drawn = self.to_rgba() >> 8;
        [16, 8, 0]
            .iter()
            .all(|shift| (drawn >> shift & 0xFF).abs_diff(rgb >> shift & 0xFF) <= 1)
    }
}

// @INVARIANT A gray has no hue, black has no saturation, and 8 bits hold both in a few steps for a dark color. The hue
// and the saturation the person set stay while the two together give the bytes of the color within one step, and
// else the one of the two that does, the hue first. A drag sends several values between two frames of the app, so
// the bytes the app drew are those of an earlier value
pub fn resolve_hsv(memory: &[ColorMemory], id: u64, rgba: u32) -> Hsv {
    let rgb = rgba >> 8;
    let drawn = Hsv::from_rgb(rgb);
    let Some(kept) = memory.iter().find(|kept| kept.id == id) else {
        return drawn;
    };
    let with_hue = Hsv { hue: kept.hue, ..drawn };
    let with_saturation = Hsv {
        saturation: kept.saturation,
        ..drawn
    };
    let with_both = Hsv {
        hue: kept.hue,
        ..with_saturation
    };
    let mut candidates = [with_both, with_hue, with_saturation].into_iter();
    candidates.find(|color| color.is_within_a_step_of(rgb)).unwrap_or(drawn)
}

pub fn find_place(color: Hsv, rgba: u32, part: u32) -> [u16; 2] {
    let middle = MAX_PERMILLE / 2;
    match part {
        COLOR_FIELD_SQUARE => [color.saturation, MAX_PERMILLE.saturating_sub(color.value)],
        COLOR_FIELD_HUE => [to_share(color.hue.into(), HUE_TURN.into(), MAX_PERMILLE), middle],
        _ => [to_share((rgba & 0xFF).into(), MAX_BYTE, MAX_PERMILLE), middle],
    }
}

pub fn to_hue(permille: u16) -> u16 {
    to_share(permille.into(), MAX_PERMILLE.into(), HUE_TURN)
}

fn calculate_hue_channels(hue: u16) -> [i64; 3] {
    let place = i64::from(hue.min(HUE_TURN));
    let rising = place % MAX_BYTE;
    let falling = MAX_BYTE - rising;
    match place / MAX_BYTE % HUE_SECTORS {
        0 => [MAX_BYTE, rising, 0],
        1 => [falling, MAX_BYTE, 0],
        2 => [0, MAX_BYTE, rising],
        3 => [0, falling, MAX_BYTE],
        4 => [rising, 0, MAX_BYTE],
        _ => [MAX_BYTE, 0, falling],
    }
}

fn to_share(part: i64, whole: i64, scale: u16) -> u16 {
    ((part.min(whole) * i64::from(scale) + whole / 2) / whole) as u16
}

#[cfg(test)]
mod tests {
    use super::*;

    const GRID_STEP: usize = 37;

    // Catches a conversion that moves a channel of a color on its way to hue, saturation and value and back, and a place
    // on the hue strip that does not come back to its hue
    #[test]
    fn a_color_keeps_its_bytes_through_hue_saturation_and_value() {
        let exact = [
            0xFF00_00FF,
            0xFFFF_00FF,
            0x00FF_00FF,
            0x00FF_FFFF,
            0x0000_FFFF,
            0xFF00_FFFF,
            0xFF80_00FF,
            0xFFFF_FFFF,
            0x8080_80FF,
            0x0000_00FF,
        ];
        for rgba in exact {
            assert_eq!(resolve_hsv(&[], 1, rgba).to_rgba(), rgba, "{rgba:#010x}");
        }
        assert!(resolve_hsv(&[], 1, 0xC084_FCFF).is_within_a_step_of(0x00C0_84FC));
        let last_hue = Hsv {
            hue: HUE_TURN,
            saturation: 1000,
            value: 1000,
        };
        assert_eq!(last_hue.to_rgba(), 0xFF00_00FF);
        for permille in 0..=1000 {
            let hue = Hsv {
                hue: to_hue(permille),
                ..Hsv::default()
            };
            assert_eq!(find_place(hue, 0, COLOR_FIELD_HUE)[0], permille);
        }
    }

    // Catches a hue or a saturation of the record that a color it gave does not keep, which moves the hue of a drag in
    // the square at every value the app has not drawn yet, a gray or a black that loses them, a color of another hue
    // that takes them, a hue and a saturation that each give the color and together miss it, and a picker that
    // reads the record of another
    #[test]
    fn a_color_the_record_gives_keeps_the_hue_and_the_saturation_of_the_record() {
        for hue in (0..=HUE_TURN).step_by(GRID_STEP) {
            for saturation in (0..=1000).step_by(GRID_STEP) {
                for value in (0..=1000).step_by(GRID_STEP) {
                    let rgba = Hsv { hue, saturation, value }.to_rgba();
                    let later_saturation = [ColorMemory {
                        id: 1,
                        hue,
                        saturation: 1000 - saturation,
                    }];
                    assert_eq!(resolve_hsv(&later_saturation, 1, rgba).hue, hue, "{saturation} {value}");
                    let later_hue = [ColorMemory {
                        id: 1,
                        hue: HUE_TURN - hue,
                        saturation,
                    }];
                    let kept = resolve_hsv(&later_hue, 1, rgba);
                    let keeps_one = kept.saturation == saturation || kept.hue == HUE_TURN - hue;
                    assert!(keeps_one && kept.is_within_a_step_of(rgba >> 8), "{hue} {value}");
                }
            }
        }
        let memory = [ColorMemory {
            id: 1,
            hue: 1020,
            saturation: 400,
        }];
        let black = resolve_hsv(&memory, 1, 0x0000_0080);
        assert_eq!([black.hue, black.saturation, black.value], [1020, 400, 0]);
        let gray = resolve_hsv(&memory, 1, 0x4040_40FF);
        assert_eq!([gray.hue, gray.saturation], [1020, 0]);
        let green = resolve_hsv(&memory, 1, 0x00FF_00FF);
        assert_eq!([green.hue, green.saturation], [510, 1000]);
        let near_gray = [ColorMemory {
            id: 1,
            hue: 1020,
            saturation: 10,
        }];
        let both_miss = resolve_hsv(&near_gray, 1, 0xC8C7_C7FF);
        assert!(both_miss.hue == 1020 && both_miss.is_within_a_step_of(0x00C8_C7C7));
        let other = resolve_hsv(&memory, 2, 0x0000_00FF);
        assert_eq!([other.hue, other.saturation], [0, 0]);
    }
}
