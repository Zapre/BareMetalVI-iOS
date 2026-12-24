# `BAREMETAL_AMBIENT_KEEP_CAP`

Limit the luminance of the existing indirect light that keep mode preserves.

## Default

`16`.

## Values

A finite multiple of ambient light at least zero. Zero leaves the existing light uncapped.

By day `16` is 14 in the units of the title's light. In the pictures at 14:00 of [BAREMETAL_AMBIENT_KEEP](BAREMETAL_AMBIENT_KEEP.md) it touches at most 3 % of the surfaces, `8` 41 to 82 % of them.

## Origin

The native ambient port extends the dispatch hooks from #246. See #54.
