use std::collections::HashMap;
use std::mem;
use std::ops::RangeInclusive;

use crate::encoded_images::{
    BrokenImage, DecodedLevels, EncodedId, EncodedPicture, calculate_level_size, count_levels, find_level_within,
};
use crate::gpu_primitive::{GpuPrimitive, IMAGE_SLOT_NONE};
use crate::layout::{LayoutSolver, MarginPicture};
use crate::renderer::{
    DecodedImage, FRAMES_IN_FLIGHT, FoundImage, ImageKey, ImageNeed, ImageTable, MAX_STALLED_FRAMES, StagedStrips,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecodeRequest {
    pub(crate) id: EncodedId,
    pub(crate) level: u8,
}

#[rustfmt::skip]
#[derive(Default)]
pub(crate) struct ImageDecodes {
    held             : HashMap<EncodedId, HeldLevels>,
    broken           : Vec<BrokenBody>,
    slots            : Vec<u32>,
    uploads          : Vec<ImageUpload>,
    margin_uploads   : Vec<ImageUpload>,
    requests         : Vec<DecodeRequest>,
    margin_requests  : Vec<DecodeRequest>,
    dead_generations : Vec<EncodedId>,
    counted_bytes    : u64,
}

impl ImageDecodes {
    /// Points every encoded picture the last solve drew at the GPU image that serves it, or at a smaller complete one
    /// while the image of its level uploads, and notes the strips and the decodes it needs. The pictures count the images
    /// that will serve them in their order against the share of the View, and a picture past it draws from a smaller
    /// level, down to 1 by 1. The images of the generations that died since the last placement retire first.
    pub(crate) fn place(
        &mut self,
        solver: &LayoutSolver,
        view_serial: u64,
        images: &mut ImageTable,
        out_primitives: &mut [GpuPrimitive],
    ) {
        if !self.dead_generations.is_empty() {
            images.retire_dead_generations(view_serial, &self.dead_generations);
            self.dead_generations.clear();
        }
        self.counted_bytes = 0;
        let pictures = solver.encoded_pictures();
        self.slots.clear();
        self.slots.resize(pictures.len(), IMAGE_SLOT_NONE);
        self.uploads.clear();
        self.requests.clear();
        self.margin_uploads.clear();
        self.margin_requests.clear();
        for held in self.held.values_mut() {
            held.is_kept = false;
        }
        if pictures.is_empty() {
            return;
        }
        let draws = solver.encoded_draws();
        for (index, (picture, &drawn)) in pictures.iter().zip(draws).enumerate() {
            if drawn == [0; 2] || picture.size_word == 0 {
                continue;
            }
            let decoded = build_decoded_image(view_serial, picture);
            let levels = self.find_levels(images, decoded.size, drawn);
            let found = images.find_decoded(decoded, *levels.start(), *levels.end());
            if let Some(slot) = found.slot {
                self.slots[index] = slot;
            }
            self.counted_bytes += self.note_needs(found, decoded, levels, index, false);
        }
        solver.place_encoded_images(out_primitives, &self.slots);
    }

    /// Keeps the image of `margin_picture` while the limit of `images` leaves room, at a level the share of the View leaves
    /// after the pictures it draws and the margin pictures before, and notes the strips and the decode it needs.
    pub(crate) fn place_margin_picture(
        &mut self,
        solver: &LayoutSolver,
        margin_picture: &MarginPicture,
        view_serial: u64,
        images: &mut ImageTable,
    ) {
        let index = margin_picture.picture as usize;
        let decoded = build_decoded_image(view_serial, &solver.encoded_pictures()[index]);
        let levels = self.find_levels(images, decoded.size, margin_picture.drawn);
        if let Some(found) = images.find_margin(decoded, *levels.start(), *levels.end()) {
            self.counted_bytes += self.note_needs(found, decoded, levels, index, true);
        }
    }

    /// Stages the strips of the pictures `place` noted, after every View placed its raw pictures, and draws each image
    /// whose last strip this frame stages. Levels held for a picture neither drawn nor kept in the margin are dropped.
    pub(crate) fn stage(
        &mut self,
        solver: &LayoutSolver,
        images: &mut ImageTable,
        staging: &mut [u8],
        out_primitives: &mut [GpuPrimitive],
    ) {
        self.held.retain(|_, held| held.is_kept);
        if self.stage_uploads(solver, images, staging, false) {
            solver.place_encoded_images(out_primitives, &self.slots);
        }
    }

    /// Stages the strips of the margin pictures `place_margin_picture` noted, after the strips of every drawn picture.
    pub(crate) fn stage_margin(&mut self, solver: &LayoutSolver, images: &mut ImageTable, staging: &mut [u8]) {
        self.stage_uploads(solver, images, staging, true);
    }

    pub(crate) fn holds_levels(&self) -> bool {
        !self.held.is_empty()
    }

    pub(crate) fn requests(&self) -> &[DecodeRequest] {
        &self.requests
    }

    pub(crate) fn margin_requests(&self) -> &[DecodeRequest] {
        &self.margin_requests
    }

    /// The pictures the last placement asked to decode, the drawn ones first and then those of the decode margin.
    pub(crate) fn requested_ids(&self) -> impl Iterator<Item = EncodedId> + '_ {
        (self.requests.iter().chain(&self.margin_requests)).map(|request| request.id)
    }

    pub(crate) fn take_requests(&mut self) -> Vec<DecodeRequest> {
        mem::take(&mut self.requests)
    }

    /// Keeps the levels of a decode, unless the levels held for the picture already reach as far up, as when a decode of
    /// a smaller level comes back after one of a larger level.
    pub(crate) fn keep_levels(&mut self, id: EncodedId, levels: DecodedLevels) {
        let held = self.held.get(&id);
        let held_levels = held.and_then(|held| held.levels.as_ref());
        if held_levels.is_some_and(|held| count_levels(held.size) >= count_levels(levels.size)) {
            return;
        }
        let held = HeldLevels {
            levels: Some(levels),
            is_kept: false,
            frames_without_slot: 0,
            frames_waiting: 0,
        };
        self.held.insert(id, held);
    }

    pub(crate) fn drop_levels(&mut self) {
        self.held.clear();
    }

    pub(crate) fn keep_broken(&mut self, id: EncodedId, broken: BrokenImage) {
        self.broken.push(BrokenBody { id, broken });
    }

    pub(crate) fn take_broken(&mut self) -> Vec<BrokenBody> {
        mem::take(&mut self.broken)
    }

    /// Keeps the generations a render job left dead until the next placement retires their images.
    pub(crate) fn add_dead_generations(&mut self, dead: Vec<EncodedId>) {
        self.dead_generations.extend(dead);
    }

    fn find_levels(&self, images: &ImageTable, size: [u16; 2], drawn: [u32; 2]) -> RangeInclusive<u8> {
        let share = images.calculate_drawn_share();
        let largest = find_level_within(size, share.saturating_sub(self.counted_bytes));
        largest..=images.find_level(size, drawn).max(largest)
    }

    // Notes the strips or the decode the picture `index` needs after its probe found `found`, and returns the bytes of the
    // image that will serve it. Held levels give it when their level lies in `levels`, and a decode asks for the last
    fn note_needs(
        &mut self,
        found: FoundImage,
        decoded: DecodedImage,
        levels: RangeInclusive<u8>,
        index: usize,
        is_margin: bool,
    ) -> u64 {
        let level = *levels.end();
        let key = match found.need {
            ImageNeed::Served | ImageNeed::WaitsForRoom => return found.bytes,
            ImageNeed::Uploading(key) => Some(key),
            ImageNeed::Decode => self.find_held_key(decoded, levels),
        };
        let (uploads, requests) = if is_margin {
            (&mut self.margin_uploads, &mut self.margin_requests)
        } else {
            (&mut self.uploads, &mut self.requests)
        };
        match key {
            Some(key) => {
                uploads.push(ImageUpload { index, key });
                key.calculate_gpu_bytes()
            }
            None => {
                requests.push(DecodeRequest { id: decoded.id, level });
                found.bytes
            }
        }
    }

    // Returns whether an image of a drawn picture got its last strip in this frame. Pictures of one key, as a path under
    // several fragments, stage it once
    fn stage_uploads(
        &mut self,
        solver: &LayoutSolver,
        images: &mut ImageTable,
        staging: &mut [u8],
        is_margin: bool,
    ) -> bool {
        let uploads = if is_margin { &self.margin_uploads } else { &self.uploads };
        if uploads.is_empty() {
            return false;
        }
        let pictures = solver.encoded_pictures();
        let mut has_new_slot = false;
        let mut staged_keys = HashMap::new();
        for upload in uploads {
            let picture = pictures[upload.index];
            let staged = match (staged_keys.get(&upload.key), self.held.get_mut(&picture.id)) {
                (Some(&staged), _) => staged,
                (None, Some(held)) => {
                    let key_size = [upload.key.width, upload.key.height];
                    let is_held_size = held.levels.as_ref().is_some_and(|levels| levels.size == key_size);
                    let staged = images.stage_strips(staging, upload.key, &mut held.levels, is_margin);
                    if is_held_size {
                        held.count_frame(staged);
                    }
                    staged
                }
                (None, None) => images.stage_strips(staging, upload.key, &mut None, is_margin),
            };
            staged_keys.insert(upload.key, staged);
            if let StagedStrips::Complete(slot) = staged
                && !is_margin
            {
                self.slots[upload.index] = slot;
                has_new_slot = true;
            }
        }
        self.held.retain(|_, held| held.levels.is_some());
        has_new_slot
    }

    // The key of the levels held for `decoded` when their level lies in `levels`, which a picture of this frame then keeps.
    // Levels larger than the share of the View leaves drop at once, so the decode of a smaller level takes their place.
    // Levels of another size, decoded from the file a refetched path picture had before, drop too
    fn find_held_key(&mut self, decoded: DecodedImage, levels: RangeInclusive<u8>) -> Option<ImageKey> {
        let held = self.held.get_mut(&decoded.id)?;
        let held_size = held.levels.as_ref()?.size;
        let Some(held_level) = (count_levels(decoded.size).checked_sub(count_levels(held_size)))
            .filter(|&level| calculate_level_size(decoded.size, level) == held_size)
        else {
            held.levels = None;
            return None;
        };
        if held_level < *levels.start() {
            held.levels = None;
        }
        if !levels.contains(&held_level) {
            return None;
        }
        held.is_kept = true;
        Some(decoded.build_key(held_level))
    }
}

pub(crate) struct BrokenBody {
    pub(crate) id: EncodedId,
    pub(crate) broken: BrokenImage,
}

fn build_decoded_image(view_serial: u64, picture: &EncodedPicture) -> DecodedImage {
    DecodedImage {
        view_serial,
        id: picture.id,
        size: [picture.size_word as u16, (picture.size_word >> 16) as u16],
    }
}

struct HeldLevels {
    levels: Option<DecodedLevels>,
    is_kept: bool,
    frames_without_slot: u8,
    frames_waiting: u8,
}

impl HeldLevels {
    // Levels without a free slot in the table drop at the frame past FRAMES_IN_FLIGHT such frames in a row, as a retired
    // slot frees within FRAMES_IN_FLIGHT frames. A scroll that evicts keeps its levels, and raw pictures that take every
    // freed slot do not hold them for ever. Levels that wait MAX_STALLED_FRAMES frames for their first strip drop too
    fn count_frame(&mut self, staged: StagedStrips) {
        self.frames_waiting += 1;
        if staged == StagedStrips::WithoutSlot {
            self.frames_without_slot += 1;
        } else {
            self.frames_without_slot = 0;
        }
        if usize::from(self.frames_without_slot) > FRAMES_IN_FLIGHT || self.frames_waiting >= MAX_STALLED_FRAMES {
            self.levels = None;
        }
    }
}

struct ImageUpload {
    index: usize,
    key: ImageKey,
}

#[cfg(test)]
mod tests;
