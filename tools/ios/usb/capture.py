"""Run the installed app over USB, take its log and say what it did.

    python capture.py run --seconds 300 --set BAREMETAL_SMOOTH=0 --shot-every 60
    python capture.py pull                  the logs of the last run, nothing is started
    python capture.py shot                  one picture of the screen
    python capture.py state                 locked or not, battery, temperature, power draw, build
    python capture.py summary <log>         the same summary from a log on the PC

`run` starts the app, lets it go straight into the game, closes it at the end and removes the file it made for that. An
app that is already open is left alone, and only the process this tool started is ever closed. Results go to --out, or
to a new folder BareMetal-captures/ in your home folder; the logs name your phone's folders, so read them before you
share them.
"""
import argparse, asyncio, json, re, sys, time, uuid
from pathlib import Path

from phone import FLAG, Phone, checked
from report import CaptureError, report

OUT = Path.home() / "BareMetal-captures"


async def capture(phone, out, note, *, seconds, shot_every=0, no_autoboot=False,
                  keep_running=False, settings=None):
    if await checked("Initial PID query", phone.pid()):
        raise CaptureError("The app is already running. Left it untouched.")
    # The launch timestamp has one-second precision. Ensure earlier closed sessions precede it.
    await asyncio.sleep(1.1)
    first = await checked("Device clock", phone.clock())
    began = time.monotonic()
    unique = uuid.uuid4().hex
    marker = f"USB test {unique}\n".encode()
    temp = f"/Documents/.usb-test-{unique}"
    owned = launched = None
    attempted_flag = False
    errors = []
    try:
        if not no_autoboot:
            attempted_flag = True
            await checked("Creating autoboot", phone.set_flag(marker, temp))
            note("Temporary autoboot verified.")
        launched = await checked("Launching", phone.launch(settings), 90)
        if not launched or await checked("Launch confirmation", phone.pid()) != launched:
            raise CaptureError("Could not confirm the new PID. No close attempted.")
        owned = launched
        note(f"Test started. Requested duration {seconds} s.")
        start = time.monotonic()
        next_shot = start + min(5, shot_every)
        while (remaining := start + seconds - time.monotonic()) > 0:
            await asyncio.sleep(min(5, remaining))
            current = await checked("Monitoring test PID", phone.pid())
            if current != owned:
                owned = None
                errors.append("Test process exited early or was replaced. No close attempted.")
                break
            now = time.monotonic()
            if shot_every and next_shot <= now < start + seconds:
                path = out / f"shot-{int(now-start):05d}.png"
                await checked("Screenshot", phone.shot(path))
                next_shot = now + shot_every
    except CaptureError as exc:
        errors.append(str(exc))
    finally:
        # A failed close must never skip flag cleanup. Cancellation also goes through here.
        if owned and not keep_running:
            try:
                await checked("Closing the test PID", phone.close_owned(owned))
            except CaptureError as exc:
                errors.append(str(exc))
        if attempted_flag:
            for name in (FLAG, temp):
                try:
                    await checked("Autoboot cleanup", phone.remove_owned(name, marker))
                except CaptureError as exc:
                    errors.append(f"Check {name}. {exc}")
                    print(errors[-1], file=sys.stderr)
    if launched:
        # Use the phone's own epoch and elapsed monotonic time, never a PC clock assumption.
        last = first + int(time.monotonic()-began) + 2
        try:
            await checked("Log transfer", phone.pull(out), 1800)
            text = report(out / "logs" / "baremetal.log", (first, last))
            if errors:
                text = "INCOMPLETE TEST\n" + text
            (out / "summary.txt").write_text(text + "\n", encoding="utf-8")
            note(text)
        except CaptureError as exc:
            errors.append(str(exc))
    if errors:
        raise CaptureError(" ".join(errors))
    note("Capture complete. " + ("Test left running as requested." if keep_running else "Test PID closed."))


async def live(args):
    phone = await checked("USB discovery", Phone.connect())
    if args.command == "state":
        app = await checked("App query", phone.app())
        print(json.dumps({"build": app.get("CFBundleVersion"), **await checked("Power query", phone.power())}))
        return
    stamp = time.strftime("%Y%m%d-%H%M%S")
    if args.command == "shot":
        path = args.out or OUT / (stamp + ".png")
        path.parent.mkdir(exist_ok=True, parents=True)
        await checked("Screenshot", phone.shot(path))
        print(path)
        return
    label = re.sub(r"[^a-zA-Z0-9_.-]", "_", getattr(args, "label", "pull"))[:64]
    out = args.out or OUT / (stamp + "-" + label)
    out.mkdir(parents=True, exist_ok=False)
    print(out, flush=True)
    if args.command == "pull":
        await checked("Log transfer", phone.pull(out), 1800)
        return
    with (out / "run.txt").open("x", encoding="utf-8") as log:
        def note(message):
            print(message, flush=True)
            print(time.strftime("%H:%M:%S"), message, file=log, flush=True)
        try:
            await capture(phone, out, note, seconds=args.seconds, shot_every=args.shot_every,
                          no_autoboot=args.no_autoboot, keep_running=args.keep_running,
                          settings=dict(s.split("=", 1) for s in args.set))
        except CaptureError as exc:
            print(f"FAILED {exc}", file=log)
            raise


def options(argv=None):
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    run = commands.add_parser("run")
    run.add_argument("--seconds", type=int, default=300)
    run.add_argument("--label", default="run")
    run.add_argument("--set", action="append", default=[], metavar="NAME=VALUE",
                     help="a setting for this run only; it wins over the app's settings file")
    run.add_argument("--shot-every", type=int, default=0, help="a picture of the screen every so many seconds")
    run.add_argument("--no-autoboot", action="store_true", help="stay on the app's first page")
    run.add_argument("--keep-running", action="store_true")
    for cmd in (run, commands.add_parser("pull"), commands.add_parser("shot")):
        cmd.add_argument("--out", type=Path)
    commands.add_parser("state")
    commands.add_parser("summary").add_argument("logfile", type=Path)
    args = parser.parse_args(argv)
    if args.command == "run":
        if args.seconds <= 0 or args.shot_every < 0:
            parser.error("Duration must be positive and the picture interval not negative.")
        if bad := [s for s in args.set if not re.match(r"BAREMETAL_[A-Z0-9_]+=", s)]:
            parser.error(f"not a setting: {bad[0]}")
    return args


def main():
    args = options()
    try:
        if args.command == "summary":
            print(report(args.logfile))
        else:
            asyncio.run(live(args))
    except (CaptureError, OSError) as exc:
        sys.exit(str(exc))


if __name__ == "__main__":
    main()
