#!/usr/bin/env python3
r"""The phone over USB from this PC, through pymobiledevice3: install, copy data in, fetch logs back.

    python tools/ios/device.py doctor                       what works on this PC, what is missing
    python tools/ios/device.py install signed.ipa
    python tools/ios/device.py push bootpack=D:\port\bootpack library-cache=D:\port\bmvi-data\metal-cache-boot
    python tools/ios/device.py pull D:\port\ios\from-phone   logs/ and library-cache/missing/ from the phone
    python tools/ios/device.py ls [folder]                  what is in the app's Documents
    python tools/ios/device.py launch                       start the app with its output in this console
    python tools/ios/device.py log                          the phone's system log, live

`push NAME=DIR` copies DIR to Documents/NAME of the app, which is where the app looks for it
(the same names as `build_ipa.py --data`). Options: --bundle-id (default org.baremetalvi.ios; a
signing service may rename it: `device.py apps` lists what is installed), --pmd3 (the
pymobiledevice3 executable; default the venv in D:\port\ios\devtools, or BAREMETAL_IOS_PMD3).

Needs, once, from the phone's owner: Apple's device support installed on the PC ("Apple Devices"
from the Microsoft Store), the phone connected and trusted. See tools/ios/README.md.
"""
import argparse
import os
import subprocess
import sys
from pathlib import Path

DEFAULT_PMD3 = r"D:\port\ios\devtools\.venv\Scripts\pymobiledevice3.exe"


def main():
    ap = argparse.ArgumentParser(description=__doc__.split("\n")[0])
    ap.add_argument("--bundle-id", default="org.baremetalvi.ios")
    ap.add_argument("--pmd3", default=os.environ.get("BAREMETAL_IOS_PMD3", DEFAULT_PMD3))
    ap.add_argument("command", choices=["doctor", "apps", "install", "push", "pull", "ls", "launch", "log"])
    ap.add_argument("args", nargs="*")
    a = ap.parse_args()
    if not Path(a.pmd3).exists():
        sys.exit(f"pymobiledevice3 not found at {a.pmd3}: python -m venv <dir>; <dir>\Scripts\pip install pymobiledevice3")

    def pmd3(*args):
        line = [a.pmd3, "--no-color", *map(str, args)]
        print("  $", " ".join(line))
        return subprocess.run(line).returncode

    if a.command == "doctor":
        return pmd3("doctor")
    if a.command == "apps":
        return pmd3("apps", "list")
    if a.command == "install":
        if len(a.args) != 1:
            sys.exit("install: one .ipa (signed)")
        return pmd3("apps", "install", a.args[0])
    if a.command == "push":
        if not a.args:
            sys.exit("push: NAME=DIR ...")
        for item in a.args:
            name, _, src = item.partition("=")
            if not name or not Path(src).exists():
                sys.exit(f"push {item}: expected NAME=DIR with DIR existing")
            code = pmd3("apps", "push", "--documents", a.bundle_id, src, name)
            if code:
                return code
        return 0
    if a.command == "pull":
        if len(a.args) != 1:
            sys.exit("pull: a local folder for what comes back")
        out = Path(a.args[0])
        out.mkdir(parents=True, exist_ok=True)
        code = pmd3("apps", "pull", "--documents", a.bundle_id, "logs", out / "logs")
        # The miss folder exists only after a run that missed shaders.
        pmd3("apps", "pull", "--documents", a.bundle_id, "library-cache/missing", out / "missing")
        return code
    if a.command == "ls":
        # The interactive shell is the only listing the tool has; one command through stdin.
        folder = a.args[0] if a.args else "."
        line = [a.pmd3, "--no-color", "apps", "afc", "--documents", a.bundle_id]
        print("  $", " ".join(line), f"  (ls {folder})")
        return subprocess.run(line, input=f"ls {folder}\nexit\n", text=True).returncode
    if a.command == "launch":
        pmd3("mounter", "auto-mount")
        return pmd3("developer", "dvt", "launch", "--stream", "--kill-existing", a.bundle_id)
    if a.command == "log":
        return pmd3("syslog", "live")


if __name__ == "__main__":
    sys.exit(main())
