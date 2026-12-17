#![allow(clippy::unwrap_used, reason = "a test reports a broken folder by panicking")]

use std::fs;
use std::path::PathBuf;

use super::*;
use crate::site::tests::link_folder;

struct PagesFolder(PathBuf);

impl PagesFolder {
    fn create(name: &str, files: &[(&str, &str)]) -> Self {
        let path = std::env::temp_dir().join(format!("nak-pack-pages-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&path);
        for (file, text) in files {
            let file = path.join(file);
            fs::create_dir_all(file.parent().unwrap()).unwrap();
            fs::write(file, text).unwrap();
        }
        Self(path)
    }
}

impl Drop for PagesFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

// Catches misplaced folder home pages, pages grouped under the wrong folder, and skipped build folders appearing.
#[test]
fn menu_lists_every_page_under_its_folder_with_its_title() {
    let folder = PagesFolder::create(
        "menu",
        &[
            ("README.md", "# About [this](https://example.com) `Vec<T>`\n"),
            ("apple.md", "no heading"),
            ("Zebra.MARKDOWN", "A [draft]\n===\n"),
            ("guide/index.md", "# Guide\n"),
            ("guide/README.md", "# Read me\n"),
            ("guide/my notes (1).md", "# One & two\n"),
            ("guide/SUMMARY.md", "# Summary\n"),
            ("guide/deep/a_b.md", ""),
            ("guide/picture.png", ""),
            ("plain/b.md", "# B\n"),
            ("target/doc.md", "# Built\n"),
            (".github/notes.md", "# Hidden\n"),
        ],
    );
    let rows = [
        (0, "About this `Vec<T>`", "README.md"),
        (0, "apple", "apple.md"),
        (0, "Guide", "guide/index.md"),
        (1, "Read me", "guide/README.md"),
        (1, "deep", ""),
        (2, "a_b", "guide/deep/a_b.md"),
        (1, "One & two", "guide/my%20notes%20(1).md"),
        (0, "plain", ""),
        (1, "B", "plain/b.md"),
        (0, "A [draft]", "Zebra.MARKDOWN"),
    ];
    let menu = build_menu(&folder.0);
    assert_eq!(
        read_rows(&menu),
        rows.map(|(depth, title, path)| (depth, title.into(), path.into()))
    );
}

// Catches symlinks escaping the folder root or cycling back to an ancestor entering the menu.
#[test]
fn menu_skips_escaping_and_cyclic_symlinks() {
    let base = PagesFolder::create(
        "links",
        &[("site/a/page.md", "# Page\n"), ("outside/secret.md", "# Secret\n")],
    );
    let site = base.0.join("site");
    link_folder(&site, &site.join("a").join("root"));
    link_folder(&base.0.join("outside"), &site.join("away"));
    assert_eq!(
        build_menu(&site),
        format!("{GENERATED_MENU_MARKER}- [a]()\n  - [Page](a/page.md)\n")
    );
}

// Catches a truncated menu dropping the folder home page or omitting the trailing truncation row.
#[test]
fn truncated_menu_keeps_home_and_appends_omitted_row() {
    let folder = PagesFolder::create(
        "limits",
        &[("a/1.md", "# One\n"), ("b.md", "# B\n"), ("readme.md", "# Home\n")],
    );
    let [home, one, b] = ["- [Home](readme.md)\n", "- [a]()\n  - [One](a/1.md)\n", "- [B](b.md)\n"];
    for (max_entries, max_pages, rows) in [(3, 100, [home, b]), (100, 2, [home, one])] {
        assert_eq!(
            build_limited_menu(&folder.0, max_entries, max_pages),
            format!("{GENERATED_MENU_MARKER}{}{OMITTED_PAGES_ROW}", rows.concat())
        );
    }
}

// Catches Markdown formatting left in plain document titles and nested pages leaking into top-level listings.
#[test]
fn top_level_documents_have_plain_titles() {
    let folder = PagesFolder::create(
        "documents",
        &[
            ("README.md", "# The **bold** [link](a.md) \\*\n"),
            ("a.md", "# `Vec<*T>` in C:\\dir\n"),
            ("my_notes +1+.markdown", "no heading"),
            ("guide/b.md", "# B\n"),
        ],
    );
    let found: Vec<_> = (list_documents(&folder.0).into_iter())
        .map(|page| (page.path, page.title, page.size))
        .collect();
    let expected = [
        ("README.md", "The bold link *", 31),
        ("a.md", "Vec<*T> in C:\\dir", 22),
        ("my_notes%20+1+.markdown", "my_notes +1+", 10),
    ];
    assert_eq!(
        found,
        expected.map(|(path, title, size)| (path.to_owned(), title.to_owned(), size))
    );
}

// Catches headings taken from code blocks, unflattened nested links/images/HTML tags, and missed headings.
#[test]
fn page_title_comes_from_first_heading() {
    let rows = [
        ("text\n\n## Second level ##\n# Later\n", Some("Second level")),
        ("# C#\n", Some("C#")),
        ("#hashtag\n\n```sh\n# code\n```\nName\r\n====\r\n", Some("Name")),
        (
            "<h1 align=\"center\">\n  <img src=\"a.png\">\n  The <b>NA</b>K<br>app\n</h1>\n",
            Some("The NAK app"),
        ),
        ("# ![logo](a.png)\n\n# Real\n", Some("Real")),
        ("# [![logo](a.png) Name](b.md) **bold** [x\n", Some("Name **bold** [x")),
        ("# [1.0] `a[0` ]\n", Some("[1.0] `a[0` ]")),
        ("text\n", None),
    ];
    for (text, title) in rows {
        let found = find_page_title(text).map(|title| title.replace('\\', ""));
        assert_eq!(found.as_deref(), title, "{text:?}");
    }
}

// Catches deeply nested folders overflowing the menu thread stack, long titles triggering quadratic escaping, and a
// menu exceeding the viewer's buffer.
#[test]
fn hostile_folder_stays_within_menu_limits() {
    let folder = PagesFolder::create("hostile", &[("readme.md", "# Home\n")]);
    let root = fs::canonicalize(&folder.0).unwrap();
    let deep = root.join(["d"; 1_400].join("/").replace('/', std::path::MAIN_SEPARATOR_STR));
    fs::create_dir_all(&deep).unwrap();
    fs::write(deep.join("page.md"), "# Deep\n").unwrap();
    let title = format!("# {}", "[".repeat(16_000));
    // 506 rows would leave 52 bytes before `MAX_MENU_BYTES`, less than the marker and omitted-pages row need together.
    for page in 1_000..1_600 {
        fs::write(root.join(format!("{page}.md")), &title).unwrap();
    }
    let menu = thread::Builder::new()
        .stack_size(2 << 20)
        .spawn(move || build_menu(&root))
        .unwrap()
        .join()
        .unwrap();
    assert!(menu.len() <= MAX_MENU_BYTES, "{}", menu.len());
    assert!(menu.lines().all(|line| line.len() < 2_048));
    assert!(menu.ends_with(OMITTED_PAGES_ROW) && !menu.contains("Deep"));
    assert!(menu.contains("(readme.md)"));
}

fn read_rows(menu: &str) -> Vec<(usize, String, String)> {
    (menu.lines().skip(2))
        .map(|line| {
            let row = line.trim_start();
            let (title, path) = row.rsplit_once("](").unwrap();
            let [title, path] = [&title[3..], &path[..path.len() - 1]].map(|text| text.replace('\\', ""));
            ((line.len() - row.len()) / 2, title, path)
        })
        .collect()
}
