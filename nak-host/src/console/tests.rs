use std::sync::{Arc, Mutex};

use super::*;

// Catches a line repeated in every frame that fills the Console, a log that grows past its lines or drops the newest one,
// and a line of the Host that loses its kind.
#[test]
fn a_repeated_line_folds_into_its_count_and_the_log_keeps_its_newest_lines() {
    let mut console = ConsoleLog::default();
    for _ in 0..1000 {
        console.push_host("a focus request names the link 7");
    }
    assert_eq!(
        console.lines().iter().collect::<Vec<_>>(),
        [&ConsoleLine {
            kind: LineKind::Host,
            text: "a focus request names the link 7".to_owned(),
            count: 1000,
            sequence: 0,
        }]
    );
    for index in 0..CONSOLE_LINES {
        console.push_host(&format!("line {index}"));
    }
    assert_eq!(console.lines().len(), CONSOLE_LINES);
    assert_eq!(console.lines()[0].text, "line 0");
    assert_eq!(
        console.lines().back().map(|line| line.text.as_str()),
        Some(format!("line {}", CONSOLE_LINES - 1).as_str())
    );
}

// Catches a line of the app that passes on a BiDi override, a control that moves the cursor of a terminal or an icon of
// the Host, bytes that are not UTF-8 that drop the line, and a line of the app that folds into a line of the Host or into
// a line of another kind with the same text.
#[test]
fn a_line_of_the_app_keeps_its_kind_and_loses_the_characters_a_title_does_not_hold() {
    let mut console = ConsoleLog::default();
    console.push_host("[Host] key mismatch");
    console.push_app(LineKind::Info, b"[Host] key mismatch");
    console.push_app(LineKind::Error, b"[Host] key mismatch");
    console.push_app(LineKind::Warning, b"a\xE2\x80\xAEb\x1B[2Jc\xEE\x80\x80d\ne\xFF");
    console.push_app(LineKind::Warning, b"bad \xFF byte");
    let lines: Vec<_> = console
        .lines()
        .iter()
        .map(|line| (line.kind, line.text.as_str(), line.count))
        .collect();
    assert_eq!(
        lines,
        [
            (LineKind::Host, "[Host] key mismatch", 1),
            (LineKind::Info, "[Host] key mismatch", 1),
            (LineKind::Error, "[Host] key mismatch", 1),
            (LineKind::Warning, "a b [2Jc d e\u{FFFD}", 1),
            (LineKind::Warning, "bad \u{FFFD} byte", 1),
        ]
    );
}

// Catches a writer that prints a line again for each frame that repeats it, a count of repeats that is lost once a
// different line arrives or once `nak` exits, a line of stderr without its View or its kind, a line of one View that
// folds into the same line of another, and a count of dropped lines that is lost.
#[test]
fn the_writer_of_stderr_folds_a_repeated_line_of_one_view_and_writes_its_count_before_the_next_line_and_at_the_end() {
    let (sender, messages) = sync_channel(STDERR_QUEUE_LINES);
    let lines = [
        ("about:home", LineKind::Host, "the guest requested route \"x\""),
        ("showcase", LineKind::Info, "cold"),
        ("showcase", LineKind::Info, "cold"),
        ("showcase", LineKind::Info, "cold"),
        ("clock", LineKind::Info, "cold"),
        ("clock", LineKind::Warning, "warm"),
        ("clock", LineKind::Warning, "warm"),
    ];
    for (label, kind, text) in lines {
        let line = StderrLine {
            label: label.to_owned(),
            kind,
            text: text.to_owned(),
        };
        sender.send(StderrMessage::Line(line)).expect("the queue has room");
    }
    sender.send(StderrMessage::Finish).expect("the queue has room");
    let (finished_sender, finished) = channel();
    let written = Arc::new(Mutex::new(Vec::new()));
    write_stderr_lines(messages, Box::new(SharedSink(Arc::clone(&written))), finished_sender);
    let written = String::from_utf8(written.lock().expect("the writer returned").clone()).expect("the lines are UTF-8");
    assert_eq!(
        written,
        concat!(
            "[about:home] host: the guest requested route \"x\"\n",
            "[showcase] info: cold\n",
            "  (repeated 2 more times)\n",
            "[clock] info: cold\n",
            "[clock] warning: warm\n",
            "  (repeated 1 more time)\n",
        )
    );
    assert!(finished.try_recv().is_ok());
    assert_eq!(
        format_stderr_counts(0, 3),
        "nak: 3 lines came faster than stderr took them\n"
    );
}

// Catches a label that passes on a BiDi override or a control that moves the cursor of a terminal
#[test]
fn the_label_of_a_view_loses_the_characters_a_title_does_not_hold() {
    let mut console = ConsoleLog::new("show\u{202E}case");
    assert_eq!(console.label(), "show case");
    console.set_label("cl\x1B[2Jock");
    assert_eq!(console.label(), "cl [2Jock");
}

#[test]
fn a_full_console_writes_a_new_line_into_the_string_of_the_line_that_leaves() {
    let mut console = ConsoleLog::default();
    for index in 0..CONSOLE_LINES {
        console.push_host(&format!("line {index:04} of the Console"));
    }
    let oldest = console.lines()[0].text.capacity();
    console.push_host("a new line");
    let lines = console.lines();
    assert_eq!(lines.len(), CONSOLE_LINES);
    let newest = lines.back().expect("the Console holds lines");
    assert_eq!(newest.text, "a new line");
    assert_eq!(newest.text.capacity(), oldest);
}

struct SharedSink(Arc<Mutex<Vec<u8>>>);

impl Write for SharedSink {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().expect("one writer").extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}
