#![no_std]
#![no_main]

use core::str;

use nak_sdk::net::Query;
use nak_sdk::{Frame, Style, Ui, nak_main};

fn render(_frame: &Frame, ui: &mut Ui, note: &mut Query) {
    note.fetch(ui, "/note.txt");
    if let Some(note) = note.data() {
        let text = str::from_utf8(note.bytes()).unwrap_or("not UTF-8");
        ui.text_copy(Style::new(), text);
        ui.text_copy(Style::new().mono(), text);
    }
}

nak_main!(render, state: Query = Query::new(), title = "File text");
