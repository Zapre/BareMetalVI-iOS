# `BAREMETAL_AMBIENT_REFLECT_KEEP`

Let reflections follow the title's own light where it is kept.

## Default

`4`.

## Values

A finite number of at least zero. The bound of `BAREMETAL_AMBIENT_REFLECT` grows at each texel by this many times what the kept light has over the stand-in. That is nothing in a room, where a window's reflection stays bounded as before. `0` leaves the bound alone. So does `BAREMETAL_AMBIENT_KEEP=0`.

## Measurement

As in [BAREMETAL_AMBIENT_KEEP](BAREMETAL_AMBIENT_KEEP.md), the mean over all surfaces: in the six pictures outdoors at 14:00 the title's reflections are 6.5 to 12.0, with `0` 0.41 to 0.43, with `4` 6.5 to 11.7. In the two rooms they are 0.17 and 0.18 with `0`, 0.22 and 0.20 with `4`.

## Origin

The native ambient port extends the dispatch hooks from #246. See #54.
