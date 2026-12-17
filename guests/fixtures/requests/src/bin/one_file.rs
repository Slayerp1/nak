#![no_std]
#![no_main]

use nak_sdk::net::{Query, Stream};
use nak_sdk::{Frame, Style, Ui, nak_main};

const PICTURE_PATH: &str = "/photos/pattern.png";
const NOTE_PATH: &str = "/notes.txt";
const DATA_PATH: &str = "/data/world.bin";
const FNV_OFFSET: u32 = 0x811c_9dc5;
const FNV_PRIME: u32 = 0x0100_0193;

struct App {
    note: Query,
    data: StreamSum,
    small: StreamSum,
}

/// A stream with the length and the checksum of the chunks it gave.
struct StreamSum {
    stream: Stream,
    len: u32,
    sum: u32,
}

impl StreamSum {
    const fn new() -> Self {
        Self {
            stream: Stream::new(),
            len: 0,
            sum: FNV_OFFSET,
        }
    }
}

fn render(_frame: &Frame, ui: &mut Ui, app: &mut App) {
    ui.container(Style::new().gap(8), |ui| show_assets(ui, app));
}

// The note is read whole as a `Query` and again as a `Stream` that fits its first chunk
fn show_assets(ui: &mut Ui, app: &mut App) {
    ui.image_path(Style::new(), PICTURE_PATH, "");
    app.note.fetch(ui, NOTE_PATH);
    match (app.note.data(), app.note.error()) {
        (Some(note), _) => {
            let bytes = note.bytes();
            ui.text(
                Style::new(),
                ("note ", bytes.len() as u32, " ", add_to_sum(FNV_OFFSET, bytes)),
            );
        }
        (None, Some(error)) => ui.text(Style::new(), ("note error ", error.as_str())),
        (None, None) => ui.text(Style::new(), "note loading"),
    }
    show_stream(ui, "data ", DATA_PATH, &mut app.data);
    show_stream(ui, "small ", NOTE_PATH, &mut app.small);
}

fn show_stream(ui: &mut Ui, label: &'static str, path: &str, sum: &mut StreamSum) {
    sum.stream.open(ui, path);
    while let Some(chunk) = sum.stream.next_chunk(ui) {
        sum.len += chunk.bytes().len() as u32;
        sum.sum = add_to_sum(sum.sum, chunk.bytes());
    }
    ui.text(Style::new(), (label, sum.len, " ", sum.sum));
    match sum.stream.error() {
        Some(error) => ui.text(Style::new(), (label, "error ", error.as_str())),
        None => ui.text(Style::new(), (label, "end ", u32::from(sum.stream.is_ended()))),
    }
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
        note: Query::new(),
        data: StreamSum::new(),
        small: StreamSum::new(),
    },
    title = "One file"
);
