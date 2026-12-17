#![no_std]
#![no_main]

use nak_sdk::{Frame, IntoStyle, ScrollAlign, Style, Ui, id, item_id, nak_main};

const ROWS: u32 = 40;
const LINK_ROW: u32 = 8;
const LAST_ROW: u64 = id("last_row");
const ROW: Style = Style::new().h(30);
const LIST: Style = Style::new().w(200).h(300).scroll_y();
const MENU: Style = LIST.id(id("menu"));

fn render(frame: &Frame, ui: &mut Ui) {
    let route = frame.route();
    if route == "/fixed" {
        ui.container(Style::new().row(), |ui| {
            write_rows(ui, MENU.keeps_scroll(), "menu_link")
        });
        if frame.is_route_changed() {
            ui.scroll_into_view(LAST_ROW, ScrollAlign::Nearest);
        }
        return;
    }
    ui.container(ui.style_page().row(), |ui| {
        match route {
            "/alone" => {}
            "/loose" => write_rows(ui, MENU, "menu_link"),
            _ => {
                write_rows(ui, MENU.keeps_scroll(), "menu_link");
                write_rows(ui, LIST.id(id("plain")), "plain_link");
                write_rows(ui, LIST.id(id("log")).stick_to_bottom().keeps_scroll(), "log_link");
            }
        }
        ui.text(Style::new().w(200).h(3000), route);
    });
}

fn write_rows(ui: &mut Ui, list: impl IntoStyle, link: &str) {
    ui.container(list, |ui| {
        for row in 0..ROWS {
            if row == LINK_ROW {
                ui.container(ROW, |ui| {
                    ui.link_to(item_id(link, 0), Style::new(), "The second page", "/second");
                });
            } else {
                let is_last = row == ROWS - 1 && link == "menu_link";
                ui.text(ROW.id(if is_last { LAST_ROW } else { 0 }), ("Row ", row));
            }
        }
    });
}

nak_main!(render, title = "Lists beside a page");
