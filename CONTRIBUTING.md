# Contributing to BareMetalVI for iPhone

The goal: the title running natively on an iPhone, from a copy the player owns, built on a Windows PC. People and coding agents follow the same rules. Agents also read [AGENTS.md](AGENTS.md).

This is a fork. Changes that help the Mac as well belong first in the original project, BareMetalVI, under its own rules. Do not carry our questions or reports there.

## The one rule

**Nothing from the game is ever committed or posted.** That covers executables, DLLs, shaders, textures, audio, films, keys, dumps, decrypted files, disassembly listings and pictures of the game, and everything made from them: packs, lifted libraries, converted programs, and every `.ipa`, because it holds lifted code. The same goes for Microsoft's GDK and Apple's SDK files (the Metal Shader Converter is installed by each user, never copied in here). `cargo xtask policy` checks what it can. Findings such as "the boot waits on the record at this address" are fine; copied code or bytes are not. How the GDK reference may be used is in AGENTS.md.

Two more:

- **Nothing private.** No names or mail addresses, no folder names of your PC, no keys, certificates or signing profiles. Read a log before you attach it.
- **No AI attribution lines** (`Co-Authored-By`, "Generated with ...") in commits or pull requests. That is the original's rule and we keep it.

## Set up

[docs/ios.md](docs/ios.md) goes from an empty PC to the app. For most changes this is enough:

```bash
rustup toolchain install 1.98.1
rustup target add aarch64-apple-ios --toolchain 1.98.1
rustup component add rustfmt llvm-tools --toolchain 1.98.1
export PATH="$(rustup run 1.98.1 rustc --print sysroot)/bin:$PATH"
cargo xtask install-hooks        # runs the asset policy before each commit
```

Set `CARGO_TARGET_DIR` to a folder outside the repository on a drive with room.

## Check before you open a pull request

```bash
cargo xtask policy
cargo xtask switches --check
python tools/ci/format_check.py
python tools/ci/check_github.py          # if you changed something under .github
bash tools/ci/rust-tests.sh
bash tools/ci/python-tests.sh
python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 3
```

Also run the tests of the crates you changed. `.cargo/config.toml` runs them one at a time. Leave it so for `baremetal-gpu` and `baremetal-metal`.

## Rules

### Merging

1. On top of the current `main` the change builds, its tests pass and the checks above are clean. Put the commands and the end of their output in the pull request.
2. One topic per pull request, small enough to be read in one sitting. New code goes in a new module, not into the largest files (`glue.rs`, `textures.rs`, `gfx.rs`, `native/host.rs`).
3. Never merge over an open request for changes, and do not rewrite history that others have.
4. Keep the Mac code building in principle: put what is only for the phone behind `target_os = "ios"`. We have no Mac to test on, so say when you touched code both use.
5. Do not format files you did not write. Every edit under `crates/baremetal-shader` moves the folder of the phone's translations ([docs/ios.md](docs/ios.md#7-the-graphics-programs)): gather such changes and say so.

### What counts as proof

1. **A bug found by reading:** a unit test that fails without the fix.
2. **Tried on the PC first.** Whatever a test, a replay (`tools/shader-replay`, `tools/pool-replay`) or a checker can show is shown there before a phone is used.
3. **Speed, power, memory:** runs in turns (base, change, base) at one place, with build, settings and the state of the phone. The phone slows down as it warms up, so one run each proves nothing.
4. **A change of the picture or the sound:** say in words what changed, at which place and for how long you looked. Pictures stay with you.
5. **A change of the shader translator:** the corpus sweep of AGENTS.md. CI fails such a pull request without the section in its text.
6. **Not tried on a phone** is allowed, but it must be written. "Looks better" is no proof.

### Switches

1. Every `BAREMETAL_*` name is a row in the register in `crates/baremetal-core/src/switches/list.rs`, with kind, default and one sentence of at most 120 characters. `cargo xtask switches` writes [docs/switches.md](docs/switches.md) from it.
2. Read switches through the register, not with `std::env::var`.
3. A new one is off until it was measured. One that brought nothing goes again, together with its code.
4. A setting that a player would change should act while the game runs.

### Pages

1. One fact, one place. Numbers about speed, memory and faults stand in [docs/status.md](docs/status.md), with date, build and place. The README repeats only a few of them.
2. A number is measured and says where and when, or it is left out.
3. Plain words and short sentences.
4. Notes of a hunt belong in the issue, not in a page that grows forever.

## Find something to work on

[docs/ROADMAP.md](docs/ROADMAP.md) has the order. If there are [issues](../../issues), take an unassigned one and say so there. If there is none for what you want to do, open one first, with what is wrong and what you plan. Reports from other iPhone models are worth more to us than anything else.

## CI

`.github/workflows/ci.yml` runs on GitHub's Windows runners, for pull requests, for `main` and by hand. It needs no secret and sends nothing anywhere.

| Job | What it checks |
| --- | --- |
| Policy, switches, format and scripts | the asset policy, the switch register, rustfmt except for listed files, the files under `.github`, the tests of the Python tools, and the sweep section of a translator change |
| Tests without the game | the Rust tests that need no game and no graphics device |
| iPhone check | the whole workspace compiled for the phone, not linked |

Its steps ran on our own PC, and on GitHub for `main` on 25 December 2026.

It does not cover the graphics tests, the lift, a whole package, or anything that needs the game or a phone. `labeler.yml` puts area labels on pull requests from branches of this repository, not on those from forks; create the labels named in `.github/labeler.yml` once.

`tools/ci/unformatted.txt` lists the files that never saw rustfmt. The list may only get shorter; `python tools/ci/format_check.py --shrink` does that.

## How the code is laid out

| Folder | What it does |
| --- | --- |
| `apps/baremetal-ios` | the app: start page, start of the title, log, controller, link to the PC |
| `crates/baremetal-loader` | maps the title's program, threads, exceptions |
| `crates/baremetal-hle` | the Windows and console calls; `modules/gpk*` the packs, `modules/films` the films |
| `crates/baremetal-platform` | memory, threads and waiting on Apple systems |
| `crates/baremetal-gpu` | the console's Direct3D 12 on our host |
| `crates/baremetal-metal` | Metal itself, and the two programs that convert graphics programs on the PC |
| `crates/baremetal-shader` | the console's graphics code to DXIL |
| `crates/baremetal-recomp`, `tools/lift-win` | the title's x86-64 code to arm64 |
| `tools/ios` | package, signing notes, link, cable tools |
| `tools/gpk-pack`, `tools/gpk-check`, `tools/phone-swap` | pack, prove and exchange the game files |
| `apps/baremetal`, `apps/macos-launcher`, `tools/macos` | the original's Mac app and tools, kept as they were |

## Be kind

Be patient with newcomers, assume good faith, and keep discussion about the code. Harassment of any kind isn't tolerated. By contributing, you agree to license your work under the GPL-3.0.
