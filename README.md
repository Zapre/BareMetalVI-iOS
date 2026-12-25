> [!NOTE]
> **This is the branch `builder`.** It is `main` and one thing more: the program for a Windows PC that makes the iPhone version out of your own copy
> of the game. Select the game's folder; it makes the game files and translates the game's program for ARM. Its page is
> **[tools/rebuild/README.md](tools/rebuild/README.md)**: what works, what is new and not proven yet, what you need. Everything below is the page of `main`.

<h1 align="center">BareMetalVI for iPhone</h1>

<p align="center">
A console title running <b>natively</b> on an iPhone, built on a Windows PC without a Mac.<br>
A fork of BareMetalVI, the port to Apple Silicon Macs. The title's own code runs in the app's process, and its graphics go straight to Metal.
</p>

<p align="center">
<kbd>iPhone 17 Pro Max</kbd> <kbd>iOS 26 or newer</kbd> <kbd>built on Windows</kbd> <kbd>GPL-3.0</kbd> <kbd>experimental: 3 to 5 pictures a second in town</kbd>
</p>

> [!IMPORTANT]
> No files from the title are stored here, ever. Everyone runs against their own legally obtained copy. There is no ready-made app to download either: an app holds code made from the game, so everybody builds their own and keeps it.

## Where we are

The title starts on the phone, plays its films, shows its menus, loads a save and runs its open world. You can walk and drive, with sound and with a controller or the pad on the screen. It is not something to play yet: in town the phone makes about 3 to 5 real pictures a second, the sound is choppy, lamps drop out now and then, and the phone gets hot. All of this was seen on one phone, an iPhone 17 Pro Max with iOS 27.0.1. No other model was ever tried.

This is the source of the **test app** (the debug build). It shows a plain start page with checks and a log, takes every setting from a file and writes down what it does. It is meant for people who want to work on the port.

Numbers, with date and place, are in [docs/status.md](docs/status.md). What comes next is in [docs/ROADMAP.md](docs/ROADMAP.md).

### State

Seen on that one phone up to 25 December 2026. The original gives percentages here; we have none we could measure, so there are words.

| Area | State | What is left |
| --- | --- | --- |
| Start, films, menus | works | The start needs one tap in the test app |
| Loading a save into the world | works | A crash while loading was repaired on 25 December; the repaired app loaded in 3 of 3 starts |
| The story from its beginning | not proved | Our runs begin with saves |
| Picture outdoors | works with faults | Lamps drop out for one picture now and then, black flashes on quick turns; far things are coarse |
| Picture in rooms | works with faults | Light is simpler than on the console |
| Sound | works with faults | Choppy while walking and driving |
| Controller, on-screen pad | works | The on-screen pad is Apple's own |
| Frame rate | far too low | See below |
| Heat and power | a limit of its own | iOS lowers the power the chip may draw as the phone warms up, and the frame rate follows |
| Memory | works, closely | The app may use about 6.6 GB; everything is cut to fit |
| Room on the phone | heavy | The packed game takes 121.9 GB, and it needs several GB more while it runs |
| Other iPhones, iPads | never tried | A phone with 12 GB of memory is the least we expect to work |

### Speed: where the picture goes

Town, standing at the same crossing, picture 640x360 made larger for the screen, measured on 25 December 2026 with build 202612251054 (60 s each, one after the other):

| Settings | Real pictures a second |
| --- | --- |
| Lowest look | 4.5 |
| Lowest look, far things much simpler | 7.6 |
| Lowest look again | 5.2 |
| Less light work | 7.2 |
| Lowest look again | 4.5 |

Walking gave 4.4 to 6.4. With the full look the same day it was 2.8, and preparing one picture's work for the graphics chip took 337 ms (222 ms with the lowest look). That step is what we want to make cheaper first. Power sets the ceiling: over 14 minutes of play iOS lowered the chip's limit from 2.91 to 2.28 watts.

### What works

- The title's x86-64 code is lifted to arm64 ahead of time, on a Windows PC, and signed as part of the app. iOS allows no code that is made on the phone.
- The Windows and console calls of the original, taken to iOS, with the phone's own files, threads, sound and controllers.
- The console's Direct3D 12 commands on Metal, inside the memory an iPhone app gets.
- The console's graphics programs, translated and converted **on the PC**, because Apple's converter does not exist for iOS.
- The whole game as packs the phone reads, 121.9 GB in place of 224, with films by the phone's video hardware.
- Tools that build, check, repair and measure all this from Windows. No Mac and no Apple SDK take part.

### What is broken

1. **Frame rate** in the world, above all in town.
2. **Lamps** drop out for a picture now and then. The setting `BAREMETAL_KEPT_WORK=1`, which is the default of this source, makes them flicker much more: use the settings file of the test app, which has it at 0.
3. **Sound** is choppy when you walk or drive.
4. **Black flashes** when the view turns quickly.
5. **Heat.** After some minutes the phone slows down.
6. **Graphics programs that were never collected** are not drawn when the phone has no link to the PC.
7. **Only one phone** was ever tried, and the story was not proved from its start.

## What is theirs and what is ours

This repository goes on from BareMetalVI's `main` of 4 December 2026 (commit `36930a809`), with its whole history. The recompiler, the reimplemented system calls, the Direct3D 12 host, the shader translator and the Mac app are the work of its maintainer and contributors. We could not have begun without them.

By lines, counted on 25 December 2026 and without third-party code: about 59 % of what is here comes from the original, about 41 % was added for the iPhone, in 1,022 commits from 10 to 25 December. [docs/changes-since-original.md](docs/changes-since-original.md) goes through it by area and says how it was counted. Much of the port was written with coding agents.

The people of the original project have nothing to do with this fork and are not responsible for it. Please do not send them questions or reports about the iPhone.

## How it is built

| Layer | What we do | Code |
| --- | --- | --- |
| Title code (x86-64) | Lifted on the PC to C, compiled for arm64, signed inside the app | `crates/baremetal-recomp`, `crates/baremetal-rt`, `crates/baremetal-loader`, `tools/lift-win` |
| System calls | Reimplemented in Rust for the Mac and the phone | `crates/baremetal-hle`, `crates/baremetal-platform` |
| Game files | Packed on the PC, read in pieces on the phone | `crates/baremetal-hle/src/modules/gpk*`, `tools/gpk-pack`, `tools/gpk-check` |
| Graphics commands (D3D12-style) | Decoded and executed on Metal | `crates/baremetal-gpu`, `crates/baremetal-metal` |
| Shaders (GFX10 machine code) | Translated to DXIL and converted to Metal, both on the PC | `crates/baremetal-shader`, two examples of `crates/baremetal-metal` |
| App, screen, input, log | The iPhone app | `apps/baremetal-ios` |
| Package and phone tools | Build, check, exchange, measure | `tools/ios`, `tools/phone-swap` |

In the code the crates are `baremetal*` and the switches `BAREMETAL_*`, as in the original. A number like #196 in the code or in an older page is an issue of the original project. All pages are listed in [docs/README.md](docs/README.md); the design is in [docs/architecture.md](docs/architecture.md).

## Get it running

You need:

| What | Why |
| --- | --- |
| Your own copy of the game, the console version | Everything is made from it. Nothing of it is here |
| A Windows PC with room for the game about twice over | Lifting, converting and packing happen there. Our copy of the game is 224 GB (measured 25 December 2026) |
| An iPhone 17 Pro Max with iOS 26 or newer and about 130 GB of empty room | The only model that was tried |
| A way to sign an app that grants "increased memory limit" and "extended virtual addressing" | Without the first the app gets too little memory, without the second too little address space |
| Apple's Metal Shader Converter for Windows, from Apple | You install it yourself; its files may not be here |
| Patience | Lifting takes about an hour, packing the game many hours |

The steps, in short. [docs/ios.md](docs/ios.md) has every command:

1. **Tools:** LLVM 19.1.7, Rust 1.98.1 with the iPhone target, Python 3.12 or newer.
2. **Lift** the title's programs to arm64 libraries (`tools/lift-win`).
3. **Build the package** (`tools/ios/package/package.py build`), sign it, install it.
4. **Pack the game** (`tools/gpk-pack`), check the set (`tools/gpk-check`), copy it to the app's folder.
5. **Convert the graphics programs** on the PC and copy the result.
6. **Copy the settings** (`tools/ios/package/debug-settings.txt` as `baremetal.env`), open the app, tap **Checks**, then **Boot**.

Expect gaps. Nobody but us has gone this way, and a first run lacks graphics programs that later runs collect. What is known to be missing for "clone and build" is listed at the end of [docs/ios.md](docs/ios.md#what-is-still-missing).

### The test app

The start page has a button for each step and the log below:

| Button | What it does |
| --- | --- |
| **Checks** | looks at the files, the graphics device, memory and the lifted libraries, and says what is missing |
| **Boot** | starts the title. It refuses when too little room is empty on the phone |
| **Log**, **Zip** | hand out the log, or the log with settings and missing programs, through the share sheet |
| **Clean** | lists what the app no longer needs, and removes it on a second tap. Saves and packs are never touched |
| **Compile** | makes graphics pipelines ahead of time |
| **Pad**, arrows, **Enter**, **Esc** | the on-screen controller, and single keys |
| **Sync** | fetches files from the PC. An offline build does not use it |

**Settings.** There are 533 switches named `BAREMETAL_*`, each a line in [docs/switches.md](docs/switches.md). The app reads them from `baremetal.env` in its folder in the Files app, at each start. [`debug-settings.txt`](tools/ios/package/debug-settings.txt) holds the 86 the test app runs with, each with a sentence.

**Measuring.** The log holds the frame rate, the time of each part of a picture, memory, heat and how the last run ended. Over a cable, [`tools/ios/usb`](tools/ios/usb/README.md) starts a run with other settings, takes the log, records threads and power, and prints a summary.

### Controls

| | |
| --- | --- |
| Controller | Xbox, DualShock 4, DualSense or any controller iOS knows, paired in Settings, Bluetooth |
| On the screen | **Pad** shows Apple's on-screen controller: sticks, A, B, X, Y, LB, LT |
| Alone, for tests | `BAREMETAL_KEYS` presses keys at given seconds |

## How we work

[CONTRIBUTING.md](CONTRIBUTING.md) has the rules, [AGENTS.md](AGENTS.md) what coding agents must know. The short form: nothing of the game comes in here, a number is measured or it is not written, and what was not tried on a phone is said to be so. For help see [SUPPORT.md](SUPPORT.md), for a security problem [SECURITY.md](SECURITY.md).

## Licence and credits

GPL-3.0, like the original; see [LICENSE](LICENSE). If you give anyone a build, you must give them the source too. But do not give anyone a build: it holds code made from the game.

- **BareMetalVI**, by its maintainer and contributors: https://github.com/BareMetalVI/BareMetalVI. This is a fork of it.
- **VIctory**, by Marvisak and contributors: https://github.com/Marvisak/VIctory. The original grew out of it.
- **VIctory for macOS**, by Pragyaan Gaur and contributors: https://github.com/pragyaangaur/VIctory-macOS.
- **VIctory-Metal**, by bulbulogludemir: https://github.com/bulbulogludemir/VIctory-Metal. The original's lead for the probe tracer and the structure builder, used there with his permission.
- **larp** (https://github.com/larpcity/larp) and its fork **VODKA** by skuza (https://github.com/skuza-oss/vodka), both GPL-3.0: the reading of the title's streaming memory, repairs of two faults in the title, and several findings about sound and loading are taken from them for the iPhone. The comments at those places say which.
- **foxhound** (readmet3xt-lab) and **VIctory-macOS-halfwave50** (halfwave50), both GPL-3.0: parts the original took over, named in the code.
- **libdeflate** by Eric Biggers (MIT) and **Zstandard** by Meta (BSD), whose decoders are in `crates/baremetal-inflate`, `crates/baremetal-hle/third_party` and `crates/baremetal-zstd` with their licences.
- **FFmpeg** (LGPL-2.1 or later), whose WMA Pro decoder and tables the XMA2 decoder follows, and **AMD's addrlib** (MIT), which the texture layouts follow. The notices are in `crates/baremetal-formats`.
- The Rust crates named in `Cargo.lock`, each under its own licence.

The game, its name and everything in it belong to its owners. Apple's, Microsoft's and other names belong to theirs. None of them has anything to do with this project.
