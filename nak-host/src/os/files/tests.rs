#[cfg(target_os = "linux")]
use std::path::{Path, PathBuf};

use super::*;
use crate::data_dir::tests::TempDir;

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
        "http:example.org",
        "",
    ];
    for url in refused {
        assert!(open_and_collect(url).is_err(), "{url}");
    }
    assert!(take_opened_urls().is_empty());
    let addresses = [
        "https://example.org/a%20b",
        "http://example.org/a",
        "mailto:a@b.org?subject=x",
    ];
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
    assert_eq!(judge(LauncherOutcome::Exited(MISSING_TOOL_EXIT), false), None);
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

// The user of the process is an argument, so a run as an administrator checks the same thing
#[cfg(windows)]
#[test]
fn an_owner_is_the_person_the_administrators_another_account_or_unknown() {
    use super::os::{classify_owner, parse_sid, read_user_sid};

    let user = read_user_sid().unwrap();
    assert_eq!(classify_owner(&user, &user), FolderOwner::Person);
    let administrators = parse_sid("S-1-5-32-544");
    assert_eq!(classify_owner(&administrators, &user), FolderOwner::Administrators);
    let unknown = parse_sid("S-1-5-21-1-2-3-1001");
    assert_eq!(classify_owner(&unknown, &user), FolderOwner::UnknownAccount);
    assert!(matches!(classify_owner(&user, &unknown), FolderOwner::OtherAccount(_)));
    // Everyone owns every folder of a FAT32 or exFAT stick, and SYSTEM what a service makes
    for group in ["S-1-1-0", "S-1-5-18", "S-1-5-32-546"] {
        assert_eq!(
            classify_owner(&parse_sid(group), &user),
            FolderOwner::UnknownAccount,
            "{group}"
        );
    }
}

#[cfg(target_os = "linux")]
#[test]
fn an_owner_is_the_person_another_account_or_unknown() {
    use super::os::classify_owner;

    assert_eq!(classify_owner(1000, 1000), FolderOwner::Person);
    assert!(matches!(classify_owner(0, 1000), FolderOwner::OtherAccount(_)));
    assert_eq!(classify_owner(2_000_000_000, 1000), FolderOwner::UnknownAccount);
}

#[test]
fn a_folder_the_test_made_raises_no_question_by_its_owner() {
    let root = TempDir::create("files-owner");
    let owner = read_dir_owner(&root.path);
    assert!(!matches!(owner, FolderOwner::OtherAccount(_)), "{owner:?}");
    assert_ne!(owner, FolderOwner::Unreadable);
}

#[cfg(target_os = "linux")]
#[test]
fn the_downloads_folder_of_user_dirs_is_read_with_its_home() {
    use super::os::parse_downloads_dir;

    let home = Path::new("/home/maria");
    let text = "# comment\nXDG_DESKTOP_DIR=\"$HOME/Desktop\"\nXDG_DOWNLOAD_DIR=\"$HOME/Λήψεις\"\n";
    assert_eq!(parse_downloads_dir(text, home), Some(home.join("Λήψεις")));
    let absolute = "XDG_DOWNLOAD_DIR=\"/data/downloads\"\n";
    assert_eq!(
        parse_downloads_dir(absolute, home),
        Some(PathBuf::from("/data/downloads"))
    );
    assert_eq!(
        parse_downloads_dir("XDG_DOWNLOAD_DIR=\"$HOME/\"\n", home),
        Some(home.to_path_buf())
    );
    assert_eq!(parse_downloads_dir("XDG_DOWNLOAD_DIRS=\"x\"\n", home), None);
}

fn open_and_collect(url: &str) -> Result<(), String> {
    open_external_url(url, None, |_| panic!("the test build does not call done"))
}
