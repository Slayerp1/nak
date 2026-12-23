//! Runs the SDK on the CPU of the Host in a test of the Host, over a buffer of the Host that stands for the memory of a
//! guest. Only test builds turn on the `host-sim` feature, so a `.nak` build does not hold this module.

use core::sync::atomic::{AtomicUsize, Ordering};

use nak_abi::queue::Sqe;

pub(crate) static GUEST_MEMORY: AtomicUsize = AtomicUsize::new(0);

/// Points guest address 0 at `base`, the first byte of the buffer that stands for the memory of the guest.
pub fn set_guest_memory(base: usize) {
    GUEST_MEMORY.store(base, Ordering::Relaxed);
}

/// Clears the statics of the SDK as a guest that starts holds them, the slots, the blocks and the hooks of `net` included.
pub fn reset_statics() {
    crate::HEAP_USED.store(0, Ordering::Relaxed);
    crate::FRAME_GEN.store(0, Ordering::Relaxed);
    // @SAFETY A test of the Host holds its own lock over the statics of the SDK
    unsafe { (&raw mut crate::USER_PALETTES).write(None) };
    crate::net::reset_statics();
    crate::log::reset_statics();
}

/// Copies the `Sqe`s the last frame published into `out` and returns their count. `write_sqe_list` names the list by
/// the address of a static of the SDK, which lies in the memory of the Host here, so a test of the Host copies the list
/// into its guest memory before Pass 0 reads it.
pub fn copy_sqe_list(count: u16, out: &mut [Sqe]) -> usize {
    crate::net::copy_sqe_list(count, out)
}
