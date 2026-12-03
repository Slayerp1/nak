use super::*;

// Catches a path, a program or a share that reaches the verb open of the shell, and an address with a space that a
// handler reads as two arguments.
#[test]
fn the_opener_takes_only_an_address_of_the_web_or_of_mail_in_printable_ascii() {
    let refused = [
        "C:\\x.bat",
        "\\\\host\\share",
        "https://example.org/a b",
        "https://example.org/\u{e9}",
        "file:///C:/x.nak",
        "HTTPS://example.org/",
        "",
    ];
    for url in refused {
        assert!(open_and_collect(url).is_err(), "{url}");
    }
    assert!(take_opened_urls().is_empty());
    let addresses = ["https://example.org/a%20b", "mailto:a@b.org?subject=x"];
    for url in addresses {
        assert_eq!(open_and_collect(url), Ok(()));
    }
    assert_eq!(take_opened_urls(), addresses);
}

// Catches a launcher that hands the address to the next one after it may have opened a handler, which opens the address
// twice, and a failed start or a missing tool of xdg-email that stops before xdg-open tries.
#[test]
fn only_a_launcher_that_did_not_start_or_lacked_a_tool_lets_the_next_one_try() {
    let judge = |outcome, is_last| judge_launcher("xdg-email", "mailto:a@b.org", outcome, is_last);
    assert_eq!(judge(LauncherOutcome::Exited(0), false), Some(Ok(())));
    assert_eq!(judge(LauncherOutcome::Exited(0), true), Some(Ok(())));
    let not_started = || LauncherOutcome::NotStarted("not found".to_owned());
    assert_eq!(judge(not_started(), false), None);
    assert_eq!(
        judge(LauncherOutcome::Exited(MISSING_TOOL_EXIT), false),
        None
    );
    let reported = [
        (LauncherOutcome::Exited(1), false),
        (LauncherOutcome::Exited(2), false),
        (LauncherOutcome::Exited(4), false),
        (LauncherOutcome::Signaled, false),
        (LauncherOutcome::Exited(MISSING_TOOL_EXIT), true),
        (not_started(), true),
    ];
    for (outcome, is_last) in reported {
        assert!(matches!(judge(outcome, is_last), Some(Err(_))));
    }
}

fn open_and_collect(url: &str) -> Result<(), String> {
    open_external_url(url, None, |_| panic!("the test build does not call done"))
}
