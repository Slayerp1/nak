#![forbid(unsafe_code)]

use std::collections::{HashMap, VecDeque};
use std::mem;
use std::num::NonZero;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard};
use std::thread;

use crate::crash_report::ignore_poison;
use crate::encoded_images::{BrokenImage, DecodedLevels, EncodedId, EncodedSource, decode_levels};
use crate::net::WakeProxy;
use crate::os::startup::lower_thread_priority;
use crate::view::image_decodes::DecodeRequest;
use crate::view::path_images::CopyHeader;

const MAX_DECODE_THREADS: usize = 8;
const DECODE_BUDGET_BYTES: u64 = 384 << 20;
const MAX_WAITING_ENCODED_BYTES: usize = 64 << 20;
const MIN_WAITING_JOBS: usize = 2;
const MAX_WAITING_HEADERS: usize = 2 * MAX_DECODE_THREADS;

#[rustfmt::skip]
pub struct DecodeThreads {
    shared       : Arc<SharedQueue>,
    reply_sender : Sender<DecodeReply>,
    replies      : Receiver<DecodeReply>,
    wake         : WakeProxy,
    spawned      : usize,
    next_ticket  : u64,
    has_waiting  : bool,
}

impl DecodeThreads {
    pub fn new(wake: WakeProxy) -> Self {
        let (reply_sender, replies) = mpsc::channel();
        Self {
            shared: Arc::new(SharedQueue {
                queue: Mutex::new(DecodeQueue {
                    cap: calculate_job_cap(thread::available_parallelism().map_or(1, NonZero::get)),
                    view_budget: DECODE_BUDGET_BYTES,
                    ..DecodeQueue::default()
                }),
                changed: Condvar::new(),
            }),
            reply_sender,
            replies,
            wake,
            spawned: 0,
            next_ticket: 0,
            has_waiting: false,
        }
    }

    /// Replaces the waiting decodes with `requests`, in their order, and runs up to half the threads of the machine, from 1
    /// to 8. Each of `shown_views` waits with up to twice the cap of jobs and an equal share of the bytes and the budget. A
    /// waiting decode still asked for keeps its bytes, a running one at that level or above skips it, new ones ask `find_source`.
    pub fn hand_requests(
        &mut self,
        shown_views: usize,
        requests: impl IntoIterator<Item = (u64, DecodeRequest)>,
        mut find_source: impl FnMut(u64, &DecodeRequest) -> Option<EncodedSource>,
    ) {
        let mut requests = requests.into_iter().peekable();
        if requests.peek().is_none() && !self.has_waiting {
            return;
        }
        let shown_views = shown_views.max(1);
        let (mut waiting, running, cap) = {
            let mut queue = lock_queue(&self.shared.queue);
            queue.view_budget = DECODE_BUDGET_BYTES / shown_views as u64;
            let running: Vec<_> = queue.running.iter().map(|job| job.id).collect();
            (mem::take(&mut queue.waiting), running, queue.cap)
        };
        let max_encoded_bytes = MAX_WAITING_ENCODED_BYTES / shown_views;
        let mut handed = VecDeque::new();
        let mut views: Vec<ViewWaiting> = Vec::new();
        let mut full_views = 0;
        for (view_serial, request) in requests {
            let index = (views.iter().position(|view| view.view_serial == view_serial)).unwrap_or_else(|| {
                views.push(ViewWaiting {
                    view_serial,
                    ..ViewWaiting::default()
                });
                views.len() - 1
            });
            if views[index].is_full(cap, max_encoded_bytes) {
                continue;
            }
            let id = JobId::from_request(view_serial, &request);
            if running.iter().any(|running| running.covers(&id)) {
                continue;
            }
            let found = waiting.iter().position(|job| job.id.is_same_picture(&id));
            let job = match found.and_then(|index| waiting.remove(index)) {
                Some(mut job) => {
                    job.id.level = request.level;
                    job
                }
                None => {
                    let Some(source) = find_source(view_serial, &request) else {
                        continue;
                    };
                    self.next_ticket += 1;
                    DecodeJob {
                        ticket: self.next_ticket,
                        id,
                        source,
                    }
                }
            };
            let view = &mut views[index];
            view.jobs += 1;
            view.encoded_bytes += job.source.bytes.len();
            handed.push_back(job);
            if view.is_full(cap, max_encoded_bytes) {
                full_views += 1;
                if full_views == shown_views {
                    break;
                }
            }
        }
        self.has_waiting = !handed.is_empty();
        let wanted_threads = cap.min(running.len() + handed.len());
        let mut queue = lock_queue(&self.shared.queue);
        queue.waiting = handed;
        notify_if_admits(&self.shared, &queue);
        drop(queue);
        while self.spawned < wanted_threads {
            if !self.spawn_thread() {
                break;
            }
        }
    }

    pub fn has_waiting(&self) -> bool {
        self.has_waiting
    }

    /// Drops queued header jobs for Views where `is_open` returns `false` and returns how many more headers fit in the
    /// queue.
    pub fn drop_closed_headers(&mut self, is_open: impl Fn(u64) -> bool) -> usize {
        let mut queue = lock_queue(&self.shared.queue);
        queue.headers.retain(|header| is_open(header.view_serial));
        MAX_WAITING_HEADERS.saturating_sub(queue.headers.len())
    }

    /// Queues a header parse ahead of pixel decodes (outside the decode memory budget) and spawns workers up to the cap
    /// when all existing workers are busy.
    pub fn hand_header(&mut self, view_serial: u64, id: EncodedId, copy_serial: u64, bytes: Arc<Vec<u8>>) {
        let mut queue = lock_queue(&self.shared.queue);
        queue.headers.push_back(HeaderJob {
            view_serial,
            id,
            copy_serial,
            bytes,
        });
        let busy_threads = queue.running.len() + queue.parsing;
        let wanted_threads = queue.cap.min(busy_threads + queue.headers.len());
        notify_if_admits(&self.shared, &queue);
        drop(queue);
        while self.spawned < wanted_threads {
            if !self.spawn_thread() {
                break;
            }
        }
    }

    pub fn try_receive_reply(&mut self) -> Option<DecodeReply> {
        self.replies.try_recv().ok()
    }

    /// The jobs handed to the threads with the bytes `find_source` gave.
    #[cfg(test)]
    pub fn count_handed_jobs(&self) -> u64 {
        self.next_ticket
    }

    #[cfg(test)]
    pub fn count_waiting_headers(&self) -> usize {
        lock_queue(&self.shared.queue).headers.len()
    }

    /// Counts the cap of threads as started without starting them, so the headers handed after stay waiting.
    #[cfg(test)]
    pub fn hold_headers(&mut self) {
        self.spawned = lock_queue(&self.shared.queue).cap;
    }
    fn spawn_thread(&mut self) -> bool {
        let shared = Arc::clone(&self.shared);
        let replies = self.reply_sender.clone();
        let wake = Arc::clone(&self.wake);
        if thread::Builder::new()
            .name("nak-decode".to_owned())
            .spawn(move || run_decoder(&shared, &replies, &wake))
            .is_err()
        {
            return false;
        }
        self.spawned += 1;
        true
    }
}

impl Drop for DecodeThreads {
    fn drop(&mut self) {
        lock_queue(&self.shared.queue).is_closed = true;
        self.shared.changed.notify_all();
    }
}

pub struct DecodeReply {
    pub view_serial: u64,
    pub id: EncodedId,
    pub result: DecodeResult,
}

pub enum DecodeResult {
    Levels(Result<DecodedLevels, BrokenImage>),
    Header(CopyHeader),
}

/// The requests of the pictures every View draws, one of each View in turn from `first`, and after them, in the same
/// order, the requests of the pictures in their decode margin. A request is read only once the one before it was taken.
pub fn order_decode_requests<'a>(
    drawn: &'a [(u64, &'a [DecodeRequest])],
    margin: &'a [(u64, &'a [DecodeRequest])],
    first: usize,
) -> impl Iterator<Item = (u64, DecodeRequest)> + 'a {
    interleave_requests(drawn, first).chain(interleave_requests(margin, first))
}

struct SharedQueue {
    queue: Mutex<DecodeQueue>,
    changed: Condvar,
}

#[rustfmt::skip]
#[derive(Default)]
struct DecodeQueue {
    headers       : VecDeque<HeaderJob>,
    waiting       : VecDeque<DecodeJob>,
    running       : Vec<RunningJob>,
    parsing       : usize,
    counted_bytes : HashMap<u64, u64>,
    view_budget   : u64,
    cap           : usize,
    is_closed     : bool,
}

impl DecodeQueue {
    fn can_admit(&self) -> bool {
        !self.headers.is_empty() || self.find_admitted().is_some()
    }

    fn admit(&mut self) -> Option<DecodeJob> {
        let index = self.find_admitted()?;
        let job = self.waiting.remove(index)?;
        let bytes = job.source.header.calculate_decoded_bytes();
        *self.counted_bytes.entry(job.id.view_serial).or_default() += bytes;
        self.running.push(RunningJob {
            ticket: job.ticket,
            id: job.id,
            bytes,
        });
        Some(job)
    }

    fn finish(&mut self, ticket: u64, kept_bytes: u64) {
        if let Some(index) = self.running.iter().position(|job| job.ticket == ticket) {
            let job = self.running.swap_remove(index);
            self.count_bytes(job.id.view_serial, kept_bytes, job.bytes);
        }
    }

    // Only the first waiting job of each View is looked at, so a large picture is not passed by the small ones of its View
    // behind it, and a View whose levels fill its budget does not hold back the others. A job runs by itself in its View
    // once the decoded levels of that View count 0, and by itself in every View once the levels of all of them count 0,
    // so decodes do not run ahead of the uploads one at a time. The first job that fits its View but passes
    // `DECODE_BUDGET_BYTES` holds back every job behind it, so the decodes of the other Views do not keep it waiting for good
    fn find_admitted(&self) -> Option<usize> {
        if self.running.len() >= self.cap {
            return None;
        }
        let total: u64 = self.counted_bytes.values().sum();
        for (index, job) in self.waiting.iter().enumerate() {
            let view_serial = job.id.view_serial;
            if (self.waiting.iter().take(index)).any(|earlier| earlier.id.view_serial == view_serial) {
                continue;
            }
            let bytes = job.source.header.calculate_decoded_bytes();
            let counted = self.counted_bytes.get(&view_serial).copied().unwrap_or_default();
            if counted != 0 && counted + bytes > self.view_budget {
                continue;
            }
            return (total == 0 || total + bytes <= DECODE_BUDGET_BYTES).then_some(index);
        }
        None
    }

    fn count_bytes(&mut self, view_serial: u64, added: u64, removed: u64) {
        let counted = self.counted_bytes.entry(view_serial).or_default();
        *counted = *counted + added - removed;
        if *counted == 0 {
            self.counted_bytes.remove(&view_serial);
        }
    }
}

struct DecodeJob {
    ticket: u64,
    id: JobId,
    source: EncodedSource,
}

struct HeaderJob {
    view_serial: u64,
    id: EncodedId,
    copy_serial: u64,
    bytes: Arc<Vec<u8>>,
}

enum DecoderWork {
    Header(HeaderJob),
    Decode(DecodeJob),
}

struct RunningJob {
    ticket: u64,
    id: JobId,
    bytes: u64,
}

#[derive(Default)]
struct ViewWaiting {
    view_serial: u64,
    jobs: usize,
    encoded_bytes: usize,
}

impl ViewWaiting {
    fn is_full(&self, cap: usize, max_encoded_bytes: usize) -> bool {
        self.jobs >= 2 * cap || (self.jobs >= MIN_WAITING_JOBS && self.encoded_bytes >= max_encoded_bytes)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JobId {
    view_serial: u64,
    id: EncodedId,
    level: u8,
}

impl JobId {
    fn from_request(view_serial: u64, request: &DecodeRequest) -> Self {
        Self {
            view_serial,
            id: request.id,
            level: request.level,
        }
    }

    fn is_same_picture(&self, other: &Self) -> bool {
        self.view_serial == other.view_serial && self.id == other.id
    }

    fn covers(&self, asked: &Self) -> bool {
        self.is_same_picture(asked) && self.level <= asked.level
    }
}

// The count of the running decodes goes down in the drop, which runs after a panic too
struct RunningGuard<'a> {
    shared: &'a SharedQueue,
    ticket: u64,
    kept_bytes: u64,
}

impl Drop for RunningGuard<'_> {
    fn drop(&mut self) {
        let mut queue = lock_queue(&self.shared.queue);
        queue.finish(self.ticket, self.kept_bytes);
        notify_if_admits(self.shared, &queue);
    }
}

struct CountedLevels {
    shared: Arc<SharedQueue>,
    view_serial: u64,
    bytes: u64,
}

impl Drop for CountedLevels {
    fn drop(&mut self) {
        let mut queue = lock_queue(&self.shared.queue);
        queue.count_bytes(self.view_serial, 0, self.bytes);
        notify_if_admits(&self.shared, &queue);
    }
}

fn interleave_requests<'a>(
    views: &'a [(u64, &'a [DecodeRequest])],
    first: usize,
) -> impl Iterator<Item = (u64, DecodeRequest)> + 'a {
    let count = views.len();
    let turns = (views.iter()).map(|(_, requests)| requests.len()).max();
    (0..turns.unwrap_or_default()).flat_map(move |turn| {
        (0..count).filter_map(move |step| {
            let (view_serial, requests) = views[(first + step) % count];
            requests.get(turn).map(|&request| (view_serial, request))
        })
    })
}

// A thread wakes only for a head it may admit, so a change that leaves the head waiting wakes nothing
fn notify_if_admits(shared: &SharedQueue, queue: &DecodeQueue) {
    if queue.can_admit() {
        shared.changed.notify_all();
    }
}

fn run_decoder(shared: &Arc<SharedQueue>, replies: &Sender<DecodeReply>, wake: &WakeProxy) {
    lower_thread_priority();
    loop {
        let job = {
            let queue = lock_queue(&shared.queue);
            let mut queue =
                ignore_poison((shared.changed).wait_while(queue, |queue| !queue.is_closed && !queue.can_admit()));
            if queue.is_closed {
                return;
            }
            match queue.headers.pop_front() {
                Some(header) => {
                    queue.parsing += 1;
                    Some(DecoderWork::Header(header))
                }
                None => queue.admit().map(DecoderWork::Decode),
            }
        };
        let reply = match job {
            None => continue,
            Some(DecoderWork::Header(header)) => {
                let result = DecodeResult::Header(CopyHeader::read(header.copy_serial, &header.bytes));
                lock_queue(&shared.queue).parsing -= 1;
                DecodeReply {
                    view_serial: header.view_serial,
                    id: header.id,
                    result,
                }
            }
            Some(DecoderWork::Decode(job)) => DecodeReply {
                view_serial: job.id.view_serial,
                id: job.id.id,
                result: DecodeResult::Levels(decode_counted(shared, &job)),
            },
        };
        if replies.send(reply).is_err() {
            return;
        }
        if let Some(proxy) = &*ignore_poison(wake.lock()) {
            let _ = proxy.send_event(());
        }
    }
}

fn decode_counted(shared: &Arc<SharedQueue>, job: &DecodeJob) -> Result<DecodedLevels, BrokenImage> {
    let mut running = RunningGuard {
        shared,
        ticket: job.ticket,
        kept_bytes: 0,
    };
    let mut decoded = decode_levels(&job.source.bytes, job.source.header, job.id.level);
    if let Ok(levels) = &mut decoded {
        running.kept_bytes = levels.bytes.len() as u64;
        levels.budget_guard = Some(Box::new(CountedLevels {
            shared: Arc::clone(shared),
            view_serial: job.id.view_serial,
            bytes: running.kept_bytes,
        }));
    }
    decoded
}

fn calculate_job_cap(parallelism: usize) -> usize {
    (parallelism / 2).clamp(1, MAX_DECODE_THREADS)
}

fn lock_queue(queue: &Mutex<DecodeQueue>) -> MutexGuard<'_, DecodeQueue> {
    ignore_poison(queue.lock())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::encoded_images::parse_header;
    use crate::encoded_images::tests::{PNG, with_png_size};

    const REQUEST: DecodeRequest = DecodeRequest {
        id: EncodedId {
            entry: [64, 87],
            generation: 1,
        },
        level: 0,
    };
    const REPLY_WAIT: Duration = Duration::from_secs(60);
    const HUGE_SIDE: u32 = 10_000;
    const LARGE_SIDE: u32 = 8192;
    const LARGE_ENCODED_BYTES: u32 = 24 << 20;

    // Catches a cap that follows anything but the threads of the machine, one past MAX_DECODE_THREADS, and a machine of
    // one thread left without a decode thread.
    #[test]
    fn the_cap_is_half_the_threads_between_one_and_eight() {
        let caps = [1, 2, 4, 8, 16, 32].map(calculate_job_cap);
        assert_eq!(caps, [1, 1, 2, 4, 8, 8]);
    }

    // Catches a large head that waits for good once its bytes pass the budget with nothing counted, a job admitted past
    // the budget or the cap beside a running one, a small job that passes the large head of its View, a picture of 8192
    // by 8192, whose decode of a smaller level holds 427 MiB, admitted beside a small one, and a View full at its share
    // that holds back another View.
    #[test]
    fn only_the_first_job_of_each_view_is_admitted_past_its_budget_with_nothing_counted_and_under_it_beside_others() {
        let mut queue = DecodeQueue {
            cap: 2,
            view_budget: DECODE_BUDGET_BYTES,
            ..DecodeQueue::default()
        };
        queue.waiting = [build_job(1, HUGE_SIDE), build_job(2, 6)].into();
        assert!(queue.can_admit());
        queue.admit();
        assert!(!queue.can_admit());
        queue.finish(1, 0);
        assert!(queue.can_admit());
        queue.admit();
        queue.waiting = [build_job(3, HUGE_SIDE), build_job(4, 6)].into();
        assert!(!queue.can_admit());
        queue.waiting = [build_job(5, 6), build_job(6, 6)].into();
        assert!(queue.can_admit());
        queue.admit();
        assert!(!queue.can_admit());
        assert_eq!(queue.running.len(), queue.cap);
        queue.finish(2, 0);
        queue.waiting = [build_job(7, LARGE_SIDE)].into();
        assert!(!queue.can_admit());
        queue.finish(5, 0);
        assert!(queue.can_admit());
        queue.view_budget = DECODE_BUDGET_BYTES / 2;
        queue.counted_bytes.insert(1, DECODE_BUDGET_BYTES / 2);
        queue.waiting = [build_job(8, 6), build_view_job(9, 2, 6)].into();
        assert_eq!(queue.admit().map(|job| job.ticket), Some(9));
    }

    // Catches four Views that each start a picture past the budget of all of them at once, and a picture past that budget
    // that the small decodes of the other Views keep waiting for good, which they do when it holds back none of them.
    #[test]
    fn a_job_past_the_budget_of_every_view_runs_alone_and_holds_back_the_jobs_behind_it() {
        let mut queue = DecodeQueue {
            cap: 4,
            view_budget: DECODE_BUDGET_BYTES / 4,
            ..DecodeQueue::default()
        };
        queue.waiting = (1..=4).map(|view| build_view_job(view, view, HUGE_SIDE)).collect();
        assert_eq!(queue.admit().map(|job| job.ticket), Some(1));
        assert!(!queue.can_admit());
        let small_levels = build_job(0, 6).source.header.calculate_decoded_bytes();
        queue.finish(1, small_levels);
        queue.waiting = [build_view_job(2, 2, HUGE_SIDE), build_view_job(5, 5, 6)].into();
        assert!(!queue.can_admit());
        queue.count_bytes(1, 0, small_levels);
        assert_eq!(queue.admit().map(|job| job.ticket), Some(2));
    }

    // Catches bytes that leave the count when the decode returns while its levels live, a head that runs by itself once
    // a decode does not run while levels are still counted, levels that stay counted once they drop, and a failed
    // decode that leaves bytes counted.
    #[test]
    fn a_decode_keeps_the_bytes_of_its_levels_counted_until_they_drop_and_none_after_a_failure() {
        let threads = open_threads(2);
        let shared = &threads.shared;
        let broken_bytes = PNG[..PNG.len() / 2].to_vec();
        lock_queue(&shared.queue).waiting = [build_png_job(1, PNG.to_vec()), build_png_job(2, broken_bytes)].into();
        let decoded = lock_queue(&shared.queue).admit().unwrap();
        let levels = decode_counted(shared, &decoded).unwrap();
        {
            let mut queue = lock_queue(&shared.queue);
            assert_eq!(queue.counted_bytes[&1], levels.bytes.len() as u64);
            assert!(queue.running.is_empty());
            queue.waiting.push_front(build_job(3, HUGE_SIDE));
            assert!(!queue.can_admit());
        }
        drop(levels);
        let broken = {
            let mut queue = lock_queue(&shared.queue);
            assert!(queue.counted_bytes.is_empty() && queue.can_admit());
            queue.waiting.pop_front();
            queue.admit().unwrap()
        };
        assert!(decode_counted(shared, &broken).is_err());
        let queue = lock_queue(&shared.queue);
        assert!(queue.counted_bytes.is_empty() && queue.running.is_empty());
    }

    // Catches a drop of counted levels that does not wake a thread or leaves their bytes counted, a thread that does
    // not answer or answers for another picture, a level other than the one asked, and levels whose bytes leave the
    // count before the reply drops. The levels counted by hand spend the whole budget.
    #[test]
    fn a_thread_starts_the_head_once_the_counted_levels_drop_and_answers_the_level_asked() {
        let mut threads = open_threads(2);
        let counted = count_by_hand(&threads, 5, DECODE_BUDGET_BYTES);
        let request = DecodeRequest {
            id: EncodedId {
                entry: [0, PNG.len() as u32],
                generation: 7,
            },
            level: 1,
        };
        threads.hand_requests(1, [(5, request)], |_, _| {
            Some(EncodedSource {
                header: parse_header(PNG).unwrap(),
                bytes: Arc::new(PNG.to_vec()),
            })
        });
        {
            let queue = lock_queue(&threads.shared.queue);
            assert!(queue.waiting.len() == 1 && !queue.can_admit());
        }
        drop(counted);
        let reply = threads.replies.recv_timeout(REPLY_WAIT).unwrap();
        assert_eq!(reply.view_serial, 5);
        assert_eq!(reply.id, request.id);
        let DecodeResult::Levels(levels) = reply.result else {
            panic!("a decode answers with levels");
        };
        let levels = levels.unwrap();
        assert_eq!(levels.size, [3, 2]);
        let read_counted = || {
            let queue = lock_queue(&threads.shared.queue);
            queue.counted_bytes.get(&5).copied().unwrap_or_default()
        };
        assert_eq!(read_counted(), levels.bytes.len() as u64);
        drop(levels);
        assert_eq!(read_counted(), 0);
    }

    // Catches a set ordered View by View, one that starts at the first View, and a View without a request that takes a
    // turn from the next.
    #[test]
    fn the_waiting_set_takes_one_picture_of_each_view_in_turn_from_the_active_view() {
        let request = |offset| build_request([offset, 10]);
        let first = [request(1), request(2), request(3)];
        let active = [request(4)];
        let last = [request(5), request(6)];
        let views: [(u64, &[DecodeRequest]); 4] = [(1, &first), (2, &active), (3, &[]), (4, &last)];
        let offsets: Vec<_> = (interleave_requests(&views, 1))
            .map(|(_, request)| request.id.entry[0])
            .collect();
        assert_eq!(offsets, [4, 5, 1, 6, 2, 3]);
    }

    // Catches a margin picture of one View that waits before a drawn picture of another View, which a decode of a picture
    // nobody sees yet holds back.
    #[test]
    fn the_margin_pictures_of_every_view_wait_after_the_drawn_pictures_of_every_view() {
        let request = |offset| build_request([offset, 10]);
        let drawn = [[request(1)], [request(2)]];
        let margin = [[request(3)], [request(4)]];
        let drawn: [(u64, &[DecodeRequest]); 2] = [(1, &drawn[0]), (2, &drawn[1])];
        let margin: [(u64, &[DecodeRequest]); 2] = [(1, &margin[0]), (2, &margin[1])];
        let offsets: Vec<_> = (order_decode_requests(&drawn, &margin, 1))
            .map(|(_, request)| request.id.entry[0])
            .collect();
        assert_eq!(offsets, [2, 1, 4, 3]);
    }

    // Catches a waiting job the frame dropped that stays, a kept job that copies its bytes again, a request a running
    // decode at that level or a larger one answers that queues a second decode, a request for a larger level that is
    // skipped, a View past twice the cap or past two pictures and its share of 64 MiB, a full View that keeps another out,
    // and threads started past the cap or without a job for them. A running job held back by hand and bytes counted by
    // hand spend the budgets of both Views, so a thread does not admit a job while the test reads the queue.
    #[test]
    fn a_frame_replaces_the_waiting_set_keeps_the_bytes_of_a_kept_job_and_skips_a_running_one() {
        let mut threads = open_threads(4);
        let request = |offset, len| build_request([offset, len]);
        let running = DecodeRequest {
            level: 1,
            ..request(1, 10)
        };
        {
            let mut queue = lock_queue(&threads.shared.queue);
            queue.counted_bytes.insert(1, DECODE_BUDGET_BYTES);
            queue.counted_bytes.insert(2, DECODE_BUDGET_BYTES);
            queue.running.push(RunningJob {
                ticket: 0,
                id: JobId::from_request(1, &running),
                bytes: DECODE_BUDGET_BYTES,
            });
        }
        let mut copies = Vec::new();
        let mut find_source = |_, request: &DecodeRequest| {
            copies.push(request.id.entry[0]);
            Some(EncodedSource {
                header: parse_header(PNG).unwrap(),
                bytes: Arc::new(vec![0; request.id.entry[1] as usize]),
            })
        };
        let read_waiting = |threads: &DecodeThreads| -> Vec<u32> {
            let queue = lock_queue(&threads.shared.queue);
            queue.waiting.iter().map(|job| job.id.id.entry[0]).collect()
        };
        let [kept, dropped, added] = [2, 3, 4].map(|offset| request(offset, 10));
        threads.hand_requests(1, [kept, dropped].map(|request| (1, request)), &mut find_source);
        assert_eq!(read_waiting(&threads), [2, 3]);
        assert_eq!(threads.spawned, 3);
        let smaller = DecodeRequest { level: 2, ..running };
        let larger = DecodeRequest { level: 0, ..running };
        let asked = [kept, running, smaller, larger, added].map(|request| (1, request));
        threads.hand_requests(1, asked, &mut find_source);
        assert_eq!(read_waiting(&threads), [2, 1, 4]);
        let many = (10..20).map(|offset| (1, request(offset, 10)));
        threads.hand_requests(1, many, &mut find_source);
        assert_eq!(read_waiting(&threads), Vec::from_iter(10..18));
        let large = (30..34).map(|offset| (1, request(offset, LARGE_ENCODED_BYTES)));
        threads.hand_requests(1, large, &mut find_source);
        assert_eq!(read_waiting(&threads), [30, 31, 32]);
        let crowded = (40..50).map(|offset| (1, request(offset, 10)));
        let other_view = (50..52).map(|offset| (2, request(offset, 10)));
        threads.hand_requests(2, crowded.chain(other_view), &mut find_source);
        assert_eq!(read_waiting(&threads), Vec::from_iter((40..48).chain(50..52)));
        let mut expected = vec![2, 3, 1, 4];
        expected.extend((10..18).chain(30..33).chain(40..48).chain(50..52));
        assert_eq!(copies, expected);
        assert_eq!(threads.spawned, 4);
    }

    // Catches a header that waits behind the decode of the only started thread while the cap has room for another, and a
    // header that starts a thread past the cap. The decodes are held back by hand, the first one with a thread counted
    // for it.
    #[test]
    fn a_header_starts_a_thread_while_the_started_ones_run_decodes_up_to_the_cap() {
        let mut threads = open_threads(2);
        let running = |ticket| RunningJob {
            ticket,
            id: JobId::from_request(1, &REQUEST),
            bytes: 0,
        };
        lock_queue(&threads.shared.queue).running.push(running(1));
        threads.spawned = 1;
        threads.hand_header(5, REQUEST.id, 0, Arc::new(PNG.to_vec()));
        assert_eq!(threads.spawned, 2);
        let reply = threads.replies.recv_timeout(REPLY_WAIT).unwrap();
        assert_eq!(reply.view_serial, 5);
        let DecodeResult::Header(header) = reply.result else {
            panic!("a header job answers with a header");
        };
        assert_eq!(header.header.unwrap(), parse_header(PNG).unwrap());
        lock_queue(&threads.shared.queue).running.push(running(2));
        threads.hand_header(5, REQUEST.id, 0, Arc::new(PNG.to_vec()));
        assert_eq!(threads.spawned, 2);
    }

    // Catches a waiting header of a closed View that keeps the body of its file until a thread parses it for nobody.
    #[test]
    fn the_waiting_headers_of_closed_views_leave_the_queue() {
        let mut threads = open_threads(2);
        threads.hold_headers();
        for view_serial in [1, 2, 1] {
            threads.hand_header(view_serial, REQUEST.id, 0, Arc::default());
        }
        let room = threads.drop_closed_headers(|view_serial| view_serial == 2);
        assert_eq!(room, MAX_WAITING_HEADERS - 1);
        let queue = lock_queue(&threads.shared.queue);
        let serials: Vec<u64> = queue.headers.iter().map(|header| header.view_serial).collect();
        assert_eq!(serials, [2]);
    }

    fn open_threads(cap: usize) -> DecodeThreads {
        let threads = DecodeThreads::new(Arc::new(Mutex::new(None)));
        lock_queue(&threads.shared.queue).cap = cap;
        threads
    }

    fn count_by_hand(threads: &DecodeThreads, view_serial: u64, bytes: u64) -> CountedLevels {
        let mut queue = lock_queue(&threads.shared.queue);
        *queue.counted_bytes.entry(view_serial).or_default() += bytes;
        CountedLevels {
            shared: Arc::clone(&threads.shared),
            view_serial,
            bytes,
        }
    }

    fn build_request(entry: [u32; 2]) -> DecodeRequest {
        DecodeRequest {
            id: EncodedId { entry, ..REQUEST.id },
            ..REQUEST
        }
    }

    fn build_job(ticket: u64, side: u32) -> DecodeJob {
        DecodeJob {
            ticket,
            id: JobId::from_request(1, &REQUEST),
            source: EncodedSource {
                header: parse_header(&with_png_size(side, side)).unwrap(),
                bytes: Arc::default(),
            },
        }
    }

    fn build_view_job(ticket: u64, view_serial: u64, side: u32) -> DecodeJob {
        DecodeJob {
            id: JobId {
                view_serial,
                ..JobId::from_request(1, &REQUEST)
            },
            ..build_job(ticket, side)
        }
    }

    fn build_png_job(ticket: u64, bytes: Vec<u8>) -> DecodeJob {
        DecodeJob {
            source: EncodedSource {
                header: parse_header(PNG).unwrap(),
                bytes: Arc::new(bytes),
            },
            ..build_job(ticket, 1)
        }
    }
}
