//! Built-in vector icons drawn by the Host at every font size.
//!
//! Every constant is a Private Use Area character that the Host strokes one em wide in the
//! `text_color` of its element.

/// Number of built-in `icon::*` PUA characters the Host rasterizes.
pub const COUNT: u32 = 25;
/// A cross.
pub const CLOSE: char = '\u{E000}';
/// Three horizontal bars.
pub const MENU: char = '\u{E001}';
/// A circular arrow.
pub const RELOAD: char = '\u{E002}';
/// A square split by a vertical line.
pub const SPLIT: char = '\u{E003}';
/// Angle brackets around a slash, the DevTools mark.
pub const DEVTOOLS: char = '\u{E004}';
/// A warning triangle.
pub const WARNING: char = '\u{E005}';
/// A plus inside a square.
pub const NEW_VIEW: char = '\u{E006}';
/// A gear.
pub const SETTINGS: char = '\u{E007}';
/// A page with a folded corner and two lines.
pub const LICENSES: char = '\u{E008}';
/// A horizontal bar, as wide as the bar of `PLUS`.
pub const MINUS: char = '\u{E009}';
/// A plus.
pub const PLUS: char = '\u{E00A}';
/// A check mark.
pub const CHECK: char = '\u{E00B}';
/// Two diagonal corner resize lines in the bottom right.
pub const RESIZE_CORNER: char = '\u{E00C}';
/// Two vertical resize lines for horizontal edge dragging, outer line shorter.
pub const RESIZE_X: char = '\u{E00D}';
/// Two horizontal resize lines for vertical edge dragging, outer line shorter.
pub const RESIZE_Y: char = '\u{E00E}';
/// A chevron that points right, the mark of a closed disclosure.
pub const CHEVRON_RIGHT: char = '\u{E00F}';
/// A chevron that points down, the mark of an open disclosure.
pub const CHEVRON_DOWN: char = '\u{E010}';
/// A circle around a lowercase i, the mark of more information.
pub const INFO: char = '\u{E011}';
/// An arrow that points left, the mark of Back.
pub const ARROW_LEFT: char = '\u{E012}';
/// An arrow that points right, the mark of Forward.
pub const ARROW_RIGHT: char = '\u{E013}';
/// An arrow that leaves a box, the mark of a link that opens outside the page.
pub const EXTERNAL_LINK: char = '\u{E014}';
/// Three lines with a dot before each, the mark of a list.
pub const LIST: char = '\u{E015}';
/// A wide block above two smaller ones, the mark of a template.
pub const TEMPLATE: char = '\u{E016}';
/// A heart, the mark of a like.
pub const HEART: char = '\u{E017}';
/// A speech bubble, the mark of comments.
pub const COMMENT: char = '\u{E018}';
