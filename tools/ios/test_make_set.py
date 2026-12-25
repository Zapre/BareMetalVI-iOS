"""Make sets out of made-up packs: complete, wrong, stopped, killed, damaged. No file of the game, no phone."""

import hashlib
import io
import json
import os
import random
import subprocess
import sys
import tempfile
import time
import unittest
from contextlib import redirect_stderr, redirect_stdout
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import make_set
import pack_graphics

HERE = Path(__file__).resolve().parent
EXAMPLE = HERE.parents[1] / "crates/baremetal-setup/src/example-set.json"
PART = 1 << 20


def noise(seed, size):
    return random.Random(seed).randbytes(size)


def pack(seed, size):
    """A pack whose head says that its tables lie at the end."""
    data = bytearray(noise(seed, size))
    data[:8] = b"GPK2" + (2).to_bytes(4, "little")
    for at in (24, 32, 40):
        data[at:at + 8] = (size - 32).to_bytes(8, "little")
    return bytes(data)


def program(built=make_set.BUILT, image=make_set.IMAGE):
    """The head of a program that was built then and takes that much memory, and noise."""
    data = bytearray(noise(100, 3000))
    data[:2], data[60:64], data[0x78:0x7C] = b"MZ", (0x78).to_bytes(4, "little"), b"PE\0\0"
    data[0x80:0x84], data[0xC8:0xCC] = built.to_bytes(4, "little"), image.to_bytes(4, "little")
    return bytes(data)


def files(folder):
    return {p.relative_to(folder).as_posix(): p.read_bytes() for p in Path(folder).rglob("*") if p.is_file()}


def flat(want):
    """What a set of these files looks like: one folder, no folders in it."""
    return {make_set.flat(key): data for key, data in want.items()}


class Sets(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.at = Path(tmp.name)
        self.packs, self.game, self.out = self.at / "packs", self.at / "my game", self.at / "drive"
        # Parts of 1 MiB, so that small files are large ones.
        for name, value in (("PART", PART), ("PIECE", 100_000)):
            patcher = patch.object(make_set, name, value)
            patcher.start()
            self.addCleanup(patcher.stop)
        self.want = {
            "bootpack/levels.rpf.gpk": pack(1, 5 * PART + 77),
            "bootpack/audio.rpf.gpk": pack(2, 2 * PART),
            "bootpack/pack/story000/story000.rpf.gpk": pack(3, 200_000),
            "bootpack/data/ttdb/ground.ttpf.gpk": pack(4, 60),
        }
        for key in list(self.want):
            note = b'{"pack": %d}' % len(self.want[key]) if "levels" in key else b""
            self.want[key + ".done"] = note
        for key, data in self.want.items():
            self.put(self.packs / key.removeprefix("bootpack/"), data)
        inside = self.game / "GTA"
        for name in ("levels.rpf", "audio.rpf", "pack/story000/story000.rpf", "data/ttdb/ground.ttpf", "readme.txt"):
            self.put(inside / name, b"original")
        for i, name in enumerate(("game_master.exe",) + make_set.LOOSE):
            self.want["game/" + name] = noise(100 + i, 3000) if i else program()
            self.put(inside / name, self.want["game/" + name])
        # What lies about in such a folder and does not belong into a set.
        self.put(self.packs / "build.log", b"x")
        self.put(self.packs / "levels.rpf.gpk.part", b"x")

    def put(self, path, data):
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_bytes(data)

    def run_tool(self, *args):
        out = io.StringIO()
        with redirect_stdout(out), redirect_stderr(out):
            code = make_set.main([str(a) for a in args])
        return code, out.getvalue()

    def make(self, *more):
        return self.run_tool(self.packs, "--game", self.game, "--to", self.out, *more)

    def test_a_set_holds_every_file_and_a_list_that_fits(self):
        code, said = self.make()
        self.assertEqual(code, 0, said)
        home = self.out / "BareMetal VI game set"
        made = files(home)
        found = json.loads(made.pop("set.json"))
        self.assertEqual(made, flat(self.want))
        self.assertIn("4 packs and 22 small files", said)
        self.assertIn("There are no graphics programs in it", said)
        self.assertIn("Streets, buildings and land", said)
        self.assertEqual(found["bytes"], sum(map(len, self.want.values())))
        self.assertTrue(found["files"][-1]["path"].endswith(".gpk.done"), "the notes come last")
        for entry in found["files"]:
            data = self.want[f"{entry.get('in', 'bootpack')}/{entry['path']}"]
            self.assertEqual((entry["bytes"], entry["sha256"]), (len(data), hashlib.sha256(data).hexdigest()))
            self.assertEqual(entry["ends"], hashlib.sha256(data[:4096] + data[-4096:]).hexdigest())
            parts = [hashlib.sha256(data[i:i + PART]).hexdigest() for i in range(0, len(data), PART)]
            self.assertEqual(entry.get("parts", {}).get("sha256", parts[:1]), parts)
        # Again: only what is different is written.
        self.want["bootpack/audio.rpf.gpk"] = pack(20, 2 * PART)
        self.put(self.packs / "audio.rpf.gpk", self.want["bootpack/audio.rpf.gpk"])
        before = {p: p.stat().st_mtime_ns for p in home.rglob("*") if p.is_file()}
        self.assertEqual(self.make()[0], 0)
        written = [p.name for p, at in before.items() if p.stat().st_mtime_ns != at]
        self.assertEqual(sorted(written), ["audio.rpf.gpk", "set.json"])
        made = files(home)
        found = json.loads(made.pop("set.json"))
        self.assertEqual(made, flat(self.want))
        # And the list alone is the same list.
        code, said = self.run_tool(self.packs, "--game", self.game, "--list", self.at / "other" / "set.json")
        self.assertEqual(code, 0, said)
        alone = json.loads((self.at / "other" / "set.json").read_text(encoding="utf-8"))
        self.assertEqual((alone["files"], alone["sum"]), (found["files"], found["sum"]))
        self.assertEqual(os.listdir(self.at / "other"), ["set.json"], "the notes are gone")

    def test_everything_that_is_wrong_is_said_at_once_and_nothing_is_made(self):
        (self.packs / "audio.rpf.gpk.done").unlink()
        (self.packs / "pack/story000/story000.rpf.gpk").unlink()
        whole = (self.packs / "levels.rpf.gpk").read_bytes()
        (self.packs / "levels.rpf.gpk").write_bytes(whole[:PART])
        (self.packs / "data/ttdb/ground.ttpf.gpk").write_bytes(b"GPK2" + b"\xff" * 56)
        (self.game / "GTA" / "msvcp140.dll").unlink()
        self.put(self.game / "GTA" / "movies.rpf", b"original")
        second = self.at / "second"
        self.put(second / "audio.rpf.gpk", pack(9, 5000))
        code, said = self.run_tool(self.packs, second, "--game", self.game, "--to", self.out)
        self.assertEqual(code, 1)
        for text in ("audio.rpf.gpk is there twice", "audio.rpf.gpk: it is not finished", "levels.rpf.gpk: it has 1048576 bytes and its note says",
                     "story000.rpf.gpk is missing, only its note", "ground.ttpf.gpk: it is damaged or was cut short",
                     "msvcp140.dll is missing", "2 of 5 archives of the game have no pack yet: movies.rpf, pack/story000/story000.rpf"):
            self.assertIn(text, said)
        self.assertFalse(self.out.exists())
        self.assertIn("does not look like the game", self.run_tool(self.packs, "--game", self.packs, "--to", self.out)[1])
        self.assertIn("There are no finished packs", self.run_tool(self.game, "--partial", "--to", self.out)[1])
        self.assertIn("There is no folder", self.run_tool(self.at / "nowhere", "--partial", "--to", self.out)[1])

    def test_a_pack_with_only_a_part_of_its_archive_is_refused(self):
        note = {"kept": 147_748_799, "original": 4_407_626_384, "pack": 200_000}
        self.put(self.packs / "pack/story000/story000.rpf.gpk.done", json.dumps(note).encode())
        self.assertIn("holds only a part of its archive (147.7 MB of 4.4 GB)", self.make()[1])
        self.assertEqual(self.make("--partial")[0], 0)

    def test_another_version_of_the_game_is_refused(self):
        inside = self.game / "GTA"
        (inside / "game_master.exe").write_bytes(program(built=5))
        self.assertIn("game_master.exe is not the program of version 1.0.2.1 of the game, or it was changed", self.make()[1])
        (inside / "MicrosoftGame.Config").write_text('<Game>\n<Identity Name="x" Version="1.0.3.0" /></Game>', encoding="utf-8")
        self.assertIn("This is version 1.0.3.0 of the game. The app needs version 1.0.2.1", self.make()[1])
        (inside / "game_master.exe").write_bytes(b"short")
        self.assertEqual(self.make()[0], 1)
        self.assertFalse(self.out.exists())

    def test_films_that_were_taken_out_of_the_packs(self):
        note = self.packs / "levels.rpf.gpk.done"
        note.write_text(json.dumps({"pack": 5 * PART + 77, "n film": 779, "around films": 5}))
        self.assertIn("779 films were taken out of the packs. They are in a file of their own", self.make()[1])
        self.put(self.packs / "films/films.bin", b"films")
        code, said = self.make()
        self.assertEqual(code, 0, said)
        home = self.out / "BareMetal VI game set"
        made = files(home)
        self.assertEqual((made["films+films.bin"], made["films+films.alone"]), (b"films", b""))
        self.assertEqual(self.run_tool("--check", home)[0], 0)
        # Without that note the films are in the packs, and the app keeps to them if a new one fails.
        note.write_bytes(self.want["bootpack/levels.rpf.gpk.done"])
        code, said = self.make("--name", "Second")
        self.assertEqual(code, 0, said)
        self.assertNotIn("films+films.alone", files(self.out / "Second"))

    def test_films_and_graphics_go_along(self):
        self.put(self.at / "films.bin", b"films")
        # Loose programs, as they are made: the tool that packs them has to come first.
        loose, shaders, packed = self.at / "loose", self.at / ("ab" * 8), self.at / "graphics"
        names = [hashlib.sha256(bytes([i])).hexdigest() for i in range(200)]
        programs = {name: b"BMLB" + (noise(i % 150, 700) if i % 3 else bytes(900 + i % 150)) for i, name in enumerate(names)}
        for name, data in programs.items():
            self.put(loose / name, data)
            self.put(shaders / name[:2] / name[2:], data[::-1])
        for name in ("crash-1", "missing/x", names[0][:60], "compile-once/progress"):
            self.put(loose / name, b"the phone's own")
        self.put(loose / "compile-once/created-pipelines.bin", b"list")
        command = [str(loose), "--translations", str(shaders), "--to", str(packed), "--jobs", "2"]
        said = io.StringIO()
        with redirect_stdout(said), redirect_stderr(said):
            self.assertEqual(pack_graphics.main(command), 1)
            self.assertIn("PREBUILT is missing", said.getvalue())
            self.put(loose / "PREBUILT", b"v1")
            self.assertEqual(pack_graphics.main(command), 0, said.getvalue())
        self.assertEqual(pack_graphics.read(packed / "library-cache/entries.bmc"), programs)
        backwards = {name: data[::-1] for name, data in programs.items()}
        self.assertEqual(pack_graphics.read(packed / "translations" / shaders.name / "entries.bmc"), backwards)
        size = (packed / "library-cache/entries.bmc").stat().st_size
        self.assertLess(size, sum(map(len, set(programs.values()))) + 16 + 48 * 200, "the same ones are there once")
        self.assertIn("has no packed graphics programs", self.make("--graphics", loose)[1])
        code, said = self.make("--graphics", packed, "--films", self.at / "films.bin")
        self.assertEqual(code, 0, said)
        self.assertNotIn("There are no graphics programs", said)
        made = files(self.out / "BareMetal VI game set")
        self.assertEqual(made["films+films.bin"], b"films")
        self.assertEqual(sorted(k for k in made if k.startswith(("library", "trans"))),
                         ["library-cache+PREBUILT", "library-cache+compile-once+created-pipelines.bin",
                          "library-cache+entries.bmc", f"translations+{shaders.name}+entries.bmc"])
        self.assertIn("Videos", said)

    def test_a_pack_that_is_still_written_is_refused(self):
        entries = make_set.collect([str(self.packs)], partial=True)
        with open(self.packs / "audio.rpf.gpk", "ab") as f:
            f.write(b"more")
        with self.assertRaisesRegex(make_set.Problem, "was changed while it was read"):
            make_set.make(entries, list_file=str(self.at / "set.json"), quiet=True)
        self.assertFalse((self.at / "set.json").exists())

    def test_a_full_drive_and_one_that_cannot_hold_the_files(self):
        usage = make_set.shutil.disk_usage(self.at)
        with patch.object(make_set.shutil, "disk_usage", return_value=usage._replace(free=1_000_000_000)):
            self.assertIn("has 1.0 GB free, the set needs 1.0 GB", self.make()[1])
        entries = make_set.collect([str(self.packs)], partial=True)
        entries[0].bytes = 5 << 30
        with patch.object(make_set, "disk_kind", return_value="FAT32"), \
                self.assertRaisesRegex(make_set.Problem, "Format the drive as exFAT"):
            make_set.make(entries, str(self.out), quiet=True)
        inside = self.out / "Set"
        self.out.mkdir(exist_ok=True)
        self.packs.rename(inside)
        self.assertIn("would lie on top", self.run_tool(inside, "--partial", "--to", self.out, "--name", "Set")[1])
        self.assertIn("cannot be used", self.run_tool(inside, "--partial", "--to", self.game / "GTA" / "readme.txt")[1])

    def test_a_stop_goes_on_with_what_is_there(self):
        entries = make_set.collect([str(self.packs)], str(self.game))
        real, calls = make_set.write, []

        def stops(out, at, piece):
            calls.append(at)
            if len(calls) == 40:
                raise KeyboardInterrupt
            real(out, at, piece)

        with patch.object(make_set, "write", stops), self.assertRaises(KeyboardInterrupt):
            make_set.make(entries, str(self.out), jobs=1, quiet=True)
        home = self.out / "BareMetal VI game set"
        self.assertFalse((home / "set.json").exists())
        self.assertTrue((home / "levels.rpf.gpk.coming").exists())
        # One part on the drive has changed since: it is written again.
        with open(home / "levels.rpf.gpk.coming", "r+b") as f:
            f.seek(PART + 5)
            f.write(b"?")
        written = []

        def counts(out, at, piece):
            written.append(len(piece))
            real(out, at, piece)

        with patch.object(make_set, "write", counts):
            make_set.make(entries, str(self.out), jobs=1, quiet=True)
        self.assertLess(sum(written), sum(map(len, self.want.values())) - 2 * PART, "whole parts stayed")
        made = files(home)
        made.pop("set.json")
        wrong = [k for k, data in flat(self.want).items() if made.get(k) != data]
        # What the drive lost afterwards only a look at the drive can find: that is what --check is for.
        self.assertEqual(wrong, ["levels.rpf.gpk"])
        code, said = self.run_tool("--check", home)
        self.assertEqual((code, "levels.rpf.gpk: damaged" in said), (1, True))

    def test_killed_at_any_moment(self):
        for wait in (0.05, 0.15, 0.3):
            script = ("import sys, time, make_set\n"
                      "make_set.PART, make_set.PIECE = 1 << 20, 100_000\n"
                      "real = make_set.write\n"
                      "def slow(*a):\n    time.sleep(0.01)\n    real(*a)\n"
                      "make_set.write = slow\n"
                      "sys.exit(make_set.main(sys.argv[1:]))\n")
            out = self.at / f"drive {wait}"
            command = [sys.executable, "-B", "-c", script, str(self.packs), "--game", str(self.game), "--to", str(out)]
            home = out / "BareMetal VI game set"
            child = subprocess.Popen(command, cwd=HERE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
            begun = time.monotonic()
            while not (home / "set.json.work").exists() and time.monotonic() - begun < 20:
                time.sleep(0.01)
            time.sleep(wait)
            child.kill()
            child.wait()
            for key, data in files(home).items():
                if not key.endswith((".coming", ".work", "set.json")):
                    self.assertEqual(data, flat(self.want)[key], key)
            entries = make_set.collect([str(self.packs)], str(self.game))
            make_set.make(entries, str(out), quiet=True)
            made = files(home)
            made.pop("set.json")
            self.assertEqual(made, flat(self.want))
            self.assertEqual(self.run_tool("--check", home)[0], 0)

    def test_the_check_names_what_is_wrong(self):
        self.make()
        home = self.out / "BareMetal VI game set"
        (home / "audio.rpf.gpk").unlink()
        (home / "game+msvcp140.dll").write_bytes(b"short")
        code, said = self.run_tool("--check", home)
        self.assertEqual(code, 1)
        self.assertIn("audio.rpf.gpk: missing", said)
        self.assertIn("msvcp140.dll: not complete", said)
        self.assertIn("24 of 26 files are right", said)
        text = (home / "set.json").read_text(encoding="utf-8")
        (home / "set.json").write_text(text.replace('"bytes": 3000', '"bytes": 3001', 1), encoding="utf-8")
        self.assertIn("The list itself is damaged", self.run_tool("--check", home)[1])
        self.assertIn("There is no set", self.run_tool("--check", self.packs)[1])

    def test_questions_for_somebody_without_a_command_line(self):
        self.out.mkdir()
        answers = iter([str(self.at / "nowhere"), f'"{self.packs}"', "", str(self.game), "", f'"{self.out}"', ""])
        said = io.StringIO()
        with patch("builtins.input", lambda question: next(answers)), patch.object(sys, "argv", ["make_set.py"]), \
                patch.object(sys, "stdin", SimpleNamespace(isatty=lambda: True)), redirect_stdout(said):
            self.assertEqual(make_set.main(), 0)
        self.assertIn("There is no folder", said.getvalue())
        made = files(self.out / "BareMetal VI game set")
        made.pop("set.json")
        self.assertEqual(made, flat(self.want))
        self.assertEqual(list(answers), [], "every question was asked")

    def test_the_example_the_app_reads_is_written_like_this(self):
        """The same file is read by the app's own test (crates/baremetal-setup)."""
        text = EXAMPLE.read_text(encoding="utf-8")
        found = json.loads(text)
        self.assertEqual(make_set.list_text(found["files"], found["name"], found["made"]), text)


if __name__ == "__main__":
    unittest.main()
