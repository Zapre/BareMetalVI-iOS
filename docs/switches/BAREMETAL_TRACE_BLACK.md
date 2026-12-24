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

It looks at draws that write four or more targets (the title's main pass), at later ones that take textures by index
into a colour target over depth, and at those that do so without depth: they compose a texture. Both the pixel and the mesh
stage count. People's and composing draws have a round of their own, so that many other draws do not keep them waiting. What
compute programs read is not looked at. The lines:

- `black: reason=... entry=... from=... key=... address=... 128x128 format=... dropped=... uploads=... covered=...
  last_right=<picture> program="mesh <hash> pixel <hash>" surface=... name=... since picture ...` once a texture was
  drawn wrong over 3 pictures. `from` is `Table(slot, offset)`, `Index(offset in the material)` or `Word` (further away:
  [`BAREMETAL_TEXTURE_WORDS`](BAREMETAL_TEXTURE_WORDS.md)), with `Mesh` before it for the mesh stage.
- `black: read by a composing draw: reason=...` at once: what it composed keeps the fault.
- `black: ended reason=... after ... pictures (from..to, ... s): <what ended it>; ...`.
- every 10 s a count: textures and pictures by reason, the material draws and textures looked at, samples whose index nobody
  follows, and the trace's own cost in microseconds a picture. If no reason of this host's was there, no memory unmapped and no
  composed texture gone dark, a second line `black: nothing was wrong with this host's textures in these 10 s`.

The reasons: `emptied_as_covered` (another placement lies over its memory, its entry was emptied), `given_up` (for room),
`address_taken`, `never_made`, `entry_empty`, `other_texture`, `old_texture`, `unfilled`,
`zeros_memory_has_more`, `black_memory_has_more`, `fine_level_behind`; the title's own `memory_unmapped`, `went_dark` (memory is
black now, and was not) and `zeros_as_the_title` (counted only: many masks are empty); and for a texture the chip wrote, whose
smallest level is read, `chip_written_went_dark` (it had a colour before) and `chip_written_black` (counted only).

At most 4 lines a second for people's draws and 4 for the others; what is left out is counted and kept for 15 s for the owner's mark.

## The owner's mark

Hold both sticks of the controller in for a second when something is black. The trace then writes what was wrong in the 15 s
before, with or without a line, and in the next 3 s, three times, the textures of 40 draws with their state, and the first
constants of each: draws with something wrong first, then people's, then things near the camera (a texture 512 texels wide on
the host), of each the largest textures first. The app writes
`owner mark: unix_ms=... frame=...` at the same moment.

## Read with

- `BAREMETAL_TRACE_CLOTH` for the colour rows of a garment.
- The switches that repair two of the ways: [`BAREMETAL_TEXTURE_WORDS`](BAREMETAL_TEXTURE_WORDS.md) and
  [`BAREMETAL_EMPTIED_TABLES`](BAREMETAL_EMPTIED_TABLES.md).

## Measured effect

None on a phone yet; the 10 s line says what it cost there. The time set is for looking alone. Going through the draws comes
on top: 0.5 to 0.9 ms for 10,000 of them on the PC. There a draw looked at for the first time took 6.5 microseconds and one
looked at before 0.25.

A town of 15,000 draws (6,000 different, 500 of people), on the PC: with 3,000 microseconds people's were all looked at in 2
pictures and everything in 15, for 4.3 ms a picture; with 1,500 in 3 and 99; with 400 people's in 6 and everything not within
400. So take 3,000 where there is much to see. A state shorter than a round may be missed. In the three pictures a mark tells
of it takes up to 20 ms.

## Added by

The branch `energy/black-any`, for skin, clothes and things around the player that turn black.
