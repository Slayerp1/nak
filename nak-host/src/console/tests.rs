use super::*;

// Catches a line repeated in every frame that fills the Console, a log that grows past its lines or drops the newest one,
// and a line of the Host without its mark.
#[test]
fn a_repeated_line_folds_into_its_count_and_the_log_keeps_its_newest_lines() {
    let mut console = ConsoleLog::default();
    for _ in 0..1000 {
        console.push_host("a focus request names the link 7");
    }
    assert_eq!(
        console.lines().iter().collect::<Vec<_>>(),
        [&ConsoleLine {
            text: "[Host] a focus request names the link 7".to_owned(),
            count: 1000,
        }]
    );
    for index in 0..CONSOLE_LINES {
        console.push_host(&format!("line {index}"));
    }
    assert_eq!(console.lines().len(), CONSOLE_LINES);
    assert_eq!(console.lines()[0].text, "[Host] line 0");
    assert_eq!(
        console.lines().back().map(|line| line.text.as_str()),
        Some(format!("[Host] line {}", CONSOLE_LINES - 1).as_str())
    );
}
