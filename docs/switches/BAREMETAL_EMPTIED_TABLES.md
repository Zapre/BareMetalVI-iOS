# `BAREMETAL_EMPTIED_TABLES`

Before a submission, looks at the entries of its draws' and dispatches' tables that any of their stages reads. One that was
emptied because another placement covers its texture's memory is made, filled and shown again.

The host takes a covered texture that no work names for a while for one the title is done with, and leaves its entries
empty until the title places or copies it again. A thing that was only out of sight and is drawn again with the same table
was black until then.

## Default

On.

## Values

`0`: only the title's own placement or copy, or an index in a buffer, brings such a texture back, as before.

An entry of the table that the shader does not read stays empty: an old record there is no use of the texture.

It counts for every stage: a road's mesh program reads the colour its pixels are multiplied by, and a compute program that
composes skin from an emptied texture writes black into the copy that is drawn from then on.

## Measured effect

None on a phone yet. Of the 566 pixel programs a phone's log named, 561 read entries past the 64th of a table (9,176 of
17,855 reads); people's go to the 181st. For work without an emptied entry it is a test of a bit mask for each 64 entries.

What it costs in memory is not known. Each texture that comes back is one more host copy, and the budget does not stop that:
in town a phone had 2,235 MiB of copies with 1,024 allowed, and 6,256 MiB wired at the most, before this switch was there. A
texture that came back is made once and stays (measured on the PC over 384 submissions).

## Added by

The branch `energy/black-any`.
