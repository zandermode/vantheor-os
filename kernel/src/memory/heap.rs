//! Kernel global allocator backed by 4 KiB physical frames.

use core::{
    alloc::{GlobalAlloc, Layout},
    ptr,
};

use vantheor_memory::heap::Heap;

use crate::sync::IrqLock;

const ARENA_SIZE: usize = 4096;

static HEAP: IrqLock<Heap> = IrqLock::new(Heap::new());

pub struct KernelHeap;

#[global_allocator]
static ALLOCATOR: KernelHeap = KernelHeap;

unsafe impl GlobalAlloc for KernelHeap {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        let mut heap = HEAP.lock();
        loop {
            let pointer = heap.allocate(layout.size(), layout.align());
            if !pointer.is_null() {
                return pointer;
            }
            // A request larger than one 4 KiB arena needs several adjacent
            // frames; the pool hands out the lowest free frame, so growing in
            // this loop coalesces them. The loop stops when frames run out.
            if grow(&mut heap).is_err() {
                return ptr::null_mut();
            }
        }
    }

    unsafe fn dealloc(&self, pointer: *mut u8, _layout: Layout) {
        // SAFETY: The caller passes a live pointer from `alloc` exactly once.
        unsafe { HEAP.lock().deallocate(pointer) };
    }
}

fn grow(heap: &mut Heap) -> Result<(), &'static str> {
    let frame = crate::memory::allocate_frame()?;
    let address = frame.address();
    // SAFETY: The frame is exclusively owned, identity mapped writable, and is
    // never released while the heap references it.
    unsafe { heap.add_arena(address as *mut u8, ARENA_SIZE) }
}

/// Pre-allocates the first arena and runs a real allocation/free/reuse test.
///
/// Returns `(arenas, capacity_bytes)` after the self-test.
pub fn init() -> Result<(usize, usize), &'static str> {
    {
        let mut heap = HEAP.lock();
        if heap.arena_count() == 0 {
            grow(&mut heap)?;
        }
    }

    let layout = Layout::from_size_align(64, 8).map_err(|_| "invalid self-test layout")?;
    // SAFETY: The global allocator is installed and initialized with one arena.
    let first = unsafe { ALLOCATOR.alloc(layout) };
    if first.is_null() {
        return Err("heap self-test allocation failed");
    }
    // SAFETY: `first` is a valid 64-byte allocation.
    let verified = unsafe {
        ptr::write_bytes(first, 0xa5, 64);
        (0..64).all(|index| ptr::read_volatile(first.add(index)) == 0xa5)
    };
    // SAFETY: The pointer came from `ALLOCATOR.alloc` with the same layout.
    unsafe { ALLOCATOR.dealloc(first, layout) };

    // SAFETY: Allocation after freeing must succeed and reuse the block.
    let reused = unsafe { ALLOCATOR.alloc(layout) };
    let reuse_ok = reused == first;
    // SAFETY: The pointer came from `ALLOCATOR.alloc` with the same layout.
    unsafe { ALLOCATOR.dealloc(reused, layout) };

    if !verified || !reuse_ok {
        return Err("heap write or block reuse self-test failed");
    }
    let heap = HEAP.lock();
    Ok((heap.arena_count(), heap.capacity()))
}

/// Snapshot `(arenas, capacity, free)` used by the long-run stability soak.
///
/// `capacity - free` is the live heap footprint; a soak that allocates and
/// releases identical blocks must end with the same footprint.
pub fn stats() -> (usize, usize, usize) {
    let heap = HEAP.lock();
    (heap.arena_count(), heap.capacity(), heap.free_bytes())
}
