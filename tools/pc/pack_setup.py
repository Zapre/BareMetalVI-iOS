#!/usr/bin/env python3
"""Builds "BareMetal VI Setup.exe", the one program for the PC, and looks whether it can go to another PC as it is.

  pack_setup.py --to FOLDER [--pictures FOLDER] [--icon PNG]
  pack_setup.py --check EXE

--pictures  the scenes behind the pages of the app (story-back.webp, story-person.webp and so on; build.rs of the program
            lists them). They are not in the repository. Without them the pages show two large letters.
--icon      a square picture, best 1024 x 1024: the icon of the file and of its window. Needs Pillow. Without it a
            plain drawing is used.

The program carries its C runtime with it, so nothing has to be installed. What is looked at: that it asks Windows for
no runtime library, that it opens no console window, that Windows finds its icon and version, that the made-up iPhone
of the tests is not in it, and that no folder of the PC it was built on is named in it. docs/pc-setup.md says what the program does."""

import argparse
import hashlib
import json
import os
import re
import shutil
import struct
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
CRATE = ROOT / "apps" / "baremetal-setup-pc"
NAME = "BareMetal VI Setup.exe"
# What a PC has only after somebody installed it.
RUNTIME = ("vcruntime", "msvcp", "msvcr", "ucrtbase", "api-ms-win-crt", "concrt")
GUI = 2
IMPORTS, RESOURCES = 1, 2
# What the made-up iPhone is called and what it wants to be told: crates/baremetal-cable, src/made_up.
MADE_UP = (b"Made-up iPhone", b"trust-taken-back", b"--made-up")
# What Windows shows somewhere, from the title of a window to the largest view of a folder.
SIZES = (16, 20, 24, 32, 40, 48, 64, 128, 256)


class Exe:
    """The few things of a 64-bit Windows program that are looked at."""

    def __init__(self, data):
        self.data = data
        at = self.number("<I", 0x3C) if data[:2] == b"MZ" else 0
        if not at or data[at : at + 4] != b"PE\0\0":
            raise ValueError("this is not a Windows program")
        count, size = self.number("<H", at + 6), self.number("<H", at + 20)
        head = at + 24
        if self.number("<H", head) != 0x20B:
            raise ValueError("this is not a 64-bit program")
        self.subsystem = self.number("<H", head + 68)
        self.tables = [struct.unpack_from("<II", data, head + 112 + 8 * i) for i in range(self.number("<I", head + 108))]
        self.sections = [struct.unpack_from("<IIII", data, head + size + 40 * i + 8) for i in range(count)]

    def number(self, kind, at):
        return struct.unpack_from(kind, self.data, at)[0]

    def place(self, address):
        """Where in the file lies what is loaded at `address`."""
        for size, begin, stored, at in self.sections:
            if begin <= address < begin + max(size, stored):
                return at + address - begin
        raise ValueError("this program is damaged")

    def imports(self):
        """The libraries it asks Windows for."""
        address, size = self.tables[IMPORTS]
        names = []
        at = self.place(address) if size else None
        while at is not None and self.number("<I", at + 12):
            name = self.place(self.number("<I", at + 12))
            names.append(self.data[name : self.data.index(b"\0", name)].decode("ascii"))
            at += 20
        return names


def problems(data, private=()):
    """What is wrong with a finished program. `private`: folders whose names are nobody's business."""
    exe = Exe(data)
    out = [f"it needs {n}, which a PC has only after an installation" for n in exe.imports() if n.lower().startswith(RUNTIME)]
    if exe.subsystem != GUI:
        out.append("it opens a console window beside its own")
    if not exe.tables[RESOURCES][1]:
        out.append("it has no icon and no version")
    if any(name in data for name in MADE_UP):
        out.append("it has the made-up iPhone of the tests in it")
    low = data.lower()
    for folder in private:
        name = str(folder).lower()
        if any(n.encode(c) in low for n in {name, name.replace("\\", "/")} for c in ("utf-8", "utf-16-le")):
            out.append(f"it names the folder {folder}")
    return out


def wanted():
    """The pictures the program can carry, as its build.rs lists them."""
    text = (CRATE / "build.rs").read_text(encoding="utf-8")
    return re.findall(r'"([\w-]+\.webp)"', text[text.index("const PICTURES") : text.index("fn main")])


def icon(picture, folder):
    """Makes of a square picture what build.rs takes: setup.ico with all sizes, and setup.png for the window."""
    try:
        from PIL import Image
    except ImportError:
        sys.exit("--icon needs Pillow: pip install pillow")
    with Image.open(picture) as whole:
        if whole.width != whole.height or whole.width < SIZES[-1]:
            sys.exit(f"{picture} has to be square and at least {SIZES[-1]} pixels wide.")
        whole = whole.convert("RGBA")
        images = [whole.resize((size, size), Image.Resampling.LANCZOS) for size in SIZES]
    ico = folder / "setup.ico"
    # As plain images: compressed ones are only safe in the largest size.
    images[-1].save(ico, sizes=[i.size for i in images], append_images=images[:-1], bitmap_format="bmp")
    images[-1].convert("RGB").save(ico.with_suffix(".png"), optimize=True)
    return ico


def private():
    """The folders of this PC that could get into the program: where the sources and the libraries lie."""
    return [ROOT, Path.home(), cargo_home()]


def cargo_home():
    return Path(os.environ.get("CARGO_HOME") or Path.home() / ".cargo")


def build(pictures, ico):
    if os.name != "nt":
        sys.exit("The program is for Windows and is built there.")
    env = dict(os.environ)
    env.pop("SETUP_PICTURES", None)
    env.pop("SETUP_ICON", None)
    if ico:
        env["SETUP_ICON"] = str(ico.resolve())
    if pictures:
        missing = [n for n in wanted() if not (pictures / n).is_file()]
        if missing:
            sys.exit(f"{pictures} has no {', '.join(missing)}.")
        env["SETUP_PICTURES"] = str(pictures.resolve())
    # Places in the sources are named in a program for its messages: without the folders above them.
    flags = ["-Ctarget-feature=+crt-static", f"--remap-path-prefix={ROOT}=source", f"--remap-path-prefix={cargo_home()}=cargo"]
    env |= {
        "CARGO_ENCODED_RUSTFLAGS": "\x1f".join(flags),
        "CARGO_PROFILE_RELEASE_DEBUG": "0",
        "CARGO_PROFILE_RELEASE_STRIP": "symbols",
        "CARGO_PROFILE_RELEASE_LTO": "fat",
        "CARGO_PROFILE_RELEASE_CODEGEN_UNITS": "1",
    }
    command = ["cargo", "build", "--release", "--locked", "-p", "baremetal-setup-pc", "--message-format=json-render-diagnostics"]
    run = subprocess.run(command, cwd=ROOT, env=env, stdout=subprocess.PIPE, text=True, encoding="utf-8")
    if run.returncode:
        sys.exit("The program was not built.")
    said = [json.loads(line) for line in run.stdout.splitlines() if line.startswith("{")]
    return Path(next(m["executable"] for m in reversed(said) if m.get("executable")))


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    a.add_argument("--to", type=Path)
    a.add_argument("--pictures", type=Path)
    a.add_argument("--icon", type=Path)
    a.add_argument("--check", type=Path)
    a = a.parse_args()
    if not a.to and not a.check:
        sys.exit("Say where the program goes: --to FOLDER.")
    with tempfile.TemporaryDirectory(prefix="setup-icon-") as folder:
        ico = icon(a.icon, Path(folder)) if a.icon else None
        exe = a.check or build(a.pictures, ico)
    data = exe.read_bytes()
    wrong = problems(data, private())
    if wrong:
        sys.exit(f"{exe} cannot go to another PC:\n" + "\n".join(f"  {w}" for w in wrong))
    if not a.check:
        a.to.mkdir(parents=True, exist_ok=True)
        out = a.to / NAME
        coming = out.with_name(NAME + ".coming")
        shutil.copyfile(exe, coming)
        os.replace(coming, out)
        exe = out
    print(f"{exe}\n{len(data):,} bytes, SHA-256 {hashlib.sha256(data).hexdigest()}")


if __name__ == "__main__":
    main()
