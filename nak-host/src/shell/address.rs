#![forbid(unsafe_code)]

use std::ops::Range;

use winit::event::KeyEvent;
use winit::keyboard::{Key, NamedKey};

use crate::layout::{FontAtlas, NodeRect, find_nearest_char_boundary, measure_text_width};
use nak_ui::{TEXT_FIELD_FONT_SIZE, TEXT_FIELD_PADDING, TextCursor};

const WORD_SEPARATORS: [char; 4] = [' ', '\\', '/', '.'];

pub(super) struct AddressEdit {
    text: String,
    caret: usize,
    anchor: Option<usize>,
    visible_start: usize,
}

impl AddressEdit {
    pub(super) fn new(text: String) -> Self {
        Self {
            caret: text.len(),
            anchor: Some(0),
            visible_start: 0,
            text,
        }
    }

    pub(super) fn get_text(&self) -> &str {
        &self.text
    }

    pub(super) fn get_visible_text(&self) -> &str {
        &self.text[self.visible_start..]
    }

    pub(super) fn clamp_visible_start(
        &mut self,
        field_rect: Option<NodeRect>,
        atlas: &impl FontAtlas,
    ) {
        let inner_w = field_rect.map_or(i32::MAX, calculate_field_inner_width);
        self.visible_start = self.visible_start.min(self.caret);
        while self.visible_start < self.caret
            && measure_text_width(
                atlas,
                &self.text[self.visible_start..self.caret],
                TEXT_FIELD_FONT_SIZE,
            ) >= inner_w
        {
            self.visible_start = find_next_char(&self.text, self.visible_start);
        }
    }

    pub(super) fn measure_cursor(&self, atlas: &impl FontAtlas) -> TextCursor {
        let visible = &self.text[self.visible_start..];
        // @INVARIANT Every position is the width of the prefix from the start of the visible text, because the subpixel phase of a glyph depends on the pen before it and a selection measured from its first character lands off the drawn glyphs
        let measure_to = |index: usize| {
            let prefix = &visible[..index.saturating_sub(self.visible_start)];
            u16::try_from(measure_text_width(atlas, prefix, TEXT_FIELD_FONT_SIZE).max(0))
                .unwrap_or(u16::MAX)
        };
        let selection = self.get_selection().unwrap_or(self.caret..self.caret);
        TextCursor {
            caret_x: measure_to(self.caret),
            caret_height: atlas.line_height(TEXT_FIELD_FONT_SIZE) as u16,
            selection_start_x: measure_to(selection.start),
            selection_end_x: measure_to(selection.end),
        }
    }

    pub(super) fn select_all(&mut self) {
        self.anchor = Some(0);
        self.caret = self.text.len();
    }

    pub(super) fn get_selected_text(&self) -> Option<&str> {
        let range = self.get_selection()?;
        Some(&self.text[range])
    }

    pub(super) fn insert(&mut self, typed: &str) {
        let range = self.get_selection().unwrap_or(self.caret..self.caret);
        self.replace(range, typed);
    }

    pub(super) fn place_caret(
        &mut self,
        click_x: i32,
        extends_selection: bool,
        atlas: &impl FontAtlas,
    ) {
        if extends_selection && click_x < 0 && self.visible_start > 0 {
            self.visible_start = find_previous_char(&self.text, self.visible_start);
        }
        let visible = &self.text[self.visible_start..];
        let nearest = find_nearest_char_boundary(atlas, visible, TEXT_FIELD_FONT_SIZE, click_x);
        self.move_caret(self.visible_start + nearest, extends_selection);
    }

    pub(super) fn apply_key(
        &mut self,
        event: &KeyEvent,
        is_shortcut: bool,
        extends_selection: bool,
    ) -> bool {
        match &event.logical_key {
            Key::Named(NamedKey::ArrowLeft) => {
                let to = match self.get_selection() {
                    Some(selection) if !extends_selection => selection.start,
                    _ if is_shortcut => find_word_start(&self.text, self.caret),
                    _ => find_previous_char(&self.text, self.caret),
                };
                self.move_caret(to, extends_selection);
            }
            Key::Named(NamedKey::ArrowRight) => {
                let to = match self.get_selection() {
                    Some(selection) if !extends_selection => selection.end,
                    _ if is_shortcut => find_next_word_start(&self.text, self.caret),
                    _ => find_next_char(&self.text, self.caret),
                };
                self.move_caret(to, extends_selection);
            }
            Key::Named(NamedKey::Home) => self.move_caret(0, extends_selection),
            Key::Named(NamedKey::End) => self.move_caret(self.text.len(), extends_selection),
            Key::Named(NamedKey::Backspace) => self.delete_backward(),
            Key::Named(NamedKey::Delete) => self.delete_forward(),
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
    }

    fn delete_backward(&mut self) {
        let range = self
            .get_selection()
            .unwrap_or_else(|| find_previous_char(&self.text, self.caret)..self.caret);
        self.replace(range, "");
    }

    fn delete_forward(&mut self) {
        let range = self
            .get_selection()
            .unwrap_or_else(|| self.caret..find_next_char(&self.text, self.caret));
        self.replace(range, "");
    }

    fn replace(&mut self, range: Range<usize>, typed: &str) {
        self.visible_start = self.visible_start.min(range.start);
        self.caret = range.start + typed.len();
        self.anchor = None;
        self.text.replace_range(range, typed);
    }
}

fn calculate_field_inner_width(rect: NodeRect) -> i32 {
    rect.w - 2 * i32::from(TEXT_FIELD_PADDING)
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
    use crate::atlas::Atlas;

    // Catches a caret or word jump that lands inside a multi-byte character and panics on the slice, and a visible window that starts past the caret.
    #[test]
    fn a_greek_path_moves_selects_edits_and_scrolls_on_character_boundaries() {
        let mut edit = AddressEdit::new("C:\\έργα\\nak\\δοκιμή.nak".to_owned());
        let atlas = Atlas::new_empty();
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
        edit.delete_backward();
        assert_eq!(edit.text, "C:\\έργα\\nak\\ΔΟκιμή.nak");
        assert_eq!(edit.caret, 20);
        edit.move_caret(find_word_start(&edit.text, edit.caret), false);
        assert_eq!(edit.caret, 16);

        let field = Some(NodeRect {
            x: 0,
            y: 0,
            w: 40 + 2 * i32::from(TEXT_FIELD_PADDING),
            h: 0,
        });
        edit.move_caret(edit.text.len(), false);
        edit.clamp_visible_start(field, &atlas);
        assert!(edit.visible_start > 0 && edit.visible_start <= edit.caret);
        assert!(edit.text.is_char_boundary(edit.visible_start));
        let visible = &edit.text[edit.visible_start..edit.caret];
        assert!(measure_text_width(&atlas, visible, TEXT_FIELD_FONT_SIZE) < 40);
        edit.move_caret(16, false);
        edit.clamp_visible_start(field, &atlas);
        assert_eq!(edit.visible_start, 16);
    }
}
