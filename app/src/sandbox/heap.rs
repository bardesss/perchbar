//! The JS heap of one run: enforces the memory limit and remembers when it
//! was hit.

use std::ptr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;

use rquickjs::allocator::{Allocator, RustAllocator};

/// Bytes `RustAllocator` keeps in front of each block.
const BLOCK_OVERHEAD: usize = 8;

/// An allocator that refuses to grow past `limit` bytes.
///
/// The engine has a limit of its own, but does not tell when it was hit. At
/// the limit it often has no room left to build its "out of memory" error
/// either, and then throws `null` or an error without a message. `refused`
/// tells those apart from what a widget throws itself.
pub(super) struct LimitedHeap {
    limit: usize,
    used: usize,
    refused: Arc<AtomicBool>,
}

impl LimitedHeap {
    /// `refused` is set once an allocation did not fit.
    pub(super) fn new(limit: usize, refused: Arc<AtomicBool>) -> LimitedHeap {
        LimitedHeap {
            limit,
            used: 0,
            refused,
        }
    }

    /// Whether `size` more bytes fit next to the `used` bytes.
    fn fits(&self, used: usize, size: usize) -> bool {
        size.checked_add(BLOCK_OVERHEAD)
            .and_then(|size| size.checked_add(used))
            .is_some_and(|total| total <= self.limit)
    }

    fn refuse(&self) -> *mut u8 {
        self.refused.store(true, Ordering::Relaxed);
        ptr::null_mut()
    }

    /// Counts a new block, or records that the system had no memory for it.
    fn count(&mut self, block: *mut u8) -> *mut u8 {
        if block.is_null() {
            return self.refuse();
        }
        // SAFETY: `block` is a live block that `RustAllocator` just returned.
        self.used += unsafe { size_of_block(block) };
        block
    }
}

/// SAFETY: `block` must be a live block from `RustAllocator`.
unsafe fn size_of_block(block: *mut u8) -> usize {
    RustAllocator::usable_size(block) + BLOCK_OVERHEAD
}

// SAFETY: every block comes from `RustAllocator`, which meets the contract;
// this only counts bytes and returns null for blocks that do not fit.
unsafe impl Allocator for LimitedHeap {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.fits(self.used, size) {
            return self.refuse();
        }
        let block = RustAllocator.alloc(size);
        self.count(block)
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        let fits = count
            .checked_mul(size)
            .is_some_and(|total| self.fits(self.used, total));
        if !fits {
            return self.refuse();
        }
        let block = RustAllocator.calloc(count, size);
        self.count(block)
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        self.used -= size_of_block(ptr);
        RustAllocator.dealloc(ptr);
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        let others = self.used - size_of_block(ptr);
        if !self.fits(others, new_size) {
            return self.refuse();
        }
        let block = RustAllocator.realloc(ptr, new_size);
        if block.is_null() {
            // The old block is still there and still counted.
            return self.refuse();
        }
        self.used = others;
        self.count(block)
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        RustAllocator::usable_size(ptr)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_what_does_not_fit_and_counts_what_is_freed() {
        let refused = Arc::new(AtomicBool::new(false));
        let mut heap = LimitedHeap::new(1000, refused.clone());
        let first = heap.alloc(400);
        assert!(!first.is_null());
        // SAFETY: `first` is live and is not used after it is resized.
        let first = unsafe { heap.realloc(first, 800) };
        assert!(!first.is_null());
        assert_eq!(heap.used, 808);
        assert!(!refused.load(Ordering::Relaxed));

        assert!(heap.alloc(400).is_null());
        assert!(refused.swap(false, Ordering::Relaxed));
        assert!(heap.calloc(usize::MAX, 2).is_null());
        assert!(refused.swap(false, Ordering::Relaxed));
        // SAFETY: a refused resize leaves `first` alive.
        assert!(unsafe { heap.realloc(first, 2000) }.is_null());
        assert!(refused.swap(false, Ordering::Relaxed));
        assert_eq!(heap.used, 808);

        // SAFETY: `first` and `second` are live and freed once.
        unsafe { heap.dealloc(first) };
        assert_eq!(heap.used, 0);
        let second = heap.calloc(100, 4);
        assert!(!second.is_null());
        unsafe { heap.dealloc(second) };
        assert_eq!(heap.used, 0);
        assert!(!refused.load(Ordering::Relaxed));
    }
}
