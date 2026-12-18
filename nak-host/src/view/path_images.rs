use std::collections::{HashMap, HashSet};
use std::hash::{DefaultHasher, Hasher};
use std::mem;
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::asset_index::AssetCheck;
use super::guest_net::{GuestNet, RequestLog, is_valid_request_path};
use crate::encoded_images::{
    BrokenImage, EncodedId, EncodedSource, IMAGE_CLOCK, ImageHeader, MAX_UNSEEN_ENTRIES, build_size_word, parse_header,
};
use crate::layout::{LayoutSolver, TargetError};
use crate::net::CallResult;
use nak_abi::queue::{CQE_OUTCOME_OK, CQE_OUTCOME_TRANSPORT_ERROR};
use nak_abi::wire::{
    TRANSPORT_ERR_BUSY, TRANSPORT_ERR_CONNECT_FAILED, TRANSPORT_ERR_INTEGRITY, TRANSPORT_ERR_INVALID_ARG,
    TRANSPORT_ERR_NO_NETWORK_ORIGIN, TRANSPORT_ERR_OVERSIZED, TRANSPORT_ERR_RESET_OR_TRUNCATED, TRANSPORT_ERR_TIMEOUT,
};
use nak_pack::asset_index::VerifiedAssetIndex;
use nak_pack::header_walk::{PrefixSize, parse_prefix_size};

pub(crate) const MAX_PICTURE_FETCHES: usize = 16;
pub(crate) const MAX_PICTURE_FILE_BYTES: u32 = 128 << 20;
const PATH_GENERATION: u64 = 1 << 63;
const RETRY_WAITS: [Duration; 3] = [Duration::from_secs(1), Duration::from_secs(2), Duration::from_secs(4)];
const REFUSALS: usize = 3;
const BROKEN_SLOT: (EncodedId, u32) = (EncodedId::BROKEN, 0);
const INTEGRITY_REASON: &str = "its bytes differ from the SHA-256 that the signed asset index lists";

/// Keyed by the path without its `#fragment`. It lives on the `Guest` beside its `GuestNet`, so a reload, another app
/// and a closed tab drop it and a route change keeps it.
#[rustfmt::skip]
pub(crate) struct PathImages {
    entries          : HashMap<u64, PathEntry>,
    generations      : HashMap<String, u64>,
    tickets          : HashMap<u64, u64>,
    copied_bytes     : usize,
    last_generation  : u64,
    bind             : u64,
    logged_refusals  : [bool; REFUSALS],
    dead_generations : Vec<EncodedId>,
    header_jobs      : Vec<HeaderJob>,
    broken_lines     : Vec<String>,
}

/// The order in which the file copies of a View leave for the limit, the ones the frames left out first and the ones
/// the View draws last.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum CopyTier {
    Unseen,
    OutsideKept,
    Kept,
    Drawn,
}

pub(crate) struct HeaderJob {
    pub(crate) id: EncodedId,
    pub(crate) copy_serial: u64,
    pub(crate) bytes: Arc<Vec<u8>>,
}

/// The header a decode thread read from one fetched copy of a path picture, with the serial and the hash of that copy.
pub(crate) struct CopyHeader {
    pub(crate) copy_serial: u64,
    pub(crate) bytes_hash: u64,
    pub(crate) header: Result<ImageHeader, BrokenImage>,
}

impl CopyHeader {
    pub(crate) fn read(copy_serial: u64, bytes: &[u8]) -> Self {
        Self {
            copy_serial,
            bytes_hash: hash_copy(bytes),
            header: parse_header(bytes),
        }
    }
}

impl Default for PathImages {
    fn default() -> Self {
        Self {
            entries: HashMap::new(),
            generations: HashMap::new(),
            tickets: HashMap::new(),
            copied_bytes: 0,
            last_generation: 0,
            bind: 0,
            logged_refusals: [false; REFUSALS],
            dead_generations: Vec::new(),
            header_jobs: Vec::new(),
            broken_lines: Vec::new(),
        }
    }
}

impl PathImages {
    /// Binds every path slot of the current frame, logging a DevTools row for invalid syntax or missing origin and
    /// pruning entries unseen for `IMAGE_CLOCK` or past `MAX_UNSEEN_ENTRIES`.
    pub(crate) fn bind(
        &mut self,
        solver: &mut LayoutSolver,
        net: Option<&GuestNet>,
        log: &mut RequestLog,
        now: Instant,
    ) -> bool {
        self.bind += 1;
        let has_origin = net.is_some_and(GuestNet::has_origin);
        let index = net.and_then(GuestNet::asset_index);
        let mut seen = 0;
        let has_changed = solver.bind_path_pictures(|target| match target {
            Err(refusal) => {
                self.log_refusal(refusal, log);
                BROKEN_SLOT
            }
            Ok(path) => {
                let (slot, is_new) = self.find_slot(path, has_origin, index, log);
                seen += usize::from(is_new);
                slot
            }
        });
        if seen < self.entries.len() {
            self.drop_unseen(net, now);
        }
        has_changed
    }

    /// Starts fetches for wanted path slots (nearest first, up to `MAX_PICTURE_FETCHES` in flight) and for decode
    /// requests whose file bytes are missing, cancelling any in-flight fetch outside `kept_path_slots`.
    pub(crate) fn start_fetches(
        &mut self,
        solver: &LayoutSolver,
        decode_ids: impl Iterator<Item = EncodedId>,
        net: &mut GuestNet,
        now: Instant,
    ) {
        if net.waits_for_asset_index() {
            return;
        }
        let pictures = solver.encoded_pictures();
        if !self.tickets.is_empty() {
            let kept: HashSet<u64> = (solver.kept_path_slots().iter())
                .map(|&slot| pictures[slot as usize].id.generation)
                .collect();
            let stopped: Vec<u64> = (self.tickets.iter())
                .filter(|(_, generation)| !kept.contains(generation))
                .map(|(&ticket, _)| ticket)
                .collect();
            for ticket in stopped {
                net.cancel_picture_fetch(ticket);
                self.end_fetch(ticket);
            }
        }
        for (picture, drawn) in pictures.iter().zip(solver.encoded_draws()) {
            let generation = picture.id.generation;
            let is_refreshed = (self.entries.get(&generation)).is_some_and(|entry| !entry.is_header_current);
            if *drawn == [0; 2] || !is_refreshed {
                continue;
            }
            if self.tickets.len() >= MAX_PICTURE_FETCHES {
                return;
            }
            self.start_fetch(generation, net, now);
        }
        for wanted in solver.wanted_path_slots() {
            if self.tickets.len() >= MAX_PICTURE_FETCHES {
                return;
            }
            let generation = pictures[wanted.picture as usize].id.generation;
            self.start_fetch(generation, net, now);
        }
        for id in decode_ids.filter(|&id| is_path_id(id)) {
            if self.tickets.len() >= MAX_PICTURE_FETCHES {
                return;
            }
            let is_file_gone = (self.entries.get(&id.generation)).is_some_and(|entry| entry.bytes.is_none());
            if is_file_gone {
                self.start_fetch(id.generation, net, now);
            }
        }
    }

    /// Completes an in-flight picture fetch, scheduling retries after 1 s, 2 s, and 4 s for transient transport errors
    /// (`Busy`, timeout, reset, or connect failure) and marking permanent failures broken with a DevTools row.
    pub(crate) fn finish(&mut self, ticket: u64, result: CallResult, log: &mut RequestLog, now: Instant) -> bool {
        let Some(generation) = self.end_fetch(ticket) else {
            return false;
        };
        let Some(entry) = self.entries.get_mut(&generation) else {
            return false;
        };
        if result.outcome == CQE_OUTCOME_OK {
            entry.failures = 0;
            // The network thread or the folder thread took the SHA-256 of the file as its bytes came
            let is_broken = (entry.check)
                .is_some_and(|check| check.len != result.body.len() as u64 || result.sha256 != Some(check.sha256));
            if is_broken {
                let len = result.body.len();
                self.break_generation(generation, INTEGRITY_REASON, log, None, len, TRANSPORT_ERR_INTEGRITY);
                return true;
            }
            entry.copy_serial += 1;
            let bytes = Arc::new(result.body);
            let old_len = entry.bytes.replace(Arc::clone(&bytes)).map_or(0, |old| old.len());
            self.copied_bytes = self.copied_bytes - old_len + bytes.len();
            entry.is_header_current = false;
            let mut rebinds = false;
            if entry.size_word == 0 {
                match parse_prefix_size(&bytes) {
                    PrefixSize::Size(size) => {
                        entry.size_word = build_size_word(size);
                        rebinds = true;
                    }
                    PrefixSize::Refused(broken) => {
                        let reason = BrokenImage::from(broken).to_string();
                        self.break_generation(generation, &reason, log, None, 0, 0);
                        return true;
                    }
                    PrefixSize::MoreBytes => {}
                }
            }
            self.header_jobs.push(HeaderJob {
                id: build_id(generation),
                copy_serial: entry.copy_serial,
                bytes,
            });
            return rebinds;
        }
        let is_transient = result.outcome == CQE_OUTCOME_TRANSPORT_ERROR
            && matches!(
                result.code,
                TRANSPORT_ERR_BUSY
                    | TRANSPORT_ERR_TIMEOUT
                    | TRANSPORT_ERR_RESET_OR_TRUNCATED
                    | TRANSPORT_ERR_CONNECT_FAILED
            );
        if let Some(&wait) = RETRY_WAITS.get(entry.failures).filter(|_| is_transient) {
            entry.failures += 1;
            entry.fetch = Fetch::Retry { at: now + wait };
            return false;
        }
        // An indexed picture asks for the length of its entry, so a longer file ends as an oversized answer
        let is_overrun = entry.check.is_some() && result.code == TRANSPORT_ERR_OVERSIZED;
        let code = if is_overrun {
            TRANSPORT_ERR_INTEGRITY
        } else {
            result.code
        };
        log.push_picture_failure(&entry.path, result.outcome, code, 0);
        entry.size_word = 0;
        entry.fetch = Fetch::Broken;
        true
    }

    /// Schedules a re-fetch for `path` after it changed on disk. Drawn pictures stay on screen until `accept_header`
    /// validates the new file, and other entries renew their generation immediately while keeping their size until fetched.
    pub(crate) fn refresh(&mut self, path: &str, solver: &LayoutSolver, net: &GuestNet) {
        let found =
            (self.generations.get(path)).and_then(|&generation| Some((generation, self.entries.get_mut(&generation)?)));
        let Some((generation, entry)) = found else {
            return;
        };
        let mut draws = solver.encoded_pictures().iter().zip(solver.encoded_draws());
        let is_drawn = draws.any(|(picture, drawn)| picture.id.generation == generation && *drawn != [0; 2]);
        self.copied_bytes -= entry.bytes.take().map_or(0, |bytes| bytes.len());
        entry.copy_serial += 1;
        entry.is_header_current = false;
        entry.failures = 0;
        if let Fetch::InFlight { ticket } = mem::replace(&mut entry.fetch, Fetch::Idle) {
            self.tickets.remove(&ticket);
            net.cancel_picture_fetch(ticket);
        }
        if !is_drawn {
            entry.header = None;
            entry.bytes_hash = None;
            self.renew_generation(generation);
        }
    }

    /// Reads the size of a picture from the leading bytes its fetch received so far, and returns whether its size changed.
    /// A prefix the header walk refuses stops the fetch and makes the picture broken.
    pub(crate) fn take_prefix(&mut self, ticket: u64, prefix: &[u8], net: &GuestNet, log: &mut RequestLog) -> bool {
        let Some(&generation) = self.tickets.get(&ticket) else {
            return false;
        };
        match parse_prefix_size(prefix) {
            PrefixSize::Size(size) => {
                let size_word = build_size_word(size);
                (self.entries.get_mut(&generation))
                    .is_some_and(|entry| mem::replace(&mut entry.size_word, size_word) != size_word)
            }
            PrefixSize::Refused(broken) => {
                net.cancel_picture_fetch(ticket);
                self.end_fetch(ticket);
                let reason = BrokenImage::from(broken).to_string();
                self.break_generation(generation, &reason, log, None, prefix.len(), 0);
                true
            }
            PrefixSize::MoreBytes => false,
        }
    }

    /// Applies the full-file header parsed on a decode thread (the authority for dimensions and validity), renewing the
    /// generation if a re-fetched file changed its header or its bytes. Returns `true` when the View needs a frame for a new size or for
    /// the first validated header of a held file. The header of a copy that a later fetch replaced is dropped.
    pub(crate) fn accept_header(
        &mut self,
        id: EncodedId,
        copy: CopyHeader,
        log: &mut RequestLog,
        net: Option<&GuestNet>,
    ) -> bool {
        let Some(entry) = self.entries.get_mut(&id.generation) else {
            return false;
        };
        if entry.fetch == Fetch::Broken || entry.copy_serial != copy.copy_serial {
            return false;
        }
        let header = match copy.header {
            Ok(header) => header,
            Err(broken) => {
                self.break_generation(id.generation, &broken.to_string(), log, net, 0, 0);
                return true;
            }
        };
        let is_first_of_file = !entry.is_header_current && entry.bytes.is_some();
        let is_other_file = entry.header.is_some_and(|kept| kept != header)
            || entry.bytes_hash.is_some_and(|kept| kept != copy.bytes_hash);
        entry.header = Some(header);
        entry.bytes_hash = Some(copy.bytes_hash);
        entry.is_header_current = true;
        let size_word = header.to_size_word();
        let has_changed = mem::replace(&mut entry.size_word, size_word) != size_word;
        if is_other_file {
            self.renew_generation(id.generation);
            return true;
        }
        has_changed || is_first_of_file
    }

    pub(crate) fn break_entry(
        &mut self,
        id: EncodedId,
        broken: &BrokenImage,
        log: &mut RequestLog,
        net: Option<&GuestNet>,
    ) {
        if self.entries.contains_key(&id.generation) {
            self.break_generation(id.generation, &broken.to_string(), log, net, 0, 0);
        }
    }

    /// Gives the pictures bound before the asset index arrived the size and the check of their entries. The size of the
    /// index wins over the size of the guest while the file is on the way.
    pub(crate) fn apply_asset_index(&mut self, index: &VerifiedAssetIndex) {
        for entry in self.entries.values_mut().filter(|entry| entry.fetch != Fetch::Broken) {
            entry.check = AssetCheck::find(index, &entry.path);
            if let Some(check) = entry.check
                && entry.size_word == 0
            {
                entry.size_word = build_size_word(check.size);
            }
        }
    }

    /// A copy waits for the header of its own bytes, since the header of an earlier copy skips the walk and the memory
    /// sizing of these bytes.
    pub(crate) fn find_source(&self, id: EncodedId) -> Option<EncodedSource> {
        let entry = (self.entries.get(&id.generation)).filter(|entry| entry.is_header_current)?;
        Some(EncodedSource {
            header: entry.header?,
            bytes: Arc::clone(entry.bytes.as_ref()?),
        })
    }

    pub(crate) fn holds_ticket(&self, ticket: u64) -> bool {
        self.tickets.contains_key(&ticket)
    }

    /// Forgets the fetches in flight after the `GuestNet` that sent them dropped, which ends them without a result.
    pub(crate) fn clear_tickets(&mut self) {
        for ticket in self.tickets.keys().copied().collect::<Vec<_>>() {
            self.end_fetch(ticket);
        }
    }

    pub(crate) fn has_fetch_work(&self) -> bool {
        !self.entries.is_empty()
    }

    pub(crate) fn has_fetches(&self) -> bool {
        !self.tickets.is_empty() || self.find_next_retry().is_some()
    }

    /// A retry whose wait ended goes back to waiting for `start_fetches`, so a retry that the next frame does not start
    /// leaves no deadline in the past. Returns whether one did.
    pub(crate) fn wake_due_retries(&mut self, now: Instant) -> bool {
        let mut has_woken = false;
        for entry in self.entries.values_mut() {
            if matches!(entry.fetch, Fetch::Retry { at } if at <= now) {
                entry.fetch = Fetch::Idle;
                has_woken = true;
            }
        }
        has_woken
    }

    pub(crate) fn find_next_retry(&self) -> Option<Instant> {
        (self.entries.values())
            .filter_map(|entry| match entry.fetch {
                Fetch::Retry { at } => Some(at),
                Fetch::Idle | Fetch::InFlight { .. } | Fetch::Broken => None,
            })
            .min()
    }

    /// Drops file copies until `wanted` bytes left or every copy that may leave did, and returns the bytes dropped. Unseen
    /// entries leave first (oldest first), then seen entries outside `kept_path_slots`, then the kept ones the solve did
    /// not draw, then the drawn ones, up to the tier `last`. A copy whose header is not read yet and a copy a decode asks
    /// for stay.
    pub(crate) fn drop_copies(
        &mut self,
        solver: &LayoutSolver,
        decode_ids: impl Iterator<Item = EncodedId>,
        wanted: usize,
        last: CopyTier,
    ) -> usize {
        let pictures = solver.encoded_pictures();
        let kept: HashSet<u64> = (solver.kept_path_slots().iter())
            .map(|&slot| pictures[slot as usize].id.generation)
            .collect();
        let drawn: HashSet<u64> = (pictures.iter().zip(solver.encoded_draws()))
            .filter(|(_, drawn)| **drawn != [0; 2])
            .map(|(picture, _)| picture.id.generation)
            .collect();
        let asked: HashSet<u64> = decode_ids.map(|id| id.generation).collect();
        let bind = self.bind;
        let mut droppable: Vec<(CopyTier, u64, u64)> = (self.entries.iter())
            .filter(|(generation, entry)| entry.bytes.is_some() && !is_pinned(entry, **generation, &asked))
            .map(|(&generation, entry)| {
                let tier = match (
                    entry.last_bind == bind,
                    kept.contains(&generation),
                    drawn.contains(&generation),
                ) {
                    (false, _, _) => CopyTier::Unseen,
                    (true, false, _) => CopyTier::OutsideKept,
                    (true, true, false) => CopyTier::Kept,
                    (true, true, true) => CopyTier::Drawn,
                };
                (tier, entry.last_bind, generation)
            })
            .filter(|&(tier, _, _)| tier <= last)
            .collect();
        droppable.sort_unstable();
        let mut dropped = 0;
        for (_, _, generation) in droppable {
            if dropped >= wanted {
                break;
            }
            let bytes = (self.entries.get_mut(&generation)).and_then(|entry| entry.bytes.take());
            dropped += bytes.map_or(0, |bytes| bytes.len());
        }
        self.copied_bytes -= dropped;
        dropped
    }

    /// The bytes of the copies `drop_copies` keeps, those whose header is not read yet and those a decode asks for.
    pub(crate) fn count_pinned_bytes(&self, decode_ids: impl Iterator<Item = EncodedId>) -> usize {
        let asked: HashSet<u64> = decode_ids.map(|id| id.generation).collect();
        (self.entries.iter())
            .filter(|(generation, entry)| is_pinned(entry, **generation, &asked))
            .filter_map(|(_, entry)| entry.bytes.as_ref())
            .map(|bytes| bytes.len())
            .sum()
    }

    pub(crate) fn copied_bytes(&self) -> usize {
        self.copied_bytes
    }

    /// Stops every fetch in flight, which `start_fetches` starts again while its picture is wanted or a decode asks for
    /// its file.
    pub(crate) fn stop_fetches(&mut self, net: &GuestNet) {
        for ticket in self.tickets.keys().copied().collect::<Vec<_>>() {
            net.cancel_picture_fetch(ticket);
            self.end_fetch(ticket);
        }
    }

    /// The jobs past the first `max` stay, in their order.
    pub(crate) fn take_header_jobs(&mut self, max: usize) -> Vec<HeaderJob> {
        let count = max.min(self.header_jobs.len());
        self.header_jobs.drain(..count).collect()
    }

    pub(crate) fn take_dead_generations(&mut self) -> Vec<EncodedId> {
        mem::take(&mut self.dead_generations)
    }

    pub(crate) fn take_broken_lines(&mut self) -> Vec<String> {
        mem::take(&mut self.broken_lines)
    }

    fn find_slot(
        &mut self,
        path: &str,
        has_origin: bool,
        index: Option<&VerifiedAssetIndex>,
        log: &mut RequestLog,
    ) -> ((EncodedId, u32), bool) {
        let bind = self.bind;
        // A path whose fragment fails the check takes a separate entry under its whole text, so it breaks neither the
        // file of its path nor lets its fragment through
        let key = match path.split_once('#') {
            Some((file, _)) if is_valid_request_path(path) => file,
            _ => path,
        };
        let generation = match self.generations.get(key) {
            Some(&generation) => generation,
            None => self.insert_entry(key, has_origin, index, log),
        };
        #[expect(clippy::expect_used, reason = "the generation of a path is the key of its entry")]
        let entry = self.entries.get_mut(&generation).expect("a path names its entry");
        let is_new = entry.last_bind != bind;
        entry.last_bind = bind;
        entry.unseen_since = None;
        let slot = match entry.fetch {
            Fetch::Broken => BROKEN_SLOT,
            Fetch::Idle | Fetch::InFlight { .. } | Fetch::Retry { .. } => (build_id(generation), entry.size_word),
        };
        (slot, is_new)
    }

    fn insert_entry(
        &mut self,
        key: &str,
        has_origin: bool,
        index: Option<&VerifiedAssetIndex>,
        log: &mut RequestLog,
    ) -> u64 {
        self.last_generation += 1;
        let generation = PATH_GENERATION | self.last_generation;
        let refusal = if !is_valid_request_path(key) {
            Some(TRANSPORT_ERR_INVALID_ARG)
        } else if !has_origin {
            Some(TRANSPORT_ERR_NO_NETWORK_ORIGIN)
        } else {
            None
        };
        if let Some(code) = refusal {
            log.push_picture_failure(key, CQE_OUTCOME_TRANSPORT_ERROR, code, 0);
        }
        let check = index
            .filter(|_| refusal.is_none())
            .and_then(|index| AssetCheck::find(index, key));
        let size_word = check.map_or(0, |check| build_size_word(check.size));
        self.generations.insert(key.to_owned(), generation);
        self.entries.insert(
            generation,
            PathEntry {
                path: key.to_owned(),
                size_word,
                check,
                header: None,
                bytes_hash: None,
                is_header_current: false,
                bytes: None,
                copy_serial: 0,
                fetch: if refusal.is_some() { Fetch::Broken } else { Fetch::Idle },
                failures: 0,
                last_bind: 0,
                unseen_since: None,
            },
        );
        generation
    }

    // A refusal of Pass 0 does not have a path to show, so each kind logs one row for the instance
    fn log_refusal(&mut self, refusal: TargetError, log: &mut RequestLog) {
        let logged = &mut self.logged_refusals[refusal as usize];
        if !mem::replace(logged, true) {
            let text = refusal.to_string();
            log.push_picture_failure(&text, CQE_OUTCOME_TRANSPORT_ERROR, TRANSPORT_ERR_INVALID_ARG, 0);
        }
    }

    fn start_fetch(&mut self, generation: u64, net: &mut GuestNet, now: Instant) {
        let Some(entry) = self.entries.get_mut(&generation).filter(|entry| entry.bytes.is_none()) else {
            return;
        };
        let is_due = match entry.fetch {
            Fetch::Idle => true,
            Fetch::Retry { at } => at <= now,
            Fetch::InFlight { .. } | Fetch::Broken => false,
        };
        if !is_due {
            return;
        }
        if let Some(ticket) = net.send_picture_fetch(&entry.path, entry.check, now) {
            entry.fetch = Fetch::InFlight { ticket };
            self.tickets.insert(ticket, generation);
        }
    }

    fn end_fetch(&mut self, ticket: u64) -> Option<u64> {
        let generation = self.tickets.remove(&ticket)?;
        if let Some(entry) = self.entries.get_mut(&generation)
            && entry.fetch == (Fetch::InFlight { ticket })
        {
            entry.fetch = Fetch::Idle;
        }
        Some(generation)
    }

    // A `code` of 0 logs the fetch as done, since its bytes arrived and the Host cannot read them
    fn break_generation(
        &mut self,
        generation: u64,
        reason: &str,
        log: &mut RequestLog,
        net: Option<&GuestNet>,
        read_len: usize,
        code: u32,
    ) {
        let Some(entry) = self.entries.get_mut(&generation) else {
            return;
        };
        (self.broken_lines).push(format!("the picture of {} is broken, {reason}", entry.path));
        let bytes = entry.bytes.take().map_or(0, |bytes| bytes.len());
        self.copied_bytes -= bytes;
        let outcome = if code == 0 {
            CQE_OUTCOME_OK
        } else {
            CQE_OUTCOME_TRANSPORT_ERROR
        };
        log.push_picture_failure(&entry.path, outcome, code, bytes.max(read_len) as u64);
        if let Fetch::InFlight { ticket } = entry.fetch {
            self.tickets.remove(&ticket);
            if let Some(net) = net {
                net.cancel_picture_fetch(ticket);
            }
        }
        entry.header = None;
        entry.is_header_current = false;
        entry.size_word = 0;
        entry.fetch = Fetch::Broken;
    }

    // A file fetched again whose header changed keeps its path under a new generation, so the decoded levels and the GPU
    // image of the old file do not serve it
    fn renew_generation(&mut self, generation: u64) {
        let Some(entry) = self.entries.remove(&generation) else {
            return;
        };
        self.dead_generations.push(build_id(generation));
        self.last_generation += 1;
        let renewed = PATH_GENERATION | self.last_generation;
        self.generations.insert(entry.path.clone(), renewed);
        if let Fetch::InFlight { ticket } = entry.fetch {
            self.tickets.insert(ticket, renewed);
        }
        self.entries.insert(renewed, entry);
    }

    #[cold]
    #[inline(never)]
    fn drop_unseen(&mut self, net: Option<&GuestNet>, now: Instant) {
        let bind = self.bind;
        let mut unseen: Vec<(u64, u64)> = Vec::new();
        for (&generation, entry) in &mut self.entries {
            if entry.last_bind == bind {
                continue;
            }
            let since = *entry.unseen_since.get_or_insert(now);
            if now.duration_since(since) >= IMAGE_CLOCK {
                unseen.push((0, generation));
            } else {
                unseen.push((entry.last_bind, generation));
            }
        }
        unseen.sort_unstable();
        let expired = unseen.iter().take_while(|(last_bind, _)| *last_bind == 0).count();
        let dropped = expired.max(unseen.len().saturating_sub(MAX_UNSEEN_ENTRIES));
        for &(_, generation) in &unseen[..dropped] {
            self.remove_entry(generation, net);
        }
    }

    fn remove_entry(&mut self, generation: u64, net: Option<&GuestNet>) {
        let Some(entry) = self.entries.remove(&generation) else {
            return;
        };
        self.generations.remove(&entry.path);
        self.copied_bytes -= entry.bytes.map_or(0, |bytes| bytes.len());
        if let Fetch::InFlight { ticket } = entry.fetch {
            self.tickets.remove(&ticket);
            if let Some(net) = net {
                net.cancel_picture_fetch(ticket);
            }
        }
        self.dead_generations.push(build_id(generation));
    }
}

#[rustfmt::skip]
struct PathEntry {
    path              : String,
    size_word         : u32,
    /// The length and the SHA-256 of the file from the asset index, which every copy of the file passes.
    check             : Option<AssetCheck>,
    header            : Option<ImageHeader>,
    bytes_hash        : Option<u64>,
    is_header_current : bool,
    bytes             : Option<Arc<Vec<u8>>>,
    copy_serial       : u64,
    fetch             : Fetch,
    failures          : usize,
    last_bind         : u64,
    unseen_since      : Option<Instant>,
}

#[derive(Copy, Clone, Debug, PartialEq, Eq)]
enum Fetch {
    Idle,
    InFlight { ticket: u64 },
    Retry { at: Instant },
    Broken,
}

/// Whether `id` names a picture by path, whose generation sets the bit that `EncodedImages` does not reach.
pub(crate) fn is_path_id(id: EncodedId) -> bool {
    id.generation & PATH_GENERATION != 0
}

// A copy stays while its header is not read yet, since the header job holds its bytes, and while a decode asks for it
fn is_pinned(entry: &PathEntry, generation: u64, asked: &HashSet<u64>) -> bool {
    !entry.is_header_current || asked.contains(&generation)
}

fn build_id(generation: u64) -> EncodedId {
    EncodedId {
        entry: [0; 2],
        generation,
    }
}

fn hash_copy(bytes: &[u8]) -> u64 {
    let mut hasher = DefaultHasher::new();
    hasher.write(bytes);
    hasher.finish()
}

#[cfg(test)]
mod tests;
