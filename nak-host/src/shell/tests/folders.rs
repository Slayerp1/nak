use nak_abi::element::{A11Y_EXPANDED, A11Y_SELECTED, ROLE_HEADER_ROW};
use nak_abi::queue::CQE_OUTCOME_OK;

use crate::pages::CatalogRow;
use crate::view::RequestRow;

use super::documents::{document, open_document, wait_for_text};
use super::pages::{PAGE_ARENA_BYTES, build_largest_page, collect_texts, measure_arena};
use super::sites::{open_served, pack_site};
use super::*;

const MENU_ID: u64 = id("/menu_box");
const MENU_BUTTON: u64 = id("/menu_button");
const MENU_ROW: &str = "/menu";
const WIDE: u32 = 896;
const FILLER: &str = "line\n\n";
const ASSETS: &str = concat!(env!("CARGO_MANIFEST_DIR"), "/../guests/showcase/assets");

// Catches dropped `SUMMARY.md` entry kinds, wrong mdBook chapter numbers, and broken link targets.
#[test]
fn summary_renders_chapters_parts_and_drafts_with_mdbook_numbers() {
    let dir = TempDir::create("folder-summary");
    let summary = "\
# Summary

[Preface](preface.md)
[Foreword](text/my%20words.md)

# First Part

- [One `a`](one.md)
  - [Inner](text/inner.md)
    1. [Deep](text/deep.md)
  - [Draft]()
* [Two](./text/../two.md)

---

# Second Part

- [Three](https://example.com)

  - [Out](../out.md)

[Last](last.md)
";
    fs::write(dir.path.join("SUMMARY.md"), summary).unwrap();
    fs::write(dir.path.join("two.md"), "the second").unwrap();
    let mut shell = open_folder(&dir, "/two.md");
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "the second");
    let rows = [
        ("Preface", "/preface.md"),
        ("Foreword", "/text/my%20words.md"),
        ("First Part", ""),
        ("1.One a", "/one.md"),
        ("1.1.Inner", "/text/inner.md"),
        ("1.1.1.Deep", "/text/deep.md"),
        ("1.2.Draft", ""),
        ("2.Two", "/two.md"),
        ("", ""),
        ("Second Part", ""),
        ("3.Three", "https://example.com"),
        ("3.1.Out", ""),
        ("Last", "/last.md"),
    ];
    let rows = rows.map(|(title, target)| (title.to_owned(), (!target.is_empty()).then(|| target.to_owned())));
    assert_eq!(read_menu_rows(&shell), rows);
    let next = find_view_element(shell.view(0), item_id("/neighbor", 1));
    assert_eq!(shell.view(0).solver().find_link(next), Some(Ok("/last.md")));
}

// Catches titles or filenames whose Markdown punctuation breaks generated menu links or hides the current row.
#[test]
fn generated_menu_links_pages_with_special_characters() {
    let dir = TempDir::create("folder-marks");
    let pages = [
        ("_f_&amp;.md", "_f_&amp;", "/_f_&amp;.md"),
        ("a`b.md", "one `` mark` x", "/a`b.md"),
        ("c (1).md", "ends in \\", "/c%20(1).md"),
        ("d_e_.md", "a ] b", "/d_e_.md"),
    ];
    for (name, title, _) in pages {
        let heading = if name.starts_with(title) {
            String::new()
        } else {
            format!("# {title}\n\n")
        };
        fs::write(
            dir.path.join(name),
            format!("{heading}the text of {name}")
                .replace('&', "\\&")
                .replace("_f_", "\\_f\\_"),
        )
        .unwrap();
    }
    let mut shell = open_folder(&dir, "/_f_&amp;.md");
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "the text of _f_&amp;.md");
    let rows = pages.map(|(_, title, route)| (title.to_owned(), Some(route.to_owned())));
    assert_eq!(read_menu_rows(&shell), rows);
    for (name, _, route) in pages {
        shell.follow_link_target(0, Ok(route.to_owned()), LinkOpening::Here, 1280, 800);
        wait_for_text(&mut shell, &mut FrameBuffers::new(), &format!("the text of {name}"));
        assert!(
            collect_texts(&shell)
                .iter()
                .any(|text| text == "Next" || text == "Previous"),
            "{name}"
        );
    }
}

// Catches a folder with pages only in subfolders opening as an app catalog, an empty folder showing a missing-file
// error, and an `index.md` failing to take precedence over `.nak` apps beside it.
#[test]
fn folder_opens_first_page_unless_apps_exist_without_index() {
    let dir = TempDir::create("folder-below");
    fs::create_dir(dir.path.join("docs")).unwrap();
    let mut shell = open_folder(&dir, ROOT_ROUTE);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "This folder has no pages.");
    fs::write(dir.path.join("docs").join("a.md"), "page a").unwrap();
    let mut shell = open_folder(&dir, ROOT_ROUTE);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "page a");
    fs::write(dir.path.join("chat.nak"), "").unwrap();
    assert!(open_folder(&dir, ROOT_ROUTE).view(0).catalog().is_some());
    fs::write(dir.path.join("index.md"), "the index").unwrap();
    let mut shell = open_folder(&dir, ROOT_ROUTE);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "the index");
}

// Catches mixed folders omitting documents, document rows failing to open or return via Back, and filters leaving empty
// section titles or searching the percent-encoded name of a document.
#[test]
fn folder_catalog_lists_and_opens_documents_under_apps() {
    build_guests();
    let dir = TempDir::create("folder-list");
    let app = nak_pack::pack(&read_guest_elf("hello"), &TEST_KEY).unwrap();
    for name in ["one.nak", "two.nak"] {
        fs::write(dir.path.join(name), &app.image).unwrap();
    }
    fs::write(dir.path.join("a.md"), "page a").unwrap();
    fs::write(dir.path.join("my notes.md"), "# The *first* notes\n\npage b").unwrap();
    let mut shell = open_folder(&dir, ROOT_ROUTE);
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "2 apps and 2 documents in this folder");
    let read_rows = |shell: &Shell| shell.view(0).catalog().unwrap().matches().to_vec();
    let [apps, documents] = ["Apps", "Documents"].map(CatalogRow::Title);
    let links = [0, 1, 2, 3].map(CatalogRow::Link);
    let rows = [apps, links[0], links[1], documents, links[2], links[3]];
    assert_eq!(read_rows(&shell), rows);

    click_view_element(&mut shell, &mut buffers, id("my%20notes.md"));
    wait_for_text(&mut shell, &mut buffers, "page b");
    assert_eq!(
        shell.view(0).guest().map(Guest::address),
        Some(&document(&dir, "/my%20notes.md"))
    );
    shell.navigate(0, Navigation::Back, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "The first notes");
    shell.view_mut(0).set_catalog_filter("my notes");
    assert_eq!(read_rows(&shell), [documents, links[3]]);
    shell.view_mut(0).set_catalog_filter("20");
    assert!(read_rows(&shell).is_empty());
}

// Catches a large menu parsed in the same frame as a heavy page exceeding frame fuel or arena limits.
#[test]
fn large_menu_beside_heaviest_page_stays_within_frame_limits() {
    let dir = TempDir::create("folder-heavy");
    let menu: String = (0..6_000)
        .map(|page| format!("- [Page {page}](p{page}.md)\n"))
        .collect();
    fs::write(dir.path.join("SUMMARY.md"), menu).unwrap();
    fs::write(dir.path.join("a.md"), build_largest_page("# a\n")).unwrap();
    let mut shell = open_folder(&dir, "/a.md");
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "end");
    assert!(shell.view(0).build_banner().is_none());
    assert!(measure_arena(&shell) < PAGE_ARENA_BYTES);
}

// Catches the menu jumping when clicking a row in it, or failing to scroll the active row into view after navigating
// from elsewhere or returning from a narrow window.
#[test]
fn menu_keeps_scroll_on_click_and_tracks_external_navigation() {
    let dir = TempDir::create("folder-scroll");
    let rows: String = (0..200).map(|page| format!("- [Page {page}]({page}.md)\n")).collect();
    fs::write(dir.path.join("SUMMARY.md"), rows).unwrap();
    let body = FILLER.repeat(50);
    for page in [5, 149, 150] {
        fs::write(dir.path.join(format!("{page}.md")), format!("# Title {page}\n\n{body}")).unwrap();
    }
    let mut shell = open_folder(&dir, "/150.md");
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "Title 150");
    settle(&mut shell, &mut buffers, 1280);
    let read_menu_scroll = |shell: &Shell| shell.view(0).input.scrolls.find_offset(MENU_ID)[VERTICAL];
    let offset = read_menu_scroll(&shell);
    assert!(offset > 150 * 20, "{offset}");
    for width in [WIDE - 1, 1280] {
        settle(&mut shell, &mut buffers, width);
    }
    assert_eq!(read_menu_scroll(&shell), offset);

    click_view_element(&mut shell, &mut buffers, item_id(MENU_ROW, 149));
    wait_for_text(&mut shell, &mut buffers, "Title 149");
    settle(&mut shell, &mut buffers, 1280);
    assert_eq!(read_menu_scroll(&shell), offset);
    assert_eq!(shell.view(0).read_root_scroll(), 0);

    shell.follow_link_target(0, Ok("/5.md".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "Title 5");
    settle(&mut shell, &mut buffers, 1280);
    let row = find_view_rect(&shell, item_id(MENU_ROW, 5));
    assert!(row.y >= shell.body_rect.min_y && row.y < 800, "{row:?}");
}

// Catches a folder not opening its first menu page, the home page having two routes or adding a history step from its
// own row, its relative links resolving from `/`, and a menu row with a `#part` losing its page.
#[test]
fn folder_opens_first_menu_page_under_root_route() {
    let dir = TempDir::create("folder-home");
    fs::create_dir(dir.path.join("guide")).unwrap();
    fs::write(
        dir.path.join("SUMMARY.md"),
        "- [Start](guide/start.md)\n- [B](b.md#overview)\n",
    )
    .unwrap();
    fs::write(dir.path.join("guide").join("start.md"), "the start [near](near.md)").unwrap();
    fs::write(dir.path.join("b.md"), "page b").unwrap();
    let mut shell = open_folder(&dir, ROOT_ROUTE);
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "near");
    let solver = shell.view(0).solver();
    assert!((0..solver.elements().len()).any(|index| solver.find_link(index) == Some(Ok("/guide/near.md"))));
    let selected = (solver.elements().iter()).filter(|element| element.a11y_flags & A11Y_SELECTED != 0);
    assert!(selected.map(|element| element.id).eq([item_id(MENU_ROW, 0)]));
    click_view_element(&mut shell, &mut buffers, item_id(MENU_ROW, 0));
    settle(&mut shell, &mut buffers, 1280);
    assert!(shell.view(0).find_step(-1).is_none());
    click_view_element(&mut shell, &mut buffers, item_id(MENU_ROW, 1));
    wait_for_text(&mut shell, &mut buffers, "page b");
    assert!(collect_texts(&shell).contains(&"Previous".to_owned()));
    assert_eq!(read_menu_rows(&shell)[1].1.as_deref(), Some("/b.md#overview"));
    shell.follow_link_target(0, Ok("/guide/start.md#part".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "near");
    settle(&mut shell, &mut buffers, 1280);
    let folder = GuestAddress::Folder {
        folder: dir.path.clone(),
        route: "/#part".to_owned(),
    };
    assert_eq!(shell.view(0).guest().map(Guest::address), Some(&folder));
}

// Catches a directly opened chapter losing its book menu or rewriting to `/`, single-page menus appearing, and chapter
// numbers appearing on generated folder menus.
#[test]
fn direct_chapter_shows_book_menu_and_single_page_hides_menu() {
    let dir = TempDir::create("folder-chapter");
    fs::write(dir.path.join("a.md"), "page a").unwrap();
    let mut shell = open_document(&dir.path.join("a.md"));
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "page a");
    assert_eq!(collect_texts(&shell), ["page a"]);
    let mut shell = open_folder(&dir, "/a.md");
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "page a");
    assert_eq!(collect_texts(&shell), ["page a"]);
    fs::write(dir.path.join("b.md"), "page b").unwrap();
    let mut shell = open_folder(&dir, "/a.md");
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "page a");
    assert_eq!(
        read_menu_rows(&shell),
        [
            ("a".to_owned(), Some("/a.md".to_owned())),
            ("b".to_owned(), Some("/b.md".to_owned()))
        ]
    );
    fs::write(dir.path.join("SUMMARY.md"), "- [A](a.md)\n- [B](b.md)\n").unwrap();
    let mut shell = open_document(&dir.path.join("a.md"));
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "A");
    settle(&mut shell, &mut FrameBuffers::new(), 1280);
    assert_eq!(
        shell.view(0).guest().map(Guest::address),
        Some(&document(&dir, "/a.md"))
    );
}

// Catches narrow views missing the menu toggle bar, the drawer staying open after Esc or a row click, `#part` scrolling
// behind the sticky bar, and a table head that scrolls away or stops behind the bar when its title takes several lines.
#[test]
fn narrow_view_toggles_menu_drawer_and_keeps_parts_and_table_heads_under_its_bar() {
    let dir = TempDir::create("folder-narrow");
    let long_title = "B ".repeat(150);
    fs::write(
        dir.path.join("SUMMARY.md"),
        format!("- [A](a.md)\n- [{long_title}](b.md)\n"),
    )
    .unwrap();
    fs::write(dir.path.join("a.md"), "page a").unwrap();
    let filler = FILLER.repeat(50);
    let table = format!("| head |\n| --- |\n{}", "| cell |\n".repeat(200));
    fs::write(dir.path.join("b.md"), format!("page b\n\n{filler}## Part\n\n{table}")).unwrap();
    let mut shell = open_folder(&dir, "/a.md");
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "page a");
    let has_menu = |shell: &Shell| shell.view(0).solver().find_element_by_ids(MENU_ID, None).is_some();
    settle(&mut shell, &mut buffers, WIDE);
    assert!(has_menu(&shell));
    let narrow = WIDE - 1;
    settle(&mut shell, &mut buffers, narrow);
    assert!(!has_menu(&shell));

    let open = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        click_view_element_at(shell, buffers, MENU_BUTTON, [narrow, 800]);
        settle(shell, buffers, narrow);
        assert!(has_menu(shell));
    };
    open(&mut shell, &mut buffers);
    assert!(shell.dismiss_innermost_layer());
    settle(&mut shell, &mut buffers, narrow);
    assert!(!has_menu(&shell));
    open(&mut shell, &mut buffers);
    click_view_element_at(&mut shell, &mut buffers, item_id(MENU_ROW, 0), [narrow, 800]);
    settle(&mut shell, &mut buffers, narrow);
    assert!(!has_menu(&shell));
    open(&mut shell, &mut buffers);
    click_view_element_at(&mut shell, &mut buffers, item_id(MENU_ROW, 1), [narrow, 800]);
    settle(&mut shell, &mut buffers, narrow);
    assert!(!has_menu(&shell));
    assert!(collect_texts(&shell).contains(&"page b".to_owned()));

    shell.follow_link_target(0, Ok("#part".to_owned()), LinkOpening::Here, narrow, 800);
    settle(&mut shell, &mut buffers, narrow);
    let bar = find_view_rect(&shell, id("/menu_bar"));
    let bar_end = bar.y + bar.h;
    let part = find_view_rect(&shell, id("part"));
    assert!(part.y >= bar_end && part.y < bar_end + 40, "{part:?} {bar:?}");

    let into_table = shell.view(0).read_root_scroll() + 1_000;
    shell.view_mut(0).scroll_root_to(into_table);
    for (width, top) in [(narrow, bar_end), (WIDE, shell.body_rect.min_y)] {
        settle(&mut shell, &mut buffers, width);
        let view = shell.view(0);
        let head = view
            .solver()
            .elements()
            .iter()
            .position(|element| element.role == ROLE_HEADER_ROW);
        assert_eq!(view.solver().node_rect(head.unwrap()).y, top, "{width}");
    }
}

#[test]
fn saved_page_menu_and_picture_refresh_at_same_scroll() {
    let dir = TempDir::create("folder-refresh");
    let picture = |name: &str| fs::copy(Path::new(ASSETS).join(name), dir.path.join("p.png")).unwrap();
    let write_page = |text: &str| {
        let part = "<details>\n<summary>More</summary>\n\n## Part\n\n</details>\n\n";
        let page = format!("{part}{text}\n\n![](p.png)\n\n{}", FILLER.repeat(100));
        fs::write(dir.path.join("a.md"), page).unwrap();
    };
    picture("nak-mark-96.png");
    write_page("the old text");
    fs::write(dir.path.join("SUMMARY.md"), "- [A](a.md)\n- [Old row](b.md)\n").unwrap();
    let mut shell = open_folder(&dir, "/a.md#part");
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "Part");
    wait_for_picture(&mut shell, &mut buffers, 96);
    let solver = shell.view(0).solver();
    let summary = (solver.elements().iter()).find(|element| element.a11y_flags & A11Y_EXPANDED != 0);
    let summary = summary.unwrap().id;
    click_view_element(&mut shell, &mut buffers, summary);
    shell.view_mut(0).scroll_root_to(60);
    settle(&mut shell, &mut buffers, 1280);
    assert!(!collect_texts(&shell).contains(&"Part".to_owned()));

    picture("nak-mark.png");
    write_page("the newer and longer text");
    fs::write(dir.path.join("SUMMARY.md"), "- [A](a.md)\n- [The new row](b.md)\n").unwrap();
    wait_for_text(&mut shell, &mut buffers, "the newer and longer text");
    wait_for_text(&mut shell, &mut buffers, "The new row");
    wait_for_picture(&mut shell, &mut buffers, 1024);
    assert_eq!(shell.view(0).read_root_scroll(), 60);
    let texts = collect_texts(&shell);
    assert!(
        texts.contains(&"More".to_owned()) && !texts.contains(&"Part".to_owned()),
        "refresh reopened a closed details block"
    );
}

// Catches edits or newly created include files failing to refresh the page or shifting its scroll position.
#[test]
fn saved_and_created_includes_refresh_their_page_at_same_scroll() {
    let dir = TempDir::create("folder-includes");
    let src = dir.path.join("src");
    fs::create_dir(&src).unwrap();
    let write_listing = |name: &str, text: &str| fs::write(dir.path.join(name), text).unwrap();
    write_listing("book.toml", "");
    write_listing("one.rs", "the old line\n");
    let [one, two] = ["one", "two"].map(|name| format!("```\n{{{{#include ../{name}.rs}}}}\n```\n\n"));
    fs::write(src.join("a.md"), format!("{one}{two}{}", FILLER.repeat(100))).unwrap();
    fs::write(src.join("SUMMARY.md"), "- [A](a.md)\n").unwrap();
    let mut shell = open_folder(&dir, ROOT_ROUTE);
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "the old line");
    assert!(collect_texts(&shell).contains(&"{{#include ../two.rs}}".to_owned()));
    let folder = GuestAddress::Folder {
        folder: src,
        route: ROOT_ROUTE.to_owned(),
    };
    assert_eq!(shell.view(0).guest().map(Guest::address), Some(&folder));
    shell.view_mut(0).scroll_root_to(60);
    settle(&mut shell, &mut buffers, 1280);

    write_listing("one.rs", "the newer and longer line\n");
    wait_for_text(&mut shell, &mut buffers, "the newer and longer line");
    write_listing("two.rs", "the created line\n");
    wait_for_text(&mut shell, &mut buffers, "the created line");
    assert_eq!(shell.view(0).read_root_scroll(), 60);
}

#[test]
fn created_page_appears_after_missing_link_and_deleted_page_stays() {
    let dir = TempDir::create("folder-appears");
    fs::write(dir.path.join("a.md"), "page a").unwrap();
    let mut shell = open_folder(&dir, "/guide");
    let mut buffers = FrameBuffers::new();
    wait_for_text(
        &mut shell,
        &mut buffers,
        "This file does not exist, or nak cannot open it.",
    );
    fs::write(dir.path.join("guide.md"), "the guide").unwrap();
    wait_for_text(&mut shell, &mut buffers, "the guide");
    let count_failures = |shell: &Shell| {
        let rows = shell.view(0).guest().unwrap().requests().rows();
        let is_failure =
            |row: &&RequestRow| row.path == "/guide.md" && row.outcome != CQE_OUTCOME_OK && row.elapsed.is_some();
        rows.iter().filter(is_failure).count()
    };
    let failures = count_failures(&shell);
    fs::remove_file(dir.path.join("guide.md")).unwrap();
    fs::write(dir.path.join("SUMMARY.md"), "- [A](a.md)\n- [New row](b.md)\n").unwrap();
    wait_for(
        &mut shell,
        &mut buffers,
        "the deleted page answers its refresh",
        |shell| count_failures(shell) > failures,
    );
    settle(&mut shell, &mut buffers, 1280);
    assert!(collect_texts(&shell).contains(&"the guide".to_owned()));
}

#[test]
fn page_saved_while_tab_is_hidden_updates_when_shown() {
    let dir = TempDir::create("folder-hidden");
    fs::write(dir.path.join("a.md"), "the old text").unwrap();
    let mut shell = open_folder(&dir, "/a.md");
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "the old text");
    shell.open_tab(Ok(View::from_page(HostPage::Home)), 1280, 800);
    shell.apply_loads(1280, 800);
    fs::write(dir.path.join("a.md"), "the newer and longer text").unwrap();
    shell.select_tab(0);
    wait_for_text(&mut shell, &mut buffers, "the newer and longer text");
}

#[test]
fn reload_preserves_scroll_and_same_page_link_scrolls_to_top() {
    let dir = TempDir::create("folder-reload");
    let pages = dir.path.join("pages");
    fs::create_dir(&pages).unwrap();
    fs::write(pages.join("a.md"), format!("the top\n\n{}", FILLER.repeat(100))).unwrap();
    let (site, _) = pack_site(&dir, &pages.join("a.md"));
    let server = LocalServer::start(&site, &TEST_KEY);
    let folder = Shell::open_local(|net| View::open_folder(&pages, "/a.md", net)).unwrap();
    for mut shell in [folder, open_served(&server, "/a.md")] {
        shell.render_opening_frame(1280, 800);
        let mut buffers = FrameBuffers::new();
        wait_for_text(&mut shell, &mut buffers, "the top");
        shell.view_mut(0).scroll_root_to(300);
        settle(&mut shell, &mut buffers, 1280);
        let instance = shell.view(0).serial();
        shell.reload_view(0, 1280, 800);
        wait_for(&mut shell, &mut buffers, "the reload keeps the scroll", |shell| {
            shell.view(0).serial() != instance && shell.view(0).read_root_scroll() == 300
        });
        let route = shell.view(0).guest().unwrap().address().format_guest_route("");
        shell.follow_link_target(0, Ok(route), LinkOpening::Here, 1280, 800);
        settle(&mut shell, &mut buffers, 1280);
        assert_eq!(shell.view(0).read_root_scroll(), 0);
    }
}

fn wait_for_picture(shell: &mut Shell, buffers: &mut FrameBuffers, side: u32) {
    wait_for(
        shell,
        buffers,
        &format!("the picture reaches {side} px"),
        |shell| matches!(shell.view(0).solver().encoded_pictures(), [picture] if picture.size_word == side | side << 16),
    );
}

fn wait_for(shell: &mut Shell, buffers: &mut FrameBuffers, wanted: &str, is_done: impl Fn(&Shell) -> bool) {
    let give_up = Instant::now() + LOAD_WAIT;
    while !is_done(shell) {
        assert!(Instant::now() < give_up, "{wanted}");
        shell.apply_loads(1280, 800);
        shell.receive_worker_replies();
        buffers.draw(shell);
        thread::sleep(LOAD_POLL_WAIT);
    }
}

fn open_folder(dir: &TempDir, route: &str) -> Shell {
    let mut shell = Shell::open_local(|net| View::open_folder(&dir.path, route, net)).unwrap();
    shell.render_opening_frame(1280, 800);
    shell
}

fn settle(shell: &mut Shell, buffers: &mut FrameBuffers, width: u32) {
    let mut idle_draws = 0;
    let give_up = Instant::now() + LOAD_WAIT;
    while idle_draws < 4 {
        assert!(Instant::now() < give_up, "the page settles");
        shell.apply_loads(width, 800);
        shell.receive_worker_replies();
        shell.devtools.timings.guest_instructions = 0;
        buffers.draw_at(shell, width, 800);
        let is_idle = shell.devtools.timings.guest_instructions == 0;
        idle_draws = if is_idle { idle_draws + 1 } else { 0 };
        thread::sleep(LOAD_POLL_WAIT);
    }
}

fn find_view_rect(shell: &Shell, id: u64) -> NodeRect {
    let view = shell.view(0);
    view.solver().node_rect(find_view_element(view, id))
}

fn read_menu_rows(shell: &Shell) -> Vec<(String, Option<String>)> {
    let solver = shell.view(0).solver();
    let elements = solver.elements();
    let is_inside = |mut index: usize, row: usize| {
        while index > row {
            index = elements[index].parent_index as usize;
        }
        index == row
    };
    (0..)
        .map_while(|row| elements.iter().position(|element| element.id == item_id(MENU_ROW, row)))
        .map(|row| {
            let texts = (row..elements.len()).filter(|&index| is_inside(index, row));
            let target = solver.find_link(row).map(|link| link.unwrap().to_owned());
            (texts.map(|index| solver.element_text(index)).collect(), target)
        })
        .collect()
}
