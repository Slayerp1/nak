use std::collections::HashMap;
use std::mem;

use crate::encoded_images::{
    BrokenImage, DeadGeneration, DecodedLevels, EncodedPicture, count_levels,
};
use crate::layout::{LayoutSolver, MarginPicture};
use crate::renderer::{DecodedImage, FoundImage, ImageKey, ImageTable};
use nak_abi::{GpuPrimitive, IMAGE_SLOT_NONE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DecodeRequest {
    pub(crate) entry: [u32; 2],
    pub(crate) generation: u32,
    pub(crate) level: u8,
}

#[derive(Default)]
pub(crate) struct ImageDecodes {
    held: HashMap<([u32; 2], u32), HeldLevels>,
    broken: Vec<BrokenBody>,
    slots: Vec<u32>,
    uploads: Vec<ImageUpload>,
    margin_uploads: Vec<ImageUpload>,
    requests: Vec<DecodeRequest>,
    margin_requests: Vec<DecodeRequest>,
    dead_generations: Vec<DeadGeneration>,
}

impl ImageDecodes {
    /// Points every encoded picture the last solve drew at the GPU image that serves it, or at a smaller complete one
    /// while the image of its level uploads, and notes the strips and the decodes it needs. The images of the generations
    /// that died since the last placement retire first.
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
            let level = images.find_level(decoded.size, drawn);
            let found = images.find_decoded(decoded, level);
            if let Some(slot) = found.slot {
                self.slots[index] = slot;
            }
            self.note_needs(found, decoded, level, index, false);
        }
        solver.place_encoded_images(out_primitives, &self.slots);
    }

    /// Keeps the image of `margin_picture` while the limit of `images` leaves room, and notes the strips and the decode it
    /// needs.
    pub(crate) fn place_margin_picture(
        &mut self,
        solver: &LayoutSolver,
        margin_picture: &MarginPicture,
        view_serial: u64,
        images: &mut ImageTable,
    ) {
        let index = margin_picture.picture as usize;
        let decoded = build_decoded_image(view_serial, &solver.encoded_pictures()[index]);
        let level = images.find_level(decoded.size, margin_picture.drawn);
        if let Some(found) = images.find_margin(decoded, level) {
            self.note_needs(found, decoded, level, index, true);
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
    pub(crate) fn stage_margin(
        &mut self,
        solver: &LayoutSolver,
        images: &mut ImageTable,
        staging: &mut [u8],
    ) {
        self.stage_uploads(solver, images, staging, true);
    }

    pub(crate) fn requests(&self) -> &[DecodeRequest] {
        &self.requests
    }

    pub(crate) fn margin_requests(&self) -> &[DecodeRequest] {
        &self.margin_requests
    }

    pub(crate) fn take_requests(&mut self) -> Vec<DecodeRequest> {
        mem::take(&mut self.requests)
    }

    /// Keeps the levels of a decode, unless the levels held for the picture already reach as far up, as when a decode of
    /// a smaller level comes back after one of a larger level.
    pub(crate) fn keep_levels(&mut self, entry: [u32; 2], generation: u32, levels: DecodedLevels) {
        let held = self.held.get(&(entry, generation));
        let held_levels = held.and_then(|held| held.levels.as_ref());
        if held_levels.is_some_and(|held| held.levels >= levels.levels) {
            return;
        }
        let held = HeldLevels {
            levels: Some(levels),
            is_kept: false,
        };
        self.held.insert((entry, generation), held);
    }

    pub(crate) fn drop_levels(&mut self) {
        self.held.clear();
    }

    pub(crate) fn keep_broken(&mut self, entry: [u32; 2], generation: u32, broken: BrokenImage) {
        self.broken.push(BrokenBody {
            entry,
            generation,
            broken,
        });
    }

    pub(crate) fn take_broken(&mut self) -> Vec<BrokenBody> {
        mem::take(&mut self.broken)
    }

    /// Keeps the generations a render job left dead until the next placement retires their images.
    pub(crate) fn add_dead_generations(&mut self, dead: Vec<DeadGeneration>) {
        self.dead_generations.extend(dead);
    }

    // Notes the strips or the decode the picture `index` needs after its probe found `found`
    fn note_needs(
        &mut self,
        found: FoundImage,
        decoded: DecodedImage,
        level: u8,
        index: usize,
        is_margin: bool,
    ) {
        if found.is_served || found.waits_for_room {
            return;
        }
        let key = match found.uploading {
            Some(key) => Some(key),
            None => self.find_held_key(decoded, level),
        };
        let (uploads, requests) = if is_margin {
            (&mut self.margin_uploads, &mut self.margin_requests)
        } else {
            (&mut self.uploads, &mut self.requests)
        };
        match key {
            Some(key) => uploads.push(ImageUpload { index, key }),
            None => requests.push(DecodeRequest {
                entry: decoded.entry,
                generation: decoded.generation,
                level,
            }),
        }
    }

    // Returns whether an image of a drawn picture got its last strip in this frame
    fn stage_uploads(
        &mut self,
        solver: &LayoutSolver,
        images: &mut ImageTable,
        staging: &mut [u8],
        is_margin: bool,
    ) -> bool {
        let uploads = if is_margin {
            &self.margin_uploads
        } else {
            &self.uploads
        };
        if uploads.is_empty() {
            return false;
        }
        let pictures = solver.encoded_pictures();
        let mut has_new_slot = false;
        for upload in uploads {
            let picture = pictures[upload.index];
            let mut without_levels = None;
            let levels = match self.held.get_mut(&(picture.entry, picture.generation)) {
                Some(held) => &mut held.levels,
                None => &mut without_levels,
            };
            let staged = images.stage_strips(staging, upload.key, levels, is_margin);
            if let Some(slot) = staged.filter(|_| !is_margin) {
                self.slots[upload.index] = slot;
                has_new_slot = true;
            }
        }
        self.held.retain(|_, held| held.levels.is_some());
        has_new_slot
    }

    // The key of the levels held for `decoded` when they reach `level`, which a picture of this frame then keeps
    fn find_held_key(&mut self, decoded: DecodedImage, level: u8) -> Option<ImageKey> {
        let held = self.held.get_mut(&(decoded.entry, decoded.generation))?;
        let held_level = count_levels(decoded.size) - held.levels.as_ref()?.levels;
        if held_level > level {
            return None;
        }
        held.is_kept = true;
        Some(decoded.build_key(held_level))
    }
}

pub(crate) struct BrokenBody {
    pub(crate) entry: [u32; 2],
    pub(crate) generation: u32,
    pub(crate) broken: BrokenImage,
}

fn build_decoded_image(view_serial: u64, picture: &EncodedPicture) -> DecodedImage {
    DecodedImage {
        view_serial,
        entry: picture.entry,
        generation: picture.generation,
        size: [picture.size_word as u16, (picture.size_word >> 16) as u16],
    }
}

struct HeldLevels {
    levels: Option<DecodedLevels>,
    is_kept: bool,
}

struct ImageUpload {
    index: usize,
    key: ImageKey,
}

#[cfg(test)]
mod tests;
