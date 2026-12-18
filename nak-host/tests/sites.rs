//! End-to-end test packing pages with `nak-pack` and opening them in `nak` from disk and through `nakd` with a loopback
//! backend.
#![allow(
    clippy::unwrap_used,
    reason = "a panic of a helper of the test fails the test with its message"
)]

use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use nakd::{BackendOptions, Reply, Request, Router, Server};

use screenshot::{PUBLISHER_SEED, TestFolder};

#[allow(dead_code, reason = "each test file reads some of the fields of a page")]
mod screenshot;

const PICTURE: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../guests/showcase/assets/photo-6.webp");
const TARGET: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../target/site-e2e");

struct Nakd {
    child: Child,
    /// The address it prints, up to the route.
    origin: String,
    key: String,
}

impl Nakd {
    fn start(folder: &Path, upstream: u16, port: &str) -> Self {
        let mut child = Command::new(find_binary("nakd"))
            .current_dir(folder)
            .args(["site.nak", "--key", "publisher.key", "--port", port])
            .args(["--upstream", &format!("127.0.0.1:{upstream}")])
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
            .unwrap();
        let lines = BufReader::new(child.stdout.take().unwrap()).lines();
        let line = lines
            .map_while(Result::ok)
            .find(|line| line.contains("nak://"))
            .unwrap();
        let (origin, key) = line[line.find("nak://").unwrap()..].split_once("/?").unwrap();
        Self {
            child,
            origin: origin.to_owned(),
            key: key.to_owned(),
        }
    }
}

impl Drop for Nakd {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

// Verifies disk/network parity, Unicode/spaced asset paths, backend query rendering, and version upgrades.
#[test]
fn packed_pages_open_from_the_disk_and_from_a_server_beside_a_backend() {
    let folder = TestFolder::create("site");
    let pages = folder.path.join("pages");
    fs::create_dir_all(pages.join("guide")).unwrap();
    let summary = "- [Home](guide/home.md)\n- [Greek](<Ελληνική σελίδα.md>)\n";
    let home = "# Home\n\nthe home ![a picture](<../my picture.webp>)\n\n[nested](nested.md)\n";
    for (name, text) in [
        ("SUMMARY.md", summary),
        ("guide/home.md", home),
        ("guide/nested.md", "the nested page"),
        ("Ελληνική σελίδα.md", "το κείμενο"),
    ] {
        fs::write(pages.join(name), text).unwrap();
    }
    fs::copy(PICTURE, pages.join("my picture.webp")).unwrap();
    fs::write(folder.path.join("publisher.key"), PUBLISHER_SEED).unwrap();

    let build = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args([
            "build",
            "--offline",
            "-p",
            "nak-pack",
            "-p",
            "nakd",
            "--target-dir",
            TARGET,
        ])
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .status();
    assert!(build.unwrap().success());
    let pack = |flags: &[&str]| {
        let output = Command::new(find_binary("nak-pack"))
            .current_dir(&folder.path)
            .args(["pack", "pages", "--key", "publisher.key", "--out", "site.nak"])
            .args(flags)
            .output()
            .unwrap();
        assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
    };
    pack(&["--app-version", "1", "--name", "site"]);

    let router = Router::new().query("/posts", |request: &Request| {
        let page = request.query_param("page").unwrap_or_default();
        Ok(Reply::text(format!("# Posts\n\npage **{page}**")))
    });
    let backend = Server::start_backend(&BackendOptions::new("127.0.0.1:0"), router).unwrap();
    let nakd = Nakd::start(&folder.path, backend.port(), "0");
    let draw = |route: &str| folder.draw(&format!("{}{route}", nakd.origin));

    let Some(disk) = folder.draw("site.nak") else {
        return;
    };
    let disk = disk.unwrap();
    let served = draw(&format!("/?{}", nakd.key)).unwrap().unwrap();
    assert!(
        disk.text.contains("the home") && !disk.text.contains("a picture"),
        "{}",
        disk.text
    );
    assert!(
        disk.text == served.text && disk.pixels == served.pixels,
        "{}",
        served.text
    );
    for (route, texts) in [
        ("/guide/nested.md", &["the nested page"][..]),
        ("/Ελληνική%20σελίδα.md", &["το κείμενο"]),
        ("/posts?page=2", &["Posts", "page ", "2"]),
    ] {
        let page = draw(route).unwrap().unwrap().text;
        let has_marks = page.contains("# Posts") || page.contains("**2**");
        assert!(
            texts.iter().all(|text| page.contains(text)) && !has_marks,
            "{route}: {page}"
        );
    }

    fs::write(pages.join("guide/home.md"), "the second home").unwrap();
    pack(&["--app-version", "2"]);
    let origin = nakd.origin.clone();
    let (_, port) = origin.rsplit_once(':').unwrap();
    drop(nakd);
    let _nakd = Nakd::start(&folder.path, backend.port(), port);
    let page = folder.draw(&format!("{origin}/")).unwrap().unwrap().text;
    assert!(page.contains("the second home"), "{page}");
}

fn find_binary(name: &str) -> PathBuf {
    Path::new(TARGET)
        .join("debug")
        .join(name)
        .with_extension(std::env::consts::EXE_EXTENSION)
}
