#![forbid(unsafe_code)]

use nak_abi::nak_file::is_forbidden_metadata_char;
use nak_ui::{Palette, SELECTION_ALPHA, with_alpha};

use crate::settings::{find_value, split_lines};

/// The value of `theme` in `settings.cfg` that follows the dark setting of the OS.
pub const SYSTEM_ID: &str = "system";
pub const THEME_FILE_SUFFIX: &str = ".theme";
pub const MISNAMED_THEME_SUFFIX: &str = ".theme.txt";
pub const MAX_THEME_FILE_BYTES: usize = 8192;
pub const MAX_THEME_FILES: usize = 64;
pub static SLATE: Theme = Theme::new("slate", "Slate", true, Palette::SLATE);
pub static LIGHT: Theme = Theme::new("light", "Light", false, Palette::LIGHT);
/// The themes a person picks from in Settings, in the order of their cards.
pub static THEMES: [&Theme; 4] = [&SLATE, &MOCHA, &GRAY, &LIGHT];
static MOCHA: Theme = Theme::new("mocha", "Mocha", true, Palette::MOCHA);
static GRAY: Theme = Theme::new("gray", "Gray", true, Palette::GRAY);
const NAME_KEY: &str = "name";
const MAX_NAME_BYTES: usize = 64;
const PALETTE_SLOTS: usize = 17;
const NAK_COLORS: usize = 5;
const CHANNEL_MAX: u32 = 255;
// @INVARIANT A page of nak stays readable under a theme file, so these four are opaque and `text` stands out from `bg`.
// A person who picked a theme whose Settings page cannot be read has no way back inside nak
const OPAQUE_KEYS: [&str; 4] = ["bg", "card", "surface", "text"];
const MIN_TEXT_CONTRAST: f32 = 3.0;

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
}

impl Theme {
    // The colors that only nak has start from the slots of the palette that the shell read before it had themes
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
            palette,
        }
    }
}

/// Slate, the theme of a solver before the Shell sets one and of the ring and the selection inside an app.
impl Default for &Theme {
    fn default() -> Self {
        &SLATE
    }
}

/// The theme from `<id>.theme`, or the reason the file is refused. An omitted nak color falls back to its palette slot.
// @INVARIANT A theme equal in every field to one in `kept` reuses that entry, so rescanning unchanged files keeps the
// address the Shell compares
pub fn parse_theme_file(id: &str, text: &str, kept: &mut Vec<&'static Theme>) -> Result<&'static Theme, String> {
    let lines = split_lines(text);
    let name = find_value(&lines, NAME_KEY).unwrap_or_default();
    if name.is_empty() || name.len() > MAX_NAME_BYTES || name.chars().any(is_forbidden_metadata_char) {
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
    let [red, green, blue, _] = theme.palette.bg.to_be_bytes().map(u32::from);
    theme = Theme::new("", "", 2 * (red + green + blue) < 3 * CHANNEL_MAX, theme.palette);
    read_slots(&mut theme, false)?;
    if let Some(&equal) = kept.iter().find(|equal| {
        let named = Theme {
            id: equal.id,
            name: equal.name,
            ..theme
        };
        equal.id == id && equal.name == name && named == ***equal
    }) {
        return Ok(equal);
    }
    let theme: &'static Theme = Box::leak(Box::new(Theme {
        id: String::leak(id.to_owned()),
        name: String::leak(name.to_owned()),
        ..theme
    }));
    kept.push(theme);
    Ok(theme)
}

// Each color paired with its theme file key, palette slots first in field order
fn theme_slots(theme: &mut Theme) -> [(&'static str, &mut u32); PALETTE_SLOTS + NAK_COLORS] {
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
        focus_ring=#FFD080\n";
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
    };

    // Catches a color read into the wrong field, an omitted nak color that does not follow its palette slot, a light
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
}
