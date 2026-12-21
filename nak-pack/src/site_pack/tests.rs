#![allow(clippy::unwrap_used, reason = "a panic fails the test")]

use std::env;
use std::process;

use nak_abi::nak_file::parse_nak_envelope;
use nak_pack::one_file::read_nak_file;

use super::*;
use crate::tests::build_pack;

const SEED: [u8; 32] = [0x2A; 32];

struct TempFolder(PathBuf);

impl TempFolder {
    fn create(name: &str, files: &[(&str, &[u8])]) -> Self {
        let folder = env::temp_dir().join(format!("nak-pack-{name}-{}", process::id()));
        let _ = fs::remove_dir_all(&folder);
        for (path, bytes) in files {
            let path = folder.join(path);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        fs::write(folder.join("k.key"), SEED).unwrap();
        Self(folder)
    }

    fn pack(&self, input: &str, out: &str) -> Pack {
        build_pack(&self.0.join(input), &self.0.join("k.key"), &self.0.join(out))
    }
}

impl Drop for TempFolder {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn a_site_refuses_what_it_cannot_hold_and_an_elf_the_flags_of_a_site() {
    let files: [(&str, &[u8]); 9] = [
        ("a.md", b"page"),
        ("SUMMARY.md", b"- [A](a.md)"),
        ("app.elf", b"elf"),
        ("app/Cargo.toml", b""),
        ("app/README.md", b"page"),
        ("book/book.toml", b""),
        ("away/book.toml", b"[book]\nsrc = \"..\""),
        ("key/a.md", b"[k](k.txt)"),
        ("key/k.txt", &SEED),
    ];
    let folder = TempFolder::create("site-refusals", &files);
    let pack = |input: &str| folder.pack(input, "site.nak");
    let rows = [
        (
            Pack {
                is_one_file: true,
                ..pack("a.md")
            },
            "does not take --one-file",
        ),
        (
            Pack {
                assets: Some("x".into()),
                ..pack("a.md")
            },
            "does not take --assets",
        ),
        (folder.pack("a.md", "Index.nak"), "pass --name <name>"),
        (folder.pack("a.md", "site.zip"), "does not end in .nak"),
        (pack("SUMMARY.md"), "pass the folder"),
        (pack("missing.md"), "missing.md does not exist"),
        (pack("app"), "nak-pack build"),
        (
            pack("book"),
            "whose src is not a directory inside it containing SUMMARY.md",
        ),
        (
            pack("away"),
            "whose src is not a directory inside it containing SUMMARY.md",
        ),
        (pack("key"), "/k.txt holds the bytes of the publisher key"),
    ];
    for (pack, reason) in rows {
        let error = write_site(&pack).unwrap_err();
        assert!(error.contains(reason), "{error}");
        assert!(!pack.out.exists(), "{reason}");
    }
    for (pack, flag) in [
        (
            Pack {
                name: Some("x".into()),
                ..pack("app.elf")
            },
            "--name",
        ),
        (
            Pack {
                app_version: Some(1),
                ..pack("app.elf")
            },
            "--app-version",
        ),
    ] {
        assert!(crate::write_pack(&pack).unwrap_err().contains(flag));
    }
}

#[test]
fn each_link_that_the_pack_does_not_follow_gives_its_line_and_its_reason() {
    let source = "---\ntitle: x\n---\n[a](../b.md) [b](Img/Flow.png)\n\n<p>\n<img src='gone.png'>\n<img src='gone.png'></p>\n\n[c](empty)\n[d](.x/y.md)\n\
        [e](https://a.org) <a@b.org> [f](#g) [h]() [i](app.nak) [j](?k) [l](./) [m](Img/flow.png) [n](raw.md)\n";
    let files: [(&str, &[u8]); 4] = [
        ("a.md", source.as_bytes()),
        ("Img/flow.png", b"1"),
        ("empty/x.txt", b"2"),
        ("raw.md", b"\xFF [x](gone.md)"),
    ];
    let folder = TempFolder::create("site-warnings", &files);
    let report = write_site(&folder.pack("a.md", "site.nak")).unwrap();
    let shown = folder.0.display().to_string();
    let warnings: Vec<String> = (report.lines().filter_map(|line| line.strip_prefix("warning: ")))
        .map(|line| line.replace(&shown, "R"))
        .collect();
    assert_eq!(
        warnings,
        [
            "R/a.md:4: ../b.md is outside R",
            "R/a.md:4: Img/Flow.png does not exist, the folder holds Img/flow.png",
            "R/a.md:7: gone.png does not exist",
            "R/a.md:8: gone.png does not exist",
            "R/a.md:10: empty is a folder without index.md or README.md",
            "R/a.md:11: .x/y.md has a name that nak does not serve",
            "R/raw.md is not UTF-8 text, so its links are not followed",
        ]
    );
    assert!(report.contains("named site, 2 pages and 1 file"), "{report}");
}

// Covers title sanitization, a title from an included heading, `--name` app_id parity, backend `/` home omission, and
// stale `.sym`/`.nakidx` removal.
#[test]
fn the_name_the_title_and_the_home_come_from_the_flags_the_stem_and_the_pages() {
    let heading = format!(
        "# The `nak` \u{202E}*guide* <a href=\"#x\">a < b</a> {}\n",
        "é".repeat(100)
    );
    let deep = format!("plain/{}a.md", "d/".repeat(40));
    let files: [(&str, &[u8]); 11] = [
        ("a.md", heading.as_bytes()),
        ("b.md", b"# a\xFF title"),
        ("app/b.md", b"# B"),
        ("app/c.md", b"# C"),
        ("app/guide/index.md", b"# Guide"),
        ("plain/index.md", b"# Plain"),
        (&deep, b"# Deep"),
        ("book/book.toml", b""),
        ("book/title.md", b"# Included"),
        ("book/src/SUMMARY.md", b"- [A](a.md)"),
        ("book/src/a.md", b"{{#include ../title.md}}"),
    ];
    let folder = TempFolder::create("site-title", &files);
    for name in ["site.sym", "site.nakidx"] {
        fs::write(folder.0.join(name), "of an app").unwrap();
    }
    let read = |pack: &Pack| {
        let report = write_site(pack).unwrap();
        assert!(
            !report.contains("warning: ") || pack.input.ends_with("b.md") || report.contains("leaves out"),
            "{report}"
        );
        let file = read_nak_file(&pack.out).unwrap();
        let envelope = parse_nak_envelope(&file.image).unwrap();
        let header = envelope.header;
        let has_home = file.assets.unwrap().find("/").is_some();
        (
            envelope.title.unwrap().to_owned(),
            header.app_id,
            header.app_version,
            has_home,
        )
    };
    let (title, app_id, version, has_home) = read(&folder.pack("a.md", "site.nak"));
    assert!(
        title.starts_with("The nak guide a < b éé") && title.len() <= MAX_TITLE_BYTES,
        "{title}"
    );
    assert!(has_home && version > 1_700_000_000);
    assert!(!folder.0.join("site.sym").exists() && !folder.0.join("site.nakidx").exists());
    let named = Pack {
        name: Some("site".to_owned()),
        app_version: Some(7),
        ..folder.pack("b.md", "index.nak")
    };
    assert_eq!(read(&named), ("site".to_owned(), app_id, 7, true));
    for (menu, title, has_home) in [
        ("- [Home](/)\n- [B](b.md)\n", "wiki", false),
        ("# T\n\n## [C](c.md)\n\n- Intro [C](c.md)\n  - [B](b)\n", "B", true),
        ("- Soon\n\nRead the [Guide](guide/)\n", "Guide", true),
        ("[Guide](guide)\n", "Guide", false),
    ] {
        fs::write(folder.0.join("app/SUMMARY.md"), menu).unwrap();
        let packed = read(&folder.pack("app", "wiki.nak"));
        assert_eq!((&*packed.0, packed.3), (title, has_home), "{menu}");
    }
    assert_eq!(read(&folder.pack("book", "book.nak")).0, "Included");
    let plain = folder.pack("plain", "wiki.nak");
    let packed = read(&plain);
    assert_eq!((&*packed.0, packed.3), ("Plain", true));
    assert!(
        write_site(&plain)
            .unwrap()
            .contains("has pages that the generated menu leaves out")
    );
}
