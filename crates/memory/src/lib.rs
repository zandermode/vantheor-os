#![no_std]

pub mod heap;

use core::ops::Range;

pub const PAGE_SIZE: u64 = 4096;
const FRAMES_PER_WORD: usize = u64::BITS as usize;

/// Ownership of one allocated physical page frame.
///
/// Dropping the token leaves the frame allocated. Return it to the allocator
/// that issued it once all users of the physical memory have released it.
#[derive(Debug)]
#[must_use = "a frame remains allocated until released"]
pub struct Frame {
    address: u64,
}

impl Frame {
    pub fn address(&self) -> u64 {
        self.address
    }

    /// Rebuilds the ownership token for a frame whose physical address is known,
    /// so a kernel that tracks frames by address can still return them.
    ///
    /// # Safety
    /// `address` must name a frame the caller allocated from the allocator the
    /// token is eventually released to, and no other live token may own it.
    pub const unsafe fn from_address(address: u64) -> Self {
        Self { address }
    }
}

/// Tracks 4 KiB frames by physical address, starting from address zero.
///
/// Each bitmap word covers 64 frames. The caller registers only memory it owns
/// and excludes reserved ranges. Independent allocators must manage disjoint
/// physical ranges. Access to a shared allocator requires synchronization by
/// the caller.
pub struct FrameAllocator<const WORDS: usize> {
    usable: [u64; WORDS],
    free: [u64; WORDS],
    usable_count: usize,
    free_count: usize,
    first_candidate_word: usize,
}

impl<const WORDS: usize> FrameAllocator<WORDS> {
    pub const fn new() -> Self {
        Self {
            usable: [0; WORDS],
            free: [0; WORDS],
            usable_count: 0,
            free_count: 0,
            // Counts still identify an empty pool. Zero keeps a static pool in BSS.
            first_candidate_word: 0,
        }
    }

    /// Registers a non-empty, aligned half-open range of owned memory.
    /// On error, the allocator remains unchanged.
    pub fn add_usable(&mut self, physical: Range<u64>) -> Result<(), &'static str> {
        if physical.start >= physical.end {
            return Err("physical range must be non-empty and ordered");
        }
        let page_offset_mask = PAGE_SIZE - 1;
        if physical.start & page_offset_mask != 0 || physical.end & page_offset_mask != 0 {
            return Err("physical range is not page aligned");
        }

        let start = self.frame_index(physical.start)?;
        let last = self.frame_index(physical.end - PAGE_SIZE)?;
        let first_word = start / FRAMES_PER_WORD;
        let last_word = last / FRAMES_PER_WORD;
        let start_bit = start % FRAMES_PER_WORD;
        let last_bit = last % FRAMES_PER_WORD;

        let masks = (first_word..=last_word).map(|word| {
            let lower = if word == first_word {
                u64::MAX << start_bit
            } else {
                u64::MAX
            };
            let upper = if word == last_word {
                u64::MAX >> (FRAMES_PER_WORD - 1 - last_bit)
            } else {
                u64::MAX
            };
            (word, lower & upper)
        });

        if masks
            .clone()
            .any(|(word, mask)| self.usable[word] & mask != 0)
        {
            return Err("physical range overlaps registered memory");
        }
        for (word, mask) in masks {
            self.usable[word] |= mask;
            self.free[word] |= mask;
        }
        let count = last - start + 1;
        self.usable_count += count;
        self.free_count += count;
        self.first_candidate_word = self.first_candidate_word.min(first_word);
        Ok(())
    }

    /// Allocates the lowest free frame from registered memory.
    pub fn allocate(&mut self) -> Option<Frame> {
        if self.free_count == 0 {
            return None;
        }

        for (index, word) in self
            .free
            .iter_mut()
            .enumerate()
            .skip(self.first_candidate_word)
        {
            if *word == 0 {
                continue;
            }
            let bit = word.trailing_zeros() as usize;
            *word &= *word - 1;
            self.free_count -= 1;
            self.first_candidate_word = index + usize::from(*word == 0);
            return Some(Frame {
                address: (index * FRAMES_PER_WORD + bit) as u64 * PAGE_SIZE,
            });
        }
        None
    }

    /// Returns a frame to the allocator that issued it.
    pub fn release(&mut self, frame: Frame) -> Result<(), &'static str> {
        let index = self.frame_index(frame.address)?;
        let word = index / FRAMES_PER_WORD;
        let mask = 1_u64 << (index % FRAMES_PER_WORD);
        if self.usable[word] & mask == 0 {
            return Err("frame is outside registered memory");
        }
        if self.free[word] & mask != 0 {
            return Err("frame is already free");
        }
        self.free[word] |= mask;
        self.free_count += 1;
        self.first_candidate_word = self.first_candidate_word.min(word);
        Ok(())
    }

    pub fn free_count(&self) -> usize {
        self.free_count
    }

    pub fn usable_count(&self) -> usize {
        self.usable_count
    }

    fn frame_index(&self, address: u64) -> Result<usize, &'static str> {
        let index = usize::try_from(address / PAGE_SIZE)
            .map_err(|_| "physical address exceeds bitmap capacity")?;
        if index / FRAMES_PER_WORD >= WORDS {
            return Err("physical address exceeds bitmap capacity");
        }
        Ok(index)
    }
}

impl<const WORDS: usize> Default for FrameAllocator<WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pages(frames: Range<u64>) -> Range<u64> {
        frames.start * PAGE_SIZE..frames.end * PAGE_SIZE
    }

    #[test]
    fn allocates_registered_ranges_across_words_and_skips_holes() {
        let mut alloc = FrameAllocator::<3>::new();
        alloc.add_usable(pages(130..132)).unwrap();
        alloc.add_usable(pages(62..66)).unwrap();

        assert_eq!(alloc.usable_count(), 6);
        for expected in [62, 63, 64, 65, 130, 131] {
            assert_eq!(alloc.allocate().unwrap().address(), expected * PAGE_SIZE);
        }
        assert_eq!(alloc.free_count(), 0);
        assert_eq!(alloc.usable_count(), 6);
        assert!(alloc.allocate().is_none());
    }

    #[test]
    fn reuses_a_released_frame_after_exhaustion() {
        let mut alloc = FrameAllocator::<2>::new();
        alloc.add_usable(pages(63..65)).unwrap();
        let first = alloc.allocate().unwrap();
        let second = alloc.allocate().unwrap();
        assert!(alloc.allocate().is_none());

        alloc.release(first).unwrap();
        assert_eq!(alloc.free_count(), 1);
        assert_eq!(alloc.allocate().unwrap().address(), 63 * PAGE_SIZE);
        assert!(alloc.allocate().is_none());
        alloc.release(second).unwrap();
        assert_eq!(alloc.allocate().unwrap().address(), 64 * PAGE_SIZE);
    }

    #[test]
    fn handles_zero_capacity_and_accepts_the_final_frame() {
        let mut empty = FrameAllocator::<0>::new();
        assert!(empty.add_usable(pages(0..1)).is_err());
        assert!(empty.allocate().is_none());

        let mut alloc = FrameAllocator::<1>::new();
        assert!(alloc.add_usable(pages(63..65)).is_err());
        assert!(alloc.add_usable(pages(64..65)).is_err());
        assert_eq!(alloc.usable_count(), 0);
        alloc.add_usable(pages(63..64)).unwrap();
        assert_eq!(alloc.allocate().unwrap().address(), 63 * PAGE_SIZE);
    }

    #[test]
    fn rejects_empty_reversed_and_unaligned_ranges() {
        let mut alloc = FrameAllocator::<2>::new();
        assert!(alloc.add_usable(pages(20..20)).is_err());
        assert!(
            alloc
                .add_usable(Range {
                    start: 2 * PAGE_SIZE,
                    end: PAGE_SIZE
                })
                .is_err()
        );
        assert!(alloc.add_usable(1..PAGE_SIZE).is_err());
        assert!(alloc.add_usable(0..PAGE_SIZE + 1).is_err());
        assert_eq!(alloc.usable_count(), 0);
        assert_eq!(alloc.free_count(), 0);
    }

    #[test]
    fn rejects_overlap_with_allocated_frame_without_partial_registration() {
        let mut alloc = FrameAllocator::<3>::new();
        alloc.add_usable(pages(128..129)).unwrap();
        let high = alloc.allocate().unwrap();
        assert!(alloc.add_usable(pages(63..130)).is_err());
        assert_eq!(alloc.usable_count(), 1);
        assert_eq!(alloc.free_count(), 0);
        alloc.add_usable(pages(63..128)).unwrap();
        alloc.add_usable(pages(129..130)).unwrap();
        assert_eq!(alloc.usable_count(), 67);
        assert_eq!(alloc.free_count(), 66);
        alloc.release(high).unwrap();
        assert_eq!(alloc.free_count(), 67);
    }

    #[test]
    fn rejects_release_outside_registered_allocated_frames() {
        let mut alloc = FrameAllocator::<1>::new();
        alloc.add_usable(pages(2..3)).unwrap();
        assert!(alloc.release(Frame { address: PAGE_SIZE }).is_err());
        assert!(
            alloc
                .release(Frame {
                    address: 2 * PAGE_SIZE
                })
                .is_err()
        );
        assert!(
            alloc
                .release(Frame {
                    address: 64 * PAGE_SIZE
                })
                .is_err()
        );
        assert_eq!(alloc.free_count(), 1);
    }
}
