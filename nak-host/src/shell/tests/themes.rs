use super::documents::{wait_for_text, wait_until};
use super::*;
use crate::data_dir::THEMES_DIR_NAME;
use crate::shell::ui::{ADDRESS_ID_NAME, BAR};
use crate::theme::tests::DUSK_FILE;
use crate::theme::{LIGHT, MAX_THEME_FILE_BYTES, MAX_THEME_FILES, SLATE};

// Catches a click on a theme card that leaves the bar or the page in the old theme, changes the ring of the app beside it,
// or is not kept for the next run, and an address field of Slate that takes the fill of the bar behind it
#[test]
fn a_click_on_a_theme_card_colors_nak_at_once_leaves_the_app_beside_it_and_stays_for_the_next_run() {
    let dir = TempDir::create("shell-theme-click");
    let files = GuestFiles::write("theme_click", 1);
    fs::write(&files.paths[0], pack_guest("counter", &TEST_KEY)).unwrap();
    let mut shell = open_settings(&dir);
    shell.settings.values.always_shows_address_bar = true;
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    let app = View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client());
    shell.load_into_view(1, app, HistoryWrite::Push, 1280, 800);
    let mut buffers = FrameBuffers::new();
    wait_until(&mut shell, &mut buffers, 1, "Counter", |text| text == "Counter");
    let read_app_ring = |shell: &Shell| {
        let button = find_view_element(shell.view(1), id("plus"));
        let mut colors = Vec::new();
        let rect = shell.calculate_view_rects()[1];
        (shell.view(1).solver()).for_each_focus_ring(button, rect, &mut |ring| colors.push(ring.border_color));
        colors
    };
    let app_ring = read_app_ring(&shell);
    let [bar, page] = read_bar_and_page(&shell);
    let field = find_shell_index(&shell, item_id(ADDRESS_ID_NAME, 0)).unwrap();
    assert_ne!(shell.shell_solver.elements()[field].bg_color, bar);

    let light_card = (shell.view(0).solver().elements().iter())
        .find(|card| find_settings_action(card.id, &shell.settings) == Some(SettingsAction::SetTheme(LIGHT.id)))
        .map(|card| card.id);
    click_view_element(
        &mut shell,
        &mut buffers,
        light_card.expect("the page has the card of Light"),
    );
    buffers.draw(&mut shell);
    let [light_bar, light_page] = read_bar_and_page(&shell);
    assert_eq!(light_bar, LIGHT.bar);
    assert!(light_bar != bar && light_page != page);
    assert_eq!(read_app_ring(&shell), app_ring);
    assert_eq!(
        fs::read_to_string(dir.path.join("settings.cfg")).unwrap(),
        "theme=light\n"
    );

    let mut next_run = open_settings(&dir);
    buffers.draw(&mut next_run);
    assert_eq!(read_bar_and_page(&next_run), [light_bar, light_page]);
}

// Catches a line or a title of nak that takes the color of the buttons, which Slate cannot show since its links and its
// buttons share one blue
#[test]
fn the_lines_and_the_titles_of_nak_take_the_accent_of_a_theme_whose_buttons_have_another_color() {
    let dir = TempDir::create("shell-theme-accent");
    fs::write(dir.path.join("settings.cfg"), "theme=gray\n").unwrap();
    let mut shell = open_settings(&dir);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.devtools.visible = true;
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let theme = shell.settings.theme();
    let accent = theme.palette.accent;
    assert_ne!(accent, theme.palette.primary);
    let move_pointer = |shell: &mut Shell, buffers: &mut FrameBuffers, id: u64| {
        let rect = find_shell_rect(shell, id).unwrap();
        let center = PhysicalPosition::new(f64::from(rect.x + rect.w / 2), f64::from(rect.y + rect.h / 2));
        shell.apply_pointer_move(center);
        buffers.draw(shell);
        buffers.draw(shell);
    };

    let settings = shell.view(0).solver();
    let text_colors: Vec<u32> = (0..settings.elements().len())
        .filter(|&index| !settings.element_text(index).is_empty())
        .map(|index| settings.elements()[index].text_color)
        .collect();
    assert!(text_colors.contains(&accent) && !text_colors.contains(&theme.palette.primary));
    let control = (settings.elements().iter())
        .position(|element| element.role == ROLE_BUTTON)
        .unwrap();
    let mut rings = Vec::new();
    settings.for_each_focus_ring(control, shell.calculate_view_rects()[0], &mut |ring| rings.push(ring));
    assert_eq!(rings.iter().map(|ring| ring.border_color).collect::<Vec<_>>(), [accent]);

    let active = shell.tab().active_view;
    let pane = shell.tab().calculate_pane_rects(shell.body_rect)[active];
    let shell_elements = shell.shell_solver.elements();
    let pane_border = (0..shell_elements.len()).find(|&index| {
        let rect = shell.shell_solver.node_rect(index);
        let edges = [rect.x, rect.y, rect.x + rect.w, rect.y + rect.h];
        shell_elements[index].border_width != 0 && edges == [pane.min_x, pane.min_y, pane.max_x, pane.max_y]
    });
    assert_eq!(shell_elements[pane_border.unwrap()].border_color, accent);

    move_pointer(&mut shell, &mut buffers, DIVIDER_X);
    assert_eq!(read_divider_color(&shell, DIVIDER_X), accent);

    move_pointer(&mut shell, &mut buffers, DEVTOOLS_LEFT_EDGE);
    let shell_elements = shell.shell_solver.elements();
    let panel = shell_elements[find_shell_index(&shell, DEVTOOLS_LEFT_EDGE).unwrap()].parent_index;
    let lit_lines = (shell_elements.iter()).filter(|line| line.parent_index == panel && line.bg_color == accent);
    assert_eq!(lit_lines.count(), 1);

    shell.focus_address();
    buffers.draw(&mut shell);
    let field = find_shell_index(&shell, item_id(ADDRESS_ID_NAME, active as u32)).unwrap();
    assert_eq!(shell.shell_solver.elements()[field].border_color, accent);
}

// Catches a dark OS that turns a picked light theme dark for nak or a document, a System card that keeps its old
// swatches, and an app that takes the ring or the selection of nak after a page of nak in the same View
#[test]
fn a_picked_light_theme_on_a_dark_os_changes_only_the_system_card_and_leaves_the_ring_and_the_selection_of_an_app() {
    let dir = TempDir::create("shell-theme-light");
    fs::write(dir.path.join("settings.cfg"), "theme=light\n").unwrap();
    let document = dir.path.join("a.md");
    fs::write(&document, "page a").unwrap();
    let files = GuestFiles::write("theme_light", 1);
    fs::write(&files.paths[0], pack_guest("counter", &TEST_KEY)).unwrap();
    let mut shell = open_settings(&dir);
    let with_flags = |env_flags| HostEnvironment {
        env_flags,
        ..HostEnvironment::default()
    };
    let read_fills = |shell: &Shell| -> Vec<u32> {
        let elements = shell.view(0).solver().elements();
        elements.iter().map(|element| element.bg_color).collect()
    };
    shell.update_environment(with_flags(0));
    let fills_on_light_os = read_fills(&shell);
    assert!(shell.update_environment(with_flags(ENV_DARK)));
    assert_ne!(read_fills(&shell), fills_on_light_os);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], LIGHT.bar);

    open_through_bar(&mut shell, &files.paths[0].to_string_lossy());
    wait_for_text(&mut shell, &mut buffers, "Counter");
    let app = shell.view(0).solver();
    let button = find_view_element(shell.view(0), id("plus"));
    let mut rings = Vec::new();
    app.for_each_focus_ring(button, shell.calculate_view_rects()[0], &mut |ring| rings.push(ring));
    assert_eq!(
        rings.iter().map(|ring| ring.border_color).collect::<Vec<_>>(),
        [SLATE.focus_ring]
    );
    shell.select_all_text();
    let frame = buffers.draw(&mut shell);
    let boxes = filter_primitives(&buffers.primitives[..frame.primitive_count], PRIM_KIND_BOX);
    assert!(boxes.iter().any(|selected| selected.bg_color == SLATE.selection));

    open_through_bar(&mut shell, &document.to_string_lossy());
    wait_for_text(&mut shell, &mut buffers, "page a");
    let page = shell.view(0).solver();
    let text = (0..page.elements().len()).find(|&index| page.element_text(index) == "page a");
    let colors = [
        shell.view(0).background_color().unwrap(),
        page.elements()[text.unwrap()].text_color,
    ];
    let [page_light, text_light] = colors.map(|rgba| {
        rgba.to_be_bytes()[..3]
            .iter()
            .map(|&channel| u32::from(channel))
            .sum::<u32>()
    });
    assert!(page_light > text_light);
}

// Catches an OS that turns light while `system` is the theme and leaves the bar, the open page of nak or the frame of an
// address that still loads in the dark theme
#[test]
fn nak_turns_light_with_the_os_under_system_with_a_page_of_nak_and_a_loading_address_open() {
    let dir = TempDir::create("shell-theme-system");
    let mut shell = open_settings(&dir);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    let remote = RemoteAddress::parse("nak://127.0.0.1:1/hello").unwrap();
    let loading = View::open_remote(remote, &build_idle_client(), &mut build_memory_pins());
    shell.load_into_view(1, Ok(loading), HistoryWrite::Push, 1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let read_colors = |shell: &Shell| {
        let [bar, page] = read_bar_and_page(shell);
        [bar, page, shell.view(1).background_color().unwrap()]
    };
    let dark = read_colors(&shell);

    assert!(shell.update_environment(HostEnvironment::default()));
    buffers.draw(&mut shell);
    let light = read_colors(&shell);
    assert_eq!(light[0], LIGHT.bar);
    assert!((0..3).all(|index| light[index] != dark[index]), "{dark:x?} {light:x?}");
}

// Catches a theme file put in the folder while nak runs with no card in a Settings page opened after it, a capital letter in
// its name that refuses it, a card that picks another theme, a pick the bar or the file does not take, and a window that
// reads the pick from `settings.cfg`, as the next run does, and shows another theme
#[test]
fn a_theme_file_gets_a_card_colors_nak_when_picked_and_stays_for_the_next_run() {
    let dir = TempDir::create("shell-theme-file");
    let mut shell = open_settings(&dir);
    let mut other_window = Shell::new(View::from_page(HostPage::Home));
    other_window.set_settings(read_temp_settings(&dir, Settings::default()));
    other_window.render_opening_frame(1280, 800);
    write_theme_file(&dir, "Dusk.theme", DUSK_FILE.as_bytes());
    shell.apply_shell_action(OPEN_SETTINGS, 1280, 800);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let [bar, _] = read_bar_and_page(&shell);
    let dusk = shell.settings.file_themes[0];
    let page = shell.view(0).solver();
    let pick = Some(SettingsAction::SetTheme(dusk.id));
    let card = (page.elements().iter())
        .position(|card| find_settings_action(card.id, &shell.settings) == pick)
        .expect("the page has the card of the file");
    let card_id = page.elements()[card].id;

    click_view_element(&mut shell, &mut buffers, card_id);
    buffers.draw(&mut shell);
    assert!(read_bar_and_page(&shell)[0] == dusk.bar && dusk.bar != bar);
    assert_eq!(
        fs::read_to_string(dir.path.join("settings.cfg")).unwrap(),
        "theme=dusk\n"
    );

    assert!(other_window.refresh_settings());
    buffers.draw(&mut other_window);
    assert_eq!(read_bar_and_page(&other_window)[0], dusk.bar);
}

// Catches a wrong theme file that gets a card or no line, a file at the size limit that is refused, a file of another kind
// that is read, a second file of one id that gets a card, an edit with the same size and modified time that rescans,
// an edit of the picked file that leaves its old color on the window, a folder past its limit that is read whole, a file
// an open Settings page misses, and a picked theme whose file left the folder that still colors the window at the next
// scan or leaves no warning
#[test]
fn a_wrong_or_deleted_theme_file_leaves_the_default_theme_and_a_line_that_names_it() {
    let dir = TempDir::create("shell-theme-wrong");
    let themes_dir = dir.path.join(THEMES_DIR_NAME);
    let padded_to = |bytes: usize| format!("{DUSK_FILE}#{}", "#".repeat(bytes - DUSK_FILE.len() - 1));
    let valid = || DUSK_FILE.as_bytes().to_vec();
    let too_big = padded_to(MAX_THEME_FILE_BYTES + 1).into_bytes();
    let without_hash = DUSK_FILE.replace("bg=#", "bg=").into_bytes();
    let not_utf8 = [DUSK_FILE.as_bytes(), &[0xFF]].concat();
    #[rustfmt::skip]
    let wrong_files = [
        ("lo ud.theme",    valid(),      "file name accepts only letters, digits, - and _"),
        (".theme",         valid(),      "file name accepts only letters, digits, - and _"),
        ("slate.theme",    valid(),      "id matches a built-in theme"),
        ("System.theme",   valid(),      "id matches a built-in theme"),
        ("big.theme",      too_big,      "larger than 8192 bytes"),
        ("red.theme",      without_hash, "bg is not a hex color"),
        ("bytes.theme",    not_utf8,     "text is not UTF-8"),
        ("dusk.theme.txt", valid(),      "rename to end with .theme"),
        ("folder.theme",   Vec::new(),   "not a regular file"),
    ];
    for (name, bytes, _) in &wrong_files[..wrong_files.len() - 1] {
        write_theme_file(&dir, name, bytes);
    }
    fs::create_dir(themes_dir.join("folder.theme")).unwrap();
    for name in ["notes.txt", "Twin.theme", "twin.theme"] {
        write_theme_file(&dir, name, DUSK_FILE.as_bytes());
    }
    // A case-sensitive folder holds both twins, and the second one then shares the id of the first
    let twins = (fs::read_dir(&themes_dir).unwrap().flatten())
        .filter(|entry| entry.file_name().eq_ignore_ascii_case("twin.theme"))
        .count();
    let edge_text = padded_to(MAX_THEME_FILE_BYTES);
    write_theme_file(&dir, "edge.theme", edge_text.as_bytes());
    fs::write(dir.path.join("settings.cfg"), "theme=edge\n").unwrap();
    let mut shell = open_settings(&dir);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let edge = shell.settings.file_themes[0];
    assert!(edge.id == "edge" && shell.settings.file_themes.len() == 2);
    assert_eq!(read_bar_and_page(&shell)[0], edge.bar);
    assert_eq!(shell.settings.refused_themes.len(), wrong_files.len() + twins - 1);
    let page = shell.view(0).solver();
    let texts: Vec<&str> = (0..page.elements().len())
        .map(|index| page.element_text(index))
        .collect();
    let count_lines = |line: &str| texts.iter().filter(|text| **text == line).count();
    for (name, _, reason) in &wrong_files {
        assert_eq!(count_lines(&format!("Skipped {name} ({reason})")), 1, "{name}");
    }
    assert_eq!(
        count_lines("Skipped twin.theme (another file uses the same id)"),
        twins - 1
    );

    let edge_path = themes_dir.join("edge.theme");
    let modified = fs::metadata(&edge_path).unwrap().modified().unwrap();
    fs::write(&edge_path, edge_text.replace("bar=#0C1016", "bar=#FFFFFF")).unwrap();
    fs::File::options()
        .write(true)
        .open(&edge_path)
        .unwrap()
        .set_modified(modified)
        .unwrap();
    assert!(!shell.settings.scan_theme_files());
    fs::write(&edge_path, DUSK_FILE.replace("bar=#0C1016", "bar=#204060")).unwrap();
    assert!(shell.refresh_settings());
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], 0x2040_60FF);

    write_theme_file(&dir, "late.theme", DUSK_FILE.as_bytes());
    assert!(shell.refresh_settings() && shell.settings.file_themes.len() == 3);
    fs::remove_file(&edge_path).unwrap();
    shell.apply_shell_action(OPEN_SETTINGS, 1280, 800);
    buffers.draw(&mut shell);
    let default_bar = shell.settings.system_theme.bar;
    assert!(read_bar_and_page(&shell)[0] == default_bar && default_bar != edge.bar);
    assert!(
        shell
            .settings
            .banner()
            .is_some_and(|banner| banner.contains("theme=edge"))
    );

    let crowded = TempDir::create("shell-theme-crowded");
    for index in 0..=MAX_THEME_FILES {
        write_theme_file(&crowded, &format!("t{index}.theme"), DUSK_FILE.as_bytes());
    }
    let settings = read_temp_settings(&crowded, Settings::default());
    assert_eq!(settings.file_themes.len(), MAX_THEME_FILES);
    assert_eq!(
        settings.refused_themes,
        ["Skipped remaining files past the 64-file limit"]
    );
}

// The Settings page in a Shell that reads its settings from `dir`, as a run of nak on that data folder
fn open_settings(dir: &TempDir) -> Shell {
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    shell
}

fn write_theme_file(dir: &TempDir, name: &str, bytes: &[u8]) {
    let themes = dir.path.join(THEMES_DIR_NAME);
    fs::create_dir_all(&themes).unwrap();
    fs::write(themes.join(name), bytes).unwrap();
}

fn read_bar_and_page(shell: &Shell) -> [u32; 2] {
    let bar = find_shell_index(shell, BAR).expect("the window has its bar");
    [
        shell.shell_solver.elements()[bar].bg_color,
        shell.view(0).background_color().unwrap(),
    ]
}
