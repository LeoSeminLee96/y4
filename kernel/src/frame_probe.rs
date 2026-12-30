// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 Y4 contributors

//! Boot-time integration checks using only the safe allocator interface.

use super::frames::{Error, Frame, FrameAllocator, WORDS_PER_FRAME};
use super::{debug_put_char, debug_put_decimal, debug_put_hex, debug_put_string, debug_result};

const FIRST: usize = 0x5934_CAFE_1234_ABCD;
const SECOND: usize = 0x55AA_55AA_55AA_55AA;
const LAST: usize = WORDS_PER_FRAME - 1;

fn report(frame: &Frame<'_>) {
    debug_put_string(b"Retype 4 KiB: untyped_slot=");
    debug_put_decimal(frame.source());
    debug_put_string(b" frame_slot=");
    debug_put_decimal(frame.slot());
    debug_put_char(b'\n');
}

fn matches(value: usize, expected: usize) -> bool {
    debug_put_string(b"Readback: 0x");
    debug_put_hex(value);
    debug_put_char(b'\n');
    value == expected
}

fn check(allocator: &FrameAllocator<'_>, start: usize) -> Result<bool, Error> {
    let first = allocator.allocate()?;
    report(&first);
    let source = first.source();
    if first.slot() != start {
        return Ok(false);
    }
    let mut a = first.map()?;
    a.write_word(0, FIRST)?;
    a.write_word(LAST, !FIRST)?;

    match allocator.allocate() {
        Ok(second) => {
            report(&second);
            if second.slot() == start {
                return Ok(false);
            }
            let mut b = second.map()?;
            b.write_word(0, SECOND)?;
            b.write_word(LAST, !SECOND)?;
            // Read the first page after writing both ends of the second.
            // Reusing a single virtual address for both would fail here.
            if !matches(a.read_word(0)?, FIRST) || !matches(a.read_word(LAST)?, !FIRST) {
                return Ok(false);
            }
            // Keep the second mapping live while the first is remapped.
            a = a.unmap()?.map()?;
            if !matches(b.read_word(0)?, SECOND) || !matches(b.read_word(LAST)?, !SECOND) {
                return Ok(false);
            }
            b.unmap()?.free()?;
            debug_put_string(b"Two mapped frames: PASS\n");
        }
        // A minimal machine can still exercise a single frame. The QEMU
        // smoke test requires the two-frame marker as well.
        Err(Error::NoRam | Error::NoSlot) => {}
        Err(error) => return Err(error),
    }
    if !matches(a.read_word(0)?, FIRST) || !matches(a.read_word(LAST)?, !FIRST) {
        return Ok(false);
    }
    a.unmap()?.free()?;

    let again = allocator.allocate()?;
    report(&again);
    if again.slot() != start || again.source() != source {
        return Ok(false);
    }
    let mut page = again.map()?;
    page.write_word(0, !FIRST)?;
    let checked = matches(page.read_word(0)?, !FIRST);
    page.unmap()?.free()?;
    if checked {
        debug_put_string(b"Frame slot reuse: PASS\n");
    }
    Ok(checked)
}

pub(super) fn run(allocator: &FrameAllocator<'_>, start: usize) -> bool {
    match check(allocator, start) {
        Ok(checked) => checked,
        Err(error) => {
            let (message, code): (&[u8], Option<usize>) = match error {
                Error::RetypeFailed(code) => (b"Retype", Some(code)),
                Error::Map(code) => (b"Map", Some(code)),
                Error::Unmap(code) => (b"Unmap", Some(code)),
                Error::Delete(code) => (b"Delete", Some(code)),
                Error::NoRam => (b"No RAM", None),
                Error::NoSlot => (b"No slots", None),
                Error::InvalidLayout => (b"Invalid layout", None),
                Error::WordOutOfRange => (b"Word out of range", None),
            };
            debug_put_string(message);
            if let Some(code) = code {
                debug_result(code);
            } else {
                debug_put_char(b'\n');
            }
            false
        }
    }
}
