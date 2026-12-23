use std::collections::BTreeMap;
use std::path::MAIN_SEPARATOR;

use nak_abi::rotation::LOCAL_VIEWER_KEY;
use nak_abi::wire::TRANSPORT_ERR_NO_NETWORK_ORIGIN;

use super::*;
use crate::settings::AppTheme;
use crate::theme::{LIGHT, MOCHA};

// Catches a document whose file is gone that leaves its text or a page without Reload, a Reload that does not read the file
// again, a bar, a title or a key that shows the viewer, and a step Back to a file that is gone which stays on its page
#[test]
fn a_document_whose_file_is_gone_offers_reload_which_shows_the_file_once_it_is_back() {
    let dir = TempDir::create("shell-document-reload");
    let path = dir.path.join("my notes.md");
    fs::write(&path, "first").unwrap();
    let mut shell = open_document(&path);
    let mut buffers = FrameBuffers::new();
    shell.settings.values.always_shows_address_bar = true;
    wait_for_text(&mut shell, &mut buffers, "first");
    assert_eq!(shell.view(0).format_address(), path.to_string_lossy());
    assert_eq!(shell.view(0).format_title(), "my notes.md");
    assert!(find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).is_some());
    assert!(find_shell_rect(&shell, item_id(KEY_ID_NAME, 0)).is_none());
    assert!(collect_tab_dots(&shell, 0).is_empty());
    assert_eq!(
        shell.view(0).publisher_key().map(|key| key.genesis),
        Some(LOCAL_VIEWER_KEY)
    );

    fs::remove_file(&path).unwrap();
    shell.reload_view(0, 1280, 800);
    buffers.draw(&mut shell);
    let banner = shell.view(0).build_banner().expect("the missing file has a banner");
    assert!(banner.text.contains("failed to read file"), "{}", banner.text);
    assert_eq!(shell.view(0).format_address(), path.to_string_lossy());
    assert!(find_shell_rect(&shell, item_id(RELOAD_VIEW_ID_NAME, 0)).is_some());

    fs::write(&path, "second").unwrap();
    shell.apply_shell_action(item_id(RELOAD_VIEW_ID_NAME, 0), 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "second");
    assert!(shell.view(0).build_banner().is_none());

    open_through_bar(&mut shell, "about:home");
    fs::remove_file(&path).unwrap();
    shell.navigate(0, Navigation::Back, 1280, 800);
    buffers.draw(&mut shell);
    assert!(shell.tab().open_error.is_none() && shell.view(0).build_banner().is_some());
    assert_eq!(shell.view(0).format_address(), path.to_string_lossy());
}

// Catches Enter on the unchanged bar or a copied View that leaves the document for an app of its folder or for its root, a
// step Back that loads another page, and a link inside the document that loads the viewer again
#[test]
fn enter_on_the_bar_back_and_a_copied_view_stay_on_the_document() {
    let dir = TempDir::create("shell-document-entry");
    fs::write(dir.path.join("index.nak"), counted_loop_image(1)).unwrap();
    let path = dir.path.join("a#1.md");
    fs::write(&path, "page a").unwrap();
    fs::write(dir.path.join("b.md"), "page b").unwrap();
    let mut shell = open_document(&path);
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "page a");
    let address = shell.view(0).guest().map(Guest::address).cloned().unwrap();
    assert_eq!(address, document(&dir, "/a%231.md"));

    let serial = shell.view(0).serial();
    shell.focus_address();
    shell.open_address(1280, 800);
    wait_for_text(&mut shell, &mut buffers, "page a");
    assert_ne!(shell.view(0).serial(), serial);
    assert!(shell.view(0).find_step(-1).is_none());
    let other_spelling = dir.path.join(".").join("a#1.md");
    open_through_bar(&mut shell, &other_spelling.to_string_lossy());
    wait_for_text(&mut shell, &mut buffers, "page a");
    assert!(shell.view(0).find_step(-1).is_none());

    let serial = shell.view(0).serial();
    shell.follow_link_target(0, Ok("/b.md".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "page b");
    assert_eq!(shell.view(0).serial(), serial);
    let unopened = "This file does not exist, or nak cannot open it.";
    shell.follow_link_target(0, Ok("/gone.md".to_owned()), LinkOpening::Here, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, unopened);
    shell.navigate(0, Navigation::Back, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "page b");
    open_through_bar(&mut shell, "about:home");
    shell.navigate(0, Navigation::Back, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "page b");
    shell.navigate(0, Navigation::Back, 1280, 800);
    wait_for_text(&mut shell, &mut buffers, "page a");
    assert_eq!(
        shell
            .view(0)
            .clone_fresh(&shell.net, &mut build_memory_pins())
            .unwrap()
            .to_entry()
            .address,
        ViewAddress::Guest(address)
    );
}

// Catches a hidden character in the name of a file that the bar or the tab shows raw, so it reads as another name, and
// Enter on the bar, whose text then names no file, that does not open the document again
#[test]
fn a_document_with_a_hidden_character_in_its_name_shows_it_escaped_and_opens_again_from_the_bar() {
    let dir = TempDir::create("shell-document-hidden");
    let path = dir.path.join("a\u{202E}dm.txt.md");
    fs::write(&path, "first").unwrap();
    let mut shell = open_document(&path);
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "first");
    let shown = "a%E2%80%AEdm.txt.md";
    assert_eq!(shell.view(0).format_address(), dir.path.join(shown).to_string_lossy());
    assert_eq!(shell.view(0).format_title(), shown);

    fs::write(&path, "second").unwrap();
    shell.focus_address();
    shell.open_address(1280, 800);
    assert!(shell.tab().open_error.is_none());
    wait_for_text(&mut shell, &mut buffers, "second");
}

// Catches app mode that lets a document go to an app of its folder or to another folder, and one that stops a page of the
// same folder
#[test]
fn app_mode_on_a_document_stays_in_the_viewer_of_its_folder() {
    let dir = TempDir::create("shell-document-lock");
    fs::write(dir.path.join("a.md"), "page a").unwrap();
    fs::write(dir.path.join("chat.nak"), counted_loop_image(1)).unwrap();
    let mut shell = open_document(&dir.path.join("a.md"));
    shell.lock_to_app();
    let view = shell.view(0);
    assert!(view.opens_locked_app(&document(&dir, "/b.md"), None));
    assert!(!view.opens_locked_app(&GuestAddress::file(dir.path.join("chat.nak")), None));
    assert!(!view.opens_locked_app(&GuestAddress::folder(dir.path.clone()), None));

    let other = dir.path.join("other");
    fs::create_dir(&other).unwrap();
    fs::write(other.join("c.md"), "page c").unwrap();
    let outside = GuestAddress::Document {
        folder: other.clone(),
        route: "/c.md".to_owned(),
    };
    assert!(!view.opens_locked_app(&outside, None));
    let net = build_idle_client();
    for (folder, is_held) in [(&other, false), (&dir.path, true)] {
        let route = if is_held { "/a.md" } else { "/c.md" };
        let opened = View::open_document(folder, route, &net).unwrap();
        shell.view_mut(0).replace(opened, HistoryWrite::Push);
        assert_eq!(shell.view(0).guest().is_some(), is_held, "{}", folder.display());
    }
}

// Catches a name that nak refuses whose page gives another reason, and a file that does not open with the reason of a name
#[test]
fn a_document_that_does_not_open_gives_the_reason_of_its_name_or_of_a_folder_and_shows_after_a_reload() {
    let dir = TempDir::create("shell-document-reason");
    for name in [".hidden.md", "api.key.md"] {
        let path = dir.path.join(name);
        fs::write(&path, "text").unwrap();
        let view = View::open_local_or_failure(&path, ROOT_ROUTE, &build_idle_client());
        assert_eq!(view.format_address(), path.to_string_lossy());
        let banner = view.build_banner().expect("the name has a banner");
        assert!(banner.text.contains("nak does not open a name that"), "{}", banner.text);
    }
    for (route, name) in [("/100%zz.md", "100%zz.md"), ("/caf%E9.md", "caf%E9.md")] {
        let view = View::open_document_or_failure(&dir.path, route, &build_idle_client());
        let path = format!("{}{MAIN_SEPARATOR}{name}", dir.path.display());
        assert_eq!((view.format_address(), view.format_title()), (path.into(), name.into()));
        let banner = view.build_banner().expect("the name has a banner");
        assert!(banner.text.contains("nak does not open a name that"), "{}", banner.text);
    }

    let path = dir.path.join("notes.md");
    fs::write(&path, "text").unwrap();
    let mut shell = Shell::open_local(|net| Ok(View::open_local_or_failure(&path, ROOT_ROUTE, net))).unwrap();
    fs::remove_file(&path).unwrap();
    fs::create_dir(&path).unwrap();
    shell.reload_view(0, 1280, 800);
    let banner = shell.view(0).build_banner().expect("the folder has a banner");
    assert!(banner.text.ends_with("not a regular file"), "{}", banner.text);
    fs::remove_dir(&path).unwrap();
    fs::write(&path, "put right").unwrap();
    shell.reload_view(0, 1280, 800);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "put right");
}

// Catches a name outside UTF-8 or with a `\` that opens as an app or loses its name
#[cfg(unix)]
#[test]
fn a_document_with_a_name_that_a_route_cannot_hold_gives_its_reason() {
    use std::ffi::OsStr;
    use std::os::unix::ffi::OsStrExt;
    let dir = TempDir::create("shell-document-bytes");
    for (name, shown) in [(&b"caf\xE9.md"[..], "caf%E9.md"), (br"a\b.md", r"a\b.md")] {
        let path = dir.path.join(OsStr::from_bytes(name));
        fs::write(&path, "text").unwrap();
        let view = View::open_local_or_failure(&path, ROOT_ROUTE, &build_idle_client());
        assert_eq!(view.format_address(), dir.path.join(shown).to_string_lossy());
        assert_eq!(view.format_title(), shown);
        let banner = view.build_banner().expect("the name has a banner");
        assert!(banner.text.contains("nak does not open a name that"), "{}", banner.text);
    }
}

// Catches a link to a file of another folder that does not open or whose own links resolve beside the link, and a link
// inside its folder that loses its name
#[test]
fn a_link_to_a_document_opens_the_file_it_points_to_in_the_folder_of_that_file() {
    let dir = TempDir::create("shell-document-link");
    let book = dir.path.join("book");
    fs::create_dir(&book).unwrap();
    fs::write(book.join("first page.md"), "page one").unwrap();
    let [outside, inside] = [dir.path.join("todo.md"), book.join("alias.md")];
    if !try_link_file(&book.join("first page.md"), &outside) {
        eprintln!("skipped, this account cannot create links");
        return;
    }
    assert!(try_link_file(&book.join("first page.md"), &inside));
    let canon_book = fs::canonicalize(&book).unwrap();
    for (link, folder, route) in [
        (&outside, &canon_book, "/first%20page.md"),
        (&inside, &book, "/alias.md"),
    ] {
        let mut shell = open_document(link);
        wait_for_text(&mut shell, &mut FrameBuffers::new(), "page one");
        let Some(GuestAddress::Document {
            folder: opened,
            route: opened_route,
        }) = shell.view(0).guest().map(Guest::address)
        else {
            panic!("{} opens a document", link.display());
        };
        assert_eq!(fs::canonicalize(opened).unwrap(), *fs::canonicalize(folder).unwrap());
        assert!(!opened.to_string_lossy().starts_with(r"\\?\"), "{}", opened.display());
        assert_eq!(opened_route, route);
    }
}

// Catches a `.nak` link from a single document failing to open, losing its subfolder, dotted stem, or query, or gaining
// a network origin.
#[test]
fn single_document_link_opens_sibling_app_without_origin() {
    build_guests();
    let dir = TempDir::create("shell-document-app");
    let app = nak_pack::pack(&read_guest_elf("requests"), &TEST_KEY).unwrap();
    let path = dir.path.join("games").join("chess.v2.nak");
    fs::create_dir(dir.path.join("games")).unwrap();
    fs::write(&path, &app.image).unwrap();
    fs::write(dir.path.join("a.md"), "[play](games/chess.v2.nak?level=2)").unwrap();
    let mut shell = open_document(&dir.path.join("a.md"));
    let mut buffers = FrameBuffers::new();
    wait_for_text(&mut shell, &mut buffers, "play");
    let solver = shell.view(0).solver();
    let link = (0..solver.elements().len()).find_map(|index| solver.find_link(index));
    let target = link.unwrap().map(str::to_owned);
    shell.follow_link_target(0, target, LinkOpening::Here, 1280, 800);
    let guest = shell.view(0).guest().unwrap();
    let route = "/?level=2".to_owned();
    assert_eq!(guest.address(), &GuestAddress::File { path, route });
    wait_for_text(&mut shell, &mut buffers, "loading");
    let rows = shell.view(0).guest().unwrap().requests().rows();
    assert!(rows.iter().any(|row| row.code == TRANSPORT_ERR_NO_NETWORK_ORIGIN));
}

// Catches a file of many short lines that starts in the middle of the window or is blank, as the pieces of its lines pass
// what the Host keeps for a frame
#[test]
fn a_document_of_two_million_lines_draws_its_first_line_and_its_last() {
    let dir = TempDir::create("shell-document-lines");
    let path = dir.path.join("log.md");
    fs::write(&path, format!("aaaaa\n{}bbb\n", "c\n".repeat(2_000_000))).unwrap();
    let mut shell = open_document(&path);
    let mut buffers = FrameBuffers::new();
    wait_until(&mut shell, &mut buffers, 0, "the first line", |text| {
        text.starts_with("aaaaa")
    });
    assert!(shell.devtools.timings.guest_instructions < HOT_FRAME_INSTRUCTIONS);
    let top = shell.body_rect.min_y;
    let mut count_glyphs_by_line = |shell: &mut Shell| {
        let frame = buffers.draw(shell);
        let mut lines = BTreeMap::new();
        for glyph in filter_primitives(&buffers.primitives[..frame.primitive_count], PRIM_KIND_GLYPH_GRAY) {
            if glyph.pos[1] as i32 >= top {
                *lines.entry(glyph.pos[1] as i32).or_insert(0) += 1;
            }
        }
        lines
    };
    let solver = shell.view(0).solver();
    let first = (0..solver.elements().len()).find(|&index| solver.element_text(index).starts_with("aaaaa"));
    let first_y = solver.node_rect(first.unwrap()).y;
    assert!(first_y < top + 100, "the first line is at {first_y}");
    let lines = count_glyphs_by_line(&mut shell);
    assert_eq!(lines.range(first_y..).next().map(|(_, &count)| count), Some(5));
    let end = shell.view(0).calculate_root_max_scroll();
    shell.view_mut(0).scroll_root_to(end);
    let lines = count_glyphs_by_line(&mut shell);
    assert_eq!(lines.last_key_value().map(|(_, &count)| count), Some(3));
}

// Catches a bare name of a file that looks up a host of that name, a hint that closes the edit, and one that stays once the
// path it gives is typed
#[test]
fn a_bare_name_of_a_document_in_the_bar_gives_its_two_forms_and_keeps_the_text_to_correct() {
    let dir = TempDir::create("shell-document-bar");
    let path = dir.path.join("notes.md");
    fs::write(&path, "the notes").unwrap();
    let mut shell = Shell::new(View::from_page(HostPage::Home));
    shell.render_opening_frame(1280, 800);
    type_into_bar(&mut shell, "notes.md");
    shell.open_address(1280, 800);
    let error = shell
        .tab()
        .open_error
        .as_ref()
        .expect("the bar refuses the name")
        .text();
    assert_eq!(
        error,
        "write ./notes.md for a file in this folder, or nak://notes.md for a server"
    );
    assert_eq!(shell.address_edit().map(TextEdit::text), Some("notes.md"));
    assert!(!shell.view(0).has_pending_load());

    let typed = path.to_string_lossy().into_owned();
    type_into_bar(&mut shell, &typed);
    shell.open_address(1280, 800);
    wait_for_text(&mut shell, &mut FrameBuffers::new(), "the notes");
    assert!(shell.tab().open_error.is_none() && shell.address_edit().is_none());
}

// Catches a viewer that draws every page in one palette, a dark theme of nak that gives a light page, a high contrast
// setting that brings the text closer to the page, an open page that keeps its palette at a change, a page opened
// after it, and a theme for apps that takes the place of the high contrast palette
#[test]
fn a_document_takes_the_dark_of_the_theme_and_the_high_contrast_setting_at_its_opening_and_at_a_change() {
    let dir = TempDir::create("shell-document-palette");
    let path = dir.path.join("a.md");
    fs::write(&path, "page a").unwrap();
    let with_flags = |env_flags| HostEnvironment {
        env_flags,
        ..HostEnvironment::default()
    };
    // The page and its text, each as the sum of its three channels
    let read_lightness = |shell: &Shell| {
        let view = shell.view(0);
        let solver = view.solver();
        let text = (0..solver.elements().len()).find(|&index| solver.element_text(index) == "page a");
        let text_color = solver.elements()[text.unwrap()].text_color;
        [view.background_color().unwrap(), text_color].map(|rgba| {
            let [red, green, blue, _] = rgba.to_be_bytes().map(i32::from);
            red + green + blue
        })
    };
    let mut buffers = FrameBuffers::new();
    let mut shells = [
        (true, 0),
        (false, 0),
        (true, ENV_HIGH_CONTRAST),
        (false, ENV_HIGH_CONTRAST),
    ]
    .map(|(is_light, env_flags)| {
        let mut shell = Shell::open_local(|net| View::open_local(&path, ROOT_ROUTE, net)).unwrap();
        shell.settings.values.theme = is_light.then_some(&LIGHT);
        shell.update_environment(with_flags(env_flags));
        shell.render_opening_frame(1280, 800);
        wait_for_text(&mut shell, &mut buffers, "page a");
        shell
    });
    let [light, dark, light_contrast, dark_contrast] = shells.each_ref().map(read_lightness);
    let distance = |[page, text]: [i32; 2]| page - text;
    assert!(distance(light) > 0 && distance(dark) < 0);
    assert!(distance(light_contrast) > distance(light));
    assert!(distance(dark_contrast) < distance(dark));

    let shell = &mut shells[0];
    shell.settings.values.theme = None;
    assert!(shell.update_environment(with_flags(ENV_HIGH_CONTRAST)));
    buffers.draw(shell);
    wait_for_arrivals(shell);
    buffers.draw(shell);
    assert_eq!(read_lightness(shell), dark_contrast);

    let later = dir.path.join("b.md");
    fs::write(&later, "page a\n\npage b").unwrap();
    open_through_bar(shell, &later.to_string_lossy());
    wait_for_text(shell, &mut buffers, "page b");
    assert_eq!(read_lightness(shell), dark_contrast);

    shell.settings.values.app_theme = AppTheme::Picked(&MOCHA);
    let themed = dir.path.join("c.md");
    fs::write(&themed, "page a\n\npage c").unwrap();
    open_through_bar(shell, &themed.to_string_lossy());
    wait_for_text(shell, &mut buffers, "page c");
    assert_eq!(read_lightness(shell), dark_contrast);
}

pub(super) fn open_document(path: &Path) -> Shell {
    let mut shell = Shell::open_local(|net| View::open_local(path, ROOT_ROUTE, net)).unwrap();
    shell.render_opening_frame(1280, 800);
    shell
}

pub(super) fn document(dir: &TempDir, route: &str) -> GuestAddress {
    GuestAddress::Document {
        folder: dir.path.clone(),
        route: route.to_owned(),
    }
}

pub(super) fn wait_for_text(shell: &mut Shell, buffers: &mut FrameBuffers, wanted: &str) {
    wait_until(shell, buffers, 0, wanted, |text| text == wanted);
}

pub(super) fn wait_until(
    shell: &mut Shell,
    buffers: &mut FrameBuffers,
    index: usize,
    wanted: &str,
    is_wanted: impl Fn(&str) -> bool,
) {
    let give_up = Instant::now() + LOAD_WAIT;
    loop {
        shell.apply_loads(1280, 800);
        shell.receive_worker_replies();
        buffers.draw(shell);
        let solver = shell.view(index).solver();
        if (0..solver.elements().len()).any(|element| is_wanted(solver.element_text(element))) {
            return;
        }
        assert!(Instant::now() < give_up, "the page shows {wanted}");
        thread::sleep(LOAD_POLL_WAIT);
    }
}

fn try_link_file(target: &Path, link: &Path) -> bool {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    if let Err(error) = std::os::windows::fs::symlink_file(target, link) {
        assert_eq!(error.raw_os_error(), Some(1314), "{error}");
        return false;
    }
    true
}
