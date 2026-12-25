# Pages

## Start here

| Page | What it says |
| --- | --- |
| [../README.md](../README.md) | what the port is, where it stands, what you need |
| [ios.md](ios.md) | from an empty Windows PC to the app on the phone, then logs, measuring, crashes, and what is missing |
| [status.md](status.md) | numbers, each with date and place, and the known faults |
| [ROADMAP.md](ROADMAP.md) | what comes first and how we know that it is done |
| [architecture.md](architecture.md) | the parts and how they work together, on the PC and on the phone |
| [changes-since-original.md](changes-since-original.md) | what the fork changed, by area, and how much |
| [asset-policy.md](asset-policy.md) | what may never come in here |
| [switches.md](switches.md), [switches/](switches/README.md) | every `BAREMETAL_*` setting; the longer pages for some |

## Tools

[tools/ios](../tools/ios/README.md) build and link · [tools/ios/package](../tools/ios/package/README.md) the package · [tools/ios/usb](../tools/ios/usb/README.md) measuring over a cable · [tools/lift-win](../tools/lift-win/README.md) lifting · [tools/gpk-pack](../tools/gpk-pack/README.md) and [tools/gpk-check](../tools/gpk-check/README.md) the game files · [tools/phone-swap](../tools/phone-swap/README.md) exchanging packs · [tools/sound-pack](../tools/sound-pack/README.md) sound · [films.md](films.md) films · [tools/shader-replay](../tools/shader-replay/README.md) one graphics program on the PC

## From the original project

Written for the Mac. What they say about the console, the title and the shared code holds here too.

| Page | What it says |
| --- | --- |
| [recompiler.md](recompiler.md) | x86-64 to arm64. Has our additions about access forms |
| [metal-backend.md](metal-backend.md) | the Metal side |
| [native-host.md](native-host.md), [native-host-2.md](native-host-2.md) | index of the original's notes: [platform](native-host-platform.md), [GPU](native-host-gpu.md), [shaders](native-host-shaders.md), [textures](native-host-textures.md), [rendering](native-host-rendering.md), [diagnostics](native-host-diagnostics.md) |
| [host-lock-second-pass.md](host-lock-second-pass.md), [host-lock-third-pass.md](host-lock-third-pass.md) | less work under the title's lock |
| [shadow-if-conversion.md](shadow-if-conversion.md), [shadow-synchronized-loops.md](shadow-synchronized-loops.md), [shadow-lds-atomics.md](shadow-lds-atomics.md) | translating the shadow programs |
| [hang-notes.md](hang-notes.md), [outfit-notes.md](outfit-notes.md) | two hunts of November 2026 |
| [upstream-integrations.md](upstream-integrations.md) | what the original took from its own sources |
| [macos.md](macos.md) | the Mac app: kept, not tried here |

Numbers like #196 in these pages are issues of the original project, not of this one.

## History

[history/port-start.md](history/port-start.md) is the plan of the first day. Taken out of this fork: the original's roadmap (its tracker is not ours), its page for several agents on one Mac (the rules that still hold are in [AGENTS.md](../AGENTS.md)), and three scripts of its team's Mac ([tools/macos](../tools/macos/README.md) says why). All of it is still in the history, at commit `36930a809`.
