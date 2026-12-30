<!-- SPDX-License-Identifier: Apache-2.0 -->
<!-- SPDX-FileCopyrightText: 2026 윤병익 (BYUNG-IK YEUN) and Y4 contributors -->

# y4-roottask — Y4 root task

The first userland program seL4 hands control to.  Phase B step 5
milestone: print **`Hello, Y4`** on the serial console. The next line
shows the virtual address of the seL4 BootInfo frame in hexadecimal.
The root task then prints the first empty slot, the exclusive end of
the range and the number of empty slots in decimal. The next line counts
normal RAM regions of at least 4 KiB. The QEMU probe maps two frames,
checks both ends of each page across a remap, then deletes both
and verifies reuse of the original untyped and destination slot. A boot
with room for only one frame still runs the sequential probe. The 512 MiB
QEMU smoke test requires both frames.

This crate is excluded from the main cargo workspace (`Cargo.toml` of
the workspace root, `exclude = ["proofs/verus", "kernel"]`) because it
builds for `x86_64-unknown-none` (bare metal, no `std`) — which would
derail `cargo build --workspace` if it were a member.

## Layout

```
kernel/
├── Cargo.toml                # bare-metal bin, panic=abort
├── .cargo/config.toml        # selects x86_64-unknown-none target + linker flags
├── build.rs                  # builds and links libbootinfo.a with GCC and ar
├── linker.ld                 # link at 0x40_0000, entry _start
├── src/c/bootinfo.c          # BootInfo and seL4 frame operations
├── src/entry.rs              # claim the boot stack before calling Rust
├── src/main.rs               # rust_main and idle loop
├── src/slots.rs              # boot-thread slot reservations and tests
├── src/untyped.rs            # 4 KiB allocation and per-parent accounting
├── src/frames.rs             # FrameAllocator, Frame and MappedFrame
├── src/frame_sel4.rs         # libsel4 adapter and boot initialization
├── src/frame_probe.rs        # integration checks through the safe API
├── tests/frame_allocator.rs  # hosted backend and fault injection
└── tests/boot_ipc.c          # address bounds, IPC isolation and non-owner checks
```

## Build / boot

Run these commands from the repository root on an x86-64 Linux host
with the seL4 build dependencies available. The C helper uses the
headers from the same x86-64 debug build as the boot ISO.

```sh
just sel4-build               # configure and build seL4 for x86_64-debug
just limine-build             # build the bootloader if needed
just roottask-build           # generate libsel4 headers and build the root task
just boot-thread-test         # slot, address, entry and IPC isolation tests
just iso-build                # repacks ISO with the roottask as a multiboot module
just qemu-smoke               # check greeting, slot reuse and frame probe
just qemu-boot                # interactive QEMU
```

## Boot ownership and thread-local storage

The first instruction in `_start` atomically sets a bit with `lock bts`.
Only the caller that observed zero sets up the stack and enters Rust.
Duplicate entries park without touching the stack. The bit stays set on
all outcomes because the initial slot and mapping information goes stale.
The [Coq model](../proofs/coq/theories/Sel4/BootFrame.v) assumes the
instruction is atomic and proves at most one admission.

The initial thread installs its own TLS block using `seL4_SetTLSBase`.
On x86-64, FS:0 holds the thread pointer and FS:-8 holds libsel4's
`__sel4_ipc_buffer`. The linker checks that this is the only TLS word.
Boot frame operations reject other thread pointers before invoking seL4.
This check prevents accidental use within the root task. Threads sharing
a VSpace are still trusted to respect the boot thread's memory.

Future worker TCBs need separate entry points, stacks, TLS blocks and
kernel-configured IPC buffers. Never reuse `_start` or `y4_init_boot_ipc`
to launch a worker. The hosted tests use 32 contenders per test and
replace seL4 calls with traps. The QEMU smoke test exercises the actual
initial thread and syscalls on the single-CPU debug kernel.

## Boot resource lifetime

The boot thread tracks up to 4096 initially empty slots in a 512-byte
bitmap. An oversized range stops the probe. Each reservation borrows
the bitmap and cannot be copied or sent to another thread. Only successful
capability deletion releases its bit. A failed Retype or Delete leaves the
bit set. Construct the allocator once and share it across all allocations.
Its handles borrow the same slot and RAM ledgers.

`allocate()` returns an unmapped `Frame`. Calling `map()` consumes it and
returns a `MappedFrame` with bounded word access. Calling `unmap()` returns
the original frame for remapping or `free()`. A failed Map or Unmap consumes
the handle and attempts Delete. A Delete error takes precedence. Dropping
a handle on early return attempts cleanup without reporting errors.

The untyped manager assumes exclusive use of the initial RAM capabilities,
4 KiB children and one capability per child. It picks the smallest region
with room and breaks ties by slot order. A parent can restart at offset zero
only after its final child is deleted. Retype or Delete failure disables
the affected parent for the rest of the probe.

The C boundary trusts seL4 to supply a mapped BootInfo page. It checks
the adjacent IPC page, CNode bounds, untyped descriptors and room for the
whole mapping below the user limit before accessing the new page.
The model covers protocol states, with the FFI, page tables and hardware
outside its scope.

## seL4 ABI surface used

- **BootInfo** — seL4 passes the frame address in `rdi` on x86-64.
  `_start` preserves it as the first argument to `rust_main`. The C helper
  reads `empty.start` and `empty.end` using the seL4 headers. Check that
  the empty slot line reports `count = end - start`. For the RAM count,
  each non-device descriptor with `sizeBits` from `seL4_PageBits` through
  `seL4_MaxUntypedBits` counts once. Its slot is `untyped.start + i`.
- **`seL4_Untyped_Retype`** — the boot thread supplies
  `BootInfo.ipcBuffer` to the inline libsel4 stubs through TLS. Check
  that the first and last Retype lines report the same `untyped_slot`,
  with `frame_slot` equal to the initial empty `start`.
  On success the destination holds an unmapped frame capability.
  BootInfo is a snapshot and still lists that slot as initially empty.
- **`seL4_X86_Page_Map`** — the allocator reserves one virtual page per
  slot, starting after BootInfo and its `extraBIPages` mappings. The offset
  in pages is `frame_slot - empty.start`. Other VSpace users must leave this
  range free. Map fails if a required page table is missing.
- **`seL4_X86_Page_Unmap` and `seL4_CNode_Delete`** — every successful
  Map is followed by Unmap, even on a readback mismatch. After a successful
  Retype, the probe always attempts to delete the frame cap. Only matching
  data and zero errors throughout produce `Frame probe: PASS`.
  [BootFrame.v](../proofs/coq/theories/Sel4/BootFrame.v) models the
  call ordering and slot state for successful and failed calls.
- **`SysDebugPutChar = -9`** — single byte to serial via `syscall`
  instruction.  Available because `boot/x86_64-debug.cmake` enables
  `KernelDebugBuild` + `KernelPrinting`.

## Known follow-ups

- The root task needs a fault handler endpoint. Phase B step 6
  bootstraps the cap-table to install one.
- `_start` initialises a fixed 16 KiB stack in `.bss`; the lease
  scheduler PR replaces this with a proper TCB-managed stack.
- Allocate missing page tables before using addresses outside the initial
  page table coverage.
