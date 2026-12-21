use std::io::ErrorKind;
use std::sync::mpsc::{Receiver, Sender, channel};

use super::*;

const UNIX_SECS: u64 = 1_795_737_599;
const LINE_BYTES: usize = 1024;

// Catches a full queue blocking callers, dropped counts drifting out of order, or close discarding queued lines
#[test]
fn lines_past_queue_capacity_are_dropped_and_counted_at_the_gap() {
    let (log, sink) = start_held_log();
    log.push("first".to_owned());
    sink.calls.recv().unwrap();
    let line = "a".repeat(LINE_BYTES);
    let queued = MAX_QUEUED_BYTES / LINE_BYTES;
    for _ in 0..queued + 3 {
        log.push(line.clone());
    }
    sink.results.send(Ok(())).unwrap();
    sink.calls.recv().unwrap();
    log.push("late".to_owned());
    let lines = sink.drain_lines(log);
    let (gap, rest) = lines.split_at(queued + 1);
    assert_eq!(gap[0], "<6>[nakd] first");
    assert!(gap[1..].iter().all(|text| text.ends_with(&line)));
    assert_eq!(rest, ["<4>[nakd] dropped 3 lines", "<6>[nakd] late"]);
}

// Catches request log floods exhausting the queue and dropping subsequent warnings
#[test]
fn request_lines_leave_reserved_queue_headroom_for_warnings() {
    let (log, sink) = start_held_log();
    log.push("first".to_owned());
    sink.calls.recv().unwrap();
    let queued = (MAX_QUEUED_BYTES - RESERVED_WARNING_BYTES) / LINE_BYTES;
    for _ in 0..queued + 3 {
        log.push_request("a".repeat(LINE_BYTES));
    }
    log.push("warning: late".to_owned());
    let lines = sink.drain_lines(log);
    assert_eq!(lines[queued + 1..], ["<4>[nakd] dropped 3 lines", "<4>[nakd] late"]);
}

// Catches shutdown hanging indefinitely when the stdout reader stalls
#[test]
fn closing_a_log_with_a_blocked_sink_returns_after_timeout() {
    let (log, sink) = start_held_log();
    log.push("held".to_owned());
    sink.calls.recv().unwrap();
    drop(log);
}

// Catches the writer exiting on a write error, omitting failed writes from the dropped count, counting a reported gap
// again after the text behind it fails, or gluing a line to the half row a failed write can leave
#[test]
fn writer_recovers_after_sink_errors_and_reports_dropped_count() {
    let (log, sink) = start_held_log();
    for text in ["lost", "lost too", "kept"] {
        log.push(text.to_owned());
    }
    let full = || Err(ErrorKind::StorageFull.into());
    for result in [full(), Ok(()), full()] {
        sink.results.send(result).unwrap();
    }
    let gap = "<4>[nakd] dropped 1 line";
    assert_eq!(sink.drain_lines(log), ["", gap, "", gap, "<6>[nakd] kept"]);
}

#[test]
fn format_line_prefixes_journal_priority_or_utc_timestamp_and_escapes_controls() {
    let rows = [
        ("Serving", true, "<6>[nakd] Serving\n"),
        ("warning: a disk", true, "<4>[nakd] a disk\n"),
        ("Serving", false, "2026-11-26T23:59:59Z [nakd] Serving\n"),
        (
            "warning: a disk",
            false,
            "2026-11-26T23:59:59Z [nakd] warning: a disk\n",
        ),
        (
            "φ\n<4>\u{1b}[31m\u{202e}",
            true,
            "<6>[nakd] φ\\n<4>\\u{1b}[31m\\u{202e}\n",
        ),
    ];
    for (text, is_journal, line) in rows {
        assert_eq!(format_line(text, UNIX_SECS, is_journal), line);
    }
}

fn start_held_log() -> (Log, HeldSink) {
    let (call_tx, calls) = channel();
    let (results, result_rx) = channel();
    let (written_tx, written) = channel();
    let sink = SinkWriter {
        calls: call_tx,
        results: result_rx,
        written: written_tx,
    };
    let log = Log::start(sink, true).unwrap();
    (
        log,
        HeldSink {
            calls,
            results,
            written,
        },
    )
}

/// Blocks each log write until the test sends a result, then passes subsequent writes once `results` is dropped.
struct HeldSink {
    calls: Receiver<()>,
    results: Sender<io::Result<()>>,
    written: Receiver<String>,
}

impl HeldSink {
    fn drain_lines(self, log: Log) -> Vec<String> {
        drop(self.results);
        drop(log);
        let written: String = self.written.iter().collect();
        written.lines().map(str::to_owned).collect()
    }
}

struct SinkWriter {
    calls: Sender<()>,
    results: Receiver<io::Result<()>>,
    written: Sender<String>,
}

impl Write for SinkWriter {
    fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
        let _ = self.calls.send(());
        if let Ok(result) = self.results.recv() {
            result?;
        }
        let _ = self.written.send(String::from_utf8(bytes.to_vec()).unwrap());
        Ok(bytes.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}
