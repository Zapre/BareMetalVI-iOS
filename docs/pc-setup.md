# BareMetal VI Setup, the program for the PC

One file for Windows that makes the game set and brings it to the iPhone. It needs no installation, no administrator, no
Python and no internet. It does the work of `tools/ios/make_set.py` and `tools/ios/pack_graphics.py`, with a window.
What the iPhone does with the set afterwards is in [first-setup.md](first-setup.md). The code is in
`apps/baremetal-setup-pc`.

## Using it

You need your own copy of the game (version 1.0.2.1), its finished packs, the films file and the graphics programs. The
program looks for them on the PC's drives and shows what it found; **Change** next to each names another folder. Without
packs it cannot make a set, and its first window says so.

1. Start `BareMetal VI Setup.exe`. The program is not signed, so Windows may ask once whether to run it.
2. Look at what was found and press **Choose where to copy**.
3. Choose one:
   - **iPhone**, with the cable. BareMetal VI has to be installed on it and closed. This program cannot install it: it is
     a file that ends in .ipa, and a signing service puts it on the iPhone. If the app from before is still beside the
     new one, the set goes to the new one (`org.baremetalvi.app` before `org.baremetalvi.ios`). Windows needs Apple's
     service for the cable; if it is missing, the program says how to get it (Apple Devices, free in the Microsoft
     Store).
   - **USB drive**, formatted as exFAT. FAT32 and NTFS drives are named and cannot be chosen: the first cannot hold
     files this large, the second cannot be read by an iPhone.
   - **Folder on this PC**, for later.
4. Wait. The window can be closed, the copy goes on. Then do what the last page says.

Pause, stop, a pulled cable, a switched off PC: the next start goes on where it was and copies almost nothing twice. At
most what was under way at that moment comes again, a few pieces of up to 64 MB. A set that `make_set.py` began can be
finished here and the other way round; the finished list is the same. On the iPhone the list `set.json` goes last. Files
of the set that are there and right are not sent again. Another file of the same name is replaced only after a question
that names it and its size. Saves and settings are never touched, and 4 GB always stay free.

What it copies to an iPhone is planned anew each time the cable was out, and just before `set.json` goes over every file
is looked at once more, so the list never speaks of a file that is not there. An iPhone is told from another one by a
hash of its own number, not by its name. A drive is known by a random number in `set.json.work` (`{"set": "..."}`), and
a finished set by its list: another drive under the same letter gets nothing, and the program waits for the first one.

Another finished set in the folder is replaced only after a question. If names, sizes or hashes that are known already
differ, it asks before the first file; if that only shows while the files are read, it asks then. After the answer the old
`set.json` goes first, then the files only the old set had. Nothing is ever written into the folder of the game or on
top of the packs, however the path is spelled.

**Check files** compares a finished set with its list. If something is damaged and the game and packs that are chosen fit
the list, **Repair** writes only the damaged parts again. Each is compared with the list before it is written; other
packs are refused.

Its notes and its log are in `%LOCALAPPDATA%\BareMetal VI Setup`. The folder can be deleted when no copy is under way.
The log holds folder names of this PC, but no name of the person or the iPhone.

## How long it takes

| | | How we know |
|---|---|---|
| Finding everything | usually 1 to 5 seconds, twice in many starts 24 and 37 seconds | measured on one PC, 18,500 folders; why it was slow twice is not known |
| Making the set in a folder | whatever the drive can write; hashing alone does about 2 GB a second on at most half the cores | measured with a small set and with a pretended iPhone |
| To the iPhone | 60 to 85 minutes for 115 GB | worked out from 23 to 32 MB a second, measured with another tool; not yet measured with this program and a real iPhone |

## Building it

```
python tools/pc/pack_setup.py --to FOLDER [--pictures FOLDER] [--icon PNG]
```

This builds the program and refuses a file that another PC could not run or that names folders of this one. An ordinary
`cargo build --release` is not for giving away. `--pictures` adds the scenes of the app's pages, which are not in the
repository. `--icon` takes a square picture for the icon of the file and its window, and needs Pillow.

To try it without a window: `--quiet` prints the address of its page, `--own FOLDER` puts notes and log elsewhere,
`--no-iphone` never asks Apple's service for an iPhone. Without that switch it asks every two seconds, and a new iPhone
may show its question whether to trust this PC. Built with `--features stand-in` it takes `--made-up FILE`: drives,
folders and an iPhone that do not exist (`around.rs`). If the file names a `service`, the real cable code talks to the
made-up iPhone of `baremetal-cable` there.

The page is served on 127.0.0.1 only, on a port and with a key that are new at every start. Every request without that
key, under another host name or from another page is refused (`server.rs`).

**The cable** is the crate `baremetal-cable`. `src/cable.rs` is the only place that knows it, and
`src/tests/joined.rs` proves both together against its made-up iPhone: unplugged, paused, locked, not trusted, full, bytes
that arrive wrong, another file of the same name. `pack_setup.py` refuses a program that has the made-up iPhone in it.

## What is missing to pack the game itself

The program starts from finished packs. Making them from the game's folder alone (about 224 GB) is a piece of work of
its own. This is what it took on a PC with 24 threads, from the logs of the packs made on 10 December 2026:

| | Time | Size | Could it go into the program? |
|---|---|---|---|
| Archives: unpack, pack again with stronger settings | 6.3 hours, 12 processes | 124 to 89 GB | Yes. The tool is in Python; the parts it uses (xz, zstd, deflate) exist for Rust. |
| Textures | 1.6 hours | 62 to 15 GB | Yes. A small C++ library with a free licence. |
| Sound, to Opus | 2.2 hours | 8.6 to 5.2 GB | Yes, with libopus. |
| Films, to AV1 at 720p or less | 9.2 hours, 3 side by side | 12.2 to 1.9 GB | Yes, with an encoder of several MB. They are read with the video library that lies in the game's own folder. |
| Second form of the packs, which loads quickly | 1.5 to 3 hours | about the same | The packing, yes. It also needs lists of what the game reads when, recorded in runs; these would have to be made without content of the game. |
| Graphics programs | not measured from the start | 6.4 to 4.2 GB | Only in part. They need Apple's Metal Shader Converter, which may not be handed on: everybody has to install it. The shaders themselves were recorded in a run of the game; getting them out of the archives instead is not solved. |

Together this is most of a day of computing, partly side by side, and about 240 GB of free space. The tools for the
packs, textures and sound are in `tools/rebuild`, which makes the present packs again from the game and is a program of its own;
it takes the films and the graphics programs as finished files. INFERENCE, not measured: archives, textures, sound and films could be moved
into the program one after the other, and the first two save most of the space. The graphics programs are the part that
decides whether "from the game's folder alone" is possible at all.
