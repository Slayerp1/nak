#![forbid(unsafe_code)]

use std::fmt::{self, Write};

use nak_abi::event::ENV_DARK;
use nak_abi::nak_file::is_forbidden_metadata_char;
use nak_ui::{Palette, SELECTION_ALPHA, blend_opaque, with_alpha};

use crate::settings::{find_value, split_lines};

pub const THEME_FILE_SUFFIX: &str = ".theme";
pub const MISNAMED_THEME_SUFFIX: &str = ".theme.txt";
pub const MAX_THEME_FILE_BYTES: usize = 8192;
pub const MAX_THEME_FILES: usize = 64;
/// The contrast of `text` on `bg` below which `parse_theme_file` refuses a theme.
pub const MIN_TEXT_CONTRAST: f32 = 3.0;
pub static SLATE: Theme = Theme::new("slate", "Slate", true, Palette::SLATE);
pub static LIGHT: Theme = Theme::new("light", "Light", false, Palette::LIGHT);
/// The themes a person picks from in Settings, in the order of their cards.
pub static THEMES: [&Theme; 5] = [&SLATE, &MOCHA, &GRAYS[0], &EMBER, &LIGHT];
/// Gray and its variations with other accent colors, in the order of the dots of the Gray card.
pub static GRAYS: [Theme; 4] = [
    Theme::new("gray", "Gray", true, Palette::GRAY),
    Theme::new("gray_steel", "Gray Steel", true, Palette::GRAY_STEEL),
    Theme::new("gray_teal", "Gray Teal", true, Palette::GRAY_TEAL),
    Theme::new("gray_amber", "Gray Amber", true, Palette::GRAY_AMBER),
];
// @INVARIANT A page of nak stays readable under a theme file, so these four are opaque and `text` stands out from `bg`.
// A person who picked a theme whose Settings page cannot be read has no way back inside nak
pub const OPAQUE_KEYS: [&str; 4] = ["bg", "card", "surface", "text"];
pub const PALETTE_SLOTS: usize = 17;
pub const THEME_SLOTS: usize = PALETTE_SLOTS + NAK_COLORS;
/// A note on the parts each color paints, in the order of `Theme::list_colors`.
pub const COLOR_NOTES: [&str; THEME_SLOTS] = [
    "Window and page background in an app, and the tab and address bar fill in nak unless set",
    "Raised panels and cards inside a page, in nak and in apps",
    "Input fields, secondary buttons, nak pages, and the active tab and address field unless set",
    "Fill of a hovered secondary button, ghost button, menu item or list row",
    "Fill of a pressed secondary button, ghost button, unchecked checkbox or radio, and selected list option",
    "Lines around cards, inputs, buttons and dividers, in nak and in apps",
    "Main body text and labels, in nak and in apps",
    "Hints, placeholders, disabled text and quiet icons, in nak and in apps",
    "Fill of primary buttons, checked controls and active choices, in nak and in apps",
    "Fill of a hovered primary button or active choice, in nak and in apps",
    "Fill of a pressed primary button or active choice, in nak and in apps",
    "Text and icons drawn over primary buttons and checked controls",
    "Links, info highlights, and selection and focus ring unless set, in nak and in apps",
    "Color of a hovered link, in nak and in apps",
    "Positive badges, banners and status text, in nak and in apps",
    "Caution badges, banners and status text, in nak and in apps",
    "Error badges, banners, refusal messages and destructive actions, in nak and in apps",
    "Background of the tab bar and the address bar of nak",
    "Fill of the selected tab in the tab bar of nak",
    "Fill of the address field of nak",
    "Fill behind selected text in the pages of nak and in the address bar",
    "Outline around the control with the keyboard focus in the pages of nak",
    "Thumb of a scrollbar in the pages of nak, drawn at half opacity at rest",
];
static MOCHA: Theme = Theme::new("mocha", "Mocha", true, Palette::MOCHA);
static EMBER: Theme = Theme {
    bar: 0x2614_14FF,
    active_tab: 0x482C_2CFF,
    address_field: 0x3825_22FF,
    scrollbar: 0xA096_96FF,
    ..Theme::new("ember", "Ember", true, Palette::EMBER)
};
const NAME_KEY: &str = "name";
const DEVICE_NAMES: [&str; 4] = ["con", "prn", "aux", "nul"];
pub const MAX_NAME_BYTES: usize = 64;
const COPY_SUFFIX: &str = " copy";
const NAK_COLORS: usize = 6;
const DEFAULT_SCROLLBAR: u32 = 0xA6AD_C8FF;
const CHANNEL_MAX: u32 = 255;
const OPAQUE_TEXT_LEN: usize = "#RRGGBB".len();
/// A color, the color it is drawn on and the least contrast WCAG 2 asks of the two, 4.5 for text and 3 for a mark of
/// a state. The first two are keys of `Theme::list_colors`.
#[rustfmt::skip]
const CONTRAST_PAIRS: [(&str, &str, f32); 8] = [
    ("text",       "bg",      4.5),
    ("text",       "card",    4.5),
    ("text",       "surface", 4.5),
    ("on_primary", "primary", 4.5),
    ("text_muted", "surface", 3.0),
    ("danger",     "surface", 3.0),
    ("warning",    "surface", 3.0),
    ("success",    "surface", 3.0),
];

/// A color of a theme with less contrast on the color under it than `CONTRAST_PAIRS` asks.
#[rustfmt::skip]
#[derive(Clone, Copy)]
pub struct LowContrast {
    /// The row of the color, an index of `Theme::list_colors`.
    pub slot       : usize,
    pub key        : &'static str,
    /// The key of the color under it.
    pub on         : &'static str,
    /// Cut to two decimals, so its text reads below `least`.
    pub ratio      : f32,
    pub least      : f32,
    /// Whether `parse_theme_file` refuses a theme with this ratio, so Save does too.
    pub is_refused : bool,
}

/// The colors of nak, which a person picks in Settings. An app keeps the colors of its palette.
#[rustfmt::skip]
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct Theme {
    /// The value of `theme` in `settings.cfg`.
    pub id            : &'static str,
    pub name          : &'static str,
    /// Whether the apps get `ENV_DARK` under this theme.
    pub is_dark       : bool,
    /// The colors of the pages, the menus and DevTools.
    pub palette       : Palette,
    /// The bar behind the tabs and the bar behind the address field.
    pub bar           : u32,
    pub active_tab    : u32,
    pub address_field : u32,
    /// The fill behind selected text.
    pub selection     : u32,
    pub focus_ring    : u32,
    /// The thumb of a scrollbar under the pointer.
    pub scrollbar     : u32,
}

impl Theme {
    /// Each color with its key of a theme file, the 17 of the palette first.
    pub fn list_colors(&self) -> [(&'static str, u32); THEME_SLOTS] {
        theme_slots(&mut self.clone()).map(|(key, color)| (key, *color))
    }

    /// The pairs of `CONTRAST_PAIRS` this theme draws with less than their least contrast, `None` for the others.
    pub fn find_low_contrasts(&self) -> [Option<LowContrast>; CONTRAST_PAIRS.len()] {
        let colors = self.list_colors();
        let find_slot = |key: &str| colors.iter().position(|&(listed, _)| listed == key);
        CONTRAST_PAIRS.map(|(key, on, least)| {
            let slot = find_slot(key)?;
            // A color with alpha shows mixed with the color under it, and so does `primary` with the page under it
            let draw = |color: u32, under: u32| blend_opaque(under, color, color as u8);
            let under = draw(colors[find_slot(on)?].1, self.palette.bg);
            let ratio = calculate_contrast(draw(colors[slot].1, under), under);
            (ratio < least).then_some(LowContrast {
                slot,
                key,
                on,
                ratio: (ratio * 100.0).floor() / 100.0,
                least,
                is_refused: (key, on) == ("text", "bg") && ratio < MIN_TEXT_CONTRAST,
            })
        })
    }

    /// Writes the color at `slot` (an index into `list_colors`) and updates `is_dark` from `bg`.
    pub fn set_color(&mut self, slot: usize, rgba: u32) {
        if let Some((_, color)) = theme_slots(self).into_iter().nth(slot) {
            *color = rgba;
        }
        self.is_dark = is_dark_fill(self.palette.bg);
    }

    /// The fill of a scrollbar thumb, which draws at half of its alpha while the pointer is away from its bar.
    pub const fn thumb_fill(&self, is_hot: bool) -> u32 {
        let alpha = (self.scrollbar & CHANNEL_MAX) as u8;
        with_alpha(self.scrollbar, if is_hot { alpha } else { alpha.div_ceil(2) })
    }

    /// Default name for a copy of this theme, trimmed on a UTF-8 boundary to fit `MAX_NAME_BYTES`.
    pub fn format_copy_name(&self) -> String {
        let mut end = self.name.len().min(MAX_NAME_BYTES - COPY_SUFFIX.len());
        while !self.name.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}{COPY_SUFFIX}", self.name[..end].trim_end())
    }

    pub fn env_flags(&self) -> u16 {
        if self.is_dark { ENV_DARK } else { 0 }
    }

    pub fn follow_palette(&mut self) {
        *self = Self::new(self.id, self.name, self.is_dark, self.palette);
    }

    // The colors that only nak has start from the slots of the palette that the shell read before it had themes, and
    // the thumb from the color it had under every theme
    const fn new(id: &'static str, name: &'static str, is_dark: bool, palette: Palette) -> Self {
        Self {
            id,
            name,
            is_dark,
            bar: palette.bg,
            active_tab: palette.surface,
            address_field: palette.surface,
            selection: with_alpha(palette.accent, SELECTION_ALPHA),
            focus_ring: palette.accent,
            scrollbar: DEFAULT_SCROLLBAR,
            palette,
        }
    }
}

impl fmt::Debug for Theme {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        (formatter.debug_struct("Theme"))
            .field("id", &self.id)
            .field("name", &self.name)
            .finish_non_exhaustive()
    }
}

/// Slate, the theme of nak until a person picks one, of a solver before the Shell sets one and of the ring and the
/// selection inside an app.
impl Default for &Theme {
    fn default() -> Self {
        &SLATE
    }
}

/// The theme from `<id>.theme`, or the reason the file is refused. An omitted nak color keeps the value of `Theme::new`.
// @INVARIANT A theme equal in every field to one in `kept` reuses that entry, so rescanning unchanged files keeps the
// address the Shell compares
pub fn parse_theme_file(id: &str, text: &str, kept: &mut Vec<&'static Theme>) -> Result<&'static Theme, String> {
    let lines = split_lines(text);
    let name = find_value(&lines, NAME_KEY).unwrap_or_default();
    if !is_theme_name(name) {
        return Err(format!(
            "display name must be 1 to {MAX_NAME_BYTES} bytes of plain text"
        ));
    }
    let read_slots = |theme: &mut Theme, are_required: bool| {
        let mut slots = theme_slots(theme);
        let (palette, nak) = slots.split_at_mut(PALETTE_SLOTS);
        for (key, slot) in if are_required { palette } else { nak } {
            match find_value(&lines, key) {
                Some(value) => **slot = parse_color(value).ok_or_else(|| format!("{key} is not a hex color"))?,
                None if are_required => return Err(format!("{key} is missing")),
                None => {}
            }
            if OPAQUE_KEYS.contains(key) && **slot & CHANNEL_MAX != CHANNEL_MAX {
                return Err(format!("{key} must be opaque"));
            }
        }
        Ok(())
    };
    let mut theme = Theme::new("", "", false, Palette::GRAY);
    read_slots(&mut theme, true)?;
    if calculate_contrast(theme.palette.text, theme.palette.bg) < MIN_TEXT_CONTRAST {
        return Err(format!("text contrast against bg is below {MIN_TEXT_CONTRAST} to 1"));
    }
    theme = Theme::new("", "", is_dark_fill(theme.palette.bg), theme.palette);
    read_slots(&mut theme, false)?;
    Ok(keep_theme(id, name, theme, kept))
}

/// Returns an equal entry already in `kept`, or leaks and stores `theme` so its address stays stable.
pub fn keep_theme(id: &str, name: &str, theme: Theme, kept: &mut Vec<&'static Theme>) -> &'static Theme {
    let is_equal = |equal: &&&'static Theme| {
        let named = Theme {
            id: equal.id,
            name: equal.name,
            ..theme
        };
        equal.id == id && equal.name == name && named == ***equal
    };
    if let Some(&equal) = kept.iter().find(is_equal) {
        return equal;
    }
    let theme: &'static Theme = Box::leak(Box::new(Theme {
        id: String::leak(id.to_owned()),
        name: String::leak(name.to_owned()),
        ..theme
    }));
    kept.push(theme);
    theme
}

/// Formats the first `slots` colors of `theme` as a theme file named `name` that `parse_theme_file` accepts.
pub fn format_theme_file(name: &str, theme: &Theme, slots: usize) -> String {
    let mut text = format!("{NAME_KEY}={name}\n");
    for (key, rgba) in theme.list_colors().into_iter().take(slots) {
        let _ = writeln!(text, "{key}={}", format_color(rgba));
    }
    text
}

/// Formats the 17-color palette of `theme` as a Rust `const` named from the ASCII letters and digits of `name`.
pub fn format_palette_const(name: &str, theme: &Theme) -> String {
    let words = name.split(|letter: char| !letter.is_ascii_alphanumeric());
    let words: Vec<&str> = words.filter(|word| !word.is_empty()).collect();
    let mut const_name = words.join("_").to_ascii_uppercase();
    if !const_name.starts_with(|first: char| first.is_ascii_alphabetic()) {
        const_name = format!("PALETTE_{const_name}");
    }
    let mut text = format!("const {}: Palette = Palette {{\n", const_name.trim_end_matches('_'));
    for (key, rgba) in theme.list_colors().into_iter().take(PALETTE_SLOTS) {
        let _ = writeln!(text, "    {key}: 0x{:04X}_{:04X},", rgba >> 16, rgba & 0xFFFF);
    }
    text + "};\n"
}

/// Returns the file id for a theme named `name`, or the reason that name is refused. The id keeps ASCII letters `a` to
/// `z`, digits, and `_` in lower case, with one `-` for each run of other characters between them, and is empty when
/// the name has none of them (for example, a Greek name).
pub fn build_theme_id(name: &str) -> Result<String, String> {
    let lower = name.to_ascii_lowercase();
    let parts = lower.split(|letter: char| !matches!(letter, 'a'..='z' | '0'..='9' | '_'));
    let id = parts.filter(|part| !part.is_empty()).collect::<Vec<_>>().join("-");
    let port = id.strip_prefix("com").or_else(|| id.strip_prefix("lpt"));
    let is_device =
        DEVICE_NAMES.contains(&id.as_str()) || port.is_some_and(|port| matches!(port.as_bytes(), [b'1'..=b'9']));
    match is_device {
        true => Err(format!("Windows reserves the file name {id} for a device")),
        false => Ok(id),
    }
}

pub fn is_theme_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= MAX_NAME_BYTES && !name.chars().any(is_forbidden_metadata_char)
}

pub fn find_theme_name(text: &str) -> Option<&str> {
    find_value(&split_lines(text), NAME_KEY)
}

/// `#RRGGBB` for an opaque color and `#RRGGBBAA` for any other.
pub fn format_color(rgba: u32) -> String {
    if rgba & CHANNEL_MAX == CHANNEL_MAX {
        format!("#{:06X}", rgba >> 8)
    } else {
        format!("#{rgba:08X}")
    }
}

/// Parses `#RRGGBB` for keys in `OPAQUE_KEYS`, and `#RRGGBB` or `#RRGGBBAA` for all other keys.
pub fn parse_typed_color(key: &str, text: &str) -> Option<u32> {
    let takes_alpha = !OPAQUE_KEYS.contains(&key);
    parse_color(text).filter(|_| takes_alpha || text.len() == OPAQUE_TEXT_LEN)
}

// Each color paired with its theme file key, palette slots first in field order
fn theme_slots(theme: &mut Theme) -> [(&'static str, &mut u32); THEME_SLOTS] {
    let Theme {
        id: _,
        name: _,
        is_dark: _,
        palette,
        bar,
        active_tab,
        address_field,
        selection,
        focus_ring,
        scrollbar,
    } = theme;
    #[rustfmt::skip]
    let Palette {
        bg, card, surface, surface_hover, surface_active, border, text, text_muted, primary, primary_hover,
        primary_active, on_primary, accent, accent_hover, success, warning, danger,
    } = palette;
    #[rustfmt::skip]
    let slots = [
        ("bg",             bg),
        ("card",           card),
        ("surface",        surface),
        ("surface_hover",  surface_hover),
        ("surface_active", surface_active),
        ("border",         border),
        ("text",           text),
        ("text_muted",     text_muted),
        ("primary",        primary),
        ("primary_hover",  primary_hover),
        ("primary_active", primary_active),
        ("on_primary",     on_primary),
        ("accent",         accent),
        ("accent_hover",   accent_hover),
        ("success",        success),
        ("warning",        warning),
        ("danger",         danger),
        ("bar",            bar),
        ("active_tab",     active_tab),
        ("address_field",  address_field),
        ("selection",      selection),
        ("focus_ring",     focus_ring),
        ("scrollbar",      scrollbar),
    ];
    slots
}

// WCAG 2 contrast ratio between two opaque colors (1 to 21)
fn calculate_contrast(first: u32, second: u32) -> f32 {
    let [first, second] = [first, second].map(|color| {
        let [red, green, blue, _] = color.to_be_bytes().map(|channel| {
            let level = f32::from(channel) / 255.0;
            if level <= 0.04045 {
                level / 12.92
            } else {
                ((level + 0.055) / 1.055).powf(2.4)
            }
        });
        red * 0.2126 + green * 0.7152 + blue * 0.0722 + 0.05
    });
    first.max(second) / first.min(second)
}

fn parse_color(value: &str) -> Option<u32> {
    let digits = value.strip_prefix('#')?;
    if !digits.bytes().all(|digit| digit.is_ascii_hexdigit()) {
        return None;
    }
    let rgba = u32::from_str_radix(digits, 16).ok()?;
    match digits.len() {
        6 => Some(rgba << 8 | CHANNEL_MAX),
        8 => Some(rgba),
        _ => None,
    }
}

const fn is_dark_fill(bg: u32) -> bool {
    let [red, green, blue, _] = bg.to_be_bytes();
    2 * (red as u32 + green as u32 + blue as u32) < 3 * CHANNEL_MAX
}

#[cfg(test)]
pub(crate) mod tests {
    use std::ptr;

    use nak_ui::hex;

    use super::*;

    pub(crate) const DUSK_FILE: &str = "name=Dusk\n\
        bg=#10141C\n\
        card=#161C28\n\
        surface=#1E2636\n\
        surface_hover=#263044\n\
        surface_active=#2E3A52\n\
        border=#3A4660\n\
        text=#E6EAF2\n\
        text_muted=#9AA4B8\n\
        primary=#4C8DFF\n\
        primary_hover=#6AA0FF\n\
        primary_active=#3A78E8\n\
        on_primary=#0A0E14\n\
        accent=#F0B040\n\
        accent_hover=#F6C468\n\
        success=#3FB970\n\
        warning=#E0A030\n\
        danger=#E5534B\n\
        bar=#0C1016\n\
        active_tab=#1A2230\n\
        address_field=#222C3E\n\
        selection=#F0B04055\n\
        focus_ring=#FFD080\n\
        scrollbar=#F0B040C1\n";
    const DUSK: Theme = Theme {
        id: "dusk",
        name: "Dusk",
        is_dark: true,
        palette: Palette {
            bg: hex("#10141C"),
            card: hex("#161C28"),
            surface: hex("#1E2636"),
            surface_hover: hex("#263044"),
            surface_active: hex("#2E3A52"),
            border: hex("#3A4660"),
            text: hex("#E6EAF2"),
            text_muted: hex("#9AA4B8"),
            primary: hex("#4C8DFF"),
            primary_hover: hex("#6AA0FF"),
            primary_active: hex("#3A78E8"),
            on_primary: hex("#0A0E14"),
            accent: hex("#F0B040"),
            accent_hover: hex("#F6C468"),
            success: hex("#3FB970"),
            warning: hex("#E0A030"),
            danger: hex("#E5534B"),
        },
        bar: hex("#0C1016"),
        active_tab: hex("#1A2230"),
        address_field: hex("#222C3E"),
        selection: hex("#F0B04055"),
        focus_ring: hex("#FFD080"),
        scrollbar: hex("#F0B040C1"),
    };

    // Catches a color read into the wrong field, an omitted nak color that does not take its default, a light
    // page counted as dark, a duplicate address for the same file, and an invalid color, non-opaque page color,
    // low-contrast text or invalid name that passes
    #[test]
    fn a_theme_file_gives_its_colors_by_name_and_a_wrong_name_or_color_refuses_it() {
        let palette_text = DUSK_FILE.split_once("bar=").unwrap().0;
        let mut kept = Vec::new();
        let mut parse = |text: &str| parse_theme_file("dusk", text, &mut kept);

        let theme = parse(DUSK_FILE).unwrap();
        assert!(*theme == DUSK);
        assert!(*parse(palette_text).unwrap() == Theme::new("dusk", "Dusk", true, DUSK.palette));
        assert!(
            !parse(&format!("{DUSK_FILE}bg=#F4F4F8\ntext=#101010\n"))
                .unwrap()
                .is_dark
        );
        assert!(parse(&format!("{DUSK_FILE}text=#626262\n")).is_ok());
        assert!(ptr::eq(parse(DUSK_FILE).unwrap(), theme));

        let long_name = format!("name={}", "n".repeat(MAX_NAME_BYTES + 1));
        #[rustfmt::skip]
        let refused = [
            ("accent=F0B040",       "accent is not a hex color"),
            ("accent=#F0B04",       "accent is not a hex color"),
            ("accent=#+0B040",      "accent is not a hex color"),
            ("bar=#0C10160",        "bar is not a hex color"),
            ("bg=#10141CFE",        "bg must be opaque"),
            ("card=#161C2800",      "card must be opaque"),
            ("surface=#1E263680",   "surface must be opaque"),
            ("text=#E6EAF2FE",      "text must be opaque"),
            ("text=#606060",        "text contrast against bg is below 3 to 1"),
            ("name=",               "display name must be 1 to 64 bytes of plain text"),
            (long_name.as_str(),    "display name must be 1 to 64 bytes of plain text"),
            ("name=Dusk\u{202E}",   "display name must be 1 to 64 bytes of plain text"),
        ];
        for (line, reason) in refused {
            let text = format!("{DUSK_FILE}{line}\n");
            assert_eq!(parse(&text).err().as_deref(), Some(reason), "{line}");
        }
        let without_danger = palette_text.replace("danger=", "dnger=");
        assert_eq!(parse(&without_danger).err().as_deref(), Some("danger is missing"));
    }

    // Catches a theme of nak with a color under the least contrast of its pair, which the editor and Settings would mark
    #[test]
    fn every_theme_of_nak_draws_its_colors_with_the_least_contrast_of_their_pairs() {
        for theme in THEMES.iter().copied().chain(&GRAYS) {
            let low = theme.find_low_contrasts();
            let low: Vec<_> = low.iter().flatten().map(|low| (low.key, low.on, low.ratio)).collect();
            assert!(low.is_empty(), "{} {low:?}", theme.id);
        }
    }

    // Catches a disabled primary button whose label does not read on its own fill on a page of nak, as the faded fill of
    // `primary` under the faded `on_primary` did at about 1.4 to 1
    #[test]
    fn the_label_of_a_disabled_primary_button_reads_on_its_fill_under_every_theme() {
        for theme in THEMES.iter().copied().chain(&GRAYS) {
            let mut solver = crate::layout::LayoutSolver::new();
            solver.set_theme(theme);
            let mut ui = solver.begin_host_frame(0);
            let button = ui.style_button(nak_abi::element::DISABLED_ID, nak_ui::Variant::Primary);
            ui.element(button);
            let element = solver.elements()[0];
            let fill = blend_opaque(theme.palette.surface, element.bg_color, element.bg_color as u8);
            let label = blend_opaque(fill, element.text_color, element.text_color as u8);
            let ratio = calculate_contrast(label, fill);
            assert!(ratio >= 2.0, "{} {ratio}", theme.id);
        }
    }

    // Catches a copy name past the limit of a theme file, which Save would refuse, and a cut inside a character
    #[test]
    fn the_name_of_a_copy_fits_the_name_limit_and_cuts_on_a_character() {
        assert_eq!(SLATE.format_copy_name(), "Slate copy");
        let long_name = "ά".repeat(MAX_NAME_BYTES / 2);
        let theme = Theme {
            name: long_name.leak(),
            ..SLATE
        };
        assert_eq!(theme.format_copy_name(), format!("{} copy", "ά".repeat(29)));
    }
}
