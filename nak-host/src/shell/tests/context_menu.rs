use super::*;

const TITLE: u64 = id("title");
const ROW_FIELD: u64 = id("row_field");
const WATCHED: u64 = id("watched");
const HOLDER: u64 = id("holder");
const APP_MENU: u64 = id("menu");
const ITEM: u64 = id("item");
const RICH_PART: u64 = id("rich_part");
const MENU_LINK: u64 = id("menu_link");

// Catches a right press that opens no menu for the declared row around the pointer or for an app that holds its first
// frame, and an item click that the app reads with its menu still open.
#[test]
fn a_right_press_opens_the_menu_of_the_app_and_its_item_runs_with_the_menu_closed() {
    let (mut shell, mut buffers, _files) = open_fixture("context_menu_open");
    for owner in [WATCHED, HOLDER] {
        press_right_on(&mut shell, &mut buffers, owner);
        click_on(&mut shell, &mut buffers, ITEM);
        draw_twice(&mut shell, &mut buffers);
        assert!(has_view_text(shell.view(0), "Item pressed with its menu closed"));
    }
}

// Catches a closing that leaves the menu of the app on screen, as a loss of focus that does not run the app, a press on a
// part of an item, on a link in an item or in another pane, or a failed reload that leaves the menu painted.
#[test]
fn esc_a_press_outside_or_in_another_pane_a_loss_of_focus_an_item_part_and_a_failed_reload_take_the_menu_away() {
    let (mut shell, mut buffers, files) = open_fixture("context_menu_closings");
    shell.apply_shell_action(NEW_VIEW, 1280, 800);
    shell.close_address_edit();
    let pane = shell.calculate_view_rects()[1];
    for closing in ["esc", "outside", "focus", "part", "pane", "link", "reload"] {
        press_right_on(&mut shell, &mut buffers, WATCHED);
        match closing {
            "esc" => _ = shell.dismiss_innermost_layer(),
            "outside" => click_on(&mut shell, &mut buffers, TITLE),
            "focus" => _ = shell.apply_focus_loss(),
            "part" => click_on(&mut shell, &mut buffers, RICH_PART),
            "pane" => click_at(&mut shell, &mut buffers, pane.min_x + 8, pane.min_y + 8),
            "link" => {
                let [x, y] = find_center(shell.view(0), MENU_LINK);
                move_pointer(&mut shell, &mut buffers, x, y);
                press_left(&mut shell);
            }
            _ => {
                fs::write(&files.paths[0], b"not a guest").unwrap();
                shell.apply_shell_action(item_id(BAR_RELOAD_ID_NAME, 0), 1280, 800);
            }
        }
        draw_twice(&mut shell, &mut buffers);
        let view = shell.view(0);
        let is_hidden = closing == "reload" && view.solver().node_clip(find_view_element(view, APP_MENU)).is_empty();
        assert!(is_hidden || !has_view_element(view, APP_MENU), "{closing}");
    }
}

// Catches a left press on a field of the row that the open menu of the row swallows.
#[test]
fn a_left_press_in_the_row_reaches_its_field_while_the_menu_of_the_row_is_open() {
    let (mut shell, mut buffers, _files) = open_fixture("context_menu_field");
    press_right_on(&mut shell, &mut buffers, WATCHED);
    click_on(&mut shell, &mut buffers, ROW_FIELD);
    assert!(
        shell
            .view(0)
            .input
            .field_edit
            .as_ref()
            .is_some_and(|field| field.id == ROW_FIELD)
    );
}

// Catches the Menu key that opens no menu for the focused button.
#[test]
fn the_menu_key_opens_the_menu_of_the_focused_button() {
    let (mut shell, mut buffers, _files) = open_fixture("context_menu_key");
    shell.apply_context_menu_key(&Key::Named(NamedKey::ContextMenu), false);
    draw_twice(&mut shell, &mut buffers);
    assert!(has_view_element(shell.view(0), APP_MENU));
}

fn open_fixture(test_name: &str) -> (Shell, FrameBuffers, GuestFiles) {
    let files = GuestFiles::write(test_name, 1);
    let mut shell = open_workspace_guest(&files, "context_menu");
    let mut buffers = FrameBuffers::new();
    draw_twice(&mut shell, &mut buffers);
    (shell, buffers, files)
}

fn draw_twice(shell: &mut Shell, buffers: &mut FrameBuffers) {
    buffers.draw(shell);
    buffers.draw(shell);
}

fn press_right_on(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64) {
    let [x, y] = find_center(shell.view(0), id);
    move_pointer(shell, buffers, x, y);
    shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
    shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
    draw_twice(shell, buffers);
}

fn click_on(shell: &mut Shell, buffers: &mut FrameBuffers, id: u64) {
    let [x, y] = find_center(shell.view(0), id);
    click_at(shell, buffers, x, y);
}

fn find_center(view: &View, id: u64) -> [i32; 2] {
    let rect = view.solver().node_rect(find_view_element(view, id));
    [rect.x + rect.w / 2, rect.y + rect.h / 2]
}
