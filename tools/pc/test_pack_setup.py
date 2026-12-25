"""Looks at made-up programs of a few hundred bytes: what may go to another PC and what may not."""

import struct
import tempfile
import unittest
from pathlib import Path

import pack_setup


def program(imports=("KERNEL32.dll",), subsystem=2, resources=True, inside=b""):
    """A 64-bit Windows program with one section, loaded at 0x1000 and stored at 0x400."""
    names, table = b"", b""
    at = 0x1000 + 20 * (len(imports) + 1)
    for name in imports:
        table += struct.pack("<IIIII", 0, 0, 0, at + len(names), 0)
        names += name.encode() + b"\0"
    body = table + bytes(20) + names + inside
    tables = [(0, 0)] * 16
    tables[1] = (0x1000, len(table) + 20)
    tables[2] = (0x9000, 100) if resources else (0, 0)
    optional = struct.pack("<H", 0x20B).ljust(68, b"\0") + struct.pack("<H", subsystem)
    optional = optional.ljust(108, b"\0") + struct.pack("<I", 16) + b"".join(struct.pack("<II", *t) for t in tables)
    head = b"MZ".ljust(0x3C, b"\0") + struct.pack("<I", 0x40)
    head += b"PE\0\0" + struct.pack("<HHIIIHH", 0x8664, 1, 0, 0, 0, len(optional), 0x22) + optional
    head += b".rdata\0\0" + struct.pack("<IIII", len(body), 0x1000, len(body), 0x400) + bytes(16)
    return head.ljust(0x400, b"\0") + body


class Looks(unittest.TestCase):
    def test_a_program_that_needs_nothing_may_go(self):
        self.assertEqual(pack_setup.problems(program(["KERNEL32.dll", "ws2_32.dll"]), [Path("C:/Users/somebody")]), [])

    def test_a_runtime_that_has_to_be_installed_is_named(self):
        for name in ["VCRUNTIME140.dll", "api-ms-win-crt-heap-l1-1-0.dll", "MSVCP140.dll"]:
            said = pack_setup.problems(program(["KERNEL32.dll", name]))
            self.assertEqual(len(said), 1, said)
            self.assertIn(name, said[0])

    def test_a_console_window_and_a_missing_icon_are_named(self):
        self.assertIn("console", pack_setup.problems(program(subsystem=3))[0])
        self.assertIn("icon", pack_setup.problems(program(resources=False))[0])

    def test_the_made_up_iphone_stays_at_home(self):
        self.assertIn("made-up", pack_setup.problems(program(inside=b"\0Made-up iPhone\0"))[0])

    def test_the_names_of_the_made_up_iphone_are_those_in_the_sources(self):
        crates = pack_setup.ROOT / "crates" / "baremetal-cable" / "src" / "made_up" / "mod.rs"
        text = crates.read_bytes() + (pack_setup.CRATE / "src" / "main.rs").read_bytes()
        for name in pack_setup.MADE_UP:
            self.assertIn(b'"' + name + b'"', text)

    def test_an_icon_has_every_size_as_a_plain_image(self):
        try:
            from PIL import Image
        except ImportError:
            self.skipTest("no Pillow")
        with tempfile.TemporaryDirectory() as folder:
            folder = Path(folder)
            Image.new("RGB", (512, 512), (255, 122, 77)).save(folder / "one.png")
            ico = pack_setup.icon(folder / "one.png", folder).read_bytes()
            count = struct.unpack_from("<H", ico, 4)[0]
            entries = [struct.unpack_from("<BBBBHHII", ico, 6 + 16 * i) for i in range(count)]
            self.assertEqual(sorted(e[0] or 256 for e in entries), sorted(pack_setup.SIZES))
            for e in entries:
                self.assertEqual(ico[e[7] : e[7] + 4], struct.pack("<I", 40))
            with Image.open(folder / "setup.png") as png:
                self.assertEqual(png.size, (256, 256))

    def test_the_folders_of_the_builder_do_not_travel(self):
        private = [Path("C:/Users/Somebody")]
        for text in ["C:\\Users\\Somebody\\.cargo\\x.rs", "c:/users/somebody/x"]:
            for code in ["utf-8", "utf-16-le"]:
                self.assertEqual(len(pack_setup.problems(program(inside=text.encode(code)), private)), 1, (text, code))

    def test_something_else_is_no_program(self):
        for data in [b"", b"MZ", b"PK\x03\x04" + bytes(200), program()[:0x40] + bytes(400)]:
            with self.assertRaises((ValueError, struct.error)):
                pack_setup.problems(data)

    def test_the_pictures_are_the_ones_the_program_asks_for(self):
        page = (pack_setup.CRATE / "web" / "setup.js").read_text(encoding="utf-8")
        names = pack_setup.wanted()
        self.assertEqual(len(names), 8)
        for name in {n.rsplit("-", 1)[0] for n in names}:
            self.assertIn(name, page)
            self.assertIn(f"{name}-person.webp", names)


if __name__ == "__main__":
    unittest.main()
