use std::path::PathBuf;

use super::*;
use crate::scroll::ScrollOffset;

// Catches a push that keeps the forward entries, a history that grows past its cap or drops the newest entry, a step past
// either end that moves, and a replace that moves the index.
#[test]
fn a_push_cuts_the_forward_entries_and_the_oldest_entry_goes_past_the_cap() {
    let mut history = build_history(&[page(HostPage::Home), file("a.nak"), file("b.nak")]);
    write_entry(&mut history, HistoryWrite::Step(-2), page(HostPage::Home));
    write_entry(&mut history, HistoryWrite::Step(-1), page(HostPage::Home));
    assert_eq!(history.peek(0), Some(&page(HostPage::Home)));
    assert_eq!(history.peek(2), Some(&file("b.nak")));
    write_entry(&mut history, HistoryWrite::Push, file("c.nak"));
    assert_eq!(history.peek(1), None);
    assert_eq!(history.peek(-1), Some(&page(HostPage::Home)));

    for index in 0..MAX_HISTORY {
        write_entry(&mut history, HistoryWrite::Push, file(&format!("{index}.nak")));
    }
    let oldest = -(MAX_HISTORY as isize - 1);
    assert_eq!(history.peek(oldest), Some(&file("0.nak")));
    assert_eq!(history.peek(oldest - 1), None);
    assert_eq!(history.peek(0), Some(&file(&format!("{}.nak", MAX_HISTORY - 1))));

    write_entry(&mut history, HistoryWrite::Step(-3), file("stepped.nak"));
    write_entry(&mut history, HistoryWrite::Replace, page(HostPage::Settings));
    assert_eq!(history.peek(0), Some(&page(HostPage::Settings)));
    assert!(history.peek(3).is_some() && history.peek(4).is_none());
}

// Catches a Leave after a refused new address that keeps the refused entry for Forward, a Leave on the first entry that
// keeps it, and a Leave after a Back or a Forward that lands anywhere but on the entry the person stepped from.
#[test]
fn leave_returns_to_the_entry_the_person_came_from_and_drops_the_refused_one() {
    let mut history = build_history(&[page(HostPage::Home), file("refused.nak")]);
    assert_eq!(history.peek_leave(), Some(&page(HostPage::Home)));
    write_entry(&mut history, HistoryWrite::Leave, page(HostPage::Home));
    assert_eq!(history, History::new(page(HostPage::Home)));

    let mut alone = History::new(file("refused.nak"));
    assert_eq!(alone.peek_leave(), None);
    write_entry(&mut alone, HistoryWrite::Leave, page(HostPage::Home));
    assert_eq!(alone, History::new(page(HostPage::Home)));

    let entries = [
        page(HostPage::Home),
        file("app1.nak"),
        file("app2.nak"),
        file("other.nak"),
    ];
    let mut back = build_history(&entries);
    write_entry(&mut back, HistoryWrite::Step(-1), file("app2.nak"));
    assert_eq!(back.peek_leave(), Some(&file("other.nak")));
    write_entry(&mut back, HistoryWrite::Leave, file("other.nak"));
    let expected = build_history(&[page(HostPage::Home), file("app1.nak"), file("other.nak")]);
    assert_eq!((back.entries, back.index), (expected.entries, expected.index));

    let mut forward = build_history(&entries);
    write_entry(&mut forward, HistoryWrite::Step(-2), file("app1.nak"));
    write_entry(&mut forward, HistoryWrite::Step(1), file("app2.nak"));
    write_entry(&mut forward, HistoryWrite::Leave, file("app1.nak"));
    assert_eq!(forward.peek(0), Some(&file("app1.nak")));
    assert_eq!(forward.peek(1), Some(&file("other.nak")));
}

// Catches a Forward pressed while a Back loads, a step of 0, that a later Leave takes for a step and removes the last
// entry while it stays on its index, or that drops the Back before it, so the Leave cuts the Forward entries
#[test]
fn a_step_of_0_leaves_the_entry_a_leave_returns_to_as_it_was() {
    let mut history = build_history(&[page(HostPage::Home), file("refused.nak")]);
    write_entry(&mut history, HistoryWrite::Step(0), file("refused.nak"));
    assert_eq!(history.peek_leave(), Some(&page(HostPage::Home)));
    write_entry(&mut history, HistoryWrite::Leave, page(HostPage::Home));
    assert_eq!(history, History::new(page(HostPage::Home)));

    let mut back = build_history(&[page(HostPage::Home), file("app1.nak"), file("app2.nak")]);
    write_entry(&mut back, HistoryWrite::Step(-1), file("app1.nak"));
    write_entry(&mut back, HistoryWrite::Step(0), file("app1.nak"));
    assert_eq!(back.peek_leave(), Some(&file("app2.nak")));
    write_entry(&mut back, HistoryWrite::Leave, file("app2.nak"));
    let expected = build_history(&[page(HostPage::Home), file("app2.nak")]);
    assert_eq!((back.entries, back.index), (expected.entries, expected.index));
}

// Catches a push or a step that does not save the offsets the View leaves with, a step or a Leave that does not give back
// the offsets of the entry it enters, a replace that saves, and an entry that holds a save it did not make
#[test]
fn a_push_and_a_step_save_the_offsets_they_leave_and_a_return_gives_them_back() {
    let offsets_at = |y: i32| SavedScroll {
        scale_permille: 1000,
        offsets: vec![ScrollOffset { id: 7, offset: [0, y] }],
        stuck_ids: Vec::new(),
    };
    let mut history = History::new(file("a.nak"));
    let pushed = history.write(HistoryWrite::Push, file("b.nak"), Some(offsets_at(100)));
    assert_eq!(pushed, None);
    assert_eq!(history.peek(0).unwrap().scroll, None);
    assert_eq!(history.peek(-1).unwrap().scroll, Some(offsets_at(100)));
    let replaced = history.write(HistoryWrite::Replace, file("b.nak"), Some(offsets_at(5)));
    assert_eq!(replaced, None);
    assert_eq!(history.peek(0).unwrap().scroll, None);

    let entered = history.write(HistoryWrite::Step(-1), file("a.nak"), Some(offsets_at(200)));
    assert_eq!(entered, Some(offsets_at(100)));
    assert_eq!(history.peek(1).unwrap().scroll, Some(offsets_at(200)));
    let entered = history.write(HistoryWrite::Step(1), file("b.nak"), Some(offsets_at(300)));
    assert_eq!(entered, Some(offsets_at(200)));

    history.write(HistoryWrite::Push, file("c.nak"), Some(offsets_at(400)));
    let entered = history.write(HistoryWrite::Leave, file("b.nak"), Some(offsets_at(500)));
    assert_eq!(entered, Some(offsets_at(400)));
}

fn page(page: HostPage) -> HistoryEntry {
    HistoryEntry {
        address: ViewAddress::Page(page),
        slug: None,
        scroll: None,
    }
}

fn file(name: &str) -> HistoryEntry {
    HistoryEntry {
        address: ViewAddress::Guest(GuestAddress::file(PathBuf::from(name))),
        slug: None,
        scroll: None,
    }
}

fn build_history(entries: &[HistoryEntry]) -> History {
    let mut history = History::new(entries[0].clone());
    for entry in &entries[1..] {
        write_entry(&mut history, HistoryWrite::Push, entry.clone());
    }
    history
}

fn write_entry(history: &mut History, write: HistoryWrite, entry: HistoryEntry) {
    history.write(write, entry, None);
}
