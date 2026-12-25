# What changed since the original

The fork begins at commit `36930a809`, `main` of BareMetalVI of 4 December 2026. Nothing of the history before or after was rewritten: `git log 36930a809..` shows every step. From 10 to 25 December 2026 that was 1,022 commits without merges, and since then the commits that made this repository ready to be read.

## How much

Counted on 25 December 2026 with git, by lines, without the third-party decoders in `crates/baremetal-zstd/zstd` and `crates/baremetal-inflate/libdeflate` (29,609 lines):

| | Lines |
| --- | --- |
| The original's tree at `36930a809` | 364,721 |
| of these still here, unchanged | @KEPT@ |
| added or changed for this fork | @ADDED@ |
| **the original's share of today's tree** | **about @A@ %** |
| **the fork's share** | **about @B@ %** |

```bash
git diff --shortstat 36930a809 HEAD -- . ':(exclude)crates/baremetal-zstd/zstd' ':(exclude)crates/baremetal-inflate/libdeflate'
```

Lines say how much text there is, not how much it is worth. The hardest parts, running the title at all and drawing with the console's programs, were there before us. Tests and pages are counted too.

## By area

| Area | Lines added | What came |
| --- | --- | --- |
| **The app** `apps/baremetal-ios` | 14,379 | start page, checks, start of the title, log and last words, verdict on the last run, controller and on-screen pad, link to the PC, offline mode, room and heat |
| **Graphics host** `crates/baremetal-gpu`, `baremetal-backend`, `baremetal-metal` | 115,062 | see below |
| **System calls** `crates/baremetal-hle` | 59,757 | the pack reader, films, sound that keeps up, streaming within a small budget, the title's own numbers and clock, reports of standstills |
| **Shaders** `crates/baremetal-shader` | 3,466 | guards against wrong heap entries and mesh indices, more programs proved to be correct on the phone's narrower lanes |
| **Memory and threads** `crates/baremetal-platform`, `baremetal-loader` | 4,450 | pools in files, pages given back, stacks of their own, thread classes for two kinds of cores |
| **Recompiler** `crates/baremetal-recomp` | 3,139 | fewer registers stored at calls (the libraries became 561 MiB in place of 1,286, 11 December 2026), cheaper memory order, vector registers kept |
| **Lifting on Windows** `tools/lift-win` | 14,489 | the whole lift without a Mac, repairs and patches of a finished lift, checks of the finished arm64 code on the PC |
| **Build and phone tools** `tools/ios`, `tools/phone-swap` and others | | link without Apple's SDK, package, repair and check of a package, link to the phone, measuring over a cable, exchange of packs |
| **Game files** `tools/gpk-pack`, `gpk-check`, `films`, `film-check`, `sound-pack` | | packing, and proof against the original |
| **Replays** `tools/shader-replay`, `pool-replay` | 4,845 | one graphics program or a recorded memory trace, on the PC |
| **Switches** `crates/baremetal-core` | 3,854 | from the original's register to 533 switches |

The lines per folder were counted at `eaa717abe`, the source of the installed test app.

### Graphics host

- **Memory.** The title's pools are shown to Metal in pages and runs that come and go, not as a whole. Textures have a budget, lose fine levels first and get them back. Heaps and residency follow what the passes name.
- **Preparing a picture.** Tables, descriptors and bindings are kept from picture to picture and only their changes are done again; work moved off the title's lock and to helper threads.
- **Pipelines.** Libraries come from the PC. Pipelines of earlier runs are made again at the start, in the background, and give way while the title waits.
- **Light and look.** A simpler light of our own, sun shadows drawn in turns, a lower render scale without a new lift, our own upscaler. Most are switches, and not all are on in the test app.
- **Pictures between pictures.** The smoother moves the last real picture by the title's own motion data. Off in the test app.
- **Finding faults.** Traces for missing textures, black surfaces, passes, memory and time, all off by default.

## What was taken out

| What | Why |
| --- | --- |
| the original's roadmap, forms, owners list and workflows | they belong to its team, tracker and Mac runners. We have our own |
| `gate.sh`, `nightly-gpu.sh`, `killswitch-weekly.sh` | they ran on the team's Mac and posted to its chat and issues |
| `docs/multi-agent.md` | about several agents on one Mac; what still holds is in AGENTS.md |

The Mac app, its launcher and its scripts are kept, marked as not tried here.

## Newer work of the original

The original was not merged again after 4 December 2026. To compare, fetch it beside this history:

```bash
git remote add upstream https://github.com/BareMetalVI/BareMetalVI.git
git remote set-url --push upstream DISABLED
git fetch upstream
git log --oneline 36930a809..upstream/main
```

## Of this fork, commit by commit

`git log --first-parent 36930a809..` is the short way through. Early commit subjects name their area first (`gpu:`, `hle:`, `metal:`, `ios app:`, `lift-win:`), so `git log --oneline --grep '^gpk' 36930a809..` finds one.
