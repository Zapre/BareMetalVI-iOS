# `BAREMETAL_TRACE_MEMORY`

Logs what the host's memory holds, by kind, every few seconds.

## Default

Unset: off, on a phone too. (Until 25 December 2026 the phone's defaults filled in 10 when the settings file had no line for it.)

## Values

`<seconds>` between samples. `0` and anything that is not a number (`off`, `unset`, an empty value) are off.

## What it logs

Each sample writes a group of `memory by kind:` lines:

- `textures`: texture copies (count, host MiB as Metal counts them, title MiB) by what they are, by format and by size; how many cover the same title memory (the same range, the same start, any overlap) or hold identical bytes (the same hash of their last upload) (`Title::trace_memory`).
- `buffers`: Metal's whole count; buffers over the title's pools, span buffers and wraps of title pages (no memory of their own); the host's own buffers; released pools held for work in flight; depth textures and twins (`NativeHost::buffer_breakdown`).

On macOS it also writes:

- `pools`: the title's pools, how much of them the title shows the host now (each byte once) and how much of them is in memory now (`mincore`).
- `blank textures`: the texture copies whose last upload was blank.
- `views`: the descriptor view table: entries by kind and free ones; for views of memory, the distinct addresses and the distinct descriptions without the address, and which words of the descriptions take more than one value.
- `shader containers held`: vertex, mesh, pixel (graphics) and compute shader containers still in memory (count, MiB), and how many times a container was read again since the start of the run, from the kept-containers folder, from title memory, or not at all (failed).
- `view table`: its entries and free ones, about how many bytes it holds (its list, index and free list), and the sweeps of `BAREMETAL_VIEWS_RECLAIM`: on or off, sweeps run, entries freed, sweeps given up, the last sweep (with its read of the view heaps and its holds of the table), the longest sweep, the longest hold of the table, and memory and constant views written outside every view heap (#53).
- `texture budget`: the budget (0: none) and the bytes of the texture copies it counts.
- `dense pages`: the pages (and MiB) the dense descriptor heaps have made.
- `texture views of buffers`: the textures typed buffer views are shown through that are kept for the next time, over all buffers (`BAREMETAL_TEXBUF_KEPT`), and how many were made since launch. Each is an object of Metal's on the process heap. The footprint line has both numbers too (`buffer_views_kept`, `buffer_views_made`).
- `residency sets`: the live residency sets (each descriptor heap's and the pool's), the bytes of the largest and of all of them, as Metal counts them at each set's last commit (an allocation in several sets counts in each).
- `footprint`: the process's footprint again, for its change per minute.
- `shader activity`: title-shader library loads and compute, vertex render and mesh pipeline states obtained since the previous sample, prewarm included in the first. Archive hits count when they return a state. These are counts of activity, not live objects or bytes. `system_wired_mib` is wired memory across macOS at the sample, or `None` if unavailable.
- `process`: the process's footprint and what the compressor or swap holds of it (`TASK_VM_INFO`), malloc's own counters across its zones (`mstats`), the title's C runtime heap (live `malloc`, `_aligned_malloc` and kin blocks of `host_posix/ucrt`, counted only while the trace is on; `baremetal_core::trace_counters::TITLE_CRT_HEAP`), and the 8 VM tags with the most bytes in memory or swapped out (`mach_vm_region_recurse`; tags are `VM_MEMORY_*`: 1-11 malloc, 21 IOKit, which is Metal's, 0 untagged, which is the title's own memory and pools).

The `view table`, `texture budget`, `dense pages`, `residency sets` and `footprint` lines also give each value's change per minute since the previous sample (`?` on the first). Their growth rates over a long run say which pool to bound (#53).

The `pools`, `blank textures`, `views`, `view table`, `texture budget` and `shader containers held` lines are in `crates/baremetal-gpu/src/native/textures/memory_trace.rs`; `shader activity`, `dense pages`, `texture views of buffers`, `residency sets`, `footprint` and `process` in `crates/baremetal-metal/src/memory_trace.rs`.

The Metal initialization log gives the residency mode for the run. For a warm comparison use the same save, console profile, cache seed, residency mode and route.

## Measured

An M3 Pro, 18 GB (Series S, headless, 1 December, world from about 120 s): the title's pools were 7.7 GB, 97% of it shown, so they hold no slack to give back; the title's C runtime heap stayed near 0; the view table grew by about 10,000 entries a second (1.8 million after 4 minutes, 1.33 million of them views of memory with only 66,000 distinct descriptions once the address is left out), which is #668.

Each sample stops the submit thread with the title lock held. On an iPhone 17 Pro Max in town: 1.0 to 1.3 s a sample, so 10 to 12 percent of the time with `10` (recordings of build 0050, 25 December 2026). Leave it off when measuring speed or listening for sound drop-outs. With the trace on, the `pool pages under sampled textures only` line is a walk through every texture too (45 ms in one piece); it is made with the period of the trace now, before it was made every 256 submissions whatever the period.

## Origin

#8 (texture, buffer and shader activity lines); #670 (pools, blank textures, views, process); #683 (shader containers held, dense pages); #53 (view table, texture budget, residency sets, footprint, changes per minute).
