# `BAREMETAL_HEAP_OWNERS_KIB`

Names who holds the host heap: the large blocks of Rust code by the place that asked for them, and
on request every block by size and Objective-C class. It adds to the lines of `BAREMETAL_FOOTPRINT`
(Apple hosts) and does nothing when those are off.

## Default

Unset: blocks of 1 MiB and more are followed, and the 12 places that hold 8 MiB or more are named.

## Values

- `<KiB>`: follow blocks from this size, 128 at least. Under 1024 the report names up to 40 places,
  from 1 MiB of live blocks on. Each block followed costs a stack walk.
- `<KiB>,<minutes>`: also go through every block in use once in so many minutes.

`BAREMETAL_HEAP_OWNERS_KIB=128,5` is meant for a long run that has to say what grows.

## What it logs

- `footprint: heap owner`: live MiB, blocks made and the functions that asked, with every sixth
  footprint line (`crates/baremetal-hle/src/heap_watch.rs`).
- `footprint: heap kinds`: all blocks and MiB in use; then the 16 sizes and the 24 classes that
  changed the most since the first count, as `name: blocks MiB (change of blocks, of MiB)`
  (`crates/baremetal-hle/src/heap_kinds.rs`). A size is the allocator's own. The classes are an
  estimate from one page in sixteen.

## Cost

While a zone is walked, every thread that allocates waits: tenths of a second for a heap of a
gigabyte (a guess, not measured; the line says how long it was). The first count has the
Objective-C runtime set up every class there is, which takes some MiB for good, before the walk.
