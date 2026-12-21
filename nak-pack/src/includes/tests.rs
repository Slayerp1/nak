#![allow(clippy::unwrap_used, reason = "a test reports a broken folder by panicking")]

use std::env;
use std::fs::File;
use std::process;

use crate::site::tests::link_folder;

use super::*;

const LISTING: &str = "\
# ANCHOR: foo_bar
first
# ANCHOR_END: foo_bar
/* ANCHOR: foo */
    second
# ANCHOR: inner
    third
# ANCHOR_END: inner
# ANCHOR_END: foo
between
# ANCHOR: foo
fourth
# ANCHOR_END: foo
# ANCHOR: open
last
";

struct Folder {
    path: PathBuf,
}

impl Folder {
    fn create(name: &str) -> Self {
        let path = env::temp_dir().join(format!("nak-pack-includes-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&path);
        fs::create_dir_all(&path).unwrap();
        Self {
            path: fs::canonicalize(path).unwrap(),
        }
    }

    fn write(&self, name: &str, text: impl AsRef<[u8]>) -> PathBuf {
        let path = name.split('/').fold(self.path.clone(), |path, name| path.join(name));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, text).unwrap();
        path
    }

    fn expand(&self, name: &str, source: &str) -> Option<ExpandedPage> {
        expand_includes(&self.write(name, source), source)
    }
}

impl Drop for Folder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

// Catches mdBook forms that slice the wrong lines, line endings or indentation that break a fence, and misread paths or
// escapes.
#[test]
fn expands_each_include_form_to_expected_lines() {
    let folder = Folder::create("forms");
    folder.write("book.toml", "");
    folder.write("listings/a.rs", LISTING.replace('\n', "\r\n"));
    folder.write("listings/b c#1%25.rs", "one\r\n\r\ntwo\r\n");
    folder.write("listings/marked.rs", "\u{FEFF}one\n");
    folder.write(
        "listings/parts/nested.md",
        "\\{{#include x.rs}}\n- {{#include ../a.rs:foo}}\n",
    );
    for (include, lines) in [
        ("{{#include ../../listings/a.rs:2}}", "first"),
        (
            "{{#include ../../listings/a.rs:10:12}}",
            "between\n# ANCHOR: foo\nfourth",
        ),
        ("{{#include ../../listings/a.rs:14:}}", "# ANCHOR: open\nlast"),
        ("{{#include ../../listings/a.rs::2}}", "# ANCHOR: foo_bar\nfirst"),
        ("{{#include ../../listings/a.rs:foo}}", "    second\n    third"),
        (
            "{{#rustdoc_include ../../listings/a.rs:foo}}",
            "    second\n    third\nfourth",
        ),
        ("{{#include ../../listings/a.rs:foo_bar}}", "first"),
        ("{{#include ../../listings/a.rs:open}}", "last"),
        ("{{#include \"../../listings/b c#1%25.rs\"}}", "one\n\ntwo"),
        ("{{#include \"../../listings/b c#1%25.rs\":3}}", "two"),
        (
            "> {{#include ../../listings/a.rs:foo}} end",
            ">     second\n>     third end",
        ),
        ("{{#include ../../listings/marked.rs}}", "one"),
        ("\\{{#include ../../listings/a.rs}}", "{{#include ../../listings/a.rs}}"),
        ("\\{{#include a}} {{#include b}}", "{{#include a}} {{#include b}}"),
        (
            "{{#include ../../listings/parts/nested.md}}",
            "{{#include x.rs}}\n-     second\n-     third",
        ),
        (
            "{{#playground a.rs}} {{#include ../../listings/a.rs:2}} {{#include",
            "{{#playground a.rs}} first {{#include",
        ),
    ] {
        let page = folder
            .expand("src/guide/page.md", &format!("```\n{include}\n```\n"))
            .unwrap();
        assert_eq!(page.text, format!("```\n{lines}\n```\n"), "{include}");
        assert!(page.failures.is_empty(), "{include}");
    }
}

// Catches out-of-book, hidden, or key files entering a page or watch list, and failed includes dropping their line or
// reason.
#[test]
fn leaves_refused_or_missing_includes_unexpanded() {
    let folder = Folder::create("refused");
    folder.write("book/book.toml", "");
    folder.write("book/.hidden.rs", "secret");
    folder.write("book/dev.key", "secret");
    folder.write("book/a.rs", "a");
    folder.write("book/latin.rs", b"caf\xE9");
    let outside = folder.write("outside/note.rs", "secret");
    link_folder(outside.parent().unwrap(), &folder.path.join("book").join("away"));
    let deep = "missing/".repeat(100) + "a.rs";
    for (path, is_followed) in [
        ("../../outside/note.rs", false),
        ("../away/note.rs", false),
        ("../away/missing.rs", false),
        ("../.hidden.rs", false),
        ("../dev.key", false),
        ("/a.rs", false),
        (&deep, false),
        ("../missing.rs", true),
        ("../latin.rs", true),
        ("../a.rs:gone", true),
        ("page.md", true),
    ] {
        let source = format!("text\n{{{{#include {path}}}}} end\n");
        let page = folder.expand("book/src/page.md", &source).unwrap();
        assert_eq!(page.text, source);
        assert_eq!(page.files.len(), usize::from(is_followed), "{path}");
        assert!(
            matches!(&*page.failures, [(2, reason)] if reason.contains(path)),
            "{path}"
        );
    }
    folder.write("book/src/x.md", "x\n{{#include y.md}}");
    folder.write("book/src/y.md", "y\n{{#include x.md}}");
    let page = folder.expand("book/src/page.md", "text\n{{#include x.md}}").unwrap();
    assert_eq!(page.text, "text\nx\ny\n{{#include x.md}}");
    assert!(matches!(&*page.failures, [(2, reason)] if reason.contains("cycle")));
}

#[test]
fn enforces_include_limits() {
    let folder = Folder::create("limits");
    folder.write("book.toml", "");
    folder.write("a.rs", "a\n".repeat(100));
    let large = File::create(folder.path.join("large.rs")).unwrap();
    large.set_len(MAX_INCLUDE_BYTES / 2 + 1).unwrap();
    let include = "{{#include ../a.rs:1}}\n";
    let page = folder.expand("src/page.md", &include.repeat(MAX_INCLUDES + 1)).unwrap();
    assert_eq!(page.text, "a\n".repeat(MAX_INCLUDES) + include);

    let page = folder
        .expand("src/page.md", &"{{#include ../large.rs:gone}}\n".repeat(2))
        .unwrap();
    let reasons: Vec<&str> = page.failures.iter().map(|(_, reason)| &**reason).collect();
    assert!(matches!(&*reasons, [first, second] if first.ends_with("missing anchor") && second.contains("64 MiB")));

    let prefix = "p".repeat(MAX_INCLUDE_BYTES as usize / 50);
    let source = format!("{prefix}{{{{#include ../a.rs}}}}");
    assert!(folder.expand("src/page.md", &source).unwrap().text == source);

    for level in 1..=12 {
        folder.write(
            &format!("src/{level}.md"),
            format!("{level} {{{{#include {}.md}}}}", level + 1),
        );
    }
    let page = folder.expand("src/page.md", "{{#include 1.md}}").unwrap();
    assert_eq!(page.text, "1 2 3 4 5 6 7 8 9 10 {{#include 11.md}}");
}

#[test]
fn expands_only_pages_under_book_src() {
    let folder = Folder::create("places");
    folder.write("a.rs", "a");
    let include = "{{#include a.rs}}";
    assert!(folder.expand("free.md", include).is_none());
    folder.write("outside/SUMMARY.md", "");
    folder.write("book/SUMMARY.md", "");
    folder.write("book/docs/src/SUMMARY.md", "");
    folder.write("book/src/SUMMARY.md", "");
    folder.write("book/src/a.rs", "a");
    link_folder(&folder.path.join("outside"), &folder.path.join("book").join("away"));
    let book = folder.path.join("book");
    for (toml, src) in [
        ("", Some("src")),
        (
            "[other]\nsrc = \"no\"\n[book]\nsrc = 'docs/src' # pages\n",
            Some("docs/src"),
        ),
        ("\u{FEFF}[book]\nsrc = 'docs/src'", Some("docs/src")),
        ("[book]\n[other]\nsrc = \"docs/src\"", Some("src")),
        ("[book]\nsrc = \".\"", Some("")),
        ("[book]\nsrc = \"src.\"", None),
        ("[book]\nsrc = \"missing\"", None),
        ("[book]\nsrc = \"/outside\"", None),
        ("[book]\nsrc = \"../outside\"", None),
        ("[book]\nsrc = \"away\"", None),
    ] {
        folder.write("book/book.toml", toml);
        assert_eq!(find_book_src(&book), src.map(|src| book.join(src)), "{toml}");
    }
    folder.write("book/book.toml", "");
    assert_eq!(folder.expand("book/src/page.md", include).unwrap().text, "a");
    assert!(folder.expand("book/beside.md", include).is_none());
    assert!(folder.expand("book/src/SUMMARY.md", include).is_none());
}

// Catches link warnings that name a line of the expanded text, which the source file does not have.
#[test]
fn maps_expanded_ranges_to_source_lines() {
    let folder = Folder::create("ranges");
    folder.write("book.toml", "");
    folder.write("a.rs", "one\ntwo\nthree\n");
    folder.write("nested.md", "x\ny\n{{#include a.rs:1:2}}\n");
    let source = "\
text
{{#include ../a.rs}} {{#include ../a.rs:1:2}}
{{#include ../nested.md}}
text
{{#include ../a.rs:2}}
";
    let page = folder.expand("src/page.md", source).unwrap();
    assert_eq!(
        page.text,
        "text\none\ntwo\nthree one\nthree two\nx\ny\none\ntwo\ntext\ntwo\n"
    );
    assert_eq!(page.ranges, [(2..=4, 2), (4..=5, 2), (6..=9, 3), (11..=11, 5)]);
}
