// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Y4 contributors

//! Reusable 4 KiB frame allocator for the initial thread.
//!
//! An unmapped frame owns the capability. Mapping moves that owner into
//! a guard, so safe code cannot free the frame while using its virtual page.
//! Explicit cleanup reports errors. Drop also attempts cleanup on early
//! returns. The slot and RAM ledgers quarantine uncertain kernel state.

#[path = "slots.rs"]
mod slots;
#[path = "untyped.rs"]
mod untyped;

#[cfg(not(test))]
#[path = "frame_sel4.rs"]
mod backend;
#[cfg(test)]
#[path = "../tests/frame_allocator.rs"]
mod backend;

use backend::Backend;
use slots::Slots;
use untyped::Ram;

pub(crate) const PAGE_BYTES: usize = 4096;
pub(crate) const WORDS_PER_FRAME: usize = PAGE_BYTES / size_of::<usize>();
#[cfg(not(test))]
pub(crate) const MAX_REGIONS: usize = untyped::MAX_REGIONS;

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Error {
    InvalidLayout,
    NoRam,
    NoSlot,
    RetypeFailed(usize),
    Map(usize),
    Unmap(usize),
    Delete(usize),
    WordOutOfRange,
}

pub(crate) struct FrameAllocator<'layout> {
    ram: Ram<'layout>,
    slots: Slots,
    backend: Backend,
}

impl<'layout> FrameAllocator<'layout> {
    fn new(
        backend: Backend,
        base: usize,
        sizes: &'layout [u8],
        start: usize,
        end: usize,
    ) -> Result<Self, Error> {
        Ok(Self {
            ram: Ram::new(base, sizes, start).ok_or(Error::InvalidLayout)?,
            slots: Slots::new(start, end).ok_or(Error::InvalidLayout)?,
            backend,
        })
    }

    pub(crate) fn region_count(&self) -> usize {
        self.ram.region_count()
    }

    /// Each returned frame borrows this allocator. Its ledgers cannot move
    /// or disappear while a frame or mapping is live.
    pub(crate) fn allocate(&self) -> Result<Frame<'_>, Error> {
        let child = self.ram.allocate(&self.slots, |source, slot| {
            self.backend.retype(source, slot)
        })?;
        Ok(Frame {
            child: Some(child),
            backend: &self.backend,
        })
    }
}

#[must_use]
pub(crate) struct Frame<'a> {
    // Taking the child hands cleanup to exactly one path, even if Delete
    // fails. A retry by Drop could otherwise affect a later slot occupant.
    child: Option<untyped::Frame<'a>>,
    backend: &'a Backend,
}

impl<'a> Frame<'a> {
    fn child(&self) -> &untyped::Frame<'a> {
        self.child.as_ref().expect("live frame owns a child")
    }

    /// Diagnostic identifiers only. Neither number extends the frame lifetime.
    pub(crate) fn slot(&self) -> usize {
        self.child().number()
    }

    pub(crate) fn source(&self) -> usize {
        self.child().source()
    }

    /// Consume this handle. On failure the original cap is still live, so
    /// delete it before returning. Cleanup failure takes precedence.
    pub(crate) fn map(self) -> Result<MappedFrame<'a>, Error> {
        match self.backend.map(self.slot()) {
            Ok(base) => Ok(MappedFrame {
                owner: Some(self),
                base,
            }),
            Err(code) => {
                self.free()?;
                Err(Error::Map(code))
            }
        }
    }

    fn release(&mut self) -> Result<(), Error> {
        if let Some(child) = self.child.take() {
            let code = child.delete(|slot| self.backend.delete(slot));
            if code != 0 {
                return Err(Error::Delete(code));
            }
        }
        Ok(())
    }

    pub(crate) fn free(mut self) -> Result<(), Error> {
        self.release()
    }
}

impl Drop for Frame<'_> {
    fn drop(&mut self) {
        let _ = self.release();
    }
}

/// The virtual address stays private. Only this type offers memory access.
#[must_use]
pub(crate) struct MappedFrame<'a> {
    owner: Option<Frame<'a>>,
    base: *mut usize,
}

impl<'a> MappedFrame<'a> {
    fn word(&self, index: usize) -> Result<*mut usize, Error> {
        if index >= WORDS_PER_FRAME {
            return Err(Error::WordOutOfRange);
        }
        // The backend checks the whole page before mapping. Use wrapping_add
        // because the real mapping lies outside Rust-managed allocations.
        Ok(self.base.wrapping_add(index))
    }

    pub(crate) fn write_word(&mut self, index: usize, value: usize) -> Result<(), Error> {
        let word = self.word(index)?;
        // SAFETY: A successful map grants exclusive access to aligned RAM.
        // The checked index selects a complete word in this live mapping.
        unsafe { word.write_volatile(value) };
        Ok(())
    }

    pub(crate) fn read_word(&self, index: usize) -> Result<usize, Error> {
        let word = self.word(index)?;
        // SAFETY: The page is still mapped and the checked word is in bounds.
        // Volatile keeps the actual load. It provides no synchronization.
        Ok(unsafe { word.read_volatile() })
    }

    /// Return ownership for a later remap or explicit free. An unmap error
    /// consumes the handle and still attempts to delete the sole capability.
    pub(crate) fn unmap(mut self) -> Result<Frame<'a>, Error> {
        let frame = self.owner.take().expect("mapping owns a frame");
        let code = frame.backend.unmap(frame.slot());
        if code != 0 {
            frame.free()?;
            return Err(Error::Unmap(code));
        }
        Ok(frame)
    }
}

impl Drop for MappedFrame<'_> {
    fn drop(&mut self) {
        if let Some(frame) = self.owner.take() {
            // Always attempt Delete after Unmap, including on syscall errors.
            // Dropping frame calls release and records any quarantine.
            let _ = frame.backend.unmap(frame.slot());
        }
    }
}
