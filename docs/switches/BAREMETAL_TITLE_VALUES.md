# `BAREMETAL_TITLE_VALUES`

Holds numbers in the title's own data. The title reads a few dozen numbers afresh every frame that switch
whole effects off or thin them out. Only its start, its settings, a level load and some cutscenes write
them. With another number there a frame costs less, and none of the title's code is changed.

## Default

Unset: nothing is read or written, and nothing runs in a frame.

## Values

Items, parted by commas (or spaces, semicolons, line ends):

- `<name>=<number>`: a place from the table below.
- `@<hex offset>:<f32|i32|u32|u64|u8>=<number>`: any other place of the image's writable data, by its offset from
  the image base. An offset and type of the table is that name, with its limits.
- `<name>=title` (or `@...=title`): the title's own value stays. In the
  [file](BAREMETAL_TITLE_VALUES_FILE.md) this undoes an item of the switch.
- `off` (or `0` alone): the whole feature is off, the file too.

Numbers are decimal, whole ones also hex (`0xF1`), `f32` also as `1e9`. Of two items for one place the later
counts. A bad item gives one warning that names it (the first 16 do); the others work. At most 64 items.

Example: `BAREMETAL_TITLE_VALUES=rt_off=1,cascades=0xF3,lod0=0.8,@A95E010:f32=0.5`

The title's numbers are those read on an iPhone, as a Series S; the log gives the ones it has.

| Name | The title's | What another number does |
|---|---|---|
| `sun_min` | 0.0005 | The sun strength from which there are sun shadows. `1e9`: none, and no direct sunlight either |
| `cascades` | 255 | The sun shadow cascades that are drawn, a bit each, the nearest first. `0xF3`: the near two, `0xF1`: the nearest. Leave the upper four bits set |
| `cascade_limit` | 4 | Cascades that take all objects, 2 to 4; the others take only coarse ones |
| `cascade_dist` | 1 | Factor on how far the cascades reach |
| `lamp_views` | 16 | Shadow views of lamps in a frame, 1 to 16 |
| `lamp_distance` | 1 | Factor on how far away a lamp still has shadows |
| `reflections`, `indirect` | 1 | `0`: the passes of screen space reflections, of indirect light, are left out. Without the first, water shows dark squares and a green glow |
| `rt_off` | 0 | `1`: no search for what goes into the ray tracing structures |
| `lighting` | 1 | `0`: the title does no lighting at all: surfaces are black, sky and HUD stay. For measuring, and for a lighting of our own |
| `sun_maps_off`, `rain_maps_off`, `mirror_off` | 0 | `1`: the sun's shadow maps, the rain maps, the mirror picture are not drawn |
| `queue_mask` | 56911 (`0xDE4F`) | The passes that may go to the title's second queue, a bit each, 0 to 65535. `0`: every pass on the one graphics queue. Only clears bits. A trial, in no settings file: see [below](#what-it-does) |
| `lod0` to `lod6` | 1 | Factors on the distances of the seven detail levels |
| `people_lod`, `vehicle_lod` | 1 | The same for people and vehicles |
| `lod_scale` | 1 | The settings' factor for all of them; the title takes at least 1 in story scenes |
| `vehicle_lod_bias` | 0 | Added to a vehicle's factor: `-0.3` turns cars simple earlier |
| `decal_dist` | 1 | Factor on the distance of decals |
| `small_cull` | 1 | Degrees: a smaller object is not loaded |
| `far_faces` | 20 | Metres from which a face seen only in a shadow keeps a plain shape |
| `hair_step` | 0 | Lower thins hair out with the distance: `-4`, at the least `-8` |
| `anim_far`, `anim_far_8` | 50, 1000 | Metres from which people are animated every third frame |
| `people_every` | 1 | `4`: people far away get a new pose in one of four frames at least, and walk on in between; 1 to 16 |
| `people_from` | 25 | Metres from which `people_every` counts, 5 to 1000 |
| `motion` | 1 | 0 to 4; with `0` people's motion turns simple at the shortest distances |
| `people`, `scenario_people` | 1 | Factors on the people that walk about, that stand in scenes. Story people stay |
| `people2`, `scenario2` | 0.75, 1 | Set by the title with the two above. Nothing was found that reads them |
| `people_share` | 1 | Share of the most people there can be, 0 to 1; 1: the title's own number |
| `traffic`, `parked` | 1 | Factors on driving and on parked cars |
| `tex_distance` | 1 | Factor on the distance up to which a texture level is wanted |
| `stream_dist_a`, `stream_dist_b` | 2 | How much farther away than it is an object counts when it is to be loaded: `4` loads less |
| `tex_budget` | 2147483648 | Bytes of streamed textures and models the title may hold, 1879048192 (1,792 MiB) to 4170186752 (3,977 MiB). Only raises it: `0x90000000` (2,304 MiB) costs up to 256 MiB of memory, and is meant to end the search for room that keeps the streaming thread awake while the budget is full (not proven yet). The title's number here is what [`BAREMETAL_STREAM_BUDGET_MIB`](../switches.md) made of its 3,977 MiB. With [`BAREMETAL_STREAM_GROW`](BAREMETAL_STREAM_GROW.md) the larger of the two counts, and `tex_budget=title` ends the growth |
| `meters` | 16 | Channels each loudness meter of the sound mixer measures: `0` leaves its filters out. The sound itself does not pass through them; what reads the loudness (the automatic volume) sees the last one |
| `voices` | 235 | Sounds that are mixed at once, the loudest first; the others run on unheard. Not below some 100: with `32` nearly everything between two lines of speech is gone (see [Measured](#measured)) |
| `voice_budget` | 1500 | What they may cost together |
| `sound_low_now`, `sound_mask` | 0, 0 | `1` and `3` together: a sound gets its full update every fourth time (`7`: every eighth). The title clears the mask in every frame, so it works only while it is held here. `1` as the mask takes other paths that never run in this build |

`task:<hex offset of its graph's word>/<hex hash>=<n>` has one task of the title's frame run in one of n frames,
2 to 16, or in none with `0`. What comes after it in the graph runs all the same. Most tasks hand something
over to others, often by turns between two buffers: leave a task out only when it is known what reads its work.
`task:9F13F20/9E079FC7=4` works out the rooms and openings around the sounds in one of four frames.

## What it does

The values are looked at once a frame, at the end of a frame of the title's render thread. There the jobs that
record have ended, and the main thread waits for leave to start the next frame. Only what differs is
written, with one aligned store. When the title has written a value itself (a level load, a cutscene), that is
its own from then on, and the held one is back before the next frame. An item that goes gives the title's own
value back.

- `cascade_limit`, `lamp_views`, `voices` and `voice_budget` only lower the title's number: it has no room for
  more.
- `cascades` only takes away from what the title draws itself. A cascade that is left out is not cleared any more
  either, and what is in its part of the map would keep the sun from everything that far away: people, boats and
  the sea were dark. So the sun is off for one to three frames before a cascade is left out, and the title clears
  the whole map then. It has two maps, play takes another than most cutscenes, and a reset makes both anew: the
  same happens when it first uses one that has not been cleared. The log has the line below each time. After a
  cutscene that sets the cascades itself, the far shadows of one frame can stay in the part that is left out.
- `queue_mask` only takes bits away from the title's word, as `cascades` does; no shadow map is cleared for it.
  A pass asks for its bit before it goes to the second queue (fifteen places, +0x522dda0). The title copies the
  word once a frame for the threads that record (+0x2629530), and the values are written while none of them
  records, so a frame is recorded with one value. `0` is a state the title's code has: that copy is 0 by itself
  while its byte +0xa943959 is 0, and four of the fifteen ask for a bit its own number has clear, so the path
  without the queue runs in every frame. This build sets that byte at its start, so by itself it never runs with
  all bits clear. With `0` no work of one queue waits for a value of the other. Set once on a phone with a
  debugger (23 December 2026, build 2141, 94 frames): the same picture, frames 4 to 7 % shorter, the graphics
  chip's time 5 to 8 % longer. Not tried from the start of a world, and not where the graphics chip is the
  limit. When the title sets bits again (+0x5eb7410 ORs `0x42` into it, at its start), they are cleared again at
  the next frame's end, and what it wrote is its own number from then on. The bit `0x200` is also asked when
  targets are made, at the start and at every reset (+0x5793e50), and they are made another way without it. So
  before a reset the word and its copy are the title's own again, and what is made serves both ways.
- `reflections` and `indirect` go from 1 to 0 only, once the title has made their targets. When the title
  makes its frame's resources anew (another resolution, back to the menu) it makes these targets only while
  the number is 1. It asks right before whether a reset is wanted, and that question is answered here: both
  are the title's own again before the answer. The water goes on reading the targets of `reflections` when
  nothing fills them any more: that is what the squares and the glow are, seen on a PC. On an iPhone it saved no
  time that could be measured (+2.6 ±4.2 ms of the GPU's a frame), so leave it at the title's number;
  `reflections=title` in the file brings the water back within ten seconds.
- `tex_budget` only goes up, to the size of the title's pool at the most. When a lower one is asked for, or the
  item goes, it never goes below what is handed out at that moment, and follows that down frame by frame until
  it is where it was asked to be. The raise of `BAREMETAL_STREAM_RELIEF` is left alone. On the way down
  the title is refused every load, as at any full budget: to go lower, a new launch is gentler.
- `meters` is a word of each loudness meter. They are looked for every 60 frames, as the title makes more of them
  at a load; one that does not look like a meter is not written. The log says how many there were at the change.
- `people_every` uses the title's own way for people who are not in the picture: a pose is worked out in some
  frames only, for all the time since the last one. The title does that for eight people a frame; here everyone
  beyond `people_from` is among them, and whoever was drawn and has waited n frames gets a pose. People the title
  keeps out of it (stories do) stay out, and so does everyone nearer. At few frames a second it is seen. Together
  with `task:` it is taken back in a loading screen and before a reset, for as long as they last.
- A `task:` that is not found exactly once, or that the title itself leaves out at times, gives one warning and is
  looked for again every 120 frames.
- `rt_off`, `lighting` and the `_off` names after it are bytes in the title's drawing phases. Each phase is looked for in the title's list (30 to
  60 phases, each address checked before it is read); a list that looks different gives one warning, and the
  other values are held.

Only the build whose data is known is touched (link time and size in the image's headers, and the code that is
replaced); another gives one warning. The iOS app starts this (`crates/baremetal-hle/src/launch.rs`); the macOS
app does not.

The log says what is held and what the title had there, once at the start and at each change of the file:

```
title values: BAREMETAL_TITLE_VALUES asks for rt_off, cascades; held once the title draws
title values: 2 held: rt_off=1 (the title's 0), cascades=243 (the title's 255); given back: sun_min (off to clear the shadow map)=0.0005
```

Code: `crates/baremetal-hle/src/modules/title_values.rs` and the folder beside it.

## Measured

The switch itself has not run on a phone yet. The same places were set on one with a debugger (23 December
2026, story scene in a room at 2 to 3 frames a second, windows of 16 to 22 s, energy of the whole chip for a
frame; the last columns are the windows with the title's own numbers right before and after, and the change
against their mean):

| Set | Draws | Dispatches | Energy a frame | Before, after | Change |
|---|---|---|---|---|---|
| `sun_min=1e9` | 2,759 (title 4,495) | 3,098 | 1.06 J | 1.50, 1.08 J | -18 % |
| `cascades=0xF1` | 3,102 (title 4,482) | 3,115 | 0.97 J | 1.37, 1.13 J | -23 % |
| `rt_off=1` | 4,453 | 2,745 (title 3,211) | 0.97 J | 1.08, 1.10 J | -11 % |
| `voices=32` | 4,343 | 2,392 | 0.72 J | 0.88, 0.74 J | -11 % |
| `lod0=0.5 lod1=0.6 lod2=0.6 lod3=0.7 lod4=0.8 lod5=0.5 lod6=0.8` | 4,224 (title 4,476) | 3,013 | 1.09 J | 1.13, 0.95 J | +4 % |
| `reflections=0` | 4,373 | 3,036 | 1.52 J | 1.10, 1.37 J | +23 % |
| people and cars at 0 (`people_share`, `people`, `scenario_people`, `traffic`, `parked` and four more places), in a street | 1,214 (title 2,652 and 3,019) | 2,544 | 0.69 J | 0.79, 1.58 J | -42 % |
| the same in the room, two windows | 4,547 and 4,507 | 3,315 and 3,221 | 1.45, 1.04 J | 1.39, 1.12, 0.87 J | none seen |
| `tex_distance=0.5`, three windows | 4,463 to 4,535 | 2,790 to 3,132 | 0.96, 1.42, 1.07 J | 0.92, 1.13 J | none seen |

The draws and dispatches are sure. The energy is not: windows with the same work differ by up to 60 %, and most
sets had one window. The names that are not here have not been measured.

`voices` was tried again on the phone on 23 and 24 December 2026 for what is heard. In the yard at the start, with nothing
else changed, `32` took the title from about 1,250 packets of sound a second to 82 and the loudest moment of a second from
-37 to -48 dB; both came back with `voices=title`. The yard mixes 194 sounds with all its people, 85 with a quarter of
them, 68 without any. In play, seconds under -40 dB were 19 % of 559 with `32` and 2 % of the next 819 with all (not the
same places). 1,250 packets a second are 6 to 7 % of a slow core, but the thread that decodes them has to get one: in the
first loud scene with all voices it did 2,500 a second, and the few seconds in which it had a core show that at least 5,300
were asked for: on average more than half of a sound was missing, and speech is not served first. All voices therefore go
with the word `sound` in `BAREMETAL_THREAD_CLASSES`, which puts that thread right under the mixer. A build that does not
know the word is better off with `voices=96` (not tried).

A frame's look at 25 values takes under 0.1 µs on a PC, 0.5 µs when none of them is in its caches, 0.9 µs when all
have to be written as well (`title_values::hold::tests::cost`). The look for the meters (`meters`, every 60 frames)
asks the kernel for each address and has not been timed on a phone, where the title had 6 of them.
