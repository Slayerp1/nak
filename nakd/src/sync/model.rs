use std::cell::Cell;
use std::io;
use std::num::NonZeroUsize;
use std::ops::{Add, Sub};
use std::time::Duration;

use loom::sync::Notify;
use mio::{Registry, Token};

const CLOCK_STEP: Duration = Duration::from_micros(25);
const MODEL_CPUS: NonZeroUsize = NonZeroUsize::new(4).unwrap();

loom::thread_local! {
    static THREAD_CLOCK: Cell<Duration> = Cell::new(Duration::ZERO);
}

/// The clock of the pools in a model. Each `now` on a thread moves the clock of that thread by `CLOCK_STEP`, so a spin
/// of 50 µs polls twice and a submit gap or a job time is the same in every run of a model.
#[derive(Copy, Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct PoolInstant(Duration);

impl PoolInstant {
    pub(crate) fn now() -> Self {
        THREAD_CLOCK.with(|clock| {
            let now = clock.get() + CLOCK_STEP;
            clock.set(now);
            Self(now)
        })
    }

    pub(crate) fn elapsed(&self) -> Duration {
        Self::now() - *self
    }
}

impl Add<Duration> for PoolInstant {
    type Output = Self;

    fn add(self, duration: Duration) -> Self {
        Self(self.0 + duration)
    }
}

impl Sub for PoolInstant {
    type Output = Duration;

    fn sub(self, earlier: Self) -> Duration {
        self.0.saturating_sub(earlier.0)
    }
}

/// The `mio::Waker` of a model. A wake leaves one notification that the next `wait` of the loop takes, as the eventfd
/// of a real `Waker` makes the next poll return.
pub(crate) struct Waker(Notify);

impl Waker {
    pub(crate) fn new(_registry: &Registry, _token: Token) -> io::Result<Self> {
        Ok(Self::default())
    }

    pub(crate) fn wake(&self) -> io::Result<()> {
        self.0.notify();
        Ok(())
    }

    pub(crate) fn wait(&self) {
        self.0.wait();
    }
}

impl Default for Waker {
    fn default() -> Self {
        Self(Notify::new())
    }
}

/// The threads of a model, on a machine of `MODEL_CPUS` whatever the machine that runs it.
pub(crate) mod thread {
    use std::io;
    use std::num::NonZeroUsize;

    pub(crate) use loom::thread::{Builder, JoinHandle};
    pub(crate) use std::thread::Result;

    pub(crate) fn available_parallelism() -> io::Result<NonZeroUsize> {
        Ok(super::MODEL_CPUS)
    }
}
