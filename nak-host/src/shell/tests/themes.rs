use super::documents::{wait_for_text, wait_until};
use super::*;
use crate::shell::ui::{ADDRESS_ID_NAME, BAR};
use crate::theme::{LIGHT, SLATE};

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

    let values = &shell.settings.values;
    let light_card = (shell.view(0).solver().elements().iter())
        .find(|card| find_settings_action(card.id, values) == Some(SettingsAction::SetTheme(LIGHT.id)))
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

// The Settings page in a Shell that reads its settings from `dir`, as a run of nak on that data folder
fn open_settings(dir: &TempDir) -> Shell {
    let mut shell = Shell::new(View::from_page(HostPage::Settings));
    shell.set_settings(read_temp_settings(dir, Settings::default()));
    shell.render_opening_frame(1280, 800);
    shell
}

fn read_bar_and_page(shell: &Shell) -> [u32; 2] {
    let bar = find_shell_index(shell, BAR).expect("the window has its bar");
    [
        shell.shell_solver.elements()[bar].bg_color,
        shell.view(0).background_color().unwrap(),
    ]
}
