#![no_std]
#![no_main]

use nak_sdk::net::{Action, Query, Stream};
use nak_sdk::{Frame, Style, Ui, nak_main};

const SAVED_BYTES: usize = 32;
const FED_BYTES: usize = 32;

#[rustfmt::skip]
struct App {
    frames    : u32,
    items     : Query,
    big       : Query,
    save      : Action,
    sent      : bool,
    saved     : [u8; SAVED_BYTES],
    saved_len : usize,
    taken     : u32,
    feed      : Stream,
    fed       : [u8; FED_BYTES],
    fed_len   : usize,
    msgs      : u32,
}

fn render(frame: &Frame, ui: &mut Ui, app: &mut App) {
    app.frames += 1;
    let page = match frame.route() {
        "/" if app.frames == 1 => "/items/1",
        "/" => "/items/2",
        route => route,
    };
    app.items.fetch(ui, page);
    app.big.fetch(ui, "/big");
    if !app.sent {
        app.sent = app.save.send(ui, "/save", b"hello");
    }
    if let Some(Ok(answer)) = app.save.take_completed() {
        let len = answer.bytes().len().min(SAVED_BYTES);
        app.saved[..len].copy_from_slice(&answer.bytes()[..len]);
        app.saved_len = len;
        app.taken += 1;
    }
    app.feed.open(ui, "/feed");
    while let Some(Ok(msg)) = app.feed.next_msg(ui) {
        app.msgs += 1;
        let text = msg.text().unwrap_or("?").as_bytes();
        let len = text.len().min(FED_BYTES - app.fed_len);
        app.fed[app.fed_len..app.fed_len + len].copy_from_slice(&text[..len]);
        app.fed_len += len;
    }
    let items = app
        .items
        .data()
        .and_then(|data| data.text())
        .unwrap_or("loading");
    ui.text_copy(Style::new(), items);
    let big = app.big.data().map_or(0, |data| data.bytes().len() as u32);
    ui.text(Style::new(), ("big ", big));
    let saved = core::str::from_utf8(&app.saved[..app.saved_len]).unwrap_or("");
    ui.text_copy(Style::new(), saved);
    ui.text(Style::new(), ("taken ", app.taken));
    let fed = core::str::from_utf8(&app.fed[..app.fed_len]).unwrap_or("");
    ui.text_copy(Style::new(), fed);
    ui.text(Style::new(), ("msgs ", app.msgs));
}

nak_main!(
    render,
    state: App = App {
        frames: 0,
        items: Query::new(),
        big: Query::new(),
        save: Action::new(),
        sent: false,
        saved: [0; SAVED_BYTES],
        saved_len: 0,
        taken: 0,
        feed: Stream::new(),
        fed: [0; FED_BYTES],
        fed_len: 0,
        msgs: 0,
    },
    title = "Requests",
    prefetch_route = true
);
