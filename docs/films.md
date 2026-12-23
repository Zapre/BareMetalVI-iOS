# Films from the phone's video hardware

`BAREMETAL_FILMS=on` (off by default) plays the title's films from converted files with the system's AV1 decoder. The
title's own film library (`Bink2Scarlett.dll`) decodes pictures in lifted code on the processor; with this it does
everything but the pictures.

## How a clip is played

1. The title opens a clip of an archive. The library reads it through the title's functions, which end in `ReadFile`
   (`host_posix/files.rs`). The first read of a clip that is in the film file decides who plays it: three pictures are
   decoded, and the samples of the third must be exactly those FFmpeg gave on the PC. If they are, the clip is ours
   until the app ends, if not the library's. `BAREMETAL_FILMS=any` plays it all the same, for a look at what is wrong.
2. Reads of a clip that is ours are answered with its *sound clip*: the clip's own header, tracks, key frame marks and
   sound packets, and 8 bytes in place of each picture. Bytes between clips come from the archive or its pack.
3. After `BinkOpenWithOptions` the library's video is switched off (`HBINK+0x44`, what `BinkSetVideoOnOff` writes).
   Clock, sound, skipping, jumps, loops, volume and all numbers the title reads are the library's own work.
4. `BinkDoFrame` and `BinkDoFrameAsyncMulti` are followed by a copy of that frame's picture into the buffers the title
   registered: full range BT.601 as the library writes it, at the clip's own size, the matte included.

A file `films.alone` beside the film file says that the title's own form of its clips is not on the device any more. Then
a clip that does not play here is dark, with its sound, instead of a read that fails. `BAREMETAL_FILMS` is then on
unless it is switched off by name, so that a lost settings file does not leave the title with zeros to play.

If a decoder fails later it is made anew at the key frame before; until it is back the last picture stays up. The
title waits 250 ms for a picture that is late, 1.2 s after a jump, and 20 ms for each one after that. The film file of
23 Dec 2026 has a key frame at least every 300 frames (the median clip's longest gap is 218), so after a jump far
behind a key frame, or a decoder lost there, the picture can stand still for 1 to 3 seconds (measured on a PC with
FFmpeg). A film that falls further behind meanwhile goes on from where the decoder is; it does not begin again. Only
more key frames in the film file would make the pause shorter.

What this saves on the phone's processor is not known. The copy in `picture.rs` runs there for every picture, and with a
change of size it cost more time on a PC than the title's whole library did for the same clip. The reason for the film
file is storage.

The code is in `crates/baremetal-hle/src/modules/films`: `mod.rs` (the library's calls), `pack.rs` (the film file),
`player.rs` (the thread that decodes ahead), `picture.rs` (range, matrix, size), `video_toolbox.rs` (the decoder; the
system's libraries are opened by name, the app is not linked with them), `host.rs` (the title's imports).

## The film file

`<BAREMETAL_GPK_DIR>/films/films.bin`, made by `tools/films/pack_films.py`, checked by `tools/films/check_pack.py`.
Little-endian.

| Part | |
|---|---|
| Header, 64 bytes | `BMFILMS1`, version (2), clips, place and length of the index, its CRC-32, archives, length of the file |
| For each clip | the sound clip; the table and units of its pictures; the same for its matte |
| Index | 64 bytes for each archive's name below the game's folder, 128 bytes for each clip, by archive and place |

A clip's record: archive, flags (bit 0: it has a matte; bits 1 and 2: how many times its colours were changed from
BT.601 to BT.709), the bytes `[from, to)` of the archive it stands for, its
size, the sound clip's place, length and CRC-32, width, height, frames, rate and its divisor, the size of the coded
pictures, where the sound clip's second frame starts, the places of the two tables, their lengths and CRC-32s, the
CRC-32 of the clip's first page, its tracks, and the CRC-32s of the third picture's samples and matte. A table is the
length and bytes of the decoder's configuration (`av1C`), then for each frame the unit's length (highest bit: a key
frame) and CRC-32.

The library's handle does not say which clip it is of. The place of the second frame does: the packer makes it
different for any two clips of the same size and length.

## Converting

`tools/films/convert.py` makes the clips from the planes the title's own library decodes, without a change of matrix.
The converter of 10 Dec 2026 did change it: once for long clips, twice for the 604 it searched on as a whole (FFmpeg put
a second conversion in front of the encoder, because the raw file between two steps had lost its colour tags), and in
the same way it widened the range of all 61 mattes, which cannot be undone. The packer writes down how often, and
`picture.rs` turns it back.

## Checks

`tools/film-check` runs this code on Windows with the title's own library and FFmpeg in place of the hardware. See the
head of its `src/main.rs`. `clips` compares pictures and gives the decoder all the time it wants (60 s), so its "0 late"
says nothing about time; `title` and `faults` use the app's own waits. The tool has no sound system, and without one the
library never asks the title to skip pictures: skipping, and playing with sound, are not tested by it. Film files and everything else made from the game stay outside the repository.
