# `BAREMETAL_EMPTIED_TABLES`

Before a submission, looks at the entries of its draws' tables that their pixel shaders read. One that was
emptied because another placement covers its texture's memory is made, filled and shown again.

The host takes a covered texture that no work names for a while for one the title is done with, and leaves its entries
empty until the title places or copies it again. A thing that was only out of sight and is drawn again with the same table
was black until then.

## Default

On.

## Values

`0`: only the title's own placement or copy, or an index in a buffer, brings such a texture back, as before.

An entry of the table that the shader does not read stays empty: an old record there is no use of the texture.

## Measured effect

None on a phone yet. For a draw without such an entry it is one test of a bit mask a table.

## Added by

The branch `energy/black-any`.
