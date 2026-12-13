#![no_std]
#![no_main]

use nak_sdk::net::{Query, Stream};
use nak_sdk::{Frame, Style, Ui, nak_main};

const FILE_PATH: &str = "/data/world.bin";
const AFTER_PATH: &str = "/data/after.bin";
const REFUSED_PATHS: [&str; 4] = [
    "/data/absent.bin",
    "/data/world.key",
    "/index.nak",
    "/data/../world.bin",
];
const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

#[rustfmt::skip]
struct App {
    file      : Stream,
    file_len  : u32,
    file_sum  : u32,
    streams   : [Stream; REFUSED_PATHS.len()],
    queries   : [Query; REFUSED_PATHS.len()],
    after     : Stream,
    after_len : u32,
    after_sum : u32,
}

fn render(_frame: &Frame, ui: &mut Ui, app: &mut App) {
    app.file.open(ui, FILE_PATH);
    while let Some(chunk) = app.file.next_chunk(ui) {
        app.file_len += chunk.bytes().len() as u32;
        app.file_sum = add_to_sum(app.file_sum, chunk.bytes());
    }
    let mut refused = 0;
    for (at, path) in REFUSED_PATHS.into_iter().enumerate() {
        app.streams[at].open(ui, path);
        app.queries[at].fetch(ui, path);
        if app.streams[at].error().is_some() && app.queries[at].error().is_some() {
            refused += 1;
        }
    }
    if refused == REFUSED_PATHS.len() {
        app.after.open(ui, AFTER_PATH);
        while let Some(chunk) = app.after.next_chunk(ui) {
            app.after_len += chunk.bytes().len() as u32;
            app.after_sum = add_to_sum(app.after_sum, chunk.bytes());
        }
    }
    let file_end = u32::from(app.file.is_ended() && app.file.error().is_none());
    let after_end = u32::from(app.after.is_ended() && app.after.error().is_none());
    ui.text(Style::new(), ("file ", app.file_len, " ", app.file_sum));
    ui.text(Style::new(), ("file end ", file_end));
    ui.text(Style::new(), ("after ", app.after_len, " ", app.after_sum));
    ui.text(Style::new(), ("after end ", after_end));
}

fn add_to_sum(mut sum: u32, bytes: &[u8]) -> u32 {
    for &byte in bytes {
        sum = (sum ^ u32::from(byte)).wrapping_mul(FNV_PRIME);
    }
    sum
}

nak_main!(
    render,
    state: App = App {
        file: Stream::new(),
        file_len: 0,
        file_sum: FNV_OFFSET,
        streams: [const { Stream::new() }; REFUSED_PATHS.len()],
        queries: [const { Query::new() }; REFUSED_PATHS.len()],
        after: Stream::new(),
        after_len: 0,
        after_sum: FNV_OFFSET,
    },
    title = "Static stream"
);
