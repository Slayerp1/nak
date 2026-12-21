//! `SIGHUP` forwarding as a readable byte stream, and blocking `SIGTTIN` on the terminal reader thread, on Linux and
//! macOS.

use std::io::{self, Read};
use std::os::fd::IntoRawFd;
use std::os::unix::net::UnixStream;
use std::sync::atomic::{AtomicI32, Ordering};
use std::{mem, ptr};

static SIGNAL_WRITER: AtomicI32 = AtomicI32::new(-1);

/// Replaces the default action of `SIGHUP` (which terminates the process) with a byte write on the returned reader.
/// Signals that arrive between two reads coalesce into one read. Child processes inherit the default action.
pub(crate) fn open_hangup_signal() -> io::Result<Option<Box<dyn Read + Send>>> {
    let (reader, writer) = UnixStream::pair()?;
    // A full socket buffer already holds an unread byte, so dropping a write does not lose the wake.
    writer.set_nonblocking(true)?;
    SIGNAL_WRITER.store(writer.into_raw_fd(), Ordering::SeqCst);
    // @SAFETY A zeroed `sigaction` is valid for its integer fields, `write_hangup_byte` matches the non-`SA_SIGINFO`
    // handler signature, and both calls access only the local `action`.
    let status = unsafe {
        let mut action: libc::sigaction = mem::zeroed();
        action.sa_sigaction = write_hangup_byte as extern "C" fn(libc::c_int) as libc::sighandler_t;
        action.sa_flags = libc::SA_RESTART;
        libc::sigemptyset(&mut action.sa_mask);
        libc::sigaction(libc::SIGHUP, &action, ptr::null_mut())
    };
    match status {
        0 => Ok(Some(Box::new(reader))),
        _ => Err(io::Error::last_os_error()),
    }
}

/// Blocks `SIGTTIN` on the calling thread, which would stop a process that reads its terminal from the background. The
/// read fails with `EIO`.
pub(crate) fn block_terminal_stop() {
    // @SAFETY The calls initialize the local signal set and update the calling thread's mask only.
    unsafe {
        let mut signals: libc::sigset_t = mem::zeroed();
        libc::sigemptyset(&mut signals);
        libc::sigaddset(&mut signals, libc::SIGTTIN);
        libc::pthread_sigmask(libc::SIG_BLOCK, &signals, ptr::null_mut());
    }
}

// @SAFETY The handler interrupts a thread at any point, so it calls only async-signal-safe `write` and restores
// the interrupted thread's `errno`.
extern "C" fn write_hangup_byte(_: libc::c_int) {
    unsafe {
        #[cfg(target_os = "linux")]
        let errno = libc::__errno_location();
        #[cfg(target_os = "macos")]
        let errno = libc::__error();
        let interrupted = *errno;
        libc::write(SIGNAL_WRITER.load(Ordering::SeqCst), [0u8].as_ptr().cast(), 1);
        *errno = interrupted;
    }
}
