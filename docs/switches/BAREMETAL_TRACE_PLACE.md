# `BAREMETAL_TRACE_PLACE`

Puts a place, a picture's number and the state of the loading beside what a player saw: a piece of the world gone, a
fall through it, things that came late. It reads the title's memory and its own counts and writes only the log.

## Default

Off: no thread is made, no clock is read, and no line changes.

## Values

`1` (any number but 0) turns it on. The lines:

- `place: camera x=... y=... z=... frame=...` every 5 s: where the camera of the frame being drawn is (z up, metres;
  the sea is at 0), and the frame the title has begun.
- `place: the camera dropped ... m in ... ms to x=... y=... z=..., ... m sideways, frames ... to ...` at once when
  the camera is more than 2 m lower than at a look of the last second, or than at the look before when the app stood
  still since (up to 15 s). A cut to another camera drops too: then it
  went far sideways. `place: the camera is under z=-1 ...` and `... is over z=-1 again after ... s` when it crosses
  that level. At most 12 such lines a minute; the next one says how many were left out.
- `title values: distance factors the title draws with: levels ... and for all ...; in its data (ours where held):
  levels ... and for all ...; story bit ...` when the title's working distance factors, what stands in its data (the
  items `lod0` to `lod6` and `lod_scale` of [`BAREMETAL_TITLE_VALUES`](BAREMETAL_TITLE_VALUES.md)) or its story bit
  change and have settled. At most 6 a minute.
- `loading: the title's streaming thread had ... ms of a processor in ... ms; the title refused a hand-out for its
  streaming budget at ... of ... looks` every 5 s. The streaming thread never sleeps while the budget is full, so its
  share is then what the scheduler gave it.
- The line `dstorage: last ... s` gets `enqueued`, `title_submits`, `half_full_submits`, `full_submits`, and, summed
  over the reads whose wait ended in the line, `enqueue_to_submit_ms` (of `submitted` reads), `submit_to_start_ms`
  (of `started`), `start_to_finish_ms` and `worker_cpu_ms` (of `finished`), and `room_ms` (of `waited_for_room`
  enqueues into a full queue). A run far longer than its processor time is a worker without a core or waiting for
  the disk.
- `owner mark: unix_ms=... frame=...` when both sticks of the controller are held in for a second (the iPhone app).
  Whoever plays marks the moment; the lines around it are read for it.

The looks come four times a second from a thread at the bookkeeping class. The camera is read through the kernel,
as the smoothing reads it: three reads a look, which count in `kernel_reads` of the frame-time line.

## Read with

- `BAREMETAL_SKIP_GROUPS=<name>:off,count,<hash>,...`: a counted group is never left out; every 64 pictures a line
  says how many of its commands the title recorded, the fewest and the most in one picture, and how many pictures
  had none. Pictures there are numbered by the title's presents; the line's `begun` is the frame number the other
  lines use.
- The line `pool runs idle` (`BAREMETAL_POOL_RUNS_IDLE`), which ends with the pages lookups found without a run: how
  many, for how many frames at the longest, and the first eight with their title address and whether a buffer view
  lay over them.

When a piece of the world is missing: the drop's line gives picture and place. If the counts of what draws it fall at
that picture while no page read zeros, the title stopped drawing it: the distance line says which factors were in
force. If the counts stay while pages read zeros for more than two frames, or pages of the stream pool under a view
did, the host showed zeros. If the counts stay and no page read zeros, the draw is made and what it reads is wrong: the
heap entries of its tables, its constants, or the translated programs. A count is of commands, not of instances.

## Measured effect

None yet: it has not run on a phone. The processor time of its thread has not been measured.

## Added by

The branch `energy/whole-world`, for the boat that fell through the sea on 24 December 2026.
