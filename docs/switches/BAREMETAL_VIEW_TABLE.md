# `BAREMETAL_VIEW_TABLE`

How the threads that record and decode descriptors share the view table (`crates/baremetal-gpu/src/descriptor/table.rs`).

## Default

`open`: by the table's own rules, without a lock.

## Values

`open` (also `0` or unset): without a lock.

`lock` (also `1`): one lock around every use, so that no two threads are in the table at once. Slower. If a
wrong texture or a crash stays with it, it does not come from threads meeting in the table. A thread waits a
quarter of a second at most and then goes on without the lock; the first time is logged.

`check`: the lock at first. When the title makes its first descriptor, this device runs the table's stress test
on a table of its own for two seconds, on eight threads (longer, 40 seconds at most, while too little was done to
say something). If it finds no fault the lock comes off, else it stays. The log has one line for either:
`view table: no fault found on this device`, or `view table: not passed on this device` with the reason, which
begins with `FAULT` if there was one.

Another value counts as `lock`, with a warning.

## Why

The table was written and tested on x86. An x86 chip keeps most of the order in which a thread reads and
writes; an Arm chip does not, so a missing order can show there only. The rules use the strictest order
throughout, and the arm64 code the compiler makes of them was read and has it, but that is not a run.
