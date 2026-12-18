# `BAREMETAL_VIEWS_RECLAIM`

Frees the descriptor view table's entries of memory views and constant buffer views that no view heap names any more.

## Default

Unset: off. An experiment (#53), expires 14 days after merge.

## Values

- `measure`: the sweeps run, but free nothing. They count the entries they would have freed, and how many of those a later sweep found named in a view heap (freed, those records would have read as the null view). Use it before a boot with the switch on.
- Set and not `0` (any other value): on.

## What it does

The view table keeps one entry for each distinct view the title makes. Views of a resource object are freed when the title releases the object. Memory views and constant buffer views have no object, so without this switch they stay for the run. In the world they grow the table by about 10,000 entries a second (`BAREMETAL_TRACE_MEMORY`, "Measured").

With the switch on, a sweep runs after each 65,536 new entries of these kinds, at most once every 2 seconds, on a thread of its own (`baremetal views reclaim`): the thread that made the view does not wait for it. It copies the records in every live view heap with the kernel's checked copy (`vm_read_overwrite`), without holding the view table. Then it holds the table for about a millisecond at a time and lets go between holds, so that the threads that make and read views wait at most that long: it marks the entries the records name, decides from bits kept for each entry (made since the last sweep, unnamed at the last sweep, a memory or constant view) which go, and frees them. It frees the entries that two sweeps in a row found unnamed and that were not made again between them or while it ran. A freed entry takes a new generation, so a record the sweeps missed reads as a null view, never as another view.

Guess (#53): the title keeps the records it binds in view heaps. The `view table` line of `BAREMETAL_TRACE_MEMORY` counts the memory and constant views written outside every view heap. If that count is not near zero, check the picture for missing (null) views.

Code: `crates/baremetal-gpu/src/descriptor/reclaim.rs`.

## Measuring first

With `measure`, the `view table` line of `BAREMETAL_TRACE_MEMORY` adds: the entries a sweep would have freed (and per minute), and how many of those were named in a view heap later. The sweep's time is measured as in a freeing run, less the frees themselves. The line also gives the time the last sweep took to read the view heaps, its holds of the table, and the longest hold: the longest a thread that makes or reads a view waited for a sweep.

The late count is seen only at sweeps: a record copied into a view heap and overwritten before the next sweep escapes it. The line also counts every decode of a record of an entry a sweep would have freed (the first few are logged with the view), which is exact. In any mode it counts the stale records decoded: with the switch on, those beyond a measuring run's are the records the sweeps missed.

Turn the switch on only if the count written outside view heaps stays near zero, the late count and the decode count stay at zero, and the longest hold is a few milliseconds at most.
