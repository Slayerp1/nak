use std::ffi::OsStr;
use std::process::Command;

use nak_abi::element::A11Y_SELECTED;
use nak_pack::one_file::read_nak_file;

use super::documents::{wait_for_text, wait_until};
use super::*;

const PACK_NAME: &str = if cfg!(windows) { "nak-pack.exe" } else { "nak-pack" };
const MISSING: &str = "This file does not exist, or nak cannot open it.";

#[test]
fn a_site_holds_exactly_the_files_that_the_links_of_its_pages_open_in_the_viewer() {
    let dir = TempDir::create("site-links");
    let pages = dir.path.join("pages");
    for folder in ["guide", "wiki", "both", ".git"] {
        fs::create_dir_all(pages.join(folder)).unwrap();
    }
    for (name, text) in [
        ("guide/index.md", "a page"),
        ("guide/README.md", "another page"),
        ("wiki/README.md", "a page"),
        ("both.md", "the file of a name"),
        ("both/index.md", "a page"),
        ("Σελίδα μία.md", "a page"),
        ("100%.md", "a page"),
        ("LICENSE", "a page"),
        ("Case.md", "a page"),
        (".git/a.md", "another page"),
    ] {
        fs::write(pages.join(name), text).unwrap();
    }
    fs::write(dir.path.join("above.md"), "another page").unwrap();
    let targets = [
        ("[0](guide)", true),
        ("[1](both/)", true),
        ("[2](wiki#part)", true),
        ("[3](both)", true),
        (
            "[4](%CE%A3%CE%B5%CE%BB%CE%AF%CE%B4%CE%B1%20%CE%BC%CE%AF%CE%B1.md)",
            true,
        ),
        ("[5](<Σελίδα μία>)", true),
        ("[6](100%.md?raw#a)", true),
        ("<a href=\" ./guide/%2E%2E/LICENSE \">7</a>", true),
        ("[8](case.md)", false),
        ("[9](.git/a.md)", false),
        ("[10](../above.md)", false),
        ("[11](guide%2Findex.md)", false),
        ("[12](/nowhere)", false),
        ("[13](Case.html#part)", true),
    ];
    let source: Vec<&str> = targets.iter().map(|(link, _)| *link).collect();
    fs::write(pages.join("README.md"), source.join("\n\n")).unwrap();
    let (site, report) = pack_site(&dir, &pages.join("README.md"));
    let packed = read_nak_file(&site).unwrap().assets.unwrap();
    let mut opened = Vec::new();
    for (at, (link, is_packed)) in targets.into_iter().enumerate() {
        let mut shell = open_page_of(&pages, "/README.md");
        wait_for_text(&mut shell, &mut FrameBuffers::new(), "13");
        let solver = shell.view(0).solver();
        let text = (0..solver.elements().len()).find(|&index| solver.element_text(index) == at.to_string());
        let target = (0..=text.unwrap())
            .rev()
            .take(2)
            .find_map(|index| solver.find_link(index));
        let target = target.map(|target| target.unwrap().to_owned());
        let is_open = target.is_some_and(|target| {
            shell.follow_link_target(0, Ok(target), LinkOpening::Here, 1280, 800);
            let is_settled = |text: &str| ["a page", "another page", "the file of a name", MISSING].contains(&text);
            wait_until(&mut shell, &mut FrameBuffers::new(), 0, link, is_settled);
            let route = read_route(&shell);
            let is_open = !has_text(&shell, MISSING);
            assert!(!has_text(&shell, "another page"), "{link}");
            assert_eq!(has_text(&shell, "the file of a name"), link == "[3](both)");
            assert!(
                !is_open || packed.find(route.split('#').next().unwrap()).is_some(),
                "{link} {route}"
            );
            opened.push(route);
            is_open
        });
        assert_eq!(is_open, is_packed, "{link}");
        assert_eq!(
            report.contains(&format!("README.md:{}: ", 2 * at + 1)),
            !is_packed,
            "{link}\n{report}"
        );
    }
    let paths = packed
        .assets()
        .map(|(path, _)| path)
        .filter(|path| !["/", "/README.md", "/SUMMARY.md"].contains(path));
    assert_eq!(paths.count(), 8, "{opened:?}");
}

#[test]
fn a_served_site_shows_its_home_once_and_the_pages_of_its_backend_with_their_query() {
    let dir = TempDir::create("site-backend");
    let pages = dir.path.join("pages");
    fs::create_dir_all(pages.join("guide")).unwrap();
    fs::write(
        pages.join("SUMMARY.md"),
        "- [Home](guide/home.md)\n- [Posts](/posts?page=2)\n",
    )
    .unwrap();
    fs::write(pages.join("guide").join("home.md"), "the home [near](near.md)").unwrap();
    fs::write(pages.join("guide").join("near.md"), "the near page").unwrap();
    let (site, _) = pack_site(&dir, &pages);
    let router = nakd::Router::new().query("/posts", |request: &nakd::Request| {
        let page = request.query_param("page").unwrap_or_default().into_owned();
        Ok(nakd::Reply::text(format!("# Posts\n\npage {page} and [one](posts/1)")))
    });
    let limits = nakd::ServerLimits::default();
    let server = LocalServer::start_with_router(&site, &TEST_KEY, limits, router);
    let open = |route: &str| open_served(&server, route);
    let mut buffers = FrameBuffers::new();
    let mut shell = open("/");
    wait_for_text(&mut shell, &mut buffers, "near");
    assert!(has_link(&shell, "/guide/near.md"));
    shell.follow_link_target(0, Ok("/guide/home.md#part".to_owned()), LinkOpening::Here, 1280, 800);
    let give_up = Instant::now() + LOAD_WAIT;
    while read_route(&shell) != "/#part" {
        assert!(Instant::now() < give_up, "a link to the home ends at its one route");
        shell.apply_loads(1280, 800);
        buffers.draw(&mut shell);
        thread::sleep(LOAD_POLL_WAIT);
    }
    assert_eq!(collect_paths(&shell), ["/", "/.nakidx", "/SUMMARY.md"]);
    shell.follow_link_target(0, Ok("/posts?page=2".to_owned()), LinkOpening::Here, 1280, 800);
    for mut shell in [shell, open("/posts?page=2")] {
        wait_for_text(&mut shell, &mut buffers, "page 2 and ");
        assert!(has_text(&shell, "Posts") && has_link(&shell, "/posts/1"));
        let texts = super::pages::collect_texts(&shell);
        assert!(texts.contains(&"Home".to_owned()), "{texts:?}");
        let lines = shell.view(0).console().lines();
        assert!(
            !lines.iter().any(|line| line.text.contains("first frame")),
            "a reply of the route that the viewer does not take"
        );
    }
}

#[test]
fn a_menu_that_starts_at_a_backend_keeps_its_home_apart_from_a_readme() {
    let dir = TempDir::create("site-live-home");
    let pages = dir.path.join("pages");
    fs::create_dir_all(&pages).unwrap();
    fs::write(pages.join("SUMMARY.md"), "- [Home](/)\n- [Guide](README.md)\n").unwrap();
    fs::write(pages.join("README.md"), "the guide\n\n[old](index.md)").unwrap();
    fs::write(pages.join("index.md"), "the old home").unwrap();
    let (site, _) = pack_site(&dir, &pages);
    let router = nakd::Router::new().query("/", |_: &nakd::Request| Ok(nakd::Reply::text("the live home")));
    let limits = nakd::ServerLimits::default();
    let server = LocalServer::start_with_router(&site, &TEST_KEY, limits, router);
    let mut shell = open_served(&server, "/");
    let mut buffers = FrameBuffers::new();
    for (route, text, rows) in [
        ("/", "the live home", &[0][..]),
        ("/README.md", "the guide", &[1]),
        ("/index.md", "the old home", &[]),
        ("/", "the live home", &[0]),
    ] {
        shell.follow_link_target(0, Ok(route.to_owned()), LinkOpening::Here, 1280, 800);
        wait_for_text(&mut shell, &mut buffers, text);
        buffers.draw(&mut shell);
        assert_eq!(read_route(&shell), route);
        assert_marked_rows(&shell, rows);
    }
}

#[test]
fn a_home_or_a_page_found_under_another_name_opens_once_with_its_row_marked() {
    let dir = TempDir::create("site-homes");
    let head = "# [Book](other.md)\n\n- Intro [x](other.md)\n";
    for (name, head, link, file) in [
        ("folder", "", "guide/", "guide/index.md"),
        ("name", head, "intro", "intro.md"),
    ] {
        let pages = dir.path.join(name);
        fs::create_dir_all(pages.join("guide")).unwrap();
        let menu = format!("{head}- [Home]({link})\n- [Other](other)\n- [Near](guide/README.md)\n");
        fs::write(pages.join("SUMMARY.md"), menu).unwrap();
        fs::write(pages.join(file), "the home\n\n*part*").unwrap();
        fs::write(pages.join("guide/README.md"), "the near page").unwrap();
        fs::write(pages.join("other.md"), "the other page").unwrap();
        let (site, report) = pack_site(&dir, &pages);
        assert!(!report.contains("warning: "), "{report}");
        let row = u32::from(!head.is_empty());
        for input in [&pages, &site] {
            let mut shell = open_home_of(input);
            let mut buffers = FrameBuffers::new();
            wait_for_text(&mut shell, &mut buffers, "the home");
            assert_marked_rows(&shell, &[row]);
            assert!(has_text(&shell, "part") && has_text(&shell, "Next"), "{link}");
            let requests = collect_paths(&shell);
            if input == &site {
                assert_eq!(requests, ["/", "/SUMMARY.md"]);
            }
            shell.follow_link_target(0, Ok("#part".to_owned()), LinkOpening::Here, 1280, 800);
            buffers.draw(&mut shell);
            assert_eq!(
                (read_route(&shell), collect_paths(&shell)),
                ("/#part".to_owned(), requests)
            );
            shell.follow_link_target(0, Ok("/guide/README.md".to_owned()), LinkOpening::Here, 1280, 800);
            wait_for_text(&mut shell, &mut buffers, "the near page");
            buffers.draw(&mut shell);
            assert_eq!(read_route(&shell), "/guide/README.md");
            assert_marked_rows(&shell, &[row + 2]);
        }
    }
    let mut shell = open_home_of(&dir.path.join("site.nak"));
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "the home");
    shell.follow_link_target(0, Ok("/other?x=1".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "the other page");
    buffers.draw(&mut shell);
    assert_eq!(read_route(&shell), "/other.md?x=1");
    assert_marked_rows(&shell, &[2]);
    let paths = collect_paths(&shell);
    let others = paths.iter().filter(|path| path.starts_with("/other"));
    assert!(others.eq(["/other.md?x=1", "/other?x=1"]), "{paths:?}");
}

/// Packs `input` with the real `nak-pack` binary beside it and returns the output path and stdout.
pub(super) fn pack_site(dir: &TempDir, input: &Path) -> (PathBuf, String) {
    let target = concat!(env!("CARGO_MANIFEST_DIR"), "/../target/site-e2e");
    let built = Command::new(env!("CARGO"))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .args(["build", "--offline", "-p", "nak-pack", "--target-dir", target])
        .env("CARGO_PROFILE_DEV_DEBUG", "0")
        .output()
        .unwrap();
    assert!(built.status.success(), "{}", String::from_utf8_lossy(&built.stderr));
    let key = dir.path.join("publisher.key");
    fs::write(&key, TEST_KEY).unwrap();
    let out = dir.path.join("site.nak");
    let packed = Command::new(Path::new(target).join("debug").join(PACK_NAME))
        .arg("pack")
        .arg(input)
        .args([
            OsStr::new("--key"),
            key.as_os_str(),
            OsStr::new("--out"),
            out.as_os_str(),
        ])
        .output()
        .unwrap();
    assert!(packed.status.success(), "{}", String::from_utf8_lossy(&packed.stderr));
    (out, String::from_utf8(packed.stdout).unwrap())
}

pub(super) fn open_served(server: &LocalServer, route: &str) -> Shell {
    let remote = RemoteAddress::parse(&server.format_link(route, None)).unwrap();
    Shell::open_remote(remote, None)
}

fn open_home_of(input: &Path) -> Shell {
    let mut shell = Shell::open_local(|net| View::open_local(input, "/", net)).unwrap();
    shell.render_opening_frame(1280, 800);
    shell
}

fn open_page_of(folder: &Path, route: &str) -> Shell {
    let mut shell = Shell::open_local(|net| View::open_document(folder, route, net)).unwrap();
    shell.render_opening_frame(1280, 800);
    shell
}

fn read_route(shell: &Shell) -> String {
    shell.view(0).guest().unwrap().address().format_guest_route("")
}

fn assert_marked_rows(shell: &Shell, rows: &[u32]) {
    let elements = shell.view(0).solver().elements();
    let marked = (elements.iter()).filter(|element| element.a11y_flags & A11Y_SELECTED != 0);
    let wanted = rows.iter().map(|&row| item_id("/menu", row));
    assert!(marked.map(|element| element.id).eq(wanted), "rows {rows:?}");
}

fn has_text(shell: &Shell, text: &str) -> bool {
    let solver = shell.view(0).solver();
    (0..solver.elements().len()).any(|index| solver.element_text(index) == text)
}

fn has_link(shell: &Shell, target: &str) -> bool {
    let solver = shell.view(0).solver();
    (0..solver.elements().len()).any(|index| solver.find_link(index) == Some(Ok(target)))
}

fn collect_paths(shell: &Shell) -> Vec<String> {
    let guest = shell.view(0).guest().unwrap();
    let mut paths: Vec<String> = guest.requests().rows().iter().map(|row| row.path.clone()).collect();
    paths.sort();
    paths
}
