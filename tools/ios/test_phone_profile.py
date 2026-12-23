"""Check how host-profile/phone_profile.py reads the jumps of ARM64 code: they decide which samples belong to one block."""

import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parent / "host-profile"))
import phone_profile


class Jumps(unittest.TestCase):
    def test_distances_are_counted_in_instructions(self):
        # Word, position, (where it goes, always). Positions count instructions, so "+0x348 bytes" is 210 further.
        for word, at, goes in (
            (0xB4001A40, 0, (210, False)),      # cbz x0, +0x348
            (0x54000040, 10, (12, False)),      # b.eq +8
            (0x54FFFFC1, 10, (8, False)),       # b.ne -8
            (0x37F80048, 10, (12, False)),      # tbnz w8, #31, +8
            (0x3607FFC8, 10, (8, False)),       # tbz w8, #0, -8
            (0x14000002, 10, (12, True)),       # b +8
            (0x17FFFFFF, 10, (9, True)),        # b -4
            (0xD65F03C0, 10, (None, True)),     # ret
            (0xD61F0100, 10, (None, True)),     # br x8
        ):
            self.assertEqual(phone_profile.target(word, at), goes, hex(word))

    def test_calls_and_other_instructions_do_not_end_a_block(self):
        for word in (0x94000002, 0xD63F0100, 0xD503201F, 0xF9400108):       # bl, blr, nop, ldr
            self.assertIsNone(phone_profile.target(word, 10), hex(word))


if __name__ == "__main__":
    unittest.main()
