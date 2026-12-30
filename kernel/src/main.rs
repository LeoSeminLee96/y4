// SPDX-License-Identifier: Apache-2.0
// SPDX-FileCopyrightText: 2026 윤병익 (BYUNG-IK YEUN) and Y4 contributors

//! Y4 root task — Phase B step 5 milestone: `Hello, Y4` on the serial
//! console.
//!
//! Layout:
//!
//! - **`_start`** — claims the initial stack once and calls [`rust_main`].
//! - **[`rust_main`]** — prints boot information and tests frame slot reuse,
//!   then enters an idle loop. The initial task has no caller to return to.
//! - **[`debug_put_char`]** — invokes the seL4 `SysDebugPutChar = -9`
//!   syscall via inline asm.  Available because the kernel was built
//!   with `KernelDebugBuild = ON` and `KernelPrinting = ON`
//!   (`boot/x86_64-debug.cmake`).
//!
//! This is the *first* userland the seL4 base hands control to.  All
//! subsequent Y4 specialization (lease scheduler, capsule init, scheme
//! registry bootstrap) layers on top of this entry point in dependent
//! PRs.

#![no_std]
#![no_main]
#![allow(clippy::missing_safety_doc)]

mod entry;
mod frame_probe;
mod frames;

use core::arch::asm;
use core::panic::PanicInfo;

/// seL4 `SysDebugPutChar` syscall id (from
/// `build/sel4/x86_64-debug/gen_headers/arch/api/syscall.h`).
const SYS_DEBUG_PUT_CHAR: i64 = -9;

// Keep the generated seL4 layout in C. Rust receives only scalar values
// and checks each success flag before interpreting the output words.
unsafe extern "C" {
    fn y4_init_boot_ipc(boot_info: usize) -> bool;
    fn y4_get_empty_slots(
        boot_info: usize,
        start: *mut usize,
        end: *mut usize,
        count: *mut usize,
    ) -> bool;
}

/// Print the greeting and initial capability information, then idle.
unsafe extern "C" fn rust_main(boot_info: usize) -> ! {
    // SAFETY: Only the winner of the entry claim can install the initial
    // thread's TLS block. No IPC-dependent stubs run before this point.
    if !unsafe { y4_init_boot_ipc(boot_info) } {
        debug_put_string(b"Boot IPC initialization failed\n");
        idle();
    }
    debug_put_string(b"Hello, Y4\n");

    debug_put_string(b"BootInfo: 0x");
    debug_put_hex(boot_info);
    debug_put_string(b"\n");

    let (mut start, mut end, mut count) = (0, 0, 0);
    // SAFETY: seL4 maps the BootInfo frame at the address passed to _start.
    // The C helper borrows three distinct output words only for this call.
    let valid =
        unsafe { y4_get_empty_slots(boot_info, &raw mut start, &raw mut end, &raw mut count) };
    if valid {
        debug_put_string(b"BootInfo empty slots: start=");
        debug_put_decimal(start);
        debug_put_string(b" end=");
        debug_put_decimal(end);
        debug_put_string(b" count=");
        debug_put_decimal(count);
        debug_put_char(b'\n');
    } else {
        debug_put_string(b"BootInfo: invalid empty slot range\n");
    }

    if valid && count > 0 {
        let mut sizes = [0; frames::MAX_REGIONS];
        // SAFETY: The sole boot owner controls the initial CNode, RAM
        // untypeds and the virtual pages following the extra BootInfo pages.
        let Ok(allocator) =
            (unsafe { frames::FrameAllocator::from_boot(boot_info, start, end, &mut sizes) })
        else {
            debug_put_string(b"Invalid frame layout\nFrame probe: FAIL\n");
            idle();
        };
        debug_put_string(b"BootInfo RAM regions >= 4 KiB: count=");
        debug_put_decimal(allocator.region_count());
        debug_put_char(b'\n');
        if frame_probe::run(&allocator, start) {
            debug_put_string(b"Frame probe: PASS\n");
        } else {
            debug_put_string(b"Frame probe: FAIL\n");
        }
    } else {
        debug_put_string(b"Retype skipped: need an empty slot\n");
    }

    idle()
}

fn idle() -> ! {
    loop {
        // The root task runs in user mode, where HLT would fault. PAUSE
        // is a spin-loop hint. It does not block this thread or yield to
        // the scheduler. A future event loop should wait on an endpoint.
        unsafe {
            asm!("pause", options(nomem, nostack, preserves_flags));
        }
    }
}

fn debug_result(error: usize) {
    debug_put_string(b" error=");
    debug_put_decimal(error);
    debug_put_char(b'\n');
}

/// Issue one `seL4_DebugPutChar` syscall.
#[inline]
fn debug_put_char(c: u8) {
    unsafe {
        asm!(
            "mov r12, rsp",
            "syscall",
            "mov rsp, r12",
            in("rdx") SYS_DEBUG_PUT_CHAR,
            in("rdi") u64::from(c),
            in("rsi") 0_u64,
            out("rcx") _,
            out("r11") _,
            out("r12") _,
            options(nostack, preserves_flags),
        );
    }
}

fn debug_put_string(s: &[u8]) {
    for &b in s {
        debug_put_char(b);
    }
}

fn debug_put_hex(value: usize) {
    let hex = b"0123456789ABCDEF";

    for i in (0..16).rev() {
        let digit = (value >> (i * 4)) & 0xF;
        debug_put_char(hex[digit]);
    }
}

fn debug_put_decimal(value: usize) {
    if value >= 10 {
        debug_put_decimal(value / 10);
    }
    debug_put_char(b"0123456789"[value % 10]);
}

/// Panic handler — print marker + halt.
#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    debug_put_string(b"\n[y4-roottask] PANIC\n");
    idle()
}
