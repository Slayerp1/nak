use super::fuzz::check_bar_text;
use super::*;

const KEY_HEX: &str = "abababababababababababababababababababababababababababababababab";
const TEXT_PIECES: [&str; 32] = [
    "",
    " ",
    "?",
    "#",
    "/",
    "\\",
    ":",
    ".",
    "%",
    "%5c",
    "%2F",
    "%00",
    "%FF",
    "\"",
    "[",
    "]",
    "::1",
    "nak:",
    "nak://",
    "file://",
    "file:",
    "about:",
    "localhost",
    "C",
    "x",
    "wiki.org",
    ".nak",
    ".md",
    "9000",
    "\u{e9}",
    "..",
    "~",
];

#[derive(Debug, PartialEq)]
enum Read {
    LeavesEdit,
    Search(String),
    Page(HostPage),
    Remote { shown: String, typed_host: Option<String> },
    Path(PathBuf),
    Refused,
}

fn read_bar_text(text: &str) -> Read {
    match parse_bar_text(text) {
        Ok(None) => Read::LeavesEdit,
        Ok(Some(BarTarget::Search(text))) => Read::Search(text),
        Ok(Some(BarTarget::Open(TypedAddress { address, typed_host }))) => match address {
            ViewAddress::Page(page) => Read::Page(page),
            ViewAddress::Guest(GuestAddress::Remote(remote)) => Read::Remote {
                shown: remote.to_string(),
                typed_host,
            },
            ViewAddress::Guest(GuestAddress::File { path, .. } | GuestAddress::Folder { folder: path, .. }) => {
                Read::Path(path)
            }
            ViewAddress::Guest(address) => panic!("the bar read {address:?} from {text:?}"),
        },
        Err(_) => Read::Refused,
    }
}

fn read_hint(text: &str) -> String {
    match parse_bar_text(text) {
        Err(hint) => hint,
        other => panic!("{text} gives {other:?}"),
    }
}

fn remote(shown: &str, typed_host: Option<&str>) -> Read {
    Read::Remote {
        shown: shown.to_owned(),
        typed_host: typed_host.map(str::to_owned),
    }
}

fn path(path: &str) -> Read {
    Read::Path(PathBuf::from(path))
}

fn file(path: &str) -> ViewAddress {
    ViewAddress::Guest(GuestAddress::file(PathBuf::from(path)))
}

// Catches a rule of the bar out of its order, a share or a device that reaches the disk, a file name that reaches DNS or
// search, a word that becomes a lookup, and a host that the bar searches
#[test]
fn the_bar_reads_each_text_by_its_first_rule_in_the_order_of_the_rules() {
    let rows = [
        ("", Read::LeavesEdit),
        ("  ?  ", Read::LeavesEdit),
        ("?rust lifetimes", Read::Search("rust lifetimes".to_owned())),
        ("? rust", Read::Search("rust".to_owned())),
        ("?wiki.org", Read::Search("wiki.org".to_owned())),
        ("about:settings", Read::Page(HostPage::Settings)),
        ("ABOUT:HOME", Read::Page(HostPage::Home)),
        ("about:unknown", Read::Refused),
        ("nak://example.org/doom", remote("nak://example.org/doom", None)),
        ("NAK://Example.org", remote("nak://example.org/", None)),
        ("./app.nak", path("./app.nak")),
        ("../app.nak", path("../app.nak")),
        ("./notes", path("./notes")),
        ("./APP.NAK", path("./APP.NAK")),
        ("\"./my app.nak\"", path("./my app.nak")),
        ("\"\\\\server\\share\\x.nak\"", Read::Refused),
        ("\"file:///x/app.nak\"", path("/x/app.nak")),
        ("file:///x/app.nak", path("/x/app.nak")),
        ("FILE://localhost/x/app.nak", path("/x/app.nak")),
        ("file://server/x", Read::Refused),
        ("file://localhost//server/x", Read::Refused),
        ("file:////server/share", Read::Refused),
        ("\\\\server\\share", Read::Refused),
        ("//server", Read::Refused),
        ("/\\server", Read::Refused),
        ("\\/server", Read::Refused),
        ("\\\\?\\C:\\x", Read::Refused),
        ("\\\\.\\pipe\\x", Read::Refused),
        ("\\??\\C:\\x", Read::Refused),
        ("/??/C:/x", Read::Refused),
        ("\\??/x", Read::Refused),
        ("file:///%5C%5Cserver/x", Read::Refused),
        ("file:///x%2Fy.nak", Read::Refused),
        ("file:///x%5cy.nak", Read::Refused),
        ("file:///x%2fy.nak", Read::Refused),
        ("file:///x%00.nak", Read::Refused),
        ("file:///%FF.nak", Read::Refused),
        ("https://x", Read::Refused),
        ("http://x", Read::Refused),
        ("ftp://x", Read::Refused),
        ("mailto:a@b.org", Read::Refused),
        ("mailto:25", Read::Refused),
        ("javascript:x", Read::Refused),
        ("JavaScript:1", Read::Refused),
        ("data:x", Read::Refused),
        ("data:80", Read::Refused),
        ("file:/x", Read::Refused),
        ("c:9000", Read::Refused),
        ("C:foo", Read::Refused),
        ("localhost", remote("nak://localhost/", None)),
        ("LOCALHOST:9000", remote("nak://localhost:9000/", None)),
        ("localhost:9000/app", remote("nak://localhost:9000/app", None)),
        ("localhost:9000?x=1", remote("nak://localhost:9000/?x=1", None)),
        ("127.0.0.1", remote("nak://127.0.0.1/", None)),
        ("[::1]:9000", remote("nak://[::1]:9000/", None)),
        ("wiki.org", remote("nak://wiki.org/", Some("wiki.org"))),
        ("Wiki.Org.", remote("nak://wiki.org/", Some("Wiki.Org."))),
        ("main.rs", remote("nak://main.rs/", Some("main.rs"))),
        ("wiki.org/docs", remote("nak://wiki.org/docs", None)),
        ("example.com/notes.md", remote("nak://example.com/notes.md", None)),
        (
            "notes.md/docs/a.markdown",
            remote("nak://notes.md/docs/a.markdown", None),
        ),
        ("localhost:9000/a.md", remote("nak://localhost:9000/a.md", None)),
        ("notes.md:4433", remote("nak://notes.md:4433/", None)),
        ("nak://notes.md", remote("nak://notes.md/", None)),
        ("wiki.org#sec", remote("nak://wiki.org/#sec", None)),
        ("host.example:9000", remote("nak://host.example:9000/", None)),
        (
            "example.xn--p1ai",
            remote("nak://example.xn--p1ai/", Some("example.xn--p1ai")),
        ),
        ("myserver:9000", remote("nak://myserver:9000/", None)),
        ("myserver.:9000", remote("nak://myserver:9000/", None)),
        ("[::1]x", Read::Refused),
        ("[::1]:abc", Read::Refused),
        ("wiki.org//x", Read::Refused),
    ];
    for (text, expected) in rows {
        assert_eq!(read_bar_text(text), expected, "{text:?}");
    }
    if !cfg!(windows) {
        assert_eq!(read_bar_text("/x/app.nak"), path("/x/app.nak"));
    }
    let searches = [
        "v0.1",
        "1.2",
        "127.1",
        "doom",
        "chat",
        "docs",
        "rs",
        "ai.",
        ".org",
        "index.html",
        "Cargo.toml",
        "my_script.py",
        "test_utils.rs",
        "me@example.com",
        "me@example.md",
        "docs/notes.md/",
        "my notes.md",
        "std::notes.md",
        "foo..com",
        "-x.com",
        "localhost.",
        "127.0.0.1.",
        ":9000",
        "myserver:0",
        "myserver:99999",
        "localhost:99999",
        "tel:6912345678",
        "std::vec",
        "rust:lifetimes",
        "wiki.org:",
        "[tag]",
        "\"exact phrase\"",
        "\"wiki.org\"",
        "nak: how to install",
        "wiki.org tutorial",
        "rust: lifetimes",
        "\u{43f}\u{440}\u{438}\u{43c}\u{435}\u{440}.\u{440}\u{444}",
        "\u{3c0}\u{3b1}\u{3c1}\u{3ac}\u{3b4}\u{3b5}\u{3b9}\u{3b3}\u{3bc}\u{3b1}.gr",
    ];
    for text in searches {
        assert_eq!(read_bar_text(text), Read::Search(text.to_owned()), "{text:?}");
    }
}

// Catches a refusal that leaves the person without the form the bar takes
#[test]
fn a_refused_link_form_a_bare_file_name_and_another_scheme_name_the_form_the_bar_takes() {
    for text in ["nak:/chat", "nak:wiki.org", "nak:9000", "NAK:x"] {
        assert_eq!(read_hint(text), NAK_LINK_HINT, "{text}");
    }
    for (text, typed) in [
        ("secret.nak", "./secret.nak"),
        ("NOTES.NAK", "./NOTES.NAK"),
        ("docs/readme.nak", "./docs/readme.nak"),
    ] {
        let expected = format!("write {typed} for a file in this folder");
        assert_eq!(read_hint(text), expected, "{text}");
    }
    for (text, typed, server) in [
        ("notes.md", "./notes.md", Some("nak://notes.md")),
        ("README.MD", "./README.MD", Some("nak://README.MD")),
        ("notes.md?x=1#top", "./notes.md", Some("nak://notes.md?x=1#top")),
        ("notes.markdown", "./notes.markdown", None),
        ("my_notes.md#top", "./my_notes.md", None),
        ("docs/notes.md", "./docs/notes.md", None),
        ("a.b/c.markdown", "./a.b/c.markdown", None),
    ] {
        let server = server.map_or_else(String::new, |address| format!(", or {address} for a server"));
        let expected = format!("write {typed} for a file in this folder{server}");
        assert_eq!(read_hint(text), expected, "{text}");
    }
    for text in ["https://x", "mailto:25", "data:80", "mailto:a@notes.md"] {
        assert_eq!(read_hint(text), SCHEME_HINT, "{text}");
    }
    if !cfg!(windows) {
        for text in ["C:foo", "c:9000"] {
            assert_eq!(read_hint(text), SCHEME_HINT, "{text}");
        }
    }
}

// Catches a drive path of Windows that the bar refuses, a file address that keeps the slash before its drive or drops it
// before a drive without a separator, a hint without the path the person meant, and a path without a drive that opens
// the root of the drive without a hint
#[cfg(windows)]
#[test]
fn the_bar_reads_the_paths_and_the_drives_of_windows() {
    let rows = [
        ("C:\\x\\app.nak", path("C:\\x\\app.nak")),
        ("C:/x/app.nak", path("C:/x/app.nak")),
        ("C://x/app.nak", path("C://x/app.nak")),
        (".\\app.nak", path(".\\app.nak")),
        ("..\\app.nak", path("..\\app.nak")),
        ("\"C:\\x\\my app.nak\"", path("C:\\x\\my app.nak")),
        ("file:///C:/a%20b/app.nak", path("C:/a b/app.nak")),
        ("file:///C:foo.nak", path("/C:foo.nak")),
    ];
    for (text, expected) in rows {
        assert_eq!(read_bar_text(text), expected, "{text:?}");
    }
    assert_eq!(read_hint("C:foo"), "write C:\\foo for a file or folder");
    assert_eq!(read_hint("c:9000"), "write c:\\9000 for a file or folder");
    let folder = std::env::current_dir().unwrap();
    let drive = folder
        .components()
        .next()
        .unwrap()
        .as_os_str()
        .to_string_lossy()
        .into_owned();
    for (text, in_folder, at_root) in [
        ("/name", "./name", "\\name"),
        ("\\name", ".\\name", "\\name"),
        ("/x/app.nak", "./x/app.nak", "\\x\\app.nak"),
    ] {
        let expected = format!(
            "write {in_folder} for a file or folder in this folder, or {drive}{at_root} for the root of the drive"
        );
        assert_eq!(read_hint(text), expected, "{text}");
    }
}

// Catches a home path that goes to a search or keeps its quotes, a tail or a home folder that turns it into the path of a
// share, and a home path that opens without a home folder.
#[test]
fn a_home_path_opens_under_the_home_folder_and_is_refused_without_one() {
    let home = std::env::home_dir().unwrap();
    for (text, tail) in [
        ("~/app.nak", "/app.nak"),
        ("~/my apps", "/my apps"),
        ("\"~/my apps\"", "/my apps"),
    ] {
        let expected = format!(
            "{}{tail}",
            home.to_str().unwrap().trim_end_matches(std::path::is_separator)
        );
        assert_eq!(read_bar_text(text), path(&expected), "{text:?}");
    }
    if cfg!(windows) {
        assert_eq!(read_bar_text("~\\my apps"), read_bar_text("~/my apps"));
    }
    let root = if cfg!(windows) { "C:\\" } else { "/" };
    let bare_root = root.trim_end_matches(std::path::is_separator);
    let ada = format!("{root}ada");
    for (home, text, expected) in [
        (ada.as_str(), "~/app.nak", format!("{ada}/app.nak")),
        (ada.as_str(), "~//server/app.nak", format!("{ada}//server/app.nak")),
        (ada.as_str(), "~/C:\\app.nak", format!("{ada}/C:\\app.nak")),
        (root, "~/app.nak", format!("{bare_root}/app.nak")),
    ] {
        assert_eq!(
            expand_home_path(text, Some(Path::new(home))),
            Ok(expected),
            "{home} {text}"
        );
    }
    assert!(expand_home_path("~/app.nak", None).is_err());
    assert!(expand_home_path("~/app.nak", Some(Path::new("ada"))).is_err());
}

// Catches a panic of the bar or a text that breaks a rule of `check_bar_text`
#[test]
fn every_text_of_three_pieces_keeps_the_rules_of_the_bar() {
    for first in TEXT_PIECES {
        for second in TEXT_PIECES {
            for third in TEXT_PIECES {
                check_bar_text(&format!("{first}{second}{third}"));
            }
        }
    }
}

// Catches a list the update script wrote out of order, which the binary search of the host rule misses
#[test]
fn the_top_level_domains_are_lowercase_ascii_in_ascending_byte_order() {
    assert!(TLDS.windows(2).all(|pair| pair[0].as_bytes() < pair[1].as_bytes()));
    let is_label =
        |name: &&str| (name.bytes()).all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-');
    assert!(TLDS.iter().all(is_label));
    for name in ["com", "org", "rs", "xn--p1ai"] {
        assert!(TLDS.binary_search(&name).is_ok(), "{name}");
    }
}

// Catches a command line that opens about pages or a file address as files, changes a path, drops the key of a link,
// or refuses a share that a double click on a file hands over
#[test]
fn the_command_line_opens_pages_addresses_and_paths_as_typed_and_keeps_a_share() {
    let read = |arg: &str| parse_command_line_address(OsStr::new(arg));
    assert_eq!(read("about:settings"), Ok(ViewAddress::Page(HostPage::Settings)));
    assert!(read("about:unknown").is_err());
    let link = format!("nak://example.org/app?nak-key={KEY_HEX}");
    let Ok(ViewAddress::Guest(GuestAddress::Remote(remote))) = read(&link) else {
        panic!("{link} opens an address");
    };
    assert!(remote.key().is_some());
    assert_eq!(read("nak:/chat"), Err(NAK_LINK_HINT.to_owned()));
    for arg in ["https://x", "file:///x/app.nak"] {
        assert_eq!(read(arg), Err(SCHEME_HINT.to_owned()), "{arg}");
    }
    for (arg, expected) in [
        ("hello", "hello"),
        ("hello.nak", "hello.nak"),
        ("HELLO.NAK", "HELLO.NAK"),
        ("\\\\server\\share\\x.nak", "\\\\server\\share\\x.nak"),
    ] {
        assert_eq!(read(arg), Ok(file(expected)), "{arg}");
    }
}

// Catches an argument outside UTF-8 that changes or fails to open
#[test]
fn an_argument_outside_utf8_stays_as_typed() {
    #[cfg(unix)]
    let arg = {
        use std::os::unix::ffi::OsStrExt;
        OsStr::from_bytes(b"app\xff").to_os_string()
    };
    #[cfg(windows)]
    let arg = {
        use std::os::windows::ffi::OsStringExt;
        std::ffi::OsString::from_wide(&[0x61, 0xD800])
    };
    let expected = ViewAddress::Guest(GuestAddress::file(PathBuf::from(arg.clone())));
    assert_eq!(parse_command_line_address(&arg), Ok(expected));
}

// Catches a path left relative to a folder that changes, a page that becomes a file, and a file name that Windows reads as
// a device
#[test]
fn a_path_becomes_absolute_and_a_device_it_did_not_name_is_refused() {
    let Ok(ViewAddress::Guest(GuestAddress::File { path, .. })) = make_absolute(file("./x.nak")) else {
        panic!("a relative path becomes absolute");
    };
    assert!(path.is_absolute());
    assert!(path.ends_with("x.nak"));
    let page = ViewAddress::Page(HostPage::Settings);
    assert_eq!(make_absolute(page.clone()), Ok(page));
    if cfg!(windows) {
        assert!(make_absolute(file("CON")).is_err());
    }
    let device = Path::new("\\\\.\\CON");
    assert!(is_new_device_path(Path::new("CON.nak"), device));
    let named = Path::new("\\\\.\\C:\\x.nak");
    assert!(!is_new_device_path(named, named));
}
