# Status: numbers and known faults

Every number here was measured on one phone, an **iPhone 17 Pro Max with iOS 27.0.1**, unless it says "PC". It holds for its date, build and place. "Pictures a second" are pictures the title really made, not ones put between them.

## Speed

Picture 640x360, made larger for the screen. The phone slows down as it warms up, so the runs of a table followed each other.

| Date, build | Place and settings | Pictures a second |
| --- | --- | --- |
| 25 Dec 2026, 202612251054 | town, standing at a crossing, lowest look, 60 s | 4.52 |
| the same, next | far models much simpler | 7.61 |
| the same, next | lowest look | 5.17 |
| the same, next | less light work | 7.24 |
| the same, next | lowest look | 4.54 |
| 25 Dec 2026, 202612251054 | town, walking, lowest look | 4.4 to 6.4 |
| 25 Dec 2026 | town, walking a loop at 384x216 | 3.5 on average |
| 25 Dec 2026 | town, full look | 2.76 |
| 25 Dec 2026 | town, lowest look, same series | 4.28 |
| 24 Dec 2026 | at sea | 5.2 |

Preparing a picture's commands for the graphics chip took 337 ms with the full look and 222 ms with the lowest (same series, 25 December). The goal is under 100 ms.

## Power and heat

| Date | What | Value |
| --- | --- | --- |
| 25 Dec 2026 | the chip's limit set by iOS, over 14 minutes of play | from 2.91 down to 2.28 W |
| 25 Dec 2026 | drawn in town, full look | 2.06 W |
| 25 Dec 2026 | walking in town on a hot phone | 2.32 W at 4.88 pictures a second |

Once the phone is warm, a picture that needs less energy is the only way to more pictures.

## Memory and room

| Date | What | Value |
| --- | --- | --- |
| 10 Dec 2026 | most memory the app may use | about 6,655 MB |
| 10 Dec 2026 | iOS sends a memory warning at | 5,349 MB |
| 10 Dec 2026 | largest stretch of addresses | 64 GB |
| 10 Dec 2026 | storage, writing and reading | 554 and 1,584 MB/s |
| 25 Dec 2026 | our packed set of the game | 121.9 GB in 183 files |
| 25 Dec 2026 | more room taken while the game runs | about 5.8 GB |

## Known faults

1. Lamps are missing for one picture now and then: 2 to 4 pictures in runs of about 70 to 154 (25 December). With `BAREMETAL_KEPT_WORK=1`, the default of this source, they flicker much more. The settings of the test app have 0.
2. The sound is choppy when you walk or drive.
3. Black flashes when the view turns quickly.
4. The phone gets hot, and then slower.
5. Without a link to the PC, whatever needs a graphics program that was never collected is not drawn.
6. The story was not played from its beginning on the phone. Our runs start from saves.
7. One phone model, one iOS version, one signing service.

Repaired, but young: the app could crash while a save loaded, because the title's garbage collector did not see registers the lifted code keeps on the host's stack. With the changed library 3 of 3 starts went through (25 December, 14:03).

## Tests on the PC

On commit `dec24962`, the program of build 202612251054, on 25 December 2026: `baremetal-gpu` 1,196 passed with default settings; with the phone's settings 1,185 passed and 11 failed, all known. `baremetal-hle` 572, `baremetal-metal` 203, `baremetal-backend` 137, the app 97, `baremetal-core` 97, `baremetal-formats` 58 and `baremetal-platform` 9 passed, none failed. In `baremetal-shader` 93 tests fail on that PC, because its Windows offers no graphics device with shader model 6.6.

## How to add a number

Measure in turns (base, change, base) at one place. Write date, build, place, length and settings. `tools/ios/usb/report.py` takes the values out of a log. If a number is a guess, it does not belong here.
