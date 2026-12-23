"""Exercise the IPA builder's link and profile selection without Cargo, a real key or a phone."""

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


class HostProfile(unittest.TestCase):
    def setUp(self):
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.dir = Path(tmp.name)

    def use(self, name):
        env = {}
        (self.dir / name).write_bytes(b"counts")
        with patch.object(build_ipa, "run") as run:
            flag = build_ipa.use_profile(env, self.dir / name, self.dir / "work")
        return env, flag, run.call_count

    def test_counts_of_the_phone_go_to_every_crate(self):
        path = (self.dir / "host.profdata").as_posix()
        self.assertEqual(self.use("host.profdata"), ({}, f"-Cprofile-use={path}", 0))

    def test_counts_made_on_a_pc_go_to_the_crates_they_know(self):
        (self.dir / "host.crates").write_text("baremetal_gpu\nzlib_rs\n")
        env, flag, compiled = self.use("host.profdata")
        self.assertEqual(env["HOST_PROFILE_CRATES"], "baremetal_gpu,zlib_rs")
        self.assertEqual(env["HOST_PROFILE"], (self.dir / "host.profdata").as_posix())
        self.assertIn("RUSTC_WRAPPER", env)
        self.assertEqual(compiled, 1)
        self.assertRegex(flag, "^--cfg=host_profile_[0-9a-f]{12}$")
        (self.dir / "host.crates").write_text("baremetal_gpu\n")
        self.assertNotEqual(self.use("host.profdata")[1], flag)     # another list has to build again

    def test_a_sample_profile_names_no_crates(self):
        env, flag, _ = self.use("phone.prof")
        self.assertNotIn("HOST_PROFILE_CRATES", env)
        self.assertRegex(flag, "^--cfg=host_profile_[0-9a-f]{12}$")


class InfoPlist(unittest.TestCase):
    def test_the_app_asks_for_game_mode(self):
        plist = plistlib.loads(plistlib.dumps(build_ipa.info_plist("test"), fmt=plistlib.FMT_BINARY))
        self.assertIs(plist["LSSupportsGameMode"], True)
        self.assertEqual(plist["LSApplicationCategoryType"], "public.app-category.games")


if __name__ == "__main__":
    unittest.main()
