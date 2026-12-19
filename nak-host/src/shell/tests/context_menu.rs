use super::*;

const TITLE: u64 = id("title");
const ROW_FIELD: u64 = id("row_field");
const WATCHED: u64 = id("watched");
const HOLDER: u64 = id("holder");
const APP_MENU: u64 = id("menu");
const ITEM: u64 = id("item");
const RICH_PART: u64 = id("rich_part");
const MENU_LINK: u64 = id("menu_link");
const PASSWORD_FIELD: u64 = id("password_field");
const READ_ONLY_FIELD: u64 = id("read_only_field");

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

// Catches an undeclared field of a declared row or a press with Shift that gives the menu of the app, a menu of nak that
// leaves the pressed field without the focus, and a menu of the app left open under the menu of nak.
#[test]
fn an_undeclared_field_or_shift_gives_the_menu_of_nak_and_shift_closes_the_menu_of_the_app() {
    let (mut shell, mut buffers, _files) = open_fixture("nak_menu_rule");
    press_right_on(&mut shell, &mut buffers, ROW_FIELD);
    assert!(is_page_menu_open(&shell) && (shell.view(0).input.field_edit.as_ref()).is_some_and(|f| f.id == ROW_FIELD));
    shell.close_popover();
    press_right_on(&mut shell, &mut buffers, WATCHED);
    assert!(!is_page_menu_open(&shell) && has_view_element(shell.view(0), APP_MENU));
    shell.record_modifiers(ModifiersState::SHIFT);
    press_right_on(&mut shell, &mut buffers, WATCHED);
    assert!(is_page_menu_open(&shell) && !has_view_element(shell.view(0), APP_MENU));
}

// Catches a bulk close that closes the pressed tab or a tab on its other side.
#[test]
fn a_bulk_close_keeps_the_pressed_tab() {
    let (mut shell, _buffers, _files) = open_fixture("nak_menu_tabs");
    for _ in 0..4 {
        shell.apply_shell_action(NEW_TAB, 1280, 800);
    }
    let serials: Vec<u32> = shell.tabs.iter().map(|tab| tab.serial).collect();
    for (pressed, item, kept) in [
        (2, ITEM_CLOSE_RIGHT, 0..3),
        (1, ITEM_CLOSE_LEFT, 1..3),
        (1, ITEM_CLOSE_OTHERS, 2..3),
    ] {
        shell.open_tab_menu(pressed);
        shell.apply_shell_action(item, 1280, 800);
        assert_eq!(
            shell.tabs.iter().map(|tab| tab.serial).collect::<Vec<_>>(),
            serials[kept]
        );
    }
}

// Catches Ctrl+T that opens the new tab at the end of the strip.
#[test]
fn ctrl_t_opens_the_new_tab_beside_the_active_one() {
    let (mut shell, _buffers, _files) = open_fixture("nak_menu_ctrl_t");
    shell.apply_shell_action(NEW_TAB, 1280, 800);
    let last = shell.tabs[1].serial;
    shell.select_tab(0);
    let new_tab = shell.find_action_id(ShellAction::NewTab).unwrap();
    shell.apply_shell_action(new_tab, 1280, 800);
    assert_eq!((shell.active, shell.tabs.len(), shell.tabs[2].serial), (1, 3, last));
}

// Catches a Cut or Copy offered in a password field, a Cut or Paste offered in a read only field, and a cut of a read
// only field that writes the clipboard.
#[test]
fn password_and_read_only_fields_disable_the_items_that_reveal_or_change_their_text() {
    let (mut shell, mut buffers, _files) = open_fixture("nak_menu_fields");
    write_clipboard("Clip");
    for (field, disabled) in [(PASSWORD_FIELD, ["Cut", "Copy"]), (READ_ONLY_FIELD, ["Cut", "Paste"])] {
        press_right_on(&mut shell, &mut buffers, field);
        shell.apply_shell_action(ITEM_SELECT_ALL, 1280, 800);
        press_right_on(&mut shell, &mut buffers, field);
        let Some(ShellPopover::Context(menu)) = &shell.open_popover else {
            panic!("no menu of nak on the field");
        };
        let find_id = |label| {
            menu.items
                .iter()
                .find(|entry| entry.label == label)
                .map(|entry| entry.id)
        };
        assert!(disabled.iter().all(|&label| find_id(label) == Some(DISABLED_ID)));
        let focused = shell
            .view(0)
            .input
            .field_edit
            .as_ref()
            .map(|f| f.edit.to_focused_field(f.id));
        assert!(focused.is_some_and(|focused| focused.id == field && focused.caret != focused.anchor));
    }
    take_copied_text();
    shell.edit_focused_text(cut_selection);
    assert_eq!(take_copied_text(), None);
}

// Catches an item of the address bar menu that runs after the press on it ended the address edit, and a right press that
// starts the edit with only a part of the address selected.
#[test]
fn the_items_of_the_address_bar_menu_act_on_the_bar_in_its_edit() {
    let (mut shell, mut buffers, _files) = open_fixture("nak_menu_address");
    shell.settings.values.always_shows_address_bar = true;
    draw_twice(&mut shell, &mut buffers);
    let address = shell.view(0).format_address().into_owned();
    let bar = find_shell_rect(&shell, item_id(ADDRESS_ID_NAME, 0)).unwrap();
    for item in [ITEM_COPY, ITEM_PASTE, ITEM_SELECT_ALL] {
        shell.apply_pointer_move(PhysicalPosition::new(
            f64::from(bar.x + bar.w / 2),
            f64::from(bar.y + bar.h / 2),
        ));
        shell.apply_mouse_button(MouseButton::Right, true, Instant::now(), 1280, 800);
        pick_item(&mut shell, &mut buffers, item);
        if item == ITEM_COPY {
            assert_eq!(take_copied_text().as_ref(), Some(&address));
            write_clipboard("Pasted");
        }
    }
    assert_eq!(shell.address_edit().and_then(TextEdit::selected_text), Some("Pasted"));
}

// Catches a Paste of the menu of nak that leaves the field of the app without the text.
#[test]
fn paste_in_the_menu_of_nak_reaches_the_field_of_the_app() {
    let (mut shell, mut buffers, _files) = open_fixture("nak_menu_paste");
    write_clipboard("Pasted");
    press_right_on(&mut shell, &mut buffers, ROW_FIELD);
    pick_item(&mut shell, &mut buffers, ITEM_PASTE);
    draw_twice(&mut shell, &mut buffers);
    let solver = shell.view(0).solver();
    assert_eq!(solver.field_text(&solver.find_text_input(ROW_FIELD).unwrap()), "Pasted");
}

// Catches Copy link that copies the relative target of the link, and Open in new view that opens no second View.
#[test]
fn copy_link_copies_the_whole_address_and_open_in_new_view_opens_a_second_view() {
    let files = GuestFiles::write("nak_menu_link", 1);
    let mut shell = open_link_guest(&files, 0, &[]);
    let mut buffers = FrameBuffers::new();
    buffers.draw(&mut shell);
    let GuestAddress::File { path, .. } = shell.view(0).guest().unwrap().address().clone() else {
        panic!("the guest is a local file");
    };
    for item in [ITEM_COPY_LINK, ITEM_OPEN_LINK_VIEW] {
        press_link_element(&mut shell, &mut buffers, HOST_LINK, MouseButton::Right);
        pick_item(&mut shell, &mut buffers, item);
    }
    assert_eq!(take_copied_text(), Some(format!("{}{LINK_TARGET}", path.display())));
    assert_eq!(shell.tab().views.len(), 2);
}

fn pick_item(shell: &mut Shell, buffers: &mut FrameBuffers, item: u64) {
    shell.apply_mouse_button(MouseButton::Right, false, Instant::now(), 1280, 800);
    buffers.draw(shell);
    let rect = find_shell_rect(shell, item).unwrap();
    click_at(shell, buffers, rect.x + rect.w / 2, rect.y + rect.h / 2);
}

fn is_page_menu_open(shell: &Shell) -> bool {
    matches!(&shell.open_popover, Some(ShellPopover::Context(menu)) if matches!(menu.place, MenuPlace::Page { .. }))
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
