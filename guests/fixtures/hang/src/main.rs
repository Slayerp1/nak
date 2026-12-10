#![no_std]
#![no_main]

use nak_sdk::{Frame, Ui, nak_main};

fn render(_frame: &Frame, _ui: &mut Ui) {
    loop {
        core::hint::spin_loop();
    }
}

nak_main!(render, title = "Hang");
