// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Y4 contributors

//! One boot-thread ledger for the initially empty `CNode` slots.
//!
//! `BootInfo.empty` describes the initial layout. seL4 does not update it
//! when Retype installs a capability or Delete removes one. All allocations
//! from that range must therefore use the same ledger for its entire lifetime.
//!
//! A clear bit means "available to reserve". A set bit covers both a live
//! reservation and a slot whose cleanup we could not confirm. Neither case
//! permits another reservation, so one bit per slot is sufficient.

use core::cell::Cell;
use core::marker::PhantomData;

// Boot runs before a heap is available. A fixed 512-byte bitmap covers
// the debug kernel's 4096 slots without allocating memory to track them.
const WORDS: usize = 64;
const BITS: usize = u64::BITS as usize;

pub(super) struct Slots {
    // Bit zero represents the first initially empty slot, not CNode slot zero.
    start: usize,
    len: usize,
    // Several live reservations can share one word. Cell lets each one
    // update its own bit through a shared borrow. It provides no atomicity.
    busy: [Cell<u64>; WORDS],
    // Cell rules out Sync but would still allow moving the ledger to a
    // worker. This zero-sized marker also rules out Send. No pointer is stored.
    _boot_thread: PhantomData<*mut ()>,
}

/// A non-copyable reservation. Losing it keeps the slot unavailable.
///
/// The borrow ties the reservation to its original bitmap. There is no
/// automatic release on drop because leaving scope does not tell us whether
/// seL4 removed the capability. Only the caller knows the Delete result.
#[must_use]
pub(super) struct Slot<'a> {
    number: usize,
    word: &'a Cell<u64>,
    mask: u64,
}

impl Slots {
    /// The caller creates exactly one ledger from the validated boot snapshot.
    pub(super) fn new(start: usize, end: usize) -> Option<Self> {
        // The half-open interval [start, end) may be empty. Reject reversed
        // bounds, the null capability and ranges that would need more bits.
        let len = end.checked_sub(start)?;
        if start == 0 || len > WORDS * BITS {
            return None;
        }
        Some(Self {
            start,
            len,
            busy: [const { Cell::new(0) }; WORDS],
            _boot_thread: PhantomData,
        })
    }

    /// Reserve the lowest available slot without issuing a kernel call.
    /// Only the boot thread may run this read-modify-write sequence.
    pub(super) fn reserve(&self) -> Option<Slot<'_>> {
        for (i, word) in self.busy.iter().enumerate() {
            // Counting from the low end, 0b1011 has two trailing ones.
            // Bit 2 is free. A full word returns 64, which must never be
            // used as a shift count for a u64.
            let bit = word.get().trailing_ones() as usize;
            if bit == BITS {
                continue;
            }
            // i < WORDS and bit < BITS bound the offset to 0..4096.
            // The last word may contain unused bits beyond the CNode range.
            let offset = i * BITS + bit;
            if offset >= self.len {
                return None;
            }
            let number = self.start.checked_add(offset)?;
            let mask = 1_u64 << bit;
            word.set(word.get() | mask);
            return Some(Slot { number, word, mask });
        }
        None
    }
}

impl Slot<'_> {
    /// Pass this index to libsel4 only while this reservation is live.
    /// The number alone cannot distinguish successive uses of the same slot.
    pub(super) fn number(&self) -> usize {
        self.number
    }

    /// Consume the reservation with the actual result of `seL4_CNode_Delete`.
    /// Taking `self` prevents a second finish after the slot has been reused.
    pub(super) fn finish(self, delete_error: usize) {
        if delete_error == 0 {
            // Read the current word. Restoring a snapshot from reserve()
            // could accidentally free neighbors allocated in the meantime.
            self.word.set(self.word.get() & !self.mask);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_and_empty_ranges() {
        assert!(Slots::new(0, 1).is_none());
        assert!(Slots::new(9, 8).is_none());
        assert!(Slots::new(1, usize::MAX).is_none());
        assert!(Slots::new(1, 1).unwrap().reserve().is_none());
        let slots = Slots::new(usize::MAX - 1, usize::MAX).unwrap();
        let last = slots.reserve().unwrap();
        assert_eq!(last.number(), usize::MAX - 1);
        assert!(slots.reserve().is_none());
    }

    #[test]
    fn all_bits_and_partial_word() {
        // Cross a word boundary, reproduce the observed QEMU range and
        // fill the entire bitmap. Free one slot with all its neighbors live.
        for count in [1, 63, 64, 65, 3970, WORDS * BITS] {
            let slots = Slots::new(126, 126 + count).unwrap();
            let mut held: Vec<_> = (0..count).map(|_| slots.reserve().unwrap()).collect();
            assert!(slots.reserve().is_none());
            for (i, slot) in held.iter().enumerate() {
                assert_eq!(slot.number(), 126 + i);
            }
            let middle = count / 2;
            held.swap_remove(middle).finish(0);
            let reused = slots.reserve().unwrap();
            assert_eq!(reused.number(), 126 + middle);
            assert!(slots.reserve().is_none());
        }
    }

    #[test]
    fn uncertain_slots_are_quarantined() {
        let slots = Slots::new(20, 23).unwrap();
        // Slot 20 never reached Delete. Slot 21 reached it but failed.
        // Only slot 22 can be returned to the pool.
        {
            let _failed_retype = slots.reserve().unwrap();
        }
        slots.reserve().unwrap().finish(1);
        let last = slots.reserve().unwrap();
        assert_eq!(last.number(), 22);
        last.finish(0);
        assert_eq!(slots.reserve().unwrap().number(), 22);
        assert!(slots.reserve().is_none());
    }
}
