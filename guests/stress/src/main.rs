#![no_std]
#![no_main]

use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use nak_sdk::{FrameContext, Style, Ui, heap_alloc, nak_main};

const NODES: u32 = 100;
const NUMBERS: u32 = 100;

static COUNTER_ADDR: AtomicU32 = AtomicU32::new(0);

fn render(ui: &mut Ui, _ctx: &FrameContext) {
    if COUNTER_ADDR.load(Ordering::Relaxed) == 0 {
        let counter = heap_alloc(4, 4).unwrap();
        COUNTER_ADDR.store(counter.expose_provenance() as u32, Ordering::Relaxed);
    }
    let addr = COUNTER_ADDR.load(Ordering::Relaxed);
    let counter = ptr::with_exposed_provenance_mut::<u32>(addr as usize);
    // @SAFETY heap_alloc returned these 4 aligned bytes inside the committed heap and nothing else writes them
    let frames = unsafe {
        let frames = counter.read() + 1;
        counter.write(frames);
        frames
    };
    ui.text_fmt(Style::new(), format_args!("frames: {frames} at {addr:#x}"));
    if frames.is_multiple_of(2) {
        write_numbers(ui);
        write_nodes(ui);
    } else {
        write_nodes(ui);
        write_numbers(ui);
    }
}

fn write_nodes(ui: &mut Ui) {
    for _ in 0..NODES {
        ui.node(Style::new().w(8).h(8));
    }
}

fn write_numbers(ui: &mut Ui) {
    for offset in 0..NUMBERS {
        ui.text(Style::new(), u32::MAX - offset);
    }
}

nak_main!(render, frame_arena_size = 4096);
