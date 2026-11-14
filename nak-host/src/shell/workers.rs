#![forbid(unsafe_code)]

use std::panic::{self, AssertUnwindSafe};
use std::process;
use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread;

use crate::fetch::WakeProxy;
use crate::view::RenderJob;

const MAX_WORKERS: usize = 4;

pub struct RenderWorkers {
    jobs: Sender<RenderJob>,
    queue: Arc<Mutex<Receiver<RenderJob>>>,
    reply_sender: Sender<WorkerReply>,
    replies: Receiver<WorkerReply>,
    wake: WakeProxy,
    spawned: usize,
    in_flight: usize,
}

impl RenderWorkers {
    pub fn new(wake: WakeProxy) -> Self {
        let (jobs, queue) = mpsc::channel();
        let (reply_sender, replies) = mpsc::channel();
        Self {
            jobs,
            queue: Arc::new(Mutex::new(queue)),
            reply_sender,
            replies,
            wake,
            spawned: 0,
            in_flight: 0,
        }
    }

    pub fn send_job(&mut self, job: RenderJob) {
        self.in_flight += 1;
        if self.spawned < self.in_flight.min(MAX_WORKERS) {
            self.spawn_worker();
        }
        self.jobs
            .send(job)
            .expect("the workers take jobs while the shell lives");
    }

    pub fn has_jobs_in_flight(&self) -> bool {
        self.in_flight > 0
    }

    pub fn wait_for_job(&mut self) -> RenderJob {
        let WorkerReply::Rendered(job) =
            self.replies.recv().expect("a worker sends every job back");
        self.in_flight -= 1;
        job
    }

    fn spawn_worker(&mut self) {
        let queue = Arc::clone(&self.queue);
        let replies = self.reply_sender.clone();
        let wake = Arc::clone(&self.wake);
        thread::spawn(move || run_worker(&queue, &replies, &wake));
        self.spawned += 1;
    }
}

enum WorkerReply {
    Rendered(RenderJob),
}

// @INVARIANT A panic inside a job aborts the process, because the View that handed the job out would wait for it forever
fn run_worker(queue: &Mutex<Receiver<RenderJob>>, replies: &Sender<WorkerReply>, wake: &WakeProxy) {
    let finished = panic::catch_unwind(AssertUnwindSafe(|| {
        loop {
            // @PERF The guard of the lock drops at the end of this statement, so the workers run their jobs side by side
            let job = queue.lock().unwrap_or_else(PoisonError::into_inner).recv();
            let Ok(mut job) = job else {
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

#[cfg(test)]
impl RenderWorkers {
    pub(super) fn count_workers(&self) -> usize {
        self.spawned
    }
}
