#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::mem;
use std::ops::Range;
use std::time::{Duration, Instant};

use winit::event::{Ime, KeyEvent};
use winit::keyboard::{Key, NamedKey};

use crate::layout::{FocusedField, MASK_CHAR};
use crate::scale::rescale_device_px;
use crate::scroll::Glide;

const WORD_SEPARATORS: [char; 12] = [' ', '\t', '\r', '\n', '\\', '/', '.', '#', '?', '=', '&', ':'];
const HISTORY_BYTES: usize = 1 << 20;
const TYPING_PAUSE: Duration = Duration::from_secs(1);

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
    is_read_only  : bool,
    has_changed   : bool,
    preedit       : String,
    history       : History,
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
            is_read_only: false,
            has_changed: false,
            preedit: String::new(),
            history: History::default(),
        }
    }

    pub fn text(&self) -> &str {
        &self.text
    }

    pub fn preedit(&self) -> &str {
        &self.preedit
    }

    #[cfg(test)]
    pub fn caret(&self) -> usize {
        self.caret
    }

    pub fn desired_x(&self) -> Option<i32> {
        self.desired_x
    }

    pub fn selection_unit(&self) -> TextUnit {
        self.unit
    }

    pub fn is_multiline(&self) -> bool {
        self.is_multiline
    }

    pub fn is_masked(&self) -> bool {
        self.is_masked
    }

    pub fn is_read_only(&self) -> bool {
        self.is_read_only
    }

    /// A read only field keeps its text through every key, paste and IME event, and drops its composition and its undo
    /// edits, so an undo does not change it either.
    pub fn set_read_only(&mut self, is_read_only: bool) {
        self.is_read_only = is_read_only;
        if is_read_only {
            self.preedit.clear();
            self.history = History::default();
        }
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

    /// Scrolls a field on the axis it scrolls, the lines of a multi-line field and a field of one line sideways, inside
    /// `[0, max_scroll]` of that axis. The caret may leave the view until it moves again. Returns whether the text moved.
    pub fn scroll_by(&mut self, delta_px: i32, max_scroll: [i32; 2]) -> bool {
        let axis = self.scroll_axis();
        let scroll = &mut self.scroll[axis];
        let target = scroll.saturating_sub(delta_px).clamp(0, max_scroll[axis]);
        if target == *scroll {
            return false;
        }
        *scroll = target;
        self.follows_caret = false;
        true
    }

    /// Adds `delta_px` to the glide of the axis the field scrolls while its text can move that way, and lets the caret
    /// leave the view until it moves again.
    pub fn glide_by(&mut self, delta_px: i32, max_scroll: [i32; 2]) -> bool {
        let axis = self.scroll_axis();
        let is_added = self.glide.add(delta_px, self.scroll[axis], max_scroll[axis]);
        self.follows_caret &= !is_added;
        is_added
    }

    pub fn advance_glide(&mut self, elapsed: Duration, max_scroll: [i32; 2]) {
        let axis = self.scroll_axis();
        self.glide.step(elapsed, &mut self.scroll[axis], max_scroll[axis]);
    }

    pub fn finish_glide(&mut self) -> i32 {
        self.glide.finish()
    }

    pub fn has_glide(&self) -> bool {
        self.glide.is_active()
    }

    /// The scroll on the axis the field scrolls where its glide comes to rest, before `[0, max_scroll]` cuts it.
    pub fn calculate_scroll_destination(&self) -> i32 {
        self.glide.calculate_destination(self.scroll[self.scroll_axis()])
    }

    /// Lets the caret leave the view until it moves again, which a drag past an edge of a field needs, because it
    /// scrolls the text by time and a scroll that followed the caret would jump to it on every step.
    pub fn stop_following_caret(&mut self) {
        self.follows_caret = false;
    }

    pub fn take_change(&mut self) -> bool {
        mem::take(&mut self.has_changed)
    }

    /// A field that turns masked drops its composition, so the solver never draws the composed text of a password. A
    /// text the guest wrote, a new capacity or a new line mode drops the undo edits, so an undo never puts back a text
    /// the buffer cannot hold.
    pub fn sync(&mut self, text: &str, max_bytes: usize, is_multiline: bool, is_masked: bool, keeps_text: bool) {
        if max_bytes != self.max_bytes || is_multiline != self.is_multiline {
            self.history = History::default();
        }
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
            let len = floor_line_end(&self.text, max_bytes);
            if len < self.text.len() {
                self.text.truncate(len);
                self.caret = self.caret.min(len);
                self.anchor = self.anchor.map(|anchor| anchor.min(len));
                self.unit = TextUnit::Char;
            }
        } else if self.text != text {
            let after = &self.text[self.caret..];
            let prefix = common_char_prefix(&self.text[..self.caret], text);
            let caret = if !after.is_empty() && text[prefix..].ends_with(after) {
                text.len() - after.len()
            } else {
                self.caret
            };
            self.caret = floor_line_end(text, caret);
            self.text.replace_range(.., text);
            self.anchor = self.anchor.map(|anchor| floor_line_end(text, anchor));
            self.unit = TextUnit::Char;
            self.history = History::default();
        }
    }

    pub fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.text.len();
        self.unit = TextUnit::Char;
        self.history.open_kind = None;
    }

    /// The text a copy or a cut takes, which a masked field keeps to itself.
    pub fn selected_text(&self) -> Option<&str> {
        if self.is_masked {
            return None;
        }
        let range = self.selection()?;
        Some(&self.text[range])
    }

    /// Types `typed`, which joins the undo edit of the text typed right before it.
    pub fn insert(&mut self, typed: &str) {
        self.insert_with(typed, Some(EditKind::Typing));
    }

    /// Keeps the tabs and the line breaks of a field of many lines, the breaks as `\n`. In a field of one line a tab and an
    /// inner line break become a space, and the line breaks at the end of the text go. Every other control character is
    /// dropped. A paste is one undo edit.
    pub fn paste(&mut self, text: &str) {
        let kept = self.filter_pasted_text(text);
        self.insert_with(&kept, None);
    }

    /// Deletes the selection as one undo edit, which a cut needs.
    pub fn delete_selection(&mut self) {
        if let Some(range) = self.selection() {
            self.replace(range, "", None);
        }
    }

    /// Puts back the text and the selection from before the last undo edit.
    pub fn undo(&mut self) -> bool {
        let Some(edit) = self.history.undo.pop_back() else {
            return false;
        };
        self.splice(edit.start..edit.start + edit.inserted.len(), &edit.removed);
        self.caret = edit.caret_before;
        self.anchor = edit.anchor_before;
        self.preedit.clear();
        self.history.redo.push(edit);
        self.history.open_kind = None;
        true
    }

    /// Puts back the text of the last undone edit, with the caret after it.
    pub fn redo(&mut self) -> bool {
        let Some(edit) = self.history.redo.pop() else {
            return false;
        };
        self.splice(edit.start..edit.start + edit.removed.len(), &edit.inserted);
        self.preedit.clear();
        self.history.undo.push_back(edit);
        self.history.open_kind = None;
        true
    }

    /// Takes the undo and redo steps of `left`, the edit the field held before the focus left it, when its text, capacity
    /// and line mode are the ones of this edit, so an undo does not put back a text the buffer cannot hold.
    pub fn take_history(&mut self, left: TextEdit) {
        let is_same_field =
            left.text == self.text && left.max_bytes == self.max_bytes && left.is_multiline == self.is_multiline;
        if is_same_field {
            self.history = left.history;
            self.history.open_kind = None;
        }
    }

    pub fn can_undo(&self) -> bool {
        !self.history.undo.is_empty()
    }

    pub fn can_redo(&self) -> bool {
        !self.history.redo.is_empty()
    }

    pub fn has_history(&self) -> bool {
        !self.history.undo.is_empty() || !self.history.redo.is_empty()
    }

    /// The time of the key or the IME event applied next. An edit that comes `TYPING_PAUSE` or more after the edit before it
    /// starts a new undo edit.
    pub fn note_input_time(&mut self, now: Instant) {
        self.history.input_at = Some(now);
    }

    pub fn apply_ime(&mut self, ime: &Ime) -> bool {
        match ime {
            Ime::Preedit(..) | Ime::Commit(..) if self.is_read_only => return false,
            Ime::Preedit(..) if self.is_masked => return false,
            Ime::Preedit(text, _) => self.preedit.replace_range(.., text),
            Ime::Commit(text) => {
                self.preedit.clear();
                let kept = self.filter_pasted_text(text);
                self.insert_with(&kept, Some(EditKind::Typing));
            }
            Ime::Disabled => self.preedit.clear(),
            Ime::Enabled => return false,
        }
        true
    }

    pub fn place_caret(&mut self, byte: usize, extends_selection: bool) {
        let to = floor_line_end(&self.text, byte);
        self.move_caret(to, extends_selection);
    }

    /// Places the caret at `drawn_byte` of the text the solver draws, and keeps `desired_x` for the next move up or down, so a
    /// column of moves does not drift left on short lines.
    pub fn place_caret_on_line(&mut self, drawn_byte: usize, desired_x: Option<i32>, extends_selection: bool) {
        self.place_caret(self.to_text_byte(drawn_byte), extends_selection);
        self.desired_x = desired_x;
    }

    /// Places the caret at `drawn_byte` of the text the solver draws. A masked text selects a word as its whole line, so a
    /// double click and its drag never show where the spaces of a password are.
    pub fn place_caret_by_unit(&mut self, drawn_byte: usize, pressed_unit: Option<TextUnit>) {
        let byte = floor_line_end(&self.text, self.to_text_byte(drawn_byte));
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
                let [anchor, caret] = extend_unit_selection(self.unit_origin, [target.start, target.end]);
                self.select_range(anchor, caret);
            }
        }
    }

    pub fn apply_key(&mut self, event: &KeyEvent, is_shortcut: bool, extends_selection: bool) -> bool {
        let [find_start, find_next_start] = self.find_word_moves();
        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => {
                let to = match self.selection() {
                    Some(selection) if !extends_selection => selection.start,
                    _ if is_shortcut => find_start(&self.text, self.caret),
                    _ => find_previous_char(&self.text, self.caret),
                };
                self.move_caret(to, extends_selection);
            }
            Key::Named(NamedKey::ArrowRight) => {
                let to = match self.selection() {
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
                let Some(typed) = event.text.as_deref().filter(|text| !text.chars().any(char::is_control)) else {
                    return false;
                };
                self.insert(typed);
            }
        }
        true
    }

    fn insert_with(&mut self, typed: &str, kind: Option<EditKind>) {
        let range = self.selection().unwrap_or(self.caret..self.caret);
        let free = self.max_bytes.saturating_sub(self.text.len() - range.len());
        self.replace(range, &typed[..typed.floor_char_boundary(free)], kind);
    }

    fn filter_pasted_text(&self, text: &str) -> String {
        let is_multiline = self.is_multiline;
        let text = text.replace("\r\n", "\n").replace('\r', "\n");
        let text = if is_multiline {
            text.as_str()
        } else {
            text.trim_end_matches('\n')
        };
        (text.chars())
            .filter_map(|ch| match ch {
                '\n' | '\t' if is_multiline => Some(ch),
                '\n' | '\t' => Some(' '),
                _ => (!ch.is_control()).then_some(ch),
            })
            .collect()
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

    fn selection(&self) -> Option<Range<usize>> {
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
        self.history.open_kind = None;
    }

    fn select_range(&mut self, anchor: usize, caret: usize) {
        self.anchor = Some(anchor);
        self.caret = caret;
        self.follow_caret();
        self.desired_x = None;
        self.history.open_kind = None;
    }

    fn delete_to(&mut self, find_end: fn(&str, usize) -> usize) {
        match self.selection() {
            Some(range) => self.replace(range, "", None),
            None => {
                let end = find_end(&self.text, self.caret);
                let range = self.caret.min(end)..self.caret.max(end);
                self.replace(range, "", Some(EditKind::Deleting));
            }
        }
    }

    fn replace(&mut self, range: Range<usize>, typed: &str, kind: Option<EditKind>) {
        if self.is_read_only {
            return;
        }
        if !range.is_empty() || !typed.is_empty() {
            let edit = Edit {
                start: range.start,
                removed: self.text[range.clone()].to_owned(),
                inserted: typed.to_owned(),
                caret_before: self.caret,
                anchor_before: self.anchor,
            };
            self.history.record(edit, kind);
        }
        self.splice(range, typed);
    }

    fn splice(&mut self, range: Range<usize>, typed: &str) {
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

    fn scroll_axis(&self) -> usize {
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
    let byte = floor_line_end(text, byte);
    match unit {
        TextUnit::Char => byte..byte,
        TextUnit::Line => {
            let start = text[..byte].rfind('\n').map_or(0, |index| index + 1);
            let end = text[byte..].find('\n').map_or(text.len(), |index| byte + index);
            start..floor_line_end(text, end)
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
                return byte..find_next_char(text, byte);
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

pub fn find_next_char(text: &str, index: usize) -> usize {
    let rest = &text[index..];
    if rest.starts_with("\r\n") {
        return index + 2;
    }
    rest.chars().next().map_or(index, |ch| index + ch.len_utf8())
}

pub fn extend_unit_selection<T: Ord + Copy>(origin: [T; 2], target: [T; 2]) -> [T; 2] {
    if target[0] < origin[0] {
        [origin[1], target[0]]
    } else {
        [origin[0], target[1].max(origin[1])]
    }
}

#[derive(Copy, Clone, PartialEq)]
enum EditKind {
    Typing,
    Deleting,
}

#[rustfmt::skip]
struct Edit {
    start         : usize,
    removed       : String,
    inserted      : String,
    caret_before  : usize,
    anchor_before : Option<usize>,
}

impl Edit {
    fn calculate_bytes(&self) -> usize {
        mem::size_of::<Self>() + self.removed.len() + self.inserted.len()
    }

    fn join(&mut self, next: &Edit, kind: EditKind) -> bool {
        let is_delete = next.inserted.is_empty() && self.inserted.is_empty();
        match kind {
            EditKind::Typing if next.removed.is_empty() && next.start == self.start + self.inserted.len() => {
                self.inserted.push_str(&next.inserted);
            }
            EditKind::Deleting if is_delete && next.start + next.removed.len() == self.start => {
                self.removed.insert_str(0, &next.removed);
                self.start = next.start;
            }
            EditKind::Deleting if is_delete && next.start == self.start => {
                self.removed.push_str(&next.removed);
            }
            _ => return false,
        }
        true
    }
}

#[rustfmt::skip]
#[derive(Default)]
struct History {
    undo      : VecDeque<Edit>,
    redo      : Vec<Edit>,
    bytes     : usize,
    open_kind : Option<EditKind>,
    input_at  : Option<Instant>,
    edit_at   : Option<Instant>,
}

impl History {
    fn record(&mut self, edit: Edit, kind: Option<EditKind>) {
        let is_paused = match (self.input_at, self.edit_at) {
            (Some(input_at), Some(edit_at)) => input_at.saturating_duration_since(edit_at) >= TYPING_PAUSE,
            _ => false,
        };
        self.edit_at = self.input_at;
        let dropped: usize = self.redo.drain(..).map(|edit| edit.calculate_bytes()).sum();
        self.bytes -= dropped;
        let joined_kind = kind.filter(|&kind| !is_paused && self.open_kind == Some(kind));
        let last = self.undo.back_mut();
        let is_joined = joined_kind.zip(last).is_some_and(|(kind, last)| last.join(&edit, kind));
        if is_joined {
            self.bytes += edit.removed.len() + edit.inserted.len();
        } else {
            self.bytes += edit.calculate_bytes();
            self.undo.push_back(edit);
        }
        self.open_kind = kind;
        while self.bytes > HISTORY_BYTES
            && let Some(oldest) = self.undo.pop_front()
        {
            self.bytes -= oldest.calculate_bytes();
        }
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric() || ch == '_'
}

fn is_gap_char(ch: char) -> bool {
    ch.is_whitespace() && !matches!(ch, '\r' | '\n')
}

// The last char boundary of `text` up to `byte` that does not split a Windows line end.
fn floor_line_end(text: &str, byte: usize) -> usize {
    let byte = text.floor_char_boundary(byte);
    byte - usize::from(text[byte..].starts_with('\n') && text[..byte].ends_with('\r'))
}

fn find_previous_char(text: &str, index: usize) -> usize {
    (text[..index].char_indices().next_back()).map_or(0, |(start, _)| floor_line_end(text, start))
}

fn find_text_start(_text: &str, _index: usize) -> usize {
    0
}

fn find_text_end(text: &str, _index: usize) -> usize {
    text.len()
}

fn find_word_start(text: &str, index: usize) -> usize {
    let head = text[..index].trim_end_matches(WORD_SEPARATORS);
    head.rfind(WORD_SEPARATORS).map_or(0, |separator| separator + 1)
}

fn find_next_word_start(text: &str, index: usize) -> usize {
    let tail = &text[index..];
    let word_end = tail.find(WORD_SEPARATORS).unwrap_or(tail.len());
    let after_word = &tail[word_end..];
    let separators = after_word.len() - after_word.trim_start_matches(WORD_SEPARATORS).len();
    index + word_end + separators
}

fn common_char_prefix(a: &str, b: &str) -> usize {
    let mut prefix = 0;
    for (ca, cb) in a.chars().zip(b.chars()) {
        if ca != cb {
            break;
        }
        prefix += ca.len_utf8();
    }
    prefix
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sync_keeps_caret_before_unchanged_tail_when_guest_filters_input() {
        let mut edit = TextEdit::new("1234", 32, false, false);
        edit.anchor = None;
        edit.caret = 2;
        edit.insert("a");
        assert_eq!(edit.text, "12a34");
        assert_eq!(edit.caret, 3);
        edit.sync("1234", 32, false, false, false);
        assert_eq!(edit.text, "1234");
        assert_eq!(edit.caret, 2);

        let mut dup = TextEdit::new("1111", 32, false, false);
        dup.anchor = None;
        dup.caret = 2;
        dup.insert("a9b");
        assert_eq!(dup.text, "11a9b11");
        assert_eq!(dup.caret, 5);
        dup.sync("11911", 32, false, false, false);
        assert_eq!(dup.text, "11911");
        assert_eq!(dup.caret, 3);

        let mut start = TextEdit::new("12", 32, false, false);
        start.anchor = None;
        start.caret = 0;
        start.insert("a");
        start.sync("12", 32, false, false, false);
        assert_eq!(start.caret, 0);

        let mut end = TextEdit::new("12", 32, false, false);
        end.anchor = None;
        end.caret = 2;
        end.insert("a");
        end.sync("12", 32, false, false, false);
        assert_eq!(end.caret, 2);

        let mut greek = TextEdit::new("αβγ", 32, false, false);
        greek.anchor = None;
        greek.caret = "α".len();
        greek.insert("x");
        greek.sync("αβγ", 32, false, false, false);
        assert_eq!(greek.caret, "α".len());
    }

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
        assert_eq!(edit.selection(), Some(16..20));
        edit.insert("ΔΟΚ");
        assert_eq!(edit.caret, 22);
        edit.delete_to(find_previous_char);
        assert_eq!(edit.text, "C:\\έργα\\nak\\ΔΟκιμή.nak");
        assert_eq!(edit.caret, 20);
        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 16);
    }

    // Catches a caret landing between `\r` and `\n` (where typing would leave a lone `\r` in a line), word moves stopping
    // on blank Windows lines, and guest text sync or capacity truncation splitting `\r\n`.
    #[test]
    fn a_windows_line_end_is_one_character_for_the_caret() {
        let text = "ab  \r\n\r\ncd";
        assert_eq!([6, 8].map(|at| find_previous_char(text, at)), [4, 6]);
        assert_eq!([4, 6].map(|at| find_next_char(text, at)), [6, 8]);
        assert_eq!([find_word_start(text, 8), find_next_word_start(text, 0)], [0, 8]);
        let words = [3, 5, 6].map(|byte| find_unit_range(text, byte, TextUnit::Word));
        assert_eq!(words, [2..4, 4..6, 6..8]);
        let lines = [1, 6, 9].map(|byte| find_unit_range(text, byte, TextUnit::Line));
        assert_eq!(lines, [0..4, 6..6, 8..10]);

        let mut edit = TextEdit::new(text, usize::MAX, true, false);
        edit.place_caret(5, false);
        assert_eq!(edit.caret, 4);
        edit.place_caret_by_unit(7, Some(TextUnit::Char));
        assert_eq!(edit.caret, 6);

        for (caret, written) in [(1, "a\r\nb"), (2, "a\r\nc")] {
            let mut edit = TextEdit::new("a\nb", usize::MAX, true, false);
            edit.place_caret(2, false);
            edit.place_caret(caret, true);
            edit.sync(written, usize::MAX, true, false, false);
            assert_eq!((edit.caret, edit.anchor), (1, Some(1)), "{written:?}");
        }
        let mut cut = TextEdit::new("a\r\nb", usize::MAX, true, false);
        cut.sync("", 2, true, false, true);
        assert_eq!(cut.text, "a");
    }

    // Catches an insertion that grows the guest buffer past its capacity or cuts a character in half, which Pass 0
    // rejects and fails the guest, a text the guest wrote that comes back to it as an edit, and a caret or anchor
    // left inside a character or past the end once the guest rewrites its buffer, and a paste that glues the words of
    // a field of one line together.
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

    // Catches pasted code or a text of the IME that loses its tabs in a field of many lines, and a tab that a move by word
    // takes as a letter
    #[test]
    fn a_field_of_many_lines_keeps_the_tabs_of_a_paste_and_a_move_by_word_stops_at_them() {
        let mut edit = TextEdit::new("", usize::MAX, true, false);
        edit.paste("if a {\r\n\tb\tcd\0\r\n}\r\n");
        assert_eq!(edit.text, "if a {\n\tb\tcd\n}\n");
        edit.apply_ime(&Ime::Commit("\tx".to_owned()));
        assert!(edit.text.ends_with("}\n\tx"));
        assert_eq!(find_word_start("b\tcd", 4), 2);
        assert_eq!(find_next_word_start("b\tcd", 0), 2);
    }

    // Catches a password whose caret or anchor reach the solver as bytes of its text, a byte of the bullets that lands inside
    // a character, a move or a delete by word and a double click or its drag that show where the spaces are, and a selection,
    // a preedit or a field turned masked that hands the text to a copy, a cut or the IME.
    #[test]
    fn a_password_crosses_into_the_solver_as_bullets_and_keeps_its_text_from_copy_words_and_the_ime() {
        let bullet = MASK_CHAR.len_utf8();
        let mut edit = TextEdit::new("aé😀 b", usize::MAX, false, true);
        let focus = edit.to_focused_field(1);
        assert_eq!((focus.caret, focus.anchor), (5 * bullet, 0));
        assert_eq!(edit.selected_text(), None);

        edit.place_caret_by_unit(2 * bullet + 1, Some(TextUnit::Char));
        assert_eq!(edit.caret, 3);
        edit.place_caret_by_unit(bullet, Some(TextUnit::Word));
        assert_eq!(edit.selection(), Some(0..9));
        edit.place_caret_by_unit(2 * bullet, None);
        assert_eq!(edit.selection(), Some(0..9));

        let [find_start, find_next_start] = edit.find_word_moves();
        edit.place_caret(8, false);
        edit.move_caret(find_start(&edit.text, edit.caret), true);
        assert_eq!(edit.selection(), Some(0..8));
        edit.place_caret(1, false);
        assert_eq!(find_next_start(&edit.text, edit.caret), 9);
        edit.delete_to(find_next_start);
        edit.delete_to(find_start);
        assert_eq!(edit.text, "");

        assert!(!edit.apply_ime(&Ime::Preedit("ab".to_owned(), None)));
        edit.apply_ime(&Ime::Commit("ab".to_owned()));
        assert_eq!((edit.text.as_str(), edit.preedit()), ("ab", ""));

        let mut shown = TextEdit::new("ab cd", usize::MAX, false, false);
        shown.apply_ime(&Ime::Preedit("x".to_owned(), None));
        shown.place_caret_by_unit(1, Some(TextUnit::Word));
        shown.sync("ab cd", usize::MAX, false, true, false);
        assert_eq!((shown.preedit(), shown.unit), ("", TextUnit::Char));
    }

    // Catches typing, an IME commit or a run of deletes that undo a character at a time, a preedit that leaves an edit,
    // a caret move, a paste, a change between typing and deleting or a pause that leave typing joined, and a Shift
    // during a pause that keeps typing joined.
    #[test]
    fn typing_and_deleting_undo_as_runs_that_end_on_a_move_a_paste_a_change_of_kind_and_a_pause() {
        let start = Instant::now();
        let mut edit = TextEdit::new("", usize::MAX, true, false);
        edit.note_input_time(start);
        edit.insert("a");
        edit.insert("b");
        edit.insert("\n");
        edit.apply_ime(&Ime::Preedit("x".to_owned(), None));
        edit.apply_ime(&Ime::Commit("cd".to_owned()));
        edit.note_input_time(start + TYPING_PAUSE);
        edit.insert("e");
        edit.note_input_time(start + TYPING_PAUSE * 3 / 2);
        edit.note_input_time(start + TYPING_PAUSE * 11 / 5);
        edit.insert("f");
        edit.insert("g");
        edit.delete_to(find_previous_char);
        edit.delete_to(find_previous_char);
        edit.move_caret(0, false);
        edit.delete_to(find_next_char);
        edit.delete_to(find_next_char);
        edit.paste("xy");
        edit.insert("z");
        edit.move_caret(3, false);
        edit.insert("w");
        assert_eq!(edit.text, "xyzw\ncde");

        let mut undone = Vec::new();
        while edit.undo() {
            undone.push(edit.text.clone());
        }
        let expected = [
            "xyz\ncde",
            "xy\ncde",
            "\ncde",
            "ab\ncde",
            "ab\ncdefg",
            "ab\ncde",
            "ab\ncd",
            "",
        ];
        assert_eq!(undone, expected);
    }

    // Catches an undo that loses the selection a delete took, a redo that leaves the caret before its text, a deleted
    // selection that joins the delete after it, an edit that does not change the text and still drops the redo edits,
    // an edit that keeps them, and an undo that leaves a preedit behind.
    #[test]
    fn an_undo_brings_back_the_selection_a_redo_the_caret_and_only_a_change_drops_the_redo() {
        let mut edit = TextEdit::new("hello world", usize::MAX, false, false);
        edit.place_caret(6, false);
        edit.place_caret(11, true);
        edit.insert("x");
        edit.insert("y");
        assert!(edit.undo());
        assert_eq!((edit.text.as_str(), edit.selection()), ("hello world", Some(6..11)));
        assert!(edit.redo());
        assert_eq!((edit.text.as_str(), edit.caret, edit.anchor), ("hello xy", 8, None));

        assert!(edit.undo());
        edit.place_caret(0, false);
        edit.delete_to(find_previous_char);
        assert!(edit.redo());
        assert!(edit.undo());
        edit.place_caret(0, false);
        edit.insert("!");
        assert!(!edit.redo());

        edit.place_caret(0, false);
        edit.place_caret(7, true);
        edit.delete_to(find_previous_char);
        edit.delete_to(find_next_char);
        assert_eq!(edit.text, "orld");
        edit.apply_ime(&Ime::Preedit("q".to_owned(), None));
        assert!(edit.undo());
        assert_eq!((edit.text.as_str(), edit.preedit()), ("world", ""));
        assert!(edit.undo());
        assert_eq!((edit.text.as_str(), edit.selection()), ("!hello world", Some(0..7)));
    }

    // Catches a history that grows past its cap after a new edit or an edit that grew, a count of bytes that keeps the
    // redo edits an edit dropped, an edit past the cap left to undo, and a text of the guest, a new capacity or a new
    // line mode that leaves edits an undo would put back, also through the history a field takes back with the focus.
    #[test]
    fn the_history_stays_under_its_cap_and_goes_when_the_guest_writes_the_text_or_the_field_changes() {
        let counted = |edit: &TextEdit| {
            let edits = edit.history.undo.iter().chain(&edit.history.redo);
            (edit.history.bytes, edits.map(Edit::calculate_bytes).sum::<usize>())
        };
        let mut edit = TextEdit::new("", usize::MAX, false, false);
        edit.paste(&"a".repeat(HISTORY_BYTES * 3 / 10));
        edit.insert(&"b".repeat(HISTORY_BYTES * 4 / 10));
        assert_eq!(edit.history.undo.len(), 2);
        edit.insert(&"c".repeat(HISTORY_BYTES * 4 / 10));
        assert_eq!(edit.history.undo.len(), 1);
        let (bytes, sum) = counted(&edit);
        assert_eq!(bytes, sum);
        assert!(bytes <= HISTORY_BYTES);

        assert!(edit.undo());
        edit.insert("d");
        assert!(edit.history.redo.is_empty());
        let (bytes, sum) = counted(&edit);
        assert_eq!(bytes, sum);
        edit.paste(&"e".repeat(HISTORY_BYTES));
        assert!(!edit.undo());
        assert_eq!(edit.history.bytes, 0);

        let mut field = TextEdit::new("ab", 8, false, false);
        field.insert("c");
        field.sync("c", 8, false, false, false);
        assert_eq!(field.history.undo.len(), 1);
        field.sync("C", 8, false, false, false);
        assert!(!field.undo());
        field.insert("d");
        field.sync("Cd", 4, false, false, true);
        assert!(!field.undo());
        field.insert("e");
        field.sync("Cde", 4, true, false, true);
        assert!(!field.undo());

        let build_left = || {
            let mut left = TextEdit::new("", 8, true, false);
            left.insert("a\nb");
            left
        };
        for (max_bytes, is_multiline, keeps) in [(8, true, true), (4, true, false), (8, false, false)] {
            let mut back = TextEdit::new("a\nb", max_bytes, is_multiline, false);
            back.take_history(build_left());
            assert_eq!(back.undo(), keeps, "{max_bytes} {is_multiline}");
        }
    }

    // Catches a word jump across a URL that skips over `#`, `?`, `=`, `&` or `:` and selects past the key or fragment.
    #[test]
    fn word_jumps_stop_on_url_delimiters() {
        let url = "nak://host:443/app.nak?nak-key=abcd&v=1#deadbeef";
        let mut edit = TextEdit::new(url, usize::MAX, false, false);
        edit.move_caret(url.len(), false);

        let mut backward = Vec::new();
        while edit.caret > 0 {
            let next = find_word_start(&edit.text, edit.caret);
            edit.move_caret(next, true);
            backward.push(edit.selected_text().unwrap().to_owned());
            edit.move_caret(next, false);
        }
        assert_eq!(
            backward,
            [
                "deadbeef", "1#", "v=", "abcd&", "nak-key=", "nak?", "app.", "443/", "host:", "nak://",
            ]
        );

        let mut forward = Vec::new();
        while edit.caret < url.len() {
            let next = find_next_word_start(&edit.text, edit.caret);
            edit.move_caret(next, true);
            forward.push(edit.selected_text().unwrap().to_owned());
            edit.move_caret(next, false);
        }
        assert_eq!(
            forward,
            [
                "nak://", "host:", "443/", "app.", "nak?", "nak-key=", "abcd&", "v=", "1#", "deadbeef",
            ]
        );
    }
}
