use super::documents::{wait_for_text, wait_until};
use super::*;
use crate::data_dir::{DRAFTS_DIR_NAME, THEMES_DIR_NAME};
use crate::pages::{
    DRAFT_CARD_ID_NAME, DRAFT_MESSAGE, DRAFT_NAME, DRAFT_PANE, DRAFT_PANE_ACTIVE_TAB, DRAFT_PANE_LINK,
    DRAFT_PANE_OTHER_TAB, DRAFT_PANE_TABS, DRAFT_PICKER_ROOM, DRAFT_STARTS, DRAFT_SWATCH_ID_NAME, OPEN_THEME_EDITOR,
    SETTINGS_CARDS, ThemeCardIds, find_draft_lit,
};
use crate::settings::{AppTheme, DraftLit};
use crate::shell::ui::{ADDRESS_ID_NAME, BAR};
use crate::theme::{
    COLOR_NOTES, GRAYS, LIGHT, MAX_THEME_FILE_BYTES, MAX_THEME_FILES, MIN_TEXT_CONTRAST, MOCHA, PALETTE_SLOTS,
    THEME_SLOTS, THEMES, format_color, format_theme_file, tests::DUSK_FILE,
};
use nak_ui::{Palette, with_alpha};

// Catches a click on a theme card that leaves the bar or the page in the old theme, changes the ring of the app beside it,
// leaves that app on the dark palette its frames started with, or is not kept for the next run, and an address field of
// Slate that takes the fill of the bar behind it
#[test]
fn a_click_on_a_theme_card_colors_nak_at_once_turns_the_app_beside_it_light_and_stays_for_the_next_run() {
    let dir = TempDir::create("shell-theme-click");
    let files = GuestFiles::write("theme_click", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_app_beside_settings(&dir, &files, "counter", "Counter", &mut buffers);
    shell.settings.values.always_shows_address_bar = true;
    buffers.draw(&mut shell);
    let app_ring = read_app_ring(&shell);
    assert_eq!(shell.view(1).background_color(), Some(Palette::GRAY.bg));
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
    wait_for_arrivals(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(1).background_color(), Some(Palette::LIGHT.bg));
    assert_eq!(
        fs::read_to_string(dir.path.join("settings.cfg")).unwrap(),
        "theme=light\n"
    );

    let mut next_run = open_settings(&dir);
    buffers.draw(&mut next_run);
    assert_eq!(read_bar_and_page(&next_run), [light_bar, light_page]);
}

// Catches a pick that leaves an open app in the colors of its author, a frame with the colors of one theme and the ring
// of another, the choice «Same as nak» that does not follow a new theme of nak, a dark flag that stays with the theme of
// nak, and Off that leaves a color of the theme behind
#[test]
fn the_theme_for_apps_colors_an_open_app_with_its_ring_and_off_brings_its_colors_back() {
    let dir = TempDir::create("shell-app-theme");
    let files = GuestFiles::write("app_theme", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_app_beside_settings(&dir, &files, "counter", "Counter", &mut buffers);
    let own_look = read_app_look(&shell);
    open_app_theme_cards(&mut shell, &mut buffers);
    for (action, theme) in [(AppTheme::Picked(&LIGHT), &LIGHT), (AppTheme::SameAsNak, &SLATE)] {
        let before = read_app_look(&shell);
        click_draft_control(&mut shell, &mut buffers, SettingsAction::SetAppTheme(action));
        let new_look = wait_for_new_look(&mut shell, &mut buffers, &before);
        assert_eq!(new_look[..2], [theme.palette.bg, theme.focus_ring]);
        assert_eq!(shell.view(1).input.env_flags, theme.env_flags());
    }
    let before = read_app_look(&shell);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetTheme(LIGHT.id));
    let light_look = wait_for_new_look(&mut shell, &mut buffers, &before);
    assert_eq!(light_look[..2], [LIGHT.palette.bg, LIGHT.focus_ring]);

    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetTheme(SLATE.id));
    let slate_look = wait_for_new_look(&mut shell, &mut buffers, &light_look);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetAppTheme(AppTheme::Off));
    assert_eq!(wait_for_new_look(&mut shell, &mut buffers, &slate_look), own_look);
}

// Catches an app that opts into the palette still receiving translated or stale colors, or still receiving the palette
// after opting out.
#[test]
fn an_app_that_takes_the_palette_shows_the_exact_colors_of_each_picked_theme_and_its_own_as_an_exception() {
    let dir = TempDir::create("shell-app-palette");
    let files = GuestFiles::write("app_palette", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_app_beside_settings(&dir, &files, "form", "Country", &mut buffers);
    let own_look = read_app_look(&shell);
    open_app_theme_cards(&mut shell, &mut buffers);
    let mut look = read_app_look(&shell);
    for theme in [&MOCHA, &LIGHT] {
        click_draft_control(
            &mut shell,
            &mut buffers,
            SettingsAction::SetAppTheme(AppTheme::Picked(theme)),
        );
        look = wait_for_new_look(&mut shell, &mut buffers, &look);
        let view = shell.view(1);
        let button = view.solver().elements()[find_view_element(view, id("submit"))];
        let palette = theme.palette;
        assert_eq!(look[..2], [palette.bg, theme.focus_ring]);
        assert_eq!(
            [button.bg_color, button.text_color],
            [palette.primary, palette.on_primary]
        );
    }
    let [x, y] = open_app_menu(&mut shell, &mut buffers).expect("the menu has the entry");
    click_at(&mut shell, &mut buffers, x, y);
    assert_eq!(wait_for_new_look(&mut shell, &mut buffers, &look), own_look);
}

// Catches an entry of the page menu that is there while the choice is off, an exception that does not reach the open
// app, that the next run forgets, that a reset to the defaults or another app loses, and a Remove button that leaves it
#[test]
fn an_app_with_an_exception_keeps_its_colors_in_the_next_run_until_the_button_in_settings_removes_it() {
    let dir = TempDir::create("shell-app-theme-kept");
    let files = GuestFiles::write("app_theme_kept", 1);
    let mut buffers = FrameBuffers::new();
    let mut shell = open_app_beside_settings(&dir, &files, "counter", "Counter", &mut buffers);
    let own_look = read_app_look(&shell);
    assert!(open_app_menu(&mut shell, &mut buffers).is_none());
    shell.close_popover();
    open_app_theme_cards(&mut shell, &mut buffers);
    let slate_look = read_app_look(&shell);
    click_draft_control(
        &mut shell,
        &mut buffers,
        SettingsAction::SetAppTheme(AppTheme::Picked(&LIGHT)),
    );
    let light_look = wait_for_new_look(&mut shell, &mut buffers, &slate_look);

    let [x, y] = open_app_menu(&mut shell, &mut buffers).expect("the menu has the entry");
    click_at(&mut shell, &mut buffers, x, y);
    assert_eq!(wait_for_new_look(&mut shell, &mut buffers, &light_look), own_look);

    let mut next_run = open_app_beside_settings(&dir, &files, "counter", "Counter", &mut buffers);
    assert_eq!(read_app_look(&next_run), own_look);
    let other_files = GuestFiles::write("app_theme_other", 1);
    fs::write(&other_files.paths[0], pack_guest("hello", &TEST_KEY)).unwrap();
    next_run.apply_shell_action(NEW_VIEW, 1280, 800);
    let other = View::open_file(&other_files.paths[0], ROOT_ROUTE, &build_idle_client());
    next_run.load_into_view(2, other, HistoryWrite::Push, 1280, 800);
    wait_until(&mut next_run, &mut buffers, 2, "hello", |text| text == "hello from nak");
    assert_eq!(next_run.view(2).background_color(), Some(LIGHT.palette.bg));

    assert!(has_view_text(next_run.view(0), &next_run.view(1).format_app_name()));
    click_draft_control(&mut next_run, &mut buffers, SettingsAction::ResetToDefaults);
    open_app_theme_cards(&mut next_run, &mut buffers);
    click_draft_control(
        &mut next_run,
        &mut buffers,
        SettingsAction::SetAppTheme(AppTheme::Picked(&LIGHT)),
    );
    click_draft_control(&mut next_run, &mut buffers, SettingsAction::RemoveKeptApp(0));
    assert_eq!(wait_for_new_look(&mut next_run, &mut buffers, &own_look), light_look);
    assert_eq!(
        fs::read_to_string(dir.path.join("settings.cfg")).unwrap(),
        "app_theme=light\n"
    );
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

// Catches a dark OS that turns a picked light theme dark for nak or a document, and an app that takes the ring or the
// selection of nak after a page of nak in the same View
#[test]
fn a_dark_os_leaves_a_picked_light_theme_for_nak_and_a_document_and_an_app_keeps_its_ring_and_selection() {
    let dir = TempDir::create("shell-theme-light");
    fs::write(dir.path.join("settings.cfg"), "theme=light\n").unwrap();
    let document = dir.path.join("a.md");
    fs::write(&document, "page a").unwrap();
    let files = GuestFiles::write("theme_light", 1);
    fs::write(&files.paths[0], pack_guest("counter", &TEST_KEY)).unwrap();
    let mut shell = open_settings(&dir);
    let is_new = shell.update_environment(HostEnvironment {
        env_flags: ENV_DARK,
        ..HostEnvironment::default()
    });
    assert!(!is_new);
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
    let default_bar = SLATE.bar;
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

// Catches an edit of the picker or of a hex field that misses the row, the picker or the preview pane, a drag that
// reaches the window before its release, a card, a typed color, a key or a mode switch that the window misses in the
// mode «Theme for nak», a window that follows the theme under edit in the mode «Palette for an app» or with no Themes
// page, a Themes page opened again that leaves the window on the picked theme, a text that is no color of its row that
// changes the draft or leaves its field unmarked, a draft that writes the settings file or changes the ring of the app
// beside the page, a field that keeps the focus in a tab left for another, a hue one row hands to the next, and a page
// wider than a View of 300 px
#[test]
fn a_color_dragged_or_typed_in_the_editor_shows_in_the_preview_at_once_and_on_the_window_in_the_mode_for_nak() {
    let dir = TempDir::create("shell-theme-editor");
    let files = GuestFiles::write("theme_editor", 1);
    fs::write(&files.paths[0], pack_guest("counter", &TEST_KEY)).unwrap();
    let mut shell = open_settings(&dir);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    let app = View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client());
    shell.load_into_view(1, app, HistoryWrite::Push, 1280, 800);
    let mut buffers = FrameBuffers::new();
    wait_until(&mut shell, &mut buffers, 1, "Counter", |text| text == "Counter");
    let app_ring = read_app_ring(&shell);
    let picked_theme = shell.settings.theme();
    let window = read_bar_and_page(&shell);
    let themes_page = shell.resolve_bar_text("about:themes").unwrap().unwrap();

    write_theme_file(&dir, "dusk.theme", DUSK_FILE.as_bytes());
    shell.navigate(0, Navigation::Open(themes_page.clone()), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(0).format_title(), "Themes");
    assert_eq!(shell.settings.file_themes.len(), 1);
    let dusk = shell.settings.file_themes[0];
    write_theme_file(&dir, "late.theme", DUSK_FILE.as_bytes());
    shell.refresh_settings();
    buffers.draw(&mut shell);
    let late = (shell.settings.file_themes.iter().copied()).find(|late| late.id == "late");
    let late_card = SettingsAction::StartDraft(late.expect("the scan lists the late file"));
    assert!(find_settings_button(shell.view(0), &shell.settings, late_card).is_some());
    let count_rows = |shell: &Shell| {
        let fields = shell.view(0).solver().elements().iter();
        fields.filter(|field| find_draft_field(field.id).is_some()).count()
    };
    assert_eq!(count_rows(&shell), THEME_SLOTS);
    assert!(COLOR_NOTES.iter().all(|note| has_view_text(shell.view(0), note)));
    let [bg_slot, accent_slot, bar_slot, border_slot, text_slot] =
        ["bg", "accent", "bar", "border", "text"].map(find_slot);

    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(dusk));
    assert!(read_pane(&shell).tabs == dusk.bar && dusk.bar != dusk.palette.bg);
    assert!(read_bar_and_page(&shell)[0] == dusk.bar && dusk.bar != window[0]);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::PickDraftColor(accent_slot));
    assert_eq!(read_picker_color(&shell), dusk.palette.accent);
    assert!(find_picker_part(&shell, COLOR_FIELD_ALPHA).is_some());
    let picker_room = measure_picker_room(&shell);
    let page_accent = dusk.palette.accent;
    let borders = [accent_slot, bg_slot].map(|slot| read_draft_row(shell.view(0), slot).border);
    assert!(borders[0] == page_accent && borders[1] != page_accent);

    let mut dragged = vec![dusk.palette.accent];
    let square = find_picker_part(&shell, COLOR_FIELD_SQUARE).unwrap();
    bring_view_element_into_view(&mut shell, &mut buffers, square, [1280, 800]);
    for place in [[500, 500], [200, 300], [800, 100]] {
        move_into_part(&mut shell, square, place);
        if dragged.len() == 1 {
            buffers.draw(&mut shell);
            press_left(&mut shell);
        }
        buffers.draw(&mut shell);
        let rgba = read_picker_color(&shell);
        assert!(!dragged.contains(&rgba), "{rgba:#010x}");
        dragged.push(rgba);
        let row = read_draft_row(shell.view(0), accent_slot);
        assert_eq!((row.swatch, row.text), (rgba, format!("#{:06X}", rgba >> 8)));
        assert_eq!(read_pane(&shell).link, rgba);
        // The page draws the border of its picked row with the accent of the window, which waits for the release
        assert_eq!(row.border, page_accent);
    }
    release_left(&mut shell);
    buffers.draw(&mut shell);
    let page_accent = dragged[3];
    assert_eq!(read_draft_row(shell.view(0), accent_slot).border, page_accent);

    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.navigate(2, Navigation::Open(themes_page.clone()), 1280, 800);
    buffers.draw(&mut shell);
    let bg_field = read_draft_row(shell.view(0), bg_slot).field;
    click_view_element(&mut shell, &mut buffers, bg_field);
    buffers.draw(&mut shell);
    let borders = [0, 2].map(|view| read_draft_row(shell.view(view), bg_slot).border);
    assert_eq!(borders, [page_accent; 2]);
    shell.close_view(2, 1280, 800);
    replace_focused_text(&mut shell, "#102030");
    buffers.draw(&mut shell);
    assert_eq!(read_picker_color(&shell), 0x1020_30FF);
    assert!(find_picker_part(&shell, COLOR_FIELD_ALPHA).is_none());
    assert_eq!(measure_picker_room(&shell), picker_room);
    assert_eq!(read_pane(&shell).root, 0x1020_30FF);
    for wrong in ["#12", "#10203040", "#102030FF", "102030"] {
        replace_focused_text(&mut shell, wrong);
        buffers.draw(&mut shell);
        let row = read_draft_row(shell.view(0), bg_slot);
        assert_eq!((row.text.as_str(), row.field_border), (wrong, dusk.palette.danger));
        assert_eq!(read_pane(&shell).root, 0x1020_30FF, "{wrong}");
    }
    let bar_field = read_draft_row(shell.view(0), bar_slot).field;
    click_view_element(&mut shell, &mut buffers, bar_field);
    buffers.draw(&mut shell);
    let row = read_draft_row(shell.view(0), bg_slot);
    assert!(row.text == "#102030" && row.field_border != dusk.palette.danger);
    let row = read_draft_row(shell.view(0), bar_slot);
    assert_eq!(row.text, format!("#{:06X}", row.swatch >> 8));
    replace_focused_text(&mut shell, "#40506080");
    buffers.draw(&mut shell);
    assert_eq!(read_pane(&shell).tabs, 0x4050_6080);

    assert_eq!(text_slot, border_slot + 1);
    let [border_field, text_field] = [border_slot, text_slot].map(|slot| read_draft_row(shell.view(0), slot).field);
    let list_parts = |shell: &Shell| {
        [COLOR_FIELD_SQUARE, COLOR_FIELD_HUE, COLOR_FIELD_ALPHA].map(|part| find_picker_part(shell, part))
    };
    click_view_element(&mut shell, &mut buffers, border_field);
    replace_focused_text(&mut shell, "#000000");
    buffers.draw(&mut shell);
    assert_eq!(read_draft_row(shell.view(0), bar_slot).text, "#40506080");
    let border_parts = list_parts(&shell);
    let hues = border_parts[1].unwrap();
    bring_view_element_into_view(&mut shell, &mut buffers, hues, [1280, 800]);
    click_part(&mut shell, hues, [600, 500]);
    buffers.draw(&mut shell);
    assert!((read_handle_place(&buffers, COLOR_FIELD_HUE)[0] - 600).abs() < 20);
    click_view_element(&mut shell, &mut buffers, text_field);
    replace_focused_text(&mut shell, "#808080");
    buffers.draw(&mut shell);
    assert!(read_handle_place(&buffers, COLOR_FIELD_HUE)[0] < 20);
    let text_parts = list_parts(&shell);
    assert!(
        text_parts
            .iter()
            .flatten()
            .all(|part| !border_parts.contains(&Some(*part)))
    );

    assert_eq!(read_bar_and_page(&shell), [0x4050_6080, dusk.palette.surface]);
    assert_eq!(read_app_ring(&shell), app_ring);
    click_view_element(&mut shell, &mut buffers, bar_field);
    let square = find_picker_part(&shell, COLOR_FIELD_SQUARE).unwrap();
    bring_view_element_into_view(&mut shell, &mut buffers, square, [1280, 800]);
    move_into_part(&mut shell, square, [300, 300]);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    let held = read_picker_color(&shell);
    assert!(held != 0x4050_6080 && read_pane(&shell).tabs == held);
    move_into_part(&mut shell, square, [700, 600]);
    buffers.draw(&mut shell);
    let bar = read_picker_color(&shell);
    assert!(bar != held && read_pane(&shell).tabs == bar);
    assert_eq!(read_bar_and_page(&shell)[0], 0x4050_6080);
    release_left(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], bar);
    let hues = find_picker_part(&shell, COLOR_FIELD_HUE).unwrap();
    shell.view_mut(0).show_keyboard_focus(hues);
    assert_eq!(press_control_key(&mut shell, NamedKey::PageUp), Some(true));
    buffers.draw(&mut shell);
    let stepped = read_picker_color(&shell);
    assert!(stepped != bar && read_bar_and_page(&shell)[0] == stepped);

    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    assert_eq!(count_rows(&shell), PALETTE_SLOTS);
    assert_eq!(
        read_draft_row(shell.view(0), bg_slot).border,
        picked_theme.palette.accent
    );
    assert_eq!(read_picker_color(&shell), 0x1020_30FF);
    assert_eq!(read_bar_and_page(&shell), window);
    // A second View on the page can change the draft while a text is typed in this one, as the direct calls do here
    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#12");
    shell.apply_settings_action(0, SettingsAction::SetDraftForNak(true), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(count_rows(&shell), THEME_SLOTS);
    assert_eq!(read_draft_row(shell.view(0), bg_slot).text, "#102030");
    assert_eq!(read_bar_and_page(&shell)[0], 0x1020_30FF);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#12");
    shell.apply_settings_action(0, SettingsAction::StartDraft(dusk), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell), window);
    let dusk_bg = format!("#{:06X}", dusk.palette.bg >> 8);
    assert_eq!(read_draft_row(shell.view(0), bg_slot).text, dusk_bg);
    // The app beside the page gets the dark flag of the theme of the window, so a light theme under edit reaches it
    // only in the mode «Theme for nak»
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&LIGHT));
    wait_for_arrivals(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(1).background_color(), Some(Palette::GRAY.bg));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(true));
    wait_for_arrivals(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(1).background_color(), Some(Palette::LIGHT.bg));
    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#101418");
    buffers.draw(&mut shell);
    wait_for_arrivals(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(1).background_color(), Some(Palette::GRAY.bg));
    click_view_element(&mut shell, &mut buffers, bar_field);
    replace_focused_text(&mut shell, "#405060");
    buffers.draw(&mut shell);
    let hues = find_picker_part(&shell, COLOR_FIELD_HUE).unwrap();
    shell.view_mut(0).show_keyboard_focus(hues);
    assert_eq!(press_control_key(&mut shell, NamedKey::PageUp), Some(true));
    buffers.draw(&mut shell);
    let bar = read_picker_color(&shell);
    assert!(bar != 0x4050_60FF && read_bar_and_page(&shell)[0] == bar);
    assert_eq!(
        read_draft_row(shell.view(0), bar_slot).text,
        format!("#{:06X}", bar >> 8)
    );

    // The window has the picked theme while the Themes page is out of the front, and the theme under edit once it is back
    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#12");
    open_through_bar(&mut shell, "about:settings");
    buffers.draw(&mut shell);
    assert!(!dir.path.join("settings.cfg").exists());
    assert_eq!(read_bar_and_page(&shell)[0], window[0]);
    click_view_element(&mut shell, &mut buffers, OPEN_THEME_EDITOR);
    buffers.draw(&mut shell);
    assert!(shell.tabs.len() == 2 && shell.view(0).is_themes_page());
    let row = read_draft_row(shell.view(0), bg_slot);
    assert_eq!(row.text, format!("#{:06X}", row.swatch >> 8));
    assert_eq!(read_bar_and_page(&shell)[0], bar);
    open_through_bar(&mut shell, "about:settings");
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], window[0]);

    open_through_bar(&mut shell, "about:themes");
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, bg_field);
    shell.select_tab(0);
    shell.navigate(0, Navigation::Open(themes_page), 1280, 800);
    buffers.draw(&mut shell);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::PickDraftColor(accent_slot));
    shell.select_tab(1);
    buffers.draw(&mut shell);
    replace_focused_text(&mut shell, "#ABCDEF");
    buffers.draw(&mut shell);
    assert_ne!(read_draft_row(shell.view(0), accent_slot).swatch, 0xABCD_EFFF);

    // A theme picked in Settings is on the window once the editor is in the mode «Palette for an app»
    shell.apply_settings_action(0, SettingsAction::SetTheme(LIGHT.id), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], bar);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    assert_eq!(read_bar_and_page(&shell)[0], LIGHT.bar);
    shell.apply_settings_action(0, SettingsAction::ResetToDefaults, 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], window[0]);

    buffers.draw_at(&mut shell, 300, 800);
    let solver = shell.view(0).solver();
    let passes_parent = |index: &usize| {
        let [own, parent] =
            [*index, solver.elements()[*index].parent_index as usize].map(|box_index| solver.node_rect(box_index));
        let is_layer = solver.elements()[*index].role == ROLE_TOOLTIP;
        !is_layer && (own.x < parent.x || own.x + own.w > parent.x + parent.w)
    };
    assert_eq!((1..solver.elements().len()).filter(passes_parent).count(), 0);
}

// Catches a Save that a refused name or a rule of a theme file does not stop, a refusal with no line or that blocks the
// next Save, a saved file the scan skips or with other colors than the draft, a saved theme with no card or that the next
// run does not read, and a Copy that gives another text than the file or a constant with other colors than the draft
#[test]
fn a_saved_draft_is_a_theme_file_that_the_picker_shows_and_copy_gives_its_text_or_a_rust_palette() {
    let dir = TempDir::create("shell-theme-save");
    let mut shell = open_settings(&dir);
    open_through_bar(&mut shell, "about:themes");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let saved_path = dir.path.join(THEMES_DIR_NAME).join("night-sky-2.theme");
    let danger = shell.settings.theme().palette.danger;
    let [bg_field, text_field] = ["bg", "text"].map(|key| read_draft_row(shell.view(0), find_slot(key)).field);
    type_into(&mut shell, &mut buffers, bg_field, "#101820");
    type_into(&mut shell, &mut buffers, text_field, "#202830");

    #[rustfmt::skip]
    let refused = [
        ("Night Sky 2", "Not saved: text contrast against bg is below 3 to 1"),
        ("Slate",       "Not saved: slate is the id of a built-in theme"),
        ("System",      "Not saved: system is the id of a built-in theme"),
        ("LPT1",        "Not saved: Windows reserves the file name lpt1 for a device"),
        ("",            "Not saved: the name is empty"),
    ];
    for (name, line) in refused {
        type_into(&mut shell, &mut buffers, DRAFT_NAME, name);
        click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
        assert_eq!(read_draft_message(&shell), (line.to_owned(), danger));
        assert!(!dir.path.join(THEMES_DIR_NAME).exists(), "{name}");
    }

    type_into(&mut shell, &mut buffers, text_field, "#E0E8F0");
    // Another window wrote this file after the last scan of this one
    let from_another_window = DUSK_FILE.replace("name=Dusk", "name=Νύχτα");
    write_theme_file(&dir, "theme.theme", from_another_window.as_bytes());
    // A Save leaves the colors saved, so each Save follows a change of the card color
    for (name, line, asks, card) in [
        ("Νύχτα", "theme.theme", true, "#181818"),
        ("Νύχτα", "theme.theme", true, "#191919"),
        ("Ήλιος", "theme-2.theme", false, "#1A1A1A"),
    ] {
        type_color(&mut shell, &mut buffers, find_slot("card"), card);
        type_into(&mut shell, &mut buffers, DRAFT_NAME, name);
        click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
        let confirm = find_settings_button(shell.view(0), &shell.settings, SettingsAction::ConfirmReplace);
        assert_eq!(confirm.is_some(), asks, "{name}");
        if asks {
            click_draft_control(&mut shell, &mut buffers, SettingsAction::ConfirmReplace);
        }
        assert_eq!(
            read_draft_message(&shell).0,
            format!("Saved as {line} in the themes folder")
        );
    }
    let night = fs::read_to_string(dir.path.join(THEMES_DIR_NAME).join("theme.theme")).unwrap();
    assert!(night.starts_with("name=Νύχτα\nbg=#101820\n"));
    let cards = shell.settings.file_themes.iter().map(|theme| (theme.id, theme.name));
    assert_eq!(cards.collect::<Vec<_>>(), [("theme-2", "Ήλιος"), ("theme", "Νύχτα")]);
    assert!(has_view_text(shell.view(0), "Νύχτα"));
    type_color(&mut shell, &mut buffers, find_slot("card"), "#1B1B1B");
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Night Sky 2");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    let (line, color) = read_draft_message(&shell);
    assert!(line == "Saved as night-sky-2.theme in the themes folder" && color != danger);
    let file = fs::read_to_string(&saved_path).unwrap();
    assert!(file.starts_with("name=Night Sky 2\nbg=#101820\n") && file.lines().count() == 1 + THEME_SLOTS);
    let saved = shell.settings.file_themes[0];
    assert_eq!((saved.id, saved.name), ("night-sky-2", "Night Sky 2"));
    let name_field = find_view_element(shell.view(0), DRAFT_NAME);
    assert_eq!(shell.view(0).solver().element_text(name_field), "Night Sky 2 copy");
    assert_eq!([saved.palette.bg, saved.palette.text], [0x1018_20FF, 0xE0E8_F0FF]);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::CopyDraft);
    let copied = file.replacen("name=Night Sky 2\n", "name=Night Sky 2 copy\n", 1);
    assert_eq!(take_copied_text(), Some(copied));
    assert_eq!(read_draft_message(&shell).0, "Copied the theme file text");

    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::CopyDraft);
    let code = take_copied_text().unwrap();
    assert!(
        code.starts_with("const NIGHT_SKY_2_COPY: Palette = Palette {\n    bg: 0x1018_20FF,\n")
            && code.ends_with("\n};\n")
    );
    assert_eq!(code.lines().count(), PALETTE_SLOTS + 2);
    for (key, rgba) in saved.list_colors().into_iter().take(PALETTE_SLOTS) {
        let field = format!("\n    {key}: 0x{:04X}_{:04X},\n", rgba >> 16, rgba & 0xFFFF);
        assert!(code.contains(&field), "{key}");
    }
    type_color(&mut shell, &mut buffers, find_slot("card"), "#182028");
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Night Sky 2");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::ConfirmReplace);
    assert_eq!(
        fs::read_to_string(&saved_path).unwrap().lines().count(),
        1 + PALETTE_SLOTS
    );

    open_through_bar(&mut shell, "about:settings");
    buffers.draw(&mut shell);
    let saved = shell.settings.file_themes[0];
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetTheme(saved.id));
    assert_eq!(read_bar_and_page(&shell), [0x1018_20FF, saved.palette.surface]);
    assert_eq!(
        fs::read_to_string(dir.path.join("settings.cfg")).unwrap(),
        "theme=night-sky-2\n"
    );
    let mut next_run = open_settings(&dir);
    buffers.draw(&mut next_run);
    assert_eq!(read_bar_and_page(&next_run), [0x1018_20FF, saved.palette.surface]);
}

// Catches an Overwrite or a Save over a file that writes before the person confirms, a dialog that Esc, a press beside it
// or Cancel leaves open or that writes on its way out, a press or Ctrl+Z that reaches the page behind the dialog, a
// focus left outside the dialog or lost after it, a Replace that writes a second file beside a file whose name has
// capitals or that Ctrl+Z cannot step back, and an Overwrite button on a theme with no change or in the palette mode
#[test]
fn overwrite_and_a_save_over_a_file_write_only_after_replace_in_their_dialog() {
    let dir = TempDir::create("shell-theme-overwrite");
    write_theme_file(&dir, "Dusk.theme", DUSK_FILE.as_bytes());
    let mut shell = open_settings(&dir);
    open_through_bar(&mut shell, "about:themes");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let dusk_path = dir.path.join(THEMES_DIR_NAME).join("Dusk.theme");
    let find_button = |shell: &Shell, action| find_settings_button(shell.view(0), &shell.settings, action);
    let read_file = || fs::read_to_string(&dusk_path).unwrap();

    let start = shell.settings.find_theme("dusk").unwrap();
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(start));
    assert!(find_button(&shell, SettingsAction::OverwriteDraft).is_none());
    type_color(&mut shell, &mut buffers, find_slot("bg"), "#203040");
    let overwrite = find_button(&shell, SettingsAction::OverwriteDraft).unwrap();
    assert!(has_view_text(shell.view(0), "Overwrite Dusk"));

    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    assert!(find_button(&shell, SettingsAction::OverwriteDraft).is_none());
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(true));

    let save = find_button(&shell, SettingsAction::SaveDraft).unwrap();
    // The backdrop carries the action of Cancel too, and the button comes after it
    let find_cancel = |shell: &Shell| {
        let mut elements = shell.view(0).solver().elements().iter().rev();
        let cancel = elements
            .find(|element| find_settings_action(element.id, &shell.settings) == Some(SettingsAction::CancelReplace));
        cancel.unwrap().id
    };
    let press_beside = |shell: &mut Shell, buffers: &mut FrameBuffers| {
        let [x, y] = bring_view_element_into_view(shell, buffers, save, [1280, 800]);
        assert_ne!(shell.view(0).solver().find_hot_id(x, y), save);
        click_at(shell, buffers, x, y);
    };
    for close in ["Esc", "a press beside", "Cancel"] {
        click_view_element(&mut shell, &mut buffers, overwrite);
        buffers.draw(&mut shell);
        assert!(has_view_text(
            shell.view(0),
            "Do you want to overwrite the theme \"Dusk\"?"
        ));
        assert_eq!(shell.view(0).input.keyboard_focus, find_cancel(&shell));
        assert!(!shell.step_history(false));
        buffers.draw(&mut shell);
        match close {
            "Esc" => assert!(shell.apply_escape()),
            "a press beside" => press_beside(&mut shell, &mut buffers),
            _ => {
                let cancel = find_cancel(&shell);
                click_view_element(&mut shell, &mut buffers, cancel);
            }
        }
        buffers.draw(&mut shell);
        assert!(find_button(&shell, SettingsAction::ConfirmReplace).is_none());
        assert_eq!(shell.view(0).input.keyboard_focus, save);
        assert_eq!(read_file(), DUSK_FILE);
        assert_eq!(read_draft_row(shell.view(0), find_slot("bg")).text, "#203040");
        assert_eq!(read_draft_message(&shell).0, "");
    }

    click_view_element(&mut shell, &mut buffers, overwrite);
    buffers.draw(&mut shell);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::ConfirmReplace);
    assert_eq!(shell.view(0).input.keyboard_focus, 0);
    assert!(find_settings_button(shell.view(0), &shell.settings, SettingsAction::SaveDraft).is_none());
    assert!(read_file().starts_with("name=Dusk\nbg=#203040\n"));
    let files: Vec<String> = (fs::read_dir(dir.path.join(THEMES_DIR_NAME)).unwrap())
        .map(|entry| entry.unwrap().file_name().into_string().unwrap())
        .filter(|name| name.ends_with(".theme"))
        .collect();
    assert_eq!(files, ["Dusk.theme"]);
    assert_eq!(read_draft_message(&shell).0, "Saved as Dusk.theme in the themes folder");
    assert!(read_draft_card(&shell, "dusk").is_none());
    assert!(find_button(&shell, SettingsAction::OverwriteDraft).is_none());
    assert!(shell.step_history(false));
    buffers.draw(&mut shell);
    assert!(read_draft_card(&shell, "dusk").is_some());
    assert!(shell.step_history(true));
    buffers.draw(&mut shell);
    assert!(read_draft_card(&shell, "dusk").is_none());

    type_color(&mut shell, &mut buffers, find_slot("bg"), "#304050");
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "dusk");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    assert!(find_button(&shell, SettingsAction::ConfirmReplace).is_some());
    assert!(read_file().starts_with("name=Dusk\nbg=#203040\n"));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::ConfirmReplace);
    assert!(read_file().starts_with("name=dusk\nbg=#304050\n"));
}

// Catches a dot that picks or starts from another theme than its variation, a picked dot with no ring or with the fill of
// the others, a card that sets Gray under a picked variation, and a card of the editor with no ring on the theme the
// draft started from
#[test]
fn a_gray_dot_picks_its_variation_in_settings_and_starts_a_draft_in_the_editor_with_the_ring_on_its_card() {
    let dir = TempDir::create("shell-theme-dots");
    let mut shell = open_settings(&dir);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let find_place = |id: &str| GRAYS.iter().position(|gray| gray.id == id).unwrap();
    let [gray, teal, amber] = ["gray", "gray_teal", "gray_amber"].map(find_place);

    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetTheme(GRAYS[amber].id));
    let card = read_theme_card(shell.view(0), &SETTINGS_CARDS, &GRAYS[gray]);
    assert_eq!((card.name.as_str(), card.has_ring), (GRAYS[amber].name, true));
    let dots = read_gray_dots(shell.view(0), &SETTINGS_CARDS);
    assert_eq!([dots.ringed, dots.smaller], [vec![amber], vec![amber]]);
    let sets_gray = |element: &&UiElement| {
        find_settings_action(element.id, &shell.settings) == Some(SettingsAction::SetTheme(GRAYS[gray].id))
    };
    assert_eq!(shell.view(0).solver().elements().iter().filter(sets_gray).count(), 1);

    open_through_bar(&mut shell, "about:themes");
    buffers.draw(&mut shell);
    let read_start = |shell: &Shell, theme: &Theme| read_theme_card(shell.view(0), &DRAFT_STARTS, theme);
    let card = read_start(&shell, &GRAYS[gray]);
    assert_eq!((card.name.as_str(), card.has_ring), (GRAYS[amber].name, true));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&GRAYS[teal]));
    let card = read_start(&shell, &GRAYS[gray]);
    assert_eq!((card.name.as_str(), card.has_ring), (GRAYS[teal].name, true));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&LIGHT));
    assert!(read_start(&shell, &LIGHT).has_ring);
    let card = read_start(&shell, &GRAYS[gray]);
    assert_eq!((card.name.as_str(), card.has_ring), (GRAYS[gray].name, false));
}

// Catches a thumb of a page of nak that keeps one color under every theme, its whole alpha at rest or the rest fill under
// the pointer, and an app whose solver has the theme of the person after its load
#[test]
fn the_thumb_of_a_page_of_nak_takes_the_scrollbar_color_of_the_theme_and_the_solver_of_an_app_keeps_slate() {
    let dir = TempDir::create("shell-theme-thumb");
    write_theme_file(&dir, "dusk.theme", DUSK_FILE.as_bytes());
    fs::write(dir.path.join("settings.cfg"), "theme=dusk\n").unwrap();
    let mut shell = open_settings(&dir);
    let dusk = shell.settings.theme();
    let mut buffers = FrameBuffers::new();
    // A window this short makes every page of nak scroll
    buffers.draw_at(&mut shell, 1280, 400);
    let rect = shell.calculate_view_rects()[0];
    let fill_at_rest = find_thumb_under(dusk, &buffers, rect).unwrap().bg_color;
    assert_eq!(fill_at_rest, with_alpha(dusk.scrollbar, 0x61));
    let thumb = read_scroll_thumb(&shell, 0);
    let on_thumb = [
        rect.max_x - i32::from(SCROLLBAR_BAND_PX) / 2,
        rect.min_y + thumb.offset + thumb.length / 2,
    ];
    shell.apply_pointer_move(PhysicalPosition::new(on_thumb[0].into(), on_thumb[1].into()));
    buffers.draw_at(&mut shell, 1280, 400);
    assert_eq!(find_thumb_under(dusk, &buffers, rect).unwrap().bg_color, dusk.scrollbar);

    let mut remote = View::open_remote(parse_public_remote(), &shell.net, &mut shell.pins);
    remote.build_page(&shell.settings);
    assert_eq!(remote.solver().theme().id, dusk.id);
    let fetched = FetchedApp {
        body: pack_guest("hello", &TEST_KEY),
        ..build_fetched_app(nak_pack::derive_pubkey(&TEST_KEY), "app")
    };
    remote.complete_load(Ok(Fetched::App(fetched)), &mut shell.pins, false);
    remote.build_page(&shell.settings);
    assert_eq!(remote.solver().theme().id, SLATE.id);
}

// Catches a change with no draft card or file, a card of a theme that opens its draft, drops it or keeps the name of
// another draft, a mode switch or a Save on a theme that removes the draft the editor does not show, a draft card
// that does not bring its colors back, a draft the next run or a held data folder does not give or gives only when
// whole, a draft of the next run that the window does not show, a draft card in Settings, an x or a Save that leaves
// its draft behind or moves the editor from another theme, and a failed write that takes the draft from the editor,
// blocks Save or keeps its line past the next write
#[test]
fn a_changed_theme_gets_a_draft_card_and_file_that_the_next_run_reads_until_its_x_or_a_save() {
    let dir = TempDir::create("shell-theme-drafts");
    let mut shell = open_settings(&dir);
    open_through_bar(&mut shell, "about:themes");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let drafts_dir = dir.path.join(DRAFTS_DIR_NAME);
    let slate_file = drafts_dir.join("slate.theme");
    let light_file = drafts_dir.join("light.theme");
    let accent = SLATE.palette.accent;
    let [bg_slot, text_slot] = ["bg", "text"].map(find_slot);
    let type_bg = |shell: &mut Shell, buffers: &mut FrameBuffers, text: &str| type_color(shell, buffers, bg_slot, text);
    let read_color = |shell: &Shell, slot: usize| read_draft_row(shell.view(0), slot).text;
    let read_name = |shell: &Shell| {
        let page = shell.view(0);
        page.solver()
            .element_text(find_view_element(page, DRAFT_NAME))
            .to_owned()
    };
    let has_start_ring = |shell: &Shell, theme: &Theme| read_theme_card(shell.view(0), &DRAFT_STARTS, theme).has_ring;
    let format_bg = |theme: &Theme| format!("#{:06X}", theme.palette.bg >> 8);

    type_bg(&mut shell, &mut buffers, "#101820");
    assert!(fs::read_to_string(&slate_file).unwrap().contains("\nbg=#101820\n"));
    let card = read_draft_card(&shell, SLATE.id).unwrap();
    assert_eq!((card.name.as_str(), card.has_ring), ("Slate \u{b7} Draft *", true));
    assert!(!has_start_ring(&shell, &SLATE));

    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&SLATE));
    assert_eq!(read_color(&shell, bg_slot), format_bg(&SLATE));
    assert!(has_start_ring(&shell, &SLATE) && !read_draft_card(&shell, SLATE.id).unwrap().has_ring);
    // The editor shows Slate itself, so its mode and its name leave the draft of Slate as it is, and Save is disabled
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Kept");
    assert!(find_settings_button(shell.view(0), &shell.settings, SettingsAction::SaveDraft).is_none());
    assert!(
        fs::read_to_string(&slate_file)
            .unwrap()
            .starts_with("name=Slate copy\nbg=#101820\n")
    );
    click_draft_control(&mut shell, &mut buffers, SettingsAction::OpenDraft(SLATE.id));
    assert_eq!(read_color(&shell, bg_slot), "#101820");
    assert!(!has_start_ring(&shell, &SLATE) && read_draft_card(&shell, SLATE.id).unwrap().has_ring);

    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&LIGHT));
    let square = find_picker_part(&shell, COLOR_FIELD_SQUARE).unwrap();
    bring_view_element_into_view(&mut shell, &mut buffers, square, [1280, 800]);
    move_into_part(&mut shell, square, [300, 300]);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    move_into_part(&mut shell, square, [600, 500]);
    buffers.draw(&mut shell);
    assert!(read_draft_card(&shell, LIGHT.id).is_none() && !light_file.exists());
    release_left(&mut shell);
    buffers.draw(&mut shell);
    assert!(read_draft_card(&shell, LIGHT.id).unwrap().has_ring && light_file.exists());
    assert!(!read_draft_card(&shell, SLATE.id).unwrap().has_ring);
    type_bg(&mut shell, &mut buffers, &format_bg(&LIGHT));
    assert!(read_draft_card(&shell, LIGHT.id).is_none() && !light_file.exists());
    type_bg(&mut shell, &mut buffers, "#F0F0F0");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Paper");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&SLATE));
    assert_eq!(read_name(&shell), "Slate copy");
    // A draft file that a person cut short still comes back, with the colors of its theme where it has none
    fs::write(drafts_dir.join("mocha.theme"), "bg=#202020\ntext=no color\n").unwrap();

    let mut next_run = open_settings(&dir);
    buffers.draw(&mut next_run);
    assert!(!has_view_element(next_run.view(0), item_id(DRAFT_CARD_ID_NAME, 0)));
    open_through_bar(&mut next_run, "about:themes");
    buffers.draw(&mut next_run);
    for id in [SLATE.id, LIGHT.id, "mocha"] {
        assert!(read_draft_card(&next_run, id).is_some(), "{id}");
    }
    assert_eq!(read_color(&next_run, bg_slot), "#101820");
    // The editor opens on the stored draft of the picked theme, and the window has its colors in the first frame
    assert_eq!(next_run.settings.theme().palette.bg, 0x1018_20FF);
    // The picked row is one of the six of nak, which the palette mode of the Light draft does not show
    click_draft_control(
        &mut next_run,
        &mut buffers,
        SettingsAction::PickDraftColor(THEME_SLOTS - 1),
    );
    click_draft_control(&mut next_run, &mut buffers, SettingsAction::OpenDraft(LIGHT.id));
    assert_eq!(read_name(&next_run), "Paper");
    let fields = next_run.view(0).solver().elements().iter();
    assert_eq!(
        { fields }.filter(|field| find_draft_field(field.id).is_some()).count(),
        PALETTE_SLOTS
    );
    assert!((0..PALETTE_SLOTS).any(|slot| read_draft_row(next_run.view(0), slot).border == accent));

    click_draft_control(&mut next_run, &mut buffers, SettingsAction::OpenDraft("mocha"));
    let mocha = next_run.settings.find_theme("mocha").unwrap();
    let mocha_text = format!("#{:06X}", mocha.palette.text >> 8);
    let read_bg_and_text = |shell: &Shell| [bg_slot, text_slot].map(|slot| read_color(shell, slot));
    assert_eq!(read_bg_and_text(&next_run), ["#202020".to_owned(), mocha_text.clone()]);
    click_draft_control(&mut next_run, &mut buffers, SettingsAction::DeleteDraft(LIGHT.id));
    assert!(read_draft_card(&next_run, LIGHT.id).is_none() && !light_file.exists());
    assert_eq!(read_bg_and_text(&next_run), ["#202020".to_owned(), mocha_text]);
    assert!(read_draft_card(&next_run, "mocha").unwrap().has_ring);

    click_draft_control(&mut next_run, &mut buffers, SettingsAction::DeleteDraft("mocha"));
    assert!(read_draft_card(&next_run, "mocha").is_none() && !drafts_dir.join("mocha.theme").exists());
    assert_eq!(read_color(&next_run, bg_slot), format_bg(mocha));
    assert!(has_start_ring(&next_run, mocha));

    click_draft_control(&mut next_run, &mut buffers, SettingsAction::OpenDraft(SLATE.id));
    click_draft_control(&mut next_run, &mut buffers, SettingsAction::SaveDraft);
    assert!(read_draft_card(&next_run, SLATE.id).is_none() && !slate_file.exists());
    assert_eq!(next_run.settings.draft_start_id(), "slate-copy");
    assert_eq!(read_color(&next_run, bg_slot), "#101820");

    // A file stands where the drafts folder goes, so the write of a draft fails
    let blocked = TempDir::create("shell-theme-drafts-blocked");
    let blocker = blocked.path.join(DRAFTS_DIR_NAME);
    fs::write(&blocker, "").unwrap();
    let mut shell = open_settings(&blocked);
    open_through_bar(&mut shell, "about:themes");
    buffers.draw(&mut shell);
    type_bg(&mut shell, &mut buffers, "#101820");
    let (line, color) = read_draft_message(&shell);
    assert!(line.starts_with("Draft not saved: ") && color == SLATE.palette.danger);
    assert!(read_draft_card(&shell, SLATE.id).unwrap().has_ring);
    assert_eq!(read_color(&shell, bg_slot), "#101820");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    assert!(blocked.path.join(THEMES_DIR_NAME).join("slate-copy.theme").exists());
    type_bg(&mut shell, &mut buffers, "#102030");
    assert!(read_draft_message(&shell).0.starts_with("Draft not saved: "));
    fs::remove_file(&blocker).unwrap();
    type_bg(&mut shell, &mut buffers, "#203040");
    assert!(read_draft_message(&shell).0.is_empty() && blocker.join("slate-copy.theme").exists());

    // A window that starts with no data folder takes the held one at the answer of the person, with its drafts
    let held = TempDir::create("shell-theme-drafts-held");
    let program = held.path.join("program");
    let held_drafts = build_portable_dir(&program).join(DRAFTS_DIR_NAME);
    fs::create_dir_all(&held_drafts).unwrap();
    fs::write(held_drafts.join("slate.theme"), "bg=#303030\n").unwrap();
    let mut shell = open_held_data_dir(&program, &held.path.join("home"));
    shell.render_opening_frame(1280, 800);
    buffers.draw(&mut shell);
    click_view_element(&mut shell, &mut buffers, id("held_data_dir_use"));
    open_through_bar(&mut shell, "about:themes");
    buffers.draw(&mut shell);
    assert!(read_draft_card(&shell, SLATE.id).unwrap().has_ring);
    assert_eq!(read_color(&shell, bg_slot), "#303030");
}

// Catches a typed color, a drag, a held key or a pressed card that is no step or several, an undo or a redo that
// leaves the row, the ring, the draft card or the draft file of another step, a redo that outlives a new change, a
// key that skips the text of the focused field or steps the page from the name field, a color typed letter by
// letter that is several steps, a card press that loses the stored draft or its name on the way back, an undo that
// does not put back the draft a change replaced or the x removed, a drag the key skips, and more than 60 steps
#[test]
fn ctrl_z_and_ctrl_y_step_the_theme_under_edit_change_by_change_after_the_text_of_a_focused_field() {
    let dir = TempDir::create("shell-theme-history");
    let mut shell = open_settings(&dir);
    open_through_bar(&mut shell, "about:themes");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let slate_file = dir.path.join(DRAFTS_DIR_NAME).join("slate.theme");
    let [bg_slot, text_slot, selection_slot] = ["bg", "text", "selection"].map(find_slot);
    let read_color = |shell: &Shell, slot: usize| read_draft_row(shell.view(0), slot).text;
    let step = |shell: &mut Shell, buffers: &mut FrameBuffers, is_redo: bool| {
        let has_stepped = shell.step_history(is_redo);
        buffers.draw(shell);
        has_stepped
    };
    let start_drag = |shell: &mut Shell, buffers: &mut FrameBuffers, to: [i32; 2]| {
        let square = find_picker_part(shell, COLOR_FIELD_SQUARE).unwrap();
        bring_view_element_into_view(shell, buffers, square, [1280, 800]);
        move_into_part(shell, square, [300, 300]);
        buffers.draw(shell);
        press_left(shell);
        buffers.draw(shell);
        move_into_part(shell, square, to);
        buffers.draw(shell);
    };
    let has_draft = |shell: &Shell, start: &str| {
        let file = fs::read_to_string(&slate_file).unwrap_or_default();
        read_draft_card(shell, SLATE.id).is_some() && file.starts_with(start)
    };
    let slate_bg = read_color(&shell, bg_slot);

    type_color(&mut shell, &mut buffers, bg_slot, "#101820");
    start_drag(&mut shell, &mut buffers, [700, 600]);
    release_left(&mut shell);
    buffers.draw(&mut shell);
    let dragged = read_color(&shell, bg_slot);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&LIGHT));
    assert!(![slate_bg.as_str(), "#101820", dragged.as_str()].contains(&read_color(&shell, bg_slot).as_str()));

    assert!(step(&mut shell, &mut buffers, false));
    assert_eq!(read_color(&shell, bg_slot), dragged);
    assert!(read_draft_card(&shell, SLATE.id).unwrap().has_ring);
    assert!(step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == "#101820" && has_draft(&shell, "name=Slate copy\nbg=#101820\n"));
    assert!(step(&mut shell, &mut buffers, false));
    assert_eq!(read_color(&shell, bg_slot), slate_bg);
    assert!(read_draft_card(&shell, SLATE.id).is_none() && !slate_file.exists());
    assert!(read_theme_card(shell.view(0), &DRAFT_STARTS, &SLATE).has_ring);
    assert!(!step(&mut shell, &mut buffers, false));

    assert!(step(&mut shell, &mut buffers, true));
    assert!(read_color(&shell, bg_slot) == "#101820" && has_draft(&shell, "name=Slate copy\nbg=#101820\n"));
    assert!(read_draft_card(&shell, SLATE.id).unwrap().has_ring);
    assert!(step(&mut shell, &mut buffers, true) && step(&mut shell, &mut buffers, true));
    assert!(!step(&mut shell, &mut buffers, true));
    assert!(read_theme_card(shell.view(0), &DRAFT_STARTS, &LIGHT).has_ring);
    assert!(step(&mut shell, &mut buffers, false));
    type_color(&mut shell, &mut buffers, bg_slot, "#202830");
    assert!(!step(&mut shell, &mut buffers, true));

    // A color with alpha is a color at six digits and another at eight, typed here one letter at a time
    let selection = read_color(&shell, selection_slot);
    let field = read_draft_row(shell.view(0), selection_slot).field;
    click_view_element(&mut shell, &mut buffers, field);
    let typed = "#11223344";
    for end in 1..=typed.len() {
        shell.edit_focused_text(|edit| {
            edit.insert(&typed[end - 1..end]);
            true
        });
        buffers.draw(&mut shell);
    }
    assert_eq!(read_color(&shell, selection_slot), typed);
    assert!(step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, selection_slot) == selection && read_color(&shell, bg_slot) == "#202830");
    assert!(shell.view(0).input.field_edit.is_some());
    assert!(step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == dragged && shell.view(0).input.field_edit.is_none());

    // The name field has no typed letter, and the keys leave the colors and the focus to it
    click_view_element(&mut shell, &mut buffers, DRAFT_NAME);
    assert!(!step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == dragged && shell.view(0).input.field_edit.is_some());

    // The draft of Slate has a name. The cards of Slate and of Light and the steps over them leave it as it is
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Paper");
    shell.focus_field(0, 0);
    buffers.draw(&mut shell);
    let paper = format!("name=Paper\nbg={dragged}\n");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&SLATE));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&LIGHT));
    assert!(has_draft(&shell, &paper));
    assert!(step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == slate_bg && has_draft(&shell, &paper));
    assert!(step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == dragged && has_draft(&shell, &paper));
    let page = shell.view(0);
    assert_eq!(page.solver().element_text(find_view_element(page, DRAFT_NAME)), "Paper");
    assert!(read_draft_card(&shell, SLATE.id).unwrap().has_ring);
    assert!(step(&mut shell, &mut buffers, true));
    assert!(read_color(&shell, bg_slot) == slate_bg && has_draft(&shell, &paper));

    // A change on Slate itself takes the place of its draft, and the step back puts that draft back
    type_color(&mut shell, &mut buffers, bg_slot, "#303840");
    assert!(has_draft(&shell, "name=Slate copy\nbg=#303840\n"));
    shell.focus_field(0, 0);
    buffers.draw(&mut shell);
    assert!(step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == slate_bg && has_draft(&shell, &paper));

    click_draft_control(&mut shell, &mut buffers, SettingsAction::OpenDraft(SLATE.id));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::DeleteDraft(SLATE.id));
    assert!(read_color(&shell, bg_slot) == slate_bg && !has_draft(&shell, "") && !slate_file.exists());
    assert!(step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == dragged && has_draft(&shell, &paper));
    assert!(step(&mut shell, &mut buffers, true));
    assert!(read_color(&shell, bg_slot) == slate_bg && !has_draft(&shell, "") && !slate_file.exists());

    // The key arrives in the middle of a drag, which ends as a step, and the key steps back over it
    start_drag(&mut shell, &mut buffers, [600, 500]);
    let held = read_color(&shell, bg_slot);
    assert!(held != slate_bg && step(&mut shell, &mut buffers, false));
    assert!(read_color(&shell, bg_slot) == slate_bg && !matches!(shell.mode, Mode::Dragging(_)));
    release_left(&mut shell);
    assert!(step(&mut shell, &mut buffers, true));
    assert_eq!(read_color(&shell, bg_slot), held);

    // A held key on the hue strip is a press and its repeats, one step in all
    let hues = find_picker_part(&shell, COLOR_FIELD_HUE).unwrap();
    shell.view_mut(0).show_keyboard_focus(hues);
    for is_repeat in [false, true, true, true] {
        let key = Key::Named(NamedKey::PageUp);
        let moved = shell.apply_focused_control_key(PhysicalKey::Code(KeyCode::Fn), &key, None, is_repeat, [1280, 800]);
        assert_eq!(moved, Some(true));
        buffers.draw(&mut shell);
    }
    assert!(read_color(&shell, bg_slot) != held && step(&mut shell, &mut buffers, false));
    assert_eq!(read_color(&shell, bg_slot), held);

    for tone in 0..70 {
        let slot = if tone % 2 == 0 { bg_slot } else { text_slot };
        type_color(&mut shell, &mut buffers, slot, &format!("#0000{tone:02}"));
    }
    shell.focus_field(0, 0);
    buffers.draw(&mut shell);
    let undone = (0..70).take_while(|_| step(&mut shell, &mut buffers, false)).count();
    assert_eq!((undone, read_color(&shell, bg_slot).as_str()), (59, "#000010"));
}

// Catches a hex field of the list or of the picker of an app whose first press places a caret or starts a drag, one
// whose second press keeps the whole text selected, and a field without the option that selects its text at a press
#[test]
fn the_press_that_gives_a_hex_field_the_focus_selects_its_text_and_the_next_press_places_the_caret() {
    let dir = TempDir::create("shell-theme-select");
    let mut shell = open_settings(&dir);
    open_through_bar(&mut shell, "about:themes");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    // A press after the time of a double click is a press with one click
    let mut time = Instant::now();
    // Whether the press left the whole text of the field selected, and whether it started a drag
    let mut press = |shell: &mut Shell, buffers: &mut FrameBuffers, id: u64| {
        let [x, y] = bring_view_element_into_view(shell, buffers, id, [1280, 800]);
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(shell);
        time += MULTI_CLICK_TIME;
        shell.apply_mouse_button(MouseButton::Left, true, time, 1280, 800);
        let is_dragging = matches!(shell.mode, Mode::Dragging(_));
        shell.apply_mouse_button(MouseButton::Left, false, time, 1280, 800);
        buffers.draw(shell);
        let edit = &shell.view(0).input.field_edit.as_ref().unwrap().edit;
        [edit.selected_text() == Some(edit.text()), is_dragging]
    };

    let field = read_draft_row(shell.view(0), 0).field;
    assert_eq!(press(&mut shell, &mut buffers, field), [true, false]);
    assert_eq!(press(&mut shell, &mut buffers, field), [false, true]);
    assert_eq!(press(&mut shell, &mut buffers, DRAFT_NAME), [false, true]);
    assert_eq!(press(&mut shell, &mut buffers, field), [true, false]);

    let files = GuestFiles::write("color_select", 1);
    let mut shell = open_showcase_color(&files, &mut buffers);
    let hex_field = SHOWCASE_COLOR + COLOR_HEX_ID_OFFSET;
    assert_eq!(press(&mut shell, &mut buffers, hex_field), [true, false]);
    assert_eq!(press(&mut shell, &mut buffers, hex_field), [false, true]);
}

// Catches a color with low contrast that has no border or line in the editor, during a drag too, or keeps them once
// it has the contrast, a line on the row of another color, a color with alpha read as opaque, the refusal of Save
// with no line before Save, and a theme file with low contrast that Settings drops or shows with no line
#[test]
fn a_color_with_low_contrast_gets_a_warning_line_in_the_editor_and_its_theme_file_one_in_settings() {
    let dir = TempDir::create("shell-theme-contrast");
    let palette = SLATE.palette;
    let [text_slot, muted_slot, danger_slot, surface_slot] = ["text", "text_muted", "danger", "surface"].map(find_slot);
    let mut dim = SLATE;
    dim.set_color(danger_slot, palette.surface);
    write_theme_file(
        &dir,
        "Dim.theme",
        format_theme_file("Dim", &dim, THEME_SLOTS).as_bytes(),
    );
    let mut shell = open_settings(&dir);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);

    let solver = shell.view(0).solver();
    let texts = (0..solver.elements().len()).filter(|&index| solver.elements()[index].text_color == palette.warning);
    let lines: Vec<&str> = { texts }.map(|index| solver.element_text(index)).collect();
    let [line] = lines[..] else {
        panic!("{lines:?}");
    };
    assert!(
        ["Dim.theme", "danger", "surface", "1.00:1"]
            .iter()
            .all(|part| line.contains(part)),
        "{line}"
    );
    assert!(shell.settings.find_theme("dim").is_some());

    open_through_bar(&mut shell, "about:themes");
    buffers.draw(&mut shell);
    // The pairs of the theme under edit below their least contrast. Each has one line under the row of its color
    // with the color under it, its ratio and its least, and the rows with a line are the rows with the border
    let list_low_pairs = |shell: &Shell| {
        let theme = shell.settings.find_edited_draft().map_or(SLATE, |edited| edited.theme);
        let lows = theme.find_low_contrasts();
        for slot in 0..THEME_SLOTS {
            let lines = read_row_lines(shell.view(0), slot, palette.warning);
            let row_lows: Vec<_> = lows.iter().flatten().filter(|low| low.slot == slot).collect();
            assert_eq!(lines.len(), row_lows.len(), "{slot} {lines:?}");
            for low in row_lows {
                let least = if low.is_refused { MIN_TEXT_CONTRAST } else { low.least };
                let parts = [
                    format!("on {} ", low.on),
                    format!(" {:.2}:1", low.ratio),
                    format!(" {least}:1"),
                ];
                assert!(
                    lines.iter().any(|line| parts.iter().all(|part| line.contains(part))),
                    "{lines:?}"
                );
            }
            let has_border = read_draft_row(shell.view(0), slot).border == palette.warning;
            assert_eq!(has_border, !lines.is_empty(), "{slot}");
        }
        let pairs = lows.into_iter().flatten().map(|low| (low.key, low.on, low.is_refused));
        pairs.collect::<Vec<_>>()
    };
    assert!(list_low_pairs(&shell).is_empty());

    type_color(&mut shell, &mut buffers, danger_slot, &format_color(palette.surface));
    assert_eq!(list_low_pairs(&shell), [("danger", "surface", false)]);
    type_color(&mut shell, &mut buffers, danger_slot, &format_color(palette.danger));
    assert!(list_low_pairs(&shell).is_empty());

    // The color of the text reads on the surface while it is opaque, and at an eighth of its alpha it does not
    type_color(
        &mut shell,
        &mut buffers,
        muted_slot,
        &format_color(with_alpha(palette.text, 0x20)),
    );
    assert_eq!(list_low_pairs(&shell), [("text_muted", "surface", false)]);
    type_color(&mut shell, &mut buffers, muted_slot, &format_color(palette.text));
    assert!(list_low_pairs(&shell).is_empty());

    // The surface under the muted text changes, and the line goes to the row of the muted text
    type_color(&mut shell, &mut buffers, muted_slot, &format_color(palette.text_muted));
    type_color(
        &mut shell,
        &mut buffers,
        surface_slot,
        &format_color(palette.text_muted | 0xFF),
    );
    assert!(list_low_pairs(&shell).contains(&("text_muted", "surface", false)));
    type_color(&mut shell, &mut buffers, surface_slot, &format_color(palette.surface));
    assert!(list_low_pairs(&shell).is_empty());

    // The bottom of the square is black, which the dark page refuses as its text
    click_draft_control(&mut shell, &mut buffers, SettingsAction::PickDraftColor(text_slot));
    let square = find_picker_part(&shell, COLOR_FIELD_SQUARE).unwrap();
    bring_view_element_into_view(&mut shell, &mut buffers, square, [1280, 800]);
    move_into_part(&mut shell, square, [500, 500]);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    move_into_part(&mut shell, square, [500, 1000]);
    buffers.draw(&mut shell);
    assert!(list_low_pairs(&shell).contains(&("text", "bg", true)));
    release_left(&mut shell);
    buffers.draw(&mut shell);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    assert_eq!(read_draft_message(&shell).1, palette.danger);
    assert!(list_low_pairs(&shell).contains(&("text", "bg", true)));
}

// The row of the color `key` in the list of the editor, the same for every theme
fn find_slot(key: &str) -> usize {
    let colors = SLATE.list_colors();
    colors.iter().position(|&(slot, _)| slot == key).unwrap()
}

// Types `text` over the whole text of the field `field` of the page
fn type_into(shell: &mut Shell, buffers: &mut FrameBuffers, field: u64, text: &str) {
    click_view_element(shell, buffers, field);
    replace_focused_text(shell, text);
    buffers.draw(shell);
}

fn type_color(shell: &mut Shell, buffers: &mut FrameBuffers, slot: usize, text: &str) {
    let field = read_draft_row(shell.view(0), slot).field;
    type_into(shell, buffers, field, text);
}

// The texts in `color` under the row `slot` of the list of the editor, up to the row after it
fn read_row_lines(view: &View, slot: usize, color: u32) -> Vec<String> {
    let solver = view.solver();
    let elements = solver.elements();
    let find_row = |slot: usize| {
        let field = elements
            .iter()
            .position(|field| find_draft_field(field.id) == Some(slot))?;
        Some(elements[field].parent_index as usize)
    };
    let row = find_row(slot).expect("the list has the row");
    let lines = (row + 1..find_row(slot + 1).unwrap_or(elements.len())).filter(|&line| {
        elements[line].parent_index == elements[row].parent_index && elements[line].text_color == color
    });
    lines.map(|line| solver.element_text(line).to_owned()).collect()
}

// Catches a part of the preview that lights no row of its colors or a row of another color, a pane that lights more
// than `bg` or gets no ring from it, a row that rings no part or a part without its color, rings that go off between
// two rows of the list, a lit set that a scroll, a pointer that left or another page in the tab leaves as it was, and
// a page built again in a frame with the pointer on the same part
#[test]
fn the_pointer_on_a_part_of_the_preview_lights_the_rows_of_its_colors_and_a_row_rings_its_parts() {
    // A place inside the ring and the padding of the pane, left of its parts
    const PANE_EDGE_PX: i32 = 5;
    let dir = TempDir::create("shell-theme-highlight");
    let mut shell = open_settings(&dir);
    open_through_bar(&mut shell, "about:themes");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let [
        bg_slot,
        bar_slot,
        tab_slot,
        accent_slot,
        hover_slot,
        success_slot,
        danger_slot,
    ] = ["bg", "bar", "active_tab", "accent", "accent_hover", "success", "danger"].map(find_slot);
    let point_to = |shell: &mut Shell, buffers: &mut FrameBuffers, [x, y]: [i32; 2]| {
        shell.apply_pointer_move(PhysicalPosition::new(f64::from(x), f64::from(y)));
        buffers.draw(shell);
    };
    let point_at = |shell: &mut Shell, buffers: &mut FrameBuffers, id: u64| {
        let place = bring_view_element_into_view(shell, buffers, id, [1280, 800]);
        point_to(shell, buffers, place);
    };
    let find_swatch = |shell: &Shell, slot: usize| {
        let view = shell.view(0);
        let swatch = find_view_element(view, item_id(DRAFT_SWATCH_ID_NAME, slot as u32));
        let rect = view.solver().node_rect(swatch);
        [rect.x + rect.w / 2, rect.y + rect.h / 2]
    };
    let list_lit_rows = |shell: &Shell| {
        let rows = (0..THEME_SLOTS).filter(|&slot| read_draft_row(shell.view(0), slot).fill != 0);
        rows.collect::<Vec<_>>()
    };
    let find_part_of = |id: u64| find_draft_lit(id, None).filter(|lit| matches!(lit, DraftLit::Part(_)));
    // The border color of each part of the preview and of the pane, in the order of the page
    let read_rings = |shell: &Shell| {
        let elements = shell.view(0).solver().elements().iter();
        let rings = elements.filter_map(|part| Some((find_part_of(part.id)?, part.border_color)));
        rings.collect::<Vec<_>>()
    };
    // The first part of the preview around the element `id`
    let find_part = |shell: &Shell, id: u64| {
        let elements = shell.view(0).solver().elements();
        let mut at = find_view_element(shell.view(0), id);
        loop {
            if let Some(part) = find_part_of(elements[at].id) {
                return part;
            }
            at = elements[at].parent_index as usize;
        }
    };
    let at_rest = read_rings(&shell);
    // The parts whose border has another color than with the pointer off the page
    let list_ringed_parts = |shell: &Shell| {
        let rings = read_rings(shell).into_iter().zip(&at_rest);
        let ringed = rings.filter(|((_, ring), (_, rest))| ring != rest);
        ringed.map(|((part, _), _)| part).collect::<Vec<_>>()
    };
    let [pane_part, tabs_part, texts_part] =
        [DRAFT_PANE, DRAFT_PANE_TABS, DRAFT_PANE_LINK].map(|id| find_part(&shell, id));
    assert!(list_lit_rows(&shell).is_empty() && pane_part != tabs_part);

    point_at(&mut shell, &mut buffers, DRAFT_PANE_ACTIVE_TAB);
    let lit = list_lit_rows(&shell);
    assert!(
        lit.contains(&tab_slot) && !lit.contains(&bar_slot) && !lit.contains(&danger_slot),
        "{lit:?}"
    );
    // The button of the column «Rest» keeps the fill of its state under the pointer
    let read_rest_button = |shell: &Shell| {
        let solver = shell.view(0).solver();
        let index = (0..solver.elements().len())
            .find(|&index| solver.element_text(index) == "Button")
            .unwrap();
        (solver.elements()[index].id, solver.elements()[index].bg_color)
    };
    let (rest_button, _) = read_rest_button(&shell);
    point_at(&mut shell, &mut buffers, rest_button);
    assert_eq!(read_rest_button(&shell).1, SLATE.palette.primary);
    let text_slot = find_slot("text");
    point_at(&mut shell, &mut buffers, DRAFT_PANE_OTHER_TAB);
    let lit = list_lit_rows(&shell);
    assert!(lit.contains(&text_slot) && !lit.contains(&tab_slot), "{lit:?}");
    point_at(&mut shell, &mut buffers, DRAFT_PANE_ACTIVE_TAB);
    assert!(list_ringed_parts(&shell).is_empty() && shell.has_new_draft_lit);
    buffers.draw(&mut shell);
    assert!(!shell.has_new_draft_lit);

    // The edge of the pane beside the tabs has no part over it, so the pointer is on the pane itself
    let [_, tabs_y] = bring_view_element_into_view(&mut shell, &mut buffers, DRAFT_PANE_TABS, [1280, 800]);
    let page = shell.view(0);
    let pane = page.solver().node_rect(find_view_element(page, DRAFT_PANE));
    point_to(&mut shell, &mut buffers, [pane.x + PANE_EDGE_PX, tabs_y]);
    assert_eq!(list_lit_rows(&shell), [bg_slot]);
    point_at(&mut shell, &mut buffers, DRAFT_PANE_LINK);
    let lit = list_lit_rows(&shell);
    assert!(lit.contains(&accent_slot) && !lit.contains(&bar_slot), "{lit:?}");

    point_at(&mut shell, &mut buffers, item_id(DRAFT_SWATCH_ID_NAME, bg_slot as u32));
    let ringed = list_ringed_parts(&shell);
    assert!(
        ringed.contains(&pane_part) && !ringed.contains(&tabs_part),
        "{ringed:?}"
    );
    assert!(list_lit_rows(&shell).is_empty());
    point_at(&mut shell, &mut buffers, item_id(DRAFT_SWATCH_ID_NAME, bar_slot as u32));
    let ringed = list_ringed_parts(&shell);
    assert!(
        ringed.contains(&tabs_part) && !ringed.contains(&texts_part),
        "{ringed:?}"
    );

    // The rows scroll under a pointer that stays where it is, and the frame of the scroll moves the rings
    point_at(
        &mut shell,
        &mut buffers,
        item_id(DRAFT_SWATCH_ID_NAME, success_slot as u32),
    );
    let on_success = list_ringed_parts(&shell);
    assert!(
        !on_success.is_empty() && !on_success.contains(&texts_part),
        "{on_success:?}"
    );
    let [x, y] = find_swatch(&shell, success_slot);
    let row_step = y - find_swatch(&shell, hover_slot)[1];
    let wheel = MouseScrollDelta::PixelDelta(PhysicalPosition::new(0.0, f64::from(row_step)));
    assert!(shell.scroll(wheel, Instant::now()));
    buffers.draw(&mut shell);
    assert_eq!(find_swatch(&shell, hover_slot), [x, y]);
    assert_eq!(shell.settings.draft_lit, Some(DraftLit::Row(hover_slot)));
    let on_hover = list_ringed_parts(&shell);
    assert!(on_hover.contains(&texts_part), "{on_hover:?}");

    // The label «Only nak» sits in the list between two rows, and the rings of the last row stay on over it
    let between = (find_swatch(&shell, danger_slot)[1] + find_swatch(&shell, bar_slot)[1]) / 2;
    point_to(&mut shell, &mut buffers, [x, between]);
    assert_eq!(shell.settings.draft_lit, Some(DraftLit::Row(hover_slot)));
    assert_eq!(list_ringed_parts(&shell), on_hover);

    shell.record_pointer_left();
    buffers.draw(&mut shell);
    assert!(list_lit_rows(&shell).is_empty() && list_ringed_parts(&shell).is_empty());

    // The tab goes to another page with the pointer still on a part, and the lit set ends with the Themes page
    point_at(&mut shell, &mut buffers, DRAFT_PANE_LINK);
    assert!(shell.settings.draft_lit.is_some());
    open_through_bar(&mut shell, "about:settings");
    buffers.draw(&mut shell);
    assert!(shell.settings.draft_lit.is_none());
}

// Catches a window that keeps the theme under edit while another tab is in front, so a card of Settings there leaves
// the colors on screen as they were, and a return to the editor that leaves the picked theme on the window
#[test]
fn the_window_shows_the_theme_under_edit_only_while_the_editor_tab_is_in_front() {
    const EDITED_BAR: u32 = 0x2030_40FF;
    let dir = TempDir::create("shell-theme-window-tab");
    let mut shell = open_settings(&dir);
    open_through_bar(&mut shell, "about:themes");
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    type_color(&mut shell, &mut buffers, find_slot("bar"), "#203040");
    assert_eq!(read_bar_and_page(&shell)[0], EDITED_BAR);

    shell.open_tab(Ok(View::from_page(HostPage::Settings)), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], SLATE.bar);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetTheme(LIGHT.id));
    assert_eq!(read_bar_and_page(&shell)[0], LIGHT.bar);

    shell.select_tab(0);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], EDITED_BAR);

    // A drag on the picker of the editor pane, which the press makes active, shows the draft from its first frame
    click_draft_control(
        &mut shell,
        &mut buffers,
        SettingsAction::PickDraftColor(find_slot("bg")),
    );
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], LIGHT.bar);
    let square = find_picker_part(&shell, COLOR_FIELD_SQUARE).unwrap();
    bring_view_element_into_view(&mut shell, &mut buffers, square, [1280, 800]);
    move_into_part(&mut shell, square, [300, 300]);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    move_into_part(&mut shell, square, [600, 500]);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], EDITED_BAR);
    release_left(&mut shell);
}

// The Settings page in a Shell that reads its settings from `dir`, as a run of nak on that data folder
fn open_settings(dir: &TempDir) -> Shell {
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    shell
}

// Opens `about:settings` on `dir` with `files` loaded in the adjacent View and waited to its first frame.
fn open_app_beside_settings(
    dir: &TempDir,
    files: &GuestFiles,
    guest: &str,
    shown_text: &str,
    buffers: &mut FrameBuffers,
) -> Shell {
    fs::write(&files.paths[0], pack_guest(guest, &TEST_KEY)).unwrap();
    let mut shell = open_settings(dir);
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    let app = View::open_file(&files.paths[0], ROOT_ROUTE, &build_idle_client());
    shell.load_into_view(1, app, HistoryWrite::Push, 1280, 800);
    wait_until(&mut shell, buffers, 1, shown_text, |text| text == shown_text);
    shell
}

// Captures the app page fill, focus ring, and every element's three colors.
fn read_app_look(shell: &Shell) -> Vec<u32> {
    let view = shell.view(1);
    let page = view.background_color().unwrap();
    let elements = view.solver().elements().iter();
    let colors = elements.flat_map(|element| [element.bg_color, element.border_color, element.text_color]);
    [page].into_iter().chain(read_app_ring(shell)).chain(colors).collect()
}

// Draws until the app's look differs from `before`, returning the first changed frame.
fn wait_for_new_look(shell: &mut Shell, buffers: &mut FrameBuffers, before: &[u32]) -> Vec<u32> {
    let give_up = Instant::now() + LOAD_WAIT;
    loop {
        let look = read_app_look(shell);
        if look != before {
            return look;
        }
        assert!(Instant::now() < give_up, "the app keeps its look");
        shell.receive_worker_replies();
        buffers.draw(shell);
        thread::yield_now();
    }
}

// Opens the app's context menu and returns the center of the app-colors entry, if shown.
fn open_app_menu(shell: &mut Shell, buffers: &mut FrameBuffers) -> Option<[i32; 2]> {
    let pane = shell.calculate_view_rects()[1];
    shell.apply_pointer_move(PhysicalPosition::new(
        (pane.max_x - 40).into(),
        (pane.max_y - 40).into(),
    ));
    buffers.draw(shell);
    for is_pressed in [true, false] {
        shell.apply_mouse_button(MouseButton::Right, is_pressed, Instant::now(), 1280, 800);
    }
    buffers.draw(shell);
    buffers.draw(shell);
    assert!(shell.open_popover.is_some());
    let rect = find_shell_rect(shell, ITEM_APP_COLORS)?;
    Some([rect.x + rect.w / 2, rect.y + rect.h / 2])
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

#[rustfmt::skip]
struct DraftRow {
    border       : u32,
    fill         : u32,
    swatch       : u32,
    field        : u64,
    field_border : u32,
    text         : String,
}

struct PaneColors {
    root: u32,
    tabs: u32,
    link: u32,
}

fn read_draft_row(view: &View, slot: usize) -> DraftRow {
    let solver = view.solver();
    let elements = solver.elements();
    let field = (elements.iter())
        .position(|field| find_draft_field(field.id) == Some(slot))
        .expect("the list has the row");
    let swatch = find_view_element(view, item_id(DRAFT_SWATCH_ID_NAME, slot as u32));
    DraftRow {
        border: elements[elements[field].parent_index as usize].border_color,
        fill: elements[elements[field].parent_index as usize].bg_color,
        swatch: elements[swatch].bg_color,
        field: elements[field].id,
        field_border: elements[field].border_color,
        text: solver.element_text(field).to_owned(),
    }
}

fn read_pane(shell: &Shell) -> PaneColors {
    let view = shell.view(0);
    let [root, tabs, link] =
        [DRAFT_PANE, DRAFT_PANE_TABS, DRAFT_PANE_LINK].map(|id| view.solver().elements()[find_view_element(view, id)]);
    PaneColors {
        root: root.bg_color,
        tabs: tabs.bg_color,
        link: link.text_color,
    }
}

fn find_picker_part(shell: &Shell, part: u32) -> Option<u64> {
    let solver = shell.view(0).solver();
    (0..solver.elements().len())
        .find(|&index| solver.find_color_block(index).is_some_and(|block| block[1] == part))
        .map(|index| solver.elements()[index].id)
}

fn read_picker_color(shell: &Shell) -> u32 {
    let square = find_picker_part(shell, COLOR_FIELD_SQUARE).expect("the page has its picker");
    read_picker_rgba(shell, square)
}

fn measure_picker_room(shell: &Shell) -> i32 {
    let view = shell.view(0);
    view.solver().node_rect(find_view_element(view, DRAFT_PICKER_ROOM)).h
}

fn click_draft_control(shell: &mut Shell, buffers: &mut FrameBuffers, action: SettingsAction) {
    let control = find_settings_button(shell.view(0), &shell.settings, action);
    click_view_element(shell, buffers, control.expect("the page has the control"));
    buffers.draw(shell);
}

// Clicks «Another theme» and waits for the frames of the apps under the theme of nak, which the first pick takes
fn open_app_theme_cards(shell: &mut Shell, buffers: &mut FrameBuffers) {
    let first_pick = AppTheme::Picked(shell.settings.picked_theme());
    click_draft_control(shell, buffers, SettingsAction::SetAppTheme(first_pick));
    while wait_for_arrivals(shell) {
        buffers.draw(shell);
    }
}

fn read_app_ring(shell: &Shell) -> Vec<u32> {
    let mut elements = shell.view(1).solver().elements().iter();
    let button = elements
        .position(|element| [id("plus"), id("submit")].contains(&element.id))
        .unwrap();
    let mut colors = Vec::new();
    let rect = shell.calculate_view_rects()[1];
    (shell.view(1).solver()).for_each_focus_ring(button, rect, &mut |ring| colors.push(ring.border_color));
    colors
}

fn read_draft_message(shell: &Shell) -> (String, u32) {
    let view = shell.view(0);
    let line = find_view_element(view, DRAFT_MESSAGE);
    (
        view.solver().element_text(line).to_owned(),
        view.solver().elements()[line].text_color,
    )
}

struct ThemeCard {
    name: String,
    has_ring: bool,
}

struct GrayDots {
    /// The places in `GRAYS` of the dots whose cell has the border of the ring.
    ringed: Vec<usize>,
    /// The places in `GRAYS` of the dots whose fill is narrower than the widest fill.
    smaller: Vec<usize>,
}

// The card of `theme` on the page with the id names `ids`
fn read_theme_card(view: &View, ids: &ThemeCardIds, theme: &Theme) -> ThemeCard {
    let place = THEMES.iter().position(|card| card.id == theme.id);
    read_card(view, item_id(ids.card, place.expect("the theme has a card") as u32))
}

// The card of the stored draft that started from the theme `start_id`
fn read_draft_card(shell: &Shell, start_id: &str) -> Option<ThemeCard> {
    let drafts = shell.settings.stored_drafts.iter();
    let place = { drafts }.position(|stored| stored.start_id == start_id)?;
    Some(read_card(shell.view(0), item_id(DRAFT_CARD_ID_NAME, place as u32)))
}

// The ring of a card has the accent of the theme the page draws with, which in the editor is the theme under edit
fn read_card(view: &View, id: u64) -> ThemeCard {
    let solver = view.solver();
    let accent = solver.theme().palette.accent;
    let card = find_view_element(view, id);
    let texts = (card + 1..solver.elements().len()).map(|index| solver.element_text(index));
    ThemeCard {
        name: { texts }.find(|text| !text.is_empty()).unwrap_or_default().to_owned(),
        has_ring: solver.elements()[card].border_color == accent,
    }
}

fn read_gray_dots(view: &View, ids: &ThemeCardIds) -> GrayDots {
    let solver = view.solver();
    let accent = solver.theme().palette.accent;
    let cells: Vec<usize> = (0..GRAYS.len() as u32)
        .map(|dot| find_view_element(view, item_id(ids.dot, dot)))
        .collect();
    let has_ring = |cell: usize| {
        let cell = &solver.elements()[cell];
        cell.border_color == accent && cell.border_width != 0
    };
    let measure_fill = |cell: usize| solver.node_rect(cell + 1).w;
    let widest = cells.iter().map(|&cell| measure_fill(cell)).max();
    let list_places =
        |is_listed: &dyn Fn(usize) -> bool| (0..cells.len()).filter(|&place| is_listed(cells[place])).collect();
    GrayDots {
        ringed: list_places(&has_ring),
        smaller: list_places(&|cell| Some(measure_fill(cell)) < widest),
    }
}
