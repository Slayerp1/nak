#![no_std]
#![no_main]

use core::ptr;
use core::sync::atomic::{AtomicU32, Ordering};

use nak_sdk::{Frame, Paint, Style, Ui, heap_alloc, nak_main};

const NODES: u32 = 800;
const NUMBERS: u32 = 800;
const PAINT_FILLER_NODES: u32 = 300;
const PAINTS: u32 = 200;
const PAINT_MIN_W: u16 = 8;
const FRAME_ARENA_SIZE: u32 = 64 * 1024;
const OVERSIZED_PART_LEN: usize = FRAME_ARENA_SIZE as usize + 1;
const OVERSIZED_PARTS_PERIOD: u32 = 3;
const PAINTS_PERIOD: u32 = 4;

static COUNTER_ADDR: AtomicU32 = AtomicU32::new(0);

fn render(_frame: &Frame, ui: &mut Ui) {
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
    ui.label(format_args!("frames: {frames} at {addr:#x}"));
    if frames.is_multiple_of(PAINTS_PERIOD) {
        write_nodes(ui, PAINT_FILLER_NODES);
        write_paints(ui);
    } else if frames.is_multiple_of(OVERSIZED_PARTS_PERIOD) {
        write_oversized_parts(ui, frames);
    } else if frames.is_multiple_of(2) {
        write_numbers(ui);
        write_nodes(ui, NODES);
    } else {
        write_nodes(ui, NODES);
        write_numbers(ui);
    }
}

fn write_nodes(ui: &mut Ui, count: u32) {
    for _ in 0..count {
        ui.element(Style::new().w(8).h(8));
    }
}

fn write_numbers(ui: &mut Ui) {
    for offset in 0..NUMBERS {
        ui.label(u32::MAX - offset);
    }
}

fn write_paints(ui: &mut Ui) {
    let sized = ui.bake(Style::new().w(8).h(8).min_w(PAINT_MIN_W));
    for color in 1..=PAINTS {
        let hover = Paint::new().bg(color);
        let active = Paint::new().radius(color as u16);
        ui.element(sized.hover(hover).active(active));
    }
}

fn write_oversized_parts(ui: &mut Ui, frames: u32) {
    let oversized = [b' '; OVERSIZED_PART_LEN];
    let text = core::str::from_utf8(&oversized).unwrap_or_default();
    ui.label((text, frames));
    ui.element(Style::new().w(8).h(8));
}

nak_main!(
    render,
    frame_arena_size = FRAME_ARENA_SIZE,
    title = "Stress"
);
