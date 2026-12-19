#![no_std]
#![no_main]

use core::hint::black_box;
use core::ptr;

use nak_sdk::{Frame, Style, Ui, Variant, id, nak_main};

const PANIC: u64 = id("panic");
const NULL_WRITE: u64 = id("null-write");
const NULL_FIELD_ADDRESS: usize = 0x10;

fn render(frame: &Frame, ui: &mut Ui) {
    match (frame.route_path(), frame.clicked_id()) {
        ("/panic", _) | (_, PANIC) => unwrap_missing_value(),
        ("/null-write", _) | (_, NULL_WRITE) => write_through_null_pointer(),
        _ => {}
    }
    let palette = ui.palette;
    ui.container(Style::new().pad(24).gap(16).bg(palette.bg), |ui| {
        ui.text(Style::new().font_size(24), "Crash");
        ui.text(
            Style::new(),
            "Each button stops this app with a fault. The banner then shows the address and the function of the fault.",
        );
        ui.row(Style::new().gap(8), |ui| {
            ui.button(PANIC, "Panic on unwrap", Variant::Primary);
            ui.button(NULL_WRITE, "Write through a null pointer", Variant::Secondary);
        });
    });
}

#[inline(never)]
fn unwrap_missing_value() {
    let missing: Option<u32> = black_box(None);
    black_box(missing.unwrap());
}

#[inline(never)]
fn write_through_null_pointer() {
    let field = black_box(NULL_FIELD_ADDRESS) as *mut u32;
    // @SAFETY The write is meant to fault, since the first 64 KB of the guest stay unmapped as a null guard
    unsafe { ptr::write_volatile(field, 0) };
}

nak_main!(render, title = "Crash");
