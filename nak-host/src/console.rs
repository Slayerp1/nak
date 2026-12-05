#![forbid(unsafe_code)]

use std::collections::VecDeque;

pub const CONSOLE_LINES: usize = 64;
const HOST_PREFIX: &str = "[Host] ";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    pub text: String,
    pub count: u32,
}

/// The newest `CONSOLE_LINES` lines of a View, oldest first. A line equal to the newest one folds into its count, so a
/// guest that repeats a refused request in every frame fills one line.
#[derive(Clone, Debug, Default)]
pub struct ConsoleLog {
    lines: VecDeque<ConsoleLine>,
}

impl ConsoleLog {
    pub fn push_host(&mut self, text: &str) {
        if let Some(newest) = self.lines.back_mut()
            && newest.text.strip_prefix(HOST_PREFIX) == Some(text)
        {
            newest.count = newest.count.saturating_add(1);
            return;
        }
        if self.lines.len() == CONSOLE_LINES {
            self.lines.pop_front();
        }
        self.lines.push_back(ConsoleLine {
            text: format!("{HOST_PREFIX}{text}"),
            count: 1,
        });
    }

    /// Puts the lines of `later` after these, the newest `CONSOLE_LINES` of both.
    pub fn append(&mut self, later: Self) {
        self.lines.extend(later.lines);
        let extra = self.lines.len().saturating_sub(CONSOLE_LINES);
        self.lines.drain(..extra);
    }

    pub fn lines(&self) -> &VecDeque<ConsoleLine> {
        &self.lines
    }
}

#[cfg(test)]
mod tests;
