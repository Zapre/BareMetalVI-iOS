# The builder

The builder makes the game files for the iPhone out of your own copy of the game, on a Windows PC. The game is 224 GB as it is sold; the
files the builder makes are about 122 GB, in a form an iPhone can unpack quickly. A second program, `BareMetal VI Setup`, copies them to
the iPhone.

This folder is the source. What a person uses is the **ready folder** "BareMetal VI rebuild" that is put together from it (7.3 GB, about 1,800
files). The source alone does not make a ready folder: some parts come from recorded runs of the game and stay out of the repository.
[What you cannot do yet](#what-you-cannot-do-yet) says it plainly.

## What it does

1. It looks for your copy of the game and reads all of it once, to see that no archive is damaged. The game is never changed.
2. It makes each of the 79 archives (`.rpf`, `.ttpf`) into a smaller pack (`.gpk`), in two rounds.
3. It compares each finished file with a SHA-256 that is known. If a file comes out with other bytes, the app's own reader reads every
   byte range and every stream of it against the original, and the file counts only if all of that is right.
4. It puts the packs, the films and the prepared graphics together with a list (`set.json`). The app compares every byte with that list.

**The app, too: new, and not proven as a whole.** The game's own program has to be translated for the iPhone's processor (ARM). The source
for that is here since 25 December 2026, with a window for everything:

| Step | Source | State |
|---|---|---|
| Select your game's folder, start, stop, go on | `window/`, `whole.py` | works in tests; steps 2 and 4 were stand-ins there |
| 1. Check the game and the room | `whole.py`, `rebuild.py` | works |
| 2. Translate the game's program: x86-64 to C to ARM | `arm_program.py`, [`tools/lift-win`](../lift-win/README.md), `crates/baremetal-recomp` | the parts work and made the libraries of our app; this one-click form was started once and stopped before its end |
| 3. Make the game files | `rebuild.py`, `stage1/`, `stage2/` | works, see below |
| 4. Put the app together | `app_package.py` | written, not tried yet |

Until steps 2 and 4 are proven, translate the program with the commands of [`tools/lift-win`](../lift-win/README.md) and pack the app with
[`tools/ios/package`](../ios/package/README.md). Nothing else changes: you select your own, unchanged game, and it is only read.

## What you need

- your own copy of the game, version **1.0.2.1**, complete and unchanged
- Windows 10 or 11, 64 bit, with 8 GB of memory, better 16
- a processor with SSE4.2 and POPCNT (Intel or AMD from about 2010 on). With AVX2 it is quicker, and the present files were made with it
- 130 GB of free room for the result, on a drive with NTFS or exFAT
- the ready folder

No internet, no administrator, nothing to install.

## How to use the ready folder

1. Double-click `Rebuild the game files`. (That is the ready folder of today. The next one has the window: `BareMetal VI Rebuild.exe`.)
2. If it does not find the game by itself, drag the game's folder into the window and press Enter.
3. Press Enter for the usual place of the result, or name another drive.
4. Choose how hard the PC may work (1, 2 or 3) and leave it alone. You can stop at any time; the next start goes on where it was.
5. When it says so, start `BareMetal VI Setup` beside the result and copy the set to the iPhone ([docs/pc-setup.md](../../docs/pc-setup.md)).

## How long it takes

| What | Time | How we know |
|---|---|---|
| everything, with nearly all of 24 threads | about 11.5 hours | estimate |
| everything, with half of them | 13 to 14 hours | estimate |
| everything, quietly, with 3 threads | about 46 hours | estimate |
| reading the game once to check it (223.5 GB) | 200 seconds | measured, from a fast SSD |
| twelve archives with 2 threads | 1.4 hours | measured |
| to the iPhone, by cable | 60 to 90 minutes | worked out from 23 to 32 MB a second, measured with another tool |

**The whole was never run in one go.** What was proven, one by one: 17 archives, at least one of every way through the two rounds, and 30
sounds came out byte for byte as they are in the present set. With the programs built from this source, 11 small archives did.

## What is in here

| File | What it is |
|---|---|
| `rebuild.py` | the program |
| `whole.py`, `window/`, `build_window.py` | all steps in one run; the window for it; builds `BareMetal VI Rebuild.exe` with the C# compiler of Windows |
| `arm_program.py` | step 2: the game's program and its 16 libraries, translated and compiled for ARM |
| `app_package.py` | step 4: our own parts and the 18 libraries become an unsigned `.ipa` |
| `make_arm.py` | for the workshop: puts the compiler, headers, patches and sums together that steps 2 and 4 need |
| `stand_in.py` | plays the long steps in the tests |
| `stage1/` | round 1: the smallest pack. Archives, pictures, sound; `bcert` and `ttsynth/halfpack` are small programs for the pictures |
| `stage2/` | round 2: the same content in a form that unpacks quickly |
| `lists/` | the tools that made the lists; two of them need a memory picture of the running game |
| `dump.rs` | the app's own reader as a program (built with `tools/gpk-check`) |
| `build_tools.py` | builds the four small programs |
| `gather.py` | puts the ready folder together, looks it over, zips it |
| `prove.py` | compares parts with the present set, for the workshop |
| `test_rebuild.py`, `test_whole.py`, `test_arm.py`, `test_branch.py` | the tests |
| `HOW IT WORKS.md` | the two rounds, step by step. It is in the ready folder, too |
| `READ ME FIRST.txt` | what the ready folder says to whoever uses it |
| [THIRD-PARTY.md](THIRD-PARTY.md) | everything here that others made, with version and licence |

Elsewhere in the repository: `apps/baremetal-setup-pc` with `crates/baremetal-cable`, `crates/baremetal-setup` and `crates/baremetal-json` is
`BareMetal VI Setup`; `tools/pc/pack_setup.py` builds it; `tools/ios/make_set.py` puts a set together; `tools/gpk-check` is the app's reader for
the PC; `tools/gpk-pack/prdx.py` is used in both rounds.

## How to make the ready folder from this source

In a command window, in the root of the repository. `READY` is the folder that comes out, `BUILT` a folder for programs, both outside the repository.

1. **The scripts.** Python 3.11 or newer is enough for this.

   ```
   python tools/rebuild/gather.py program --to READY
   ```

2. **The four small programs.** This needs the Rust of `rust-toolchain.toml`, Visual Studio 2022 with its C++ part (the free Build Tools are enough), and
   the source of bc7enc_rdo ([THIRD-PARTY.md](THIRD-PARTY.md) names the exact state; the script compares it).

   ```
   python tools/rebuild/build_tools.py BUILT --bc7enc FOLDER-OF-BC7ENC_RDO
   python tools/rebuild/gather.py tools --to READY --built BUILT
   ```

3. **Python and its packages.** Python 3.14.6 goes to `READY/tools/python` (the 64 bit files from python.org: `python.exe`, the two `python3*.dll`, `DLLs`,
   `Lib`). The two rounds need different versions, and with other versions the bytes differ:

   ```
   python -m pip install --only-binary :all: --python-version 3.14 --target READY/tools/libs1 numpy==2.5.5 zstandard==0.26.0 deflate==0.9.0
   python -m pip install --only-binary :all: --python-version 3.14 --target READY/tools/libs2 numpy==2.4.3 zstandard==0.25.0
   ```

4. **Two libraries** go to `READY/tools/bin`: `libdeflate.dll` and `opus.dll`. THIRD-PARTY.md says which ones and where they come from.
5. **`BareMetal VI Setup`**: `python tools/pc/pack_setup.py --to READY/finished`
6. **What is not here** (the next table): from the workshop, with `gather.py recipe` and `gather.py finished`.
7. `python tools/rebuild/gather.py clean --to READY --kept ELSEWHERE` moves out what the program does not need, writes the sums of the tools
   and looks the folder over. `gather.py zip --to READY` makes one file of it.

Steps 1, 2 and 7 were run from this source. Steps 3 and 4 name what is in the present folder; the commands were not run again.

## What is not in the repository, and where it comes from

| What | Size | Where it comes from | Why it is not here |
|---|---|---|---|
| `tools/lists/ttdb_map2.jsonl` | 142 MB | `lists/ttdb_map2.py`, from a memory picture of the running game | it describes every picture of the game |
| `tools/lists/drop_scores.jsonl` | 23 MB | `lists/drop_scores.py`, from the game and the list above | the same |
| `hot.txt`, `plain.txt`, `held.txt`, `never.txt` | 20 MB | recorded runs of the game, and the app's rules | places inside the game's files |
| `awc_index*.jsonl` | 10 MB | `lists/awc_index.py`, from the game alone | lists every sound of two archives |
| `films791.txt`, `movies_done` | small | notes of the film encoder | lists the clips of the game |
| `tools/recipe.json` | 34 KB | `gather.py recipe`, from the logs of the present set | lists all archives of the game; without the lists above it is of no use |
| `map-head.bin`, `map-runs.bin`, `map-order.json` | 145 MB | `gather.py recipe`, from the present set | the tables of the game's map |
| `finished/films+films.bin` | 2.5 GB | the clips, encoded again as AV1 ([docs/films.md](../../docs/films.md)) | the game's films |
| `finished/…entries.bmc`, `PREBUILT`, `compile-once` | 4.3 GB | 62,059 graphics programs, converted with Apple's Metal Shader Converter and packed by `tools/ios/pack_graphics.py` | the game's graphics |
| Python, numpy and the rest | 90 MB | [THIRD-PARTY.md](THIRD-PARTY.md) | programs of others |
| the app (`.ipa`), the translated program, `arm.json`, `order.txt` | 200 MB | `arm_program.py` and `app_package.py`, from your game | they have the game's program in them |
| `tools/app`: the finished parts of the release app | 25 MB | the workshop | its source is not published yet |
| LLVM 19 (`clang`, `ld64.lld`) | 200 MB | [llvm.org](https://releases.llvm.org) | programs of others |

## What you cannot do yet

With this repository and your own copy of the game, and nothing else, you can **not** make a set that the app plays from. Three things are missing:

1. **The lists.** The picture map needs a memory picture of the running game. The tool that takes it is not here: it is a modification for another
   program and needs the game to run on the PC. The lists of what the game reads first come from recorded runs.
2. **The graphics programs.** The game's graphics programs were collected while it ran. Getting all of them from the archives alone is not solved.
   Converting them needs Apple's Metal Shader Converter, which everybody has to install for themselves.
3. **The app.** Its source for the iPhone is on the branch `main`. The release app with its setup pages, which reads the set made here, is not
   published there yet.

What you **can** do: build every program and script here, run the tests, read how each step works, and make the small pack of a single archive that needs
no list. That is a right pack, which the reader accepts, though not the final form. In the folder of steps 1 to 4, with `PYTHONPATH` set to `tools/libs1`:

```
tools\python\python.exe tools\stage1\phonepack2.py rpf GAME\script.rpf one.gpk
tools\python\python.exe tools\stage1\gpk_post.py one.gpk GAME\script.rpf script.rpf.gpk
echo whole | tools\bin\gpk_check.exe script.rpf.gpk script.rpf.gpk.more GAME\script.rpf
```

Please do not ask for the missing files, and do not post them. They are made from the game, and everybody has to bring their own.

## Tests

None of these needs the game:

```
python -B tools/rebuild/test_rebuild.py
python -B tools/rebuild/test_branch.py
python -B tools/ios/test_make_set.py
python -B tools/pc/test_pack_setup.py
cargo test --locked -p baremetal-json -p baremetal-setup -p baremetal-cable -p baremetal-setup-pc
cargo xtask policy
```

`test_branch.py` fails when a file of the game, an app, a program or somebody's personal data is in the builder, also in an older commit of the
branch. `BUILDER_BASE` names the commit it begins at, if there is no `main` beside the branch. With `REBUILD_FOLDER` set, `test_rebuild.py` also looks
a ready folder over.

## Licence

Our own work is under the repository's [LICENSE](../../LICENSE), GPL-3.0-or-later. Parts of others keep theirs: [THIRD-PARTY.md](THIRD-PARTY.md). The game belongs to
its makers; nothing of it is here.
