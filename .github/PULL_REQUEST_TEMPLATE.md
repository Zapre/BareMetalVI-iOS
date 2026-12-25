## What this changes

<!-- One topic per pull request, against `main`. Write `Refs #<issue>` if there is one. -->

## What shows that it works

<!-- Keep what applies and delete the rest. No pictures of the game, no game files, no dumps. See CONTRIBUTING.md, "What counts as proof". -->

- **Tests:** the test that fails without the change:
- **On the phone:** model, iOS version, build number, place, how long, what was seen:
- **Speed, power or memory:** runs in turns (base, change, base) at the same place:

  | | Base | Change | Base again |
  | --- | --- | --- | --- |
  | Real pictures a second | | | |

- **Not tried on a phone:** say so here. That is fine, but it must be said.

## Commands run and the last lines of their output

```
$ cargo xtask policy
...
$ bash tools/ci/rust-tests.sh
...
$ python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 3
...
```

## Shader corpus sweep

<!-- Only if non-test code under `crates/baremetal-shader/` changes; otherwise delete this section. CI wants a number after
     `Regressions:`, and it must be 0. Such a change also moves the folder of the phone's translations (docs/ios.md). -->

- Shaders swept: <n>
- Regressions: <n, must be 0>
- Output changed (each one explained):

## Checklist

- [ ] No game files, game code, listings, dumps, packs, lifted libraries, `.ipa` or SDK files are included
- [ ] No names, mail addresses, folder names of a PC, keys or signing files are included
- [ ] A new `BAREMETAL_*` switch has its row in the register, and `docs/switches.md` was made again
- [ ] I read the whole diff myself, also where a tool wrote it
