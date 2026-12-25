# Working on BareMetalVI for iPhone (for AI coding agents and humans)

A console title running natively on an iPhone, forked from BareMetalVI for the Mac; in the code it is named baremetal. The game's x86-64 code is lifted ahead of time, on a Windows PC, and runs as arm64 code inside the signed app. Its Windows and Xbox calls are reimplemented in Rust (`crates/baremetal-hle`). Its Direct3D 12 work goes to Metal (`crates/baremetal-gpu`, `crates/baremetal-metal`); its GFX10 programs are translated and converted on the PC (`crates/baremetal-shader`). There is no Mac here: whatever you do must work from Windows.

The rules for merging, proof, switches and pages are in [CONTRIBUTING.md](CONTRIBUTING.md) and apply to you in full. This file adds the rules for agents, the GDK reference and the commands. [docs/ios.md](docs/ios.md) is the way from nothing to the app. The `docs/native-host*.md` pages are the original's notes about the Mac host: still good for how the console behaves, not for how to run anything here.

## Hard rules

The first section of [CONTRIBUTING.md](CONTRIBUTING.md): nothing from the game is committed, posted or sent to any external service; no Apple Metal Shader Converter files; nothing private; no AI attribution lines. `cargo xtask policy` enforces the file rules. Dumps, traces, packs, lifts and packages go to folders outside the repository. Guesses about undocumented console behaviour are marked in the code with a comment that says so.

## The GDK reference (GDKX)

A team member who has the GDKX (docs, headers, samples) on their own machine may read it there as a reference to check how the console behaves: D3D12.X/XS function tables and structs, indirect argument types, GameInput, XMem, XGameRuntime. Several guesses were settled this way.

- Handling: it stays on the machine where it is. Never commit, vendor, attach, paste or send its files, headers, samples or passages anywhere: not into the repo, issues, PRs or chats, and not to any external service or model. Don't link its libraries, and don't run its installers or scripts. Treat the confidentiality notices that ship with it as binding on how it is handled.
- What goes in the repo is our own code plus short facts in our own words, cited as "the GDK reference": for example, "indirect argument type 105 is DISPATCH_L2". When a fact replaces a marked guess, remove the guess marker and say in the issue what the reference settled.
- Method slots: count every entry of the interface's whole function table in the header, nested parent tables included (IUnknown 3, ID3D12Object 4, then for a command list GetDevice and GetType), times 8. Do it with a small script over the `(D3DAPI* Name)` lines, not by hand. The 2026.10 headers have a newer list and queue layout than the title was built with. The title's layout lacks `InsertGpuMarker` and `InsertTimingMarker` (list: just before ExecuteIndirect; queue: just after EndEvent), so its slots from there on are 0x10 lower. Example: DispatchX is entry 80 (0x280) in the header's list table, 0x270 in the older layout. Don't use a fixed offset from the header's own struct: it holds only right on one side of that gap.

## Build and check

The toolchain is pinned in `rust-toolchain.toml` (1.98.1). In Git Bash, its own `bin` first on PATH:

```bash
export PATH="$(rustup run 1.98.1 rustc --print sysroot)/bin:$PATH"
export CARGO_TARGET_DIR=D:/bmvi/target      # outside the repository
cargo xtask policy && cargo xtask switches --check && python tools/ci/format_check.py
bash tools/ci/rust-tests.sh
bash tools/ci/python-tests.sh
python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 3
```

- Use at most the number of build jobs you were given, and look at the free room of the drive before a large build.
- `baremetal-gpu` builds and tests on Windows too, one test at a time (the default through `.cargo/config.toml`).
- A whole package: `python tools/ios/package/package.py build` ([tools/ios/package/README.md](tools/ios/package/README.md)). It needs lifted libraries, which only somebody with the game can make.
- After adding a switch: its row in `crates/baremetal-core/src/switches/list.rs` (one sentence, 120 characters at most), then `cargo xtask switches` to write `docs/switches.md`.
- Do not touch `crates/baremetal-shader` in passing. Every edit there moves the name of the folder in which the phone looks for its translations, and the phone then starts from nothing.

## Running the game

It runs on a phone that belongs to a person. So:

1. Start, stop or change nothing on the phone unless that person asked for it, and never close a game they are playing.
2. Prove on the PC what can be proved there first: tests, `tools/shader-replay`, `tools/pool-replay`, `tools/gpk-check`, `tools/lift-win/check`.
3. With leave, over the cable: `python tools/ios/usb/capture.py run --seconds 300 --set NAME=VALUE`. It closes only what it started. One run at a time.
4. Close a run as soon as it is over or stands still. A phone left with a frozen game gets hot for nothing.
5. Never delete saves, packs or the app. Replace files only with `tools/phone-swap`, which keeps a way back.
6. Compare in turns (base, change, base): the phone's power limit falls while you measure.

## Checking a translator change on a shader corpus

A change under `crates/baremetal-shader` can be checked against every shader the game registers, without running it. In the tree before the change and in the tree after it: `cargo run --release -p baremetal-shader --example sweep -- <corpus folder> -j 4 > <outside the repo>/<name>.tsv`. Then `tools/corpus/compare.sh <before>.tsv <after>.tsv` lists the shaders newly translated, the regressions, those whose output changed and those refused for another reason (`--self-test` checks the script). No regression is the bar; explain every changed output. This is required: a PR that touches `crates/baremetal-shader` must have a filled "Shader corpus sweep" section in its body (counts only, `Regressions: 0`), and CI (`tools/ci/check-sweep-section.sh`) fails it without one.

- The corpus is your own dump (`BAREMETAL_DUMP_ALL_SHADERS=1 BAREMETAL_DUMP_REFUSED=<folder>` on a run): game data. It and the sweep files stay outside the repo and are never committed, attached or sent anywhere; quote counts, shader hashes and refusal messages.
- One target directory per tree, and `-j 4` or fewer for a whole corpus on a shared machine. Details: [Sweeping a shader corpus](docs/native-host-shaders.md#sweeping-a-shader-corpus-1).

## Where things are

| Area | Code |
|---|---|
| The app, its start page and log | `apps/baremetal-ios/src/` |
| Loader, threads, SEH, TEB | `crates/baremetal-loader/src/native/` |
| System calls (HLE) | `crates/baremetal-hle/src/modules/` (Xbox/GDK APIs), `src/host_posix/` (Win32, UCRT, sound, files on Apple systems) |
| Packs, films | `crates/baremetal-hle/src/modules/gpk.rs`, `gpk/`, `films/` |
| GPU host, pipelines, textures | `crates/baremetal-gpu/src/native/` |
| Shader translation (GFX10 to DXIL) | `crates/baremetal-shader/src/emit/` |
| Metal backend | `crates/baremetal-metal/src/` |
| Lifting on Windows and patches of lifted code | `tools/lift-win/` |
| Package, stubs, link, cable | `tools/ios/` |
| Switches | `crates/baremetal-core/src/switches/list.rs`, `docs/switches.md` |

## Rules for agents

1. The person who sets you to work answers for your change and reads the diff before it goes in.
2. Touch only the files of your task. Several agents may share a machine: use a branch and a work tree of your own (`git worktree add`), and look at each staged file for changes that are not yours.
3. Do not merge, push, post or publish anything unless you were told to.
4. No new diagnostics in `glue.rs`, `textures.rs`, `gfx.rs` or `native/host.rs`.
5. End every loop you start, also the ones that only watch. Leave no background process behind.
6. List the commands you ran and the end of their output. Say what you did not try.

## How to work

1. Find the fault in a log or a trace before you change code. Hold one idea at a time and prove it.
2. Fix it in the shared code, with a test that fails without the fix.
3. Write down numbers with place, build and date, in [docs/status.md](docs/status.md) if they are about the state of the port.
4. Branch from `main`, keep commits small and by topic.
