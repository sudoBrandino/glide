//! What someone types at the PC's password field passes through the memory of all three programs. Nothing of it
//! stays there: freed memory is wiped, wherever it was used.

use std::alloc::{GlobalAlloc, Layout};
use std::mem::MaybeUninit;
use zeroize::Zeroize;

/// For the whole program, so that no queue and no copy of a message can be forgotten. A block that grows is a new one
/// (that is how `realloc` works where it isn't written here), and the old one is wiped as well.
pub struct Wiping<A>(pub A);

// SAFETY: every call goes to `A` as it came. A block is written to only within its size, before `A` gets it back.
unsafe impl<A: GlobalAlloc> GlobalAlloc for Wiping<A> {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        unsafe { self.0.alloc(l) }
    }
    unsafe fn alloc_zeroed(&self, l: Layout) -> *mut u8 {
        unsafe { self.0.alloc_zeroed(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe {
            std::slice::from_raw_parts_mut(p.cast::<MaybeUninit<u8>>(), l.size()).zeroize();
            self.0.dealloc(p, l);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::alloc::System;
    use std::cell::RefCell;

    /// Keeps the blocks that were given back.
    #[derive(Default)]
    struct Keeps(RefCell<Vec<(*mut u8, Layout)>>);
    // SAFETY: a block goes back to Windows or Linux only once, in `drop`.
    unsafe impl GlobalAlloc for Keeps {
        unsafe fn alloc(&self, l: Layout) -> *mut u8 {
            unsafe { System.alloc(l) }
        }
        unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
            self.0.borrow_mut().push((p, l));
        }
    }
    impl Drop for Keeps {
        fn drop(&mut self) {
            self.0.borrow().iter().for_each(|(p, l)| unsafe { System.dealloc(*p, *l) });
        }
    }

    #[test]
    fn nothing_stays_in_freed_memory() {
        let a = Wiping(Keeps::default());
        let old = Layout::array::<u8>(100).unwrap();
        // SAFETY: each block is used within its size and given back once.
        unsafe {
            let p = a.alloc(old);
            p.write_bytes(b'x', 100);
            let p = a.realloc(p, old, 5000);
            assert_eq!(std::slice::from_raw_parts(p, 100), [b'x'; 100]);
            p.write_bytes(b'x', 5000);
            a.dealloc(p, Layout::array::<u8>(5000).unwrap());
            let kept = a.0 .0.borrow();
            assert_eq!(kept.iter().map(|(_, l)| l.size()).collect::<Vec<_>>(), [100, 5000]);
            assert!(kept.iter().all(|(p, l)| std::slice::from_raw_parts(*p, l.size()).iter().all(|b| *b == 0)));
        }
    }
}
