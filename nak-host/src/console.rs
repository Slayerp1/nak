#![forbid(unsafe_code)]

use std::borrow::Cow;
use std::collections::VecDeque;
use std::io::Write;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::mpsc::{Receiver, Sender, SyncSender, TrySendError, channel, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::thread;
use std::time::{Duration, Instant};

use crate::crash_report::ignore_poison;
use nak_abi::nak_file::is_forbidden_metadata_char;
use nak_abi::queue::{OP_LOG_ERROR, OP_LOG_INFO, OP_LOG_WARNING};

pub const CONSOLE_LINES: usize = 64;
const STDERR_QUEUE_LINES: usize = 256;
const STDERR_FINISH_WAIT: Duration = Duration::from_millis(500);
const STDERR_FINISH_POLL: Duration = Duration::from_millis(5);

static STDERR_LINES: OnceLock<SyncSender<StderrMessage>> = OnceLock::new();
static STDERR_FINISHED: OnceLock<Mutex<Receiver<()>>> = OnceLock::new();
static STDERR_DROPPED: AtomicU32 = AtomicU32::new(0);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LineKind {
    Host,
    Info,
    Warning,
    Error,
}

impl LineKind {
    pub fn from_log_op(op: u16) -> Option<Self> {
        match op {
            OP_LOG_INFO => Some(Self::Info),
            OP_LOG_WARNING => Some(Self::Warning),
            OP_LOG_ERROR => Some(Self::Error),
            _ => None,
        }
    }

    fn format_stderr_prefix(self) -> &'static str {
        match self {
            Self::Host => "host: ",
            Self::Info => "info: ",
            Self::Warning => "warning: ",
            Self::Error => "error: ",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ConsoleLine {
    pub kind: LineKind,
    pub text: String,
    pub count: u32,
    pub sequence: u64,
}

/// The newest `CONSOLE_LINES` lines of a View, oldest first. A line equal to the newest one folds into its count, so a
/// guest that repeats a refused request in every frame fills one line. Each line keeps the number of its message among
/// all the lines pushed, the ones that left included. The label names the View on stderr.
#[derive(Clone, Debug, Default)]
pub struct ConsoleLog {
    lines: VecDeque<ConsoleLine>,
    label: String,
    pushed: u64,
}

impl ConsoleLog {
    pub fn new(label: &str) -> Self {
        let mut log = Self::default();
        log.set_label(label);
        log
    }

    /// Names the View on every later line of stderr, with the characters a title of an app does not hold as spaces.
    pub fn set_label(&mut self, label: &str) {
        self.label = clean_text(Cow::Borrowed(label)).into_owned();
    }

    #[cfg(test)]
    pub fn label(&self) -> &str {
        &self.label
    }

    pub fn push_host(&mut self, text: &str) {
        self.push(LineKind::Host, Cow::Borrowed(text));
    }

    /// Writes a line of the app. Bytes that are not UTF-8 read as U+FFFD, and every character that a title of an app does
    /// not hold becomes a space, so a line cannot reorder the text around it, draw an icon of the Host or move the cursor
    /// of a terminal.
    pub fn push_app(&mut self, kind: LineKind, bytes: &[u8]) {
        self.push(kind, clean_text(String::from_utf8_lossy(bytes)));
    }

    /// Puts the lines of `later` after these, the newest `CONSOLE_LINES` of both.
    pub fn merge(&mut self, later: Self) {
        for mut line in later.lines {
            line.sequence = self.pushed;
            self.pushed += 1;
            self.lines.push_back(line);
        }
        let extra = self.lines.len().saturating_sub(CONSOLE_LINES);
        self.lines.drain(..extra);
    }

    pub fn lines(&self) -> &VecDeque<ConsoleLine> {
        &self.lines
    }

    fn push(&mut self, kind: LineKind, text: Cow<'_, str>) {
        send_to_stderr(&self.label, kind, &text);
        if let Some(newest) = self.lines.back_mut()
            && newest.kind == kind
            && newest.text == *text
        {
            newest.count = newest.count.saturating_add(1);
            return;
        }
        let oldest = if self.lines.len() == CONSOLE_LINES {
            self.lines.pop_front()
        } else {
            None
        };
        let text = match (text, oldest) {
            (Cow::Borrowed(text), Some(oldest)) => {
                let mut kept = oldest.text;
                kept.clear();
                kept.push_str(text);
                kept
            }
            (text, _) => text.into_owned(),
        };
        self.lines.push_back(ConsoleLine {
            kind,
            text,
            count: 1,
            sequence: self.pushed,
        });
        self.pushed += 1;
    }
}

/// Starts the thread of `--log-stderr`, which writes every line of every `Console` to `sink`. A line that repeats the
/// one before it adds to a count written once a different line arrives, and lines that come faster than `sink` takes
/// them are counted and dropped, so a full pipe does not hold up the window.
pub fn start_stderr_log(sink: Box<dyn Write + Send>) {
    let (sender, lines) = sync_channel(STDERR_QUEUE_LINES);
    let (finished_sender, finished) = channel();
    if STDERR_LINES.set(sender).is_ok() && STDERR_FINISHED.set(Mutex::new(finished)).is_ok() {
        thread::spawn(move || write_stderr_lines(lines, sink, finished_sender));
    }
}

/// Writes the lines still queued and the count of the last repeated line, waiting `STDERR_FINISH_WAIT` at most, before
/// `nak` exits.
pub fn finish_stderr_log() {
    let Some(sender) = STDERR_LINES.get() else {
        return;
    };
    let deadline = Instant::now() + STDERR_FINISH_WAIT;
    loop {
        match sender.try_send(StderrMessage::Finish) {
            Ok(()) => break,
            Err(TrySendError::Full(_)) if Instant::now() < deadline => thread::sleep(STDERR_FINISH_POLL),
            Err(_) => return,
        }
    }
    if let Some(finished) = STDERR_FINISHED.get() {
        let _ = ignore_poison(finished.lock()).recv_timeout(deadline.saturating_duration_since(Instant::now()));
    }
}

enum StderrMessage {
    Line(StderrLine),
    Finish,
}

struct StderrLine {
    label: String,
    kind: LineKind,
    text: String,
}

impl StderrLine {
    fn is_same(&self, other: &Self) -> bool {
        self.kind == other.kind && self.text == other.text && self.label == other.label
    }
}

fn clean_text(text: Cow<'_, str>) -> Cow<'_, str> {
    if !text.chars().any(is_forbidden_metadata_char) {
        return text;
    }
    let clean = text
        .chars()
        .map(|ch| if is_forbidden_metadata_char(ch) { ' ' } else { ch });
    Cow::Owned(clean.collect())
}

fn send_to_stderr(label: &str, kind: LineKind, text: &str) {
    let Some(sender) = STDERR_LINES.get() else {
        return;
    };
    let line = StderrLine {
        label: label.to_owned(),
        kind,
        text: text.to_owned(),
    };
    if let Err(TrySendError::Full(_)) = sender.try_send(StderrMessage::Line(line)) {
        STDERR_DROPPED.fetch_add(1, Ordering::Relaxed);
    }
}

fn write_stderr_lines(messages: Receiver<StderrMessage>, mut sink: Box<dyn Write + Send>, finished: Sender<()>) {
    let mut newest: Option<StderrLine> = None;
    let mut repeats = 0u32;
    for message in messages {
        let line = match message {
            StderrMessage::Line(line) => line,
            StderrMessage::Finish => {
                let dropped = STDERR_DROPPED.swap(0, Ordering::Relaxed);
                let _ = sink.write_all(format_stderr_counts(repeats, dropped).as_bytes());
                let _ = sink.flush();
                let _ = finished.send(());
                return;
            }
        };
        if newest.as_ref().is_some_and(|newest| newest.is_same(&line)) {
            repeats = repeats.saturating_add(1);
            continue;
        }
        let dropped = STDERR_DROPPED.swap(0, Ordering::Relaxed);
        let mut written = format_stderr_counts(repeats, dropped);
        written.push('[');
        written.push_str(&line.label);
        written.push_str("] ");
        written.push_str(line.kind.format_stderr_prefix());
        written.push_str(&line.text);
        written.push('\n');
        if sink.write_all(written.as_bytes()).and_then(|()| sink.flush()).is_err() {
            return;
        }
        newest = Some(line);
        repeats = 0;
    }
}

fn format_stderr_counts(repeats: u32, dropped: u32) -> String {
    let mut text = String::new();
    match repeats {
        0 => {}
        1 => text.push_str("  (repeated 1 more time)\n"),
        _ => text.push_str(&format!("  (repeated {repeats} more times)\n")),
    }
    if dropped > 0 {
        text.push_str(&format!("nak: {dropped} lines came faster than stderr took them\n"));
    }
    text
}

#[cfg(test)]
mod tests;
