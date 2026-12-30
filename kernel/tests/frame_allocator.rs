// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Y4 contributors

//! Hosted backend for the actual allocator and mapping guards. Record each
//! operation so cleanup tests detect a missing syscall or a second attempt.

use super::{Error, FrameAllocator, WORDS_PER_FRAME};
use std::cell::{Cell, RefCell, UnsafeCell};

const START: usize = 100;

#[derive(Debug, PartialEq, Eq)]
enum Call {
    Retype(usize),
    Map(usize),
    Unmap(usize),
    Delete(usize),
}

use Call::{Delete, Map, Retype, Unmap};

#[derive(Default)]
pub(super) struct Backend {
    pages: [Page; 2],
    calls: RefCell<Vec<Call>>,
    map_error: Cell<usize>,
    unmap_error: Cell<usize>,
    delete_error: Cell<usize>,
}

// Preserve pointer provenance in the host test. The allocator borrow keeps
// the page storage stationary until all handles have been released.
struct Page(UnsafeCell<[usize; WORDS_PER_FRAME]>);

impl Default for Page {
    fn default() -> Self {
        Self(UnsafeCell::new([0; WORDS_PER_FRAME]))
    }
}

impl Backend {
    pub(super) fn retype(&self, _: usize, slot: usize) -> usize {
        self.calls.borrow_mut().push(Retype(slot));
        0
    }

    pub(super) fn map(&self, slot: usize) -> Result<*mut usize, usize> {
        self.calls.borrow_mut().push(Map(slot));
        match self.map_error.get() {
            0 => Ok(self.pages[slot - START].0.get().cast()),
            code => Err(code),
        }
    }

    pub(super) fn unmap(&self, slot: usize) -> usize {
        self.calls.borrow_mut().push(Unmap(slot));
        self.unmap_error.get()
    }

    pub(super) fn delete(&self, slot: usize) -> usize {
        self.calls.borrow_mut().push(Delete(slot));
        self.delete_error.get()
    }
}

fn allocator() -> FrameAllocator<'static> {
    FrameAllocator::new(Backend::default(), 94, &[13, 13], START, START + 2).unwrap()
}

#[test]
fn independent_pages_and_remap() {
    let pool = allocator();
    assert_eq!(pool.region_count(), 2);
    let mut a = pool.allocate().unwrap().map().unwrap();
    let mut b = pool.allocate().unwrap().map().unwrap();
    assert_eq!(pool.allocate().err(), Some(Error::NoSlot));
    let last = WORDS_PER_FRAME - 1;
    a.write_word(0, 11).unwrap();
    a.write_word(last, 12).unwrap();
    b.write_word(0, 21).unwrap();
    b.write_word(last, 22).unwrap();
    let a = a.unmap().unwrap().map().unwrap();
    assert_eq!((a.read_word(0), a.read_word(last)), (Ok(11), Ok(12)));
    a.unmap().unwrap().free().unwrap();
    assert_eq!((b.read_word(0), b.read_word(last)), (Ok(21), Ok(22)));
    let reused = pool.allocate().unwrap();
    assert_eq!(reused.slot(), START);
    // Slot reuse is independent of parent exhaustion. One sibling remains.
    assert_eq!(reused.source(), 95);
}

#[test]
fn rejects_out_of_page_indices_before_pointer_arithmetic() {
    let pool = allocator();
    let mut page = pool.allocate().unwrap().map().unwrap();
    for index in [WORDS_PER_FRAME, usize::MAX] {
        assert_eq!(page.read_word(index), Err(Error::WordOutOfRange));
        assert_eq!(page.write_word(index, 7), Err(Error::WordOutOfRange));
    }
    assert_eq!(page.read_word(0), Ok(0));
}

#[test]
fn implicit_and_explicit_cleanup_run_exactly_once() {
    let pool = allocator();
    drop(pool.allocate().unwrap());
    drop(pool.allocate().unwrap().map().unwrap());
    pool.allocate()
        .unwrap()
        .map()
        .unwrap()
        .unmap()
        .unwrap()
        .free()
        .unwrap();
    assert_eq!(
        *pool.backend.calls.borrow(),
        [
            Retype(100),
            Delete(100),
            Retype(100),
            Map(100),
            Unmap(100),
            Delete(100),
            Retype(100),
            Map(100),
            Unmap(100),
            Delete(100),
        ]
    );
}

#[test]
fn map_failure_only_deletes_the_capability() {
    let pool = allocator();
    pool.backend.map_error.set(6);
    assert_eq!(pool.allocate().unwrap().map().err(), Some(Error::Map(6)));
    assert_eq!(
        *pool.backend.calls.borrow(),
        [Retype(100), Map(100), Delete(100)]
    );
    assert_eq!(pool.allocate().unwrap().slot(), START);
}

#[test]
fn unmap_failure_still_deletes_once() {
    let pool = allocator();
    pool.backend.unmap_error.set(3);
    let page = pool.allocate().unwrap().map().unwrap();
    assert_eq!(page.unmap().err(), Some(Error::Unmap(3)));
    assert_eq!(
        *pool.backend.calls.borrow(),
        [Retype(100), Map(100), Unmap(100), Delete(100)]
    );
}

#[test]
fn failed_cleanup_quarantines_slot_and_parent() {
    let pool = allocator();
    pool.backend.unmap_error.set(3);
    pool.backend.delete_error.set(5);
    let page = pool.allocate().unwrap().map().unwrap();
    assert_eq!(page.unmap().err(), Some(Error::Delete(5)));
    assert_eq!(
        *pool.backend.calls.borrow(),
        [Retype(100), Map(100), Unmap(100), Delete(100)]
    );
    let next = pool.allocate().unwrap();
    assert_eq!((next.slot(), next.source()), (101, 95));
}
