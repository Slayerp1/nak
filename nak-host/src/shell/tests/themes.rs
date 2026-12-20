use super::documents::{wait_for_text, wait_until};
use super::*;
use crate::data_dir::{DRAFTS_DIR_NAME, THEMES_DIR_NAME};
use crate::pages::{
    DRAFT_CARD_ID_NAME, DRAFT_MESSAGE, DRAFT_NAME, DRAFT_PANE, DRAFT_PANE_LINK, DRAFT_PANE_TABS, DRAFT_PICKER_ROOM,
    DRAFT_STARTS, DRAFT_SWATCH_ID_NAME, OPEN_THEME_EDITOR, SETTINGS_CARDS, ThemeCardIds,
};
use crate::shell::ui::{ADDRESS_ID_NAME, BAR};
use crate::theme::tests::DUSK_FILE;
use crate::theme::{
    COLOR_NOTES, GRAYS, LIGHT, MAX_THEME_FILE_BYTES, MAX_THEME_FILES, PALETTE_SLOTS, THEME_SLOTS, THEMES,
};
use nak_ui::{Palette, with_alpha};

// Catches a click on a theme card that leaves the bar or the page in the old theme, changes the ring of the app beside it,
// leaves that app on the dark palette its frames started with, or is not kept for the next run, and an address field of
// Slate that takes the fill of the bar behind it
#[test]
fn a_click_on_a_theme_card_colors_nak_at_once_turns_the_app_beside_it_light_and_stays_for_the_next_run() {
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

// Catches an edit of the picker or of a hex field that misses the row, the picker or the preview pane, an edit or a drag
// that reaches the window before its end or without the button, a text that is no color of its row that changes the draft
// or leaves its field unmarked, a draft that writes the settings file or changes the ring of the app beside the page, an Esc
// the draft takes from a focused field or from an app, a draft left on the window by a gone page, a pick or a reset, a field
// that keeps the focus in a tab left for another, a hue one row hands to the next, and a page wider than a View of 300 px
#[test]
fn a_color_dragged_or_typed_in_the_editor_shows_in_the_preview_at_once_and_on_the_window_until_esc() {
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
    let colors = dusk.list_colors();
    let [bg_slot, accent_slot, bar_slot, border_slot, text_slot] =
        ["bg", "accent", "bar", "border", "text"].map(|key| colors.iter().position(|&(slot, _)| slot == key).unwrap());

    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(dusk));
    assert!(read_pane(&shell).tabs == dusk.bar && dusk.bar != dusk.palette.bg);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::PickDraftColor(accent_slot));
    assert_eq!(read_picker_color(&shell), dusk.palette.accent);
    assert!(find_picker_part(&shell, COLOR_FIELD_ALPHA).is_some());
    let picker_room = measure_picker_room(&shell);
    let page_accent = picked_theme.palette.accent;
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
        assert_eq!(read_bar_and_page(&shell), window);
    }
    release_left(&mut shell);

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
        assert_eq!(
            (row.text.as_str(), row.field_border),
            (wrong, picked_theme.palette.danger)
        );
        assert_eq!(read_pane(&shell).root, 0x1020_30FF, "{wrong}");
    }
    let bar_field = read_draft_row(shell.view(0), bar_slot).field;
    click_view_element(&mut shell, &mut buffers, bar_field);
    buffers.draw(&mut shell);
    let row = read_draft_row(shell.view(0), bg_slot);
    assert!(row.text == "#102030" && row.field_border != picked_theme.palette.danger);
    let row = read_draft_row(shell.view(0), bar_slot);
    assert_eq!(row.text, format!("#{:06X}", row.swatch >> 8));
    replace_focused_text(&mut shell, "#40506080");
    buffers.draw(&mut shell);
    assert_eq!(read_pane(&shell).tabs, 0x4050_6080);
    assert_eq!(read_bar_and_page(&shell), window);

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

    click_draft_control(&mut shell, &mut buffers, SettingsAction::ToggleDraftOnWindow);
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
    assert_eq!(read_draft_row(shell.view(0), bg_slot).border, dragged[3]);
    assert_eq!(read_picker_color(&shell), 0x1020_30FF);
    assert_eq!(read_bar_and_page(&shell)[0], 0x1020_30FF);
    // A second View on the page can change the draft while a text is typed in this one, as the direct calls do here
    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#12");
    shell.apply_settings_action(0, SettingsAction::SetDraftForNak(true), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(count_rows(&shell), THEME_SLOTS);
    assert_eq!(read_draft_row(shell.view(0), bg_slot).text, "#102030");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#12");
    shell.apply_settings_action(0, SettingsAction::StartDraft(dusk), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], dusk.palette.bg);
    let dusk_bg = format!("#{:06X}", dusk.palette.bg >> 8);
    assert_eq!(read_draft_row(shell.view(0), bg_slot).text, dusk_bg);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&LIGHT));
    wait_for_arrivals(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(1).background_color(), Some(Palette::LIGHT.bg));
    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#101418");
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], 0x1014_18FF);
    wait_for_arrivals(&mut shell);
    buffers.draw(&mut shell);
    assert_eq!(shell.view(1).background_color(), Some(Palette::GRAY.bg));
    let hues = find_picker_part(&shell, COLOR_FIELD_HUE).unwrap();
    shell.view_mut(0).show_keyboard_focus(hues);
    assert_eq!(press_control_key(&mut shell, NamedKey::PageUp), Some(true));
    buffers.draw(&mut shell);
    let bar = read_picker_color(&shell);
    assert!(bar != 0x1014_18FF && read_bar_and_page(&shell)[0] == bar);
    assert_eq!(
        read_draft_row(shell.view(0), bg_slot).text,
        format!("#{:06X}", bar >> 8)
    );

    let app_pane = shell.calculate_view_rects()[1];
    let app_center = [app_pane.min_x + app_pane.max_x, app_pane.min_y + app_pane.max_y].map(|sum| sum / 2);
    click_at(&mut shell, &mut buffers, app_center[0], app_center[1]);
    assert!(!shell.apply_escape());
    // The router of the keys gives Esc to the window first and to the focused field after it
    click_view_element(&mut shell, &mut buffers, bg_field);
    assert!(!shell.apply_escape());
    shell.apply_field_key(&Key::Named(NamedKey::Escape), false);
    assert!(shell.apply_escape());
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell), window);
    assert_eq!(read_pane(&shell).tabs, bar);

    click_view_element(&mut shell, &mut buffers, bg_field);
    replace_focused_text(&mut shell, "#12");
    open_through_bar(&mut shell, "about:settings");
    buffers.draw(&mut shell);
    assert!(!dir.path.join("settings.cfg").exists());
    click_view_element(&mut shell, &mut buffers, OPEN_THEME_EDITOR);
    buffers.draw(&mut shell);
    assert!(shell.tabs.len() == 2 && shell.view(0).is_themes_page());
    let row = read_draft_row(shell.view(0), bg_slot);
    assert_eq!(row.text, format!("#{:06X}", row.swatch >> 8));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::ToggleDraftOnWindow);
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

    click_draft_control(&mut shell, &mut buffers, SettingsAction::ToggleDraftOnWindow);
    shell.apply_settings_action(0, SettingsAction::SetTheme(LIGHT.id), 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], LIGHT.bar);
    assert_eq!(read_pane(&shell).tabs, bar);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::ToggleDraftOnWindow);
    shell.apply_settings_action(0, SettingsAction::ResetToDefaults, 1280, 800);
    buffers.draw(&mut shell);
    assert_eq!(read_bar_and_page(&shell)[0], window[0]);
    assert_eq!(read_pane(&shell).tabs, bar);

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
    let colors = SLATE.list_colors();
    let [bg_field, text_field] = ["bg", "text"].map(|key| {
        let slot = colors.iter().position(|&(slot, _)| slot == key).unwrap();
        read_draft_row(shell.view(0), slot).field
    });
    let type_into = |shell: &mut Shell, buffers: &mut FrameBuffers, field: u64, text: &str| {
        click_view_element(shell, buffers, field);
        replace_focused_text(shell, text);
        buffers.draw(shell);
    };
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
    for (name, line) in [
        ("Νύχτα", "theme.theme"),
        ("Νύχτα", "theme.theme"),
        ("Ήλιος", "theme-2.theme"),
    ] {
        type_into(&mut shell, &mut buffers, DRAFT_NAME, name);
        click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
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
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Night Sky 2");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    let (line, color) = read_draft_message(&shell);
    assert!(line == "Saved as night-sky-2.theme in the themes folder" && color != danger);
    let file = fs::read_to_string(&saved_path).unwrap();
    assert!(file.starts_with("name=Night Sky 2\nbg=#101820\n") && file.lines().count() == 1 + THEME_SLOTS);
    let saved = shell.settings.file_themes[0];
    assert_eq!((saved.id, saved.name), ("night-sky-2", "Night Sky 2"));
    assert_eq!([saved.palette.bg, saved.palette.text], [0x1018_20FF, 0xE0E8_F0FF]);
    click_draft_control(&mut shell, &mut buffers, SettingsAction::CopyDraft);
    assert_eq!(take_copied_text(), Some(file));
    assert_eq!(read_draft_message(&shell).0, "Copied the theme file text");

    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    click_draft_control(&mut shell, &mut buffers, SettingsAction::CopyDraft);
    let code = take_copied_text().unwrap();
    assert!(
        code.starts_with("const NIGHT_SKY_2: Palette = Palette {\n    bg: 0x1018_20FF,\n") && code.ends_with("\n};\n")
    );
    assert_eq!(code.lines().count(), PALETTE_SLOTS + 2);
    for (key, rgba) in saved.list_colors().into_iter().take(PALETTE_SLOTS) {
        let field = format!("\n    {key}: 0x{:04X}_{:04X},\n", rgba >> 16, rgba & 0xFFFF);
        assert!(code.contains(&field), "{key}");
    }
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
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
    let accent = shell.settings.theme().palette.accent;
    let card = read_theme_card(shell.view(0), &SETTINGS_CARDS, &GRAYS[gray], accent);
    assert_eq!((card.name.as_str(), card.has_ring), (GRAYS[amber].name, true));
    let dots = read_gray_dots(shell.view(0), &SETTINGS_CARDS, accent);
    assert_eq!([dots.ringed, dots.smaller], [vec![amber], vec![amber]]);
    let sets_gray = |element: &&UiElement| {
        find_settings_action(element.id, &shell.settings) == Some(SettingsAction::SetTheme(GRAYS[gray].id))
    };
    assert_eq!(shell.view(0).solver().elements().iter().filter(sets_gray).count(), 1);

    open_through_bar(&mut shell, "about:themes");
    buffers.draw(&mut shell);
    let read_start = |shell: &Shell, theme: &Theme| read_theme_card(shell.view(0), &DRAFT_STARTS, theme, accent);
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
// whole, a draft card in Settings, an x or a Save that leaves its draft behind or moves the editor from another
// theme, and a failed write that takes the draft from the editor, blocks Save or keeps its line past the next write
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
    let [bg_slot, text_slot] = ["bg", "text"].map(|key| {
        let colors = SLATE.list_colors();
        colors.iter().position(|&(slot, _)| slot == key).unwrap()
    });
    let type_into = |shell: &mut Shell, buffers: &mut FrameBuffers, field: u64, text: &str| {
        click_view_element(shell, buffers, field);
        replace_focused_text(shell, text);
        buffers.draw(shell);
    };
    let type_bg = |shell: &mut Shell, buffers: &mut FrameBuffers, text: &str| {
        let field = read_draft_row(shell.view(0), bg_slot).field;
        type_into(shell, buffers, field, text);
    };
    let read_color = |shell: &Shell, slot: usize| read_draft_row(shell.view(0), slot).text;
    let read_name = |shell: &Shell| {
        let page = shell.view(0);
        page.solver()
            .element_text(find_view_element(page, DRAFT_NAME))
            .to_owned()
    };
    let has_start_ring =
        |shell: &Shell, theme: &Theme| read_theme_card(shell.view(0), &DRAFT_STARTS, theme, accent).has_ring;
    let format_bg = |theme: &Theme| format!("#{:06X}", theme.palette.bg >> 8);

    type_bg(&mut shell, &mut buffers, "#101820");
    assert!(fs::read_to_string(&slate_file).unwrap().contains("\nbg=#101820\n"));
    let card = read_draft_card(&shell, SLATE.id, accent).unwrap();
    assert_eq!((card.name.as_str(), card.has_ring), ("Slate \u{b7} Draft *", true));
    assert!(!has_start_ring(&shell, &SLATE));

    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&SLATE));
    assert_eq!(read_color(&shell, bg_slot), format_bg(&SLATE));
    assert!(has_start_ring(&shell, &SLATE) && !read_draft_card(&shell, SLATE.id, accent).unwrap().has_ring);
    // The editor shows Slate itself, so its mode, its name and its Save leave the draft of Slate as it is
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Kept");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    assert!(dir.path.join(THEMES_DIR_NAME).join("kept.theme").exists());
    assert!(
        fs::read_to_string(&slate_file)
            .unwrap()
            .starts_with("name=My theme\nbg=#101820\n")
    );
    click_draft_control(&mut shell, &mut buffers, SettingsAction::OpenDraft(SLATE.id));
    assert_eq!(read_color(&shell, bg_slot), "#101820");
    assert!(!has_start_ring(&shell, &SLATE) && read_draft_card(&shell, SLATE.id, accent).unwrap().has_ring);

    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&LIGHT));
    let square = find_picker_part(&shell, COLOR_FIELD_SQUARE).unwrap();
    bring_view_element_into_view(&mut shell, &mut buffers, square, [1280, 800]);
    move_into_part(&mut shell, square, [300, 300]);
    buffers.draw(&mut shell);
    press_left(&mut shell);
    buffers.draw(&mut shell);
    move_into_part(&mut shell, square, [600, 500]);
    buffers.draw(&mut shell);
    assert!(read_draft_card(&shell, LIGHT.id, accent).is_none() && !light_file.exists());
    release_left(&mut shell);
    buffers.draw(&mut shell);
    assert!(read_draft_card(&shell, LIGHT.id, accent).unwrap().has_ring && light_file.exists());
    assert!(!read_draft_card(&shell, SLATE.id, accent).unwrap().has_ring);
    type_bg(&mut shell, &mut buffers, &format_bg(&LIGHT));
    assert!(read_draft_card(&shell, LIGHT.id, accent).is_none() && !light_file.exists());
    type_bg(&mut shell, &mut buffers, "#F0F0F0");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SetDraftForNak(false));
    type_into(&mut shell, &mut buffers, DRAFT_NAME, "Paper");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::StartDraft(&SLATE));
    assert_eq!(read_name(&shell), "My theme");
    // A draft file that a person cut short still comes back, with the colors of its theme where it has none
    fs::write(drafts_dir.join("mocha.theme"), "bg=#202020\ntext=no color\n").unwrap();

    let mut next_run = open_settings(&dir);
    buffers.draw(&mut next_run);
    assert!(!has_view_element(next_run.view(0), item_id(DRAFT_CARD_ID_NAME, 0)));
    open_through_bar(&mut next_run, "about:themes");
    buffers.draw(&mut next_run);
    for id in [SLATE.id, LIGHT.id, "mocha"] {
        assert!(read_draft_card(&next_run, id, accent).is_some(), "{id}");
    }
    assert_eq!(read_color(&next_run, bg_slot), "#101820");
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
    assert!(read_draft_card(&next_run, LIGHT.id, accent).is_none() && !light_file.exists());
    assert_eq!(read_bg_and_text(&next_run), ["#202020".to_owned(), mocha_text]);
    assert!(read_draft_card(&next_run, "mocha", accent).unwrap().has_ring);

    click_draft_control(&mut next_run, &mut buffers, SettingsAction::DeleteDraft("mocha"));
    assert!(read_draft_card(&next_run, "mocha", accent).is_none() && !drafts_dir.join("mocha.theme").exists());
    assert_eq!(read_color(&next_run, bg_slot), format_bg(mocha));
    assert!(has_start_ring(&next_run, mocha));

    click_draft_control(&mut next_run, &mut buffers, SettingsAction::OpenDraft(SLATE.id));
    click_draft_control(&mut next_run, &mut buffers, SettingsAction::SaveDraft);
    assert!(read_draft_card(&next_run, SLATE.id, accent).is_none() && !slate_file.exists());
    assert_eq!(next_run.settings.draft_start_id(), "my-theme");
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
    assert!(read_draft_card(&shell, SLATE.id, accent).unwrap().has_ring);
    assert_eq!(read_color(&shell, bg_slot), "#101820");
    click_draft_control(&mut shell, &mut buffers, SettingsAction::SaveDraft);
    assert!(blocked.path.join(THEMES_DIR_NAME).join("my-theme.theme").exists());
    type_bg(&mut shell, &mut buffers, "#102030");
    assert!(read_draft_message(&shell).0.starts_with("Draft not saved: "));
    fs::remove_file(&blocker).unwrap();
    type_bg(&mut shell, &mut buffers, "#203040");
    assert!(read_draft_message(&shell).0.is_empty() && blocker.join("my-theme.theme").exists());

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
    assert!(read_draft_card(&shell, SLATE.id, accent).unwrap().has_ring);
    assert_eq!(read_color(&shell, bg_slot), "#303030");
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

#[rustfmt::skip]
struct DraftRow {
    border       : u32,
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

fn read_app_ring(shell: &Shell) -> Vec<u32> {
    let button = find_view_element(shell.view(1), id("plus"));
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

// The card of `theme` on the page with the id names `ids`, where `accent` is the color of the ring
fn read_theme_card(view: &View, ids: &ThemeCardIds, theme: &Theme, accent: u32) -> ThemeCard {
    let place = THEMES.iter().position(|card| card.id == theme.id);
    read_card(
        view,
        item_id(ids.card, place.expect("the theme has a card") as u32),
        accent,
    )
}

// The card of the stored draft that started from the theme `start_id`
fn read_draft_card(shell: &Shell, start_id: &str, accent: u32) -> Option<ThemeCard> {
    let drafts = shell.settings.stored_drafts.iter();
    let place = { drafts }.position(|stored| stored.start_id == start_id)?;
    Some(read_card(
        shell.view(0),
        item_id(DRAFT_CARD_ID_NAME, place as u32),
        accent,
    ))
}

fn read_card(view: &View, id: u64, accent: u32) -> ThemeCard {
    let solver = view.solver();
    let card = find_view_element(view, id);
    let texts = (card + 1..solver.elements().len()).map(|index| solver.element_text(index));
    ThemeCard {
        name: { texts }.find(|text| !text.is_empty()).unwrap_or_default().to_owned(),
        has_ring: solver.elements()[card].border_color == accent,
    }
}

fn read_gray_dots(view: &View, ids: &ThemeCardIds, accent: u32) -> GrayDots {
    let solver = view.solver();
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
