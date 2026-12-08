use std::iter;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::*;
use crate::encoded_images::tests::{FILES, PNG, encode_png, with_png_size};
use crate::encoded_images::{EncodedImages, IMAGE_CLOCK, calculate_chain_bytes, decode_levels, parse_header};
use crate::glyphs::HostFonts;
use crate::gpu_primitive::PRIM_KIND_IMAGE;
use crate::layout::ClipRect;
use crate::layout::tests::{TestArena, build_column_root, build_encoded_picture, build_image_record};
use crate::renderer::{DecodedImage, ImageSource, MAX_DRAWN_BYTES, MAX_KEPT_BYTES};
use crate::scroll::ScrollStates;
use crate::shell::MAX_VIEWS;
use nak_abi::element::{CONTAINER_COL, CONTAINER_ROW, IMAGE_FIT_NONE, LAYOUT_SCROLL_Y, UiElement};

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
const PATTERN_SIZE: [u16; 2] = [6, 4];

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
    let [mut red, mut blue] =
        [[u8::MAX, 0, 0, u8::MAX], [0, 0, u8::MAX, u8::MAX]].map(|pixel| encode_png([6, 4], &pixel.repeat(24)));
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
    assert!(new.id.generation > old.id.generation && new_slots != old_slots && staged > 0);
    assert_eq!(frames.table.count_view_images(VIEW_SERIAL), 1);
    frames.table.start_frame(u64::MAX);
    assert_eq!(frames.table.find_decoded(old, 0, 0).slot, None);
    assert_eq!(frames.table.find_decoded(new, 0, 0).slot, Some(new_slots[0]));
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
fn a_heap_picture_that_returns_within_60_s_keeps_its_generation_and_its_image_serves_it_without_a_second_decode() {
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
    assert!(frames.find_picture().id.generation > old.id.generation);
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
    assert_eq!(frames.table.find_decoded(pictures[0], 0, 0).slot, None);
    assert_eq!(frames.table.find_decoded(pictures[1], 0, 0).need, ImageNeed::Served);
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
    (frames.image_decodes).keep_levels(picture.id, levels);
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
        (frames.image_decodes).keep_levels(picture.id, levels);
    }
    frames.table.start_frame(1);
    (frames.image_decodes).place(&frames.solver, VIEW_SERIAL, &mut frames.table, &mut frames.primitives);
    assert!(frames.image_decodes.requests().is_empty());
    let uploads: Vec<_> = (frames.image_decodes.uploads.iter()).map(|upload| upload.key).collect();
    assert_eq!(uploads, [picture.build_key(0)]);
}

// Catches levels of another size than the picture, which a refetched path picture gets from a decode of its old file,
// staged as the levels of the new size past the end of their bytes
#[test]
fn levels_of_another_size_than_the_picture_decode_again() {
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, PNG);
    frames.solve(&[build_column_root(), build_encoded_picture(heap, PNG)]);
    let picture = frames.find_picture();
    let other = encode_png([4, 4], &[u8::MAX; 4 * 4 * 4]);
    let levels = decode_levels(&other, parse_header(&other).unwrap(), 0).unwrap();
    (frames.image_decodes).keep_levels(picture.id, levels);
    frames.table.start_frame(1);
    (frames.image_decodes).place(&frames.solver, VIEW_SERIAL, &mut frames.table, &mut frames.primitives);
    assert!(frames.image_decodes.uploads.is_empty());
    let requests: Vec<_> = (frames.image_decodes.requests().iter())
        .map(|request| request.id)
        .collect();
    assert_eq!(requests, [picture.id]);
}

// Catches two pictures of one key in a frame, as one path under two fragments, that stage the key twice and count two
// stalled frames in one frame, so its image retires at half its wait
#[test]
fn two_uploads_of_one_key_in_a_frame_count_one_stalled_frame() {
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, PNG);
    frames.solve(&[build_column_root(), build_encoded_picture(heap, PNG)]);
    let picture = frames.find_picture();
    let levels = decode_levels(PNG, parse_header(PNG).unwrap(), 0).unwrap();
    (frames.image_decodes).keep_levels(picture.id, levels);
    for frame in 1..=u64::from(MAX_STALLED_FRAMES) / 2 + 1 {
        frames.table.start_frame(frame);
        (frames.image_decodes).place(&frames.solver, VIEW_SERIAL, &mut frames.table, &mut frames.primitives);
        assert!(
            frames.image_decodes.requests().is_empty(),
            "the image retired before frame {frame}"
        );
        let [ImageUpload { index, key }] = frames.image_decodes.uploads[..] else {
            panic!("one upload of the picture");
        };
        frames.image_decodes.uploads.push(ImageUpload { index, key });
        (frames.image_decodes).stage(&frames.solver, &mut frames.table, &mut [], &mut frames.primitives);
        frames.table.finish_frame(Instant::now());
    }
}

// Catches a picture in the decode margin that waits for its decode until it shows, which a scroll then meets as an empty
// box, and a margin picture past the share that a scroll decodes again once it shows.
#[test]
fn a_picture_in_the_decode_margin_decodes_and_uploads_before_it_shows_and_draws_at_once_when_it_does() {
    let [whole, half] = [0, 1].map(|level| calculate_chain_bytes(PATTERN_SIZE, level) as u64);
    for drawn_limit in [MAX_DRAWN_BYTES, whole + half] {
        let mut frames = PictureFrames::new(TestArena::new());
        frames.table.set_drawn_limit(drawn_limit);
        let heap = frames.arena.layout.heap_offset;
        let starts = [heap, heap + 512];
        for start in starts {
            frames.arena.write_bytes(start, PNG);
        }
        let build_frame = |scroller_height: u16| {
            let scroller = UiElement {
                id: 1,
                parent_index: 0,
                layout_flags: CONTAINER_COL | LAYOUT_SCROLL_Y,
                width: 40,
                height: scroller_height,
                ..UiElement::default()
            };
            let picture = |start| UiElement {
                parent_index: 1,
                width: 40,
                height: 40,
                ..build_encoded_picture(start, PNG)
            };
            [build_column_root(), scroller, picture(starts[0]), picture(starts[1])]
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
}

// Catches a count of frames without a slot that a frame short of new images leaves running, which drops levels a View
// stages in its next frame, levels that drop before the third such frame in a row, and levels alternating frames hold.
#[test]
fn held_levels_drop_at_the_third_frame_in_a_row_without_a_free_slot_and_at_the_128th_that_waits() {
    let build_held = || HeldLevels {
        levels: Some(decode_levels(PNG, parse_header(PNG).unwrap(), 0).unwrap()),
        is_kept: false,
        frames_without_slot: 0,
        frames_waiting: 0,
    };
    let mut held = build_held();
    let [without_slot, pending] = [StagedStrips::WithoutSlot, StagedStrips::Pending];
    for staged in [without_slot, without_slot, pending, without_slot, without_slot] {
        held.count_frame(staged);
    }
    assert!(held.levels.is_some());
    held.count_frame(without_slot);
    assert!(held.levels.is_none());
    let mut held = build_held();
    let alternating = [without_slot, pending].into_iter().cycle();
    for staged in alternating.take(usize::from(MAX_STALLED_FRAMES) - 1) {
        held.count_frame(staged);
    }
    assert!(held.levels.is_some());
    held.count_frame(pending);
    assert!(held.levels.is_none());
}

// Catches levels held for as long as raw pictures take every slot that frees, which keeps their bytes on the count of the
// decode threads and stops every decode once that count is full, and levels that leave while a slot is on its way.
#[test]
fn levels_without_a_free_slot_leave_the_count_of_the_decode_threads_at_the_third_frame_in_a_row() {
    let mut frames = PictureFrames::new(TestArena::new());
    frames.table = ImageTable::new(MAX_VIEWS as u32, 4096, MAX_KEPT_BYTES);
    fill_with_retiring_raw_pictures(&mut frames.table);
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, PNG);
    let elements = [build_column_root(), build_encoded_picture(heap, PNG)];
    frames.solve(&elements);
    let counted = Arc::new(());
    let levels = DecodedLevels {
        budget_guard: Some(Box::new(Arc::clone(&counted))),
        ..decode_levels(PNG, parse_header(PNG).unwrap(), 0).unwrap()
    };
    (frames.image_decodes).keep_levels(frames.find_picture().id, levels);
    let held: Vec<_> = (0..3)
        .map(|_| {
            frames.run(&elements);
            Arc::strong_count(&counted)
        })
        .collect();
    assert_eq!(held, [2, 2, 1]);
    assert_eq!(frames.decodes, 0);
    frames.run(&elements);
    assert_eq!(frames.decodes, 1);
}

// Catches the levels of a new picture dropped while the slot of the cached image a scroll evicted is on its way, which
// asks for a second decode of every picture a full share scrolls to.
#[test]
fn a_scroll_that_evicts_keeps_the_levels_of_its_new_picture_until_the_freed_slot_takes_them() {
    let mut frames = PictureFrames::new(TestArena::new());
    frames.table = ImageTable::new(MAX_VIEWS as u32, 4096, MAX_KEPT_BYTES);
    let first = frames.arena.layout.heap_offset;
    let second = first + PNG.len() as u32;
    for offset in [first, second] {
        frames.arena.write_bytes(offset, PNG);
    }
    let show = |offset| [build_column_root(), build_encoded_picture(offset, PNG)];
    frames.run(&show(first));
    frames.run(&[build_column_root()]);
    for _ in 0..FRAMES_IN_FLIGHT {
        let (slots, _) = frames.run(&show(second));
        assert_eq!(slots, [IMAGE_SLOT_NONE & SLOT_BITS]);
    }
    frames.table.free_every_retired_slot();
    let (slots, staged) = frames.run(&show(second));
    assert!(staged > 0 && slots != [IMAGE_SLOT_NONE & SLOT_BITS]);
    assert_eq!(frames.decodes, 2);
}

// Catches pictures that count their images past the share of their View, which 20 keys of one PNG of 11,585 by 11,585
// drawn at their whole size turn into 13.6 GiB of images, and a picture past the share that asks for no level. The levels
// of 1 by 1 that the pictures after a spent share take pass it by 4 bytes each.
#[test]
fn twenty_keys_of_a_picture_of_11585_by_11585_ask_for_levels_whose_chains_stay_under_the_share() {
    let side = 11_585;
    let huge = with_png_size(side, side);
    let mut frames = PictureFrames::new(TestArena::new());
    frames.table = ImageTable::new(64, side, MAX_KEPT_BYTES);
    let heap = frames.arena.layout.heap_offset;
    frames.arena.write_bytes(heap, &huge);
    let record = build_image_record(0, 0, IMAGE_FIT_NONE);
    frames.frame_bytes_used = frames.arena.write_ext_table(&record);
    let row = UiElement {
        parent_index: 0,
        layout_flags: CONTAINER_ROW,
        ..UiElement::default()
    };
    let keys = (0..20).map(|longer| UiElement {
        parent_index: 1,
        width: 20,
        height: 20,
        ext_index: 1,
        text_len: huge.len() as u32 + longer,
        ..build_encoded_picture(heap, &huge)
    });
    let elements: Vec<_> = [build_column_root(), row].into_iter().chain(keys).collect();
    let levels = frames.place_once(&elements);
    let size = [side as u16; 2];
    let last = count_levels(size) - 1;
    let bytes: u64 = (levels.iter())
        .map(|&level| calculate_chain_bytes(size, level) as u64)
        .sum();
    let floored = levels.iter().filter(|&&level| level == last).count() as u64;
    assert_eq!(levels.len(), 20);
    assert!(levels[..3] == [0; 3] && levels.is_sorted() && floored > 0);
    assert!(
        bytes - 4 * floored <= MAX_DRAWN_BYTES,
        "{bytes} B for the levels {levels:?}"
    );
}

// Catches new pictures ahead of the old ones that push the bytes of the View past its share, an old picture past the share
// that its large image still serves, and an old picture whose share shrank that draws its box meanwhile.
#[test]
fn new_pictures_ahead_of_old_ones_move_the_old_ones_to_smaller_levels_drawn_from_their_large_images_meanwhile() {
    let [whole, half] = [0, 1].map(|level| calculate_chain_bytes(PATTERN_SIZE, level) as u64);
    let share = 2 * whole + half + 1;
    let mut frames = PictureFrames::new(TestArena::new());
    frames.table = ImageTable::new(64, 4096, share);
    frames.table.set_drawn_limit(share);
    let heap = frames.arena.layout.heap_offset;
    let [old_a, old_b, new] = [0, 1, 2].map(|index| heap + index * 512);
    for offset in [old_a, old_b, new] {
        frames.arena.write_bytes(offset, PNG);
    }
    let show = |offsets: &[u32]| -> Vec<UiElement> {
        let pictures = offsets.iter().map(|&offset| build_encoded_picture(offset, PNG));
        iter::once(build_column_root()).chain(pictures).collect()
    };
    let (first_slots, _) = frames.run(&show(&[old_a, old_b]));
    frames.place_once(&show(&[new, old_a, old_b]));
    assert_ne!(frames.image_decodes.slots[2], IMAGE_SLOT_NONE);
    frames.table.set_shown_views(2);
    frames.place_once(&show(&[old_a, old_b]));
    assert_ne!(frames.image_decodes.slots[1], IMAGE_SLOT_NONE);
    frames.table.set_shown_views(1);
    let (slots, _) = frames.run(&show(&[new, old_a, old_b]));
    assert!(!slots.contains(&(IMAGE_SLOT_NONE & SLOT_BITS)));
    assert_eq!(slots[1], first_slots[0]);
    assert_ne!(slots[2], first_slots[1]);
    let [new, old_a, old_b] = [0, 1, 2].map(|index| frames.build_picture(index));
    frames.table.start_frame(u64::MAX);
    for (picture, level) in [(new, 0), (old_a, 0), (old_b, 1)] {
        assert_eq!(frames.table.find_decoded(picture, level, level).need, ImageNeed::Served);
    }
}

// Catches a picture that counts its target level while a larger image of it uploads, so the next one decodes again.
#[test]
fn a_picture_counts_the_larger_image_it_still_uploads_against_the_share() {
    let side = 128;
    let png = encode_png([side; 2], &[90; 128 * 128 * 4]);
    let [whole, half] = [0, 1].map(|level| calculate_chain_bytes([side; 2], level) as u64);
    let mut frames = PictureFrames::new(TestArena::new());
    frames.table.set_drawn_limit(whole + half + 1);
    let heap = frames.arena.layout.heap_offset;
    let [a, b] = [heap, heap + png.len() as u32];
    for offset in [a, b] {
        frames.arena.write_bytes(offset, &png);
    }
    let show = |a_side: u16| {
        let shrunk = UiElement {
            width: a_side,
            height: a_side,
            ..build_encoded_picture(a, &png)
        };
        [build_column_root(), shrunk, build_encoded_picture(b, &png)]
    };
    frames.run(&show(side));
    frames.run(&show(side / 2));
    assert_eq!(frames.decodes, 2);
}

// Catches a share that changes the level of a picture under it, which asks a page that fits for other decodes and keys
// than the levels its drawn sizes ask for.
#[test]
fn a_page_under_its_share_asks_for_the_levels_its_drawn_sizes_ask_for() {
    let side = 16;
    let png = encode_png([side; 2], &[90; 16 * 16 * 4]);
    let mut frames = PictureFrames::new(TestArena::new());
    let heap = frames.arena.layout.heap_offset;
    let offsets = [0, 1, 2, 3].map(|index| heap + index * 512);
    for offset in offsets {
        frames.arena.write_bytes(offset, &png);
    }
    let pictures = (offsets.into_iter().zip([16, 8, 4, 2])).map(|(offset, box_side)| UiElement {
        width: box_side,
        height: box_side,
        ..build_encoded_picture(offset, &png)
    });
    let elements: Vec<_> = iter::once(build_column_root()).chain(pictures).collect();
    assert_eq!(frames.place_once(&elements), [0, 1, 2, 3]);
    frames.run(&elements);
    frames.table.start_frame(u64::MAX);
    for (index, level) in (0..).zip(0..4) {
        let picture = frames.build_picture(index);
        assert_eq!(frames.table.find_decoded(picture, 0, level).need, ImageNeed::Served);
    }
}

// Catches a share spent before a picture that leaves the picture without an image, where the floor of 1 by 1 lets every
// picture draw, and held levels larger than the share leaves that still serve their picture.
#[test]
fn a_spent_share_still_draws_every_picture_from_its_level_of_1_by_1() {
    let mut frames = PictureFrames::new(TestArena::new());
    frames.table.set_drawn_limit(0);
    let heap = frames.arena.layout.heap_offset;
    let offsets = [heap, heap + 512];
    for offset in offsets {
        frames.arena.write_bytes(offset, PNG);
    }
    let pictures = offsets.map(|offset| build_encoded_picture(offset, PNG));
    let elements: Vec<_> = iter::once(build_column_root()).chain(pictures).collect();
    let last = count_levels(PATTERN_SIZE) - 1;
    frames.solve(&elements);
    let whole = decode_levels(PNG, parse_header(PNG).unwrap(), 0).unwrap();
    (frames.image_decodes).keep_levels(frames.find_picture().id, whole);
    assert_eq!(frames.place_once(&elements), [last; 2]);
    let (slots, _) = frames.run(&elements);
    assert!(slots.len() == 2 && !slots.contains(&(IMAGE_SLOT_NONE & SLOT_BITS)));
}

#[rustfmt::skip]
struct PictureFrames {
    arena                 : TestArena,
    solver                : LayoutSolver,
    images                : EncodedImages,
    image_decodes         : ImageDecodes,
    table                 : ImageTable,
    fonts                 : HostFonts,
    staging               : Vec<u8>,
    primitives            : Vec<GpuPrimitive>,
    frame                 : u64,
    decodes               : usize,
    started               : Instant,
    now_us                : u64,
    frame_bytes_used      : u32,
    dead_generation_count : usize,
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
            (frames.image_decodes).place(&frames.solver, VIEW_SERIAL, &mut frames.table, &mut frames.primitives);
        };
        place(self);
        for request in self.image_decodes.take_requests() {
            self.decode(request);
        }
        place(self);
        for margin_picture in self.solver.margin_pictures() {
            let decodes = &mut self.image_decodes;
            decodes.place_margin_picture(&self.solver, margin_picture, VIEW_SERIAL, &mut self.table);
        }
        (self.image_decodes).stage(&self.solver, &mut self.table, &mut self.staging, &mut self.primitives);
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
            .capture_at(&mut self.solver, elements, self.frame_bytes_used, self.now_us, images)
            .unwrap();
        for decoded in self.images.take_inline_levels() {
            (self.image_decodes).keep_levels(decoded.id, decoded.levels);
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
        let source = (self.images).find_source(&arena, request.id).unwrap();
        let levels = decode_levels(&source.bytes, source.header, request.level).unwrap();
        (self.image_decodes).keep_levels(request.id, levels);
        self.decodes += 1;
    }

    fn find_picture(&self) -> DecodedImage {
        self.build_picture(0)
    }

    fn build_picture(&self, index: usize) -> DecodedImage {
        let picture = self.solver.encoded_pictures()[index];
        DecodedImage {
            view_serial: VIEW_SERIAL,
            id: picture.id,
            size: [picture.size_word as u16, (picture.size_word >> 16) as u16],
        }
    }

    // Runs Pass 0, the solve and one placement of a new frame, and returns the level each decode request asks for
    fn place_once(&mut self, elements: &[UiElement]) -> Vec<u8> {
        self.solve(elements);
        self.frame += 1;
        self.table.start_frame(self.frame);
        (self.image_decodes).place(&self.solver, VIEW_SERIAL, &mut self.table, &mut self.primitives);
        let requests = self.image_decodes.requests().iter();
        requests.map(|request| request.level).collect()
    }
}

// Fills every slot of `table` with a raw picture of another View that retires, whose slot stays on its way, since the
// harness never passes the timeline
fn fill_with_retiring_raw_pictures(table: &mut ImageTable) {
    let mut staging = vec![0; STAGING_BYTES];
    table.start_frame(1);
    for view_serial in (VIEW_SERIAL + 1..).take(MAX_VIEWS) {
        let key = ImageKey {
            view_serial,
            width: 2,
            height: 1,
            source: ImageSource::Raw { offset: 0 },
        };
        assert!(table.place(&mut staging, key, 1, &[1; 8]).is_some());
    }
    table.finish_frame(Instant::now());
    table.start_frame(1);
    table.finish_frame(Instant::now());
}
