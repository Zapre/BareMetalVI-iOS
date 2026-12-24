# tools/ios: build, package and run the iPhone app from a PC (no Mac, no Apple SDK)

Everything here runs on Windows (and should run on Linux). Nothing from Apple's SDK is used or
stored: system libraries are named in generated link stubs, and the few C declarations builds
need are our own (`sysroot/`).

| File | What it does |
|---|---|
| `ios_env.py` | Runs a command with the cross-build environment: clang, ld64.lld, llvm-ar, `SDKROOT=tools/ios/sysroot`, deployment target 17.0 |
| `link_stubs.py` | Turns the list of symbols a binary imports into `.tbd` stubs, one per system library, classified by name |
| `build_ipa.py` | cargo build of `apps/baremetal-ios` (static library), two-pass link with ld64.lld, bundle (lifted code, data folders), unsigned `.ipa` |
| `transfer_server.py` | the PC end of the phone's network link: serves data to the app, receives its logs and shader misses |
| `sysroot/usr/include` | Minimal hand-written C library declarations (string.h, stdlib.h, stdio.h, math.h, ...) for C compiled for the phone; the lifted code's build uses the same set |

## One-time setup on the PC

1. **LLVM 19** (clang, ld64.lld). On this PC it is unpacked in `D:\port\ios\toolchain` (official
   LLVM 19.1.7 release, steps in `D:\port\ios\README.md`). Elsewhere set `BAREMETAL_IOS_LLVM` to
   its `bin` folder.
2. **Rust target and archiver**, for the toolchain pinned in `rust-toolchain.toml`:

   ```
   rustup target add aarch64-apple-ios --toolchain 1.98.1
   rustup component add llvm-tools --toolchain 1.98.1
   ```

## Check and build

```
python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 4
python tools/ios/build_ipa.py --target-dir D:\port\ios\bmvi\target --out D:\port\ios\bmvi\out ^
    --lift D:\port\bmvi-lift\lift ^
    --data library-cache=D:\port\bmvi-data\metal-cache-tests ^
    --blob-mb 1300
```

| Option | Effect |
|---|---|
| `--offline` | Force local reads. Skip key files and server discovery, disable PC transfers and use read-only local overlays. The required data must already be available locally. |
| `--lift DIR` | every lifted dylib of DIR goes to `Frameworks/`, flat. DIR may be the lift folder itself (`rt/librt.dylib`, `<stem>/lib<stem>.dylib`) or a flat `--dist` folder |
| `--data NAME=DIR` | DIR is shipped as `data/NAME` in the bundle; at first launch the app copies it to `Documents/NAME` (a clone on the phone: no time, no extra space). Repeat a NAME to merge folders |
| `--blob-mb N` | adds `Frameworks/libblob.dylib`, N MiB of generated NOP code, for the check "does the phone accept and page an image as large as the main executable's lift". Leave it out once the real lift is in the bundle |
| `--features F`, `-j N` | passed to cargo |

The builder discards inherited link settings. Without `--offline`, the selected key file enables the link if it exists. A missing file leaves the link disabled. Run `python -B -m unittest discover -s tools/ios -p test_build_ipa.py` to check all three modes without packaging the app.

Use your own `--target-dir` when several people share this working copy: cargo holds a lock on
the target folder for the whole build.

`build_ipa.py` writes `<out>/BareMetal.ipa` (unsigned), `<out>/imports.txt` (every system symbol
the app imports) and `<out>/stubs/*.tbd`.

Why `ios_env.py` and not `.cargo/config.toml`: a build script that compiles C (blake3's NEON file)
asks the `cc` crate for a compiler and an SDK path; on a Mac that is `xcrun`. Here `SDKROOT` points
at `tools/ios/sysroot`, and that must not leak into macOS builds, which a `[env]` entry would do.

## How linking works without the SDK

The app crate is a static library with a C `main`. `ld64.lld` links it twice:

1. with `-undefined dynamic_lookup`, so that every symbol the system must provide stays undefined;
   `llvm-nm -u` on the result is then the exact import list (after dead-stripping);
2. strictly, against stubs generated from that list.

`link_stubs.classify()` decides the library of each symbol from its name (`_MTL*` Metal, `_UI*`
UIKit, `_objc_*` libobjc, C names libSystem, ...). A symbol no rule places stops the build. That
is deliberate: a symbol filed under the wrong library links here and fails at launch on the phone.
Objective-C classes are looked up by name at run time (objc2's default), so they do not appear as
link symbols at all.

The lifted title code (dylibs built by the lifter owner) uses the same stubs: run
`link_stubs.py --out DIR symbols.txt` on its import list.

## The bundle

```
Payload/BareMetal.app/
  BareMetal                 arm64, minimum iOS 17.0, linker ad-hoc signature (replaced by the signer)
  Info.plist                bundle id org.baremetalvi.ios, scene manifest (BMSceneDelegate), file sharing on
  AppIcon60x60@2x.png, @3x.png, PkgInfo
  Frameworks/librt.dylib, lib<stem>.dylib    lifted title code, from --lift (never from the repository)
  Frameworks/libblob.dylib                   optional generated code for the size check
  data/<name>/...                            from --data; copied to Documents/<name> at first launch
```

No `_CodeSignature`, no profile, no entitlements: the signer adds them. The phone test of
2026-12-10 showed this shape installs through the owner's signing service, nested dylib included.
`zsign -a` (ad-hoc) on this PC accepts the bundle with all 17 lifted dylibs and a 1.3 GB generated
library (5 s). The lifted dylibs have no signature slot of their own (they are linked without
`-adhoc_codesign`); zsign adds one.

## What the app does

At launch the app does, by itself: **Sync**, then **Checks**, then **Boot** if `Documents/autoboot`
exists and the checks passed. If the last launch was in a stage when the process went away, it
says so and starts nothing by itself. Each stage also has a button.

| Button | Stage |
|---|---|
| **Sync** | fetches from the PC what `Documents` lacks or has in another version: packs, shader libraries, settings (see "The network link"). New settings are read at once. Without the link the app goes on with what it has |
| **Checks** | copies bundle data to Documents; inventory; Metal device values and 3 s of frames; the GPU host's device report and constructor; the GPU tests (`baremetal_metal::selftest::run`) over `Documents/library-cache`; memory checks through `baremetal_platform::mem` (reservation, commit/protect, a page pool mapped twice over the reservation, a walked fixed address, the title's 6.1 GiB pool, address space left, a 16 GiB sparse file from tmp mapped twice); every lifted dylib loaded; the large generated library loaded and paged; one lifted function called (the lifter's `lift_check`, only when a boot is not possible anyway, because the runtime serves one main image per process) |
| **Boot** | `baremetal_hle::launch::start` with the app's `CAMetalLayer`, `Documents` as the data root, `Documents/game` as the title folder and the bundle's `Frameworks` as the lift folder; waits for the title and logs how it ended. With less than 7,000 MB really empty on the phone (`BAREMETAL_START_ROOM_MB`) it starts nothing, `Documents/autoboot` or not, and the page asks first |
| **Log** | the share sheet for `Documents/logs/baremetal.log` |
| **Zip** | `Documents/logs/*`, `Documents/library-cache/missing/*` and the settings files in one zip, in the share sheet: the way back by hand when the link is down |
| **Clean** | the first tap lists the stale data of the app with sizes, a second tap within two minutes removes it (`src/storage.rs` says what counts, and what is never touched: the packs and their overlays, saves, the pipeline archive, the logs, the settings). Not while a title or a stage runs |
| **Compile** | the compile-once stage (`baremetal_gpu::native::compile_once`): the title's pipelines from the synced list (`Documents/library-cache/compile-once/`) made ahead into archive files beside the libraries, at most 4 GB, and 7 GB (2^30) stay really empty on the phone; a second tap stops it after its current pipeline, and the next goes on where it stopped. It also runs by itself after a Sync while the list is not gone through, and never once a title has booted |
| **Up Down Left Right Enter Esc** | one live key each for the running title (`BAREMETAL_KEYS_FILE`), until controllers are wired |

The text field under the buttons is the PC's address on the private network (default `port-pc`;
Return saves it to `Documents/server.txt` and syncs).

While the link is up, an uploader sends the log (only what was added), `runtime-seeds.txt` and new
shader misses to the PC every 3 seconds, on a connection of its own. A run that iOS kills has therefore already delivered all
but its last seconds, and the rest goes at the next launch. Every log line is written to the file
at once; `Documents/logs/state.txt` names the stage in progress.

Before any thread starts, `main` reads `Documents/baremetal.env` and then sets what is still unset:
the GPU side's phone defaults (`Documents/phone-defaults.txt` if the PC sent one, else the copy
compiled in), `BAREMETAL_MSC_PREBUILT=Documents/library-cache`, `BAREMETAL_GPK_DIR` /
`BAREMETAL_GPK_GAME` when a pack folder is there, Enter every 2 s from 4 s to 80 s
(`BAREMETAL_KEYS`), and the live key file. A line `NAME=unset` in `baremetal.env` keeps a default
from being set at all, for switches that are on whenever their name exists (the memory trace).

## Folders on the phone

| Folder | What | How it gets there |
|---|---|---|
| `Documents/logs` | log, previous log, state, live keys | written by the app |
| `Documents/game` | the title's loose files: executable, DLLs, `MicrosoftGame.config` | the link (`--map game=DIR`) or the bundle (`--data game=DIR`) |
| `Documents/bootpack` | packed title data (GPK2) | the link (`--map bootpack=DIR`) or the bundle |
| `Documents/library-cache` | Metal libraries converted on the PC, with `PREBUILT`; the app writes `missing/` inside | the link (`--map library-cache=DIR`) or the bundle |
| `Documents/baremetal.env`, `phone-defaults.txt`, `baremetal.toml`, `autoboot` | settings | the link (`--file NAME=PATH`), or the Files app |
| `Documents/server.txt` | the PC's address | the text field in the app |
| `Documents/runtime-seeds.txt` | functions the lift missed, for the next lift | written by the runtime |

## The network link

The phone is never near this PC, so there is no cable: builds reach it as an `.ipa` the owner signs
and installs, and everything else travels over a private network (Tailscale on both; this PC is
`port-pc`). `transfer_server.py` is the PC end, `apps/baremetal-ios/src/sync.rs` the phone end.

```
python tools/ios/transfer_server.py --new-key            (once; D:\port\ios\transfer\key.txt, never in a repository)
D:\port\ios\transfer\serve.cmd                            (the server, as it is run on this PC)
```

- **Where it listens:** on this PC's tailnet address only (`tailscale ip -4`), port 8765. It refuses to
  bind to every interface. On this PC it runs under the system Python, which Windows already allows
  inbound on private networks (the Tailscale adapter is one); another Python needs its own rule.
- **Who may talk to it:** every request carries a token derived from the key file; a request without
  it gets 401 before anything is read. The app has the key baked in by `build_ipa.py`
  (`--link-key`), so a new key needs a new build.
- **What passes:** every body, both ways, is encrypted and authenticated (ChaCha20-Poly1305 under a
  key derived from the same file, bound to the request it belongs to), on top of the private
  network's own encryption.
- **Down:** the server offers one tree in the layout of the app's Documents (`--map NAME=DIR`,
  `--file NAME=PATH`). The app takes the list (path, size, SHA-256) and fetches what it lacks over
  several connections at once (16; `BAREMETAL_SYNC_CONNECTIONS` in `baremetal.env` changes it),
  each kept open: small files many to a request, large files in pieces that any connection takes
  in any order. A request asks for about what its connection carried in the last 4 s (128 KiB
  first, 32 KiB to 4 MiB after), because an answer cut short is lost whole: on a slow link the
  requests are small, so leaving the app loses a few seconds of the link, and files land steadily.
  A large file is assembled in `<name>.part` with the arrived pieces noted in `<name>.part.chunks`
  (a line `p <offset> <length>` each; a number alone is a 4 MiB piece noted by builds up to
  202612110654), so an interrupted sync fetches only the rest; every file's hash is checked before
  it gets its name.
  The progress line (every 2 s) counts bytes as they are read from the connections, not finished
  requests: `sync: 12.0 of 543 MB, 238 of 10129 files, 0.50 MB/s now (...)`. When nothing has
  arrived for 5 s the line says so and whether the PC answered a question asked at that moment
  on a connection of its own: `nothing has arrived for 10 s, but the PC is still connected (it
  answered in 81 ms)` or `... and the PC is NOT connected (...)`. A connection that reads nothing
  for 20 s starts again on a new one. Files already there with the right content are not fetched, wherever
  they came from (the bundle, a zip the owner unpacked into the app's folder): the comparison is
  by hash, and `.sync-index` only remembers what was already hashed.
  Why several connections: the first run on the phone (2026-12-10) carried a steady 0.1 MB/s on one
  connection over a 191 ms path with some loss, while this PC's uplink is 5.3 MB/s; a single TCP
  stream is the limit there and the total grows with the number of streams. A bulk mode (one
  archive per folder) would add nothing to this: the pieces and packs already are that, without a
  second copy of the data on the PC.
- **Up:** `D:\port\ios\device-logs\<build>\<launch time>\` gets `logs/`, `runtime-seeds.txt` and
  `library-cache/missing/` (`prebake --misses` reads that folder's parent as a cache). The phone
  removes a note once the PC has it and the note's library is in the phone's library cache.
- **Test without a phone:** `cargo run -p baremetal-ios --example sync_cli -- <key file> <host> <folder>
  [push <build> <run>]` is the app's client on the PC. Run on 2026-12-10 against the server on the
  tailnet address: pull by name and by address, a second pull that fetches nothing, a resume from a
  partial file, a wrong key (refused), loopback (not served), a push.
  `tools/ios/slow_link.py` puts a slow link between the two on the PC (a rate for all connections
  together, a delay per request, a time in which the open connections or the whole link carry
  nothing); its header has the three commands. It needs a server of its own on 127.0.0.1 with a
  test key and test files, never the real one.

**What can change without a new `.ipa`:** everything that is data. The packs, the shader library
cache (so a round of the miss loop is: misses arrive here by themselves, `prebake --misses`, the
next launch fetches the new libraries), the title's loose files, every switch
(`baremetal.env`), the GPU side's phone defaults (`phone-defaults.txt`), `baremetal.toml`, and
whether a launch boots by itself (`autoboot`). **What needs a new `.ipa`:** the app's own code, any
crate of the runtime, and the lifted code (iOS runs only code signed inside the app).

**Fallback with no network: everything in the `.ipa`** (`--data`). The app copies bundle data to
Documents at first launch (a clone on the phone: no time, no second copy). Measured: the app, 16
lifted DLLs, the boot shader cache (345 MB) and `D:\port\bootpack` at 2.3 GB give a 2,643 MB `.ipa`
(packs and libraries barely compress); built and zipped in 2 minutes. With the main executable's
lift (about 1.3 GB of code, which deflates about 2.5 times) expect 3.1 to 3.2 GB, still under the
4 GB limit of a plain zip. Results then come back by hand with the **Zip** button.

### Reads the packs lack, fetched while the title runs

The packs on the phone are sparse: they hold what recorded runs read. The phone's own run reads
other things too, and without help such a read fails and the title ends. With the PC reachable when
Boot is tapped, the app becomes the packed-data reader's miss source (`src/miss.rs`,
`gpk::set_miss_source`): the reader asks for the original file's bytes of the range, the app gets
them from the PC, and the reader keeps them beside the pack (`<pack>.gpk.more`) and lists the miss
(`bootpack/gpk-misses.txt`, uploaded with the logs).

A link that fails mid-run does not fail a read (it ended build 0947 on mobile data). The read
stays pending and the reader asks for the same bytes again after a pause of 1 s doubling to 15 s,
without limit, until they arrive; a fetch that arrives makes the other waiting reads ask at once,
and so does the PC answering again after it was away (`miss::on_back`, `gpk::ask_again`). Ranges
over 1 MiB are asked for in steps of 1 MiB, each kept in `<pack>.gpk.more` as it arrives, so a
long read is never started over. A read fails only with no source at all (the PC was not there
when Boot was tapped) or when the PC answers that it has no such bytes. While reads wait, the
second status line begins `waiting for the PC: N reads, M s`, in red, and the log has a warning
when the first read begins to wait, one a minute, and one when none waits any more.

- PC: start the server with `--originals DIR`, the folder of the title's original files
  (`serve.cmd` does). `GET /v1/range?a=<archive>&o=<offset>&n=<length>` answers with those bytes
  over the same key and encryption as everything else. It only reads, and only inside DIR: a name
  with `..`, a drive, a backslash or an absolute path is refused, and so is one that resolves
  outside DIR (a link or junction). Every request is a line of `<uploads>\miss-requests.log`
  (time, phone, archive, offset, length, outcome): the PC has the list even if the phone dies.
- App: `miss source: the PC answers (N ms); ...` before the title starts, or `miss source: none,
  ...` and a miss fails (there is nobody to ask again). Four connections are opened ahead and kept warm, at most eight
  are used (`BAREMETAL_MISS_CONNECTIONS`), so a small miss is one round trip; a read above 64 KiB
  travels in pieces side by side.
- Time limits (the title's own watchdog is 30 s): a fetch may take 10 s plus a second per 100 KB,
  25 s at most. Past that it goes on only while pieces keep arriving (a large read on a slow but
  live link) and ends when none has for 15 s; the log then says `... still arriving after N s`.
  `BAREMETAL_MISS_HARD_S=<seconds>` sets a limit no fetch outlives. A request that stalls for 5 s
  is tried again on a new connection. A PC that is away (its server restarted) is waited for 10 s
  at most; then it is given up on: reads fail at once for 10 s, and after that each read gets one
  connection attempt until the PC answers again.
- Shader libraries hold at most half of the connections, so title reads never wait for all. A
  title read that finds every connection in use waits for one; it does not fail for that.
- What a failed fetch says to the reader (`Fetcher::fetch`): `NotFound` when the PC answered and
  has no such bytes (no such file, past its end): asking again will not help. Any other kind when
  the link failed, or the PC runs with another key than the build's: asking again may.
- Log: `miss fetched: <archive>, offset 0x..., N bytes, M ms` or `miss NOT fetched: ..., after
  M ms: <why>`. A range that fails is logged at its first failure only; when it arrives later its
  line ends `(after N failed tries)`. The memory line on screen shows `misses fetched N` (and
  `NOT M`: the ranges that failed and have not arrived).
- Test from the PC, with the phone's own client code:
  `cargo run -p baremetal-ios --example miss_cli -- <key file> <host> levels.rpf 0x1000 4096`
  (`MISS_CHECK=<original file>` compares the bytes; it prints a hash, never the bytes).

### Shader libraries the phone lacks, converted on request

The phone has no shader converter: it reads Metal libraries from `Documents/library-cache`, and a
shader with no library there used to be refused until its miss was converted on the PC and synced.
With the PC reachable at Boot the app is also the Metal backend's live source
(`baremetal_metal::live_source::set_source`): the backend hands over the miss, the app sends it to
the PC over the miss source's connections, and the PC answers with its cache file.

- PC: `--convert-cache DIR --prebake EXE --converter DLL` (`serve.cmd` has them). `POST
  /v1/convert?key=<64 hex>` carries the miss (record text and DXIL). If `DIR\<key>` exists it is
  the answer; otherwise the server writes `DIR\missing\<key>.txt` and `.dxil` and runs `EXE --misses
  DIR --only <key> --converter DLL`: no shell, up to 4 runs side by side (each of a different key; a key asked for twice at once is converted once), nothing of the request on the
  command line but the checked key. Each request is a line of `<uploads>\convert-requests.log`.
  `--exclude-dir missing` keeps the misses out of what a sync fetches; the converted library is in
  the served folder, so a later sync carries it too.
- App: `shader library fetched: <key start>, N bytes, M ms` or `shader library NOT fetched: ...`,
  one line each; the memory line on screen shows `shaders fetched N`. A library above 64 KiB has
  its rest fetched in pieces side by side.
- Test from the PC: `cargo run -p baremetal-ios --example miss_cli -- <key file> <host> convert
  <key> <record file> <dxil file>` (`MISS_CHECK=<library file>` compares the answer).

## Signing

The owner signs and installs each `.ipa` with their signing service. On this PC, zsign 1.1.3
(github.com/zhlynn/zsign release `zsign-windows-x64.zip`, MIT, SHA-256 checked against the release's
`SHA256SUMS.txt`; in `D:\port\ios\devtools`) is used only as an acceptance test: `zsign -a`
(ad-hoc) re-signs the whole bundle, lifted dylibs and the 1.3 GB generated library included, in 5 s.
It could sign for real with the owner's certificate and profile, if their service hands those out;
nothing depends on it.

## Lifted code in the bundle (agreed layout, see IOS_PORT.md)

iOS loads only code that is inside the signed app. The lifted dylibs therefore go to
`BareMetal.app/Frameworks/` (`build_ipa.py --lift DIR`), each with install name
`@rpath/<file name>`, minimum iOS 17.0, linked against stubs from `link_stubs.py`. The app's
executable has `@executable_path/Frameworks` as an rpath, and the runtime should look for the
lift folder next to the executable (`<bundle>/Frameworks`) before any path under Application
Support. They are game-derived: they never enter this repository and an `.ipa` that contains them
is for the owner's phone only.

## Two builds from one compile (`--variant`)

`build_ipa.py --variant NAME=DIR` (repeatable) compiles and links once and writes one `.ipa` per
variant, `BareMetal-<build>-<NAME>.ipa`: the same executable, bundle and data, with the lifted dylibs
of DIR and a file `lift.txt` holding NAME. `--lift` folders (the bench images) go into every variant.
The bundle id and version are the same, so either installs over the other. The app shows the name
on the second status line (`lift NAME`), in the first line of the log
(`=== baremetal-ios 0.1.0 (<build>-<NAME>, lift <NAME>) started`), and files its uploads on the PC
under `<build>-<NAME>`. A build made without a variant says `lift unnamed`.

```
python tools/ios/build_ipa.py --lift <bench folder> --variant a-dist=<lift folder> --variant b-aw=<other lift folder>
```

## The status lines

Under the picture: `app N MB   left N MB   phone wired N MB   warnings N`, then
`lift NAME   PC ok   misses fetched N   shaders fetched N`. In place of `PC ok`, in red:
`PC NOT REACHED for N s, K waiting` (connection attempts find no PC; fetches wait up to their time
limit, then fail), `PC SLOW: K waiting, N s` (a fetch has taken 3 s or more), or `NO PC LINK: what
the pack lacks will fail` (the title was started while the PC did not answer; close the app, switch
Tailscale on, open it and tap Boot). The screen stays awake for as long as the app is open.

## Input, and what became of the last run

- **Controller.** A Bluetooth or wired pad with an extended gamepad (Xbox, DualShock 4, DualSense, MFi) drives the
  title's pad (`apps/baremetal-ios/src/pad.rs`, after upstream's `window.rs`). Pair it in Settings > Bluetooth; the
  log says `controller: <vendor> ... drives the pad`. The on-screen keys work beside it.
- **No scripted presses by default.** Upstream's launcher presses Enter every 2 s; on the phone that walks the title
  out of its first screens unattended. `BAREMETAL_KEYS=<seconds>:<key>,...` in `baremetal.env` brings them back.
- **Last run.** At each launch the app says how the run before ended (`apps/baremetal-ios/src/lastrun.rs`):
  `CRASHED` (with the `FATAL:` lines), `ENDED ITSELF` (`exit()`), `CLOSED` (iOS said so), `most likely KILLED BY iOS
  FOR MEMORY` (no last words, and the last heartbeat shows little memory left or a memory warning just before) or
  `KILLED OR CLOSED WITH MEMORY TO SPARE`. The heartbeat is `Documents/logs/alive.txt`, rewritten every second.
- **MetricKit.** The system's own reports for the app (a crash diagnostic with its signal and termination reason,
  usually at the next launch; exit counts by cause about once a day) are saved as `logs/metrickit-*.json`, summed
  up in the log as `metrickit:` lines, and reach the PC with the log. No Mac is needed for any of this.
- **The log on the PC is never far behind.** Uploads go in pieces of 64 KiB at most (smaller after a failed
  request), and a log with more to send than that has its newest lines sent first, as `logs/<name>.log.tail`
  beside the log, replaced every round. Read the `.tail` file while a run is going; the log itself fills in
  behind it. A log that is already large at launch is sent from its last megabyte on.
- **Memory warnings.** On a warning from iOS a thread of its own (`apps/baremetal-ios/src/memwarn.rs`) tells the
  GPU host (`baremetal_metal::pressure::system_warning`) and the system layer
  (`baremetal_hle::launch::memory_warning`), which each log what they gave up, and logs the footprint, the memory
  left and the phone's wired memory before and 3 s after.
- **Memory on screen.** One line under the picture: the app's footprint, what is left before the app's limit, the
  phone's wired memory and the count of warnings, once a second (`status.rs`).
- **The log view while a title runs** shows the last lines only, every 3 s: drawing the whole text for every line
  cost 8 % of the samples in a CPU report. The file and the PC still get every line.
- **Lift bench.** `--lift` may be given twice: with `D:\port\bmvi-lift\bench\dist` as the second folder the
  bundle carries the lifter's `libbench_*.dylib` variants (46 MB), and Checks runs them last
  (`tools/lift-win/bench/lift_bench.rs`): each against x86-64 results, with its time. Without them Checks skips it.
