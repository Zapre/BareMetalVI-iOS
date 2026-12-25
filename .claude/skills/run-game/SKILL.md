---
name: run-game
description: Build the iPhone app on Windows, start a run on a phone over the cable with other settings, and read its log. Use when asked to build, run or test the app, or to check how far a change gets.
---

# Run the title on the phone

The phone belongs to a person. Start, change or close nothing on it unless they asked for it, and never close a game they are playing. Never copy any game file, pack or package into the repository.

## First on the PC

```bash
export PATH="$(rustup run 1.98.1 rustc --print sysroot)/bin:$PATH"
export CARGO_TARGET_DIR=<folder outside the repository>
bash tools/ci/rust-tests.sh
python tools/ios/ios_env.py cargo check --workspace --target aarch64-apple-ios -j 3
```

## Build

`python tools/ios/package/package.py build --dry-run`, then without `--dry-run`. It needs a clean tree, `tools/ios/package/package.toml` and the lifted libraries (`docs/ios.md`, steps 3 and 4). The package is unsigned: a person signs and installs it. A change of settings needs no new package.

## Run

```bash
python tools/ios/usb/capture.py state                                   # is the app there, does it run?
python tools/ios/usb/capture.py run --seconds 300 --set NAME=VALUE      # start, wait, close, fetch the logs, summary
python tools/ios/usb/report.py <log>                                    # the summary again, without a phone
```

- One run at a time. Close it at once when it is over or stands still: a frozen game heats the phone for nothing.
- For numbers, take turns: base, change, base, at one place. The power limit falls as the phone warms up.
- `BAREMETAL_KEYS=<seconds>:<key>,...` presses keys at given times. The test app's settings switch it off with one far away.

## Read the log

- The first lines name the build, the settings taken and how the last run ended. If it says memory, still look for `FATAL` and `unhandled`: a crash of the title can look the same.
- `frame presented` keeps coming while pictures are made. The report about a standstill shows every thread.
- A graphics program without a library is named once. Its things are not drawn until the PC has converted it (`docs/ios.md`, step 7).
- `BAREMETAL_TRACE_FRAME_TIME=1` splits the time of a picture; its page is `docs/switches/BAREMETAL_TRACE_FRAME_TIME.md`.

New numbers go to `docs/status.md`, with date, build, place and settings.
