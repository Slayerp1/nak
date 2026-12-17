#![no_std]
#![no_main]

use nak_sdk::net::{Action, Query, Stream};
use nak_sdk::{Frame, Style, Ui, nak_main};

const PATHS: [&str; 7] = [
    "/hello.txt",
    "/notes/day.txt",
    "/missing.txt",
    "/notes/../hello.txt",
    "/secret.key",
    "/index.nak",
    "/.env",
];

#[rustfmt::skip]
struct App {
    queries : [Query; PATHS.len()],
    save    : Action,
    sent    : bool,
    feed    : Stream,
    fed     : u32,
}

fn render(_frame: &Frame, ui: &mut Ui, app: &mut App) {
    for (query, path) in app.queries.iter_mut().zip(PATHS) {
        query.fetch(ui, path);
    }
    if !app.sent {
        app.sent = app.save.send(ui, "/save", b"x");
    }
    app.feed.open(ui, "/feed.bin");
    while let Some(chunk) = app.feed.next_chunk(ui) {
        app.fed += chunk.bytes().len() as u32;
    }
    let hello = app.queries[0].data().and_then(|data| data.text()).unwrap_or("loading");
    ui.text_copy(Style::new(), hello);
    ui.text(Style::new(), ("fed ", app.fed));
    ui.image_path(Style::new(), "/mark.png", "");
}

nak_main!(
    render,
    state: App = App {
        queries: [const { Query::new() }; PATHS.len()],
        save: Action::new(),
        sent: false,
        feed: Stream::new(),
        fed: 0,
    },
    title = "Folder requests"
);
