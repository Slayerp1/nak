use std::cell::Cell;
use std::sync::Once;

use loom::model::Builder;
use loom::sync::Notify;

use crate::core::{ExchangeTarget, TcpId};

use super::*;

const PREEMPTION_BOUND: usize = 3;
const POOL_WORKERS: usize = 2;
const SENDERS: u32 = 2;

static FAILURE_HOOK: Once = Once::new();

thread_local! {
    static EXECUTIONS: Cell<usize> = const { Cell::new(0) };
}

#[derive(Copy, Clone)]
enum ModelJob {
    Quick,
    WaitsForNext,
    ReleasesPrevious,
}

#[test]
fn a_dense_pool_gives_a_job_a_worker_while_its_spinner_runs_the_job_that_waits_for_it() {
    let executions = run_job_that_waits_for_the_next(true);
    println!("dense pool: {executions} executions");
}

#[test]
fn a_sparse_pool_wakes_a_parked_worker_for_each_job_and_joins_its_workers_at_shut_down() {
    let executions = run_job_that_waits_for_the_next(false);
    println!("sparse pool: {executions} executions");
}

#[test]
fn a_loop_with_a_wait_flag_takes_every_completion_of_two_senders_and_does_not_sleep_on_one() {
    let executions = check_model(|| {
        let (tx, rx) = channel();
        let waker = Arc::new(Waker::default());
        let is_waiting = Arc::new(AtomicBool::new(false));
        let receiver = CompletionReceiver::new(rx, is_waiting.clone());
        let senders: Vec<_> = (0..SENDERS)
            .map(|stream_id| {
                let sender =
                    CompletionSender::with_wait_flag(tx.clone(), waker.clone(), is_waiting.clone());
                loom::thread::spawn(move || sender.send(build_ready_completion(stream_id)))
            })
            .collect();
        drop(tx);
        let mut received = 0;
        while received < SENDERS {
            if !receiver.take_before_wait(|_| received += 1) {
                waker.wait();
            }
            receiver.end_wait();
            while receiver.try_recv().is_ok() {
                received += 1;
            }
        }
        for sender in senders {
            sender.join().unwrap();
        }
    });
    println!("wait flag: {executions} executions");
}

/// Job A blocks until job B has run, so a submit of B that leaves B without a free worker ends the model in a
/// deadlock. The drop of the pool at the end joins its workers whether they spin, park or leave a job.
///
/// A dense pool turns dense once both workers park, so two workers swap `has_spinner` together only after the last
/// submit. loom 0.7 lets a later load read the older of such a pair (tokio-rs/loom#254), which Rust rules out.
fn run_job_that_waits_for_the_next(is_dense: bool) -> usize {
    check_model(move || {
        let gate = Notify::new();
        let pool = WorkerPool::start(
            "model",
            POOL_WORKERS,
            move |job: ModelJob, _: &CompletionSender| match job {
                ModelJob::Quick => None,
                ModelJob::WaitsForNext => {
                    gate.wait();
                    Some(build_ready_completion(0))
                }
                ModelJob::ReleasesPrevious => {
                    gate.notify();
                    None
                }
            },
        )
        .unwrap();
        let (tx, rx) = channel();
        let reply = CompletionSender::new(tx, Arc::new(Waker::default()));
        let submit = |job| {
            pool.submit(PoolJob {
                job,
                reply: reply.clone(),
            });
        };
        if is_dense {
            while pool.state.queue.lock().unwrap().parked < POOL_WORKERS {
                loom::thread::yield_now();
            }
            pool.state.queue.lock().unwrap().submit_gap = Duration::ZERO;
            pool.state.is_dense.store(true, Ordering::Relaxed);
            submit(ModelJob::Quick);
        }
        submit(ModelJob::WaitsForNext);
        submit(ModelJob::ReleasesPrevious);
        rx.recv().unwrap();
        pool.shut_down();
    })
}

fn check_model(model: impl Fn() + Sync + Send + 'static) -> usize {
    FAILURE_HOOK.call_once(|| {
        let previous = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            eprintln!("failed in execution {}", EXECUTIONS.with(Cell::get));
            previous(info);
        }));
    });
    EXECUTIONS.with(|executions| executions.set(0));
    let mut builder = Builder::new();
    builder.preemption_bound = Some(PREEMPTION_BOUND);
    builder.check(move || {
        EXECUTIONS.with(|executions| executions.set(executions.get() + 1));
        model();
    });
    EXECUTIONS.with(Cell::get)
}

fn build_ready_completion(stream_id: u32) -> Completion {
    Completion::StreamReady(ExchangeTarget::Tcp {
        id: TcpId(0),
        stream_id,
    })
}
