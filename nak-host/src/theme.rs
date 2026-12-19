#![forbid(unsafe_code)]

use nak_ui::{Palette, SELECTION_ALPHA, with_alpha};

/// The value of `theme` in `settings.cfg` that follows the dark setting of the OS.
pub const SYSTEM_ID: &str = "system";
pub static SLATE: Theme = Theme::new("slate", "Slate", true, Palette::SLATE);
pub static LIGHT: Theme = Theme::new("light", "Light", false, Palette::LIGHT);
/// The themes a person picks from in Settings, in the order of their cards.
pub static THEMES: [&Theme; 4] = [&SLATE, &MOCHA, &GRAY, &LIGHT];
static MOCHA: Theme = Theme::new("mocha", "Mocha", true, Palette::MOCHA);
static GRAY: Theme = Theme::new("gray", "Gray", true, Palette::GRAY);

/// The colors of nak, which a person picks in Settings. An app keeps the colors of its palette.
#[rustfmt::skip]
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
