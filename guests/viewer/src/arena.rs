//! Global bump allocator for the viewer, backed by one App Heap block that resets for each page.

use core::alloc::{GlobalAlloc, Layout};
use core::ptr;
use core::sync::atomic::{AtomicUsize, Ordering};

use nak_sdk::{MIB, heap_alloc};

pub const ARENA_BYTES: u32 = 46 * MIB;
const ARENA_ALIGN: u32 = 16;

#[global_allocator]
pub static ARENA: Arena = Arena {
    start: AtomicUsize::new(0),
    end: AtomicUsize::new(0),
    limit: AtomicUsize::new(0),
};

pub struct Arena {
    start: AtomicUsize,
    end: AtomicUsize,
    limit: AtomicUsize,
}

impl Arena {
    /// Allocates the backing block from the App Heap on first call and resets the bump pointer to the end of the kept
    /// allocations.
    ///
    /// # Safety
    ///
    /// Every allocation made after the last `keep` must already be dropped.
    pub unsafe fn reset(&self) {
        if self.limit.load(Ordering::Relaxed) == 0
            && let Some(block) = heap_alloc(ARENA_BYTES, ARENA_ALIGN)
        {
            let start = block.expose_provenance();
            self.start.store(start, Ordering::Relaxed);
            self.limit.store(start + ARENA_BYTES as usize, Ordering::Relaxed);
        }
        self.end.store(self.start.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    /// Resets the bump pointer back to the base of the block, clearing kept allocations as well.
    ///
    /// # Safety
    ///
    /// Every allocation in the arena, including kept ones, must already be dropped.
    pub unsafe fn reset_all(&self) {
        let base = self.limit.load(Ordering::Relaxed).saturating_sub(ARENA_BYTES as usize);
        self.start.store(base, Ordering::Relaxed);
        self.end.store(base, Ordering::Relaxed);
    }

    /// Keeps every allocation so far through later resets.
    pub fn keep(&self) {
        self.start.store(self.end.load(Ordering::Relaxed), Ordering::Relaxed);
    }

    fn move_end(&self, end: usize) -> bool {
        let fits = end <= self.limit.load(Ordering::Relaxed);
        if fits {
            self.end.store(end, Ordering::Relaxed);
        }
        fits
    }

    fn is_last(&self, at: *mut u8, layout: Layout) -> bool {
        at.addr() + layout.size() == self.end.load(Ordering::Relaxed)
    }
}

// @SAFETY A guest runs single-threaded. Allocations advance monotonically from `end`, and only the trailing allocation
// can shrink or grow in place, so live allocations never overlap.
unsafe impl GlobalAlloc for Arena {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let at = self.end.load(Ordering::Relaxed).next_multiple_of(layout.align());
        if self.move_end(at.saturating_add(layout.size())) {
            ptr::with_exposed_provenance_mut(at)
        } else {
            ptr::null_mut()
        }
    }

    unsafe fn dealloc(&self, at: *mut u8, layout: Layout) {
        if self.is_last(at, layout) {
            self.move_end(at.addr());
        }
    }

    unsafe fn realloc(&self, at: *mut u8, layout: Layout, size: usize) -> *mut u8 {
        if self.is_last(at, layout) {
            let fits = self.move_end(at.addr().saturating_add(size));
            return if fits { at } else { ptr::null_mut() };
        }
        // @SAFETY `size` paired with `layout.align()` is a valid layout per `GlobalAlloc::realloc`, and the fresh block
        // cannot overlap `at`.
        unsafe {
            let moved = self.alloc(Layout::from_size_align_unchecked(size, layout.align()));
            if !moved.is_null() {
                ptr::copy_nonoverlapping(at, moved, layout.size().min(size));
            }
            moved
        }
    }
}
