//! Asynchronous stdout log writer for `nakd`. A dedicated background thread formats and writes every line of a running
//! server so a slow, full, or closed stdout pipe cannot block or panic an I/O worker.
#![forbid(unsafe_code)]

use std::collections::VecDeque;
#[cfg(target_os = "linux")]
use std::env;
#[cfg(target_os = "linux")]
use std::fs::File;
use std::io::{self, Write};
use std::mem;
#[cfg(target_os = "linux")]
use std::os::fd::AsFd;
#[cfg(target_os = "linux")]
use std::os::unix::fs::MetadataExt;
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;
use std::time::Duration;

use nak_abi::nak_file::is_forbidden_metadata_char;
use nak_transport::{Clock, SystemClock, format_utc_date};

use crate::startup::{SECS_PER_DAY, format_count};
use crate::sync::ignore_poison;

const LOG_PREFIX: &str = "[nakd]";
/// Prefix marking a warning notice. Every other line is logged as informational.
const WARNING_PREFIX: &str = "warning: ";
const MAX_QUEUED_BYTES: usize = 1 << 20;
const RESERVED_WARNING_BYTES: usize = 64 << 10;
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
#[cfg(target_os = "linux")]
const JOURNAL_STREAM_ENV: &str = "JOURNAL_STREAM";

pub(crate) struct Log {
    shared: Arc<Shared>,
}

impl Log {
    pub(crate) fn start(sink: impl Write + Send + 'static, is_journal: bool) -> io::Result<Self> {
        let shared = Arc::new(Shared::default());
        let writer = shared.clone();
        thread::Builder::new()
            .name("nakd-log".to_owned())
            .spawn(move || write_entries(&writer, sink, is_journal))?;
        Ok(Self { shared })
    }

    pub(crate) fn push(&self, text: String) {
        self.push_within(text, MAX_QUEUED_BYTES);
    }

    pub(crate) fn push_request(&self, text: String) {
        self.push_within(text, MAX_QUEUED_BYTES - RESERVED_WARNING_BYTES);
    }

    pub(crate) fn close(&self) {
        let mut queue = self.shared.lock_queue();
        if mem::replace(&mut queue.is_closed, true) {
            return;
        }
        self.shared.changed.notify_all();
        let not_drained = |queue: &mut Queue| !queue.is_drained;
        drop(
            self.shared
                .changed
                .wait_timeout_while(queue, CLOSE_TIMEOUT, not_drained),
        );
    }

    fn push_within(&self, text: String, max_bytes: usize) {
        let unix_secs = read_unix_secs();
        let mut queue = self.shared.lock_queue();
        if queue.bytes + text.len() <= max_bytes {
            queue.bytes += text.len();
            queue.entries.push_back(Entry::Line { unix_secs, text });
        } else if let Some(Entry::Dropped { count, .. }) = queue.entries.back_mut() {
            *count += 1;
        } else {
            queue.entries.push_back(Entry::Dropped { unix_secs, count: 1 });
        }
        drop(queue);
        self.shared.changed.notify_all();
    }
}

impl Drop for Log {
    fn drop(&mut self) {
        self.close();
    }
}

/// Formats and writes one startup line directly before the background `Log` thread starts, ignoring write errors.
pub(crate) fn write_line(text: &str) {
    let line = format_line(text, read_unix_secs(), is_journal());
    let _ = io::stdout().write_all(line.as_bytes());
}

/// Returns true when stdout matches the `systemd` journal stream in `JOURNAL_STREAM` by device and inode, as a child
/// process can inherit the environment variable after redirecting stdout elsewhere.
#[cfg(target_os = "linux")]
pub(crate) fn is_journal() -> bool {
    let stdout = (io::stdout().as_fd().try_clone_to_owned()).and_then(|stdout| File::from(stdout).metadata());
    stdout.is_ok_and(|stdout| {
        env::var(JOURNAL_STREAM_ENV).is_ok_and(|stream| stream == format!("{}:{}", stdout.dev(), stdout.ino()))
    })
}

#[cfg(not(target_os = "linux"))]
pub(crate) fn is_journal() -> bool {
    false
}

#[derive(Default)]
struct Shared {
    queue: Mutex<Queue>,
    changed: Condvar,
}

impl Shared {
    fn lock_queue(&self) -> MutexGuard<'_, Queue> {
        ignore_poison(self.queue.lock())
    }

    fn take_next(&self) -> Option<Entry> {
        let is_idle = |queue: &mut Queue| queue.entries.is_empty() && !queue.is_closed;
        let mut queue = ignore_poison(self.changed.wait_while(self.lock_queue(), is_idle));
        let entry = queue.entries.pop_front();
        match &entry {
            Some(Entry::Line { text, .. }) => queue.bytes -= text.len(),
            Some(Entry::Dropped { .. }) => {}
            None => {
                queue.is_drained = true;
                self.changed.notify_all();
            }
        }
        entry
    }
}

#[derive(Default)]
struct Queue {
    entries: VecDeque<Entry>,
    bytes: usize,
    is_closed: bool,
    is_drained: bool,
}

enum Entry {
    Line { unix_secs: u64, text: String },
    Dropped { unix_secs: u64, count: usize },
}

fn write_entries(shared: &Shared, mut sink: impl Write, is_journal: bool) {
    let mut dropped = 0;
    let mut line_break = "";
    let mut try_write = |text: &str, unix_secs| {
        let line = format!("{line_break}{}", format_line(text, unix_secs, is_journal));
        let is_written = sink.write_all(line.as_bytes()).and_then(|()| sink.flush()).is_ok();
        // A failed write can leave half a row
        line_break = if is_written { "" } else { "\n" };
        is_written
    };
    while let Some(entry) = shared.take_next() {
        let (unix_secs, text) = match entry {
            Entry::Line { unix_secs, text } => (unix_secs, Some(text)),
            Entry::Dropped { unix_secs, count } => {
                dropped += count;
                (unix_secs, None)
            }
        };
        if dropped > 0 {
            let gap = format!("{WARNING_PREFIX}dropped {}", format_count(dropped, "line"));
            if try_write(&gap, unix_secs) {
                dropped = 0;
            }
        }
        if let Some(text) = text
            && (dropped > 0 || !try_write(&text, unix_secs))
        {
            dropped += 1;
        }
    }
}

// @SECURITY Handler panics, upstream errors, and Unix file names can hold untrusted line breaks, terminal escapes, or
// BiDi controls, so forbidden characters are escaped to keep every entry on a single safe line
fn format_line(text: &str, unix_secs: u64, is_journal: bool) -> String {
    let (start, text) = match text.strip_prefix(WARNING_PREFIX) {
        Some(warning) if is_journal => ("<4>".to_owned(), warning),
        None if is_journal => ("<6>".to_owned(), text),
        _ => (format!("{} ", format_utc_time(unix_secs)), text),
    };
    let mut line = format!("{start}{LOG_PREFIX} ");
    for ch in text.chars() {
        if is_forbidden_metadata_char(ch) {
            line.extend(ch.escape_default());
        } else {
            line.push(ch);
        }
    }
    line.push('\n');
    line
}

fn read_unix_secs() -> u64 {
    SystemClock.unix_secs().unwrap_or_default()
}

fn format_utc_time(unix_secs: u64) -> String {
    let secs = unix_secs % SECS_PER_DAY;
    format!(
        "{}T{:02}:{:02}:{:02}Z",
        format_utc_date(unix_secs),
        secs / 3600,
        secs / 60 % 60,
        secs % 60
    )
}

#[cfg(test)]
mod tests;
