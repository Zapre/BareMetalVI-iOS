"""Record what the phone's processor and graphics cores really do while the app runs, over USB.

    python trace.py --out <new folder> [--samples 8] [--both 5] [--sys 3] [--gpu 6]

Open the game first. Nothing is started, closed, installed or changed on the phone. The recording holds thread names,
memory addresses and call stacks, no contents of memory; it stays on this PC. `trace_read.py` reads it.

  samples   every running thread, a thousand times a second, with its call stack and its core
  both      the same beside the scheduler's events and the performance controller's (clock steps, power limit)
  sys       page faults, system calls and Mach traps
  gpu       how busy the graphics chip was
"""
import argparse, asyncio, json, logging, time
from pathlib import Path

from phone import BUNDLE, Phone

SCHED = 0x01400000      # DBG_MACH / DBG_MACH_SCHED: switches, wakeups, idle
PERF = 0x25FF0000       # kperf: the samples themselves
CLPC = 0x32FF0000       # the performance controller: cluster speed steps, core recommendations, power limits
GROUP = 0x01A60000      # which thread group each thread belongs to
INTR = 0x01050000       # interrupts, to tell a wake by a thread from one by the hardware
KERNEL = {0x01300000, 0x040C0000, 0x010C0000}  # page faults, system calls, Mach traps


async def one(service, out, name, seconds, filters, interval, actions=None):
    """One recording of `seconds`: <name>.kdbuf (chunks, each after its length), <name>.json and the thread lists."""
    from pymobiledevice3.services.dvt.instruments.core_profile_session_tap import CoreProfileSessionTap, STACKSHOT_HEADER
    cfg = await CoreProfileSessionTap.get_time_config(service)
    tap = CoreProfileSessionTap(service, cfg, filters, sample_callstacks=False, sample_interval=interval)
    if actions is not None:
        tap._config['tc'][0]['ta'] = actions
    chunks = shots = size = 0
    async with tap:
        with (out / f'{name}.kdbuf').open('xb') as f:
            end = time.monotonic() + seconds
            while (left := end - time.monotonic()) > 0:
                try:
                    data = await asyncio.wait_for(tap._next_message(), left)
                except asyncio.TimeoutError:
                    break
                if data.startswith(STACKSHOT_HEADER):
                    (out / f'{name}.stackshot{shots}').write_bytes(data)
                    shots += 1
                elif data.startswith(b'bplist'):
                    tap._raise_if_tap_start_failed(data)
                else:
                    f.write(len(data).to_bytes(4, 'little') + data)
                    chunks += 1
                    size += len(data)
    (out / f'{name}.json').write_text(json.dumps({
        'name': name, 'seconds': seconds, 'interval_ns': interval, 'filters': [hex(f) for f in filters],
        'numer': cfg['numer'], 'denom': cfg['denom'], 'mach': cfg['mach_absolute_time'],
        'usecs': cfg['usecs_since_epoch'], 'chunks': chunks, 'bytes': size, 'stackshots': shots}, indent=1))
    print(f'{name}: {size / 1e6:.2f} MB in {chunks} chunks, {shots} thread list(s)', flush=True)


async def gpu(service, out, seconds):
    from pymobiledevice3.services.dvt.instruments.graphics import Graphics
    rows = []
    async with Graphics(service) as g:
        end = time.monotonic() + seconds
        async for row in g:
            rows.append({k: v for k, v in row.items() if isinstance(v, (int, float))})
            if time.monotonic() > end:
                break
    (out / 'gpu.json').write_text(json.dumps(rows, indent=1))
    print('graphics chip busy, %:', [r['Device Utilization %'] for r in rows if 'Device Utilization %' in r][:12])


async def record(a):
    from pymobiledevice3.services.dvt.instruments.device_info import DeviceInfo
    from pymobiledevice3.services.dvt.instruments.process_control import ProcessControl
    a.out.mkdir(parents=True, exist_ok=False)
    phone = await Phone.connect()
    before = await phone.power()
    async with phone.dvt() as service:
        async with ProcessControl(service) as pc:
            pid = await pc.process_identifier_for_bundle_identifier(BUNDLE)
        print('process of the app:', pid or 'the app is not open')
        async with DeviceInfo(service) as d:
            (a.out / 'codes.json').write_text(json.dumps({hex(k): v for k, v in (await d.trace_codes()).items()}))
        for name, seconds, filters, interval, actions in (
                ('samples', a.samples, {PERF}, 1_000_000, [[1, 1, 1]]),
                ('both', a.both, {SCHED, PERF, CLPC, GROUP, INTR}, 1_000_000, [[1, 1, 1]]),
                ('sys', a.sys, KERNEL, None, None)):
            if seconds:
                await one(service, a.out, name, seconds, filters, interval, actions)
                await asyncio.sleep(1)
        if a.gpu:
            await gpu(service, a.out, a.gpu)
    run = {'pid': pid, 'before': before, 'after': await phone.power()}
    (a.out / 'run.json').write_text(json.dumps(run, indent=1))


if __name__ == '__main__':
    logging.disable(logging.CRITICAL)       # the device library's messages can name the phone
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--out', type=Path, required=True)
    p.add_argument('--samples', type=float, default=8)
    p.add_argument('--both', type=float, default=5)
    p.add_argument('--sys', type=float, default=3)
    p.add_argument('--gpu', type=float, default=6)
    asyncio.run(record(p.parse_args()))
