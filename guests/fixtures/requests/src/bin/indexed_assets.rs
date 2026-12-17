#![no_std]
#![no_main]

use nak_sdk::net::{NetError, Query, Stream};
use nak_sdk::{Frame, Style, Ui, nak_main};

const PICTURES: [&str; 2] = ["/photos/a.png", "/photos/b.png?v=2"];
const NOTE_PATH: &str = "/data/note.txt";
const STALE_NOTE_PATH: &str = "/data/stale.txt";
const WORLD_PATH: &str = "/data/world.bin";
const STALE_WORLD_PATH: &str = "/data/stale.bin";

#[rustfmt::skip]
struct App {
    note        : Query,
    stale_note  : Query,
    world       : Stream,
    world_len   : u32,
    stale_world : Stream,
    stale_len   : u32,
}

fn render(_frame: &Frame, ui: &mut Ui, app: &mut App) {
    ui.container(Style::new().gap(8), |ui| {
        for path in PICTURES {
            ui.image_path(Style::new(), path, "");
        }
    });
    app.note.fetch(ui, NOTE_PATH);
    app.stale_note.fetch(ui, STALE_NOTE_PATH);
    app.world.open(ui, WORLD_PATH);
    while let Some(chunk) = app.world.next_chunk(ui) {
        app.world_len += chunk.bytes().len() as u32;
    }
    app.stale_world.open(ui, STALE_WORLD_PATH);
    while let Some(chunk) = app.stale_world.next_chunk(ui) {
        app.stale_len += chunk.bytes().len() as u32;
    }
    let note = app.note.data().and_then(|data| data.text()).unwrap_or("note pending");
    ui.text_copy(Style::new(), note);
    let stale_note = match (app.stale_note.data(), app.stale_note.error()) {
        (Some(_), _) => "taken",
        (None, error) => describe(error),
    };
    ui.text(Style::new(), ("stale note ", stale_note));
    ui.text(Style::new(), ("world ", app.world_len, " ", describe_end(&app.world)));
    ui.text(
        Style::new(),
        ("stale world ", app.stale_len, " ", describe_end(&app.stale_world)),
    );
}

fn describe(error: Option<NetError>) -> &'static str {
    error.map_or("pending", |error| error.as_str())
}

fn describe_end(stream: &Stream) -> &'static str {
    match (stream.is_ended(), stream.error()) {
        (false, _) => "open",
        (true, None) => "ended",
        (true, error) => describe(error),
    }
}

nak_main!(
    render,
    state: App = App {
        note: Query::new(),
        stale_note: Query::new(),
        world: Stream::new(),
        world_len: 0,
        stale_world: Stream::new(),
        stale_len: 0,
    },
    title = "Indexed assets"
);
