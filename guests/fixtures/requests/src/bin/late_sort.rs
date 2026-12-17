#![no_std]
#![no_main]

use nak_sdk::net::Query;
use nak_sdk::{Frame, Style, Ui, hex, nak_main};

const NUMBERS: usize = 300_000;
const WAITING_COLOR: u32 = hex("#F9E2AF");
const SORTED_COLOR: u32 = hex("#A6E3A1");
const UNSORTED_COLOR: u32 = hex("#F38BA8");

struct App {
    seed: Query,
    numbers: [u32; NUMBERS],
}

fn render(_frame: &Frame, ui: &mut Ui, app: &mut App) {
    app.seed.fetch(ui, "/seed.txt");
    let color = match app.seed.data() {
        None => WAITING_COLOR,
        Some(seed) => {
            fill_numbers(&mut app.numbers, seed.bytes());
            app.numbers.sort_unstable();
            if app.numbers.is_sorted() {
                SORTED_COLOR
            } else {
                UNSORTED_COLOR
            }
        }
    };
    ui.element(Style::new().expand_w().expand_h().bg(color));
}

fn fill_numbers(numbers: &mut [u32], seed: &[u8]) {
    let mut state = seed.iter().fold(1, |state, &byte| state * 31 + u32::from(byte));
    for number in numbers {
        state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        *number = state;
    }
}

nak_main!(
    render,
    state: App = App {
        seed: Query::new(),
        numbers: [0; NUMBERS],
    },
    title = "Late sort"
);
