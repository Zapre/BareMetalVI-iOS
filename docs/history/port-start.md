# How the port began (10 December 2026)

> **History.** This was `IOS_PORT.md`, the plan and notice board of the first days. It is kept because comments in the code
> refer to it. Much of it was overtaken: [../ios.md](../ios.md) says how things are done now and
> [../changes-since-original.md](../changes-since-original.md) what became of the plan. Folder names of our own PC were
> replaced by examples.

Started 2026-12-10. This is a working copy of BareMetalVI (`main` at 36930a80, GPL-3.0) on branch `ios`. Upstream runs
the title natively on Apple Silicon macOS: the title's x86-64 code lifted ahead of time to arm64 C (baremetal-recomp,
compiled by clang into dylibs), about 1,000 Windows and console system calls reimplemented in Rust (baremetal-hle),
the console's D3D12 command stream executed on Metal through objc2-metal (baremetal-gpu, baremetal-metal), shaders
translated to DXIL and converted with Apple's Metal Shader Converter. Upstream state: boot, movies, menus and setup
screens work; the open world runs slowly and needs a lot of memory.

**Goal: the same tree boots on an iPhone 17 Pro Max (A19 Pro, iOS 27.0.1), built entirely on a Windows PC with no Mac.**
First target is boot to the start screen and menus. iOS is the same kernel family, libc, 16 KB pages and Metal API as
arm64 macOS, so this is a platform port, not a new design.

## Facts measured on the phone (probe app, 2026-12-10)

App memory limit about 6,655 MB (signing service adds increased-memory-limit and extended-virtual-addressing);
64 GB contiguous address space, mmap hints ignored; 16 KB pages; 2 performance + 4 efficiency cores; storage
554 MB/s write, 1,584 MB/s read; a 200 MB nested code dylib loads and runs (the signer accepts nested dylibs).

## How we build without a Mac

clang 19 + ld64.lld from `<LLVM 19 folder>`, generated `.tbd` stubs instead of the Apple SDK (no SDK headers),
Rust target `aarch64-apple-ios`, unsigned `.ipa`, signed by the owner's signing service.

## What must change for iOS (known so far)

| Area | macOS today | iOS |
|---|---|---|
| Platform gates | 1,143 `cfg(target_os = "macos")` | one predicate covering macOS and iOS; iOS-only differences behind `target_os = "ios"` |
| Window, layer | AppKit `NSWindow`/`NSApplication` (apps/baremetal) | UIKit window + `CAMetalLayer` (or SDL3 uikit), app lifecycle, no fork/exec, sandbox paths (Documents, tmp, Caches) |
| Audio | AudioQueue / Core Audio | AudioQueue exists on iOS (AudioToolbox); AVAudioSession category needed |
| Input | GCController, keyboard, mouse | GCController exists; touch overlay later |
| Lifted code | `lift-all.sh` on the Mac: baremetal-recomp emits C, clang builds `librt.dylib` + `lib<stem>.dylib`, loaded with dlopen | run the lift on Windows, cross-compile for arm64-apple-ios, dylibs inside the app bundle (signed with it), no libc headers from an SDK |
| Shaders | libmetalirconverter called at run time (`IRCompiler*`) | not available to an iOS app: convert on the PC (Metal Shader Converter 4.0.3 for Windows is installed) and ship metallibs / a prebuilt cache |
| Memory | mach_vm_* calls, 16 GB+ Macs; Series S profile below 24 GB | same calls where iOS allows them; budget under 6.6 GB: Series S, texture caps, eviction, no world at first |
| Game data | original files on disk | the phone gets a repacked set (GPK2: the packer, reader from an earlier project); a small boot pack first |

## Ownership (one working copy, commit to branch `ios`, touch only your area; say so in IOS_PORT.md before crossing)

| Area | Paths |
|---|---|
| App shell, build, link stubs, packaging, device tools | `apps/baremetal-ios/` (new), `tools/ios/` (new), `.cargo/`, workspace `Cargo.toml` members |
| GPU and shaders | `crates/baremetal-metal`, `crates/baremetal-gpu`, `crates/baremetal-shader`, `crates/baremetal-pipeline`, `crates/baremetal-backend` |
| System layer | `crates/baremetal-hle`, `crates/baremetal-platform`, `crates/baremetal-rt`, `crates/baremetal-loader`, `crates/baremetal-core`, `crates/baremetal-game` |
| Lifter and lifted build | `crates/baremetal-recomp`, lift output outside the repo (a folder of its own) |
| Game data reader | one module under `crates/baremetal-hle` for packed data (agreed with the system-layer owner) |

Rules: nothing from the game goes into this repository (lifted code, shader caches and data stay outside it); small
commits with clear messages; `cargo check --target aarch64-apple-ios` must keep passing for what you touched; the
macOS build must not be broken on purpose (keep changes behind cfg), since upstream fixes may be merged later.

## Log (append: date, who, what)

- 2026-12-10: working copy created; port plan written.
- 2026-12-10, game-data session: adding the packed-data reader as ONE module, `crates/baremetal-hle/src/modules/gpk.rs`
  (+ `gpk/xz.rs`, `gpk/textures.rs`; no OS APIs, own xz decoder, miniz_oxide for deflate, baremetal-formats for
  BCPack and texture layouts). Outside the module I touch only: `modules/mod.rs` (one `pub mod gpk;` line),
  `crates/baremetal-hle/Cargo.toml` + workspace `Cargo.toml` + `Cargo.lock` (new dependency `bcdec_rs` 0.2, MIT, pure
  Rust: BC block decoding for rebuilt texture levels), and three call sites in `modules/dstorage.rs`: `open_file`
  (a file with a pack is opened from the pack alone; new `File::pack` field), `read_into` (plain bytes come from the
  pack), `execute` (a zlib/BCPack request on a packed stream gets its decoded bytes). Without `BAREMETAL_GPK_DIR`
  nothing changes. Not touched, for the system-layer owner: `host_posix/files.rs` `ReadFile`/`CreateFile` on a packed
  archive should call `modules::gpk::for_host_path(path)` and `Pack::read_plain(offset, buf)` the same way (the title
  reads archive headers and Bink clips through ReadFile); until then those reads need the original file.
- 2026-12-10, game-data session, for the system-layer session: wiring `ReadFile`/`CreateFile` to packed archives
  (`host_posix/files.rs`), same as `modules/dstorage.rs` does it (commit df87cc25):
  - at open, with the host path the drive table gives: `match modules::gpk::for_host_path(&host)`:
    `None` = no pack (or `BAREMETAL_GPK_DIR`/`BAREMETAL_GPK_GAME` unset): open the file as today;
    `Some(Ok(pack))` = keep the `Arc<Pack<File>>` in the handle's state and do NOT open the original (it is not on
    the phone); if the state needs a `std::fs::File`, `pack.file()` gives a handle on the pack (never read it);
    `Some(Err(e))` = fail the open (the pack is damaged), do not fall back.
  - the file's size is `pack.original_size()` (GetFileSize(Ex), SetFilePointer from the end, EOF checks).
  - a read of `len` bytes at `offset`: clamp to `original_size`, then `pack.read_plain(offset, &mut buf[..n])`.
    `Ok(_)` = the original file's bytes. `Err(e)` = fail the ReadFile and log `e` (it names the offset):
    `Error::Absent` means a sparse boot pack lacks the range (rebuild it with that run's trace);
    `Error::NeedsDeflater` means the read is inside a packed zlib stream and no libdeflate compressor is set yet.
  - packs are shared and thread-safe; reads are positioned, there is no file position inside the pack.
  - PC check of a pack against a recorded run, no game needed: a replay program (today `tools/gpk-check`).
- 2026-12-10, game-data session: boot data. A folder of boot packs (2.37 GB, game data: never in this repository) holds
  launch -> intro clips -> start screen -> load menu as sparse packs (same tree as the game, `<file>.gpk` +
  `.gpk.done`; the boot's Bink clips are whole, original Bink). Set `BAREMETAL_GPK_DIR` to it and
  `BAREMETAL_GPK_GAME` to the folder the title's paths translate into; the original files are then not needed for
  anything DirectStorage reads. A read outside what the recorded boots touched fails with "the pack does not hold
  the data at <offset> (sparse pack)": send the offset/file, the pack is rebuilt from a trace of that run
  (about 3 min). Loading a save and the world are NOT in it yet. ReadFile on archives is
  still unwired (note above), and the boot reads 107,000 times through ReadFile (shaders.rpf, archive headers,
  the Bink clips), so the first device run needs that hook.
