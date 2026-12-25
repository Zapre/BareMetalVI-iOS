"""The iPhone behind the USB cable: the app's documents folder, its process and the phone's state.

Every operation is pinned to one phone, and nothing here changes a file, starts or closes an app unless a caller asks.
It needs Python's `pymobiledevice3` (its service for developer tools works without administrator rights), a phone that
trusts this PC and, for everything but files, the phone's developer mode.

The app is found by its bundle identifier. A signing service often gives an app a new one: set PHONE_BUNDLE then.
"""
import asyncio, os, time
from contextlib import asynccontextmanager

from report import CaptureError

BUNDLE = os.environ.get('PHONE_BUNDLE', 'org.baremetalvi.app')
FLAG = '/Documents/autoboot'
LOG = '/Documents/logs/baremetal.log'
KEYS = '/Documents/logs/keys.txt'


async def checked(operation, task, seconds=30):
    """The result of `task`. Errors of the device library can hold identifiers: only their class is passed on."""
    try:
        return await asyncio.wait_for(task, seconds)
    except CaptureError:
        raise
    except Exception as e:
        raise CaptureError(f'{operation} failed ({type(e).__name__}).') from None


class Phone:
    def __init__(self, serial):
        self.serial = serial

    @classmethod
    async def connect(cls):
        from pymobiledevice3.usbmux import list_devices
        devices = [d for d in await list_devices() if d.is_usb]
        if len(devices) != 1:
            raise CaptureError('Expected exactly one trusted device on USB.')
        return cls(devices[0].serial)

    # -- the ways in
    @asynccontextmanager
    async def lockdown(self):
        from pymobiledevice3.lockdown import create_using_usbmux
        async with await create_using_usbmux(serial=self.serial, connection_type='USB', autopair=False) as ld:
            yield ld

    @asynccontextmanager
    async def documents(self):
        from pymobiledevice3.services.house_arrest import HouseArrestService
        async with self.lockdown() as ld:
            async with await HouseArrestService.create(ld, BUNDLE, documents_only=True) as docs:
                yield docs

    @asynccontextmanager
    async def dvt(self):
        from pymobiledevice3.remote.userspace_tunnel import UserspaceRsdTunnel
        from pymobiledevice3.services.dvt.instruments.dvt_provider import DvtProvider
        async with UserspaceRsdTunnel(serial=self.serial, autopair=False, remotepairing_fallback=False) as rsd:
            async with DvtProvider(rsd) as service:
                yield service

    @asynccontextmanager
    async def processes(self):
        from pymobiledevice3.services.dvt.instruments.process_control import ProcessControl
        async with self.dvt() as service, ProcessControl(service) as control:
            yield control

    # -- what it says
    async def locked(self):
        async with self.lockdown() as ld:
            return bool(await ld.get_value(key='PasswordProtected'))

    async def clock(self):
        """The phone's own time, seconds since 1970."""
        async with self.lockdown() as ld:
            return int(await ld.get_value(key='TimeIntervalSince1970'))

    async def app(self):
        """What the phone knows about the installed app: build number, rights and so on."""
        from pymobiledevice3.services.installation_proxy import InstallationProxyService
        async with self.lockdown() as ld, InstallationProxyService(ld) as inst:
            return (await inst.get_apps(bundle_identifiers=[BUNDLE]))[BUNDLE]

    async def power(self):
        """Battery, temperature and the power the phone draws."""
        from pymobiledevice3.services.diagnostics import DiagnosticsService
        async with self.lockdown() as ld:
            locked = await ld.get_value(key='PasswordProtected')
            async with DiagnosticsService(ld) as d:
                r = await d.ioregistry(ioclass='IOPMPowerSource') or {}
        t = r.get('PowerTelemetryData', {})
        return {
            'locked': locked, 'charging': r.get('IsCharging'), 'percent': r.get('CurrentCapacity'),
            'amps': r.get('InstantAmperage'), 'volts': r.get('Voltage'),
            'temperature': r.get('Temperature') or (r.get('BatteryData') or {}).get('Temperature'),
            **{k: t[k] for k in ('SystemLoad', 'SystemPowerIn', 'BatteryPower') if k in t}, 'time': time.time()}

    async def log(self, last=600_000):
        """The end of the app's log."""
        async with self.documents() as docs:
            size = (await docs.stat(LOG))['st_size']
            fd = await docs.fopen(LOG, 'r')
            try:
                await docs.fseek(fd, max(0, size - last))
                return await docs.fread(fd, min(last, size))
            finally:
                await docs.fclose(fd)

    async def pull(self, dest):
        async with self.documents() as docs:
            if (dest / 'logs').exists():
                raise CaptureError('Refusing to mix captures in an existing logs folder.')
            await docs.pull('/Documents/logs', str(dest), progress_bar=False)
            if not (dest / 'logs' / 'baremetal.log').is_file():
                raise CaptureError('Pull returned without a current log.')

    async def shot(self, path):
        from pymobiledevice3.services.dvt.instruments.screenshot import Screenshot
        async with self.dvt() as service, Screenshot(service) as screen:
            data = await screen.get_screenshot()
        if not data.startswith(b'\x89PNG\r\n\x1a\n'):
            raise CaptureError('Screenshot was empty or invalid.')
        with path.open('xb') as file:
            file.write(data)

    # -- the app's process
    async def pid(self):
        async with self.processes() as pc:
            value = await pc.process_identifier_for_bundle_identifier(BUNDLE)
        if not isinstance(value, int) or isinstance(value, bool) or value < 0:
            raise CaptureError('PID query returned an invalid response.')
        return value

    async def launch(self, environment=None):
        """Starts the app, with settings (`BAREMETAL_*`) that hold for this run only. A running app is left alone."""
        async with self.processes() as pc:
            if await pc.process_identifier_for_bundle_identifier(BUNDLE) != 0:
                raise CaptureError('An app instance appeared before launch. Left it alone.')
            pid = await pc.launch(bundle_id=BUNDLE, kill_existing=False, environment=environment or {})
        if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 0:
            raise CaptureError('Launch returned no valid process ID.')
        return pid

    async def close_owned(self, pid):
        """Closes the app if it is still the process that `launch` started."""
        async with self.processes() as pc:
            if not pid or await pc.process_identifier_for_bundle_identifier(BUNDLE) != pid:
                raise CaptureError('The test PID changed or exited. No close requested.')
            await pc.kill(pid)
            for _ in range(10):
                await asyncio.sleep(0.5)
                active = await pc.process_identifier_for_bundle_identifier(BUNDLE)
                if active == 0:
                    return
                if active != pid:
                    raise CaptureError('The test PID changed while closing.')
        raise CaptureError('The test app did not close. No second kill attempted.')

    # -- the only files these tools make on the phone
    async def set_flag(self, marker, temp):
        """The app's `autoboot` file: with it the app goes from its first page straight into the game. Only if there is
        none, and by rename, so that a half written file never counts."""
        async with self.documents() as docs:
            if await docs.exists(FLAG) or await docs.exists(temp):
                raise CaptureError('An autoboot file is already there. Left it alone.')
            await docs.set_file_contents(temp, marker)
            if await docs.exists(FLAG):
                raise CaptureError('An autoboot file appeared. Left it alone.')
            await docs.rename(temp, FLAG)
            if await docs.get_file_contents(FLAG) != marker:
                raise CaptureError('The new autoboot file failed its check.')

    async def remove_owned(self, path, marker):
        async with self.documents() as docs:
            if not await docs.exists(path):
                return
            status = await docs.stat(path)
            if (status['st_ifmt'] != 'S_IFREG' or status['st_size'] != len(marker)
                    or await docs.get_file_contents(path) != marker):
                raise CaptureError('The autoboot file changed. Refusing to remove it.')
            if not await docs.rm_single(path) or await docs.exists(path):
                raise CaptureError('Could not verify that the temporary file was removed.')

    async def press(self, key):
        """One key press, the way the app's own on-screen keys send theirs: a line at the end of its key file."""
        async with self.documents() as docs:
            fd = await docs.fopen(KEYS, 'a')
            try:
                await docs.fwrite(fd, key.encode() + b'\n')
            finally:
                await docs.fclose(fd)
