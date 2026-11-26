#![forbid(unsafe_code)]

use std::mem;
use std::ops::Range;
use std::time::Duration;

use winit::event::{Ime, KeyEvent};
use winit::keyboard::{Key, NamedKey};

use crate::layout::{FocusedField, MASK_CHAR};
use crate::scale::rescale_device_px;
use crate::scroll::Glide;

const WORD_SEPARATORS: [char; 5] = [' ', '\n', '\\', '/', '.'];

#[rustfmt::skip]
pub struct TextEdit {
    text          : String,
    caret         : usize,
    anchor        : Option<usize>,
    unit          : TextUnit,
    unit_origin   : [usize; 2],
    scroll        : [i32; 2],
    glide         : Glide,
    follows_caret : bool,
    desired_x     : Option<i32>,
    max_bytes     : usize,
    is_multiline  : bool,
    is_masked     : bool,
    has_changed   : bool,
    preedit       : String,
}

impl TextEdit {
    /// Starts with all of `text` selected, and an insertion never grows the text past `max_bytes`.
    pub fn new(text: &str, max_bytes: usize, is_multiline: bool, is_masked: bool) -> Self {
        Self {
            text: text.to_owned(),
            caret: text.len(),
            anchor: Some(0),
            unit: TextUnit::Char,
            unit_origin: [0, 0],
            scroll: [0, 0],
            glide: Glide::default(),
            follows_caret: true,
            desired_x: None,
            max_bytes,
            is_multiline,
            is_masked,
            has_changed: false,
            preedit: String::new(),
        }
    }

    pub fn get_text(&self) -> &str {
        &self.text
    }

    pub fn get_preedit(&self) -> &str {
        &self.preedit
    }

    pub fn get_caret(&self) -> usize {
        self.caret
    }

    pub fn get_desired_x(&self) -> Option<i32> {
        self.desired_x
    }

    pub fn get_selection_unit(&self) -> TextUnit {
        self.unit
    }

    pub fn is_multiline(&self) -> bool {
        self.is_multiline
    }

    pub fn is_masked(&self) -> bool {
        self.is_masked
    }

    /// The field as the solver lays it out, with the caret and the anchor as bytes of the text it draws.
    pub fn to_focused_field(&self, id: u64) -> FocusedField {
        FocusedField {
            id,
            caret: self.to_drawn_byte(self.caret),
            anchor: self.to_drawn_byte(self.anchor.unwrap_or(self.caret)),
            scroll_x: self.scroll[0],
            scroll_y: self.scroll[1],
            follows_caret: self.follows_caret,
        }
    }

    pub fn set_scroll(&mut self, scroll: [i32; 2]) {
        self.scroll = scroll;
    }

    /// Moves the scroll to the device pixels of another scale, and drops the x that a column of moves up and down keeps.
    pub fn rescale(&mut self, from_permille: u16, to_permille: u16) {
        self.scroll = (self.scroll).map(|px| rescale_device_px(px, from_permille, to_permille));
        self.desired_x = None;
    }

    /// Scrolls a field on the axis it scrolls, the lines of a multi-line field and a field of one line sideways, inside `[0, max_scroll]` of that axis. The caret may leave the view until it moves again. Returns whether the text moved.
    pub fn scroll_by(&mut self, delta_px: i32, max_scroll: [i32; 2]) -> bool {
        let axis = self.get_scroll_axis();
        let scroll = &mut self.scroll[axis];
        let target = scroll.saturating_sub(delta_px).clamp(0, max_scroll[axis]);
        if target == *scroll {
            return false;
        }
        *scroll = target;
        self.follows_caret = false;
        true
    }

    /// Adds `delta_px` to the glide of the axis the field scrolls while its text can move that way, and lets the caret leave the view until it moves again.
    pub fn glide_by(&mut self, delta_px: i32, max_scroll: [i32; 2]) -> bool {
        let axis = self.get_scroll_axis();
        let is_added = self
            .glide
            .add(delta_px, self.scroll[axis], max_scroll[axis]);
        self.follows_caret &= !is_added;
        is_added
    }

    pub fn step_glide(&mut self, elapsed: Duration, max_scroll: [i32; 2]) {
        let axis = self.get_scroll_axis();
        self.glide
            .step(elapsed, &mut self.scroll[axis], max_scroll[axis]);
    }

    pub fn finish_glide(&mut self) -> i32 {
        self.glide.finish()
    }

    pub fn has_glide(&self) -> bool {
        self.glide.is_active()
    }

    /// The scroll on the axis the field scrolls where its glide comes to rest, before `[0, max_scroll]` cuts it.
    pub fn calculate_scroll_destination(&self) -> i32 {
        self.glide
            .calculate_destination(self.scroll[self.get_scroll_axis()])
    }

    /// Lets the caret leave the view until it moves again, which a drag past an edge of a field needs, because it scrolls the text by time and a scroll that followed the caret would jump to it on every step.
    pub fn stop_following_caret(&mut self) {
        self.follows_caret = false;
    }

    pub fn take_change(&mut self) -> bool {
        mem::take(&mut self.has_changed)
    }

    /// A field that turns masked drops its composition, so the solver never draws the composed text of a password.
    pub fn sync(
        &mut self,
        text: &str,
        max_bytes: usize,
        is_multiline: bool,
        is_masked: bool,
        keeps_text: bool,
    ) {
        self.max_bytes = max_bytes;
        self.is_multiline = is_multiline;
        if is_masked != self.is_masked {
            self.unit = TextUnit::Char;
        }
        self.is_masked = is_masked;
        if is_masked {
            self.preedit.clear();
        }
        if keeps_text {
            let len = self.text.floor_char_boundary(max_bytes);
            if len < self.text.len() {
                self.text.truncate(len);
                self.caret = self.caret.min(len);
                self.anchor = self.anchor.map(|anchor| anchor.min(len));
                self.unit = TextUnit::Char;
            }
        } else if self.text != text {
            self.text.replace_range(.., text);
            self.caret = text.floor_char_boundary(self.caret);
            self.anchor = self.anchor.map(|anchor| text.floor_char_boundary(anchor));
            self.unit = TextUnit::Char;
        }
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.text.len();
        self.unit = TextUnit::Char;
    }

    /// The text a copy or a cut takes, which a masked field keeps to itself.
    pub fn get_selected_text(&self) -> Option<&str> {
        if self.is_masked {
            return None;
        }
        let range = self.get_selection()?;
        Some(&self.text[range])
    }

    pub fn insert(&mut self, typed: &str) {
        let range = self.get_selection().unwrap_or(self.caret..self.caret);
        let free = self.max_bytes.saturating_sub(self.text.len() - range.len());
        self.replace(range, &typed[..typed.floor_char_boundary(free)]);
    }

    /// Keeps the line breaks of a field of many lines as `\n`, turns a tab and an inner line break of a field of one line into a space, and drops the line breaks that end the text of one line and every other control character.
    pub fn paste(&mut self, text: &str) {
        let is_multiline = self.is_multiline;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = if is_multiline {
            text.as_str()
        } else {
            text.trim_end_matches('\n')
        };
        let kept: String = (text.chars())
            .filter_map(|ch| match ch {
                '\n' if is_multiline => Some(ch),
                '\n' | '\t' => Some(' '),
                _ => (!ch.is_control()).then_some(ch),
            })
            .collect();
        self.insert(&kept);
    }

    pub fn apply_ime(&mut self, ime: &Ime) -> bool {
        match ime {
            Ime::Preedit(..) if self.is_masked => return false,
            Ime::Preedit(text, _) => self.preedit.replace_range(.., text),
            Ime::Commit(text) => {
                self.preedit.clear();
                self.paste(text);
            }
            Ime::Disabled => self.preedit.clear(),
            Ime::Enabled => return false,
        }
        true
    }

    pub fn place_caret(&mut self, byte: usize, extends_selection: bool) {
        let to = self.text.floor_char_boundary(byte);
        self.move_caret(to, extends_selection);
    }

    /// Places the caret at `drawn_byte` of the text the solver draws, and keeps `desired_x` for the next move up or down, so a
    /// column of moves does not drift left on short lines.
    pub fn place_caret_on_line(
        &mut self,
        drawn_byte: usize,
        desired_x: Option<i32>,
        extends_selection: bool,
    ) {
        self.place_caret(self.to_text_byte(drawn_byte), extends_selection);
        self.desired_x = desired_x;
    }

    /// Places the caret at `drawn_byte` of the text the solver draws. A masked text selects a word as its whole line, so a
    /// double click and its drag never show where the spaces of a password are.
    pub fn place_caret_by_unit(&mut self, drawn_byte: usize, pressed_unit: Option<TextUnit>) {
        let byte = self.text.floor_char_boundary(self.to_text_byte(drawn_byte));
        let pressed_unit = pressed_unit.map(|unit| match unit {
            TextUnit::Word if self.is_masked => TextUnit::Line,
            unit => unit,
        });
        match pressed_unit {
            Some(TextUnit::Char) => self.move_caret(byte, false),
            Some(unit) => {
                let origin = find_unit_range(&self.text, byte, unit);
                self.select_range(origin.start, origin.end);
                self.unit = unit;
                self.unit_origin = [origin.start, origin.end];
            }
            None if self.unit == TextUnit::Char => self.move_caret(byte, true),
            None => {
                let target = find_unit_range(&self.text, byte, self.unit);
                let [anchor, caret] =
                    extend_unit_selection(self.unit_origin, [target.start, target.end]);
                self.select_range(anchor, caret);
            }
        }
    }

    pub fn apply_key(
        &mut self,
        event: &KeyEvent,
        is_shortcut: bool,
        extends_selection: bool,
    ) -> bool {
        let [find_start, find_next_start] = self.find_word_moves();
        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => {
                let to = match self.get_selection() {
                    Some(selection) if !extends_selection => selection.start,
                    _ if is_shortcut => find_start(&self.text, self.caret),
                    _ => find_previous_char(&self.text, self.caret),
                };
                self.move_caret(to, extends_selection);
            }
            Key::Named(NamedKey::ArrowRight) => {
                let to = match self.get_selection() {
                    Some(selection) if !extends_selection => selection.end,
                    _ if is_shortcut => find_next_start(&self.text, self.caret),
                    _ => find_next_char(&self.text, self.caret),
                };
                self.move_caret(to, extends_selection);
            }
            Key::Named(NamedKey::Home) => self.move_caret(0, extends_selection),
            Key::Named(NamedKey::End) => self.move_caret(self.text.len(), extends_selection),
            Key::Named(NamedKey::Backspace) if is_shortcut => self.delete_to(find_start),
            Key::Named(NamedKey::Backspace) => self.delete_to(find_previous_char),
            Key::Named(NamedKey::Delete) if is_shortcut => self.delete_to(find_next_start),
            Key::Named(NamedKey::Delete) => self.delete_to(find_next_char),
            _ if is_shortcut => return false,
            _ => {
                let Some(typed) = event
                    .text
                    .as_deref()
                    .filter(|text| !text.chars().any(char::is_control))
                else {
                    return false;
                };
                self.insert(typed);
            }
        }
        true
    }

    // A masked text is one word, so a move or a delete by word never shows where the spaces of a password are
    fn find_word_moves(&self) -> [fn(&str, usize) -> usize; 2] {
        if self.is_masked {
            [find_text_start, find_text_end]
        } else {
            [find_word_start, find_next_word_start]
        }
    }

    fn to_drawn_byte(&self, byte: usize) -> usize {
        if !self.is_masked {
            return byte;
        }
        let head = &self.text[..self.text.floor_char_boundary(byte)];
        head.chars().count() * MASK_CHAR.len_utf8()
    }

    fn to_text_byte(&self, drawn_byte: usize) -> usize {
        if !self.is_masked {
            return drawn_byte;
        }
        let index = drawn_byte / MASK_CHAR.len_utf8();
        (self.text.char_indices())
            .nth(index)
            .map_or(self.text.len(), |(start, _)| start)
    }

    fn get_selection(&self) -> Option<Range<usize>> {
        let anchor = self.anchor?;
        (anchor != self.caret).then(|| anchor.min(self.caret)..anchor.max(self.caret))
    }

    fn move_caret(&mut self, to: usize, extends_selection: bool) {
        if extends_selection {
            self.anchor.get_or_insert(self.caret);
        } else {
            self.anchor = None;
        }
        self.caret = to;
        self.follow_caret();
        self.desired_x = None;
        self.unit = TextUnit::Char;
    }

    fn select_range(&mut self, anchor: usize, caret: usize) {
        self.anchor = Some(anchor);
        self.caret = caret;
        self.follow_caret();
        self.desired_x = None;
    }

    fn delete_to(&mut self, find_end: fn(&str, usize) -> usize) {
        let end = find_end(&self.text, self.caret);
        let range = self.get_selection();
        self.replace(
            range.unwrap_or(self.caret.min(end)..self.caret.max(end)),
            "",
        );
    }

    fn replace(&mut self, range: Range<usize>, typed: &str) {
        self.caret = range.start + typed.len();
        self.anchor = None;
        self.unit = TextUnit::Char;
        self.follow_caret();
        self.desired_x = None;
        self.has_changed |= !range.is_empty() || !typed.is_empty();
        self.text.replace_range(range, typed);
    }

    // A caret that moves wins over a glide of the scroll, so typing, an arrow or a click in the field stops it
    fn follow_caret(&mut self) {
        self.follows_caret = true;
        self.glide = Glide::default();
    }

    fn get_scroll_axis(&self) -> usize {
        usize::from(self.is_multiline)
    }
}

#[derive(Copy, Clone, PartialEq, Debug)]
pub enum TextUnit {
    Char,
    Word,
    Line,
}

pub fn find_unit_range(text: &str, byte: usize, unit: TextUnit) -> Range<usize> {
    let byte = text.floor_char_boundary(byte);
    match unit {
        TextUnit::Char => byte..byte,
        TextUnit::Line => {
            let start = text[..byte].rfind('\n').map_or(0, |index| index + 1);
            let end = text[byte..]
                .find('\n')
                .map_or(text.len(), |index| byte + index);
            start..end
        }
        TextUnit::Word => {
            let Some(ch) = text[byte..].chars().next() else {
                return byte..byte;
            };
            let is_same_unit: fn(char) -> bool = if is_word_char(ch) {
                is_word_char
            } else if is_gap_char(ch) {
                is_gap_char
            } else {
                return byte..byte + ch.len_utf8();
            };
            let start = text[..byte]
                .char_indices()
                .rev()
                .take_while(|&(_, ch)| is_same_unit(ch))
                .last()
                .map_or(byte, |(index, _)| index);
            let end = text[byte..]
                .find(|ch| !is_same_unit(ch))
                .map_or(text.len(), |index| byte + index);
            start..end
        }
    }
}

pub fn extend_unit_selection<T: Ord + Copy>(origin: [T; 2], target: [T; 2]) -> [T; 2] {
    if target[0] < origin[0] {
        [origin[1], target[0]]
    } else {
        [origin[0], target[1].max(origin[1])]
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_gap_char(ch: char) -> bool {
    ch.is_whitespace() && ch != '\n'
}

fn find_previous_char(text: &str, index: usize) -> usize {
    text[..index]
        .char_indices()
        .next_back()
        .map_or(0, |(start, _)| start)
}

fn find_next_char(text: &str, index: usize) -> usize {
    text[index..]
        .chars()
        .next()
        .map_or(index, |ch| index + ch.len_utf8())
}

fn find_text_start(_text: &str, _index: usize) -> usize {
    0
}

fn find_text_end(text: &str, _index: usize) -> usize {
    text.len()
}

fn find_word_start(text: &str, index: usize) -> usize {
    let head = text[..index].trim_end_matches(WORD_SEPARATORS);
    head.rfind(WORD_SEPARATORS)
        .map_or(0, |separator| separator + 1)
}

fn find_next_word_start(text: &str, index: usize) -> usize {
    let tail = &text[index..];
    let word_end = tail.find(WORD_SEPARATORS).unwrap_or(tail.len());
    let after_word = &tail[word_end..];
    let separators = after_word.len() - after_word.trim_start_matches(WORD_SEPARATORS).len();
    index + word_end + separators
}

#[cfg(test)]
mod tests {
    use super::*;

    // Catches a caret or word jump that lands inside a multi-byte character and panics on the slice.
    #[test]
    fn a_greek_path_moves_selects_and_edits_on_character_boundaries() {
        let mut edit = TextEdit::new("C:\\έργα\\nak\\δοκιμή.nak", usize::MAX, false, false);
        assert_eq!(edit.caret, 32);

        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 29);
        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 16);
        edit.move_caret(find_next_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 29);
        edit.move_caret(16, false);
        for _ in 0..2 {
            edit.move_caret(find_next_char(&edit.text, edit.caret), true);
        }
        assert_eq!(edit.get_selection(), Some(16..20));
        edit.insert("ΔΟΚ");
        assert_eq!(edit.caret, 22);
        edit.delete_to(find_previous_char);
        assert_eq!(edit.text, "C:\\έργα\\nak\\ΔΟκιμή.nak");
        assert_eq!(edit.caret, 20);
        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 16);
    }

    // Catches an insertion that grows the guest buffer past its capacity or cuts a character in half, which Pass 0 rejects and fails the guest, a text the guest wrote that comes back to it as an edit, and a caret or anchor left inside a character or past the end once the guest rewrites its buffer, and a paste that glues the words of a field of one line together.
    #[test]
    fn a_field_copy_stays_inside_the_capacity_and_the_text_the_guest_holds() {
        let mut edit = TextEdit::new("αβ", 7, false, false);
        edit.place_caret(4, false);
        edit.insert("γδε");
        assert_eq!(edit.text, "αβγ");
        assert!(edit.take_change());

        edit.sync("abcd", 7, false, false, false);
        assert!(!edit.take_change());
        edit.place_caret(1, true);
        edit.sync("αx", 7, false, false, false);
        assert_eq!((edit.caret, edit.anchor), (0, Some(3)));
        edit.paste("a\tb\r\nc\n");
        assert_eq!(edit.text, "a b c");
    }

    // Catches a password whose caret or anchor reach the solver as bytes of its text, a byte of the bullets that lands inside
    // a character, a move or a delete by word and a double click or its drag that show where the spaces are, and a selection,
    // a preedit or a field turned masked that hands the text to a copy, a cut or the IME.
    #[test]
    fn a_password_crosses_into_the_solver_as_bullets_and_keeps_its_text_from_copy_words_and_the_ime()
     {
        let bullet = MASK_CHAR.len_utf8();
        let mut edit = TextEdit::new("aé😀 b", usize::MAX, false, true);
        let focus = edit.to_focused_field(1);
        assert_eq!((focus.caret, focus.anchor), (5 * bullet, 0));
        assert_eq!(edit.get_selected_text(), None);

        edit.place_caret_by_unit(2 * bullet + 1, Some(TextUnit::Char));
        assert_eq!(edit.caret, 3);
        edit.place_caret_by_unit(bullet, Some(TextUnit::Word));
        assert_eq!(edit.get_selection(), Some(0..9));
        edit.place_caret_by_unit(2 * bullet, None);
        assert_eq!(edit.get_selection(), Some(0..9));

        let [find_start, find_next_start] = edit.find_word_moves();
        edit.place_caret(8, false);
        edit.move_caret(find_start(&edit.text, edit.caret), true);
        assert_eq!(edit.get_selection(), Some(0..8));
        edit.place_caret(1, false);
        assert_eq!(find_next_start(&edit.text, edit.caret), 9);
        edit.delete_to(find_next_start);
        edit.delete_to(find_start);
        assert_eq!(edit.text, "");

        assert!(!edit.apply_ime(&Ime::Preedit("ab".to_owned(), None)));
        edit.apply_ime(&Ime::Commit("ab".to_owned()));
        assert_eq!((edit.text.as_str(), edit.get_preedit()), ("ab", ""));

        let mut shown = TextEdit::new("ab cd", usize::MAX, false, false);
        shown.apply_ime(&Ime::Preedit("x".to_owned(), None));
        shown.place_caret_by_unit(1, Some(TextUnit::Word));
        shown.sync("ab cd", usize::MAX, false, true, false);
        assert_eq!((shown.get_preedit(), shown.unit), ("", TextUnit::Char));
    }
}
