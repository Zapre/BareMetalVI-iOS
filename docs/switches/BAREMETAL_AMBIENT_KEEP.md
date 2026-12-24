# `BAREMETAL_AMBIENT_KEEP`

Use the stand-in as a floor under the title's own indirect light.

## Default

On.

## Values

`0` puts the stand-in in the place of the title's light, as before 24 December 2026. Anything else keeps, in constant mode, the title's light at each texel where it is brighter than the stand-in.

A little above the stand-in it may be the stand-in itself, which the title mixes into its next frame, scaled by what is taken to be the change of the exposure. So up to 2.5 times the stand-in (nothing below 1.5 times) light counts only as far as this frame's rays bear it out: up to 4 times the light that the title's resolve has just mixed into its history. A surface that comes out of a room starts from the stand-in and has the sky's light within a few seconds. The log line of the stage `ambient_raise` says in `fresh` whether the picture of that light was found (`true` at its end). Without it such a surface stays as dark as the room until its history is lost.

While the structure builder is off the title's rays hit nothing, and its own passes give each of them the light of the sky outdoors and none in a room. So a shaded side outdoors gets the sky's light, and a room stays with the stand-in.

This needs the title's ray passes to run. Where they do not (`rt_off=1` in `BAREMETAL_TITLE_VALUES`), the light may hold whatever its memory did: `0` is for that.

## Measurement

The Windows host on 24 December 2026, with every ray meeting an empty scene, and this kernel run on the pictures it recorded (640 x 360, in the units of the title's light; on a shaded side the median):

| Picture | Title's picture | `0` | On | Texels changed |
|---|---|---|---|---|
| Boat at 14:00 (five) | 5.3 to 7.7 | 0.9 | 4.9 to 7.8 | 84 to 99 % |
| Road at 14:00 | 9.0 | 0.9 | 8.9 | 97 % |
| Boat, dusk at 22:00 | 2.6 | 0.9 | 2.9 | 87 % |
| Office by day (two) | 0.4 to 0.6 | 0.8 to 0.9 | the same | 0.6 and 0.8 % |

At night the title's own light in the shade was 0.003 and 0.013 in two recordings with rays that hit, below the least the stand-in gives (0.05), so the stand-in stays. Not measured on a phone or a Mac, nor its cost: one more read of a texel in a pass that was there.

## Origin

The native ambient port extends the dispatch hooks from #246. See #54.
