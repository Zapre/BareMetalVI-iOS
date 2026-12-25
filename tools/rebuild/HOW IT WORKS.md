# How the game files are made again

`BareMetal VI Rebuild.exe` is only a window. It starts `tools/whole.py` with the Python that lies in `tools/python`, and that does
the work. `If the window does not open.cmd` starts the same program with questions in a text window. Nothing has to be installed,
nothing is loaded from the internet. This page is for whoever wants to repair or change it.

## The five steps

| step | program | goes on after a stop |
|---|---|---|
| 1 the tools, the folders, the room; every byte of the game is read; what cannot be made is copied | `whole.py`, with the parts of `rebuild.py` | yes, a file that was read is not read again |
| 2 the game's program, translated for ARM | `arm_program.py --game GAME --out "rebuild work/program" --jobs N --lines` | it has to |
| 3 the files of the game | `rebuild.py`, unchanged, below `whole.py files` | yes, see below |
| 4 the app | `app_package.py --game GAME --program "rebuild work/program/ARM program" --out "BareMetal VI.ipa"` | made anew |
| 5 the last look: the app is whole, unsigned and has the `libgame_scarlett_master.dylib` of step 2; every file of the set is there | `whole.py` | |

A step says `PROGRESS <per cent> <seconds left, or -1> <text>` (the seconds may be left out) and, when it cannot go on, `PROBLEM <what
the person can do>` (several such lines are one text) or, as `rebuild.py`, "This does not work yet:" with the text below it, and ends with 0 when it is finished. All else it says goes to `rebuild work/details.txt`. For a stop its input is closed;
some seconds later it is ended with all its helpers, so it has to be able to go on after that as well. It finds its own tools beside itself.
`rebuild work/steps.json` notes the finished app and the finished set with size and time: a later start does not make them again,
unless `files.json` (the tools) changed.

The result never goes into this folder. It is there to be carried away, and there is no app in it.

The window is one C# file, `window/Window.cs` in the repository. `build_window.py` compiles it with the compiler that lies in Windows;
it needs .NET Framework 4, which is part of Windows 10 and 11. `test_whole.py` tries all of it with a made-up game (`stand_in.py`).

It makes the files of the game. It does not make the app, and there is no app (.ipa) in the folder: see "The app" below.

In the folder lie `rebuild.py` (the program), `recipe.json` (each file: its way, its size, its SHA-256), `files.json` (the sums of the tools),
`phonepack2_map_go_on.py` (the map's first round, able to go on after a stop), `repack_first_five.py` (the second round as it was
for the first five picture archives: their dictionaries are xz, not zstd; `dictionaries` in the recipe). In the repository, under
`tools/rebuild`, lie also `gather.py` (writes the recipe, puts the folder together, moves out what does not belong there, looks it over, zips it),
`build_tools.py` (compiles the four small programs), `prove.py` (byte comparisons over parts), the tests, and the scripts of `stage1`, `stage2` and
`lists`. Everything else in `tools/` and `finished/` was made from the game or by others and never goes into the repository: `README.md` there
names each thing and where it comes from. Where a script speaks of `docs/STORAGE.md`, a page of the workshop, read the heads of `phonepack2.py` and of
the app's reader, `crates/baremetal-hle/src/modules/gpk.rs`: they describe the packs.

## Another PC

The folder may lie on any drive, in a path with spaces. Windows 10 or 11, 64 bit; Python and Microsoft's runtime files are in it.
It needs a processor with SSE4.2 and POPCNT (x86-64-v2): numpy 2.5.5 and 2.4.3 are built for that, and the program asks them at the start.
Nothing needs AVX2, but numpy, opus and Intel's picture encoder (in `halfpack.exe`) use it where it is there, and the present set was made with it.
Without it a sum may be rounded differently, and an archive may come out with other bytes; then `gpk_check.exe` decides, as below. AVX-512 changes
nothing: none of the three was built with it.

What Python compiles for a quicker start goes to `rebuild work/python` beside the result and is deleted at the end.

## The two rounds

Each archive of the game (`.rpf`, `.ttpf`) becomes one pack (`.gpk`, format GPK2) with a note beside it (`.gpk.done`).

| round | made | with | what it does |
|---|---|---|---|
| 1 | 10 December | `stage1`, `libs1` (numpy 2.5.5, zstandard 0.26.0, deflate 0.9.0) | the smallest pack: xz, blocks of 2 MiB, pictures with their top level left out |
| 2 | 23 and 24 December | `stage2`, `libs2` (numpy 2.4.3, zstandard 0.25.0) | the same content in a form that a phone unpacks quickly, and the pictures sharp again where the game shows them |

Round 2 takes over many streams of round 1 as they are. So both are needed for the same bytes. **The versions matter**: another
zstandard or numpy gives other bytes. The pack would still be right, but no longer the known one.

`first` in the recipe is the way through round 1:

| `first` | archives | what is run |
|---|---|---|
| `rpf` | most `.rpf` | `phonepack2.py rpf`, then `gpk_post.py` |
| `map` | `levels.rpf` | the same with `phonepack2_map.py`: it was made first, with the tool of 13:29 of that day (other xz settings for some streams). It is run through `phonepack2_map_go_on.py`, which adds the journal of the newer tool: same bytes, but a stop does not cost everything |
| `bvh` | `*_bvh4.rpf` | with `--bvh-blob`: the console's light shapes are zeros, the app makes its own |
| `raw` | `shaders.rpf` | only `gpk_post.py --from-raw` |
| `movies` | `movies.rpf` | the same with `--movies`; the clips of that round are thrown away in round 2, so one byte stands for each |
| `audio` | `audio.rpf` | `awc_reencode.py batch` twice into the same folder (`--sfx-kbps 12 --music-kbps 12 --min-kbps 16`, then also `--dialogue-kbps 6`), then as `rpf` with `--awc` |
| `story` | `story000.rpf` | `awc_reencode.py` once with all four settings, then as `rpf` with `--awc` and `--movies` |
| `ttpf` | pictures | `phonepack2.py ttpf --map ttdb_map2.jsonl --drop-top 512 --lambda 2.0 --half-top 512 --drop-scores drop_scores.jsonl --drop-psnr 0` |
| `ttpf-whole` | pictures of ui, graphics, lighting, vfx | the same with `--half-top 0` |

`second` is the way through `stage2/repack.py`. All get `--hot hot.txt --plain plain.txt --never never.txt`:

| `second` | archives | more |
|---|---|---|
| `archive` | all `.rpf` | `--films films791.txt` |
| `sharp` | most pictures | `--exact all --fast all` |
| `ground` | `ttdb_terrain_image_based_*_1` | `--exact held.txt --fast exact --ready dump.exe` |
| `held` | `ttdb_terrain_*_7` | `--exact held.txt --fast all --ready dump.exe` |
| `walls` | `ttdb_maps_*_7` | as `held`, and `--slow` |
| `rooms` | `ttdb_interiors_*`, the story's `ttdb_maps` | `--exact held.txt tops --fast all` |

The map then gets the order it has on the iPhone, where it came in portions: `map-head.bin` (header and tables) and the stretches
of `map-runs.bin`. Content and size of every entry are the same.

Before the work every archive of the game is read once and compared with `original_sha256` of the recipe. That is needed: a pack
made of a damaged archive is faithful to the damage, and the check against that same archive finds nothing. `files.json` has the sums
of the tools, which are compared at each start.

A finished file with the known SHA-256 is right, that is the check. If it has another one, `gpk_check.exe` (the app's own reader) has to read every
byte range and every stream of it against the original, as it was done for the present set.

## The lists, and where they come from

| list | what | can it be made from the game alone? |
|---|---|---|
| `ttdb_map2.jsonl` | which stream is which level of which picture | no: made with `ttdb_map2.py` from a memory picture of the running game |
| `drop_scores.jsonl` | how well a left out level can be made up | yes, `drop_scores.py`, needs `ttdb_map2.jsonl` |
| `hot.txt`, `plain.txt`, `held.txt` | what recorded runs of the game asked for, what the phone held | no: recordings |
| `never.txt` | picture levels the app never shows | from `ttdb_map2.jsonl` and the app's rules |
| `awc_index*.jsonl` | the sounds in the two archives | yes, `awc_index.py` |
| `movies_done`, `films791.txt` | the clips and where they lie | yes |

All of them lie in `tools/lists`. They are the reason why this folder is needed and the game alone is not enough.

## What is in `finished` and why

| file | why it is not made again |
|---|---|
| `films+films.bin` | 791 clips as AV1. Many hours of a video encoder with several threads, whose result is not the same every time. |
| `library-cache+entries.bmc`, `translations+...+entries.bmc`, `library-cache+PREBUILT`, `compile-once` | 62,059 graphics programs. Apple's converter makes them, and what is converted was collected in runs of the game on the PC and the phone. |
| `BareMetal VI Setup.exe` | the program that brings the set to the iPhone. |

### The graphics programs

`examples/prebake.rs` of the repository, with `metalirconverter.dll` of Apple's Metal Shader Converter for Windows (4.0.3, GPU family 1010, iOS 26),
once for each kind of question: `prebake <containers> [--rect] [--dual]`, `--pairs <log> [--mesh]` for pairs of programs, `--misses <folder>`
for what the phone asked for and did not find. `tools/ios/pack_graphics.py` then makes the two files `entries.bmc`. The 19,061 programs of the
console as they were collected stay on the workshop's PC, Apple's converter is not in this folder.

### The app

The app consists of our program (Rust, for the iPhone), its pages and pictures, and of the game's own program, translated ahead of time to
arm64 and compiled. `arm_program.py` makes the last one from the game (step 2), `app_package.py` puts all of it together (step 4).
No finished app is in this folder.

## Making it fit a newer set

When the present set or the graphics programs change, on the workshop's PC, in the repository's `tools/rebuild`: `python gather.py recipe`, then
`python gather.py finished`, `python gather.py clean`, `python gather.py zip`; `python gather.py --help` says which folders they want. The first one stops when a file is not what the plans say, and writes `files.json`
anew: without that the program would call the changed tools damaged. `python gather.py look --all` and `test_rebuild.py` say if an app, a file nobody
needs or a word about the PC it was made on is in the folder. A result folder of an older recipe can be used on: only what changed is made again.
