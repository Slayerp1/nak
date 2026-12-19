#![no_std]
#![no_main]

use nak_sdk::net::Query;
use nak_sdk::{
    DISABLED_ID, Frame, POINTER_ACTION_DOWN, POINTER_BUTTON_SECONDARY, Style, TextBuffer, Ui, Variant, id, nak_main,
};

const CARD: u64 = id("card");
const TITLE: u64 = id("title");
const SCROLLER: u64 = id("scroller");
const ROW: u64 = id("row");
const ROW_BUTTON: u64 = id("row_button");
const ROW_FIELD: u64 = id("row_field");
const WATCHED: u64 = id("watched");
const INNER: u64 = id("inner");
const TIP_BUTTON: u64 = id("tip_button");
const UNDER: u64 = id("under");
const CELL: u64 = id("cell");
const KEY_BUTTON: u64 = id("key_button");
const DECLARED_FIELD: u64 = id("declared_field");
const FIELD_BOX: u64 = id("field_box");
const HOLDER: u64 = id("holder");
const MENU: u64 = id("menu");
const ITEM: u64 = id("item");
const RICH_ITEM: u64 = id("rich_item");
const RICH_PART: u64 = id("rich_part");
const LINK_ITEM: u64 = id("link_item");
const MENU_LINK: u64 = id("menu_link");
const PASSWORD_FIELD: u64 = id("password_field");
const READ_ONLY_FIELD: u64 = id("read_only_field");
const PAGE_OWNERS: [u64; 6] = [TITLE, INNER, UNDER, KEY_BUTTON, DECLARED_FIELD, HOLDER];
const FIELD_BYTES: usize = 32;

#[rustfmt::skip]
struct App {
    card_clicks   : u32,
    cell_clicks   : u32,
    right_downs   : u32,
    item_press    : &'static str,
    row_text      : TextBuffer<FIELD_BYTES>,
    declared_text : TextBuffer<FIELD_BYTES>,
    password_text : TextBuffer<FIELD_BYTES>,
    fixed_text    : TextBuffer<FIELD_BYTES>,
    held_query    : Query,
    is_holding    : bool,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    if frame.clicked_id() == CARD {
        app.card_clicks += 1;
    }
    if frame.clicked_id() == ITEM {
        let is_open = (PAGE_OWNERS.iter().chain(&[ROW])).any(|&owner| frame.is_context_menu_open(owner));
        app.item_press = if is_open {
            "Item pressed with its menu open"
        } else {
            "Item pressed with its menu closed"
        };
    }
    match frame.right_clicked_id() {
        CELL => app.cell_clicks += 1,
        HOLDER => app.is_holding = true,
        _ => {}
    }
    if app.is_holding {
        app.held_query.fetch(ui, "/held");
    }
    let right_downs = (frame.events().iter())
        .filter_map(|event| event.pointer())
        .filter(|pointer| pointer.action == POINTER_ACTION_DOWN && pointer.button == POINTER_BUTTON_SECONDARY)
        .count();
    app.right_downs += right_downs as u32;
    if frame.is_first_frame() {
        ui.request_focus(KEY_BUTTON);
    }
    ui.container(ui.style_page().gap(8), |ui| {
        ui.container(Style::new().id(CARD).takes_pointer().w(300).pad(8), |ui| {
            ui.text(Style::new().id(TITLE).takes_right_click(), "Title");
        });
        ui.container(Style::new().id(SCROLLER).w(400).h(300).pad(16).scroll_y(), |ui| {
            ui.container(Style::new().id(ROW).takes_right_click().gap(4), |ui| {
                ui.button(ROW_BUTTON, "Row button", Variant::Secondary);
                ui.text_field(ROW_FIELD, &mut app.row_text, "Row field");
                ui.text(Style::new().id(WATCHED).watch_size_and_visibility(), "Watched");
                ui.text(Style::new().id(INNER).takes_right_click(), "Inner");
                ui.text(Style::new().takes_right_click(), "Opt out");
                ui.button(DISABLED_ID, "Disabled", Variant::Secondary);
                ui.container(Style::new().id(DISABLED_ID), |ui| {
                    ui.text(Style::new(), "Inside disabled");
                });
                write_menu(frame, ui, ROW);
            });
            ui.container(Style::new().h(300), |_| {});
        });
        ui.button(TIP_BUTTON, "Tip", Variant::Secondary);
        ui.tooltip("A tooltip over a declared box");
        ui.container(Style::new().id(UNDER).takes_right_click().w(300).h(80), |_| {});
        ui.row(Style::new().gap(8), |ui| {
            ui.container(
                Style::new().id(CELL).takes_pointer().takes_right_click().w(60).h(60),
                |_| {},
            );
            let key_button = ui.style_button(KEY_BUTTON, Variant::Secondary).takes_right_click();
            ui.text(key_button, "Key");
            ui.container(Style::new().id(FIELD_BOX).w(120).scroll_x(), |ui| {
                let field = ui.style_text_field(DECLARED_FIELD).w(200).takes_right_click();
                ui.text_input(field, &mut app.declared_text, "Declared field");
            });
            ui.text(Style::new().id(HOLDER).takes_right_click(), "Holder");
        });
        ui.row(Style::new().wrap().gap(16), |ui| {
            ui.text(Style::new(), ("Card clicks ", app.card_clicks));
            ui.text(Style::new(), ("Cell clicks ", app.cell_clicks));
            ui.text(Style::new(), ("Right downs ", app.right_downs));
            let held = if frame.right_pressed_id() == CELL {
                "Cell held"
            } else {
                "Cell free"
            };
            ui.text(Style::new(), held);
            ui.text(Style::new(), app.item_press);
        });
        ui.row(Style::new().gap(8), |ui| {
            let password = ui.style_text_field(PASSWORD_FIELD).password();
            ui.text_input(password, &mut app.password_text, "Password");
            let fixed = ui.style_text_field(READ_ONLY_FIELD);
            ui.text_input(fixed, &mut app.fixed_text, "Read only").read_only();
        });
        for owner in PAGE_OWNERS {
            write_menu(frame, ui, owner);
        }
    });
}

fn write_menu(frame: &Frame, ui: &mut Ui, owner: u64) {
    if frame.is_context_menu_open(owner) {
        ui.context_menu(MENU, |ui| {
            ui.menu_item(ITEM, "Item");
            let rich_item = ui.style_menu_item(RICH_ITEM);
            ui.container(rich_item, |ui| {
                ui.container(Style::new().id(RICH_PART).takes_pointer().w(40).h(16), |_| {});
            });
            let link_item = ui.style_menu_item(LINK_ITEM);
            ui.container(link_item, |ui| ui.link_to(MENU_LINK, Style::new(), "Link", "/linked"));
        });
    }
}

nak_main!(
    render,
    state: App = App {
        card_clicks: 0,
        cell_clicks: 0,
        right_downs: 0,
        item_press: "No item pressed",
        row_text: TextBuffer::new(),
        declared_text: TextBuffer::new(),
        password_text: TextBuffer::from_text("Secret"),
        fixed_text: TextBuffer::from_text("Fixed text"),
        held_query: Query::new(),
        is_holding: false,
    },
    title = "Context menus"
);
