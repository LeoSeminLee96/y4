/* SPDX-License-Identifier: Apache-2.0 */
/* SPDX-FileCopyrightText: 2026 Y4 contributors */

#include <pthread.h>
#include <sel4/sel4.h>

/* No seL4 syscall may run on the host, even if the owner check regresses. */
static seL4_Error unexpected_call(seL4_CPtr cap, ...)
{
    (void)cap;
    __builtin_trap();
}

#define seL4_Untyped_Retype unexpected_call
#define seL4_X86_Page_Map unexpected_call
#define seL4_X86_Page_Unmap unexpected_call
#define seL4_CNode_Delete unexpected_call
#define seL4_SetTLSBase unexpected_call
#include "../src/c/bootinfo.c"

enum { THREADS = 32 };
static pthread_barrier_t barrier;
static seL4_IPCBuffer buffers[THREADS];

/* libsel4 and glibc have incompatible __assert_fail declarations. */
static void check(bool condition)
{
    if (!condition) {
        __builtin_trap();
    }
}

static void test_boot_bounds(void)
{
    seL4_BootInfo bi = {
        .initThreadCNodeSizeBits = 12,
        .untyped = { 94, 126 },
        .empty = { 126, 4096 },
    };
    check(valid_ranges(&bi));
    /* Keep holes for device and undersized entries. A short output buffer
     * must not receive even a partial snapshot. */
    bi.untypedList[0].sizeBits = 11;
    bi.untypedList[1].sizeBits = 18;
    bi.untypedList[1].isDevice = 1;
    bi.untypedList[2].sizeBits = 12;
    bi.untypedList[31].sizeBits = 16;
    uint8_t sizes[33] = { 99 };
    sizes[32] = 99;
    uintptr_t start = 0, length = 0;
    check(!ram_layout(&bi, sizes, 31, &start, &length));
    check(start == 0 && length == 0 && sizes[0] == 99);
    check(ram_layout(&bi, sizes, 32, &start, &length));
    check(start == 94 && length == 32 && sizes[0] == 0 && sizes[1] == 0);
    check(sizes[2] == 12 && sizes[31] == 16 && sizes[32] == 99);
    bi.initThreadCNodeSizeBits = seL4_WordBits;
    check(!valid_ranges(&bi));
    bi.initThreadCNodeSizeBits = 12;
    bi.empty.end = 4097;
    check(!valid_ranges(&bi));
    bi.empty.end = 4096;
    bi.empty.start = 125;
    check(!valid_ranges(&bi));
    bi.empty.start = 4096;
    bi.untyped.end = 93;
    check(!valid_ranges(&bi));
    bi.untyped.end = 4095;
    check(!valid_ranges(&bi));

    seL4_UntypedDesc ram = { .sizeBits = seL4_PageBits };
    check(usable_ram(&ram));
    ram.isDevice = 1;
    check(!usable_ram(&ram));
    ram.isDevice = 0;
    ram.sizeBits = seL4_PageBits - 1;
    check(!usable_ram(&ram));
    ram.sizeBits = seL4_MaxUntypedBits + 1;
    check(!usable_ram(&ram));

    const uintptr_t page = seL4_BootInfoFrameSize;
    const uintptr_t last = seL4_UserTop - page;
    const seL4_SlotRegion none = { 0, 0 };
    uintptr_t addr = 123;
    check(!frame_address(0, none, 0, &addr));
    check(!frame_address(page, none, 0, &addr));
    check(!frame_address(2 * page + 1, none, 0, &addr));
    check(!frame_address(UINTPTR_MAX, none, 0, &addr));
    check(!frame_address(last, none, 0, &addr));
    check(!frame_address(last - page, (seL4_SlotRegion){ 1, 2 }, 0, &addr));
    check(!frame_address(2 * page, (seL4_SlotRegion){ 2, 1 }, 0, &addr));
    check(!frame_address(2 * page, (seL4_SlotRegion){ 0, UINTPTR_MAX }, 0, &addr));
    check(!frame_address(last - page, none, 1, &addr));
    check(!frame_address(2 * page, none, UINTPTR_MAX, &addr));
    check(!frame_address(last - 2 * page, (seL4_SlotRegion){ 1, 2 }, 1, &addr));
    check(addr == 123);
    check(frame_address(last - 2 * page, none, 1, &addr) && addr == last);
    check(frame_address(2 * page, (seL4_SlotRegion){ 10, 12 }, 1, &addr) && addr == 6 * page);
    check(frame_address(last - page, none, 0, &addr) && addr == last);
    check(frame_address(2 * page, (seL4_SlotRegion){ 10, 12 }, 0, &addr) && addr == 5 * page);
}

static void *worker(void *arg)
{
    if (seL4_GetIPCBuffer() != NULL) {
        __builtin_trap();
    }
    seL4_SetIPCBuffer(arg);
    pthread_barrier_wait(&barrier);
    if (seL4_GetIPCBuffer() != arg || owns_boot_resources()) {
        __builtin_trap();
    }

    /* Each worker has a valid private IPC buffer but no boot ownership. */
    _Alignas(4096) seL4_BootInfo bi = { .ipcBuffer = arg };
    bi.initThreadCNodeSizeBits = 12;
    bi.untyped = (seL4_SlotRegion){ 94, 95 };
    bi.untypedList[0].sizeBits = seL4_PageBits;
    bi.empty = (seL4_SlotRegion){ 95, 4096 };
    uintptr_t addr = 123;
    uintptr_t start = 0, end = 0, count = 0;
    uint8_t sizes[1] = { 0 };
    if (y4_get_empty_slots((uintptr_t)&bi, &start, &end, &count) ||
        y4_ram_layout((uintptr_t)&bi, sizes, sizeof(sizes), &start, &count) ||
        y4_retype_frame((uintptr_t)&bi, 94, 95) != seL4_InvalidArgument ||
        y4_map_frame((uintptr_t)&bi, 95, &addr) != seL4_InvalidArgument || addr != 123 ||
        y4_unmap_frame((uintptr_t)&bi, 95) != seL4_InvalidArgument ||
        y4_delete_frame((uintptr_t)&bi, 95) != seL4_InvalidArgument) {
        __builtin_trap();
    }
    pthread_barrier_wait(&barrier);
    return seL4_GetIPCBuffer();
}

int main(void)
{
    test_boot_bounds();
    pthread_t threads[THREADS];
    if (pthread_barrier_init(&barrier, NULL, THREADS) != 0) {
        return 1;
    }
    for (size_t i = 0; i < THREADS; i++) {
        if (pthread_create(&threads[i], NULL, worker, &buffers[i]) != 0) {
            return 2;
        }
    }
    for (size_t i = 0; i < THREADS; i++) {
        void *observed;
        if (pthread_join(threads[i], &observed) != 0 || observed != &buffers[i]) {
            return 3;
        }
    }
    pthread_barrier_destroy(&barrier);
    return seL4_GetIPCBuffer() != NULL;
}
