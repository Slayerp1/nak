use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::encoded_images::tests::{FILES, PNG, encode_png};
use crate::encoded_images::{EncodedImages, IMAGE_CLOCK, decode_levels, parse_header};
use crate::glyphs::HostFonts;
use crate::layout::ClipRect;
use crate::layout::tests::{TestArena, build_column_root, build_encoded_picture};
use crate::renderer::{DecodedImage, MAX_KEPT_BYTES};
use crate::scroll::ScrollStates;
use nak_abi::{CONTAINER_COL, LAYOUT_SCROLL_Y, PRIM_KIND_IMAGE, UiElement};

const VIEW_SERIAL: u64 = 3;
const PICTURE_PRIMITIVES: usize = 64;
const STAGING_BYTES: usize = 64 * 1024;
const FRAMES: usize = 10;
const SLOT_BITS: u32 = 0x00FF_FFFF;
const IMAGE_CLOCK_US: u64 = IMAGE_CLOCK.as_micros() as u64;
const SECOND_US: u64 = 1_000_000;
const FIVE_MINUTES_US: u64 = 300 * SECOND_US;
const TAIL_BYTES: u32 = 4 << 20;
const TAIL_PICTURE_BYTES: u32 = 7 << 19;

// Catches a .rodata picture decoded or uploaded again in a later frame, a picture that draws from another slot in a later
// frame, and a picture outside .rodata that does not wait for a decode.
#[test]
fn a_rodata_picture_decodes_in_its_job_once_and_draws_from_one_image_over_many_frames() {
    let mut frames = PictureFrames::new(TestArena::new());
    let rodata = frames.arena.layout.rodata_offset;
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(rodata, PNG);
    frames.arena.write_bytes(heap, FILES[1]);
    let elements = [
        build_column_root(),
        build_encoded_picture(rodata, PNG),
        build_encoded_picture(heap, FILES[1]),
    ];
    let (first_slots, first_staged) = frames.run(&elements);
    assert_eq!(frames.decodes, 2);
    assert!(first_staged > 0);
    assert!(first_slots.len() == 2 && !first_slots.contains(&(IMAGE_SLOT_NONE & SLOT_BITS)));
    for _ in 1..FRAMES {
        assert_eq!(frames.run(&elements), (first_slots.clone(), 0));
    }
    assert_eq!(frames.decodes, 2);
}

// Catches bytes that changed and keep the image of the bytes before, a decode of the new bytes that lands on the old
// image, and an old image that stays in the table past the frame that brings the new bytes.
#[test]
fn a_heap_picture_whose_bytes_change_gets_a_new_generation_a_new_image_and_its_old_image_retires() {
    let [mut red, mut blue] = [[u8::MAX, 0, 0, u8::MAX], [0, 0, u8::MAX, u8::MAX]]
        .map(|pixel| encode_png([6, 4], &pixel.repeat(24)));
    let len = red.len().max(blue.len());
    red.resize(len, 0);
    blue.resize(len, 0);
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, &red);
    let elements = [build_column_root(), build_encoded_picture(heap, &red)];
    let (old_slots, _) = frames.run(&elements);
    let old = frames.find_picture();
    assert_eq!(frames.run(&elements).0, old_slots);
    frames.arena.write_bytes(heap, &blue);
    let (new_slots, staged) = frames.run(&elements);
    let new = frames.find_picture();
    assert_eq!(frames.decodes, 2);
    assert!(new.generation > old.generation && new_slots != old_slots && staged > 0);
    assert_eq!(frames.table.count_view_images(VIEW_SERIAL), 1);
    frames.table.start_frame(u64::MAX);
    assert_eq!(frames.table.find_decoded(old, 0).slot, None);
    assert_eq!(frames.table.find_decoded(new, 0).slot, Some(new_slots[0]));
}

// Catches a clock of an entry that runs from the last frame that held it, which drops the entries of a page a user reads
// for a minute, so a heap picture on screen decodes and uploads again and a small .rodata picture decodes again in its
// job.
#[test]
fn the_pictures_on_screen_keep_their_entries_and_images_after_5_minutes_without_a_frame() {
    let mut frames = PictureFrames::new(TestArena::new());
    let layout = frames.arena.layout;
    frames.arena.write_bytes(layout.rodata_offset, PNG);
    frames.arena.write_bytes(layout.heap_offset, PNG);
    let shown = [
        build_column_root(),
        build_encoded_picture(layout.rodata_offset, PNG),
        build_encoded_picture(layout.heap_offset, PNG),
    ];
    let (slots, _) = frames.run(&shown);
    frames.now_us = SECOND_US;
    frames.run(&shown);
    let pictures = frames.solver.encoded_pictures().to_vec();
    frames.now_us += FIVE_MINUTES_US;
    (frames.table).expire_clocks(frames.started + Duration::from_micros(frames.now_us));
    assert_eq!(frames.table.count_view_images(VIEW_SERIAL), 2);
    assert_eq!(frames.run(&shown), (slots, 0));
    assert_eq!(frames.solver.encoded_pictures(), pictures);
    assert_eq!(frames.decodes, 2);
    assert_eq!(frames.dead_generation_count, 0);
}

// Catches an entry that a frame leaving its picture out drops, whose picture then decodes and uploads again when it
// returns while its old image waits out its clock beside the new one.
#[test]
fn a_heap_picture_that_returns_within_60_s_keeps_its_generation_and_its_image_serves_it_without_a_second_decode()
 {
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, PNG);
    let shown = [build_column_root(), build_encoded_picture(heap, PNG)];
    let (slots, _) = frames.run(&shown);
    let picture = frames.find_picture();
    frames.now_us = SECOND_US;
    frames.run(&[build_column_root()]);
    frames.now_us += IMAGE_CLOCK_US - 1;
    assert_eq!(frames.run(&shown), (slots, 0));
    assert_eq!(frames.find_picture(), picture);
    assert_eq!(frames.decodes, 1);
}

// Catches an entry that outlives `IMAGE_CLOCK` from the first frame that left it out, and an old image that stays in the
// table beside the new one.
#[test]
fn a_heap_picture_that_returns_after_60_s_gets_a_new_generation_and_its_old_image_retires() {
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, PNG);
    let shown = [build_column_root(), build_encoded_picture(heap, PNG)];
    frames.run(&shown);
    let old = frames.find_picture();
    frames.now_us = SECOND_US;
    frames.run(&[build_column_root()]);
    frames.now_us += IMAGE_CLOCK_US;
    let (slots, staged) = frames.run(&shown);
    assert!(frames.find_picture().generation > old.generation);
    assert!(staged > 0 && !slots.contains(&(IMAGE_SLOT_NONE & SLOT_BITS)));
    assert_eq!(frames.decodes, 2);
    assert_eq!(frames.table.count_view_images(VIEW_SERIAL), 1);
}

// Catches a .rodata picture that parses and decodes inline again at every return, and an entry that outlives
// `IMAGE_CLOCK`, whose picture would then wait for a decode thread once its image leaves.
#[test]
fn a_rodata_picture_that_returns_within_60_s_does_not_decode_again_and_after_60_s_decodes_in_the_frame_that_brings_it()
 {
    let mut frames = PictureFrames::new(TestArena::new());
    let rodata = frames.arena.layout.rodata_offset;
    frames.arena.write_bytes(rodata, PNG);
    let shown = [build_column_root(), build_encoded_picture(rodata, PNG)];
    let empty = [build_column_root()];
    let (slots, _) = frames.run(&shown);
    frames.now_us = SECOND_US;
    frames.run(&empty);
    frames.now_us += IMAGE_CLOCK_US - 1;
    assert_eq!(frames.run(&shown), (slots.clone(), 0));
    assert_eq!(frames.decodes, 1);
    frames.now_us += SECOND_US;
    frames.run(&empty);
    frames.now_us += IMAGE_CLOCK_US;
    assert_eq!(frames.run(&shown).0, slots);
    assert_eq!(frames.decodes, 2);
}

// Catches a .rodata entry that takes its image along when it leaves by time, though its bytes come back under the same
// key and generation, so the picture that returns in that frame uploads again.
#[test]
fn a_rodata_image_stays_cached_when_its_entry_leaves_by_time() {
    let mut frames = PictureFrames::new(TestArena::new());
    let rodata = frames.arena.layout.rodata_offset;
    frames.arena.write_bytes(rodata, PNG);
    let shown = [build_column_root(), build_encoded_picture(rodata, PNG)];
    let (slots, _) = frames.run(&shown);
    frames.now_us = SECOND_US;
    frames.run(&[build_column_root()]);
    frames.now_us += IMAGE_CLOCK_US;
    assert_eq!(frames.run(&shown), (slots, 0));
    assert_eq!(frames.decodes, 2);
}

// Catches a copy dropped for room whose image stays cached in the table, where nothing can draw it again.
#[test]
fn an_unseen_heap_entry_dropped_for_room_retires_its_cached_image() {
    let mut frames = PictureFrames::new(TestArena::new());
    frames.frame_bytes_used = TAIL_BYTES;
    let layout = frames.arena.layout;
    let start = layout.frame_arena_offset + layout.frame_arena_size - TAIL_BYTES;
    frames.arena.write_bytes(start, PNG);
    let build_frame = |shorter: u32| {
        let picture = UiElement {
            text_len: TAIL_PICTURE_BYTES - shorter,
            ..build_encoded_picture(start, PNG)
        };
        [build_column_root(), picture]
    };
    let mut pictures = Vec::new();
    for shorter in 0..5 {
        frames.run(&build_frame(shorter));
        pictures.push(frames.find_picture());
    }
    assert_eq!(frames.images.count_entries(), 4);
    assert_eq!(frames.table.count_view_images(VIEW_SERIAL), 4);
    frames.table.start_frame(u64::MAX);
    assert_eq!(frames.table.find_decoded(pictures[0], 0).slot, None);
    assert!(frames.table.find_decoded(pictures[1], 0).is_served);
}

// Catches levels a View holds for a picture the solve left out, which stay counted against every later decode until the
// View ends.
#[test]
fn the_levels_of_a_picture_the_solve_leaves_out_drop_at_the_next_placement() {
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, PNG);
    frames.run(&[build_column_root(), build_encoded_picture(heap, PNG)]);
    let picture = frames.find_picture();
    let counted = Arc::new(());
    let levels = DecodedLevels {
        budget_guard: Some(Box::new(Arc::clone(&counted))),
        ..decode_levels(PNG, parse_header(PNG).unwrap(), 0).unwrap()
    };
    (frames.image_decodes).keep_levels(picture.entry, picture.generation, levels);
    frames.run(&[build_column_root()]);
    assert_eq!(Arc::strong_count(&counted), 1);
}

// Catches a late decode of a smaller level that replaces the larger levels held, so the next placement drops them and
// asks for a third decode.
#[test]
fn a_late_decode_of_a_smaller_level_leaves_the_larger_levels_held() {
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, PNG);
    frames.solve(&[build_column_root(), build_encoded_picture(heap, PNG)]);
    let picture = frames.find_picture();
    let header = parse_header(PNG).unwrap();
    for level in [0, 3] {
        let levels = decode_levels(PNG, header, level).unwrap();
        (frames.image_decodes).keep_levels(picture.entry, picture.generation, levels);
    }
    frames.table.start_frame(1);
    (frames.image_decodes).place(
        &frames.solver,
        VIEW_SERIAL,
        &mut frames.table,
        &mut frames.primitives,
    );
    assert!(frames.image_decodes.requests().is_empty());
    let uploads: Vec<_> = (frames.image_decodes.uploads.iter())
        .map(|upload| upload.key)
        .collect();
    assert_eq!(uploads, [picture.build_key(0)]);
}

// Catches a picture in the decode margin that waits for its decode until it shows, which a scroll then meets as an empty
// box.
#[test]
fn a_picture_in_the_decode_margin_decodes_and_uploads_before_it_shows_and_draws_at_once_when_it_does()
 {
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    let starts = [heap, heap + 512];
    for start in starts {
        frames.arena.write_bytes(start, PNG);
    }
    let build_frame = |scroller_height: u16| {
        let scroller = UiElement {
            id: 1,
            parent_idx: 0,
            layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
            width: 40,
            height: scroller_height,
            ..UiElement::default()
        };
        let picture = |start| UiElement {
            parent_idx: 1,
            width: 40,
            height: 40,
            ..build_encoded_picture(start, PNG)
        };
        [
            build_column_root(),
            scroller,
            picture(starts[0]),
            picture(starts[1]),
        ]
    };
    let (slots, _) = frames.run(&build_frame(40));
    assert_eq!(slots.len(), 1);
    assert_eq!(frames.decodes, 2);
    frames.run(&build_frame(40));
    let (slots, staged) = frames.run(&build_frame(80));
    assert_eq!(frames.decodes, 2);
    assert_eq!(staged, 0);
    assert!(slots.len() == 2 && !slots.contains(&(IMAGE_SLOT_NONE & SLOT_BITS)));
}

struct PictureFrames {
    arena: TestArena,
    solver: LayoutSolver,
    images: EncodedImages,
    image_decodes: ImageDecodes,
    table: ImageTable,
    fonts: HostFonts,
    staging: Vec<u8>,
    primitives: Vec<GpuPrimitive>,
    frame: u64,
    decodes: usize,
    started: Instant,
    now_us: u64,
    frame_bytes_used: u32,
    dead_generation_count: usize,
}

impl PictureFrames {
    fn new(arena: TestArena) -> Self {
        Self {
            arena,
            solver: LayoutSolver::new(),
            images: EncodedImages::default(),
            image_decodes: ImageDecodes::default(),
            table: ImageTable::new(64, 4096, MAX_KEPT_BYTES),
            fonts: HostFonts::with_empty_system(),
            staging: vec![0; STAGING_BYTES],
            primitives: vec![GpuPrimitive::default(); PICTURE_PRIMITIVES],
            frame: 0,
            decodes: 0,
            started: Instant::now(),
            now_us: 0,
            frame_bytes_used: 0,
            dead_generation_count: 0,
        }
    }

    // Runs Pass 0, the solve, both placements and the decodes the frame asks for on this thread, as `--screenshot` does,
    // and returns the slot each picture draws from and the bytes the frame staged
    fn run(&mut self, elements: &[UiElement]) -> (Vec<u32>, usize) {
        let emitted = self.solve(elements);
        self.frame += 1;
        self.table.start_frame(self.frame);
        let place = |frames: &mut Self| {
            (frames.image_decodes).place(
                &frames.solver,
                VIEW_SERIAL,
                &mut frames.table,
                &mut frames.primitives,
            );
        };
        place(self);
        for request in self.image_decodes.take_requests() {
            self.decode(request);
        }
        place(self);
        for margin_picture in self.solver.margin_pictures() {
            let decodes = &mut self.image_decodes;
            decodes.place_margin_picture(
                &self.solver,
                margin_picture,
                VIEW_SERIAL,
                &mut self.table,
            );
        }
        (self.image_decodes).stage(
            &self.solver,
            &mut self.table,
            &mut self.staging,
            &mut self.primitives,
        );
        (self.image_decodes).stage_margin(&self.solver, &mut self.table, &mut self.staging);
        let staged = self.table.staged_bytes();
        (self.table).finish_frame(self.started + Duration::from_micros(self.now_us));
        // The decode threads answer a margin request after the frame, and a later frame stages its strips
        for request in self.image_decodes.margin_requests().to_vec() {
            self.decode(request);
        }
        let slots = (self.primitives[..emitted].iter())
            .filter(|primitive| primitive.kind_and_offset >> 24 == PRIM_KIND_IMAGE)
            .map(|primitive| primitive.kind_and_offset & SLOT_BITS)
            .collect();
        (slots, staged)
    }

    // Runs Pass 0 and the solve at `now_us`, takes what the job leaves for the View as `adopt_render` does, and returns
    // the count of primitives
    fn solve(&mut self, elements: &[UiElement]) -> usize {
        let images = &mut self.images;
        (self.arena)
            .capture_at(
                &mut self.solver,
                elements,
                self.frame_bytes_used,
                self.now_us,
                images,
            )
            .unwrap();
        for decoded in self.images.take_inline_levels() {
            (self.image_decodes).keep_levels(decoded.entry, decoded.generation, decoded.levels);
            self.decodes += 1;
        }
        let dead = self.images.take_dead_generations();
        self.dead_generation_count += dead.len();
        (self.image_decodes).add_dead_generations(dead);
        let solved = self.solver.solve(
            ClipRect::from_viewport(0, 0, 400, 300),
            &ScrollStates::default(),
            -1,
            -1,
            0,
            None,
            None,
            &mut self.fonts,
            &mut self.primitives,
        );
        solved.emitted_primitives
    }

    fn decode(&mut self, request: DecodeRequest) {
        let arena = self.arena.view();
        let source = (self.images)
            .find_source(&arena, request.entry, request.generation)
            .unwrap();
        let levels = decode_levels(&source.bytes, source.header, request.level).unwrap();
        (self.image_decodes).keep_levels(request.entry, request.generation, levels);
        self.decodes += 1;
    }

    fn find_picture(&self) -> DecodedImage {
        let picture = self.solver.encoded_pictures()[0];
        DecodedImage {
            view_serial: VIEW_SERIAL,
            entry: picture.entry,
            generation: picture.generation,
            size: [picture.size_word as u16, (picture.size_word >> 16) as u16],
        }
    }
}
