// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Y4 contributors

//! Track the boot thread's exclusive use of RAM untypeds for 4 KiB frames.
//!
//! seL4 allocates from a cursor in the parent capability. Deleting one
//! child does not rewind that cursor while any sibling remains. Only the
//! last successful Delete allows the next Retype to start at offset zero.
//! This accounting requires one capability per child and no outside users
//! of these parents. Other object sizes would also require alignment tracking.

use super::Error;
use super::slots::{Slot, Slots};
use core::cell::Cell;
use core::marker::PhantomData;

// At most 256 16-byte descriptors can fit in a 4 KiB BootInfo page.
// Keep the original descriptor indices even for unusable entries.
pub(super) const MAX_REGIONS: usize = 256;
const PAGE_BITS: u8 = 12;

struct Region {
    issued: Cell<usize>,
    // The boot slot bitmap limits simultaneous children to 4096.
    live: Cell<u16>,
    disabled: Cell<bool>,
}

impl Region {
    const fn empty() -> Self {
        Self {
            issued: Cell::new(0),
            live: Cell::new(0),
            disabled: Cell::new(false),
        }
    }

    fn available(&self, size_bits: u8) -> bool {
        if self.disabled.get() || size_bits < PAGE_BITS {
            return false;
        }
        // Initialization bounds the exponent. Count pages directly so
        // neither a byte address nor a physical pointer is needed here.
        self.issued.get() < 1_usize << (size_bits - PAGE_BITS)
    }
}

pub(super) struct Ram<'layout> {
    start: usize,
    // Borrow the compact C snapshot and initialize only the mutable state.
    // A second copy of the full region table would cost 4 KiB of boot stack.
    sizes: &'layout [u8],
    regions: [Region; MAX_REGIONS],
    // Like the slot ledger, this state belongs to the boot thread only.
    _boot_thread: PhantomData<*mut ()>,
}

/// The sole child capability and its parent accounting travel together.
/// Dropping this token cannot release either resource without a Delete.
#[must_use]
pub(super) struct Frame<'a> {
    slot: Slot<'a>,
    parent: &'a Region,
    source: usize,
}

impl<'layout> Ram<'layout> {
    /// Each byte is a size exponent or zero for a filtered descriptor.
    /// The C boundary checks the generated ABI and excludes device memory.
    pub(super) fn new(start: usize, sizes: &'layout [u8], empty_start: usize) -> Option<Self> {
        if start == 0 || sizes.len() > MAX_REGIONS || start.checked_add(sizes.len())? > empty_start
        {
            return None;
        }
        for &bits in sizes {
            if bits != 0 && !(PAGE_BITS..64).contains(&bits) {
                return None;
            }
        }
        Some(Self {
            start,
            sizes,
            regions: [const { Region::empty() }; MAX_REGIONS],
            _boot_thread: PhantomData,
        })
    }

    pub(super) fn region_count(&self) -> usize {
        self.sizes.iter().filter(|&&bits| bits != 0).count()
    }

    /// Prefer the smallest region with room. This preserves larger blocks
    /// for future objects. Equal sizes follow the stable `BootInfo` order.
    pub(super) fn allocate<'a>(
        &'a self,
        slots: &'a Slots,
        retype: impl FnOnce(usize, usize) -> usize,
    ) -> Result<Frame<'a>, Error> {
        let (index, _) = self
            .sizes
            .iter()
            .copied()
            .enumerate()
            .filter(|&(i, bits)| self.regions[i].available(bits))
            .min_by_key(|&(_, bits)| bits)
            .ok_or(Error::NoRam)?;
        let parent = &self.regions[index];
        // The validated range bounds start + index. Check all counters
        // before reserving a slot so exhaustion leaves both ledgers intact.
        let source = self.start + index;
        let issued = parent.issued.get().checked_add(1).ok_or(Error::NoRam)?;
        let live = parent.live.get().checked_add(1).ok_or(Error::NoRam)?;
        let slot = slots.reserve().ok_or(Error::NoSlot)?;
        parent.issued.set(issued);
        parent.live.set(live);
        let error = retype(source, slot.number());
        if error != 0 {
            // The kernel disagreed with our snapshot. Do not delete an
            // unknown occupant or retry from an uncertain parent cursor.
            parent.disabled.set(true);
            return Err(Error::RetypeFailed(error));
        }
        Ok(Frame {
            slot,
            parent,
            source,
        })
    }
}

impl Frame<'_> {
    pub(super) fn number(&self) -> usize {
        self.slot.number()
    }

    pub(super) fn source(&self) -> usize {
        self.source
    }

    /// Consume the child once and update both ledgers from one syscall result.
    pub(super) fn delete(self, delete: impl FnOnce(usize) -> usize) -> usize {
        let error = delete(self.slot.number());
        self.slot.finish(error);
        if error == 0 {
            // Each non-copyable Frame accounts for exactly one live child.
            let remaining = self.parent.live.get() - 1;
            self.parent.live.set(remaining);
            if remaining == 0 {
                self.parent.issued.set(0);
            }
        } else {
            // Other children can still be deleted, but this source stays
            // disabled even if all remaining cleanup calls succeed.
            self.parent.disabled.set(true);
        }
        error
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ok(_: usize, _: usize) -> usize {
        0
    }

    #[test]
    fn rejects_invalid_ranges_and_sizes() {
        assert!(Ram::new(0, &[12], 20).is_none());
        assert!(Ram::new(usize::MAX, &[12], usize::MAX).is_none());
        assert!(Ram::new(19, &[12, 12], 20).is_none());
        assert!(Ram::new(19, &[11], 20).is_none());
        assert!(Ram::new(19, &[64], 20).is_none());
        assert!(Ram::new(19, &[12; MAX_REGIONS + 1], 400).is_none());
        let slots = Slots::new(400, 401).unwrap();
        let empty = Ram::new(19, &[0; MAX_REGIONS], 400).unwrap();
        assert_eq!(empty.allocate(&slots, ok).err(), Some(Error::NoRam));
        assert_eq!(slots.reserve().unwrap().number(), 400);
    }

    #[test]
    fn best_fit_preserves_descriptor_indices_and_falls_back() {
        let slots = Slots::new(100, 104).unwrap();
        let ram = Ram::new(94, &[0, 47, 12, 0, 12], 100).unwrap();
        let first = ram.allocate(&slots, ok).unwrap();
        let second = ram.allocate(&slots, ok).unwrap();
        let third = ram.allocate(&slots, ok).unwrap();
        assert_eq!(
            (first.source(), second.source(), third.source()),
            (96, 98, 95)
        );
        assert_eq!(
            (first.number(), second.number(), third.number()),
            (100, 101, 102)
        );
        assert_eq!(first.delete(|_| 0), 0);
        let again = ram.allocate(&slots, ok).unwrap();
        assert_eq!((again.source(), again.number()), (96, 100));
    }

    #[test]
    fn partial_delete_does_not_rewind_a_full_parent() {
        let slots = Slots::new(100, 103).unwrap();
        let ram = Ram::new(94, &[13], 100).unwrap();
        let a = ram.allocate(&slots, ok).unwrap();
        let b = ram.allocate(&slots, ok).unwrap();
        assert_eq!(a.delete(|_| 0), 0);
        // A slot is available, but seL4 cannot reuse the first page yet.
        assert_eq!(ram.allocate(&slots, ok).err(), Some(Error::NoRam));
        assert_eq!(b.delete(|_| 0), 0);
        let c = ram.allocate(&slots, ok).unwrap();
        let d = ram.allocate(&slots, ok).unwrap();
        assert_eq!((c.number(), d.number()), (100, 101));
    }

    #[test]
    fn slot_exhaustion_does_not_charge_ram() {
        let slots = Slots::new(100, 101).unwrap();
        let ram = Ram::new(94, &[13], 100).unwrap();
        let a = ram.allocate(&slots, ok).unwrap();
        assert_eq!(ram.allocate(&slots, ok).err(), Some(Error::NoSlot));
        assert_eq!(ram.regions[0].issued.get(), 1);
        assert_eq!(a.delete(|_| 0), 0);
        assert_eq!(ram.regions[0].issued.get(), 0);
    }

    #[test]
    fn failed_retype_quarantines_source_and_slot() {
        let slots = Slots::new(100, 102).unwrap();
        let ram = Ram::new(94, &[13, 13], 100).unwrap();
        assert_eq!(
            ram.allocate(&slots, |_, _| 1).err(),
            Some(Error::RetypeFailed(1))
        );
        let b = ram.allocate(&slots, ok).unwrap();
        assert_eq!((b.source(), b.number()), (95, 101));
    }

    #[test]
    fn failed_delete_disables_parent_even_after_sibling_cleanup() {
        let slots = Slots::new(100, 103).unwrap();
        let ram = Ram::new(94, &[14, 14], 100).unwrap();
        let a = ram.allocate(&slots, ok).unwrap();
        let b = ram.allocate(&slots, ok).unwrap();
        assert_eq!(a.delete(|_| 5), 5);
        assert_eq!(b.delete(|_| 0), 0);
        let c = ram.allocate(&slots, ok).unwrap();
        assert_eq!((c.source(), c.number()), (95, 101));
    }
}
