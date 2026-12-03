//! Thread primitives of the handoff between the network threads and the worker pools, taken from `std` and `mio` in
//! every build and from `loom` in the tests of a build with `--cfg loom`, so a model checker runs the code of the pools.

#[cfg(all(test, loom))]
mod model;

#[cfg(not(all(test, loom)))]
pub(crate) use std::sync::atomic::{AtomicBool, AtomicUsize};
#[cfg(not(all(test, loom)))]
pub(crate) use std::sync::mpsc::{Receiver, Sender, TryRecvError, channel};
#[cfg(not(all(test, loom)))]
pub(crate) use std::sync::{Condvar, Mutex};
#[cfg(not(all(test, loom)))]
pub(crate) use std::thread;
#[cfg(not(all(test, loom)))]
pub(crate) use std::time::Instant as PoolInstant;

#[cfg(not(all(test, loom)))]
pub(crate) use mio::Waker;

#[cfg(all(test, loom))]
pub(crate) use loom::sync::atomic::{AtomicBool, AtomicUsize};
#[cfg(all(test, loom))]
pub(crate) use loom::sync::mpsc::{Receiver, Sender, channel};
#[cfg(all(test, loom))]
pub(crate) use loom::sync::{Condvar, Mutex};
#[cfg(all(test, loom))]
pub(crate) use std::sync::mpsc::TryRecvError;

#[cfg(all(test, loom))]
pub(crate) use model::{PoolInstant, Waker, thread};
