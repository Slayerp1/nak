#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::process;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread;
use std::time::{Duration, Instant};

use crate::fetch::WakeProxy;
use crate::view::RenderJob;

const MAX_WORKERS: usize = 4;

#[rustfmt::skip]
pub struct RenderWorkers {
    queue               : Arc<Mutex<JobQueue>>,
    job_ready           : Arc<Condvar>,
    reply_sender        : Sender<WorkerReply>,
    replies             : Receiver<WorkerReply>,
    wake                : WakeProxy,
    spawned             : usize,
    in_flight           : usize,
    deadline_requests   : Option<Sender<DeadlineRequest>>,
    frame_seq           : u64,
    is_deadline_armed   : bool,
    has_deadline_passed : bool,
}

impl RenderWorkers {
    pub fn new(wake: WakeProxy) -> Self {
        let (reply_sender, replies) = mpsc::channel();
        Self {
            queue: Arc::new(Mutex::new(JobQueue {
                live_jobs: VecDeque::new(),
                hidden_jobs: VecDeque::new(),
                is_closed: false,
            })),
            job_ready: Arc::new(Condvar::new()),
            reply_sender,
            replies,
            wake,
            spawned: 0,
            in_flight: 0,
            deadline_requests: None,
            frame_seq: 0,
            is_deadline_armed: false,
            has_deadline_passed: false,
        }
    }

    pub fn send_job(&mut self, job: RenderJob) {
        self.in_flight += 1;
        if self.spawned < self.in_flight.min(MAX_WORKERS) {
            self.spawn_worker();
        }
        // @PERF Sleeping workers wait in the Condvar with the lock released and the push guard drops before notify_one, so a woken worker never blocks on the queue lock
        let mut queue = self.queue.lock().unwrap_or_else(PoisonError::into_inner);
        if job.is_hidden() {
            queue.hidden_jobs.push_back(job);
        } else {
            queue.live_jobs.push_back(job);
        }
        drop(queue);
        self.job_ready.notify_one();
    }

    pub fn start_frame(&mut self) {
        self.frame_seq += 1;
        self.is_deadline_armed = false;
        self.has_deadline_passed = false;
    }

    pub fn arm_deadline(&mut self, deadline: Option<Duration>) {
        let Some(deadline) = deadline.filter(|_| !self.is_deadline_armed) else {
            return;
        };
        let request = DeadlineRequest {
            frame_seq: self.frame_seq,
            expiry: Instant::now() + deadline,
        };
        self.is_deadline_armed = true;
        self.deadline_requests
            .get_or_insert_with(|| spawn_deadline_thread(&self.reply_sender))
            .send(request)
            .expect("the deadline thread takes requests while the shell lives");
    }

    pub fn try_receive_job(&mut self) -> Option<RenderJob> {
        while let Ok(reply) = self.replies.try_recv() {
            if let Some(job) = self.accept_reply(reply) {
                return Some(job);
            }
        }
        None
    }

    pub fn receive_job(&mut self, stops_at_deadline: bool) -> Option<RenderJob> {
        loop {
            if stops_at_deadline && self.has_deadline_passed {
                return None;
            }
            let reply = self
                .replies
                .recv()
                .expect("the shell keeps a sender of its replies");
            if let Some(job) = self.accept_reply(reply) {
                return Some(job);
            }
        }
    }

    pub fn has_deadline_passed(&self) -> bool {
        self.has_deadline_passed
    }

    fn spawn_worker(&mut self) {
        let queue = Arc::clone(&self.queue);
        let job_ready = Arc::clone(&self.job_ready);
        let replies = self.reply_sender.clone();
        let wake = Arc::clone(&self.wake);
        thread::spawn(move || run_worker(&queue, &job_ready, &replies, &wake));
        self.spawned += 1;
    }

    // @INVARIANT A deadline of an earlier frame is dropped, so a late expiry never cuts the wait of a later frame short
    fn accept_reply(&mut self, reply: WorkerReply) -> Option<RenderJob> {
        match reply {
            WorkerReply::Rendered(job) => {
                self.in_flight -= 1;
                Some(job)
            }
            WorkerReply::Deadline(frame_seq) => {
                self.has_deadline_passed |= frame_seq == self.frame_seq;
                None
            }
        }
    }
}

impl Drop for RenderWorkers {
    fn drop(&mut self) {
        self.queue
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .is_closed = true;
        self.job_ready.notify_all();
    }
}

// @INVARIANT A worker takes a job of a hidden View only while no job of a View on screen waits, so a timer of a background
// tab never delays a frame
struct JobQueue {
    live_jobs: VecDeque<RenderJob>,
    hidden_jobs: VecDeque<RenderJob>,
    is_closed: bool,
}

impl JobQueue {
    fn is_empty(&self) -> bool {
        self.live_jobs.is_empty() && self.hidden_jobs.is_empty()
    }

    fn pop_front(&mut self) -> Option<RenderJob> {
        self.live_jobs
            .pop_front()
            .or_else(|| self.hidden_jobs.pop_front())
    }
}

enum WorkerReply {
    Rendered(RenderJob),
    Deadline(u64),
}

struct DeadlineRequest {
    frame_seq: u64,
    expiry: Instant,
}

// @INVARIANT A panic inside a job aborts the process, because the View that handed the job out would wait for it forever
fn run_worker(
    queue: &Mutex<JobQueue>,
    job_ready: &Condvar,
    replies: &Sender<WorkerReply>,
    wake: &WakeProxy,
) {
    let finished = panic::catch_unwind(AssertUnwindSafe(|| {
        loop {
            let Some(mut job) = take_next_job(queue, job_ready) else {
                return;
            };
            job.run();
            if replies.send(WorkerReply::Rendered(job)).is_err() {
                return;
            }
            if let Some(proxy) = &*wake.lock().unwrap_or_else(PoisonError::into_inner) {
                let _ = proxy.send_event(());
            }
        }
    }));
    if finished.is_err() {
        process::abort();
    }
}

fn take_next_job(queue: &Mutex<JobQueue>, job_ready: &Condvar) -> Option<RenderJob> {
    let queue = queue.lock().unwrap_or_else(PoisonError::into_inner);
    job_ready
        .wait_while(queue, |queue| queue.is_empty() && !queue.is_closed)
        .unwrap_or_else(PoisonError::into_inner)
        .pop_front()
}

// @PERF The expiry is a thread that sleeps, because a timed receive on Windows rounds a wait of 1.5 ms up to the 15.6 ms system tick
fn spawn_deadline_thread(replies: &Sender<WorkerReply>) -> Sender<DeadlineRequest> {
    let (requests, received) = mpsc::channel::<DeadlineRequest>();
    let replies = replies.clone();
    thread::spawn(move || {
        for DeadlineRequest { frame_seq, expiry } in received {
            thread::sleep(expiry.saturating_duration_since(Instant::now()));
            if replies.send(WorkerReply::Deadline(frame_seq)).is_err() {
                return;
            }
        }
    });
    requests
}

#[cfg(test)]
impl RenderWorkers {
    pub(super) fn count_workers(&self) -> usize {
        self.spawned
    }

    pub(super) fn has_jobs_in_flight(&self) -> bool {
        self.in_flight > 0
    }

    pub(super) fn expire_next_deadline(&self) {
        self.reply_sender
            .send(WorkerReply::Deadline(self.frame_seq + 1))
            .expect("the shell keeps a receiver of its replies");
    }

    pub(super) fn return_job(&mut self, job: RenderJob) {
        self.in_flight += 1;
        self.reply_sender
            .send(WorkerReply::Rendered(job))
            .expect("the shell keeps a receiver of its replies");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LATER_DEADLINE: Duration = Duration::from_millis(50);

    // Catches a deadline thread that never answers, which turns every frame of the app into a wait for all of its jobs, and the expiry of an earlier frame that cuts the wait of a later frame short.
    #[test]
    fn an_armed_deadline_ends_a_wait_that_no_job_ends_and_only_in_its_own_frame() {
        let mut workers = RenderWorkers::new(Arc::new(Mutex::new(None)));
        workers.start_frame();
        workers.arm_deadline(Some(Duration::ZERO));
        workers.start_frame();
        let armed = Instant::now();
        workers.arm_deadline(Some(LATER_DEADLINE));
        assert!(workers.receive_job(true).is_none());
        assert!(armed.elapsed() >= LATER_DEADLINE);
    }
}
