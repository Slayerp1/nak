use super::*;
use crate::layout::tests::{DeterministicFonts, PRIMITIVE_CAPACITY, TestArena, find_element};
use crate::layout::{GpuPrimitive, NodeRect};
use crate::scroll::{ScrollStates, VERTICAL};
use nak_abi::element::{
    A11Y_TAKES_POINTER, CONTAINER_COL, CURSOR_AUTO, DISABLED_ID, LAYER_SIDE_INLINE_END,
    PLACEMENT_SHIFT, PLACEMENT_TOP_LAYER, PLACEMENT_TOP_LAYER_HOVER, ROLE_DIALOG, ROLE_TOOLTIP,
    UiElement,
};
use nak_abi::icon;
use nak_ui::{Cursor, IntoStyle, Style, Ui, Variant, id, item_id};

const VIEW: ClipRect = ClipRect::from_viewport(0, 0, 400, 300);
const ANCHOR: u64 = id("anchor");
const LAYER: u64 = id("layer");
const INNER_LAYER: u64 = id("inner_layer");
const PAGE_BOX: u64 = id("page_box");
const LABEL: u64 = id("label");
const ITEM_ID_NAME: &str = "item";
const LIST: u64 = id("list");
const MODAL_BACKDROP: u64 = id("modal_backdrop");
const MODAL_BUTTON: u64 = id("modal_button");
const NO_POINTER: [i32; 2] = [-1, -1];

fn solve(solver: &mut LayoutSolver, [mouse_x, mouse_y]: [i32; 2]) -> Vec<GpuPrimitive> {
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let solved = solver.solve(
        VIEW,
        &ScrollStates::default(),
        mouse_x,
        mouse_y,
        0,
        None,
        None,
        &mut DeterministicFonts::default(),
        &mut prims,
    );
    prims.truncate(solved.emitted_primitives);
    prims
}

fn rect_of(solver: &LayoutSolver, id: u64) -> NodeRect {
    solver.get_node_rect(find_element(solver, id))
}

// A root that fills the View, an anchor of 40 by 20 at `anchor_at` and a layer of 100 by `layer_h` as its child
fn write_anchored<E: Copy>(
    solver: &mut LayoutSolver,
    anchor_at: [i32; 2],
    layer: Style<E>,
    layer_h: u16,
) where
    Style<E>: IntoStyle,
{
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let anchor = Style::new()
            .overlay()
            .offset(anchor_at[0], anchor_at[1])
            .w(40)
            .h(20)
            .id(ANCHOR);
        ui.container(anchor, |ui| {
            ui.element(layer.w(100).h(layer_h).id(LAYER));
        });
    });
}

fn place<E: Copy>(
    solver: &mut LayoutSolver,
    anchor_at: [i32; 2],
    layer: Style<E>,
    layer_h: u16,
) -> NodeRect
where
    Style<E>: IntoStyle,
{
    write_anchored(solver, anchor_at, layer, layer_h);
    solve(solver, NO_POINTER);
    rect_of(solver, LAYER)
}

fn as_xywh(rect: NodeRect) -> [i32; 4] {
    [rect.x, rect.y, rect.w, rect.h]
}

fn write_modal_with_dropdown(ui: &mut Ui<&mut LayoutSolver>) {
    ui.modal(MODAL_BACKDROP, 200, |ui| {
        ui.button(MODAL_BUTTON, "Open", nak_ui::Variant::Secondary);
        ui.dropdown(LIST, |ui| {
            ui.menu_item(item_id(ITEM_ID_NAME, 0), "First");
            ui.menu_item(item_id(ITEM_ID_NAME, 1), "Second");
        });
    });
}

fn show_tip_of(solver: &mut LayoutSolver, id: u64) {
    let index = find_element(solver, id) as u32;
    solver.set_shown_tip(Some(TipTrigger {
        index,
        id,
        is_cut_text: false,
    }));
}

// Catches a side that ignores its bits, a flip that misses the bottom or the right edge, an alignment along the wrong axis,
// a clamp without the margin of 4 px, a layer that neither side holds left uncut, an `INSIDE` layer kept off its anchor,
// and an offset kept on its side after a flip.
#[test]
fn a_top_layer_takes_its_side_and_alignment_flips_at_an_edge_and_is_cut_when_no_side_fits() {
    let mut solver = LayoutSolver::new();
    let layer = Style::new().top_layer();
    let cases = [
        ([50, 50], layer, 50, [50, 70, 100, 50]),
        ([50, 260], layer, 50, [50, 210, 100, 50]),
        ([50, 50], layer.layer_align_center(), 50, [20, 70, 100, 50]),
        ([50, 50], layer.layer_align_end(), 50, [4, 70, 100, 50]),
        ([50, 50], layer.side_inline_end(), 50, [90, 50, 100, 50]),
        ([330, 50], layer.side_inline_end(), 50, [230, 50, 100, 50]),
        ([50, 100], layer.side_block_start(), 50, [50, 50, 100, 50]),
        ([50, 20], layer.side_block_start(), 50, [50, 40, 100, 50]),
        ([50, 50], layer.layer_inside(), 50, [50, 50, 100, 50]),
        ([50, 140], layer, 200, [50, 160, 100, 136]),
        ([50, -18], layer, 50, [50, 4, 100, 50]),
    ];
    for (anchor_at, style, layer_h, expected) in cases {
        let placed = place(&mut solver, anchor_at, style, layer_h);
        assert_eq!(as_xywh(placed), expected, "{anchor_at:?}");
    }
    let offset = layer.offset(0, 6);
    assert_eq!(as_xywh(place(&mut solver, [50, 50], offset, 50))[1], 76);
    assert_eq!(as_xywh(place(&mut solver, [50, 260], offset, 50))[1], 204);

    solver.set_scale(1250);
    let at_1250 = place(&mut solver, [50, 50], layer.layer_align_end(), 50);
    assert_eq!(at_1250.x, 5);
}

// Catches a layer that takes the inner width of its anchor, a fit width past the View minus its margins, and an `INSIDE`
// layer that keeps the margins.
#[test]
fn a_top_layer_is_as_wide_as_its_content_up_to_the_view_and_expands_to_the_border_box_of_its_anchor()
 {
    let mut solver = LayoutSolver::new();
    let mut write = |layer: Style| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            let anchor = Style::new()
                .overlay()
                .offset(10, 10)
                .w(40)
                .h(20)
                .pad(5)
                .id(ANCHOR);
            ui.container(anchor, |ui| {
                ui.text(
                    layer.id(LAYER),
                    "the text of a layer that runs on for longer than the whole View is wide",
                );
            });
        });
        solve(&mut solver, NO_POINTER);
        rect_of(&solver, LAYER).w
    };
    assert_eq!(write(Style::new().top_layer()), 392);
    assert_eq!(write(Style::new().top_layer().layer_inside()), 400);
    assert_eq!(write(Style::new().top_layer().expand_w().h(18)), 40);
}

// Catches a layer painted or hit-tested in the order of the tree under a later page element, a nested layer under its
// outer layer, a dropdown of a modal under the modal, and padding of a layer that lets a press reach the page under it.
#[test]
fn top_layers_paint_and_take_presses_above_the_page_in_the_order_of_the_frame() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let anchor = Style::new().overlay().offset(50, 50).w(40).h(20).id(ANCHOR);
        ui.container(anchor, |ui| {
            let layer = Style::new()
                .top_layer()
                .w(150)
                .h(100)
                .pad(10)
                .bg(0x1111_11FF)
                .id(LAYER);
            ui.container(layer, |ui| {
                let item = Style::new().w(60).h(20).id(item_id(ITEM_ID_NAME, 0));
                ui.container(item, |ui| {
                    let inner = Style::new().top_layer().side_inline_end().w(80).h(40);
                    ui.element(inner.bg(0x2222_22FF).id(INNER_LAYER));
                });
            });
        });
        let page_box = Style::new().overlay().offset(50, 80).w(300).h(150);
        ui.element(page_box.bg(0x3333_33FF).id(PAGE_BOX).takes_pointer());
    });
    let prims = solve(&mut solver, NO_POINTER);
    assert_eq!(solver.hit_test(100, 120), LAYER);
    assert_eq!(solver.hit_test(65, 75), LAYER);
    assert_eq!(solver.hit_test(130, 90), INNER_LAYER);
    assert_eq!(solver.hit_test(300, 200), PAGE_BOX);
    let at = |color: u32| {
        (prims.iter())
            .position(|prim| prim.bg_color == color)
            .unwrap()
    };
    assert!(at(0x3333_33FF) < at(0x1111_11FF));
    assert!(at(0x1111_11FF) < at(0x2222_22FF));

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.element(Style::new().w(400).h(300).id(PAGE_BOX).takes_pointer());
        write_modal_with_dropdown(ui);
    });
    solve(&mut solver, NO_POINTER);
    let button = rect_of(&solver, MODAL_BUTTON);
    assert_eq!(solver.hit_test(5, 5), MODAL_BACKDROP);
    let first_item = item_id(ITEM_ID_NAME, 0);
    assert_eq!(
        solver.hit_test(button.x + 5, button.y + button.h + 10),
        first_item
    );
}

// Catches a popover left in sight while its anchor scrolled out of its container, a context menu on a point hidden with
// its anchor of no size, a shadow of a hidden layer that lists it again, a hover layer drawn before its tooltip shows, and
// an Esc that closes a hidden layer before a shown one.
#[test]
fn a_layer_hides_with_an_anchor_out_of_sight_and_a_hover_layer_shows_only_with_its_tooltip() {
    let mut solver = LayoutSolver::new();
    let write = |solver: &mut LayoutSolver| {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            let list = Style::new().w(200).h(100).scroll_y().id(LIST);
            ui.container(list, |ui| {
                ui.container(Style::new().w(40).h(20).id(ANCHOR), |ui| {
                    let layer = Style::new().top_layer().w(80).h(40).shadow(8);
                    ui.element(layer.bg(0x1111_11FF).id(LAYER));
                });
                ui.element(Style::new().w(200).h(400));
            });
            ui.container(Style::new().overlay().offset(300, 200), |ui| {
                ui.element(Style::new().top_layer().w(60).h(30).id(INNER_LAYER));
            });
            ui.container(
                Style::new()
                    .overlay()
                    .offset(250, 20)
                    .w(40)
                    .h(20)
                    .id(PAGE_BOX),
                |ui| {
                    ui.element(Style::new().hover_layer().w(60).h(30).bg(0x2222_22FF));
                },
            );
        });
    };
    write(&mut solver);
    let scrolls = ScrollStates::with_offset(LIST, VERTICAL, 100);
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    let fonts = &mut DeterministicFonts::default();
    let solved = solver.solve(VIEW, &scrolls, -1, -1, 0, None, None, fonts, &mut prims);
    let prims = &prims[..solved.emitted_primitives];
    assert!(
        solver
            .get_node_clip(find_element(&solver, LAYER))
            .is_empty()
    );
    assert!(!prims.iter().any(|prim| prim.bg_color == 0x1111_11FF));
    assert!(
        !solver
            .get_node_clip(find_element(&solver, INNER_LAYER))
            .is_empty()
    );
    assert!(!prims.iter().any(|prim| prim.bg_color == 0x2222_22FF));

    show_tip_of(&mut solver, PAGE_BOX);
    let prims = solve(&mut solver, NO_POINTER);
    assert!(prims.iter().any(|prim| prim.bg_color == 0x2222_22FF));
    assert!(prims.iter().any(|prim| prim.bg_color == 0x1111_11FF));
    assert_eq!(solver.hit_test(260, 55), 0);

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().w_permille(0), |ui| {
        let layer = Style::new().top_layer().layer_inside().w(100).h(50);
        ui.element(layer.bg(0x3333_33FF).id(LAYER));
    });
    let prims = solve(&mut solver, NO_POINTER);
    let painted = prims.iter().filter(|prim| prim.bg_color == 0x3333_33FF);
    assert_eq!(painted.count(), 1);

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.container(Style::new().overlay().offset(300, 200), |ui| {
            ui.element(Style::new().top_layer().w(60).h(30).id(INNER_LAYER));
        });
        let list = Style::new().w(200).h(100).scroll_y().id(LIST);
        ui.container(list, |ui| {
            ui.container(Style::new().w(40).h(20).id(ANCHOR), |ui| {
                ui.element(Style::new().top_layer().w(80).h(40).id(LAYER));
            });
            ui.element(Style::new().w(200).h(400));
        });
    });
    let mut prims = vec![GpuPrimitive::default(); PRIMITIVE_CAPACITY];
    solver.solve(VIEW, &scrolls, -1, -1, 0, None, None, fonts, &mut prims);
    let innermost = solver.find_innermost_layer().map(|layer| layer.id);
    assert_eq!(innermost, Some(INNER_LAYER));
}

// Catches a cursor hint of the anchor taken over a layer, and a tooltip that takes a press where its parts do not take the
// pointer.
#[test]
fn a_layer_takes_no_cursor_of_its_anchor_and_a_tooltip_lets_presses_through() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let anchor = Style::new()
            .overlay()
            .offset(50, 50)
            .w(40)
            .h(20)
            .id(ANCHOR)
            .cursor(Cursor::Pointer);
        ui.container(anchor, |ui| {
            ui.element(Style::new().top_layer().w(100).h(50).id(LAYER));
        });
        ui.element(
            Style::new()
                .overlay()
                .offset(200, 50)
                .w(40)
                .h(20)
                .id(PAGE_BOX),
        );
        ui.element(
            Style::new()
                .overlay()
                .offset(200, 80)
                .w(100)
                .h(50)
                .id(item_id(ITEM_ID_NAME, 0)),
        );
    });
    solve(&mut solver, NO_POINTER);
    assert_eq!(solver.find_cursor_at(60, 100), CURSOR_AUTO);
    assert_ne!(solver.find_cursor_at(60, 55), CURSOR_AUTO);

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.element(
            Style::new()
                .overlay()
                .offset(200, 80)
                .w(100)
                .h(50)
                .id(item_id(ITEM_ID_NAME, 0))
                .takes_pointer(),
        );
        ui.container(
            Style::new()
                .overlay()
                .offset(200, 50)
                .w(40)
                .h(20)
                .id(PAGE_BOX),
            |ui| {
                ui.element(Style::new().hover_layer().w(100).h(50).bg(0x2222_22FF));
            },
        );
    });
    show_tip_of(&mut solver, PAGE_BOX);
    let prims = solve(&mut solver, NO_POINTER);
    assert!(prims.iter().any(|prim| prim.bg_color == 0x2222_22FF));
    assert_eq!(solver.hit_test(210, 90), item_id(ITEM_ID_NAME, 0));
}

// Catches a press inside a layer that closes it, an outside press that the page never gets, a press on the anchor that
// reopens what it closes, a modal layer closed by a press outside it or that lets that press through, and nested layers
// closed in another order than the innermost first.
#[test]
fn a_press_closes_the_layers_that_do_not_hold_it_and_reaches_the_page_unless_it_lies_on_their_anchor()
 {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.element(
            Style::new()
                .overlay()
                .offset(300, 250)
                .w(40)
                .h(20)
                .id(PAGE_BOX)
                .takes_pointer(),
        );
        let anchor = Style::new().overlay().offset(50, 50).w(40).h(20);
        ui.container(anchor.id(ANCHOR).takes_pointer(), |ui| {
            let layer = Style::new().top_layer().w(150).h(100).id(LAYER);
            ui.container(layer, |ui| {
                let item = Style::new().w(60).h(20).id(item_id(ITEM_ID_NAME, 0));
                let item = item.takes_pointer();
                ui.container(item, |ui| {
                    let inner = Style::new().top_layer().side_inline_end().w(80).h(40);
                    ui.element(inner.id(INNER_LAYER));
                });
            });
        });
    });
    solve(&mut solver, NO_POINTER);
    let press = |solver: &LayoutSolver, [x, y]: [i32; 2]| {
        let dismissals = solver.find_press_dismissals(solver.find_hot_index(x, y));
        let ids: Vec<u64> = dismissals.layers.iter().map(|layer| layer.id).collect();
        (ids, dismissals.delivers)
    };
    assert_eq!(press(&solver, [310, 255]), (vec![INNER_LAYER, LAYER], true));
    assert_eq!(press(&solver, [55, 55]), (vec![INNER_LAYER, LAYER], false));
    assert_eq!(press(&solver, [140, 150]), (vec![INNER_LAYER], true));
    assert_eq!(press(&solver, [55, 75]), (vec![INNER_LAYER], false));
    assert_eq!(press(&solver, [130, 80]), (vec![], true));

    let root = UiElement {
        parent_idx: u32::MAX,
        layout_flags: CONTAINER_COL,
        ..UiElement::default()
    };
    let anchor = UiElement {
        id: ANCHOR,
        parent_idx: 0,
        width: 40,
        height: 20,
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    let modal = UiElement {
        id: LAYER,
        parent_idx: 1,
        layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT,
        width: 150,
        height: 100,
        ..UiElement::default()
    };
    let dialog = UiElement {
        parent_idx: 2,
        width: 60,
        height: 20,
        role: ROLE_DIALOG,
        a11y_flags: A11Y_MODAL,
        ..UiElement::default()
    };
    let page = UiElement {
        id: PAGE_BOX,
        parent_idx: 0,
        width: 400,
        height: 50,
        a11y_flags: A11Y_TAKES_POINTER,
        ..UiElement::default()
    };
    let elements = [root, anchor, modal, dialog, page];
    TestArena::new().capture(&mut solver, &elements, 0).unwrap();
    solve(&mut solver, NO_POINTER);
    assert_eq!(press(&solver, [300, 30]), (vec![], false));
    assert_eq!(press(&solver, [10, 30]), (vec![], true));

    let modal_layer = |id: u64, parent_idx: u32, side: u32| UiElement {
        id,
        parent_idx,
        layout_flags: PLACEMENT_TOP_LAYER << PLACEMENT_SHIFT | side,
        width: 150,
        height: 100,
        ..UiElement::default()
    };
    let dialog_of = |parent_idx: u32| UiElement {
        parent_idx,
        ..dialog
    };
    let elements = [
        root,
        anchor,
        modal_layer(LAYER, 1, 0),
        dialog_of(2),
        UiElement {
            id: PAGE_BOX,
            ..anchor
        },
        modal_layer(INNER_LAYER, 4, LAYER_SIDE_INLINE_END),
        dialog_of(5),
        UiElement {
            id: item_id(ITEM_ID_NAME, 0),
            ..page
        },
    ];
    TestArena::new().capture(&mut solver, &elements, 0).unwrap();
    solve(&mut solver, NO_POINTER);
    let upper = rect_of(&solver, INNER_LAYER);
    assert_eq!(press(&solver, [upper.x + 5, upper.y + 5]), (vec![], true));
    assert_eq!(press(&solver, [300, 60]), (vec![], false));

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        let anchor = Style::new()
            .overlay()
            .offset(50, 50)
            .w(200)
            .h(40)
            .id(ANCHOR);
        ui.container(anchor, |ui| {
            let beside = Style::new().top_layer().side_inline_end().w(80).h(40);
            ui.element(beside.id(LAYER));
            ui.button(MODAL_BUTTON, "Open", Variant::Ghost);
            ui.dropdown(LIST, |ui| ui.menu_item(item_id(ITEM_ID_NAME, 0), "Item"));
        });
    });
    solve(&mut solver, NO_POINTER);
    let item = rect_of(&solver, item_id(ITEM_ID_NAME, 0));
    assert_eq!(
        press(&solver, [item.x + 2, item.y + 2]),
        (vec![LAYER], true)
    );

    let hover_modal = UiElement {
        layout_flags: PLACEMENT_TOP_LAYER_HOVER << PLACEMENT_SHIFT,
        ..modal_layer(0, 1, 0)
    };
    let elements = [root, anchor, hover_modal, dialog_of(2), page];
    TestArena::new().capture(&mut solver, &elements, 0).unwrap();
    solve(&mut solver, NO_POINTER);
    assert_eq!(solver.find_focus_scope(), 0..elements.len());
    assert_eq!(press(&solver, [300, 30]), (vec![], true));

    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.element(Style::new().w(400).h(300).id(PAGE_BOX));
        write_modal_with_dropdown(ui);
    });
    solve(&mut solver, NO_POINTER);
    let button = rect_of(&solver, MODAL_BUTTON);
    assert_eq!(press(&solver, [5, 5]), (vec![LIST], true));
    assert_eq!(
        press(&solver, [button.x + 5, button.y + 5]),
        (vec![LIST], false)
    );
}

// Catches a step past the items of the group, an item inside a row of the menu left out, a step that keeps no wrap, and a
// group of one item that lets the key through.
#[test]
fn the_keys_of_a_menu_step_over_its_items_and_wrap_at_both_ends() {
    let mut solver = LayoutSolver::new();
    let item = |index| item_id(ITEM_ID_NAME, index);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.button(ANCHOR, "Menu", Variant::Ghost);
        ui.dropdown(LIST, |ui| {
            for index in 0..3 {
                ui.menu_item(item(index), "Item");
            }
            ui.separator();
            ui.row(Style::new(), |ui| ui.menu_item(item(3), "Nested"));
        });
        ui.button(PAGE_BOX, "Other", Variant::Ghost);
        ui.dropdown(INNER_LAYER, |ui| ui.menu_item(item(9), "Alone"));
    });
    solve(&mut solver, NO_POINTER);
    let step = |id, step| solver.find_group_step(id, step);
    assert_eq!(step(item(0), GroupStep::Next), Some(item(1)));
    assert_eq!(step(item(3), GroupStep::Next), Some(item(0)));
    assert_eq!(step(item(0), GroupStep::Previous), Some(item(3)));
    assert_eq!(step(item(1), GroupStep::First), Some(item(0)));
    assert_eq!(step(item(1), GroupStep::Last), Some(item(3)));
    assert_eq!(step(item(9), GroupStep::Next), Some(item(9)));
    assert_eq!(step(ANCHOR, GroupStep::Next), None);
}

// Catches a trigger lost while the pointer lies on the shown tooltip, a cut text with the bit that gives no trigger, and a
// text that fits and still gives one.
#[test]
fn the_trigger_of_a_tooltip_is_its_anchor_under_the_pointer_or_on_the_tooltip_and_a_cut_text_with_the_bit()
 {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().gap(10), |ui| {
        ui.button(ANCHOR, "Save", Variant::Primary);
        ui.tooltip("Save the file");
        let cut = Style::new().w(60).tooltip_when_cut();
        ui.text(cut, "a text much longer than sixty pixels");
        ui.text(Style::new().w(300).tooltip_when_cut(), "short");
    });
    solve(&mut solver, NO_POINTER);
    let mut fonts = DeterministicFonts::default();
    let anchor = find_element(&solver, ANCHOR);
    let [cut, fits] = [anchor + 2, anchor + 3];
    let at = |solver: &LayoutSolver, index: usize| {
        let rect = solver.get_node_rect(index);
        [rect.x + 5, rect.y + 5]
    };
    let mut trigger = |solver: &LayoutSolver, [x, y]: [i32; 2]| {
        let trigger = solver.find_tip_trigger(x, y, &mut fonts.metrics);
        trigger.map(|trigger| (trigger.index as usize, trigger.is_cut_text))
    };
    assert_eq!(trigger(&solver, [5, 5]), Some((anchor, false)));
    assert_eq!(trigger(&solver, at(&solver, cut)), Some((cut, true)));
    assert_eq!(trigger(&solver, at(&solver, fits)), None);
    show_tip_of(&mut solver, ANCHOR);
    solve(&mut solver, NO_POINTER);
    assert_eq!(
        trigger(&solver, at(&solver, anchor + 1)),
        Some((anchor, false))
    );
    let cut_trigger = TipTrigger {
        index: cut as u32,
        id: 0,
        is_cut_text: true,
    };
    let metrics = &mut DeterministicFonts::default().metrics;
    let whole = (solver.find_cut_text(cut_trigger, metrics)).map(|cut_text| cut_text.text);
    assert_eq!(whole, Some("a text much longer than sixty pixels"));

    solver.set_shown_tip(None);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().gap(10), |ui| {
        ui.button(ANCHOR, "Menu", Variant::Ghost);
        ui.tooltip("Opens the menu");
        ui.dropdown(LIST, |ui| ui.menu_item(item_id(ITEM_ID_NAME, 0), "Item"));
        ui.button(DISABLED_ID, "One", Variant::Ghost);
        ui.tooltip("The first");
        ui.button(DISABLED_ID, "Two", Variant::Ghost);
        ui.tooltip("The second");
    });
    solve(&mut solver, NO_POINTER);
    let item = find_element(&solver, item_id(ITEM_ID_NAME, 0));
    assert_eq!(trigger(&solver, at(&solver, item)), None);
    let disabled: Vec<usize> = (0..solver.elements().len())
        .filter(|&index| solver.elements()[index].id == DISABLED_ID)
        .collect();
    let second = trigger(&solver, at(&solver, disabled[1]));
    assert_eq!(second, Some((disabled[1], false)));
    solver.set_shown_tip(Some(TipTrigger {
        index: disabled[1] as u32,
        id: 0,
        is_cut_text: false,
    }));
    solve(&mut solver, NO_POINTER);
    let is_shown = |index: usize| !solver.get_node_clip(index).is_empty();
    assert_eq!(
        [is_shown(disabled[0] + 1), is_shown(disabled[1] + 1)],
        [false, true]
    );
}

// Catches a tooltip that covers the open menu of its control, from the pointer on the control, from the pointer on a cut
// text inside it and from the focus.
#[test]
fn a_control_with_an_open_menu_gives_no_tooltip() {
    let mut solver = LayoutSolver::new();
    let mut fonts = DeterministicFonts::default();
    for is_open in [false, true] {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new().w(90), |ui| {
            ui.select(
                ANCHOR,
                &["a choice much longer than its select", "b"],
                0,
                is_open,
            );
            ui.tooltip("The choice");
        });
        solve(&mut solver, NO_POINTER);
        let mut has_trigger_at = |index: usize| {
            let rect = solver.get_node_rect(index);
            let trigger = solver.find_tip_trigger(rect.x + 5, rect.y + 5, &mut fonts.metrics);
            trigger.is_some()
        };
        let select = find_element(&solver, ANCHOR);
        let has_tips = [
            has_trigger_at(select),
            has_trigger_at(select + 1),
            solver.find_focus_tip_trigger(ANCHOR).is_some(),
        ];
        assert_eq!(has_tips, [!is_open; 3]);
    }
}

// Catches a tooltip of a named child inside a control that covers the open menu of the control, since the climb to the
// control stops at the first element with an id.
#[test]
fn a_named_child_with_a_tooltip_inside_a_control_with_an_open_menu_does_not_show_its_tooltip() {
    let mut solver = LayoutSolver::new();
    let mut fonts = DeterministicFonts::default();
    for is_open in [false, true] {
        let mut ui = solver.begin_host_frame(0);
        ui.container(Style::new(), |ui| {
            let button = ui.style_button(ANCHOR, Variant::Secondary).row();
            ui.container(button, |ui| {
                ui.text(Style::new().id(LABEL), "Menu");
                ui.tooltip("Opens the menu");
            });
            if is_open {
                ui.dropdown(LIST, |ui| ui.menu_item(item_id(ITEM_ID_NAME, 0), "Item"));
            }
        });
        solve(&mut solver, NO_POINTER);
        let label = rect_of(&solver, LABEL);
        let trigger = solver.find_tip_trigger(label.x + 5, label.y + 5, &mut fonts.metrics);
        assert_eq!(trigger.is_some(), !is_open, "open {is_open}");
    }
}

// Catches a menu item whose label sits at the top of the item, and a cut text whose whole text starts away from its first
// line.
#[test]
fn a_cut_menu_item_centers_its_label_and_its_tooltip_starts_at_its_first_line() {
    let mut solver = LayoutSolver::new();
    let item = item_id(ITEM_ID_NAME, 0);
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new().w(100).h(28).id(ANCHOR), |ui| {
        ui.container(Style::new().top_layer().w(100).id(LIST), |ui| {
            let style = ui.style_menu_item(item).tooltip_when_cut();
            ui.text(style, "a label much longer than its item");
        });
    });
    solve(&mut solver, NO_POINTER);
    let index = find_element(&solver, item);
    let rect = solver.get_node_rect(index);
    let trigger = TipTrigger {
        index: index as u32,
        id: item,
        is_cut_text: true,
    };
    let metrics = &mut DeterministicFonts::default().metrics;
    let cut = solver
        .find_cut_text(trigger, metrics)
        .expect("the label is cut");
    assert_eq!(cut.inner.min_x, rect.x + 8);
    assert!(cut.inner.min_y > rect.y && cut.inner.max_y == rect.y + rect.h);
}

// Catches an end of the subtree of a top layer from the one walk that differs from the end `find_subtree_end` finds, for a
// layer inside another, layers side by side and a layer at the end of the frame.
#[test]
fn the_ends_of_the_top_layers_from_one_walk_are_the_ends_of_their_subtrees() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.button(ANCHOR, "Open", Variant::Ghost);
        ui.dropdown(LIST, |ui| {
            ui.menu_item(item_id(ITEM_ID_NAME, 0), "First");
            ui.dropdown(INNER_LAYER, |ui| {
                ui.menu_item(item_id(ITEM_ID_NAME, 1), "Inner")
            });
            ui.menu_item(item_id(ITEM_ID_NAME, 2), "Second");
        });
        ui.button(PAGE_BOX, "Help", Variant::Ghost);
        ui.tooltip("The help");
    });
    solve(&mut solver, NO_POINTER);
    let elements = solver.elements();
    let walked: Vec<usize> = (solver.frame.top_layers.iter())
        .map(|layer| find_subtree_end(elements, layer.index as usize))
        .collect();
    assert_eq!(walked.len(), 3);
    assert_eq!(walked[2], elements.len());
    assert_eq!(solver.collect_layer_ends(), walked);
}

// Catches a layer of a widget of several elements put on its last element, a second layer on one anchor put on the first
// layer, and a layer first inside a container put on the element before the container.
#[test]
fn layer_builders_attach_to_the_last_widget_written_at_their_level() {
    let mut solver = LayoutSolver::new();
    let mut ui = solver.begin_host_frame(0);
    ui.container(Style::new(), |ui| {
        ui.tab(ANCHOR, PAGE_BOX, "A tab", 120, true, None);
        ui.tooltip("The tab");
        ui.icon_button(MODAL_BUTTON, icon::MENU, Variant::Ghost);
        ui.tooltip("Menu");
        ui.dropdown(LIST, |ui| ui.menu_item(item_id(ITEM_ID_NAME, 0), "Item"));
        ui.container(Style::new().id(INNER_LAYER), |ui| {
            ui.tooltip("The box");
            ui.text(Style::new(), "inside");
        });
    });
    let elements = solver.elements();
    let parent_of = |index: usize| elements[index].parent_idx as usize;
    let tooltip_parents: Vec<usize> = (0..elements.len())
        .filter(|&index| elements[index].role == ROLE_TOOLTIP)
        .map(parent_of)
        .collect();
    let [tab, menu, list, inner] =
        [ANCHOR, MODAL_BUTTON, LIST, INNER_LAYER].map(|id| find_element(&solver, id));
    assert_eq!(tooltip_parents, [tab, menu, inner]);
    assert_eq!(parent_of(list), menu);
}
