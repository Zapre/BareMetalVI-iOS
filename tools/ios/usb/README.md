# tools/ios/usb: measure and drive the app over the cable

Small tools for a phone on USB. They read the app's log, take pictures, start a run with other settings and record what
the phone's cores do. They install nothing, and they never close an app they did not start.

| File | What it does |
| --- | --- |
| `capture.py` | `run` starts the game for some minutes with settings of your choice, closes it, takes the logs and prints a summary; `pull`, `shot`, `state`, `summary` do one part each |
| `trace.py` | records threads, scheduler, power limit and graphics load of the running game |
| `trace_read.py` | reads such a recording; `--power` prints the phone's power limit for the chip and what it drew |
| `report.py` | frame rate, frame times, memory, heat and faults of one launch, from its log; needs only Python |
| `phone.py` | the connection the others share, also [tools/phone-swap](../../phone-swap/README.md) |

## What you need

- Python 3.12 or newer with `pymobiledevice3` (used with version 11.8) and, for `trace_read.py`, `numpy`.
- A phone that trusts this PC. `run`, `shot` and `trace.py` also need the phone's developer mode and its developer disk
  image (`python -m pymobiledevice3 mounter auto-mount`).
- The app's bundle identifier in `PHONE_BUNDLE` if your signing service changed it.

```powershell
python tools/ios/usb/capture.py run --seconds 300 --set BAREMETAL_KEPT_WORK=0
python tools/ios/usb/trace.py --out D:/traces/town
python tools/ios/usb/trace_read.py --power D:/traces/town
```

A setting given with `--set` holds for that run only and wins over the app's settings file; the app's log says so.

## What is tested

The tests run without a phone, with a stand-in for it: `python -m unittest discover -s tools/ios/usb`. The connection,
the recording and the start of a run are the code that measured the numbers in [docs/status.md](../../../docs/status.md),
gathered into this folder on 25 December 2026. In this form they have not run against a phone yet.

Not here: the tool that changes the title's own numbers while the game runs. It works only with one build of the game
and one build of the app, and it cannot be tested without a phone.
