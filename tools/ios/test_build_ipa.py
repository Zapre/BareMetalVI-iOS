"""Exercise the IPA builder's link selection without Cargo, a real key or a phone."""

import plistlib
import tempfile
import unittest
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch

import build_ipa


class LinkSettings(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.args = SimpleNamespace(offline=False, link_key=Path(tmp.name) / "test.key",
                                    server="example.invalid", server_fallback="192.0.2.1")
        self.env = {
            "BAREMETAL_IOS_LOCAL_ONLY": "1",
            "BAREMETAL_IOS_TRANSFER_KEY": "cc" * 32,
            "BAREMETAL_IOS_SERVER": "stale.invalid",
            "BAREMETAL_IOS_SERVER_FALLBACK": "192.0.2.2",
            "BAREMETAL_IOS_BUILD": "test",
        }

    def test_offline_never_reads_a_key_or_discovers_an_address(self):
        self.args.offline = True
        self.args.server_fallback = None
        self.args.link_key.write_text("invalid")
        with patch.object(Path, "is_file", side_effect=AssertionError("key probed")), \
                patch.object(build_ipa.subprocess, "run", side_effect=AssertionError("server probed")):
            build_ipa.configure_link(self.env, self.args)
        self.assertEqual(self.env, {"BAREMETAL_IOS_LOCAL_ONLY": "1", "BAREMETAL_IOS_BUILD": "test"})

    def test_missing_key_does_not_inherit_a_link(self):
        build_ipa.configure_link(self.env, self.args)
        self.assertEqual(self.env, {"BAREMETAL_IOS_BUILD": "test"})

    def test_explicit_link_replaces_all_inherited_settings(self):
        self.args.link_key.write_text("ab" * 32 + "\n")
        build_ipa.configure_link(self.env, self.args)
        self.assertEqual(self.env, {
            "BAREMETAL_IOS_BUILD": "test",
            "BAREMETAL_IOS_TRANSFER_KEY": "ab" * 32,
            "BAREMETAL_IOS_SERVER": "example.invalid",
            "BAREMETAL_IOS_SERVER_FALLBACK": "192.0.2.1",
        })

    def test_bad_key_stops_before_build(self):
        self.args.link_key.write_text("zz" * 32)
        with self.assertRaisesRegex(SystemExit, "64 hex digits"):
            build_ipa.configure_link(self.env, self.args)
        self.assertEqual(self.env, {"BAREMETAL_IOS_BUILD": "test"})


class InfoPlist(unittest.TestCase):
    def test_the_app_asks_for_game_mode(self):
        plist = plistlib.loads(plistlib.dumps(build_ipa.info_plist("test"), fmt=plistlib.FMT_BINARY))
        self.assertIs(plist["LSSupportsGameMode"], True)
        self.assertEqual(plist["LSApplicationCategoryType"], "public.app-category.games")


if __name__ == "__main__":
    unittest.main()
