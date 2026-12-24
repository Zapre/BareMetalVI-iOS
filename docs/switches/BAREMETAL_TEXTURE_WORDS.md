# `BAREMETAL_TEXTURE_WORDS`

Before a submission, names the textures its draws find through a chain of buffers, so that they are made, filled and shown in
their heap entries as those named by a plain index are.

A texture whose memory another placement covers is given up once no work names it, and its entries are emptied. If a
draw names it again, the scan before the submission brings it back. The programs of people read the number of a material from
the person's block and the texture's index at that number times 100 bytes; layered materials of the world pick one by a
number that differs from pixel to pixel. The scan did not follow either, so such a texture stayed emptied: black.

## Default

On. The analysis of the programs runs either way.

## Values

`0`: these indices are not followed, as before.

An index picked per pixel is followed for the first 16 material slots, as the other stepped indices are. The textures of one
material are named every 8 submissions, not at each draw. The helper thread of
`BAREMETAL_SUBMIT_AHEAD` does not follow them; the submit thread does so for its lists.

## Measured effect

None on a phone yet. In the 566 pixel programs a phone's log named, 2,258 sampled indices were followed before; this follows
1,602 more in 179 programs (chains of the people's programs, of layered materials and of cars). 5,005 samples in 357 programs
are still not followed; those looked at pick a record by a number from a list of the picture's tiles with a stride that is
itself read, of which [`BAREMETAL_TEXTURE_RECORDS`](BAREMETAL_TEXTURE_RECORDS.md) follows a part. On the PC a draw with such a chain takes 0.6 microseconds more in the scan.

## Added by

The branch `energy/black-any`.
