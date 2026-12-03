use std::path::PathBuf;

use super::*;

fn page(page: HostPage) -> HistoryEntry {
    HistoryEntry {
        address: ViewAddress::Page(page),
        slug: None,
    }
}

fn file(name: &str) -> HistoryEntry {
    HistoryEntry {
        address: ViewAddress::Guest(GuestAddress::file(PathBuf::from(name))),
        slug: None,
    }
}

fn build_history(entries: &[HistoryEntry]) -> History {
    let mut history = History::new(entries[0].clone());
    for entry in &entries[1..] {
        history.write(HistoryWrite::Push, entry.clone());
    }
    history
}

// Catches a push that keeps the forward entries, a history that grows past its cap or drops the newest entry, a step past
// either end that moves, and a replace that moves the index.
#[test]
fn a_push_cuts_the_forward_entries_and_the_oldest_entry_goes_past_the_cap() {
    let mut history = build_history(&[page(HostPage::Home), file("a.nak"), file("b.nak")]);
    history.write(HistoryWrite::Step(-2), page(HostPage::Home));
    history.write(HistoryWrite::Step(-1), page(HostPage::Home));
    assert_eq!(history.peek(0), Some(&page(HostPage::Home)));
    assert_eq!(history.peek(2), Some(&file("b.nak")));
    history.write(HistoryWrite::Push, file("c.nak"));
    assert_eq!(history.peek(1), None);
    assert_eq!(history.peek(-1), Some(&page(HostPage::Home)));

    for index in 0..MAX_HISTORY {
        history.write(HistoryWrite::Push, file(&format!("{index}.nak")));
    }
    let oldest = -(MAX_HISTORY as isize - 1);
    assert_eq!(history.peek(oldest), Some(&file("0.nak")));
    assert_eq!(history.peek(oldest - 1), None);
    assert_eq!(
        history.peek(0),
        Some(&file(&format!("{}.nak", MAX_HISTORY - 1)))
    );

    history.write(HistoryWrite::Step(-3), file("stepped.nak"));
    history.write(HistoryWrite::Replace, page(HostPage::Settings));
    assert_eq!(history.peek(0), Some(&page(HostPage::Settings)));
    assert!(history.peek(3).is_some() && history.peek(4).is_none());
}

// Catches a Leave after a refused new address that keeps the refused entry for Forward, a Leave on the first entry that
// keeps it, and a Leave after a Back or a Forward that lands anywhere but on the entry the person stepped from.
#[test]
fn leave_returns_to_the_entry_the_person_came_from_and_drops_the_refused_one() {
    let mut history = build_history(&[page(HostPage::Home), file("refused.nak")]);
    assert_eq!(history.peek_leave(), Some(&page(HostPage::Home)));
    history.write(HistoryWrite::Leave, page(HostPage::Home));
    assert_eq!(history, History::new(page(HostPage::Home)));

    let mut alone = History::new(file("refused.nak"));
    assert_eq!(alone.peek_leave(), None);
    alone.write(HistoryWrite::Leave, page(HostPage::Home));
    assert_eq!(alone, History::new(page(HostPage::Home)));

    let entries = [
        page(HostPage::Home),
        file("app1.nak"),
        file("app2.nak"),
        file("other.nak"),
    ];
    let mut back = build_history(&entries);
    back.write(HistoryWrite::Step(-1), file("app2.nak"));
    assert_eq!(back.peek_leave(), Some(&file("other.nak")));
    back.write(HistoryWrite::Leave, file("other.nak"));
    let expected = build_history(&[page(HostPage::Home), file("app1.nak"), file("other.nak")]);
    assert_eq!(
        (back.entries, back.index),
        (expected.entries, expected.index)
    );

    let mut forward = build_history(&entries);
    forward.write(HistoryWrite::Step(-2), file("app1.nak"));
    forward.write(HistoryWrite::Step(1), file("app2.nak"));
    forward.write(HistoryWrite::Leave, file("app1.nak"));
    assert_eq!(forward.peek(0), Some(&file("app1.nak")));
    assert_eq!(forward.peek(1), Some(&file("other.nak")));
}
