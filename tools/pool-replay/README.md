# pool-replay

Replays a pool trace from the phone (`BAREMETAL_POOL_TRACE`) through the pool runs' policy, the
code the phone runs: `baremetal-gpu`'s `regions.rs`, `runs_idle.rs` and `follow.rs`, compiled here
from the crate's sources with `#[path]`. `baremetal-gpu`'s own tests do not build on Windows. The
format is in `crates/baremetal-gpu/src/native/pool_trace.rs`; the replay and what it reports are in
`pool_replay.rs` beside it.

    cargo run --release --manifest-path tools/pool-replay/Cargo.toml -- <trace> [--rows] [--calibrate] [--stale] [--views [<every>]] [--partial] [--stream <pool id>] [<policy> ...]
    cargo test --release --manifest-path tools/pool-replay/Cargo.toml

A policy is `name:key=value,...`:

| key | the switch it stands for |
|---|---|
| `idle=<frames>` | `BAREMETAL_POOL_RUNS_IDLE` |
| `loading` | `BAREMETAL_POOL_RUNS_IDLE_LOADING` (every frame counts) |
| `cut` | `BAREMETAL_POOL_RUNS_CUT_AT_WORLD` |
| `burst` | `BAREMETAL_POOL_RUNS_IDLE_BURST` |
| `stream_only` | `BAREMETAL_POOL_RUNS_IDLE_STREAM_ONLY` |
| `keep` | `BAREMETAL_POOL_PAGES_KEEP` |
| `longest=<n>[k\|m]` | a cap on run length, under the host's |
| `gap=<n>[k\|m]` | `BAREMETAL_POOL_PAGES_GAP_KB` |
| `release=<frames>` | `BAREMETAL_POOL_RELEASE_GONE_RUNS`, modelled as a buffer held that many frames |
| `same` | `BAREMETAL_POOL_RUNS_IDLE=<frames>,same`, with the mapping changes from the trace's own records |
| `viewed`, `viewed_stream` | `BAREMETAL_POOL_RUNS_VIEWED=all`, `stream` |
| `textures` | `BAREMETAL_POOL_TEXTURE_PAGES=0`, for a trace made with 1 |

With no policies given, the usual set is replayed (`pool_replay::usual`). Each policy gets one line:
- peak runs;
- peak working set (every live buffer whole, overlaps counted per buffer);
- peak estimated wired (1,314 MiB plus every live buffer work has used, whole: the phone's fit, see
  `pool_replay.rs`);
- violations: pages a lookup or a command reached while the policy had let their run go, with the
  marks that were stores (lost writes) and how long the pages read zeros.
- the stream pool's part of the wired estimate at its peak: the most a smaller streaming pool or
  budget could take off. A real A/B of the budget needs a trace made at that budget (the title then
  streams other things), replayed beside the first.

Record with marks on (`BAREMETAL_POOL_RUNS_IDLE=measure`, or with drops). A lookup into a page that
was let go still marks it, so the stream is every page the GPU used whatever the trace's own policy.
But what the title did after a miss of the trace's own run may differ: the replay counts those
misses and reports the frame of the first.

`--calibrate` fits the trace's own wired samples on the buffers it held that work had used, alone and
with the sample's other terms (spans, texture copies, the render warm-up's pipelines waiting).
`--stream <id>` names the stream pool when the recorder opened before the stream pool was known: the
log line of the open names it.

`--stale` reads a version-5 trace's mappings, views and writes and names the writes into memory the title had
moved: a write, a command's range or a writable view whose title address no longer lies over the pool range it
went to (the title unmapped it or mapped it over other memory). It does not depend on the policy.

`--views [<every>]` says per sample of the trace what live heap views name: the entries with a view, the
distinct buffers they are over (count and MiB, each buffer whole: what a residency set over the heaps would pin
of pool memory, and what a pass names when it names its heaps), how many of those the host had let go of (kept by
the views alone), the pages the views themselves lie on, and what Metal holds over pool memory in all. Two
estimates ride along: what Metal would hold less if entries were mirrored again off gone runs' buffers whenever
no work is in flight (those buffers go; runs are made for the views no live run covers, of their pages alone or,
in brackets, of whole 4 MiB blocks), and if the idle
policy kept the runs views name (no run is made a second time over their pages). Version 6 traces name each
view's buffer; for older ones the newest buffer the host held over the view's range stands in. Traces from before
1eb415d2 lack the quick descriptor path's views. With `--views` no policy is replayed unless one is given.

`--partial` reads a trace that ends inside a record (a copy of one still being written or uploaded) up to its
last whole record, and says so.

A trace is game-derived data. Keep it outside the repository.
