use std::iter;

use super::*;
use nak_abi::element::{A11Y_SELECTED, ROLE_BANNER, ROLE_LISTBOX, ROLE_MENU, ROLE_MENU_ITEM, ROLE_OPTION};
use nak_ui::{child_id, option_id, select_list_id};

const VIEW_W: i32 = 800;
const VIEW_H: i32 = 1000;
const CONTROL_ID_NAME: &str = "control";
const CONTROL_IDS: [u64; 4] = [
    item_id(CONTROL_ID_NAME, 0),
    item_id(CONTROL_ID_NAME, 1),
    DISABLED_ID,
    DISABLED_ID,
];
const CONTROL_STATES: [bool; 4] = [false, true, false, true];
const LABEL: &str = "Accept the terms";
const BODY: &str = "Body";
const SAVE_LABEL: &str = "Save changes";
const OPTIONS: [&str; 3] = ["Small", "Medium", "Large"];
const SELECT_ID_NAME: &str = "select";
const ACTION_ID_NAME: &str = "action";
const MENU_ITEM_ID_NAME: &str = "menu_item";
const OPEN_BUTTON: u64 = id("open_button");
const MENU: u64 = id("menu");
const CONTEXT_MENU: u64 = id("context_menu");
const PAGE_BUTTON: u64 = id("page_button");
const DIALOG_BACKDROP: u64 = id("dialog_backdrop");
const CLOSE_BUTTON: u64 = id("close_button");
const GRIP: u64 = id("grip");
const OFF_GRIP: [i32; 2] = [50, 50];
const MENU_ITEMS: [u64; 3] = [
    item_id(MENU_ITEM_ID_NAME, 0),
    item_id(MENU_ITEM_ID_NAME, 1),
    DISABLED_ID,
];

fn capture_and_solve(write: impl FnOnce(&mut Ui<&mut LayoutSolver>)) -> LayoutSolver {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, write);
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H), 0);
    solver
}

fn find_hot_id_at_center(solver: &LayoutSolver, index: usize) -> u64 {
    let [pointer_x, pointer_y] = calculate_center(solver, index);
    solver.find_hot_id(pointer_x, pointer_y)
}

fn collect_with_role(solver: &LayoutSolver, role: u8) -> Vec<usize> {
    let elements = solver.elements();
    (0..elements.len())
        .filter(|&index| elements[index].role == role)
        .collect()
}

fn collect_with_text(solver: &LayoutSolver, text: &str) -> Vec<usize> {
    (0..solver.elements().len())
        .filter(|&index| solver.element_text(index) == text)
        .collect()
}

fn find_child_with_text(solver: &LayoutSolver, parent: usize, text: &str) -> usize {
    let elements = solver.elements();
    collect_with_text(solver, text)
        .into_iter()
        .find(|&index| elements[index].parent_index as usize == parent)
        .unwrap_or_else(|| panic!("element {parent} holds a child with the text {text:?}"))
}

fn has_flag(solver: &LayoutSolver, index: usize, flag: u16) -> bool {
    (solver.elements()[index].a11y_flags & flag) != 0
}

fn assert_switch_rows(solver: &LayoutSolver, role: u8) {
    let rows = collect_with_role(solver, role);
    assert_eq!(rows.len(), CONTROL_IDS.len());
    for ((row, id), on) in rows.into_iter().zip(CONTROL_IDS).zip(CONTROL_STATES) {
        assert_eq!(solver.elements()[row].id, id);
        assert_eq!(has_flag(solver, row, A11Y_TOGGLED), on, "row {row}");
        find_child_with_text(solver, row, LABEL);
        assert_every_part_answers_with(solver, row, id);
    }
}

fn assert_every_part_answers_with(solver: &LayoutSolver, control: usize, id: u64) {
    for index in iter::once(control).chain(collect_subtree(solver, control)) {
        assert_eq!(
            find_hot_id_at_center(solver, index),
            id,
            "element {index} of control {control}"
        );
    }
}

fn assert_menu_items(solver: &LayoutSolver) {
    let items = collect_with_role(solver, ROLE_MENU_ITEM);
    let ids: Vec<u64> = items.iter().map(|&index| solver.elements()[index].id).collect();
    assert_eq!(ids, MENU_ITEMS);
    let hot_ids: Vec<u64> = items
        .iter()
        .map(|&index| find_hot_id_at_center(solver, index))
        .collect();
    assert_eq!(hot_ids, MENU_ITEMS);
}

fn capture_context_menu(x: i32, y: i32) -> LayoutSolver {
    let mut solver = LayoutSolver::new();
    capture_host_frame(&mut solver, |ui| {
        let page = ui.style_page();
        ui.container(page, |ui| {
            ui.context_menu(CONTEXT_MENU, |ui| {
                ui.menu_item(MENU_ITEMS[0], "Copy");
                ui.menu_item(MENU_ITEMS[1], "Paste");
                ui.menu_item(MENU_ITEMS[2], "Delete");
            });
        });
    });
    solver.set_context_menu_point(Some([x, y]));
    solve_view(&mut solver, ClipRect::from_viewport(0, 0, VIEW_W, VIEW_H), 0);
    let element = solver.elements()[find_element(&solver, CONTEXT_MENU)];
    assert_eq!(element.role, ROLE_MENU);
    assert!(is_top_layer(element.layout_flags));
    solver
}

// The colors of the lines of a handle without a grip, the elements after its strip, with the pointer on the strip or
// off it and `pressed_id` pressed on the guest and the Host, a line left out of the primitives counted as transparent
fn collect_line_colors(write: fn(&mut Ui<&mut LayoutSolver>), on_strip: bool, pressed_id: u64) -> Vec<u32> {
    let mut solver = LayoutSolver::new();
    let frame = FrameContext {
        pressed_id,
        ..FrameContext::default()
    };
    write(&mut Ui::new(&mut solver, &frame));
    solve_painted(&mut solver, NO_POINTER, 0);
    let strip = find_element(&solver, GRIP);
    let pointer = if on_strip {
        calculate_center(&solver, strip)
    } else {
        OFF_GRIP
    };
    let prims = solve_painted(&mut solver, pointer, pressed_id);
    (strip + 1..solver.elements().len())
        .map(|index| {
            let rect = solver.node_rect(index);
            prims
                .iter()
                .find(|prim| {
                    prim.kind_and_offset >> 24 == PRIM_KIND_BOX
                        && prim.pos == [rect.x as f32, rect.y as f32]
                        && prim.size == [rect.w as f32, rect.h as f32]
                })
                .map_or(0, |prim| prim.bg_color)
        })
        .collect()
}

#[test]
fn a_checkbox_carries_its_role_and_state_and_takes_the_pointer_on_its_box_and_its_label() {
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().gap(8), |ui| {
            for (id, on) in CONTROL_IDS.into_iter().zip(CONTROL_STATES) {
                ui.checkbox(id, LABEL, on);
            }
        });
    });
    assert_switch_rows(&solver, ROLE_CHECKBOX);
}

#[test]
fn a_toggle_carries_its_role_and_state_and_takes_the_pointer_on_its_switch_and_its_label() {
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().gap(8), |ui| {
            for (id, on) in CONTROL_IDS.into_iter().zip(CONTROL_STATES) {
                ui.toggle(id, LABEL, on);
            }
        });
    });
    assert_switch_rows(&solver, ROLE_SWITCH);
}

#[test]
fn a_radio_carries_its_state_and_takes_the_pointer_on_its_circle_and_its_label() {
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().gap(8), |ui| {
            for (ids, states) in CONTROL_IDS.chunks(2).zip(CONTROL_STATES.chunks(2)) {
                ui.container(Style::new().col().radio_group(), |ui| {
                    for (&id, &on) in ids.iter().zip(states) {
                        ui.radio(id, LABEL, on);
                    }
                });
            }
        });
    });
    assert_eq!(collect_with_role(&solver, ROLE_RADIO_GROUP).len(), 2);
    assert_switch_rows(&solver, ROLE_RADIO);
}

#[test]
fn a_choice_carries_its_role_and_state_and_takes_the_pointer_enabled_and_disabled() {
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().gap(8), |ui| {
            for (ids, states) in CONTROL_IDS.chunks(2).zip(CONTROL_STATES.chunks(2)) {
                let group = ui.style_choice_group().row();
                ui.container(group, |ui| {
                    for (&id, &selected) in ids.iter().zip(states) {
                        ui.choice(id, LABEL, selected);
                    }
                });
            }
        });
    });
    let choices = collect_with_role(&solver, ROLE_RADIO);
    assert_eq!(choices, collect_with_text(&solver, LABEL));
    for ((choice, id), selected) in choices.into_iter().zip(CONTROL_IDS).zip(CONTROL_STATES) {
        assert_eq!(solver.elements()[choice].id, id);
        assert_eq!(has_flag(&solver, choice, A11Y_TOGGLED), selected, "choice {choice}");
        assert_eq!(find_hot_id_at_center(&solver, choice), id, "choice {choice}");
    }
}

#[test]
fn a_button_with_state_takes_the_pointer_while_ready_and_answers_disabled_while_busy_and_after_success() {
    let states = [ButtonState::Ready, ButtonState::Busy, ButtonState::Success];
    let variants = [Variant::Primary, Variant::Secondary, Variant::Ghost];
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().gap(8), |ui| {
            for variant in variants {
                for state in states {
                    ui.button_with_state(CARD_BUTTON, SAVE_LABEL, variant, state);
                }
            }
        });
    });
    let buttons = collect_with_role(&solver, ROLE_BUTTON);
    assert_eq!(buttons.len(), variants.len() * states.len());
    for (button, state) in buttons.into_iter().zip(states.into_iter().cycle()) {
        let is_ready = state == ButtonState::Ready;
        let id = if is_ready { CARD_BUTTON } else { DISABLED_ID };
        assert_eq!(solver.elements()[button].id, id);
        assert_eq!(has_flag(&solver, button, A11Y_BUSY), state == ButtonState::Busy);
        if !is_ready {
            find_child_with_text(&solver, button, SAVE_LABEL);
        }
        assert_every_part_answers_with(&solver, button, id);
    }
}

#[test]
fn a_disclosure_header_takes_the_pointer_on_its_chevron_and_its_label_and_its_body_does_not() {
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().w(400).gap(8), |ui| {
            for (id, expanded) in CONTROL_IDS.into_iter().zip(CONTROL_STATES) {
                ui.disclosure(id, LABEL, expanded, |ui| ui.text(Style::new(), BODY));
            }
        });
    });
    let headers = collect_with_role(&solver, ROLE_BUTTON);
    assert_eq!(headers.len(), CONTROL_IDS.len());
    for ((header, id), expanded) in headers.into_iter().zip(CONTROL_IDS).zip(CONTROL_STATES) {
        assert_eq!(solver.elements()[header].id, id);
        assert_eq!(has_flag(&solver, header, A11Y_EXPANDED), expanded, "header {header}");
        find_child_with_text(&solver, header, LABEL);
        assert_every_part_answers_with(&solver, header, id);
    }
    let bodies = collect_with_text(&solver, BODY);
    assert_eq!(bodies.len(), 2);
    for body in bodies {
        assert_eq!(find_hot_id_at_center(&solver, body), 0);
    }
}

#[test]
fn a_banner_of_each_tone_takes_the_pointer_and_its_action_button_keeps_its_id() {
    let tones = [Tone::Neutral, Tone::Info, Tone::Success, Tone::Warning, Tone::Danger];
    let action = |index: usize| item_id(ACTION_ID_NAME, index as u32);
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().w(600).gap(8), |ui| {
            for (index, tone) in tones.into_iter().enumerate() {
                ui.banner(tone, LABEL, |ui| ui.button(action(index), "Undo", Variant::Ghost));
            }
        });
    });
    let banners = collect_with_role(&solver, ROLE_BANNER);
    assert_eq!(banners.len(), tones.len());
    for (index, (banner, tone)) in banners.into_iter().zip(tones).enumerate() {
        let message = find_child_with_text(&solver, banner, LABEL);
        let has_icon = matches!(tone, Tone::Warning | Tone::Danger);
        assert_eq!(message == banner + 2, has_icon, "banner {index}");
        let [pointer_x, pointer_y] = calculate_center(&solver, message);
        assert_eq!(
            solver.find_hot_index(pointer_x, pointer_y),
            Some(banner),
            "banner {index}"
        );
        assert_ne!(solver.elements()[banner].id, 0);
        let button = find_element(&solver, action(index));
        assert_eq!(solver.elements()[button].parent_index as usize, banner);
        assert_eq!(find_hot_id_at_center(&solver, button), action(index));
    }
}

#[test]
fn a_select_opens_its_options_in_the_top_layer_and_a_disabled_select_stays_closed() {
    let [closed, open] = [0, 1].map(|index| item_id(SELECT_ID_NAME, index));
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().row().gap(16), |ui| {
            ui.select(closed, &OPTIONS, 1, false);
            ui.select(open, &OPTIONS, 1, true);
            ui.select(DISABLED_ID, &OPTIONS, 1, true);
        });
    });
    let triggers = collect_with_role(&solver, ROLE_BUTTON);
    let ids = [closed, open, DISABLED_ID];
    assert_eq!(triggers.len(), ids.len());
    for (trigger, id) in triggers.iter().copied().zip(ids) {
        assert_eq!(solver.elements()[trigger].id, id);
        assert_eq!(
            has_flag(&solver, trigger, A11Y_EXPANDED),
            id == open,
            "select {trigger}"
        );
        let elements = solver.elements();
        let shows_choice = collect_with_text(&solver, OPTIONS[1]).into_iter().any(|index| {
            let parent = elements[index].parent_index as usize;
            elements[parent].parent_index as usize == trigger && (elements[index].text_color & 0xFF) != 0
        });
        assert!(shows_choice, "select {trigger} shows its choice");
        let parts: Vec<usize> = (0..elements.len())
            .filter(|&index| {
                elements[index].parent_index as usize == trigger && !is_top_layer(elements[index].layout_flags)
            })
            .collect();
        assert_eq!(parts.len(), 2, "the label and the chevron of select {trigger}");
        for index in iter::once(trigger).chain(parts) {
            assert_eq!(
                find_hot_id_at_center(&solver, index),
                id,
                "element {index} of select {trigger}"
            );
        }
    }
    let list = find_element(&solver, select_list_id(open));
    assert_eq!(collect_with_role(&solver, ROLE_LISTBOX), [list]);
    assert!(is_top_layer(solver.elements()[list].layout_flags));
    let [trigger_rect, list_rect] = [triggers[1], list].map(|index| solver.node_rect(index));
    assert!(list_rect.y >= trigger_rect.y + trigger_rect.h);
    assert_eq!([list_rect.x, list_rect.w], [trigger_rect.x, trigger_rect.w]);
    let options = collect_with_role(&solver, ROLE_OPTION);
    assert_eq!(options.len(), OPTIONS.len());
    for (index, option) in options.into_iter().enumerate() {
        let option_id = option_id(open, index as u32);
        assert_eq!(solver.elements()[option].id, option_id);
        assert_eq!(solver.elements()[option].parent_index as usize, list);
        assert_eq!(has_flag(&solver, option, A11Y_SELECTED), index == 1, "option {index}");
        assert_eq!(find_hot_id_at_center(&solver, option), option_id);
    }
}

#[test]
fn a_dropdown_opens_under_its_button_in_the_top_layer_and_each_item_takes_the_pointer() {
    let solver = capture_and_solve(|ui| {
        ui.container(Style::new().col().w(400).pad(20), |ui| {
            ui.button(OPEN_BUTTON, "Menu", Variant::Ghost);
            ui.dropdown(MENU, |ui| {
                ui.menu_item(MENU_ITEMS[0], "Open");
                ui.menu_item(MENU_ITEMS[1], "Save");
                ui.menu_item(MENU_ITEMS[2], "Delete");
            });
        });
    });
    let [button, menu] = [OPEN_BUTTON, MENU].map(|id| find_element(&solver, id));
    let element = solver.elements()[menu];
    assert_eq!(element.role, ROLE_MENU);
    assert!(is_top_layer(element.layout_flags));
    assert_eq!(element.parent_index as usize, button);
    let [button_rect, menu_rect] = [button, menu].map(|index| solver.node_rect(index));
    assert_eq!(menu_rect.x, button_rect.x);
    assert!(menu_rect.y >= button_rect.y + button_rect.h);
    assert_eq!(find_hot_id_at_center(&solver, button), OPEN_BUTTON);
    assert_menu_items(&solver);
}

#[test]
fn a_context_menu_opens_at_its_point_and_each_item_takes_the_pointer() {
    let solver = capture_context_menu(120, 80);
    let rect = solver.node_rect(find_element(&solver, CONTEXT_MENU));
    assert_eq!([rect.x, rect.y], [120, 80]);
    assert_menu_items(&solver);
}

#[test]
fn a_context_menu_at_the_corner_of_the_view_opens_above_its_point_and_stays_inside_the_view() {
    let [x, y] = [VIEW_W - 10, VIEW_H - 10];
    let solver = capture_context_menu(x, y);
    let rect = solver.node_rect(find_element(&solver, CONTEXT_MENU));
    assert_eq!(rect.y + rect.h, y, "{rect:?}");
    assert!(rect.x >= 0 && rect.x <= x && rect.x + rect.w <= VIEW_W, "{rect:?}");
    assert_menu_items(&solver);
}

#[test]
fn a_modal_backdrop_takes_the_pointer_outside_its_panel_and_the_panel_and_its_button_keep_their_ids() {
    let panel_id = child_id(DIALOG_BACKDROP, 1);
    let solver = capture_and_solve(|ui| {
        let page = ui.style_page();
        ui.container(page, |ui| {
            ui.button(PAGE_BUTTON, "Page", Variant::Secondary);
            ui.modal(DIALOG_BACKDROP, 300, |ui| {
                ui.text(Style::new(), LABEL);
                ui.button(CLOSE_BUTTON, "Close", Variant::Primary);
            });
        });
    });
    let [page_button, backdrop, panel, close] =
        [PAGE_BUTTON, DIALOG_BACKDROP, panel_id, CLOSE_BUTTON].map(|id| find_element(&solver, id));
    let elements = solver.elements();
    assert!(is_top_layer(elements[backdrop].layout_flags));
    assert_eq!(elements[backdrop].parent_index, 0);
    assert_eq!(elements[panel].parent_index as usize, backdrop);
    assert_eq!(elements[panel].role, ROLE_DIALOG);
    assert!(has_flag(&solver, panel, A11Y_MODAL));
    let title = find_child_with_text(&solver, panel, LABEL);
    let backdrop_rect = solver.node_rect(backdrop);
    assert_eq!([backdrop_rect.w, backdrop_rect.h], [VIEW_W, VIEW_H]);
    let hot_ids = [page_button, title, close].map(|index| find_hot_id_at_center(&solver, index));
    assert_eq!(hot_ids, [DIALOG_BACKDROP, panel_id, CLOSE_BUTTON]);
    assert_eq!(solver.find_hot_id(VIEW_W - 5, VIEW_H - 5), DIALOG_BACKDROP);
}

// Catches a resize line that keeps its hover paint once the pointer leaves the strip, and one that goes dark while a drag
// of its strip goes on outside it, for both edges and a corner without a grip.
#[test]
fn a_resize_handle_without_a_grip_lights_on_hover_and_while_its_drag_leaves_the_strip() {
    let edge: fn(&mut Ui<&mut LayoutSolver>) = |ui| {
        ui.row(Style::new().expand_w().h(200), |ui| {
            ui.element(Style::new().w(100).expand_h());
            ui.resize_edge_x(GRIP).no_grip();
        });
    };
    let corner: fn(&mut Ui<&mut LayoutSolver>) = |ui| {
        ui.container(Style::new().w(300).h(200), |ui| {
            ui.resize_corner(GRIP).no_grip();
        });
    };
    let edge_y: fn(&mut Ui<&mut LayoutSolver>) = |ui| {
        ui.container(Style::new().w(300).h(200), |ui| {
            ui.element(Style::new().expand_w().h(100));
            ui.resize_edge_y(GRIP).no_grip();
        });
    };
    for (write, lines) in [(edge, 1), (edge_y, 1), (corner, 2)] {
        let [left, hovered, dragged_out] = [(false, 0), (true, 0), (false, GRIP)]
            .map(|(on_strip, pressed_id)| collect_line_colors(write, on_strip, pressed_id));
        assert_eq!(left, vec![0; lines]);
        assert!(!hovered.contains(&0), "{hovered:?}");
        assert_eq!(dragged_out, hovered);
    }
}

// Catches a grip that keeps the default icon of its handle in place of the one the guest names.
#[test]
fn a_resize_handle_draws_the_grip_it_is_given_and_its_default_one_without() {
    let solver = capture_and_solve(|ui| {
        ui.row(Style::new().expand_w().h(200), |ui| {
            ui.resize_edge_x(GRIP).grip(icon::PLUS);
            ui.resize_edge_x(GRIP + 1);
        });
    });
    let texts = [GRIP, GRIP + 1].map(|id| solver.element_text(find_element(&solver, id)).to_owned());
    assert_eq!(texts, [icon::PLUS, icon::RESIZE_X].map(String::from));
}
