//! `SimWorld`, the deterministic harness that runs a guest of `nak_sdk`, a guest of raw `Sqe`s, `GuestNet` and the
//! network thread together in one test thread, with a clock and a server the test moves by hand.

use std::sync::{Mutex, MutexGuard};

use crate::crash_report::ignore_poison;

pub(crate) use network::SplitMix64;

mod boundary;
mod guest;
pub(crate) mod network;
mod oracles;
mod seeds;
mod tests;
mod traces;
mod world;

static SDK_STATICS: Mutex<()> = Mutex::new(());

fn lock_sdk_statics() -> MutexGuard<'static, ()> {
    ignore_poison(SDK_STATICS.lock())
}
