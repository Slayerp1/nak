#![forbid(unsafe_code)]

use std::collections::VecDeque;
use std::panic::{self, AssertUnwindSafe};
use std::process;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::crash_report::ignore_poison;
use crate::net::WakeProxy;
use crate::view::RenderJob;

const MAX_WORKERS: usize = 4;
const MAX_HIDDEN_RUNNING: usize = MAX_WORKERS - 1;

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
                hidden_running: 0,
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
        // @PERF Sleeping workers wait in the Condvar with the lock released and the push guard drops before
        // notify_one, so a woken worker never blocks on the queue lock
        let mut queue = ignore_poison(self.queue.lock());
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
        #[expect(
            clippy::expect_used,
            reason = "the deadline thread holds its receiver for the life of the process"
        )]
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
            #[expect(clippy::expect_used, reason = "the shell keeps a sender of its replies")]
            let reply = self.replies.recv().expect("the shell keeps a sender of its replies");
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
        ignore_poison(self.queue.lock()).is_closed = true;
        self.job_ready.notify_all();
    }
}

// @INVARIANT A worker takes a job of a hidden View only while no job of a View on screen waits, and MAX_WORKERS - 1 hidden
// jobs run at most, so a worker stays free for a frame on screen while background tabs answer their streams
struct JobQueue {
    live_jobs: VecDeque<RenderJob>,
    hidden_jobs: VecDeque<RenderJob>,
    hidden_running: usize,
    is_closed: bool,
}

impl JobQueue {
    fn has_ready_job(&self) -> bool {
        !self.live_jobs.is_empty() || (!self.hidden_jobs.is_empty() && self.hidden_running < MAX_HIDDEN_RUNNING)
    }

    fn pop_front(&mut self) -> Option<RenderJob> {
        if let Some(job) = self.live_jobs.pop_front() {
            return Some(job);
        }
        if self.hidden_running == MAX_HIDDEN_RUNNING {
            return None;
        }
        let job = self.hidden_jobs.pop_front()?;
        self.hidden_running += 1;
        Some(job)
    }

    fn finish_hidden_job(&mut self) {
        self.hidden_running -= 1;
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
fn run_worker(queue: &Mutex<JobQueue>, job_ready: &Condvar, replies: &Sender<WorkerReply>, wake: &WakeProxy) {
    let finished = panic::catch_unwind(AssertUnwindSafe(|| {
        loop {
            let Some(mut job) = take_next_job(queue, job_ready) else {
                return;
            };
            job.run();
            if job.is_hidden() {
                let mut queue = ignore_poison(queue.lock());
                queue.finish_hidden_job();
                if queue.has_ready_job() {
                    drop(queue);
                    job_ready.notify_one();
                }
            }
            if replies.send(WorkerReply::Rendered(job)).is_err() {
                return;
            }
            if let Some(proxy) = &*ignore_poison(wake.lock()) {
                let _ = proxy.send_event(());
            }
        }
    }));
    if finished.is_err() {
        process::abort();
    }
}

fn take_next_job(queue: &Mutex<JobQueue>, job_ready: &Condvar) -> Option<RenderJob> {
    let queue = ignore_poison(queue.lock());
    ignore_poison(job_ready.wait_while(queue, |queue| !queue.has_ready_job() && !queue.is_closed)).pop_front()
}

// @WORKAROUND The timed receive of std on Windows rounds a wait of 1.5 ms up to the 15.6 ms system tick, so the expiry is
// a thread that sleeps. Remove once recv_timeout waits as precisely as thread::sleep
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

    pub(super) fn force_next_deadline(&self) {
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
    use crate::view::tests::build_hidden_job;

    const LATER_DEADLINE: Duration = Duration::from_millis(50);

    // Catches a deadline thread that never answers, which turns every frame of the app into a wait for all of its
    // jobs, and the expiry of an earlier frame that cuts the wait of a later frame short.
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

    // Catches hidden jobs that take every worker, so a frame on screen waits behind background tabs that answer their
    // streams, a job on screen held back by the cap of the hidden ones, and a worker that does not take the next hidden
    // job once one of them ends
    #[test]
    fn hidden_jobs_leave_one_worker_free_and_take_it_back_as_one_ends() {
        let mut queue = JobQueue {
            live_jobs: VecDeque::new(),
            hidden_jobs: (0..MAX_WORKERS).map(|_| build_hidden_job()).collect(),
            hidden_running: 0,
            is_closed: false,
        };
        for _ in 0..MAX_HIDDEN_RUNNING {
            assert!(queue.pop_front().is_some());
        }
        assert!(!queue.has_ready_job() && queue.pop_front().is_none());
        queue.live_jobs.push_back(build_hidden_job());
        assert!(queue.has_ready_job() && queue.pop_front().is_some());
        queue.finish_hidden_job();
        assert!(queue.has_ready_job() && queue.pop_front().is_some());
    }
}
