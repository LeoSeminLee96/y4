/* SPDX-License-Identifier: Apache-2.0 */
/* SPDX-FileCopyrightText: 2026 윤병익 (BYUNG-IK YEUN) and Y4 contributors */
/* SPDX-FileCopyrightText: 2026 Leo Lee */
#include <stdint.h>
#include <stdbool.h>
#include <stddef.h>
#include <sel4/config.h>
#include <sel4/sel4.h>

#if !defined(CONFIG_LIB_SEL4_USE_THREAD_LOCALS) || !defined(CONFIG_SET_TLS_BASE_SELF)
#error "The x86-64 boot task requires libsel4 TLS and seL4_SetTLSBase"
#endif

LIBSEL4_THREAD_LOCAL seL4_IPCBuffer *__sel4_ipc_buffer;

_Static_assert(seL4_PageBits == 12, "The Rust frame allocator requires 4 KiB pages");

/*
 * The x86-64 thread pointer is &boot_tls.self. FS:0 reads that same
 * pointer and FS:-8 reads the preceding IPC buffer pointer. The linker
 * checks the TLS layout because adding another TLS variable could change
 * the offset expected by libsel4. The info field is ordinary boot state.
 * Only the winner of _start may install this initial thread's block.
 */
static struct {
    seL4_IPCBuffer *ipc;
    void *self;
    const seL4_BootInfo *info;
} boot_tls;

/* Every caller must already have valid TLS. Check the thread pointer
 * first so a worker with its own IPC buffer cannot use the boot snapshot.
 * This catches accidental misuse among trusted threads. A thread sharing
 * the VSpace could still deliberately alter the same memory. */
static bool owns_boot_resources(void)
{
    return __builtin_thread_pointer() == &boot_tls.self && boot_tls.info != NULL &&
           seL4_GetIPCBuffer() == boot_tls.info->ipcBuffer;
}

/* seL4 supplies the mapped BootInfo. On x86-64 the IPC page immediately
 * precedes it. These bounds cannot establish that an arbitrary pointer is mapped. */
static bool valid_boot_address(uintptr_t addr)
{
    return addr > seL4_BootInfoFrameSize && addr % seL4_BootInfoFrameSize == 0 &&
           addr <= seL4_UserTop - seL4_BootInfoFrameSize;
}

bool y4_init_boot_ipc(uintptr_t boot_info)
{
    if (!valid_boot_address(boot_info)) {
        return false;
    }
    const seL4_BootInfo *bi = (const seL4_BootInfo *)boot_info;
    if ((uintptr_t)bi->ipcBuffer != boot_info - seL4_BootInfoFrameSize) {
        return false;
    }

    boot_tls.info = bi;
    boot_tls.self = &boot_tls.self;
    seL4_SetTLSBase((seL4_Word)&boot_tls.self);
    /* The inline syscall has no memory clobber. The compiler barriers
     * keep TLS accesses after the base change and the verification after
     * the store. The atomic entry claim protects boot_tls from concurrent
     * initialization. */
    __asm__ volatile ("" ::: "memory");
    seL4_SetIPCBuffer(bi->ipcBuffer);
    __asm__ volatile ("" ::: "memory");
    return owns_boot_resources() && boot_tls.ipc == bi->ipcBuffer;
}

static bool valid_ranges(const seL4_BootInfo *bi)
{
    /* The order of these short-circuit checks matters. Validate the shift
     * count before computing the CNode size and the endpoints before
     * subtracting unsigned indices. The untyped range must fit both the
     * CNode and the descriptor array embedded in BootInfo. */
    const size_t capacity = sizeof(bi->untypedList) / sizeof(bi->untypedList[0]);
    return bi->initThreadCNodeSizeBits < seL4_WordBits &&
           bi->empty.end == ((uintptr_t)1 << bi->initThreadCNodeSizeBits) &&
           bi->empty.start <= bi->empty.end &&
           bi->untyped.start >= seL4_NumInitialCaps &&
           bi->untyped.start <= bi->untyped.end &&
           bi->untyped.end <= bi->empty.start &&
           bi->untyped.end - bi->untyped.start <= capacity;
}

static bool usable_ram(const seL4_UntypedDesc *desc)
{
    /* sizeBits is a base-2 exponent. A device region can be large enough
     * yet still refer to MMIO, where a test write could affect hardware. */
    return !desc->isDevice && desc->sizeBits >= seL4_PageBits &&
           desc->sizeBits <= seL4_MaxUntypedBits;
}

static bool boot_slot(uintptr_t boot_info, uintptr_t slot)
{
    /* Membership only proves that this slot was empty at boot. The Rust
     * reservation determines who may operate on the current occupant. */
    return owns_boot_resources() && boot_info == (uintptr_t)boot_tls.info &&
           valid_ranges(boot_tls.info) &&
           slot >= boot_tls.info->empty.start && slot < boot_tls.info->empty.end;
}

/*
 * Read the half-open range of empty slots in the initial CNode.
 * The caller owns the BootInfo frame and three distinct output words.
 * Leave all outputs unchanged if validation fails.
 */
bool y4_get_empty_slots(
    uintptr_t boot_info,
    uintptr_t *start,
    uintptr_t *end,
    uintptr_t *count)
{
    const seL4_BootInfo *bi = (const seL4_BootInfo *)boot_info;

    if (!owns_boot_resources() || bi != boot_tls.info || !valid_ranges(bi) ||
        start == NULL || end == NULL || count == NULL) {
        return false;
    }

    *start = bi->empty.start;
    *end = bi->empty.end;
    *count = bi->empty.end - bi->empty.start;

    return true;
}

/* Export one byte per untyped descriptor without exposing physical addresses.
 * A zero marks a hole. Compacting the array would change the correspondence
 * between descriptor i and capability untyped.start + i. */
static bool ram_layout(const seL4_BootInfo *bi, uint8_t *sizes, size_t capacity,
                       uintptr_t *start, uintptr_t *length)
{
    if (!valid_ranges(bi) || sizes == NULL || start == NULL || length == NULL) {
        return false;
    }
    const size_t count = bi->untyped.end - bi->untyped.start;
    if (count > capacity) {
        return false;
    }
    for (size_t i = 0; i < count; ++i) {
        const seL4_UntypedDesc *desc = &bi->untypedList[i];
        sizes[i] = usable_ram(desc) ? desc->sizeBits : 0;
    }
    *start = bi->untyped.start;
    *length = count;
    return true;
}

bool y4_ram_layout(uintptr_t boot_info, uint8_t *sizes, size_t capacity,
                   uintptr_t *start, uintptr_t *length)
{
    return owns_boot_resources() && boot_info == (uintptr_t)boot_tls.info &&
           ram_layout(boot_tls.info, sizes, capacity, start, length);
}

/* Rust owns the live reservation. BootInfo only supplies the outer bounds. */
uintptr_t y4_retype_frame(
    uintptr_t boot_info,
    uintptr_t untyped_slot,
    uintptr_t frame_slot)
{
    const seL4_BootInfo *bi = (const seL4_BootInfo *)boot_info;
    if (!boot_slot(boot_info, frame_slot) ||
        untyped_slot < bi->untyped.start || untyped_slot >= bi->untyped.end ||
        !usable_ram(&bi->untypedList[untyped_slot - bi->untyped.start])) {
        return seL4_InvalidArgument;
    }

    /* The input capability identifies the backing memory. The output
     * slot receives authority over the new frame. The caller still needs
     * Page_Map before it may dereference any address in the frame. */
    return seL4_Untyped_Retype(
        untyped_slot,
        seL4_X86_4K, 0,             /* Fixed-size frame. */
        seL4_CapInitThreadCNode,
        0, 0,                       /* Use the root CNode directly. */
        frame_slot, 1);             /* Install one frame capability. */
}

/*
 * At x86-64 boot, seL4 maps the image, IPC buffer, BootInfo and extra
 * BootInfo pages consecutively. Count mapped pages, not payload bytes:
 * the kernel may round the extra allocation up to a power of two.
 * The boot allocator owns one virtual page per initially free slot.
 * Reusing a slot after successful Delete also reuses its virtual page.
 */
static bool frame_address(uintptr_t boot_info, seL4_SlotRegion extra,
                          uintptr_t offset, uintptr_t *addr)
{
    const uintptr_t page_size = (uintptr_t)1 << seL4_PageBits;
    if (!valid_boot_address(boot_info) || extra.end < extra.start) {
        return false;
    }

    const uintptr_t extra_pages = extra.end - extra.start;
    const uintptr_t remaining = (seL4_UserTop - boot_info) / page_size;
    /* Leave one whole page each for BootInfo and the selected frame.
     * Subtract only after checking each bound, then convert to bytes. */
    if (remaining < 2 || extra_pages > remaining - 2 ||
        offset > remaining - 2 - extra_pages) {
        return false;
    }

    *addr = boot_info + seL4_BootInfoFrameSize + (extra_pages + offset) * page_size;
    return true;
}

uintptr_t y4_map_frame(uintptr_t boot_info, uintptr_t frame_slot, uintptr_t *vaddr)
{
    uintptr_t addr;
    if (!boot_slot(boot_info, frame_slot) || vaddr == NULL ||
        !frame_address(boot_info, boot_tls.info->extraBIPages,
                       frame_slot - boot_tls.info->empty.start, &addr)) {
        return seL4_InvalidArgument;
    }
    seL4_Error error = seL4_X86_Page_Map(frame_slot, seL4_CapInitThreadVSpace,
                                        addr, seL4_ReadWrite, seL4_X86_Default_VMAttributes);
    if (error == seL4_NoError) {
        /* A candidate address is not usable until seL4 installs the mapping.
         * Leave the caller's output untouched on every failure path. */
        *vaddr = addr;
    }
    return error;
}

uintptr_t y4_unmap_frame(uintptr_t boot_info, uintptr_t frame_slot)
{
    if (!boot_slot(boot_info, frame_slot)) {
        return seL4_InvalidArgument;
    }
    /* Unmap removes the virtual mapping. The capability still occupies
     * its CNode slot until the separate Delete operation succeeds. */
    return seL4_X86_Page_Unmap(frame_slot);
}

uintptr_t y4_delete_frame(uintptr_t boot_info, uintptr_t frame_slot)
{
    if (!boot_slot(boot_info, frame_slot)) {
        return seL4_InvalidArgument;
    }
    return seL4_CNode_Delete(seL4_CapInitThreadCNode, frame_slot, seL4_WordBits);
}
