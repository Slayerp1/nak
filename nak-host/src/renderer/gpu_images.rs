use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::time::{Duration, Instant};
use std::{iter, mem, slice};

use ash::{Device, Instance, vk};
use nak_abi::{GpuPrimitive, IMAGE_SLOT_NONE, MAX_FRAME_ARENA_SIZE, PRIM_KIND_IMAGE};

use super::offscreen::choose_image_memory_type;
use super::vulkan_setup::{
    MappedBuffer, create_image_view, create_staging_buffer, fail_in, find_memory_type,
};
use super::{FRAMES_IN_FLIGHT, RendererError};
use crate::encoded_images::{
    DeadGeneration, DecodedLevels, IMAGE_CLOCK, MAX_UNSEEN_ENTRIES, calculate_chain_bytes,
    calculate_level_bytes, calculate_level_size, count_levels,
};
use crate::shell::MAX_VIEWS;

pub const NEW_IMAGES_PER_FRAME: u32 = 256;
pub const STRIP_BYTES_PER_FRAME: usize = 16 << 20;
const FIRST_STAGING_SLOT_BYTES: usize = 1024 * 1024;
const MAX_STAGING_SLOT_BYTES: usize = MAX_VIEWS * MAX_FRAME_ARENA_SIZE as usize;
const MAX_IMAGE_SLOTS: u32 = 16_384;
const MIN_COPY_ALIGNMENT: usize = 4;
const FIRST_BLOCK_BYTES: u64 = 4 * 1024 * 1024;
const MAX_BLOCK_BYTES: u64 = 64 * 1024 * 1024;
const DEDICATED_BYTES: u64 = 16 * 1024 * 1024;
const IMAGE_FORMAT: vk::Format = vk::Format::R8G8B8A8_UNORM;
const IMAGE_BINDING: u32 = 2;
const RGBA_BYTES: usize = 4;
pub const MAX_KEPT_BYTES: u64 = 512 << 20;
const VRAM_PER_KEPT_BYTE: u64 = 4;
const RETIRE_WAKE: Duration = Duration::from_secs(1);
const _: () = assert!(
    MAX_UNSEEN_ENTRIES == (MAX_IMAGE_SLOTS / MAX_VIEWS as u32) as usize,
    "a View keeps the entries of as many pictures as it has image slots"
);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct ImageKey {
    pub view_serial: u64,
    pub offset: u32,
    pub width: u16,
    pub height: u16,
    pub source: ImageSource,
}

/// The pixels a guest wrote, or the levels decoded from the encoded bytes of an entry of the header table of a View. A
/// raw picture and a decoded one never share a key.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ImageSource {
    Raw,
    Decoded {
        len: u32,
        generation: u32,
        levels: u8,
    },
}

impl ImageKey {
    pub fn count_levels(&self) -> u8 {
        match self.source {
            ImageSource::Raw => 1,
            ImageSource::Decoded { levels, .. } => levels,
        }
    }

    fn calculate_gpu_bytes(&self) -> u64 {
        let size = [self.width, self.height];
        match self.source {
            ImageSource::Raw => calculate_level_bytes(size) as u64,
            ImageSource::Decoded { .. } => calculate_chain_bytes(size, 0) as u64,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DecodedImage {
    pub view_serial: u64,
    pub entry: [u32; 2],
    pub generation: u32,
    pub size: [u16; 2],
}

impl DecodedImage {
    pub fn build_key(&self, level: u8) -> ImageKey {
        let [width, height] = calculate_level_size(self.size, level);
        let [offset, len] = self.entry;
        ImageKey {
            view_serial: self.view_serial,
            offset,
            width,
            height,
            source: ImageSource::Decoded {
                len,
                generation: self.generation,
                levels: count_levels(self.size) - level,
            },
        }
    }
}

/// What the table holds for an encoded picture at the level a frame needs. A complete image of that level or a larger
/// one serves the picture. Short of that, `slot` names a smaller complete image to draw meanwhile and `uploading` the
/// image of that level or a larger one still in its strips. A picture whose image did not get memory waits for room
/// until an image leaves.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FoundImage {
    pub slot: Option<u32>,
    pub is_served: bool,
    pub uploading: Option<ImageKey>,
    pub waits_for_room: bool,
}

/// Does not hold a GPU object, so the Shell and its tests can place pictures without a device.
#[rustfmt::skip]
pub struct ImageTable {
    entries               : Vec<Option<TableEntry>>,
    slots                 : HashMap<ImageKey, u32>,
    free_slots            : Vec<u32>,
    views                 : HashMap<u64, ViewSlots>,
    uploads               : Vec<Upload>,
    regions               : Vec<StagedRegion>,
    staged_bytes          : usize,
    wanted_bytes          : usize,
    strip_bytes           : usize,
    strip_wanted_bytes    : usize,
    gpu_bytes             : u64,
    kept_bytes            : u64,
    placed_bytes          : u64,
    margin_bytes          : u64,
    limit_bytes           : u64,
    has_deferred_pictures : bool,
    retiring              : Vec<u32>,
    waiting_for_room      : Vec<WaitingKey>,
    clock_end             : Option<Instant>,
    retire_wake           : Option<Instant>,
    frame                 : u64,
    attempt               : u64,
    slot_capacity         : u32,
    max_side              : u16,
    copy_alignment        : usize,
}

impl ImageTable {
    /// `limit_bytes` bounds the decoded images a frame does not place, which leave the oldest clock first past it.
    pub fn new(slot_capacity: u32, max_side: u32, limit_bytes: u64) -> Self {
        Self {
            entries: Vec::new(),
            slots: HashMap::new(),
            free_slots: Vec::new(),
            views: HashMap::new(),
            uploads: Vec::new(),
            regions: Vec::new(),
            staged_bytes: 0,
            wanted_bytes: 0,
            strip_bytes: 0,
            strip_wanted_bytes: 0,
            gpu_bytes: 0,
            kept_bytes: 0,
            placed_bytes: 0,
            margin_bytes: 0,
            limit_bytes,
            has_deferred_pictures: false,
            retiring: Vec::new(),
            waiting_for_room: Vec::new(),
            clock_end: None,
            retire_wake: None,
            frame: 1,
            attempt: 0,
            slot_capacity,
            max_side: max_side.min(u16::MAX.into()) as u16,
            copy_alignment: MIN_COPY_ALIGNMENT,
        }
    }

    pub fn staged_bytes(&self) -> usize {
        self.staged_bytes
    }

    pub fn has_deferred_pictures(&self) -> bool {
        self.has_deferred_pictures
    }

    pub fn gpu_bytes(&self) -> u64 {
        self.gpu_bytes
    }

    /// The staging slot that holds the bytes the last frame wanted, when a slot of `slot_bytes` holds fewer. The strips
    /// count up to the decoded bytes one frame stages.
    pub fn calculate_staging_growth(&self, slot_bytes: usize) -> Option<usize> {
        let wanted = self.wanted_bytes + self.strip_wanted_bytes.min(STRIP_BYTES_PER_FRAME);
        (wanted > slot_bytes && slot_bytes < MAX_STAGING_SLOT_BYTES)
            .then(|| wanted.next_power_of_two().min(MAX_STAGING_SLOT_BYTES))
    }

    /// The uploads of a frame that never reached its submit go back, so their images upload again and their strips start
    /// again where that frame found them.
    pub fn start_frame(&mut self, frame: u64) {
        debug_assert!(frame > 0);
        for upload in self.uploads.drain(..) {
            if let Some(entry) = &mut self.entries[upload.slot as usize] {
                entry.content = upload.previous;
                if let Some(strips) = &mut entry.strips {
                    strips.next_byte = upload.previous_byte;
                }
            }
        }
        for view in self.views.values_mut() {
            view.created = 0;
        }
        self.regions.clear();
        self.staged_bytes = 0;
        self.wanted_bytes = 0;
        self.strip_bytes = 0;
        self.strip_wanted_bytes = 0;
        self.placed_bytes = 0;
        self.margin_bytes = 0;
        self.has_deferred_pictures = false;
        self.frame = frame;
        self.attempt += 1;
    }

    /// Past the room of `staging` an image keeps the last content it got, and a key with no content yet gets `None`. A
    /// picture left for a later frame asks for that frame through `has_deferred_pictures`.
    pub fn place(
        &mut self,
        staging: &mut [u8],
        key: ImageKey,
        content: u64,
        pixels: &[u8],
    ) -> Option<u32> {
        let staging_offset = self.staged_bytes.next_multiple_of(self.copy_alignment);
        let staged = staging_offset..staging_offset + pixels.len();
        let has_room = staged.end <= staging.len();
        let slot = match self.slots.get(&key) {
            Some(&slot) => slot,
            None if key.width.max(key.height) > self.max_side
                || pixels.len() > MAX_STAGING_SLOT_BYTES =>
            {
                return None;
            }
            None => self.create_slot(key, true)?,
        };
        let entry = self.entries[slot as usize]
            .as_mut()
            .expect("a slot of a key holds its entry");
        let was_placed = entry.last_attempt == self.attempt;
        entry.last_attempt = self.attempt;
        if !was_placed {
            self.placed_bytes += entry.gpu_bytes;
        }
        if entry.content == Some(content) {
            return Some(slot);
        }
        // The budget counts the first upload of an image, the one that makes create_images create its VkImage
        if entry.content.is_none() {
            let view = self
                .views
                .get_mut(&key.view_serial)
                .expect("a held slot counts in its View");
            if view.created >= NEW_IMAGES_PER_FRAME {
                self.has_deferred_pictures = true;
                return None;
            }
            if has_room || !was_placed {
                view.created += 1;
            }
        }
        if !has_room {
            self.has_deferred_pictures = true;
            if !was_placed {
                self.wanted_bytes += pixels.len();
            }
            return entry.content.map(|_| slot);
        }
        staging[staged.clone()].copy_from_slice(pixels);
        let first_region = self.regions.len();
        self.regions.push(StagedRegion {
            staging_offset,
            level: 0,
            first_row: 0,
            rows: key.height.into(),
            width: key.width.into(),
        });
        self.uploads.push(Upload {
            slot,
            regions: first_region..self.regions.len(),
            is_first: true,
            is_last: true,
            previous: entry.content.replace(content),
            previous_byte: 0,
        });
        self.staged_bytes = staged.end;
        self.wanted_bytes += pixels.len();
        Some(slot)
    }

    pub fn find_level(&self, size: [u16; 2], drawn: [u32; 2]) -> u8 {
        let last = count_levels(size) - 1;
        let covers = |level| {
            let level_size = calculate_level_size(size, level);
            (0..2).all(|axis| u32::from(level_size[axis]) >= drawn[axis])
        };
        let mut level = (0..=last).rev().find(|&level| covers(level)).unwrap_or(0);
        while level < last
            && calculate_level_size(size, level)
                .iter()
                .any(|&side| side > self.max_side)
        {
            level += 1;
        }
        level
    }

    /// Probes the images of `picture` from `level` up to its whole size, then below `level`, and keeps every image it
    /// hands out from retiring at the end of the frame.
    pub fn find_decoded(&mut self, picture: DecodedImage, level: u8) -> FoundImage {
        let mut found = self.probe_levels(picture, level);
        let uploading_slot = found.uploading.map(|key| self.slots[&key]);
        for slot in [uploading_slot, found.slot].into_iter().flatten() {
            self.mark_drawn(slot);
        }
        if found.is_served {
            found.uploading = None;
            return found;
        }
        for probed in level + 1..count_levels(picture.size) {
            if let Some((slot, true)) = self.find_entry(&picture.build_key(probed)) {
                self.mark_drawn(slot);
                found.slot = Some(slot);
                break;
            }
        }
        let key = picture.build_key(level);
        if found.uploading.is_none() && self.ask_waiting(&key) {
            found.waits_for_room = true;
        } else if found.uploading.is_none() {
            self.placed_bytes += key.calculate_gpu_bytes();
        }
        found
    }

    /// Probes the images of a picture in the decode margin from `level` up to its whole size and keeps the one it finds
    /// as a margin image. Returns `None` once the placed bytes and the margin bytes found before do not leave room under
    /// the limit for it, or a new image does not have a free slot.
    pub fn find_margin(&mut self, picture: DecodedImage, level: u8) -> Option<FoundImage> {
        let found = self.probe_levels(picture, level);
        let found_slot = found
            .slot
            .or_else(|| found.uploading.map(|key| self.slots[&key]));
        let key = picture.build_key(level);
        let bytes = match found_slot {
            Some(slot) => self.read_entry(slot).gpu_bytes,
            None if self.ask_waiting(&key) => return None,
            None if !self.has_free_slot(picture.view_serial) => return None,
            None => key.calculate_gpu_bytes(),
        };
        if self.placed_bytes + self.margin_bytes + bytes > self.limit_bytes {
            return None;
        }
        self.margin_bytes += bytes;
        if let Some(slot) = found_slot
            && let Some(entry) = &mut self.entries[slot as usize]
        {
            entry.margin_attempt = self.attempt;
        }
        Some(found)
    }

    /// Stages the next rows of the decoded image of `key` in the order of its buffer, under the strip bytes left in the
    /// frame and the room of `staging`. The levels move from `levels` into the table at the first strip. Returns the slot
    /// in the frame of the last strip, which draws the image, and asks for the next frame while rows are left. The image
    /// of a picture in the decode margin counts as a margin image.
    pub(crate) fn stage_strips(
        &mut self,
        staging: &mut [u8],
        key: ImageKey,
        levels: &mut Option<DecodedLevels>,
        is_margin: bool,
    ) -> Option<u32> {
        let slot = match self.slots.get(&key) {
            Some(&slot) => slot,
            None if levels.is_some() => self.create_slot(key, !is_margin)?,
            None => return None,
        };
        let Self {
            entries,
            views,
            uploads,
            regions,
            staged_bytes,
            strip_bytes,
            strip_wanted_bytes,
            has_deferred_pictures,
            attempt,
            copy_alignment,
            ..
        } = self;
        let entry = entries[slot as usize]
            .as_mut()
            .expect("a slot of a key holds its entry");
        if is_margin {
            entry.margin_attempt = *attempt;
        } else {
            entry.last_attempt = *attempt;
        }
        if entry.content.is_some() {
            return Some(slot);
        }
        if entry.strips.is_none() {
            entry.strips = Some(Strips {
                levels: levels.take()?,
                next_byte: 0,
            });
        }
        let strips = entry.strips.as_mut().expect("the strips were set above");
        let start_byte = strips.next_byte;
        let total_bytes = strips.levels.bytes.len();
        let view = views
            .get_mut(&key.view_serial)
            .expect("a held slot counts in its View");
        if start_byte == 0 && view.created >= NEW_IMAGES_PER_FRAME {
            *has_deferred_pictures = true;
            return None;
        }
        *strip_wanted_bytes += total_bytes - start_byte;
        let first_region = regions.len();
        let mut level_start = 0;
        for level in 0..strips.levels.levels {
            let size = calculate_level_size([key.width, key.height], level);
            let level_end = level_start + calculate_level_bytes(size);
            if strips.next_byte >= level_end {
                level_start = level_end;
                continue;
            }
            let row_bytes = usize::from(size[0]) * RGBA_BYTES;
            let first_row = (strips.next_byte - level_start) / row_bytes;
            let rows_left = usize::from(size[1]) - first_row;
            let staging_offset = staged_bytes.next_multiple_of(*copy_alignment);
            let room = (staging.len().saturating_sub(staging_offset))
                .min(STRIP_BYTES_PER_FRAME - *strip_bytes);
            let rows = rows_left.min(room / row_bytes);
            if rows == 0 {
                break;
            }
            let len = rows * row_bytes;
            staging[staging_offset..][..len]
                .copy_from_slice(&strips.levels.bytes[strips.next_byte..][..len]);
            regions.push(StagedRegion {
                staging_offset,
                level,
                first_row: first_row as u32,
                rows: rows as u32,
                width: size[0].into(),
            });
            *staged_bytes = staging_offset + len;
            *strip_bytes += len;
            strips.next_byte += len;
            if rows < rows_left {
                break;
            }
            level_start = level_end;
        }
        if regions.len() == first_region {
            *has_deferred_pictures = true;
            return None;
        }
        if start_byte == 0 {
            view.created += 1;
        }
        let is_last = strips.next_byte == total_bytes;
        uploads.push(Upload {
            slot,
            regions: first_region..regions.len(),
            is_first: start_byte == 0,
            is_last,
            previous: None,
            previous_byte: start_byte,
        });
        if is_last {
            entry.content = Some(0);
            Some(slot)
        } else {
            *has_deferred_pictures = true;
            None
        }
    }

    /// Ends the frame at its submit. An image whose last strip went out drops its levels. A decoded image the frame left
    /// out of its placed and its margin images starts its clock, and one still in its strips drops its levels and
    /// retires, as a raw picture the frame did not place does. A cached image leaves at the end of its clock, and past
    /// the limit the oldest clock leaves first. An image that retires goes once the GPU has passed its last draw.
    pub fn finish_frame(&mut self, now: Instant) {
        for upload in self.uploads.drain(..) {
            if let (true, Some(entry)) = (upload.is_last, &mut self.entries[upload.slot as usize]) {
                entry.strips = None;
            }
        }
        self.regions.clear();
        let Self {
            entries,
            slots,
            retiring,
            kept_bytes,
            frame,
            attempt,
            ..
        } = self;
        let mut oldest_clock = None;
        slots.retain(|_, &mut slot| {
            let entry = entries[slot as usize]
                .as_mut()
                .expect("a slot of a key holds its entry");
            if entry.last_attempt == *attempt || entry.margin_attempt == *attempt {
                entry.last_submit = *frame;
                entry.clock = None;
                return true;
            }
            let is_raw = entry.key.source == ImageSource::Raw;
            leave_out(
                entry,
                slot,
                is_raw,
                retiring,
                kept_bytes,
                now,
                &mut oldest_clock,
            )
        });
        self.settle_clocks(now, oldest_clock);
        let attempt = self.attempt;
        self.waiting_for_room
            .retain(|waiting| waiting.attempt == attempt);
    }

    /// Retires the images of every View serial that `is_live` does not hold, so a View that ended leaves its images at
    /// once.
    pub fn retire_ended_views(&mut self, is_live: impl Fn(u64) -> bool) {
        if self.views.keys().all(|&view_serial| is_live(view_serial)) {
            return;
        }
        let attempt = self.attempt;
        self.retire_matching(|entry| {
            !is_live(entry.key.view_serial)
                && entry.last_attempt != attempt
                && entry.margin_attempt != attempt
        });
    }

    /// Retires every image of the generations of a View whose bytes changed or left `EncodedImages`, at every level, and
    /// forgets the keys of them that wait for room.
    #[cold]
    #[inline(never)]
    pub(crate) fn retire_dead_generations(&mut self, view_serial: u64, dead: &[DeadGeneration]) {
        let dead: HashSet<DeadGeneration> = dead.iter().copied().collect();
        let is_dead = |key: &ImageKey| match key.source {
            ImageSource::Decoded {
                len, generation, ..
            } => {
                let entry = [key.offset, len];
                key.view_serial == view_serial
                    && dead.contains(&DeadGeneration { entry, generation })
            }
            ImageSource::Raw => false,
        };
        self.retire_matching(|entry| is_dead(&entry.key));
        self.waiting_for_room
            .retain(|waiting| !is_dead(&waiting.key));
    }

    /// Starts the clock of every decoded image, since every View of the window hides, and retires the images still in
    /// their strips with their levels. A raw picture retires at the next frame that does not place it.
    pub fn hide_images(&mut self, now: Instant) {
        self.attempt += 1;
        let Self {
            entries,
            slots,
            retiring,
            kept_bytes,
            ..
        } = self;
        let mut oldest_clock = None;
        slots.retain(|key, &mut slot| {
            let entry = entries[slot as usize]
                .as_mut()
                .expect("a slot of a key holds its entry");
            key.source == ImageSource::Raw
                || leave_out(
                    entry,
                    slot,
                    false,
                    retiring,
                    kept_bytes,
                    now,
                    &mut oldest_clock,
                )
        });
        self.settle_clocks(now, oldest_clock);
    }

    /// Retires the cached images whose clock ended by `now`, at a wake without a frame.
    pub fn expire_clocks(&mut self, now: Instant) {
        if self.clock_end.is_some_and(|end| end <= now) {
            self.evict_cached(now);
        }
    }

    /// When the store has something to free without a frame, the end of the earliest clock or a second after an image
    /// retired while the GPU had not passed its last draw.
    pub fn find_wake(&self) -> Option<Instant> {
        self.clock_end.into_iter().chain(self.retire_wake).min()
    }

    #[cfg(test)]
    pub fn count_view_images(&self, view_serial: u64) -> usize {
        (self.slots.keys())
            .filter(|key| key.view_serial == view_serial)
            .count()
    }

    fn arm_retire_wake(&mut self, now: Instant) {
        self.retire_wake = (!self.retiring.is_empty()).then_some(now + RETIRE_WAKE);
    }

    // The complete image of `level` or of a larger level, and the first image of those levels still in its strips
    fn probe_levels(&self, picture: DecodedImage, level: u8) -> FoundImage {
        let mut found = FoundImage::default();
        for probed in (0..=level).rev() {
            let key = picture.build_key(probed);
            match self.find_entry(&key) {
                Some((slot, true)) => {
                    found.slot = Some(slot);
                    found.is_served = true;
                    return found;
                }
                Some((_, false)) if found.uploading.is_none() => found.uploading = Some(key),
                _ => {}
            }
        }
        found
    }

    fn find_entry(&self, key: &ImageKey) -> Option<(u32, bool)> {
        let &slot = self.slots.get(key)?;
        let entry = self.entries[slot as usize]
            .as_ref()
            .expect("a slot of a key holds its entry");
        Some((slot, entry.content.is_some()))
    }

    fn read_entry(&self, slot: u32) -> &TableEntry {
        self.entries[slot as usize]
            .as_ref()
            .expect("a slot of a key holds its entry")
    }

    fn mark_drawn(&mut self, slot: u32) {
        if let Some(entry) = &mut self.entries[slot as usize]
            && entry.last_attempt != self.attempt
        {
            entry.last_attempt = self.attempt;
            self.placed_bytes += entry.gpu_bytes;
        }
    }

    fn has_free_slot(&self, view_serial: u64) -> bool {
        let held = self.views.get(&view_serial).map_or(0, |view| view.held);
        let has_free_slot =
            !self.free_slots.is_empty() || (self.entries.len() as u32) < self.slot_capacity;
        has_free_slot && held < self.slot_capacity.div_ceil(MAX_VIEWS as u32)
    }

    fn create_slot(&mut self, key: ImageKey, is_drawn: bool) -> Option<u32> {
        if self.ask_waiting(&key) {
            return None;
        }
        if !self.has_free_slot(key.view_serial) {
            self.evict_oldest_cached(key.view_serial, is_drawn);
            return None;
        }
        let view = self
            .views
            .get(&key.view_serial)
            .copied()
            .unwrap_or_default();
        if view.created >= NEW_IMAGES_PER_FRAME {
            self.has_deferred_pictures = true;
            return None;
        }
        let slot = self.free_slots.pop().unwrap_or_else(|| {
            self.entries.push(None);
            self.entries.len() as u32 - 1
        });
        self.views.entry(key.view_serial).or_default().held += 1;
        let gpu_bytes = key.calculate_gpu_bytes();
        self.gpu_bytes += gpu_bytes;
        self.kept_bytes += gpu_bytes;
        self.entries[slot as usize] = Some(TableEntry {
            key,
            content: None,
            last_attempt: 0,
            margin_attempt: 0,
            last_submit: 0,
            clock: None,
            strips: None,
            gpu_bytes,
        });
        self.slots.insert(key, slot);
        Some(slot)
    }

    fn retire(&mut self, slot: u32) {
        let entry = self.entries[slot as usize]
            .as_mut()
            .expect("a slot of a key holds its entry");
        self.slots.remove(&entry.key);
        entry.strips = None;
        self.kept_bytes -= entry.gpu_bytes;
        self.retiring.push(slot);
    }

    fn settle_clocks(&mut self, now: Instant, oldest_clock: Option<Instant>) {
        let is_due = oldest_clock.is_some_and(|clock| clock + IMAGE_CLOCK <= now);
        if is_due || self.kept_bytes > self.limit_bytes {
            self.evict_cached(now);
        } else {
            self.clock_end = oldest_clock.map(|clock| clock + IMAGE_CLOCK);
        }
        if !self.retiring.is_empty() {
            self.retire_wake.get_or_insert(now + RETIRE_WAKE);
        }
    }

    // The cached images leave by their clock, oldest first, at the end of their clock or while the bytes pass the limit
    #[cold]
    #[inline(never)]
    fn evict_cached(&mut self, now: Instant) {
        let attempt = self.attempt;
        let read_clock = |slot: u32| self.read_entry(slot).find_cached_clock(attempt);
        let mut cached: Vec<u32> = (self.slots.values().copied())
            .filter(|&slot| read_clock(slot).is_some())
            .collect();
        cached.sort_unstable_by(|&a, &b| read_clock(a).cmp(&read_clock(b)).then(a.cmp(&b)));
        self.clock_end = None;
        for slot in cached {
            let clock = (self.read_entry(slot).clock).expect("a cached image has a clock");
            if clock + IMAGE_CLOCK > now && self.kept_bytes <= self.limit_bytes {
                self.clock_end = Some(clock + IMAGE_CLOCK);
                break;
            }
            self.retire(slot);
        }
    }

    // A View at its share of the slots frees the slot of its oldest cached image, and a full table the slot of the oldest
    // cached image of any View, so a later frame finds it free once the GPU has passed it. A drawn picture of a View at its
    // share without a cached image takes the slot of a complete margin image of that View, which the margin of a later
    // frame does not get back while the share stays full
    #[cold]
    #[inline(never)]
    fn evict_oldest_cached(&mut self, view_serial: u64, is_drawn: bool) {
        let share = self.slot_capacity.div_ceil(MAX_VIEWS as u32);
        let is_share_full = (self.views.get(&view_serial)).is_some_and(|view| view.held >= share);
        let attempt = self.attempt;
        let oldest = (self.slots.values())
            .filter_map(|&slot| {
                let entry = self.read_entry(slot);
                let is_eligible = !is_share_full || entry.key.view_serial == view_serial;
                Some((
                    entry.find_cached_clock(attempt).filter(|_| is_eligible)?,
                    slot,
                ))
            })
            .min();
        let margin_image = || {
            (self.slots.values().copied())
                .filter(|&slot| {
                    let entry = self.read_entry(slot);
                    entry.key.view_serial == view_serial
                        && entry.margin_attempt > entry.last_attempt
                        && entry.content.is_some()
                        && entry.strips.is_none()
                })
                .min_by_key(|&slot| self.read_entry(slot).margin_attempt)
        };
        let evicted = match oldest {
            Some((_, slot)) => Some(slot),
            None if is_share_full && is_drawn => margin_image(),
            None => None,
        };
        if let Some(slot) = evicted {
            self.retire(slot);
            self.has_deferred_pictures = true;
        }
    }

    #[cold]
    #[inline(never)]
    fn retire_matching(&mut self, is_retired: impl Fn(&TableEntry) -> bool) {
        let retired: Vec<u32> = (self.slots.values().copied())
            .filter(|&slot| is_retired(self.read_entry(slot)))
            .collect();
        for slot in retired {
            self.retire(slot);
        }
    }

    // A failed allocation frees the cached images and the complete margin images the GPU has passed. A margin image whose
    // last strip this frame stages is complete and still uploads, so its strips keep it
    fn retire_passed_images(&mut self, completed: u64) {
        let attempt = self.attempt;
        self.retire_matching(|entry| {
            entry.key.source != ImageSource::Raw
                && entry.content.is_some()
                && entry.strips.is_none()
                && entry.last_attempt != attempt
                && entry.last_submit <= completed
        });
    }

    // The image of `slot` did not get memory. A submitted frame never used the slot, so it frees at once with the levels and
    // its uploads, the primitives of this frame that draw from it draw their box, and its key waits until an image leaves
    #[cold]
    #[inline(never)]
    fn refuse(&mut self, slot: u32, primitives: &mut [GpuPrimitive]) {
        let entry = self.entries[slot as usize]
            .take()
            .expect("a slot of an upload holds its entry");
        self.slots.remove(&entry.key);
        self.gpu_bytes -= entry.gpu_bytes;
        self.kept_bytes -= entry.gpu_bytes;
        release_view_slot(&mut self.views, entry.key.view_serial);
        self.free_slots.push(slot);
        self.uploads.retain(|upload| upload.slot != slot);
        let drawn_from_slot = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, slot);
        let image_box = GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, IMAGE_SLOT_NONE);
        for primitive in primitives.iter_mut() {
            if primitive.kind_and_offset == drawn_from_slot {
                primitive.kind_and_offset = image_box;
            }
        }
        self.waiting_for_room.push(WaitingKey {
            key: entry.key,
            attempt: self.attempt,
        });
    }

    // A key waits while the frames ask for it, so the keys of the pictures a frame leaves out stop waiting at its end
    fn ask_waiting(&mut self, key: &ImageKey) -> bool {
        let attempt = self.attempt;
        let waiting = (self.waiting_for_room.iter_mut()).find(|waiting| waiting.key == *key);
        waiting.map(|waiting| waiting.attempt = attempt).is_some()
    }

    fn free_retired(&mut self, completed: u64, mut free: impl FnMut(u32)) {
        let Self {
            entries,
            free_slots,
            views,
            retiring,
            gpu_bytes,
            ..
        } = self;
        retiring.retain(|&slot| {
            let Some(freed) =
                entries[slot as usize].take_if(|entry| entry.last_submit <= completed)
            else {
                return true;
            };
            *gpu_bytes -= freed.gpu_bytes;
            release_view_slot(views, freed.key.view_serial);
            free_slots.push(slot);
            free(slot);
            false
        });
        if self.retiring.is_empty() {
            self.retire_wake = None;
        }
    }
}

#[rustfmt::skip]
pub(super) struct ImageStore {
    pub(super) table      : ImageTable,
    pub(super) set_layout : vk::DescriptorSetLayout,
    pub(super) set        : vk::DescriptorSet,
    pub(super) staging    : MappedBuffer,
    pool                  : vk::DescriptorPool,
    samplers              : [vk::Sampler; 2],
    memory_properties     : vk::PhysicalDeviceMemoryProperties,
    blocks                : Vec<MemoryBlock>,
    images                : Vec<Option<GpuImage>>,
    barriers              : Vec<vk::ImageMemoryBarrier2<'static>>,
    copy_regions          : Vec<vk::BufferImageCopy>,
    #[cfg(test)]
    failed_allocations    : u32,
    #[cfg(test)]
    failed_memory_calls   : u32,
}

impl ImageStore {
    pub(super) fn create(
        instance: &Instance,
        physical_device: vk::PhysicalDevice,
        device: &Device,
    ) -> Result<Self, RendererError> {
        let mut vulkan_12 = vk::PhysicalDeviceVulkan12Properties::default();
        let mut properties = vk::PhysicalDeviceProperties2::default().push_next(&mut vulkan_12);
        unsafe { instance.get_physical_device_properties2(physical_device, &mut properties) };
        let limits = properties.properties.limits;
        let max_side = limits.max_image_dimension2_d;
        // AMD reports u32::MAX for both limits, which stay u32 up to the layout
        let slot_capacity = MAX_IMAGE_SLOTS
            .min(vulkan_12.max_per_stage_descriptor_update_after_bind_sampled_images)
            .min(vulkan_12.max_descriptor_set_update_after_bind_sampled_images);
        let memory_properties =
            unsafe { instance.get_physical_device_memory_properties(physical_device) };
        let samplers = [
            create_sampler(device, vk::Filter::LINEAR, vk::SamplerMipmapMode::LINEAR)?,
            create_sampler(device, vk::Filter::NEAREST, vk::SamplerMipmapMode::NEAREST)?,
        ];
        let bindings = [
            build_sampler_binding(0, &samplers[..1]),
            build_sampler_binding(1, &samplers[1..]),
            vk::DescriptorSetLayoutBinding::default()
                .binding(IMAGE_BINDING)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .descriptor_count(slot_capacity)
                .stage_flags(vk::ShaderStageFlags::FRAGMENT),
        ];
        let binding_flags = [
            vk::DescriptorBindingFlags::empty(),
            vk::DescriptorBindingFlags::empty(),
            vk::DescriptorBindingFlags::PARTIALLY_BOUND
                | vk::DescriptorBindingFlags::UPDATE_UNUSED_WHILE_PENDING
                | vk::DescriptorBindingFlags::UPDATE_AFTER_BIND,
        ];
        let mut flags_info =
            vk::DescriptorSetLayoutBindingFlagsCreateInfo::default().binding_flags(&binding_flags);
        let layout_info = vk::DescriptorSetLayoutCreateInfo::default()
            .flags(vk::DescriptorSetLayoutCreateFlags::UPDATE_AFTER_BIND_POOL)
            .bindings(&bindings)
            .push_next(&mut flags_info);
        let set_layout = unsafe { device.create_descriptor_set_layout(&layout_info, None) }
            .map_err(fail_in("vkCreateDescriptorSetLayout"))?;
        let pool_sizes = [
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLER,
                descriptor_count: samplers.len() as u32,
            },
            vk::DescriptorPoolSize {
                ty: vk::DescriptorType::SAMPLED_IMAGE,
                descriptor_count: slot_capacity,
            },
        ];
        let pool_info = vk::DescriptorPoolCreateInfo::default()
            .flags(vk::DescriptorPoolCreateFlags::UPDATE_AFTER_BIND)
            .max_sets(1)
            .pool_sizes(&pool_sizes);
        let pool = unsafe { device.create_descriptor_pool(&pool_info, None) }
            .map_err(fail_in("vkCreateDescriptorPool"))?;
        let allocate_info = vk::DescriptorSetAllocateInfo::default()
            .descriptor_pool(pool)
            .set_layouts(slice::from_ref(&set_layout));
        let set = unsafe { device.allocate_descriptor_sets(&allocate_info) }
            .map_err(fail_in("vkAllocateDescriptorSets"))?[0];
        let staging = create_staging_buffer(
            device,
            &memory_properties,
            FRAMES_IN_FLIGHT * FIRST_STAGING_SLOT_BYTES,
        )?;
        let limit_bytes = calculate_limit_bytes(&memory_properties);
        let mut table = ImageTable::new(slot_capacity, max_side, limit_bytes);
        table.copy_alignment =
            (limits.optimal_buffer_copy_offset_alignment as usize).max(MIN_COPY_ALIGNMENT);
        Ok(Self {
            table,
            set_layout,
            set,
            staging,
            pool,
            samplers,
            memory_properties,
            blocks: Vec::new(),
            images: Vec::new(),
            barriers: Vec::new(),
            copy_regions: Vec::new(),
            #[cfg(test)]
            failed_allocations: 0,
            #[cfg(test)]
            failed_memory_calls: 0,
        })
    }

    /// Creates the image of every upload at its first strip and names it in the image array at its last, so every written
    /// element of the array names a complete image. An image without memory frees the cached images the GPU passed and
    /// every empty memory block, and tries once more. After a second failure its slot frees, and every primitive of the
    /// frame in `primitives` that draws from that slot draws its box. Returns whether an image left while a picture waited
    /// for room, which the next frame asks for.
    pub(super) fn create_images(
        &mut self,
        device: &Device,
        timeline: vk::Semaphore,
        primitives: &mut [GpuPrimitive],
    ) -> Result<bool, RendererError> {
        let mut has_new_room = false;
        let mut index = 0;
        while index < self.table.uploads.len() {
            let Upload { slot, is_last, .. } = self.table.uploads[index];
            let key = self.table.read_entry(slot).key;
            let slot = slot as usize;
            if self.images.len() <= slot {
                self.images.resize_with(slot + 1, || None);
            }
            if self.images[slot].is_none() {
                let created = match self.create_image(device, key) {
                    Err(error) if is_out_of_memory(&error) => {
                        // @SAFETY The timeline belongs to this device
                        let completed = unsafe { device.get_semaphore_counter_value(timeline) }
                            .map_err(fail_in("vkGetSemaphoreCounterValue"))?;
                        self.table.retire_passed_images(completed);
                        has_new_room |= self.destroy_retired(device, completed);
                        // @SAFETY A block is empty once every image in it was destroyed
                        release_empty_blocks(&mut self.blocks, false, |memory| unsafe {
                            device.free_memory(memory, None)
                        });
                        self.create_image(device, key)
                    }
                    created => created,
                };
                match created {
                    Ok(image) => self.images[slot] = Some(image),
                    Err(error) if is_out_of_memory(&error) => {
                        self.table.refuse(slot as u32, primitives);
                        continue;
                    }
                    Err(error) => return Err(error),
                }
            }
            index += 1;
            let image = self.images[slot]
                .as_mut()
                .expect("the image of the upload was created above");
            if !is_last || image.is_named {
                continue;
            }
            let image_info = [vk::DescriptorImageInfo::default()
                .image_view(image.view)
                .image_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)];
            let write = vk::WriteDescriptorSet::default()
                .dst_set(self.set)
                .dst_binding(IMAGE_BINDING)
                .dst_array_element(slot as u32)
                .descriptor_type(vk::DescriptorType::SAMPLED_IMAGE)
                .image_info(&image_info);
            // @SAFETY The slot is fresh or was freed after the GPU passed its last draw, so no pending command buffer reads
            // this element, which UPDATE_UNUSED_WHILE_PENDING allows to change
            unsafe { device.update_descriptor_sets(&[write], &[]) };
            image.is_named = true;
        }
        Ok(has_new_room)
    }

    pub(super) fn record_uploads(
        &mut self,
        device: &Device,
        command_buffer: vk::CommandBuffer,
        frame_slot: usize,
    ) {
        let Self {
            table,
            staging,
            images,
            barriers,
            copy_regions,
            ..
        } = self;
        if table.uploads.is_empty() {
            return;
        }
        let slot_bytes = staging.size / FRAMES_IN_FLIGHT;
        let find_image = |upload: &Upload| {
            let image = images[upload.slot as usize]
                .as_ref()
                .expect("create_images made the image of every upload")
                .image;
            let key = table.entries[upload.slot as usize]
                .as_ref()
                .expect("an upload names a slot with an entry")
                .key;
            (image, key.count_levels())
        };
        barriers.clear();
        barriers.extend(table.uploads.iter().map(|upload| {
            let (image, levels) = find_image(upload);
            build_strip_barrier(image, levels, upload.is_first)
        }));
        // @SAFETY The caller records into a command buffer in the recording state, and every image of an upload exists
        unsafe {
            device.cmd_pipeline_barrier2(
                command_buffer,
                &vk::DependencyInfo::default().image_memory_barriers(barriers),
            );
            for upload in &table.uploads {
                copy_regions.clear();
                copy_regions.extend(table.regions[upload.regions.clone()].iter().map(|region| {
                    vk::BufferImageCopy::default()
                        .buffer_offset((frame_slot * slot_bytes + region.staging_offset) as u64)
                        .image_subresource(
                            vk::ImageSubresourceLayers::default()
                                .aspect_mask(vk::ImageAspectFlags::COLOR)
                                .mip_level(region.level.into())
                                .layer_count(1),
                        )
                        .image_offset(vk::Offset3D {
                            x: 0,
                            y: region.first_row as i32,
                            z: 0,
                        })
                        .image_extent(vk::Extent3D {
                            width: region.width,
                            height: region.rows,
                            depth: 1,
                        })
                }));
                device.cmd_copy_buffer_to_image(
                    command_buffer,
                    staging.buffer,
                    find_image(upload).0,
                    vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                    copy_regions,
                );
            }
            barriers.clear();
            barriers.extend(
                table
                    .uploads
                    .iter()
                    .filter(|upload| upload.is_last)
                    .map(|upload| {
                        let (image, levels) = find_image(upload);
                        build_sampled_barrier(image, levels)
                    }),
            );
            if !barriers.is_empty() {
                device.cmd_pipeline_barrier2(
                    command_buffer,
                    &vk::DependencyInfo::default().image_memory_barriers(barriers),
                );
            }
        }
    }

    pub(super) fn calculate_staging_growth(&self) -> Option<usize> {
        let slot_bytes = self.staging.size / FRAMES_IN_FLIGHT;
        self.table.calculate_staging_growth(slot_bytes)
    }

    /// The caller has waited until the GPU passed the last submit, which may read any slot of the old buffer.
    pub(super) unsafe fn grow_staging(
        &mut self,
        device: &Device,
        slot_bytes: usize,
    ) -> Result<(), RendererError> {
        let staging = create_staging_buffer(
            device,
            &self.memory_properties,
            FRAMES_IN_FLIGHT * slot_bytes,
        )?;
        unsafe { mem::replace(&mut self.staging, staging).destroy(device) };
        Ok(())
    }

    /// Destroys the images that retired before the GPU passed `completed`, hands every empty memory block but one back to
    /// the driver, and returns whether an image left while a picture waited for room.
    pub(super) fn destroy_retired(&mut self, device: &Device, completed: u64) -> bool {
        let Self {
            table,
            images,
            blocks,
            ..
        } = self;
        let mut has_left = false;
        table.free_retired(completed, |slot| {
            if let Some(image) = images.get_mut(slot as usize).and_then(Option::take) {
                // @SAFETY The GPU passed the last draw of the image, so no submitted work reads it
                unsafe { image.destroy(device, blocks) };
                has_left = true;
            }
        });
        if !has_left {
            return false;
        }
        // @SAFETY A block is empty once every image in it was destroyed above or before
        release_empty_blocks(blocks, true, |memory| unsafe {
            device.free_memory(memory, None)
        });
        let was_waiting = !table.waiting_for_room.is_empty();
        table.waiting_for_room.clear();
        was_waiting
    }

    /// Frees what is due at `now` without a frame, the cached images at the end of their clock and the retired images the
    /// GPU has passed, and returns whether a picture that waited for room can get it now.
    pub(super) fn free_due_images(
        &mut self,
        device: &Device,
        completed: u64,
        now: Instant,
    ) -> bool {
        self.table.expire_clocks(now);
        let has_room = self.destroy_retired(device, completed);
        self.table.arm_retire_wake(now);
        has_room
    }

    pub(super) unsafe fn destroy(&mut self, device: &Device) {
        unsafe {
            for image in self.images.drain(..).flatten() {
                image.destroy(device, &mut self.blocks);
            }
            for block in self.blocks.drain(..) {
                device.free_memory(block.memory, None);
            }
            device.destroy_descriptor_pool(self.pool, None);
            device.destroy_descriptor_set_layout(self.set_layout, None);
            for sampler in self.samplers {
                device.destroy_sampler(sampler, None);
            }
            self.staging.destroy(device);
        }
    }

    #[cfg(test)]
    pub(super) fn count_gpu_images(&self) -> usize {
        self.images.iter().flatten().count()
    }

    #[cfg(test)]
    pub(super) fn count_memory_blocks(&self) -> usize {
        self.blocks.len()
    }

    #[cfg(test)]
    pub(super) fn fail_allocations(&mut self, count: u32) {
        self.failed_allocations = count;
    }

    #[cfg(test)]
    pub(super) fn fail_memory_calls(&mut self, count: u32) {
        self.failed_memory_calls = count;
    }

    #[cfg(test)]
    pub(super) fn read_memory_block_sizes(&self) -> Vec<u64> {
        self.blocks.iter().map(|block| block.size).collect()
    }

    #[cfg(test)]
    pub(super) fn count_waiting_keys(&self) -> usize {
        self.table.waiting_for_room.len()
    }

    fn create_image(&mut self, device: &Device, key: ImageKey) -> Result<GpuImage, RendererError> {
        let levels = key.count_levels().into();
        let image_info = vk::ImageCreateInfo::default()
            .image_type(vk::ImageType::TYPE_2D)
            .format(IMAGE_FORMAT)
            .extent(vk::Extent3D {
                width: key.width.into(),
                height: key.height.into(),
                depth: 1,
            })
            .mip_levels(levels)
            .array_layers(1)
            .samples(vk::SampleCountFlags::TYPE_1)
            .tiling(vk::ImageTiling::OPTIMAL)
            .usage(vk::ImageUsageFlags::SAMPLED | vk::ImageUsageFlags::TRANSFER_DST)
            .sharing_mode(vk::SharingMode::EXCLUSIVE)
            .initial_layout(vk::ImageLayout::UNDEFINED);
        let image =
            unsafe { device.create_image(&image_info, None) }.map_err(fail_in("vkCreateImage"))?;
        let memory = self
            .allocate_image_memory(device, image)
            .inspect_err(|_| unsafe { device.destroy_image(image, None) })?;
        let view = unsafe { device.bind_image_memory(image, memory.memory, memory.range.start) }
            .map_err(fail_in("vkBindImageMemory"))
            .and_then(|()| create_image_view(device, image, IMAGE_FORMAT, levels));
        match view {
            Ok(view) => Ok(GpuImage {
                image,
                view,
                memory,
                is_named: false,
            }),
            Err(error) => {
                unsafe {
                    device.destroy_image(image, None);
                    memory.free(device, &mut self.blocks);
                }
                Err(error)
            }
        }
    }

    // An image of DEDICATED_BYTES or more gets memory for itself, so its retirement hands the memory back to the driver
    fn allocate_image_memory(
        &mut self,
        device: &Device,
        image: vk::Image,
    ) -> Result<ImageMemory, RendererError> {
        #[cfg(test)]
        if self.failed_allocations > 0 {
            self.failed_allocations -= 1;
            return Err(fail_in("vkAllocateMemory")(
                vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
            ));
        }
        let requirements = unsafe { device.get_image_memory_requirements(image) };
        let memory_type = find_memory_type(
            &self.memory_properties,
            requirements.memory_type_bits,
            vk::MemoryPropertyFlags::DEVICE_LOCAL,
            vk::MemoryPropertyFlags::HOST_VISIBLE,
        )
        .unwrap_or_else(|| {
            choose_image_memory_type(&self.memory_properties, requirements.memory_type_bits)
        });
        if requirements.size >= DEDICATED_BYTES {
            let mut dedicated = vk::MemoryDedicatedAllocateInfo::default().image(image);
            let info = vk::MemoryAllocateInfo::default()
                .allocation_size(requirements.size)
                .memory_type_index(memory_type)
                .push_next(&mut dedicated);
            let memory = self.allocate_memory(device, &info)?;
            return Ok(ImageMemory {
                memory,
                range: 0..requirements.size,
            });
        }
        let found = self.blocks.iter_mut().find_map(|block| {
            let range = (block.memory_type == memory_type)
                .then(|| allocate_range(&mut block.free, requirements.size, requirements.alignment))
                .flatten()?;
            Some(ImageMemory {
                memory: block.memory,
                range,
            })
        });
        if let Some(found) = found {
            return Ok(found);
        }
        let all_blocks_bytes = self.blocks.iter().map(|block| block.size).sum();
        let smallest = FIRST_BLOCK_BYTES.max(requirements.size.next_power_of_two());
        let mut size = smallest.max(all_blocks_bytes).min(MAX_BLOCK_BYTES);
        let info = vk::MemoryAllocateInfo::default().memory_type_index(memory_type);
        let memory = match self.allocate_memory(device, &info.allocation_size(size)) {
            Err(error) if size > smallest && is_out_of_memory(&error) => {
                size = smallest;
                self.allocate_memory(device, &info.allocation_size(size))?
            }
            allocated => allocated?,
        };
        let mut free = iter::once(0..size).collect();
        let range = allocate_range(&mut free, requirements.size, requirements.alignment)
            .expect("an image under DEDICATED_BYTES fits an empty block");
        self.blocks.push(MemoryBlock {
            memory,
            memory_type,
            size,
            free,
        });
        Ok(ImageMemory { memory, range })
    }

    fn allocate_memory(
        &mut self,
        device: &Device,
        info: &vk::MemoryAllocateInfo,
    ) -> Result<vk::DeviceMemory, RendererError> {
        #[cfg(test)]
        if self.failed_memory_calls > 0 {
            self.failed_memory_calls -= 1;
            return Err(fail_in("vkAllocateMemory")(
                vk::Result::ERROR_OUT_OF_DEVICE_MEMORY,
            ));
        }
        // @SAFETY The memory type is one the image of this device allows, and a chained dedicated info names that same image
        unsafe { device.allocate_memory(info, None) }.map_err(fail_in("vkAllocateMemory"))
    }
}

pub(super) fn open_staging_slot(staging: &mut MappedBuffer, frame_slot: usize) -> &mut [u8] {
    let slot_bytes = staging.size / FRAMES_IN_FLIGHT;
    // @SAFETY The staging buffer is mapped coherent memory of FRAMES_IN_FLIGHT slots. The copies of the frame that last
    // read this slot finished before the caller opened it. No other code writes the mapping while the slice lives
    unsafe {
        slice::from_raw_parts_mut(
            staging.mapped.as_ptr().add(frame_slot * slot_bytes),
            slot_bytes,
        )
    }
}

struct TableEntry {
    key: ImageKey,
    content: Option<u64>,
    last_attempt: u64,
    margin_attempt: u64,
    last_submit: u64,
    clock: Option<Instant>,
    strips: Option<Strips>,
    gpu_bytes: u64,
}

impl TableEntry {
    // A clock that started for an image the attempt has not placed or kept in the margin
    fn find_cached_clock(&self, attempt: u64) -> Option<Instant> {
        self.clock
            .filter(|_| self.last_attempt != attempt && self.margin_attempt != attempt)
    }
}

struct Strips {
    levels: DecodedLevels,
    next_byte: usize,
}

#[derive(Clone, Copy, Default)]
struct ViewSlots {
    held: u32,
    created: u32,
}

struct WaitingKey {
    key: ImageKey,
    attempt: u64,
}

#[derive(Clone)]
struct Upload {
    slot: u32,
    regions: Range<usize>,
    is_first: bool,
    is_last: bool,
    previous: Option<u64>,
    previous_byte: usize,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct StagedRegion {
    staging_offset: usize,
    level: u8,
    first_row: u32,
    rows: u32,
    width: u32,
}

struct MemoryBlock {
    memory: vk::DeviceMemory,
    memory_type: u32,
    size: u64,
    free: Vec<Range<u64>>,
}

struct GpuImage {
    image: vk::Image,
    view: vk::ImageView,
    memory: ImageMemory,
    is_named: bool,
}

impl GpuImage {
    unsafe fn destroy(self, device: &Device, blocks: &mut [MemoryBlock]) {
        unsafe {
            device.destroy_image_view(self.view, None);
            device.destroy_image(self.image, None);
            self.memory.free(device, blocks);
        }
    }
}

struct ImageMemory {
    memory: vk::DeviceMemory,
    range: Range<u64>,
}

impl ImageMemory {
    // Memory that no block holds is the dedicated memory of one image
    unsafe fn free(self, device: &Device, blocks: &mut [MemoryBlock]) {
        match blocks.iter_mut().find(|block| block.memory == self.memory) {
            Some(block) => free_range(&mut block.free, self.range),
            None => unsafe { device.free_memory(self.memory, None) },
        }
    }
}

fn calculate_limit_bytes(memory_properties: &vk::PhysicalDeviceMemoryProperties) -> u64 {
    let heaps = &memory_properties.memory_heaps[..memory_properties.memory_heap_count as usize];
    let vram = (heaps.iter())
        .filter(|heap| heap.flags.contains(vk::MemoryHeapFlags::DEVICE_LOCAL))
        .map(|heap| heap.size)
        .max()
        .unwrap_or_default();
    (vram / VRAM_PER_KEPT_BYTE).min(MAX_KEPT_BYTES)
}

fn is_out_of_memory(error: &RendererError) -> bool {
    matches!(
        error,
        RendererError::Vulkan {
            result: vk::Result::ERROR_OUT_OF_DEVICE_MEMORY | vk::Result::ERROR_OUT_OF_HOST_MEMORY,
            ..
        }
    )
}

fn create_sampler(
    device: &Device,
    filter: vk::Filter,
    mipmap_mode: vk::SamplerMipmapMode,
) -> Result<vk::Sampler, RendererError> {
    let info = vk::SamplerCreateInfo::default()
        .mag_filter(filter)
        .min_filter(filter)
        .mipmap_mode(mipmap_mode)
        .address_mode_u(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_v(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .address_mode_w(vk::SamplerAddressMode::CLAMP_TO_EDGE)
        .max_lod(vk::LOD_CLAMP_NONE);
    unsafe { device.create_sampler(&info, None) }.map_err(fail_in("vkCreateSampler"))
}

fn build_sampler_binding(
    binding: u32,
    sampler: &[vk::Sampler],
) -> vk::DescriptorSetLayoutBinding<'_> {
    vk::DescriptorSetLayoutBinding::default()
        .binding(binding)
        .descriptor_type(vk::DescriptorType::SAMPLER)
        .stage_flags(vk::ShaderStageFlags::FRAGMENT)
        .immutable_samplers(sampler)
}

// A later strip goes from TRANSFER_DST_OPTIMAL to itself, since two frames in flight write the same image without a
// wait between them
fn build_strip_barrier(
    image: vk::Image,
    levels: u8,
    is_first: bool,
) -> vk::ImageMemoryBarrier2<'static> {
    let barrier = build_image_barrier(image, levels)
        .dst_stage_mask(vk::PipelineStageFlags2::COPY)
        .dst_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .new_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL);
    if is_first {
        barrier
            .src_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
            .old_layout(vk::ImageLayout::UNDEFINED)
    } else {
        barrier
            .src_stage_mask(vk::PipelineStageFlags2::COPY)
            .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
            .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
    }
}

fn build_sampled_barrier(image: vk::Image, levels: u8) -> vk::ImageMemoryBarrier2<'static> {
    build_image_barrier(image, levels)
        .src_stage_mask(vk::PipelineStageFlags2::COPY)
        .src_access_mask(vk::AccessFlags2::TRANSFER_WRITE)
        .dst_stage_mask(vk::PipelineStageFlags2::FRAGMENT_SHADER)
        .dst_access_mask(vk::AccessFlags2::SHADER_SAMPLED_READ)
        .old_layout(vk::ImageLayout::TRANSFER_DST_OPTIMAL)
        .new_layout(vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL)
}

fn build_image_barrier(image: vk::Image, levels: u8) -> vk::ImageMemoryBarrier2<'static> {
    vk::ImageMemoryBarrier2::default()
        .image(image)
        .subresource_range(
            vk::ImageSubresourceRange::default()
                .aspect_mask(vk::ImageAspectFlags::COLOR)
                .level_count(levels.into())
                .layer_count(1),
        )
}

// The free ranges of a block stay sorted by their start and apart from each other, and the first that holds `size` at
// `alignment` gives its start, while the bytes skipped for the alignment stay free
fn allocate_range(free: &mut Vec<Range<u64>>, size: u64, alignment: u64) -> Option<Range<u64>> {
    let (index, start) = free.iter().enumerate().find_map(|(index, range)| {
        let start = range.start.next_multiple_of(alignment);
        (start + size <= range.end).then_some((index, start))
    })?;
    let taken = start..start + size;
    let range = free[index].clone();
    let kept = [range.start..taken.start, taken.end..range.end];
    free.splice(
        index..=index,
        kept.into_iter().filter(|kept| !kept.is_empty()),
    );
    Some(taken)
}

// The largest empty block stays, so a scroll that frees and creates images does not allocate memory on every frame
fn release_empty_blocks(
    blocks: &mut Vec<MemoryBlock>,
    keeps_largest: bool,
    mut free_memory: impl FnMut(vk::DeviceMemory),
) {
    let is_empty = |block: &MemoryBlock| block.free.len() == 1 && block.free[0] == (0..block.size);
    let kept = (blocks.iter().enumerate())
        .filter(|(_, block)| keeps_largest && is_empty(block))
        .max_by_key(|(_, block)| block.size)
        .map(|(index, _)| index);
    let mut index = 0;
    blocks.retain(|block| {
        let is_kept = !is_empty(block) || Some(index) == kept;
        index += 1;
        if !is_kept {
            free_memory(block.memory);
        }
        is_kept
    });
}

// Starts the clock of a complete image a frame left out, or retires an image still in its strips with its levels, and
// returns whether the image stays
fn leave_out(
    entry: &mut TableEntry,
    slot: u32,
    retires: bool,
    retiring: &mut Vec<u32>,
    kept_bytes: &mut u64,
    now: Instant,
    oldest_clock: &mut Option<Instant>,
) -> bool {
    if retires || entry.content.is_none() {
        entry.strips = None;
        *kept_bytes -= entry.gpu_bytes;
        retiring.push(slot);
        return false;
    }
    let clock = *entry.clock.get_or_insert(now);
    *oldest_clock = Some(oldest_clock.map_or(clock, |oldest| oldest.min(clock)));
    true
}

fn release_view_slot(views: &mut HashMap<u64, ViewSlots>, view_serial: u64) {
    let view = views
        .get_mut(&view_serial)
        .expect("a held slot counts in its View");
    view.held -= 1;
    if view.held == 0 {
        views.remove(&view_serial);
    }
}

fn free_range(free: &mut Vec<Range<u64>>, range: Range<u64>) {
    let index = free.partition_point(|free| free.end <= range.start);
    let joins_next = free.get(index).is_some_and(|next| next.start == range.end);
    let joins_previous = index > 0 && free[index - 1].end == range.start;
    match (joins_previous, joins_next) {
        (true, true) => {
            free[index - 1].end = free[index].end;
            free.remove(index);
        }
        (true, false) => free[index - 1].end = range.end,
        (false, true) => free[index].start = range.start,
        (false, false) => free.insert(index, range),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, LazyLock};

    use super::*;

    const KEY: ImageKey = ImageKey {
        view_serial: 1,
        offset: 64,
        width: 2,
        height: 1,
        source: ImageSource::Raw,
    };
    const PICTURE: DecodedImage = DecodedImage {
        view_serial: 1,
        entry: [4096, 900],
        generation: 3,
        size: [32, 32],
    };
    const LARGE_SIDE: u16 = 2048;
    const GALLERY_SIZE: [u16; 2] = [8, 8];
    const GALLERY_STAGING_BYTES: usize = 4096;
    static START: LazyLock<Instant> = LazyLock::new(Instant::now);

    // Catches an alignment taken from the start of the block, which overlaps two images, and the padding of an alignment
    // lost for later allocations, on the image alignments the RTX 3070 and the Radeon integrated GPU report
    #[test]
    fn a_range_starts_at_its_alignment_and_leaves_the_padding_free() {
        for alignment in [256, 1024, 4096, 65536] {
            let mut free = build_free_list(FIRST_BLOCK_BYTES);
            let first = allocate_range(&mut free, 100, alignment).unwrap();
            let second = allocate_range(&mut free, 100, alignment).unwrap();
            assert_eq!([first.start, second.start], [0, alignment]);
            assert_eq!(free, [100..alignment, alignment + 100..FIRST_BLOCK_BYTES]);
            assert_eq!(allocate_range(&mut free, 100, 4), Some(100..200));
        }
    }

    // Catches a full block that still hands out a range, which lays a second image over the first, so the store takes a
    // new block, and a search that skips a hole of the right size at the front
    #[test]
    fn a_full_block_gives_no_range_and_a_freed_hole_takes_the_next_image() {
        let mut free = build_free_list(FIRST_BLOCK_BYTES);
        let halves =
            [0, 1].map(|_| allocate_range(&mut free, FIRST_BLOCK_BYTES / 2, 1024).unwrap());
        assert!(free.is_empty());
        assert_eq!(allocate_range(&mut free, 1024, 1024), None);
        free_range(&mut free, halves[0].clone());
        assert_eq!(allocate_range(&mut free, 1024, 1024), Some(0..1024));
    }

    // Catches a freed range kept apart from its free neighbours, which splits a block into holes too small for an image
    // the block has room for
    #[test]
    fn freed_neighbours_merge_into_one_range() {
        let mut free = build_free_list(FIRST_BLOCK_BYTES);
        let ranges = [0, 1, 2].map(|_| allocate_range(&mut free, 4096, 4096).unwrap());
        free_range(&mut free, ranges[0].clone());
        free_range(&mut free, ranges[2].clone());
        assert_eq!(free, [0..4096, 8192..FIRST_BLOCK_BYTES]);
        free_range(&mut free, ranges[1].clone());
        assert_eq!(free, build_free_list(FIRST_BLOCK_BYTES));
    }

    // Catches an image whose slot frees before the GPU passed its last draw, which lets a new image take a descriptor a
    // frame in flight still samples, and an image that stays once no frame places it
    #[test]
    fn an_image_left_unplaced_frees_its_slot_once_the_timeline_passes_its_last_draw() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; 64];
        let wide = ImageKey { width: 4, ..KEY };
        table.start_frame(1);
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        table.finish_frame(*START);
        table.start_frame(2);
        let new_slot = table.place(&mut staging, wide, 2, &[2; 16]).unwrap();
        table.finish_frame(*START);
        assert_ne!(new_slot, slot);
        assert_eq!(table.retiring, [slot]);
        let mut freed = Vec::new();
        table.free_retired(0, |slot| freed.push(slot));
        assert!(freed.is_empty());
        table.free_retired(1, |slot| freed.push(slot));
        assert_eq!(freed, [slot]);
        assert_eq!(table.free_slots, [slot]);
    }

    // Catches a full staging slot that drops a picture with an image or draws a new one with no content, and a deferred
    // upload that asks for no next frame or waits for the next guest render
    #[test]
    fn past_a_full_staging_slot_a_picture_keeps_its_content_and_uploads_in_the_next_frame() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; 16];
        let square = ImageKey {
            offset: 128,
            width: 2,
            height: 2,
            ..KEY
        };
        let other = ImageKey { offset: 256, ..KEY };
        table.start_frame(1);
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        table.finish_frame(*START);
        table.start_frame(2);
        let square_slot = table.place(&mut staging, square, 1, &[2; 16]);
        assert!(square_slot.is_some());
        assert_eq!(table.place(&mut staging, KEY, 2, &[3; 8]), Some(slot));
        assert!(table.has_deferred_pictures());
        assert_eq!(table.place(&mut staging, other, 1, &[4; 8]), None);
        assert_eq!([table.staged_bytes, table.wanted_bytes], [16, 32]);
        table.finish_frame(*START);
        table.start_frame(3);
        assert_eq!(table.place(&mut staging, square, 1, &[2; 16]), square_slot);
        assert_eq!(table.place(&mut staging, KEY, 2, &[3; 8]), Some(slot));
        assert_eq!(table.staged_bytes(), 8);
        assert!(!table.has_deferred_pictures());
        assert_eq!(staging[..8], [3; 8]);
    }

    // Catches a picture past the room of the slot that leaves its bytes out of the wanted bytes, which keeps the staging
    // buffer at a size that never holds it, and a slot as large as the wanted bytes that still defers the picture
    #[test]
    fn a_picture_past_the_slot_counts_in_the_wanted_bytes_and_stages_once_the_slot_holds_them() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let square = ImageKey { height: 2, ..KEY };
        let mut staging = vec![0; 12];
        table.start_frame(1);
        assert_eq!(table.place(&mut staging, square, 1, &[1; 16]), None);
        assert!(table.has_deferred_pictures());
        assert_eq!(table.wanted_bytes, 16);
        table.finish_frame(*START);
        let mut grown = vec![0; table.wanted_bytes];
        table.start_frame(2);
        assert!(table.place(&mut grown, square, 1, &[1; 16]).is_some());
        assert_eq!([table.staged_bytes, table.wanted_bytes], [16, 16]);
        assert!(!table.has_deferred_pictures());
    }

    // Catches a slot that grows to the bytes wanted with no power of two, which makes the next larger frame grow it again,
    // a slot past the cap of four panes at the Pass 0 limit, and a slot at the cap that keeps growing on every frame
    #[test]
    fn the_staging_slot_grows_to_the_next_power_of_two_of_the_wanted_bytes_up_to_its_cap() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        table.wanted_bytes = 1_313_280;
        assert_eq!(
            table.calculate_staging_growth(FIRST_STAGING_SLOT_BYTES),
            Some(2 * 1024 * 1024)
        );
        assert_eq!(table.calculate_staging_growth(2 * 1024 * 1024), None);
        table.wanted_bytes = MAX_STAGING_SLOT_BYTES + 1;
        assert_eq!(
            table.calculate_staging_growth(FIRST_STAGING_SLOT_BYTES),
            Some(MAX_STAGING_SLOT_BYTES)
        );
        assert_eq!(table.calculate_staging_growth(MAX_STAGING_SLOT_BYTES), None);
    }

    // Catches a frame that never reached its submit and keeps the content of its uploads, which leaves their images empty,
    // and a key past the largest image, past the largest staging slot or past the last slot that gets a slot or asks for a
    // frame
    #[test]
    fn an_unsubmitted_frame_stages_again_and_a_key_no_frame_can_place_gets_no_slot() {
        let mut table = ImageTable::new(1, 2, MAX_KEPT_BYTES);
        let mut staging = vec![0; 12];
        let wide = ImageKey { width: 3, ..KEY };
        let square = ImageKey { height: 2, ..KEY };
        let oversized = vec![0; MAX_STAGING_SLOT_BYTES + 4];
        let other_view = ImageKey {
            view_serial: 2,
            ..KEY
        };
        table.start_frame(1);
        assert_eq!(table.place(&mut staging, wide, 1, &[1; 12]), None);
        assert_eq!(table.place(&mut staging, square, 1, &oversized), None);
        assert!(!table.has_deferred_pictures());
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        table.start_frame(1);
        assert_eq!(table.place(&mut staging, KEY, 1, &[1; 8]), Some(slot));
        assert_eq!(table.staged_bytes(), 8);
        assert_eq!(table.place(&mut staging, other_view, 1, &[2; 8]), None);
        assert!(!table.has_deferred_pictures());
    }

    // Catches a View that takes the slots of the other panes, a share that leaves out an image still retiring, which lets
    // the View hold more slots than its share, and a share that stays spent once an image of the View was freed
    #[test]
    fn a_view_at_its_share_gets_no_slot_while_another_view_does_until_one_of_its_images_frees() {
        let mut table = ImageTable::new(8, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; 64];
        let [first, second, third] = [64, 128, 192].map(|offset| ImageKey { offset, ..KEY });
        let other_view = ImageKey {
            view_serial: 2,
            ..KEY
        };
        let mut place = |table: &mut ImageTable, key| table.place(&mut staging, key, 1, &[1; 8]);
        table.start_frame(1);
        assert!(place(&mut table, first).is_some());
        assert!(place(&mut table, second).is_some());
        assert_eq!(place(&mut table, third), None);
        assert!(place(&mut table, other_view).is_some());
        assert!(!table.has_deferred_pictures());
        table.finish_frame(*START);
        table.start_frame(2);
        assert!(place(&mut table, second).is_some());
        table.finish_frame(*START);
        table.free_retired(0, |_| {});
        table.start_frame(3);
        assert!(place(&mut table, second).is_some());
        assert_eq!(place(&mut table, third), None);
        table.finish_frame(*START);
        table.free_retired(1, |_| {});
        table.start_frame(4);
        assert!(place(&mut table, third).is_some());
    }

    // Catches a View that creates more than NEW_IMAGES_PER_FRAME images in one frame, a picture left for the next frame
    // that asks for no frame, and a budget still spent in the next frame
    #[test]
    fn past_the_creation_budget_new_pictures_ask_for_the_next_frame_and_get_their_slots_there() {
        let count = NEW_IMAGES_PER_FRAME + 4;
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; count as usize * 4];
        let keys: Vec<_> = (0..count)
            .map(|index| ImageKey {
                offset: index * 4,
                width: 1,
                height: 1,
                ..KEY
            })
            .collect();
        let mut place_all = |table: &mut ImageTable| {
            keys.iter()
                .filter(|&&key| table.place(&mut staging, key, 1, &[1; 4]).is_some())
                .count()
        };
        table.start_frame(1);
        assert_eq!(place_all(&mut table), NEW_IMAGES_PER_FRAME as usize);
        assert!(table.has_deferred_pictures());
        table.finish_frame(*START);
        table.start_frame(2);
        assert_eq!(place_all(&mut table), count as usize);
        assert!(!table.has_deferred_pictures());
        assert_eq!(table.staged_bytes(), 4 * 4);
    }

    // Catches a picture placed again in its frame that adds its bytes to the wanted bytes each time, which grows the staging
    // slot of a sprite drawn many times up to its cap, for a new key and for a known key with new content
    #[test]
    fn a_picture_placed_three_times_with_no_room_wants_its_bytes_once() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; 8];
        let square = ImageKey { height: 2, ..KEY };
        let other = ImageKey { offset: 256, ..KEY };
        table.start_frame(1);
        let slot = table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        for _ in 0..3 {
            assert_eq!(table.place(&mut staging, square, 1, &[2; 16]), None);
        }
        assert_eq!(table.wanted_bytes, 8 + 16);
        table.finish_frame(*START);
        table.start_frame(2);
        assert!(table.place(&mut staging, other, 1, &[3; 8]).is_some());
        for _ in 0..3 {
            assert_eq!(table.place(&mut staging, KEY, 2, &[4; 8]), Some(slot));
        }
        assert_eq!(table.wanted_bytes, 8 + 8);
    }

    // Catches a new picture past the creation budget that adds its bytes to the wanted bytes, which grows the staging slot
    // for pictures the next frame cannot create, and a picture with an entry that the slot of the wanted bytes leaves out
    #[test]
    fn the_wanted_bytes_hold_the_pictures_of_the_creation_budget_and_the_next_frame_stages_them_all()
     {
        let budget = NEW_IMAGES_PER_FRAME as usize;
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let keys: Vec<_> = (0..NEW_IMAGES_PER_FRAME + 10)
            .map(|index| ImageKey {
                offset: index * 4,
                width: 1,
                height: 1,
                ..KEY
            })
            .collect();
        let place_all = |table: &mut ImageTable, staging: &mut [u8]| -> Vec<_> {
            keys.iter()
                .map(|&key| table.place(staging, key, 1, &[1; 4]))
                .collect()
        };
        let mut staging = vec![0; 2 * 4];
        table.start_frame(1);
        place_all(&mut table, &mut staging);
        assert_eq!(table.wanted_bytes, budget * 4);
        table.finish_frame(*START);
        let mut staging = vec![0; table.wanted_bytes];
        table.start_frame(2);
        let placed = place_all(&mut table, &mut staging);
        assert!(placed[..budget].iter().all(Option::is_some));
    }

    // Catches an image whose first upload waits for a frame with room and leaves the creation budget out, which lets one View
    // create the waiting images and NEW_IMAGES_PER_FRAME new ones in the same frame
    #[test]
    fn waiting_images_and_new_keys_share_the_creation_budget_of_the_frame_of_their_first_upload() {
        let budget = NEW_IMAGES_PER_FRAME as usize;
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let keys: Vec<_> = (0..2 * NEW_IMAGES_PER_FRAME)
            .map(|index| ImageKey {
                offset: index * 4,
                width: 1,
                height: 1,
                ..KEY
            })
            .collect();
        let new_keys_first: Vec<_> = keys.iter().rev().copied().collect();
        let place_keys =
            |table: &mut ImageTable, staging: &mut [u8], keys: &[ImageKey]| -> Vec<_> {
                keys.iter()
                    .map(|&key| table.place(staging, key, 1, &[1; 4]))
                    .collect()
            };
        table.start_frame(1);
        assert!(
            place_keys(&mut table, &mut [], &keys)
                .iter()
                .all(Option::is_none)
        );
        assert_eq!(
            [table.slots.len(), table.wanted_bytes],
            [budget, budget * 4]
        );
        table.finish_frame(*START);
        let mut staging = vec![0; 2 * budget * 4];
        table.start_frame(2);
        let placed = place_keys(&mut table, &mut staging, &new_keys_first);
        assert_eq!(
            [table.uploads.len(), table.wanted_bytes],
            [budget, budget * 4]
        );
        assert!(placed[..budget].iter().all(Option::is_some));
        assert!(placed[budget..].iter().all(Option::is_none));
        assert!(table.has_deferred_pictures());
        table.finish_frame(*START);
        table.start_frame(3);
        let placed = place_keys(&mut table, &mut staging, &keys);
        assert_eq!(table.uploads.len(), budget);
        assert!(placed.iter().all(Option::is_some));
        assert!(!table.has_deferred_pictures());
    }

    // Catches a strip cut inside a row, rows out of the order of the buffer, a region of 0 rows, a slot handed out before
    // the last strip, a later strip marked first, levels kept in the View past the first strip, levels dropped before the
    // submit of the last strip or kept past it, and a frame left with rows that does not ask for the next frame.
    #[test]
    fn a_decoded_image_uploads_whole_rows_in_buffer_order_over_the_frames_its_bytes_need() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let key = PICTURE.build_key(0);
        let built = build_levels(PICTURE.size);
        let counted = Arc::new(());
        let mut levels = Some(build_counted_levels(PICTURE.size, &counted));
        let mut staging = vec![0; 2048];
        let mut uploaded = Vec::new();
        let mut strips = Vec::new();
        for frame in 1..=3 {
            table.start_frame(frame);
            let slot = table.stage_strips(&mut staging, key, &mut levels, false);
            let upload = table.uploads.last().unwrap().clone();
            let regions = table.regions[upload.regions.clone()].to_vec();
            for region in &regions {
                let len = (region.rows * region.width) as usize * RGBA_BYTES;
                uploaded.extend_from_slice(&staging[region.staging_offset..][..len]);
            }
            let rows = regions
                .iter()
                .map(|region| [region.level.into(), region.first_row, region.rows]);
            strips.push((rows.collect::<Vec<_>>(), [upload.is_first, upload.is_last]));
            assert_eq!(slot.is_some(), upload.is_last);
            assert_eq!(table.has_deferred_pictures(), !upload.is_last);
            assert!(levels.is_none());
            table.finish_frame(*START);
            assert_eq!(
                Arc::strong_count(&counted),
                if upload.is_last { 1 } else { 2 }
            );
        }
        let expected = [
            (vec![[0, 0, 16]], [true, false]),
            (vec![[0, 16, 16]], [false, false]),
            (
                vec![[1, 0, 16], [2, 0, 8], [3, 0, 4], [4, 0, 2], [5, 0, 1]],
                [false, true],
            ),
        ];
        assert_eq!(strips, expected);
        assert_eq!(uploaded, built.bytes);
        let slot = table.slots[&key];
        assert!(
            table.entries[slot as usize]
                .as_ref()
                .unwrap()
                .strips
                .is_none()
        );
        table.start_frame(4);
        assert!(table.find_decoded(PICTURE, 0).is_served);
    }

    // Catches strips past the decoded bytes one frame stages, which a burst of large pictures spends in one frame, and a
    // second image that takes rows the first one left for the next frame.
    #[test]
    fn the_strips_of_all_images_stage_at_most_their_bytes_per_frame() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 16_384, MAX_KEPT_BYTES);
        let large = DecodedImage {
            size: [LARGE_SIDE; 2],
            ..PICTURE
        };
        let other = DecodedImage {
            entry: [8192, 900],
            ..large
        };
        let mut staging = vec![0; MAX_STAGING_SLOT_BYTES];
        let mut levels = [large, other].map(|picture| Some(build_levels(picture.size)));
        let mut frames = 0;
        let mut finished = [false; 2];
        while !finished.iter().all(|&is_finished| is_finished) {
            frames += 1;
            table.start_frame(frames);
            for (index, picture) in [large, other].into_iter().enumerate() {
                let key = picture.build_key(0);
                finished[index] |= table
                    .stage_strips(&mut staging, key, &mut levels[index], false)
                    .is_some();
            }
            assert!(table.strip_bytes <= STRIP_BYTES_PER_FRAME);
            table.finish_frame(*START);
        }
        assert_eq!(frames, 3);
    }

    // Catches a frame that never reached its submit and leaves its strips staged, which uploads rows the GPU never got,
    // an incomplete image the frame left unplaced that keeps its levels, and bytes of the GPU images that miss an image
    // or keep one that freed.
    #[test]
    fn an_unsubmitted_strip_stages_again_and_an_unplaced_incomplete_image_drops_its_levels() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let key = PICTURE.build_key(0);
        let counted = Arc::new(());
        let mut levels = Some(build_counted_levels(PICTURE.size, &counted));
        let mut staging = vec![0; 2048];
        let mut stage = |table: &mut ImageTable, frame| {
            table.start_frame(frame);
            table.stage_strips(&mut staging, key, &mut levels, false);
            let upload = table.uploads.last().unwrap().clone();
            (upload.is_first, table.regions[upload.regions].to_vec())
        };
        let first = stage(&mut table, 1);
        assert_eq!(stage(&mut table, 1), first);
        assert!(first.0);
        table.finish_frame(*START);
        assert_eq!(
            table.gpu_bytes(),
            calculate_chain_bytes(PICTURE.size, 0) as u64
        );
        assert_eq!(Arc::strong_count(&counted), 2);
        table.start_frame(2);
        table.finish_frame(*START);
        assert_eq!(Arc::strong_count(&counted), 1);
        let slot = table.retiring[0];
        assert!(
            table.entries[slot as usize]
                .as_ref()
                .unwrap()
                .strips
                .is_none()
        );
        table.free_retired(2, |_| {});
        assert_eq!(table.gpu_bytes(), 0);
    }

    // Catches an entry of a failed attempt that counts as placed in the retry of its frame, which keeps its strips and their
    // counted bytes past a retry that leaves it out, and an entry that never reached a submit and waits for the GPU.
    #[test]
    fn a_retry_of_a_frame_retires_an_image_only_its_failed_attempt_staged_and_drops_its_levels() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let counted = Arc::new(());
        let mut levels = Some(build_counted_levels(PICTURE.size, &counted));
        let mut staging = vec![0; 2048];
        table.start_frame(1);
        table.stage_strips(&mut staging, PICTURE.build_key(0), &mut levels, false);
        table.start_frame(1);
        table.finish_frame(*START);
        assert_eq!(table.retiring.len(), 1);
        assert_eq!(Arc::strong_count(&counted), 1);
        table.free_retired(0, |_| {});
        assert_eq!(table.gpu_bytes(), 0);
    }

    // Catches a raw picture placed without room in a failed attempt that the retry of its frame counts as placed, which
    // leaves it out of the new images and of the bytes the frame wants.
    #[test]
    fn a_raw_picture_without_room_in_a_failed_attempt_counts_again_in_the_retry() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let pixels = vec![1; usize::from(KEY.width) * usize::from(KEY.height) * RGBA_BYTES];
        for _ in 0..2 {
            table.start_frame(1);
            assert_eq!(table.place(&mut [], KEY, 1, &pixels), None);
            assert_eq!(table.wanted_bytes, pixels.len());
            assert_eq!(table.views[&KEY.view_serial].created, 1);
        }
    }

    // Catches wanted bytes that leave the strips out, which keeps a staging slot full of a canvas from ever staging a
    // strip, and strips past the bytes of one frame that grow the slot further.
    #[test]
    fn the_wanted_bytes_hold_the_raw_pictures_and_the_strips_up_to_the_bytes_of_one_frame() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 16_384, MAX_KEPT_BYTES);
        let canvas = ImageKey {
            width: 512,
            height: 512,
            ..KEY
        };
        let canvas_bytes = 512 * 512 * RGBA_BYTES;
        let mut staging = vec![0; canvas_bytes];
        for (side, wanted) in [(1024, 8 << 20), (2 * LARGE_SIDE, 32 << 20)] {
            let picture = DecodedImage {
                size: [side; 2],
                ..PICTURE
            };
            let mut levels = Some(build_levels(picture.size));
            table.start_frame(1);
            assert!(
                table
                    .place(&mut staging, canvas, 1, &vec![1; canvas_bytes])
                    .is_some()
            );
            assert_eq!(
                table.stage_strips(&mut staging, picture.build_key(0), &mut levels, false),
                None
            );
            assert!(table.has_deferred_pictures());
            assert_eq!(table.calculate_staging_growth(canvas_bytes), Some(wanted));
        }
    }

    // Catches a staged range that starts off the copy alignment of the device, for a raw picture and for each level of a
    // strip.
    #[test]
    fn every_staged_range_starts_at_a_multiple_of_the_copy_alignment() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        table.copy_alignment = 64;
        let mut staging = vec![0; 64 * 1024];
        let mut levels = Some(build_levels(PICTURE.size));
        table.start_frame(1);
        table.place(&mut staging, KEY, 1, &[1; 8]).unwrap();
        table
            .place(&mut staging, ImageKey { offset: 128, ..KEY }, 1, &[2; 8])
            .unwrap();
        table
            .stage_strips(&mut staging, PICTURE.build_key(0), &mut levels, false)
            .unwrap();
        let offsets: Vec<_> = table
            .regions
            .iter()
            .map(|region| region.staging_offset)
            .collect();
        assert_eq!(offsets.len(), 2 + 6);
        assert!(offsets.iter().all(|offset| offset % 64 == 0));
        assert!(offsets.is_sorted() && offsets[1] == 64);
    }

    // Catches a first strip that keeps the layout of an image not written yet, a later strip that drops the rows before
    // it or starts its copy before the copy of the frame before ends, and a last barrier that leaves the image in a layout
    // the shader cannot sample, on any level but the first.
    #[test]
    fn a_first_strip_starts_from_an_undefined_layout_a_later_one_waits_on_the_copy_before_and_the_last_ends_sampled()
     {
        let first = build_strip_barrier(vk::Image::null(), 6, true);
        let later = build_strip_barrier(vk::Image::null(), 6, false);
        let sampled = build_sampled_barrier(vk::Image::null(), 6);
        assert_eq!(
            [first.old_layout, first.new_layout],
            [
                vk::ImageLayout::UNDEFINED,
                vk::ImageLayout::TRANSFER_DST_OPTIMAL
            ]
        );
        assert_eq!(
            [later.old_layout, later.new_layout],
            [vk::ImageLayout::TRANSFER_DST_OPTIMAL; 2]
        );
        assert_eq!(
            [later.src_stage_mask, later.dst_stage_mask],
            [vk::PipelineStageFlags2::COPY; 2]
        );
        assert_eq!(
            [later.src_access_mask, later.dst_access_mask],
            [vk::AccessFlags2::TRANSFER_WRITE; 2]
        );
        assert_eq!(
            [sampled.old_layout, sampled.new_layout],
            [
                vk::ImageLayout::TRANSFER_DST_OPTIMAL,
                vk::ImageLayout::SHADER_READ_ONLY_OPTIMAL
            ]
        );
        let ranges = [first, later, sampled].map(|barrier| barrier.subresource_range.level_count);
        assert_eq!(ranges, [6; 3]);
    }

    // Catches a level that leaves a side under the size drawn, one larger than needed, and one past the largest side the
    // device takes.
    #[test]
    fn the_level_a_frame_needs_is_the_smallest_that_covers_the_drawn_size_and_fits_the_device() {
        let table = ImageTable::new(MAX_IMAGE_SLOTS, 16, MAX_KEPT_BYTES);
        assert_eq!(table.find_level([32, 32], [10, 10]), 1);
        assert_eq!(table.find_level([32, 32], [9, 16]), 1);
        assert_eq!(table.find_level([32, 32], [4, 3]), 3);
        assert_eq!(table.find_level([32, 32], [1, 1]), 5);
        assert_eq!(table.find_level([32, 32], [40, 40]), 1);
        assert_eq!(table.find_level([64, 8], [64, 8]), 2);
    }

    // Catches a probe that asks for a decode a larger complete image serves, one that leaves an image it hands out to
    // retire, a picture without an image to draw while a larger one uploads, and a smaller image that stays placed once a
    // larger one serves the picture.
    #[test]
    fn a_larger_complete_image_serves_a_smaller_level_and_a_smaller_one_draws_while_a_larger_uploads()
     {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; 1024];
        let small = PICTURE.build_key(2);
        let mut small_levels = Some(build_levels([8, 8]));
        table.start_frame(1);
        let small_slot = table
            .stage_strips(&mut staging, small, &mut small_levels, false)
            .unwrap();
        table.finish_frame(*START);
        table.start_frame(2);
        let served = table.find_decoded(PICTURE, 4);
        assert_eq!(
            [served.slot, served.uploading.map(|_| 0)],
            [Some(small_slot), None]
        );
        assert!(served.is_served);
        let whole = PICTURE.build_key(0);
        let mut whole_levels = Some(build_levels(PICTURE.size));
        assert_eq!(
            table.stage_strips(&mut staging, whole, &mut whole_levels, false),
            None
        );
        table.finish_frame(*START);
        let mut frame = 3;
        let whole_slot = loop {
            table.start_frame(frame);
            let found = table.find_decoded(PICTURE, 0);
            if found.is_served {
                break found.slot.unwrap();
            }
            assert_eq!(
                found,
                FoundImage {
                    slot: Some(small_slot),
                    uploading: Some(whole),
                    ..FoundImage::default()
                }
            );
            table.stage_strips(&mut staging, whole, &mut None, false);
            table.finish_frame(*START);
            assert!(table.retiring.is_empty());
            frame += 1;
        };
        table.finish_frame(*START);
        assert_ne!(whole_slot, small_slot);
        assert!(table.read_entry(small_slot).clock.is_some());
        assert!(table.read_entry(whole_slot).clock.is_none());
    }

    // Catches a decoded image a frame leaves out that retires at once, a clock that keeps its start once a frame places
    // the image again, and a clock that ends before 60 s.
    #[test]
    fn a_decoded_image_a_frame_leaves_out_stays_60_s_from_that_frame_and_a_placed_one_stays_past_them()
     {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let [kept, left] = [0, 1].map(build_gallery_picture);
        table.start_frame(1);
        let kept_slot = stage_whole(&mut table, kept, false);
        let left_slot = stage_whole(&mut table, left, false);
        table.finish_frame(at(0));
        for (frame, pictures, seconds) in [
            (2, &[kept][..], 10),
            (3, &[kept, left], 30),
            (4, &[kept], 40),
        ] {
            draw_served(&mut table, frame, pictures, at(seconds));
        }
        assert_eq!(table.find_wake(), Some(at(100)));
        draw_served(&mut table, 5, &[kept], at(99));
        assert!(table.retiring.is_empty());
        draw_served(&mut table, 6, &[kept], at(100));
        assert_eq!(table.retiring, [left_slot]);
        assert_eq!(
            table.find_entry(&kept.build_key(0)),
            Some((kept_slot, true))
        );
    }

    // Catches a cached image that stays past the limit, a newer clock that leaves before an older one, and placed images
    // past the limit that leave to bring the bytes under it.
    #[test]
    fn past_the_limit_the_oldest_clock_leaves_first_and_the_placed_images_stay() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, 3 * calculate_gallery_bytes());
        let [a, b, c, d, e] = [0, 1, 2, 3, 4].map(build_gallery_picture);
        table.start_frame(1);
        stage_whole(&mut table, a, false);
        stage_whole(&mut table, b, false);
        table.finish_frame(at(0));
        draw_served(&mut table, 2, &[b], at(1));
        table.start_frame(3);
        stage_whole(&mut table, c, false);
        table.finish_frame(at(2));
        table.start_frame(4);
        stage_whole(&mut table, d, false);
        table.finish_frame(at(3));
        let is_kept = |table: &ImageTable, picture: DecodedImage| {
            table.find_entry(&picture.build_key(0)).is_some()
        };
        assert_eq!(
            [a, b, c, d].map(|picture| is_kept(&table, picture)),
            [false, true, true, true]
        );
        table.start_frame(5);
        for picture in [b, c, d] {
            assert!(table.find_decoded(picture, 0).is_served);
        }
        stage_whole(&mut table, e, false);
        table.finish_frame(at(4));
        assert!([b, c, d, e].iter().all(|&picture| is_kept(&table, picture)));
        assert_eq!(table.kept_bytes, 4 * calculate_gallery_bytes());
    }

    // Catches a margin image taken past the room the placed bytes leave under the limit, a margin image with a clock, and
    // a cached image that keeps its room from a margin image.
    #[test]
    fn a_margin_image_takes_room_after_the_placed_bytes_up_to_the_limit_and_a_cached_image_gives_way()
     {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, 3 * calculate_gallery_bytes());
        let [a, b, drawn, near, far, past] = [0, 1, 2, 3, 4, 5].map(build_gallery_picture);
        table.start_frame(1);
        let cached_slots = [a, b].map(|picture| stage_whole(&mut table, picture, false));
        table.finish_frame(at(0));
        table.start_frame(2);
        table.finish_frame(at(1));
        table.start_frame(3);
        assert_eq!(table.find_decoded(drawn, 0), FoundImage::default());
        assert_eq!(table.find_margin(near, 0), Some(FoundImage::default()));
        assert_eq!(table.find_margin(far, 0), Some(FoundImage::default()));
        assert_eq!(table.find_margin(past, 0), None);
        stage_whole(&mut table, drawn, false);
        let margin_slots = [near, far].map(|picture| stage_whole(&mut table, picture, true));
        table.finish_frame(at(2));
        assert_eq!(table.retiring, cached_slots);
        for slot in margin_slots {
            assert!(table.read_entry(slot).clock.is_none());
        }
        assert_eq!(table.kept_bytes, 3 * calculate_gallery_bytes());
    }

    // Catches a View at its share of the slots whose new image waits for good while its cached images hold every slot
    // of the share, and a cached image the frame draws again that gives its slot away while its old clock still runs.
    #[test]
    fn a_view_at_its_share_frees_the_slot_of_its_oldest_cached_image_for_a_new_image() {
        let share = 2;
        let mut table = ImageTable::new(share * MAX_VIEWS as u32, 4096, MAX_KEPT_BYTES);
        let [a, b, c] = [0, 1, 2].map(build_gallery_picture);
        table.start_frame(1);
        stage_whole(&mut table, a, false);
        table.finish_frame(at(0));
        table.start_frame(2);
        let b_slot = stage_whole(&mut table, b, false);
        table.finish_frame(at(1));
        table.start_frame(3);
        table.finish_frame(at(2));
        table.start_frame(4);
        assert!(table.find_decoded(a, 0).is_served);
        let mut staging = vec![0; GALLERY_STAGING_BYTES];
        let mut levels = Some(build_levels(GALLERY_SIZE));
        let key = c.build_key(0);
        assert_eq!(
            table.stage_strips(&mut staging, key, &mut levels, false),
            None
        );
        assert!(table.has_deferred_pictures());
        assert_eq!(table.retiring, [b_slot]);
        table.finish_frame(at(3));
        table.free_retired(4, |_| {});
        table.start_frame(5);
        assert_eq!(
            table.stage_strips(&mut staging, key, &mut levels, false),
            Some(b_slot)
        );
    }

    // Catches a wake that misses the end of a clock or the free of a retired image, a wake left once neither is due, and
    // a retire whose wake keeps coming back after the GPU passed it.
    #[test]
    fn a_wake_is_set_only_for_the_end_of_the_earliest_clock_or_a_second_after_a_retire() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let picture = build_gallery_picture(0);
        assert_eq!(table.find_wake(), None);
        table.start_frame(1);
        let slot = stage_whole(&mut table, picture, false);
        table.finish_frame(at(0));
        assert_eq!(table.find_wake(), None);
        table.start_frame(2);
        table.finish_frame(at(5));
        assert_eq!(table.find_wake(), Some(at(65)));
        table.expire_clocks(at(64));
        assert!(table.retiring.is_empty());
        table.expire_clocks(at(65));
        table.arm_retire_wake(at(65));
        assert_eq!(table.retiring, [slot]);
        assert_eq!(table.find_wake(), Some(at(66)));
        table.free_retired(0, |_| {});
        table.arm_retire_wake(at(66));
        assert_eq!(table.find_wake(), Some(at(67)));
        table.free_retired(1, |_| {});
        assert_eq!(table.find_wake(), None);
    }

    // Catches a hidden window whose placed images do not get a clock and stay for good, and an image in its strips that
    // keeps its levels counted while a frame does not come to upload them.
    #[test]
    fn a_hidden_window_starts_the_clock_of_every_decoded_image_and_drops_the_levels_of_one_in_its_strips()
     {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let [complete, partial] = [0, 1].map(build_gallery_picture);
        let counted = Arc::new(());
        let mut levels = Some(build_counted_levels(GALLERY_SIZE, &counted));
        let row_bytes = usize::from(GALLERY_SIZE[0]) * RGBA_BYTES;
        table.start_frame(1);
        let complete_slot = stage_whole(&mut table, complete, false);
        let mut staging = vec![0; row_bytes];
        table.stage_strips(&mut staging, partial.build_key(0), &mut levels, false);
        table.finish_frame(at(0));
        assert_eq!(Arc::strong_count(&counted), 2);
        table.hide_images(at(10));
        assert_eq!(Arc::strong_count(&counted), 1);
        assert_eq!(table.retiring.len(), 1);
        assert_eq!(table.find_wake(), Some(at(11)));
        table.free_retired(1, |_| {});
        assert_eq!(table.find_wake(), Some(at(70)));
        table.expire_clocks(at(70));
        assert_eq!(table.retiring, [complete_slot]);
    }

    // Catches empty blocks that the driver never gets back, a block that still holds an image handed back, and a smaller
    // empty block kept in place of the largest one.
    #[test]
    fn the_empty_memory_blocks_go_back_to_the_driver_past_the_largest_one() {
        let build_block = |raw: u64, size: u64, free: Vec<Range<u64>>| MemoryBlock {
            memory: vk::Handle::from_raw(raw),
            memory_type: 0,
            size,
            free,
        };
        let mut blocks = vec![
            build_block(1, FIRST_BLOCK_BYTES, build_free_list(FIRST_BLOCK_BYTES)),
            build_block(2, MAX_BLOCK_BYTES, build_free_list(FIRST_BLOCK_BYTES)),
            build_block(3, MAX_BLOCK_BYTES, build_free_list(MAX_BLOCK_BYTES)),
            build_block(4, FIRST_BLOCK_BYTES, build_free_list(FIRST_BLOCK_BYTES)),
        ];
        let mut freed = Vec::new();
        release_empty_blocks(&mut blocks, true, |memory| {
            freed.push(vk::Handle::as_raw(memory))
        });
        assert_eq!(freed, [1, 4]);
        let kept: Vec<u64> = (blocks.iter())
            .map(|block| vk::Handle::as_raw(block.memory))
            .collect();
        assert_eq!(kept, [2, 3]);
    }

    // Catches a slot of an image without memory that stays held, a picture of it that asks for a decode before an image
    // leaves, and a new slot for its key.
    #[test]
    fn an_image_without_memory_frees_its_slot_at_once_and_its_picture_waits_for_room() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let picture = build_gallery_picture(0);
        table.start_frame(1);
        let slot = stage_whole(&mut table, picture, false);
        table.refuse(slot, &mut []);
        assert_eq!(table.free_slots, [slot]);
        assert_eq!([table.gpu_bytes, table.kept_bytes], [0, 0]);
        table.start_frame(1);
        assert!(table.find_decoded(picture, 0).waits_for_room);
        let mut staging = vec![0; GALLERY_STAGING_BYTES];
        let mut levels = Some(build_levels(GALLERY_SIZE));
        let key = picture.build_key(0);
        assert_eq!(
            table.stage_strips(&mut staging, key, &mut levels, false),
            None
        );
        table.waiting_for_room.clear();
        assert_eq!(table.find_decoded(picture, 0), FoundImage::default());
    }

    // Catches an image of a dead generation left at a level the View last drew, which nothing can draw again, and its
    // keys left among the keys that wait for room, which then grow with every picture a guest changes.
    #[test]
    fn a_dead_generation_retires_its_images_at_every_level_and_its_keys_stop_waiting_for_room() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let [dead, live, refused] = [0, 1, 2].map(build_gallery_picture);
        let stage_level = |table: &mut ImageTable, picture: DecodedImage, level: u8| {
            let mut staging = vec![0; GALLERY_STAGING_BYTES];
            let mut levels = Some(build_levels(calculate_level_size(picture.size, level)));
            let key = picture.build_key(level);
            (table.stage_strips(&mut staging, key, &mut levels, false))
                .expect("the staging holds the whole image")
        };
        table.start_frame(1);
        for (picture, level) in [(dead, 0), (dead, 2), (live, 0)] {
            stage_level(&mut table, picture, level);
        }
        for (picture, level) in [(dead, 1), (refused, 0)] {
            let slot = stage_level(&mut table, picture, level);
            table.refuse(slot, &mut []);
        }
        table.finish_frame(*START);
        let generation = DeadGeneration {
            entry: dead.entry,
            generation: dead.generation,
        };
        table.retire_dead_generations(dead.view_serial, &[generation]);
        assert_eq!(table.count_view_images(dead.view_serial), 1);
        let waiting: Vec<_> = table
            .waiting_for_room
            .iter()
            .map(|waiting| waiting.key)
            .collect();
        assert_eq!(waiting, [refused.build_key(0)]);
    }

    // Catches a failed allocation that retires a margin image whose one strip this frame stages, whose entry then leaves
    // before the copy of the frame reads it, or before the refusal of that same image takes it.
    #[test]
    fn a_failed_allocation_leaves_a_margin_image_whose_last_strip_this_frame_stages() {
        for refuses_the_margin_image in [false, true] {
            let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
            let picture = build_gallery_picture(0);
            table.start_frame(1);
            assert!(table.find_margin(picture, 0).is_some());
            let slot = stage_whole(&mut table, picture, true);
            table.retire_passed_images(u64::MAX);
            table.free_retired(u64::MAX, |_| {});
            assert!(table.entries[slot as usize].is_some());
            if refuses_the_margin_image {
                table.refuse(slot, &mut []);
                assert!(table.uploads.is_empty());
            }
        }
    }

    // Catches a refused image whose primitives keep its slot, which frees at once, so the frame draws from a slot without
    // an image, and a refusal that turns the primitives of another image into boxes.
    #[test]
    fn a_refused_image_turns_every_primitive_of_its_frame_that_names_its_slot_into_a_box() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; GALLERY_STAGING_BYTES];
        let [refused_key, kept_key] = [0, 64].map(|offset| ImageKey { offset, ..KEY });
        table.start_frame(1);
        let pixels = [u8::MAX; 8];
        let refused = table.place(&mut staging, refused_key, 1, &pixels).unwrap();
        let kept = table.place(&mut staging, kept_key, 1, &pixels).unwrap();
        let named = |slot| GpuPrimitive {
            kind_and_offset: GpuPrimitive::pack_kind_and_offset(PRIM_KIND_IMAGE, slot),
            ..GpuPrimitive::default()
        };
        let mut primitives = [named(kept), named(refused)].repeat(3);
        table.refuse(refused, &mut primitives);
        assert_eq!(primitives, [named(kept), named(IMAGE_SLOT_NONE)].repeat(3));
        let uploads: Vec<_> = table.uploads.iter().map(|upload| upload.slot).collect();
        assert_eq!(uploads, [kept]);
    }

    // Catches keys that keep waiting once their picture left the frame, so a raw picture with a new key in every frame
    // grows the list by one key a frame while memory is short.
    #[test]
    fn the_keys_that_wait_for_room_are_the_keys_the_last_frame_asked_for() {
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, MAX_KEPT_BYTES);
        let mut staging = vec![0; GALLERY_STAGING_BYTES];
        let pixels = [u8::MAX; 8];
        let key_of = |frame: u64| ImageKey {
            offset: frame as u32 * 64,
            ..KEY
        };
        let read_waiting = |table: &ImageTable| {
            (table.waiting_for_room.iter())
                .map(|waiting| waiting.key)
                .collect::<Vec<_>>()
        };
        for frame in 1..=4 {
            table.start_frame(frame);
            let slot = table
                .place(&mut staging, key_of(frame), 1, &pixels)
                .unwrap();
            table.refuse(slot, &mut []);
            table.finish_frame(*START);
            assert_eq!(read_waiting(&table), [key_of(frame)]);
        }
        table.start_frame(5);
        assert_eq!(table.place(&mut staging, key_of(4), 1, &pixels), None);
        table.finish_frame(*START);
        assert_eq!(read_waiting(&table), [key_of(4)]);
        table.start_frame(6);
        table.finish_frame(*START);
        assert!(read_waiting(&table).is_empty());
    }

    // Catches a View at its share whose margin images hold every slot, so the pictures it draws stay boxes, and a margin
    // image that the margin gets back while the drawn picture waits for its slot.
    #[test]
    fn a_drawn_picture_takes_the_slot_of_a_margin_image_when_the_share_of_its_view_is_full() {
        let mut table = ImageTable::new(8, 4096, MAX_KEPT_BYTES);
        let [first, second, drawn] = [0, 1, 2].map(build_gallery_picture);
        table.start_frame(1);
        for picture in [first, second] {
            assert!(table.find_margin(picture, 0).is_some());
            stage_whole(&mut table, picture, true);
        }
        table.finish_frame(*START);
        let mut staging = vec![0; GALLERY_STAGING_BYTES];
        let mut stage_drawn = |table: &mut ImageTable| {
            let mut levels = Some(build_levels(GALLERY_SIZE));
            table.stage_strips(&mut staging, drawn.build_key(0), &mut levels, false)
        };
        table.start_frame(2);
        assert_eq!(stage_drawn(&mut table), None);
        assert!(table.has_deferred_pictures());
        let admitted = [first, second].map(|picture| table.find_margin(picture, 0).is_some());
        assert_eq!(
            admitted.iter().filter(|&&is_admitted| is_admitted).count(),
            1
        );
        table.finish_frame(*START);
        table.free_retired(u64::MAX, |_| {});
        table.start_frame(3);
        assert!(stage_drawn(&mut table).is_some());
    }

    // Catches a placed image that leaves to bring the bytes under the limit, which a scroll through a gallery larger than
    // the limit meets on every frame with a header picture whose clock would be the oldest, and margin images that take
    // more room than the placed images leave.
    #[test]
    fn a_gallery_larger_than_the_limit_never_loses_a_placed_image() {
        let gallery = 16;
        let window = 3;
        let header = build_gallery_picture(gallery);
        let limit = 5 * calculate_gallery_bytes();
        let mut table = ImageTable::new(MAX_IMAGE_SLOTS, 4096, limit);
        let mut frame = 0;
        let tops = (0..gallery - window).chain((0..gallery - window).rev());
        for top in tops {
            frame += 1;
            table.start_frame(frame);
            let gallery_drawn = (top..top + window).map(build_gallery_picture);
            let drawn: Vec<_> = iter::once(header).chain(gallery_drawn).collect();
            for &picture in &drawn {
                if !table.find_decoded(picture, 0).is_served {
                    stage_whole(&mut table, picture, false);
                }
            }
            for picture in (top + window..gallery).map(build_gallery_picture) {
                if let Some(found) = table.find_margin(picture, 0)
                    && !found.is_served
                {
                    stage_whole(&mut table, picture, true);
                }
            }
            table.finish_frame(at(frame));
            for picture in drawn {
                assert_eq!(
                    table.find_entry(&picture.build_key(0)).map(|found| found.1),
                    Some(true)
                );
            }
            assert!(table.kept_bytes <= limit);
            table.free_retired(frame, |_| {});
        }
    }

    fn build_gallery_picture(index: u32) -> DecodedImage {
        DecodedImage {
            entry: [index * 1024, 900],
            size: GALLERY_SIZE,
            ..PICTURE
        }
    }

    fn calculate_gallery_bytes() -> u64 {
        calculate_chain_bytes(GALLERY_SIZE, 0) as u64
    }

    // Stages every row of the decoded image of `picture` in one frame, as a picture the frame draws or one in its margin
    fn stage_whole(table: &mut ImageTable, picture: DecodedImage, is_margin: bool) -> u32 {
        let mut staging = vec![0; GALLERY_STAGING_BYTES];
        let mut levels = Some(build_levels(picture.size));
        let key = picture.build_key(0);
        (table.stage_strips(&mut staging, key, &mut levels, is_margin))
            .expect("the staging holds the whole image")
    }

    fn draw_served(table: &mut ImageTable, frame: u64, pictures: &[DecodedImage], now: Instant) {
        table.start_frame(frame);
        for &picture in pictures {
            assert!(table.find_decoded(picture, 0).is_served);
        }
        table.finish_frame(now);
    }

    fn at(seconds: u64) -> Instant {
        *START + Duration::from_secs(seconds)
    }

    fn build_levels(size: [u16; 2]) -> DecodedLevels {
        DecodedLevels {
            size,
            levels: count_levels(size),
            bytes: (0..calculate_chain_bytes(size, 0))
                .map(|byte| byte as u8)
                .collect(),
            budget_guard: None,
        }
    }

    fn build_counted_levels(size: [u16; 2], counted: &Arc<()>) -> DecodedLevels {
        DecodedLevels {
            budget_guard: Some(Box::new(Arc::clone(counted))),
            ..build_levels(size)
        }
    }

    fn build_free_list(size: u64) -> Vec<Range<u64>> {
        iter::once(0..size).collect()
    }
}
