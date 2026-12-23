# `BAREMETAL_SUN_HOLD`

The title's sun shadow maps are drawn in one of every N frames while the camera is nearly still. In the frames
between, the last map is used with the cascades it was drawn with.

## Default

Off.

## Values

`2` to `8`: N. `1` draws every map and leaves N to be changed while the title runs (its address is in the
`sun shadows:` start line of the log). Unset, `0` or `off`: nothing of the title is changed.

## When it saves nothing

A map is drawn before its turn when the camera is more than 0.75 m from where the map was drawn for, has turned
by more than 6 degrees or has zoomed, and it is drawn whole: every cascade that is on. Frames from one map to
the next, by how far the camera moves in a frame:

| A frame's way | N = 2 | N = 4 | N = 8 |
| --- | --- | --- | --- |
| 0 m | 2 | 4 | 8 |
| 0.1 m | 2 | 4 | 8 |
| 0.2 m | 2 | 4 | 4 |
| 0.37 m | 2 | 3 | 3 |
| 0.7 m | 2 | 2 | 2 |
| 0.8 m | 1 | 1 | 1 |
| 2 m | 1 | 1 | 1 |

The title's world moves on by at most 1/15 s in a frame, and by just that when frames take longer, as on the phone.
So 1.5 m/s is 0.1 m a frame, 6 m/s 0.4 m, 20 km/h 0.37 m, and from about 40 km/h on it is more than 0.75 m. With
`BAREMETAL_WORLD_STEP_MS=100` that is so from 27 km/h on.

So the hold does not pay for cascades that were off. In the scene that was counted on the phone (23 December 2026,
build 2141) a map with all four cascades had 1,736 draws and one with only the nearest 280 to 350. All four with
N = 4 are 434 draws a frame on average while the camera stands or walks (all 1,736 in one frame of four), 868 at
6 m/s and 1,736 in a car: more than the nearest alone without any hold, in every case. Use it with the cascades
that are on anyway: then it never draws more than without it.
