# `BAREMETAL_KEPT_WORK`

One gate for all work whose result the title keeps. Before the submission of such work is committed, every texture it names
is on the host and shown, has all the levels its pages hold, and is read again if title memory has other bytes.

Most work of a picture is done again in the next one, so a texture that is coarse or behind its memory for a moment does not
matter. A tile of the shore copied into a map, a page of the ground painted into an atlas, or a person's colour tables packed
into a target are done once, and keep what they read wrong.

Which work that is, its pipeline's history says, not a list of programs: a dispatch, or a draw without a depth target, whose
pipeline has not run in every picture lately (256 in a row, with one missed in 64 allowed). A new pipeline counts as such.
The textures are those of its tables and those the scan before a submission follows, with the records of large tables
([`BAREMETAL_TEXTURE_RECORDS`](BAREMETAL_TEXTURE_RECORDS.md)) and the chains of a person's program
([`BAREMETAL_TEXTURE_WORDS`](BAREMETAL_TEXTURE_WORDS.md)).

Up to 128 of them a submission nobody heard a write of are compared with their memory, since the title's own stores are heard
by nobody: whole up to 16 KiB, by samples above. What such a dispatch writes over a texture through a view of a buffer is
heard of once it has run. Nothing waits for the GPU or for an event.

## Default

On. It needs `BAREMETAL_TEXTURE_MARKS=1` to hear of writes, and does the rest without.

## Values

`0`: only the tile copies of [`BAREMETAL_TILE_COPIES`](../switches.md), whose programs are listed, find their textures so.

## Measured effect

None on a phone yet. On the PC (release build) 250 draws with a table of their own of eight textures take 1.4 ms, 0.7
microseconds a texture; 250 dispatches of one table 20 microseconds; a page painted from a table of 107 records 74. Every
ten seconds the log has a line "work whose result is kept" with what was named, what it would have lacked (`kept_empty`,
`kept_small`, `kept_coarse`, `kept_behind`, `kept_silent`, `kept_turn`) and the time it took (`kept_us`).

Not covered: bytes the GPU writes and work that reads them before it has run on the host; what a dispatch of every picture
writes, or one through a root address; a write that falls between the samples of a texture over 16 KiB.

## Added by

The branch `energy/one-rule`, for tiles and pages that kept a texture's state of one moment.
