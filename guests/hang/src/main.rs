#![no_std]
#![no_main]

use nak_sdk::{Frame, Ui, nak_main};

fn render(_ui: &mut Ui, _frame: &Frame) {
    loop {
        core::hint::spin_loop();
    }
}

nak_main!(render, title = "Hang");
