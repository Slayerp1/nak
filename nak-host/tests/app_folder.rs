//! Folders of an app opened from the disk with the real binary of nak, judged by the picture that `--screenshot` writes.
#![allow(
    clippy::unwrap_used,
    clippy::panic,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::fs;

use screenshot::{PUBLISHER_SEED, TestFolder, pack_guest};

#[allow(dead_code, reason = "each test file reads some of the fields of a page")]
mod screenshot;

const SORTED_COLOR: [u8; 3] = [0xA6, 0xE3, 0xA1];

// Catches a limit of a later frame under the one of the first, which stops an app that works on data once it arrives
#[test]
fn an_app_that_sorts_a_large_list_in_its_second_frame_draws_the_sorted_list() {
    let folder = create_app_folder("late-sort", "late_sort");
    fs::write(folder.path.join("seed.txt"), "nak").unwrap();
    let Some(page) = folder.draw(".") else {
        return;
    };
    assert!(page.unwrap().pixels.iter().all(|pixel| *pixel == SORTED_COLOR));
}

// Catches missing-glyph boxes for tabs and Windows line ends, and spurious empty lines after overflowing spaces before
// `\r\n`.
#[test]
fn a_file_with_tabs_and_windows_line_ends_draws_as_one_with_spaces_and_plain_line_ends() {
    let folder = create_app_folder("file-text", "file_text");
    let draw = |text: &str| {
        fs::write(folder.path.join("note.txt"), text).unwrap();
        folder.draw(".").map(|page| page.unwrap().pixels)
    };
    let first = "if ready {".to_owned() + &" ".repeat(400);
    let Some(tabs) = draw(&(first.clone() + "\r\n\tstart()\r\n\t\twait\tnow\r\n}\r\n")) else {
        return;
    };
    let spaces = draw(&(first + "\n    start()\n        wait    now\n}\n")).unwrap();
    assert!(tabs == spaces);
    assert!(tabs != draw("").unwrap());
}

fn create_app_folder(name: &str, guest: &str) -> TestFolder {
    let folder = TestFolder::create(name);
    fs::write(folder.path.join("index.nak"), pack_guest(guest, &PUBLISHER_SEED)).unwrap();
    folder
}
