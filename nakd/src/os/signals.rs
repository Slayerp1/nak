//! Signal delivery for `SIGHUP`, `SIGUSR1`, and `SIGTERM` to a waiting control thread, plus `SIGTTIN` blocking
//! for backgrounded terminal readers on Linux and macOS.

use std::io::{self, Read};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI32, AtomicU8, Ordering};
use std::{mem, ptr};

use super::Signals;

const RELOAD_BIT: u8 = 1;
const STATUS_BIT: u8 = 2;
const STOP_BIT: u8 = 4;

static PENDING_SIGNALS: AtomicU8 = AtomicU8::new(0);
static WAKE_WRITER: AtomicI32 = AtomicI32::new(-1);

pub(crate) struct SignalReader(UnixStream);

impl SignalReader {
    /// Waits on the wake socket and drains all pending signal bits. Returns an empty `Signals` if the read was
    /// interrupted or an earlier call already drained the bit for a queued wake byte.
    pub(crate) fn read(&mut self) -> Signals {
        let _ = self.0.read(&mut [0; 64]);
        let bits = PENDING_SIGNALS.swap(0, Ordering::SeqCst);
        Signals {
            reload: bits & RELOAD_BIT != 0,
            status: bits & STATUS_BIT != 0,
            stop: bits & STOP_BIT != 0,
        }
    }
}

/// Installs handlers forwarding `SIGHUP` and `SIGUSR1` to the returned [`SignalReader`]. Child processes inherit
/// default signal dispositions.
pub(crate) fn open_signals() -> io::Result<Option<SignalReader>> {
    let (reader, writer) = UnixStream::pair()?;
    // A full socket buffer already holds an unread byte, so dropping a write does not lose the wake
    writer.set_nonblocking(true)?;
    WAKE_WRITER.store(writer.into_raw_fd(), Ordering::SeqCst);
    set_handler(libc::SIGHUP, 0)?;
    set_handler(libc::SIGUSR1, 0)?;
    Ok(Some(SignalReader(reader)))
}

/// Routes the first `SIGTERM` to the [`SignalReader`] from [`open_signals`], resetting disposition for a second one.
pub(crate) fn catch_stop_signal() -> io::Result<()> {
    set_handler(libc::SIGTERM, libc::SA_RESETHAND)
}

/// Blocks `SIGTTIN` on the calling thread, which would stop a process that reads its terminal from the background. The
/// read fails with `EIO`.
pub(crate) fn block_terminal_stop() {
    // @SAFETY The calls initialize the local signal set and update the calling thread's mask only
    unsafe {
        let mut signals: libc::sigset_t = mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGTTIN);
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, ptr::null_mut());
    }
}

fn set_handler(signal: libc::c_int, flags: libc::c_int) -> io::Result<()> {
    // @SAFETY A zeroed `sigaction` is valid for integer fields, `record_signal_and_wake` matches the standard handler
    // signature without `SA_SIGINFO`, and `sigaction` accesses only the local `action` struct
    let status = unsafe {
        let mut action: libc::sigaction = mem::zeroed();
        action.sa_sigaction = record_signal_and_wake as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART | flags;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(signal, &action, ptr::null_mut())
    };
    match status {
        0 => Ok(()),
        _ => Err(io::Error::last_os_error()),
    }
}

// Publish the signal bit before writing the wake byte so the reader observes it immediately on wakeup
// @SAFETY The handler interrupts a thread at any point, so it calls only async-signal-safe `write` and restores
// the interrupted thread's `errno`
extern "C" fn record_signal_and_wake(signal: libc::c_int) {
    let bit = match signal {
        libc::SIGHUP => RELOAD_BIT,
        libc::SIGUSR1 => STATUS_BIT,
        _ => STOP_BIT,
    };
    PENDING_SIGNALS.fetch_or(bit, Ordering::SeqCst);
    unsafe {
        #[cfg(target_os = "linux")]
        let errno = libc::__errno_location();
        #[cfg(target_os = "macos")]
        let errno = libc::__error();
        let interrupted = *errno;
        libc::write(WAKE_WRITER.load(Ordering::SeqCst), [0u8].as_ptr().cast(), 1);
        *errno = interrupted;
    }
}
