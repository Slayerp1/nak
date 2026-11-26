#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::mem;
use std::num::NonZero;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread;

use crate::encoded_images::{BrokenImage, DecodedLevels, EncodedSource, decode_levels};
use crate::fetch::WakeProxy;
use crate::os::startup::lower_thread_priority;
use crate::view::image_decodes::DecodeRequest;

const MAX_DECODE_THREADS: usize = 8;
const DECODE_BUDGET_BYTES: u64 = 384 << 20;
const MAX_WAITING_ENCODED_BYTES: usize = 64 << 20;
const MIN_WAITING_JOBS: usize = 2;

#[rustfmt::skip]
pub struct DecodeThreads {
    shared        : Arc<SharedQueue>,
    reply_sender  : Sender<DecodeReply>,
    replies       : Receiver<DecodeReply>,
    wake          : WakeProxy,
    spawned       : usize,
    next_ticket   : u64,
    has_waiting   : bool,
}

impl DecodeThreads {
    pub fn new(wake: WakeProxy) -> Self {
        let (reply_sender, replies) = mpsc::channel();
        Self {
            shared: Arc::new(SharedQueue {
                queue: Mutex::new(DecodeQueue {
                    cap: calculate_job_cap(thread::available_parallelism().map_or(1, NonZero::get)),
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

    /// Replaces the waiting decodes with `requests`, in their order, and runs up to half the threads of the machine at
    /// once, between 1 and 8. A waiting decode still asked for keeps its bytes, a request that a running decode of the same
    /// level or a larger one answers is skipped, and a new decode gets its bytes from `find_source`.
    pub fn hand_requests(
        &mut self,
        requests: impl IntoIterator<Item = (u64, DecodeRequest)>,
        mut find_source: impl FnMut(u64, &DecodeRequest) -> Option<EncodedSource>,
    ) {
        let mut requests = requests.into_iter().peekable();
        if requests.peek().is_none() && !self.has_waiting {
            return;
        }
        let (mut waiting, running, cap) = {
            let mut queue = lock_queue(&self.shared.queue);
            let running: Vec<_> = queue.running.iter().map(|job| job.id).collect();
            (mem::take(&mut queue.waiting), running, queue.cap)
        };
        let mut handed = VecDeque::new();
        let mut handed_bytes = 0;
        for (view_serial, request) in requests {
            if is_waiting_set_full(handed.len(), handed_bytes, cap) {
                break;
            }
            let id = JobId::from_request(view_serial, &request);
            if running.iter().any(|running| running.covers(&id)) {
                continue;
            }
            let job = match waiting.iter().position(|job| job.id.is_same_picture(&id)) {
                Some(index) => {
                    let mut job = waiting
                        .remove(index)
                        .expect("the position is inside the queue");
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
            handed_bytes += job.source.bytes.len();
            handed.push_back(job);
        }
        self.has_waiting = !handed.is_empty();
        let wanted_threads = cap.min(running.len() + handed.len());
        lock_queue(&self.shared.queue).waiting = handed;
        self.shared.changed.notify_all();
        while self.spawned < wanted_threads {
            self.spawn_thread();
        }
    }

    pub fn try_receive_reply(&mut self) -> Option<DecodeReply> {
        self.replies.try_recv().ok()
    }

    fn spawn_thread(&mut self) {
        let shared = Arc::clone(&self.shared);
        let replies = self.reply_sender.clone();
        let wake = Arc::clone(&self.wake);
        thread::spawn(move || run_decoder(&shared, &replies, &wake));
        self.spawned += 1;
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
    pub entry: [u32; 2],
    pub generation: u32,
    pub decoded: Result<DecodedLevels, BrokenImage>,
}

/// The requests of the pictures every View draws, one of each View in turn from `first`, and after them, in the same
/// order, the requests of the pictures in their decode margin.
pub fn order_decode_requests(
    drawn: &[(u64, &[DecodeRequest])],
    margin: &[(u64, &[DecodeRequest])],
    first: usize,
) -> Vec<(u64, DecodeRequest)> {
    let mut ordered = interleave_requests(drawn, first);
    ordered.extend(interleave_requests(margin, first));
    ordered
}

struct SharedQueue {
    queue: Mutex<DecodeQueue>,
    changed: Condvar,
}

#[derive(Default)]
struct DecodeQueue {
    waiting: VecDeque<DecodeJob>,
    running: Vec<RunningJob>,
    counted_bytes: u64,
    cap: usize,
    is_closed: bool,
}

impl DecodeQueue {
    // Only the head is looked at, so a large picture at the head is never passed by the small ones behind it. The head
    // runs by itself only once the count of decoded levels is 0, so decodes never run ahead of the uploads one at a
    // time
    fn can_admit(&self) -> bool {
        let Some(head) = self.waiting.front() else {
            return false;
        };
        self.counted_bytes == 0
            || (self.running.len() < self.cap
                && self.counted_bytes + head.source.header.calculate_decoded_bytes()
                    <= DECODE_BUDGET_BYTES)
    }

    fn admit(&mut self) -> Option<DecodeJob> {
        let job = self.waiting.pop_front()?;
        let bytes = job.source.header.calculate_decoded_bytes();
        self.counted_bytes += bytes;
        self.running.push(RunningJob {
            ticket: job.ticket,
            id: job.id,
            bytes,
        });
        Some(job)
    }

    fn finish(&mut self, ticket: u64, kept_bytes: u64) {
        if let Some(index) = self.running.iter().position(|job| job.ticket == ticket) {
            self.counted_bytes =
                self.counted_bytes + kept_bytes - self.running.swap_remove(index).bytes;
        }
    }
}

struct DecodeJob {
    ticket: u64,
    id: JobId,
    source: EncodedSource,
}

struct RunningJob {
    ticket: u64,
    id: JobId,
    bytes: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct JobId {
    view_serial: u64,
    entry: [u32; 2],
    generation: u32,
    level: u8,
}

impl JobId {
    fn from_request(view_serial: u64, request: &DecodeRequest) -> Self {
        Self {
            view_serial,
            entry: request.entry,
            generation: request.generation,
            level: request.level,
        }
    }

    fn is_same_picture(&self, other: &Self) -> bool {
        self.view_serial == other.view_serial
            && self.entry == other.entry
            && self.generation == other.generation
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
        lock_queue(&self.shared.queue).finish(self.ticket, self.kept_bytes);
        self.shared.changed.notify_all();
    }
}

struct CountedLevels {
    shared: Arc<SharedQueue>,
    bytes: u64,
}

impl Drop for CountedLevels {
    fn drop(&mut self) {
        lock_queue(&self.shared.queue).counted_bytes -= self.bytes;
        self.shared.changed.notify_all();
    }
}

fn interleave_requests(
    views: &[(u64, &[DecodeRequest])],
    first: usize,
) -> Vec<(u64, DecodeRequest)> {
    let mut interleaved = Vec::new();
    let count = views.len();
    for turn in 0.. {
        let before = interleaved.len();
        for step in 0..count {
            let (view_serial, requests) = views[(first + step) % count];
            if let Some(&request) = requests.get(turn) {
                interleaved.push((view_serial, request));
            }
        }
        if interleaved.len() == before {
            break;
        }
    }
    interleaved
}

fn run_decoder(shared: &Arc<SharedQueue>, replies: &Sender<DecodeReply>, wake: &WakeProxy) {
    lower_thread_priority();
    loop {
        let job = {
            let queue = lock_queue(&shared.queue);
            let mut queue = (shared.changed)
                .wait_while(queue, |queue| !queue.is_closed && !queue.can_admit())
                .unwrap_or_else(PoisonError::into_inner);
            if queue.is_closed {
                return;
            }
            queue.admit()
        };
        let Some(job) = job else {
            continue;
        };
        let decoded = decode_counted(shared, &job);
        let reply = DecodeReply {
            view_serial: job.id.view_serial,
            entry: job.id.entry,
            generation: job.id.generation,
            decoded,
        };
        if replies.send(reply).is_err() {
            return;
        }
        if let Some(proxy) = &*wake.lock().unwrap_or_else(PoisonError::into_inner) {
            let _ = proxy.send_event(());
        }
    }
}

fn decode_counted(
    shared: &Arc<SharedQueue>,
    job: &DecodeJob,
) -> Result<DecodedLevels, BrokenImage> {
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
            bytes: running.kept_bytes,
        }));
    }
    decoded
}

fn calculate_job_cap(parallelism: usize) -> usize {
    (parallelism / 2).clamp(1, MAX_DECODE_THREADS)
}

fn is_waiting_set_full(count: usize, encoded_bytes: usize, cap: usize) -> bool {
    count >= 2 * cap || (count >= MIN_WAITING_JOBS && encoded_bytes >= MAX_WAITING_ENCODED_BYTES)
}

fn lock_queue(queue: &Mutex<DecodeQueue>) -> MutexGuard<'_, DecodeQueue> {
    queue.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::encoded_images::parse_header;
    use crate::encoded_images::tests::{PNG, with_png_size};

    const REQUEST: DecodeRequest = DecodeRequest {
        entry: [64, 87],
        generation: 1,
        level: 0,
    };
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
    // the budget or the cap beside a running one, a small job that passes the large head before it, and a budget under the
    // 341 MiB of a picture of 8192 by 8192 beside a small one.
    #[test]
    fn only_the_head_is_admitted_past_the_budget_with_nothing_counted_and_under_it_beside_others() {
        let mut queue = DecodeQueue {
            cap: 2,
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
        assert!(queue.can_admit());
    }

    // Catches bytes that leave the count when the decode returns while its levels live, a head that runs by itself once
    // a decode does not run while levels are still counted, levels that stay counted once they drop, and a failed
    // decode that leaves bytes counted.
    #[test]
    fn a_decode_keeps_the_bytes_of_its_levels_counted_until_they_drop_and_none_after_a_failure() {
        let threads = open_threads(2);
        let shared = &threads.shared;
        let broken_bytes = PNG[..PNG.len() / 2].to_vec();
        lock_queue(&shared.queue).waiting = [
            build_png_job(1, PNG.to_vec()),
            build_png_job(2, broken_bytes),
        ]
        .into();
        let decoded = lock_queue(&shared.queue).admit().unwrap();
        let levels = decode_counted(shared, &decoded).unwrap();
        {
            let mut queue = lock_queue(&shared.queue);
            assert_eq!(queue.counted_bytes, levels.bytes.len() as u64);
            assert!(queue.running.is_empty());
            queue.waiting.push_front(build_job(3, HUGE_SIDE));
            assert!(!queue.can_admit());
        }
        drop(levels);
        let broken = {
            let mut queue = lock_queue(&shared.queue);
            assert!(queue.counted_bytes == 0 && queue.can_admit());
            queue.waiting.pop_front();
            queue.admit().unwrap()
        };
        assert!(decode_counted(shared, &broken).is_err());
        let queue = lock_queue(&shared.queue);
        assert!(queue.counted_bytes == 0 && queue.running.is_empty());
    }

    // Catches a drop of counted levels that does not wake a thread or leaves their bytes counted, a thread that does
    // not answer or answers for another picture, a level other than the one asked, and levels whose bytes leave the
    // count before the reply drops. The levels counted by hand spend the whole budget.
    #[test]
    fn a_thread_starts_the_head_once_the_counted_levels_drop_and_answers_the_level_asked() {
        let mut threads = open_threads(2);
        let counted = count_by_hand(&threads, DECODE_BUDGET_BYTES);
        let request = DecodeRequest {
            entry: [0, PNG.len() as u32],
            generation: 7,
            level: 1,
        };
        threads.hand_requests([(5, request)], |_, _| {
            Some(EncodedSource {
                header: parse_header(PNG).unwrap(),
                bytes: PNG.to_vec(),
            })
        });
        {
            let queue = lock_queue(&threads.shared.queue);
            assert!(queue.waiting.len() == 1 && !queue.can_admit());
        }
        drop(counted);
        let reply = threads.replies.recv().unwrap();
        assert_eq!([reply.view_serial, reply.generation.into()], [5, 7]);
        assert_eq!(reply.entry, request.entry);
        let levels = reply.decoded.unwrap();
        assert_eq!(levels.size, [3, 2]);
        let read_counted = || lock_queue(&threads.shared.queue).counted_bytes;
        assert_eq!(read_counted(), levels.bytes.len() as u64);
        drop(levels);
        assert_eq!(read_counted(), 0);
    }

    // Catches a set ordered View by View, one that starts at the first View, and a View without a request that takes a
    // turn from the next.
    #[test]
    fn the_waiting_set_takes_one_picture_of_each_view_in_turn_from_the_active_view() {
        let request = |offset| DecodeRequest {
            entry: [offset, 10],
            ..REQUEST
        };
        let first = [request(1), request(2), request(3)];
        let active = [request(4)];
        let last = [request(5), request(6)];
        let views: [(u64, &[DecodeRequest]); 4] = [(1, &first), (2, &active), (3, &[]), (4, &last)];
        let interleaved = interleave_requests(&views, 1);
        let offsets: Vec<_> = (interleaved.iter())
            .map(|(_, request)| request.entry[0])
            .collect();
        assert_eq!(offsets, [4, 5, 1, 6, 2, 3]);
    }

    // Catches a margin picture of one View that waits before a drawn picture of another View, which a decode of a picture
    // nobody sees yet holds back.
    #[test]
    fn the_margin_pictures_of_every_view_wait_after_the_drawn_pictures_of_every_view() {
        let request = |offset| DecodeRequest {
            entry: [offset, 10],
            ..REQUEST
        };
        let drawn = [[request(1)], [request(2)]];
        let margin = [[request(3)], [request(4)]];
        let drawn: [(u64, &[DecodeRequest]); 2] = [(1, &drawn[0]), (2, &drawn[1])];
        let margin: [(u64, &[DecodeRequest]); 2] = [(1, &margin[0]), (2, &margin[1])];
        let ordered = order_decode_requests(&drawn, &margin, 1);
        let offsets: Vec<_> = (ordered.iter())
            .map(|(_, request)| request.entry[0])
            .collect();
        assert_eq!(offsets, [2, 1, 4, 3]);
    }

    // Catches a waiting job the frame dropped that stays, a kept job that copies its bytes again, a request a running
    // decode at that level or a larger one answers that queues a second decode, a request for a larger level that is
    // skipped, a set past twice the cap or past two pictures and 64 MiB of bytes, and threads started past the cap or
    // without a job for them. A running job held back by hand spends the budget, so a thread does not admit a job while
    // the test reads the queue.
    #[test]
    fn a_frame_replaces_the_waiting_set_keeps_the_bytes_of_a_kept_job_and_skips_a_running_one() {
        let mut threads = open_threads(4);
        let request = |offset, len| DecodeRequest {
            entry: [offset, len],
            ..REQUEST
        };
        let running = DecodeRequest {
            level: 1,
            ..request(1, 10)
        };
        {
            let mut queue = lock_queue(&threads.shared.queue);
            queue.counted_bytes = DECODE_BUDGET_BYTES;
            queue.running.push(RunningJob {
                ticket: 0,
                id: JobId::from_request(1, &running),
                bytes: DECODE_BUDGET_BYTES,
            });
        }
        let mut copies = Vec::new();
        let mut find_source = |_, request: &DecodeRequest| {
            copies.push(request.entry[0]);
            Some(EncodedSource {
                header: parse_header(PNG).unwrap(),
                bytes: vec![0; request.entry[1] as usize],
            })
        };
        let read_waiting = |threads: &DecodeThreads| -> Vec<u32> {
            let queue = lock_queue(&threads.shared.queue);
            queue.waiting.iter().map(|job| job.id.entry[0]).collect()
        };
        let [kept, dropped, added] = [2, 3, 4].map(|offset| request(offset, 10));
        threads.hand_requests(
            [kept, dropped].map(|request| (1, request)),
            &mut find_source,
        );
        assert_eq!(read_waiting(&threads), [2, 3]);
        assert_eq!(threads.spawned, 3);
        let smaller = DecodeRequest {
            level: 2,
            ..running
        };
        let larger = DecodeRequest {
            level: 0,
            ..running
        };
        let asked = [kept, running, smaller, larger, added].map(|request| (1, request));
        threads.hand_requests(asked, &mut find_source);
        assert_eq!(read_waiting(&threads), [2, 1, 4]);
        let many = (10..20).map(|offset| (1, request(offset, 10)));
        threads.hand_requests(many, &mut find_source);
        assert_eq!(read_waiting(&threads), Vec::from_iter(10..18));
        let large = (30..34).map(|offset| (1, request(offset, LARGE_ENCODED_BYTES)));
        threads.hand_requests(large, &mut find_source);
        assert_eq!(read_waiting(&threads), [30, 31, 32]);
        let mut expected = vec![2, 3, 1, 4];
        expected.extend((10..18).chain(30..33));
        assert_eq!(copies, expected);
        assert_eq!(threads.spawned, 4);
    }

    fn open_threads(cap: usize) -> DecodeThreads {
        let threads = DecodeThreads::new(Arc::new(Mutex::new(None)));
        lock_queue(&threads.shared.queue).cap = cap;
        threads
    }

    fn count_by_hand(threads: &DecodeThreads, bytes: u64) -> CountedLevels {
        lock_queue(&threads.shared.queue).counted_bytes += bytes;
        CountedLevels {
            shared: Arc::clone(&threads.shared),
            bytes,
        }
    }

    fn build_job(ticket: u64, side: u32) -> DecodeJob {
        DecodeJob {
            ticket,
            id: JobId::from_request(1, &REQUEST),
            source: EncodedSource {
                header: parse_header(&with_png_size(side, side)).unwrap(),
                bytes: Vec::new(),
            },
        }
    }

    fn build_png_job(ticket: u64, bytes: Vec<u8>) -> DecodeJob {
        DecodeJob {
            source: EncodedSource {
                header: parse_header(PNG).unwrap(),
                bytes,
            },
            ..build_job(ticket, 1)
        }
    }
}
