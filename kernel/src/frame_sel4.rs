// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Y4 contributors

//! The only production bridge from the frame allocator to libsel4.

use super::{Error, FrameAllocator, MAX_REGIONS};

unsafe extern "C" {
    fn y4_ram_layout(
        boot_info: usize,
        sizes: *mut u8,
        capacity: usize,
        start: *mut usize,
        length: *mut usize,
    ) -> bool;
    fn y4_retype_frame(boot_info: usize, untyped_slot: usize, frame_slot: usize) -> usize;
    fn y4_map_frame(boot_info: usize, frame_slot: usize, vaddr: *mut usize) -> usize;
    fn y4_unmap_frame(boot_info: usize, frame_slot: usize) -> usize;
    fn y4_delete_frame(boot_info: usize, frame_slot: usize) -> usize;
}

pub(super) struct Backend {
    boot: usize,
}

impl<'layout> FrameAllocator<'layout> {
    /// # Safety
    ///
    /// Call once on the initial thread after TLS installation. Keep the
    /// mapped `BootInfo`, untyped parents and initially empty slots exclusive.
    /// Reserve one virtual page per slot after the extra boot pages. No other
    /// code may create or remove mappings in that range.
    pub(crate) unsafe fn from_boot(
        boot: usize,
        start: usize,
        end: usize,
        sizes: &'layout mut [u8; MAX_REGIONS],
    ) -> Result<Self, Error> {
        let (mut base, mut length) = (0, 0);
        // SAFETY: The C helper checks capacity before writing. All outputs
        // are disjoint and remain live for the duration of the call.
        if !unsafe {
            y4_ram_layout(
                boot,
                sizes.as_mut_ptr(),
                sizes.len(),
                &raw mut base,
                &raw mut length,
            )
        } {
            return Err(Error::InvalidLayout);
        }
        let layout = sizes.get(..length).ok_or(Error::InvalidLayout)?;
        Self::new(Backend { boot }, base, layout, start, end)
    }
}

impl Backend {
    pub(super) fn retype(&self, source: usize, slot: usize) -> usize {
        // SAFETY: Allocation reserves both resources before invoking Retype.
        unsafe { y4_retype_frame(self.boot, source, slot) }
    }

    pub(super) fn map(&self, slot: usize) -> Result<*mut usize, usize> {
        let mut addr = 0;
        // SAFETY: The caller owns this unmapped frame. The C helper bounds
        // the slot offset and the complete writable page before Page_Map.
        let code = unsafe { y4_map_frame(self.boot, slot, &raw mut addr) };
        if code != 0 {
            return Err(code);
        }
        Ok(core::ptr::without_provenance_mut(addr))
    }

    pub(super) fn unmap(&self, slot: usize) -> usize {
        // SAFETY: The mapping guard no longer permits any memory accesses.
        unsafe { y4_unmap_frame(self.boot, slot) }
    }

    pub(super) fn delete(&self, slot: usize) -> usize {
        // SAFETY: The allocator owns the only capability and consumes its
        // handle before recording whether this slot can be reused.
        unsafe { y4_delete_frame(self.boot, slot) }
    }
}
