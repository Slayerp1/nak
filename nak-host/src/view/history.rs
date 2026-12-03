#![forbid(unsafe_code)]

use std::mem;

use crate::pages::{ABOUT_SCHEME, HostPage};
use crate::scroll::SavedScroll;
use crate::view::GuestAddress;

pub const MAX_HISTORY: usize = 50;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ViewAddress {
    Page(HostPage),
    Guest(GuestAddress),
}

impl ViewAddress {
    pub fn parse(text: &str) -> Result<Self, String> {
        let text = text.trim();
        let is_page = text
            .get(..ABOUT_SCHEME.len())
            .is_some_and(|scheme| scheme.eq_ignore_ascii_case(ABOUT_SCHEME));
        if is_page {
            return HostPage::find(text).map(Self::Page);
        }
        GuestAddress::parse(text).map(Self::Guest)
    }
}

/// One address of the history. `slug` is the app the server answered with, kept for a loaded remote guest and copied by a
/// navigation inside its document, and `None` for a Host page, a local file, a failure page and a load that has not
/// answered. `scroll` holds the offsets the View had when it left the entry, and `None` until it left.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HistoryEntry {
    pub address: ViewAddress,
    pub slug: Option<String>,
    pub scroll: Option<SavedScroll>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Navigation {
    Open(ViewAddress),
    Follow(GuestAddress),
    Back,
    Forward,
    Leave,
    ReplaceKeyless,
}

/// How a navigation writes its entry once the View shows its address. `Leave` removes the current entry and returns to
/// the entry the person stepped from, or to the one before it after any other navigation, and starts the history again
/// when the current entry is the first.
#[derive(Copy, Clone, Debug, PartialEq, Eq)]
pub enum HistoryWrite {
    Push,
    Replace,
    Step(isize),
    Leave,
    Clear,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct History {
    entries: Vec<HistoryEntry>,
    index: usize,
    stepped: Option<isize>,
}

impl History {
    pub fn new(entry: HistoryEntry) -> Self {
        Self {
            entries: vec![entry],
            index: 0,
            stepped: None,
        }
    }

    pub fn peek(&self, delta: isize) -> Option<&HistoryEntry> {
        let index = self.index.checked_add_signed(delta)?;
        self.entries.get(index)
    }

    /// The entry `Leave` returns to, or `None` when it starts the history again.
    pub fn peek_leave(&self) -> Option<&HistoryEntry> {
        self.peek(self.stepped.map_or(-1, |delta| -delta))
    }

    /// Writes `entry` by `write`. A push and a step first save `left`, the offsets of the View that leaves the current
    /// entry, into that entry. A step and a `Leave` that returns to an earlier entry give back the offsets that entry saved.
    pub fn write(
        &mut self,
        write: HistoryWrite,
        entry: HistoryEntry,
        left: Option<SavedScroll>,
    ) -> Option<SavedScroll> {
        if matches!(write, HistoryWrite::Push | HistoryWrite::Step(_)) {
            self.entries[self.index].scroll = left;
        }
        let stepped = match write {
            HistoryWrite::Replace => self.stepped,
            _ => self.stepped.take(),
        };
        match write {
            HistoryWrite::Push => {
                self.entries.truncate(self.index + 1);
                self.entries.push(entry);
                if self.entries.len() > MAX_HISTORY {
                    self.entries.remove(0);
                }
                self.index = self.entries.len() - 1;
                return None;
            }
            HistoryWrite::Replace => {}
            HistoryWrite::Step(delta) => {
                if self.peek(delta).is_some() {
                    self.index = self.index.wrapping_add_signed(delta);
                    self.stepped = Some(delta);
                }
            }
            HistoryWrite::Leave => match stepped {
                Some(delta) if self.peek(-delta).is_some() => {
                    let from = self.index.wrapping_add_signed(-delta);
                    self.entries.remove(self.index);
                    self.index = if from > self.index { from - 1 } else { from };
                }
                _ if self.index > 0 => {
                    self.entries.truncate(self.index);
                    self.index -= 1;
                }
                _ => {
                    *self = Self::new(entry);
                    return None;
                }
            },
            HistoryWrite::Clear => {
                *self = Self::new(entry);
                return None;
            }
        }
        mem::replace(&mut self.entries[self.index], entry).scroll
    }
}

#[cfg(test)]
mod tests;
