"""Invented logs and a stand-in for the phone: nothing is contacted.

    python -m unittest discover -s tools/ios/usb
"""

import asyncio
import sys
import tempfile
import unittest
from contextlib import asynccontextmanager
from pathlib import Path
from unittest.mock import AsyncMock, Mock, patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
from capture import capture, options
from phone import BUNDLE, FLAG, Phone
from report import CaptureError, report


def session(stamp=1001):
    return f"=== baremetal-ios 0.1.0 (test, lift test) started, unix time {stamp} ===\n"


def interval(n=64, end=65):
    return (" INFO native draws so far frame=1 recorded=1\n"
            + " WARN frame time: wall=10.0 lock_held=8.0\n" * (n-1)
            + " WARN frame time: wall=1370.0 gpu_busy=27.0\n"
            + f" INFO native draws so far frame={end} recorded=10\n")


class Reports(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.log = Path(directory.name) / "baremetal.log"
        self.old = self.log.with_name("baremetal-previous.log")

    def write(self, text):
        self.log.write_text(text, encoding="utf-8")

    def test_latest_launch_and_count_per_time_including_hitches(self):
        self.write(session(91) + "INFO frame=9999\nFATAL old\n" + session()
                   + "LAST RUN: FATAL last time\nthermal: serious at frame 0\n"
                   + interval() + " WARN frame time: wall=5000.0\n")
        text = report(self.log, (1000, 1010))
        # The Windows CLI writes redirected output through the active code page.
        text.encode("cp1252")
        self.assertIn("Ignored 1 earlier", text)
        self.assertIn("32.00 fps", text)  # 64 reports / 2s, versus 100 fps from median
        self.assertIn("frames 1–64", text)
        self.assertIn("1 later timing rows excluded (5.000 s)", text)
        self.assertIn("2 exceeded the 30 fps budget", text)
        self.assertIn("Total wall 7.000 s", text)
        self.assertIn("Fatal or panic lines 0.", text)
        self.assertRegex(text, r"gpu_busy\s+1\s+27\.0")
        self.assertNotIn("9999", text)

    def test_change_sample_records_the_destination(self):
        self.write(session() + "thermal: nominal at frame 0\n" + interval()
                   + "thermal: fair -> serious at frame 64, low power mode off\n"
                   + "LAST RUN: thermal: serious -> fair at frame 64\n")
        self.assertIn("Thermal state changed from nominal to serious.", report(self.log, (1000,1010)))

    def test_sparse_or_malformed_has_no_rate(self):
        for data in [interval(n=2), interval().replace("wall=1370", "wall=oops"),
                     interval() + " WARN frame time: wall=20.0\n"*67, ""]:
            with self.subTest(rows=len(data)):
                self.write(session() + data)
                self.assertIn("Throughput unavailable", report(self.log))

    def test_stale_missing_mixed_and_truncated(self):
        self.old.write_text(session(90))
        with self.assertRaises(CaptureError):
            report(self.log, (1000, 1010))
        for data in ["", session(999), session(5000), session() + session(1002),
                     session() + "=== baremetal-ios broken"]:
            with self.subTest(data=data):
                self.write(data)
                with self.assertRaises(CaptureError):
                    report(self.log, (1000, 1010))
        self.old.write_text(session(1000))
        self.write(session(1001))
        with self.assertRaisesRegex(CaptureError, "rotated"):
            report(self.log, (1000, 1010))

    def test_offline_summary_selects_last_launch(self):
        self.write(session(90) + interval() + session() + "FATAL issue\n")
        text = report(self.log)
        self.assertIn("Fatal or panic lines 1", text)
        self.assertNotIn("32.00 fps", text)


class USBTests(unittest.IsolatedAsyncioTestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.out = Path(directory.name)
        self.phone = AsyncMock(spec=Phone)
        self.phone.clock.return_value = 1000
        self.phone.pid.side_effect = [0, 102]
        self.phone.launch.return_value = 102
        self.phone.pull.side_effect = self.fake_pull
        self.note = Mock()
        sleeper = patch("capture.asyncio.sleep", new=AsyncMock())
        sleeper.start()
        self.addCleanup(sleeper.stop)

    async def fake_pull(self, dest):
        (dest / "logs").mkdir()
        (dest / "logs" / "baremetal.log").write_text(session() + interval())
        (dest / "logs" / "baremetal-previous.log").write_text(session(99) + "FATAL old\n")

    async def run_once(self, **kwargs):
        await capture(self.phone, self.out, self.note, seconds=kwargs.pop("seconds", 0), **kwargs)

    async def test_running_app_left_alone(self):
        self.phone.pid.side_effect = [98]
        with self.assertRaisesRegex(CaptureError, "already running"):
            await self.run_once()
        self.phone.clock.assert_not_awaited()
        self.phone.launch.assert_not_awaited()
        self.phone.close_owned.assert_not_awaited()

    async def test_preexisting_flag_left_alone(self):
        docs = AsyncMock()
        docs.exists.side_effect = lambda path: path == FLAG

        @asynccontextmanager
        async def mocked():
            yield docs

        adapter = Phone("test")
        adapter.documents = mocked
        with self.assertRaisesRegex(CaptureError, "already there"):
            await adapter.set_flag(b"new", "/Documents/.usb-test-1")
        docs.set_file_contents.assert_not_awaited()
        docs.rename.assert_not_awaited()

    async def test_settings_travel_with_the_launch(self):
        await self.run_once(settings={"BAREMETAL_SMOOTH": "0"})
        self.phone.launch.assert_awaited_once_with({"BAREMETAL_SMOOTH": "0"})

    def test_a_wrong_setting_is_refused(self):
        self.assertEqual(options(["run", "--set", "BAREMETAL_KEPT_WORK=0"]).set, ["BAREMETAL_KEPT_WORK=0"])
        with self.assertRaises(SystemExit), patch("sys.stderr"):
            options(["run", "--set", "PATH=x"])

    async def test_launch_failure_still_cleans_own_marker(self):
        self.phone.launch.side_effect = OSError("sensitive")
        with self.assertRaisesRegex(CaptureError, "Launching failed") as err:
            await self.run_once()
        self.assertNotIn("sensitive", str(err.exception))
        self.assertEqual(self.phone.remove_owned.await_count, 2)
        self.phone.close_owned.assert_not_awaited()
        self.phone.pull.assert_not_awaited()

    async def test_flag_write_failure_stops_before_launch(self):
        self.phone.set_flag.side_effect = OSError()
        with self.assertRaisesRegex(CaptureError, "Creating autoboot"):
            await self.run_once()
        self.phone.launch.assert_not_awaited()
        self.assertEqual(self.phone.remove_owned.await_count, 2)

    async def test_close_only_verified_process(self):
        await self.run_once()
        self.phone.close_owned.assert_awaited_once_with(102)
        self.assertEqual(self.phone.remove_owned.await_count, 2)
        self.assertIn("32.00 fps", (self.out / "summary.txt").read_text(encoding="utf-8"))

    async def test_changed_or_exited_pid_captures_current_and_does_not_kill(self):
        self.phone.pid.side_effect = [0, 102, 201]
        with self.assertRaisesRegex(CaptureError, "replaced"):
            await self.run_once(seconds=5)
        self.phone.close_owned.assert_not_awaited()
        text = (self.out / "summary.txt").read_text(encoding="utf-8")
        self.assertIn("INCOMPLETE TEST", text)
        self.assertIn("32.00 fps", text)
        self.assertNotIn("FATAL old", text)

    async def test_unconfirmed_launch_does_not_kill(self):
        self.phone.pid.side_effect = [0, 210]
        with self.assertRaisesRegex(CaptureError, "confirm"):
            await self.run_once()
        self.phone.close_owned.assert_not_awaited()
        self.assertEqual(self.phone.remove_owned.await_count, 2)

    async def test_no_autoboot_keep_running(self):
        await self.run_once(no_autoboot=True, keep_running=True)
        self.phone.set_flag.assert_not_awaited()
        self.phone.remove_owned.assert_not_awaited()
        self.phone.close_owned.assert_not_awaited()

    async def test_failed_close_still_cleans_and_collects(self):
        self.phone.close_owned.side_effect = OSError()
        with self.assertRaisesRegex(CaptureError, "Closing"):
            await self.run_once()
        self.assertEqual(self.phone.remove_owned.await_count, 2)
        self.phone.pull.assert_awaited_once()

    async def test_pull_error_no_fabricated_summary(self):
        self.phone.pull.side_effect = OSError()
        with self.assertRaisesRegex(CaptureError, "transfer"):
            await self.run_once()
        self.assertFalse((self.out / "summary.txt").exists())

    async def test_interrupted_monitor_cleans(self):
        self.phone.pid.side_effect = [0, 102, asyncio.CancelledError]
        with self.assertRaises(asyncio.CancelledError):
            await self.run_once(seconds=1)
        self.phone.close_owned.assert_awaited_once_with(102)
        self.assertEqual(self.phone.remove_owned.await_count, 2)

    async def test_dvt_launch_can_never_kill_and_refuses_pid_replacement(self):
        control = AsyncMock()
        control.process_identifier_for_bundle_identifier.side_effect = [0, 210]
        control.launch.return_value = 102

        @asynccontextmanager
        async def mocked():
            yield control

        adapter = Phone("test")
        adapter.processes = mocked
        self.assertEqual(await adapter.launch(), 102)
        control.launch.assert_awaited_once_with(bundle_id=BUNDLE, kill_existing=False, environment={})
        with self.assertRaises(CaptureError):
            await adapter.close_owned(102)
        control.kill.assert_not_awaited()

    async def test_replaced_flag_never_removed(self):
        docs = AsyncMock()
        docs.exists.return_value = True
        docs.stat.return_value = {"st_ifmt": "S_IFREG", "st_size": 3}
        docs.get_file_contents.return_value = b"new"

        @asynccontextmanager
        async def mocked():
            yield docs

        adapter = Phone("test")
        adapter.documents = mocked
        with self.assertRaisesRegex(CaptureError, "changed"):
            await adapter.remove_owned(FLAG, b"old")
        docs.rm_single.assert_not_awaited()

    async def test_stuck_process_never_killed_twice(self):
        control = AsyncMock()
        control.process_identifier_for_bundle_identifier.return_value = 102

        @asynccontextmanager
        async def mocked():
            yield control

        adapter = Phone("test")
        adapter.processes = mocked
        with self.assertRaisesRegex(CaptureError, "did not close"):
            await adapter.close_owned(102)
        control.kill.assert_awaited_once_with(102)

    async def test_device_probe_error_is_not_a_death(self):
        self.phone.pid.side_effect = [0, 102, TimeoutError()]
        with self.assertRaisesRegex(CaptureError, "Monitoring test PID"):
            await self.run_once(seconds=1)
        self.phone.close_owned.assert_awaited_once_with(102)
        self.phone.pull.assert_awaited_once()

    async def test_missing_current_log_never_yields_a_stale_result(self):
        async def only_previous(dest):
            (dest / "logs").mkdir()
            (dest / "logs" / "baremetal-previous.log").write_text(session() + interval())
        self.phone.pull.side_effect = only_previous
        with self.assertRaisesRegex(CaptureError, "Missing current log"):
            await self.run_once()
        self.assertFalse((self.out / "summary.txt").exists())


if __name__ == "__main__":
    unittest.main()
