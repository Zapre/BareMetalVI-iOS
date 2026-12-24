# `BAREMETAL_TRACE_BLACK`

Says of the textures the picture's materials sample which can only give black or a wrong colour because of what this
host did with them, for any surface: skin, clothes, walls, cars. It says as well when nothing was wrong here: then a
black surface is black by the title's own constants or by its light, or by a sample the analysis does not follow.

## Default

Off: the lists that ran are not kept for it, and nothing is read or written.

## Values

`1` turns it on with 400 microseconds a picture; `<microseconds>` (50 to 20000) sets that time;
`<microseconds>,<file>` also names the file of shader names (`black-names.txt` otherwise, in the app's Documents folder on
iOS): lines of a pixel shader's hash, a space, its name. Without the file a line has the hashes, and people's draws are not
told from others.

It looks at draws that write four or more targets (the title's main pass) and at later ones that take textures by index
into a colour target over depth. The lines:

- `black: reason=... entry=... from=... key=... address=... 128x128 format=... dropped=... uploads=... covered=...
  last_right=<picture> program="mesh <hash> pixel <hash>" surface=... name=... since picture ...` once a texture was
  drawn wrong in 3 pictures. `from` is `Table(slot, offset)`, `Index(offset in the material)` or `Word` (further away:
  [`BAREMETAL_TEXTURE_WORDS`](BAREMETAL_TEXTURE_WORDS.md)).
- `black: ended reason=... after ... pictures (from..to, ... s): <what ended it>; ...`.
- every 10 s a count: textures and pictures by reason, the material draws and textures looked at, samples whose index nobody
  follows, and the trace's own cost in microseconds a picture. If no reason of this host's was there, a second line
  `black: nothing was wrong with this host's textures in these 10 s`.

The reasons: `emptied_as_covered` (another placement lies over its memory, its entry was emptied), `given_up` (for room),
`address_taken`, `never_made`, `entry_empty`, `other_texture`, `old_texture`, `unfilled`,
`zeros_memory_has_more`, `black_memory_has_more`, `fine_level_behind`; and the title's own `memory_unmapped`, `went_dark` (memory is
black now, and was not) and `zeros_as_the_title` (counted only: many masks are empty).

At most 4 lines a second; what is left out is counted and kept for 15 s for the owner's mark.

## The owner's mark

Hold both sticks of the controller in for a second when something is black. The trace then writes what was wrong in the 15 s
before, with or without a line, and in the next 3 s, three times, every texture of the draws of people and of
things near the camera (a texture 512 texels wide on the host) with its state, and the first constants of the draw. The app writes
`owner mark: unix_ms=... frame=...` at the same moment.

## Read with

- `BAREMETAL_TRACE_CLOTH` for the colour rows of a garment.
- The switches that repair two of the ways: [`BAREMETAL_TEXTURE_WORDS`](BAREMETAL_TEXTURE_WORDS.md) and
  [`BAREMETAL_EMPTIED_TABLES`](BAREMETAL_EMPTIED_TABLES.md).

## Measured effect

None on a phone yet; the 10 s line says what it cost there. On the PC a picture of 2,700 material draws, each naming 16
indices and a chain, took 0.43 ms with the 400 microseconds set (0.53 ms at the longest), and 2.4 ms with no limit; a
texture looked at took 0.6 microseconds. The draws left over are looked at in the next pictures, so a full round of such a
scene takes some six pictures, and a state shorter than that may be missed. In the three pictures a mark tells of it takes up
to 20 ms, to look at all of them.

## Added by

The branch `energy/black-any`, for skin, clothes and things around the player that turn black.
