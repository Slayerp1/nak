#![no_std]
#![no_main]

use core::sync::atomic::{AtomicU32, Ordering};

use nak_sdk::{FrameContext, Style, Ui, id, nak_main};

const GREETING: &str = "hello from nak";
const BUTTON: u64 = id("button");

static CLICKS: AtomicU32 = AtomicU32::new(0);

fn render(ui: &mut Ui, _ctx: &FrameContext) {
    ui.container(Style::new().col().pad(16).gap(8).bg(0x1E1E_2EFF), |ui| {
        ui.text(Style::new().font(20).text_color(0xFFFF_FFFF), GREETING);
        let button = Style::new()
            .id(BUTTON)
            .w(120)
            .h(32)
            .bg(0x89B4_FAFF)
            .radius(6);
        if ui.node(button).clicked {
            CLICKS.store(CLICKS.load(Ordering::Relaxed) + 1, Ordering::Relaxed);
        }
        let clicks = CLICKS.load(Ordering::Relaxed);
        let label = Style::new().font(16).text_color(0xCDD6_F4FF);
        ui.text_fmt(label, format_args!("clicks: {clicks}"));
        let mut buf = [0u8; 4];
        ui.text_copy(
            label,
            char::from(b'A' + (clicks % 26) as u8).encode_utf8(&mut buf),
        );
    });
}

nak_main!(render);
