//! Free-list heap shared by the kernel and host tests.
//!
//! Arenas are caller-owned, 16-byte aligned byte ranges. The allocator keeps a
//! single address-ordered free list across all arenas and coalesces adjacent
//! blocks, including blocks from physically adjacent arenas. Payload pointers
//! are 16-byte aligned; layouts requesting a larger alignment are rejected so
//! that the header stays a fixed 16 bytes.

use core::{alloc::Layout, mem::size_of, ptr};

#[repr(C)]
struct Block {
    size: usize,
    next: *mut Block,
}

const HEADER: usize = size_of::<Block>();
const MIN_BLOCK: usize = HEADER + 16;
const ALIGN: usize = 16;

/// Address-ordered free-list allocator over caller-provided arenas.
pub struct Heap {
    head: *mut Block,
    arena_count: usize,
    capacity: usize,
}

// SAFETY: `Heap` owns the arenas and serializes access through the kernel's
// interrupt-safe lock; the raw free list is never shared without that lock.
unsafe impl Send for Heap {}

impl Heap {
    pub const fn new() -> Self {
        Self {
            head: ptr::null_mut(),
            arena_count: 0,
            capacity: 0,
        }
    }

    /// Registers one arena. On error the heap is unchanged.
    ///
    /// # Safety
    /// `memory..memory + len` must be exclusively owned by the caller, mapped
    /// writable for the lifetime of the heap, and not used by anything else.
    pub unsafe fn add_arena(&mut self, memory: *mut u8, len: usize) -> Result<(), &'static str> {
        if memory.is_null() || memory as usize % ALIGN != 0 || len < MIN_BLOCK || len % ALIGN != 0 {
            return Err("invalid heap arena");
        }
        let block = memory.cast::<Block>();
        // SAFETY: The caller guarantees exclusive writable ownership of the arena.
        unsafe {
            block.write(Block {
                size: len,
                next: ptr::null_mut(),
            });
            self.insert_sorted(block);
        }
        self.arena_count += 1;
        self.capacity += len;
        Ok(())
    }

    /// Allocates `size` bytes with the requested alignment, or returns null.
    pub fn allocate(&mut self, size: usize, align: usize) -> *mut u8 {
        if align > ALIGN {
            return ptr::null_mut();
        }
        let size = size.max(1);
        let Some(payload) = size.checked_add(ALIGN - 1).map(|v| v & !(ALIGN - 1)) else {
            return ptr::null_mut();
        };
        let Some(total) = payload.checked_add(HEADER) else {
            return ptr::null_mut();
        };

        let mut previous: *mut Block = ptr::null_mut();
        let mut current = self.head;
        while !current.is_null() {
            // SAFETY: The free list only contains live, writable blocks.
            let current_size = unsafe { (*current).size };
            if current_size >= total {
                // SAFETY: Same invariant as above; the node is removed or split.
                unsafe {
                    if current_size - total >= MIN_BLOCK {
                        let rest = current.cast::<u8>().add(total).cast::<Block>();
                        rest.write(Block {
                            size: current_size - total,
                            next: (*current).next,
                        });
                        (*current).size = total;
                        (*current).next = ptr::null_mut();
                        // The remainder already sits at the removed block's
                        // position; the free list stays address-ordered and
                        // coalescing invariant holds because neither neighbour
                        // was adjacent to the original block.
                        if previous.is_null() {
                            self.head = rest;
                        } else {
                            (*previous).next = rest;
                        }
                    } else if previous.is_null() {
                        self.head = (*current).next;
                    } else {
                        (*previous).next = (*current).next;
                    }
                    return current.cast::<u8>().add(HEADER);
                }
            }
            previous = current;
            // SAFETY: Same free-list invariant.
            current = unsafe { (*current).next };
        }
        ptr::null_mut()
    }

    /// Returns a payload obtained from [`Heap::allocate`].
    ///
    /// # Safety
    /// `payload` must come from this heap, must not be freed twice, and must
    /// not be used after this call.
    pub unsafe fn deallocate(&mut self, payload: *mut u8) {
        if payload.is_null() {
            return;
        }
        // SAFETY: The caller guarantees `payload` came from this heap.
        let block = unsafe { payload.sub(HEADER) }.cast::<Block>();
        // SAFETY: The caller guarantees the pointer came from this heap.
        unsafe {
            (*block).next = ptr::null_mut();
            self.insert_sorted(block);
        }
    }

    pub fn arena_count(&self) -> usize {
        self.arena_count
    }

    pub fn capacity(&self) -> usize {
        self.capacity
    }

    /// Total free bytes currently on the list, including block headers.
    ///
    /// The stability soak compares this before and after a run so any leaked
    /// allocation shows up as a shrinking free pool.
    pub fn free_bytes(&self) -> usize {
        let mut total = 0usize;
        let mut current = self.head;
        while !current.is_null() {
            // SAFETY: Walking the live free list, which this heap owns.
            unsafe {
                total += (*current).size;
                current = (*current).next;
            }
        }
        total
    }

    /// # Safety
    /// `block` must be a whole free block not already on the list.
    unsafe fn insert_sorted(&mut self, block: *mut Block) {
        let mut previous: *mut Block = ptr::null_mut();
        let mut current = self.head;
        while !current.is_null() && (current as usize) < (block as usize) {
            previous = current;
            // SAFETY: Walking the live free list.
            current = unsafe { (*current).next };
        }
        // SAFETY: `block` is exclusively owned by the caller of this method.
        unsafe {
            (*block).next = current;
            if previous.is_null() {
                self.head = block;
            } else {
                (*previous).next = block;
            }
            // Merge with the following neighbour when physically adjacent.
            if !current.is_null() && block as usize + (*block).size == current as usize {
                (*block).size += (*current).size;
                (*block).next = (*current).next;
            }
            // Merge with the preceding neighbour when physically adjacent.
            if !previous.is_null() && previous as usize + (*previous).size == block as usize {
                (*previous).size += (*block).size;
                (*previous).next = (*block).next;
            }
        }
    }
}

impl Default for Heap {
    fn default() -> Self {
        Self::new()
    }
}

/// Allocates a layout from a heap, returning a non-null pointer when possible.
pub fn allocate_layout(heap: &mut Heap, layout: Layout) -> *mut u8 {
    heap.allocate(layout.size(), layout.align())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[repr(align(4096))]
    struct Arena<const N: usize>([u8; N]);

    #[test]
    fn allocates_aligned_non_overlapping_blocks() {
        let mut arena = Arena::<4096>([0; 4096]);
        let mut heap = Heap::new();
        let base = arena.0.as_mut_ptr();
        unsafe { heap.add_arena(base, arena.0.len()) }.unwrap();

        let a = heap.allocate(24, 8);
        let b = heap.allocate(24, 8);
        let c = heap.allocate(64, 16);
        assert!(!a.is_null() && !b.is_null() && !c.is_null());
        for pointer in [a, b, c] {
            assert_eq!(pointer as usize % 16, 0);
            assert!(
                (pointer as usize) >= base as usize && (pointer as usize) < base as usize + 4096
            );
        }
        assert_ne!(a, b);
        unsafe {
            a.write_bytes(0xa5, 24);
            b.write_bytes(0x5a, 24);
            c.write_bytes(0xff, 64);
        }
        assert_eq!(heap.arena_count(), 1);
        assert_eq!(heap.capacity(), 4096);
    }

    #[test]
    fn coalesces_neighbours_so_large_requests_succeed() {
        let mut arena = Arena::<256>([0; 256]);
        let mut heap = Heap::new();
        unsafe { heap.add_arena(arena.0.as_mut_ptr(), 256) }.unwrap();

        let a = heap.allocate(48, 8);
        let b = heap.allocate(48, 8);
        assert!(!a.is_null() && !b.is_null());
        // Without coalescing neither the 96-byte gap nor a split remainder can
        // satisfy this request; with coalescing the full arena is available.
        assert!(heap.allocate(160, 8).is_null());
        unsafe {
            heap.deallocate(a);
            heap.deallocate(b);
        }
        assert!(!heap.allocate(160, 8).is_null());
    }

    #[test]
    fn reuses_freed_block_and_rejects_large_alignment() {
        let mut arena = Arena::<512>([0; 512]);
        let mut heap = Heap::new();
        unsafe { heap.add_arena(arena.0.as_mut_ptr(), 512) }.unwrap();

        let a = heap.allocate(32, 8);
        unsafe { heap.deallocate(a) };
        assert_eq!(heap.allocate(32, 8), a);
        assert!(heap.allocate(32, 32).is_null());
        assert!(heap.allocate(usize::MAX, 8).is_null());
    }

    #[test]
    fn spans_multiple_arenas_and_merges_adjacent_ones() {
        #[repr(align(4096))]
        struct Pair([u8; 512]);
        let mut pair = Pair([0; 512]);
        let base = pair.0.as_mut_ptr();
        let mut heap = Heap::new();
        unsafe {
            heap.add_arena(base, 256).unwrap();
            heap.add_arena(base.add(256), 256).unwrap();
        }
        assert_eq!(heap.arena_count(), 2);
        // The two halves are physically adjacent, so a 300-byte request fits.
        assert!(!heap.allocate(300, 16).is_null());
    }
}
