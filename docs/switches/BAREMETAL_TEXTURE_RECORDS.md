# `BAREMETAL_TEXTURE_RECORDS`

Before a submission, names the textures its draws pick from the records of a table by a number that differs from pixel to
pixel, so that they are made, filled and shown in their heap entries, get their fine levels, and are read again when the
title wrote them.

The near ground is drawn from pages the title composes on the GPU, once each, of the layers of up to four materials. Its
program reads a material's number for each pixel, and the textures of the layers in the record of that number; it reads the
size of a record as well, from this host's table of them. The scan did not follow that and named none of the layers. A layer
could be emptied because another placement covers its memory, or still have the texture that was in its block before, when
a page was composed of it. The page kept that until it was composed again: ground that is black, or another ground's, and
that changes as the camera makes the title compose others.

## Default

On, with [`BAREMETAL_TEXTURE_WORDS`](BAREMETAL_TEXTURE_WORDS.md), whose `0` turns this off too. The analysis of the
programs runs either way.

## Values

`0`: these layers are not named, as before.

All records of a table of up to 256 are followed, since the numbers a page has are in the title's own maps. Of a larger table
none is: the title keeps the records of all things in the world in one of 65,535, and its first ones are other things'. The
table is read once a submission, whichever programs pick from it. Its textures are named every 8 submissions, and at once
when its bytes or one of the heap entries it names changed; a copy of it at another address is the same table. A texture
named this way is read again whenever its memory changed, however often that is, and before others: a page keeps what it is
composed of. A list that waits and is scanned on its own names them once itself. The helper thread of
`BAREMETAL_SUBMIT_AHEAD` does not follow them; the submit thread does so for its lists.

## Measured effect

None on a phone yet. The program that composes the ground's pages lost 12 samples before and none now. In the 566 pixel
programs a phone's log named, 162 indices in 64 programs have this form. At least 38 of these programs (cars and other
layered materials) pick from the table of 65,535 records and get nothing; 4,328 samples are not followed at all. On the PC
a table of 107 records with three textures each takes 4 to 5 microseconds a submission where the heap's records are read
with plain loads (`BAREMETAL_RECORD_LOADS`), and a further draw of it 0.2; with the textures named, 0.01 to 0.03 ms a submission
on average and up to 0.2 ms in one of eight. All layers of the table stay in memory with their fine
levels while the ground is drawn: `host_mib` of [`BAREMETAL_TRACE_GROUND`](BAREMETAL_TRACE_GROUND.md) says how much that is.

## Added by

The branch `energy/ground-swap`, for a patch of ground that turned light sand, brown and black within seconds.
