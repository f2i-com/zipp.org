//! The global allocator of `zipp-sandbox`: another allocator, with every block's
//! size reported to the engine.
//!
//! The engine's heap ceiling and its collector are driven by what the allocator
//! has outstanding. Without the reports they only heard of memory between
//! 65,536 instructions, so a loop whose single instructions copy megabytes
//! (`Math.max(...million)`) grew the process until the system refused, whatever
//! ceiling was set.

#![no_std]

use core::alloc::{GlobalAlloc, Layout};
use core::marker::PhantomData;

/// What hears about a block: its old size (0 for a new one) and its new size
/// (0 for a freed one). Called inside the allocator, so it must not allocate.
pub trait Report {
    fn note(old_size: usize, new_size: usize);
}

/// `A`, reporting to `R`.
pub struct Reporting<A, R> {
    inner: A,
    report: PhantomData<fn() -> R>,
}

impl<A, R> Reporting<A, R> {
    pub const fn new(inner: A) -> Self {
        Self { inner, report: PhantomData }
    }
}

// SAFETY: every method forwards its arguments unchanged to `A`, whose
// `GlobalAlloc` implementation carries the contract, and returns what it
// returned.
unsafe impl<A: GlobalAlloc, R: Report> GlobalAlloc for Reporting<A, R> {
    #[inline]
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { self.inner.alloc(layout) };
        if !p.is_null() {
            R::note(0, layout.size());
        }
        p
    }

    #[inline]
    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        let p = unsafe { self.inner.alloc_zeroed(layout) };
        if !p.is_null() {
            R::note(0, layout.size());
        }
        p
    }

    #[inline]
    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        R::note(layout.size(), 0);
        unsafe { self.inner.dealloc(ptr, layout) }
    }

    #[inline]
    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        let p = unsafe { self.inner.realloc(ptr, layout, new_size) };
        if !p.is_null() {
            R::note(layout.size(), new_size);
        }
        p
    }
}
