#!/usr/bin/env python3
"""Proofs over parts of the archives that are too large for a whole try-out: made again and compared byte for byte with what
the workshop's PC still has. It is not in the folder; it works with the tools there (REBUILD_TOOLS names others). Run it with their Python:

  prove.py sound --files 60 --threads 1                sounds of audio.rpf and story000.rpf, spread over all sizes
  prove.py part --at 20000 --mb 100 --threads 1         parts of levels.rpf, or --archive: round 1 of the beginning, round 2 at MB 20000
  prove.py order                                        the whole map in the order of the phone, its SHA-256

--port D:/port has the originals of the first round (phonepack, gta6-port/derive), --set the finished set (whole-set; whole-set-sharp for pictures)."""
import argparse
import hashlib
import json
import lzma
import multiprocessing as mp
import os
import random
import struct
import subprocess
import sys
import time

HERE = os.environ.get('REBUILD_TOOLS') or 'H:/BareMetal VI rebuild/tools'
ENV = {k: v for k, v in os.environ.items() if not k.upper().startswith('PYTHON')}
ENV.update(PYTHONNOUSERSITE='1', PYTHONDONTWRITEBYTECODE='1', LIBOPUS=os.path.join(HERE, 'bin', 'opus.dll'), LIBDEFLATE=os.path.join(HERE, 'bin', 'libdeflate.dll'))
HEAD, ROW, BLOCK = struct.Struct('<4sIQIIQQQ'), struct.Struct('<QIIQIBBBx'), struct.Struct('<QII')


def run(libs, script, *args):
    t = time.time()
    r = subprocess.run([sys.executable, '-B', os.path.join(HERE, *script.split('/')), *map(str, args)], env=dict(ENV, PYTHONPATH=os.path.join(HERE, libs)), capture_output=True, text=True)
    print((r.stdout + r.stderr).strip().splitlines()[-1][:300], flush=True)
    if r.returncode:
        raise SystemExit(r.stdout[-2000:] + r.stderr[-2000:])
    return time.time() - t


def sound(a):
    out = {}
    for archive, folder in (('audio.rpf', 'audio_out_k12'), ('pack/story000/story000.rpf', 'audio_out_story000')):
        kept = f'{a.port}/gta6-port/derive/{folder}'
        rows = [json.loads(l) for l in open(f'{kept}/manifest.jsonl', encoding='utf-8')]
        log = [n for n, r in enumerate(rows) if r.get('file') and r['size'] < 80 << 20]
        # audio.rpf: the last 1,024 lines are the second run, with the voices
        groups = [('voices', [n for n in log if n >= len(rows) - 1024], 6), ('others', [n for n in log if n < len(rows) - 1024], 0)] if archive == 'audio.rpf' else [('all', log, 6)]
        for name, group, voices in groups:
            group.sort(key=lambda n: rows[n]['size'])
            pick = [rows[group[int(i * (len(group) - 1) / max(1, a.files - 1))]] for i in range(a.files)]
            work = f'{a.work}/{folder}-{name}'
            os.makedirs(work, exist_ok=True)
            for f in os.scandir(work):
                os.remove(f.path)
            index = {json.loads(l)['off']: l for l in open(f'{HERE}/lists/' + ('awc_index.jsonl' if archive == 'audio.rpf' else 'awc_index_story000.jsonl'), encoding='utf-8')}
            part = f'{a.work}/index.jsonl'
            open(part, 'w', encoding='utf-8').write(''.join(index[r['offset']] for r in pick))
            took = run('libs1', 'stage1/awc_reencode.py', 'batch', part, f'{a.game}/{archive}', work, '--sfx-kbps', 12, '--music-kbps', 12, '--min-kbps', 16,
                       *(('--dialogue-kbps', voices) if voices else ()), '--workers', a.threads)
            same = sum(open(f'{work}/{r["file"]}', 'rb').read() == open(f'{kept}/{r["file"]}', 'rb').read() for r in pick if os.path.exists(f'{work}/{r["file"]}'))
            n = len({r['offset'] for r in pick})
            print(f'{archive}, {name}: {same} of {len(pick)} ({n} different files, {sum(r["size"] for r in pick) / 1e6:.0f} MB) are the same bytes; {took:.0f} s with {a.threads} threads, then {sum(r["cpu_s"] for r in pick):.0f} s of one core', flush=True)


class Pack:
    """Rows of a pack and what they hold."""

    def __init__(self, path):
        self.f = open(path, 'rb')
        _, _, self.size, n, b, rows, blocks, _ = HEAD.unpack(self.f.read(48))
        self.f.seek(rows)
        self.rows = list(ROW.iter_unpack(self.f.read(32 * n)))
        self.f.seek(blocks)
        self.blocks = list(BLOCK.iter_unpack(self.f.read(16 * b)))

    def held(self, r):
        """(what the row says without places, the stored bytes, its block)"""
        off, osz, dsz, at, ln, codec, flags, shift = r
        if codec == 3:
            place, length, size = self.blocks[at]
            self.f.seek(place)
            return (off, osz, dsz, ln, codec, flags, shift), (hashlib.sha256(self.f.read(length)).digest(), size)
        self.f.seek(at)
        return (off, osz, dsz, ln, codec, flags, shift), self.f.read(ln) if codec in (0, 1, 4, 5) else b''


def compare(new, old, lo, hi, what):
    """Do all rows of `new` in [lo, hi) hold what those of `old` hold?"""
    a = {r[0]: r for r in new.rows if r[5] != 6 and lo <= r[0] < hi}
    b = {r[0]: r for r in old.rows if lo <= r[0] < hi}
    other = [o for o in b if o not in a or not alike(new, a[o], old, b[o])] + [o for o in a if o not in b]
    held = sum(r[1] for r in b.values())
    print(f'{what}: {len(b) - len(other)} of {len(b)} entries ({held / 1e6:.0f} MB of the original) hold the same bytes' + (f'; other ones at {other[:5]}' if other else ''), flush=True)
    return not other


def alike(p, r, q, s):
    x, y = p.held(r), q.held(s)
    if x == y:
        return True
    # zstd with a dictionary: bytes 4 to 7 name the dictionary's block, whose number depends on what lies before
    if x[0] == y[0] and isinstance(x[1], bytes) and x[1][:4] == y[1][:4] == b'GPKD' and x[1][8:] == y[1][8:]:
        n, m = struct.unpack('<I', x[1][4:8])[0], struct.unpack('<I', y[1][4:8])[0]
        if n < len(p.blocks) and m < len(q.blocks):
            (a, l, _), (b, k, _) = p.blocks[n], q.blocks[m]
            p.f.seek(a), q.f.seek(b)
            return p.f.read(l) == q.f.read(k)
    return False


def the_part(a):
    if a.archive.endswith('.ttpf'):
        return pictures(a)
    tool = 'stage1/phonepack2_map.py' if a.archive == 'levels.rpf' else 'stage1/phonepack2.py'
    original, small, one, two, pack = f'{a.game}/{a.archive}', f'{a.port}/phonepack/{a.archive}.gpk', f'{a.work}/one.gpk', f'{a.work}/two.gpk', f'{a.work}/pack.gpk'
    for f in (one, two, pack):
        for e in ('', '.done', '.part', '.journal', '.rows', '.part.journal'):
            if os.path.exists(f + e):
                os.remove(f + e)
    t1 = run('libs1', tool, 'rpf', original, one, '--jobs', a.threads, '--limit-mb', a.mb)
    first = Pack(one)
    end = max(r[0] + r[1] for r in first.rows if r[5] != 6)
    before = compare_first(first, Pack(small), end)
    lo, mb = slices(a, small)
    t2 = run('libs2', 'stage2/repack.py', small, original, pack, '--name', a.archive, '--jobs', a.threads, '--from', lo, '--mb', mb, *lists(('hot', 'plain', 'never')), '--films', f'{HERE}/lists/films791.txt')
    new = Pack(pack)
    here = [r for r in new.rows if r[5] != 6]
    lo, hi = here[0][0], here[-1][0] + here[-1][1]
    after = compare(new, Pack(f'{a.set}/{a.archive}.gpk'), lo, hi, a.archive + ', round 2')
    print(f'round 1: {end / 1e6 / t1 / a.threads:.2f} MB/s for each thread, round 2: {(hi - lo) / 1e6 / t2 / a.threads:.2f}; ' + ('the same' if before and after else 'NOT the same'))


def slices(a, small):
    """Round 2 works in slices of 32 MiB; a part begins and ends where slices of the whole run do. (its beginning, its size in MB)"""
    begin, cuts = 0, []
    for r in Pack(small).rows:
        if not cuts or r[0] - begin >= 32 << 20:
            begin = r[0]
            cuts.append(begin)
    lo = next(n for n, c in enumerate(cuts) if c >= a.at * 1000000)
    hi = max(lo + 1, next(n for n, c in enumerate(cuts) if c >= cuts[lo] + a.mb * 1000000 - (32 << 20)))
    return cuts[lo], (cuts[hi] - cuts[lo]) / 1e6


def pictures(a):
    """Round 2 of a part of a picture archive, with the arguments that rebuild.py uses."""
    sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
    import rebuild
    rebuild.HERE = HERE
    small, pack = f'{a.port}/phonepack/{a.archive}.gpk', f'{a.work}/pack.gpk'
    with open(f'{HERE}/recipe.json', encoding='utf-8') as f:
        row = next(x for x in json.load(f)['archives'] if x['name'] == a.archive)
    for e in ('', '.done', '.part', '.journal', '.rows'):
        if os.path.exists(pack + e):
            os.remove(pack + e)
    lo, mb = slices(a, small)
    work, took = object.__new__(rebuild.Rebuild), []
    work.game, work.threads = a.game, a.threads
    work.tool = lambda args, libs, *_: took.append(run(libs, os.path.relpath(args[1], HERE).replace(os.sep, '/'), *args[2:], '--from', lo, '--mb', mb))
    work.second(row, a.work, small, '')
    new = Pack(pack)
    here = [r for r in new.rows if r[5] != 6]
    same = compare(new, Pack(f'{a.set}/{a.archive}.gpk'), here[0][0], here[-1][0] + here[-1][1], a.archive + ', round 2')
    print(f'{mb / took[0] / a.threads:.2f} MB/s for each thread; ' + ('the same' if same else 'NOT the same'))


def compare_first(new, old, end):
    """Round 1 of the kept pack had its second pass (plain stretches packed), so only the packed streams are compared."""
    a = {r[0]: r for r in new.rows if r[5] in (1, 3) and r[0] + r[1] <= end - (4 << 20)}
    b = {r[0]: r for r in old.rows if r[0] in a}
    same = 0
    for o in a:
        if o not in b:
            continue
        x, y = new.held(a[o]), old.held(b[o])
        # The last block ends where the part ends: what it holds has to be the beginning of the whole one.
        same += x == y or a[o][5] == b[o][5] == 3 and x[0] == y[0] and unpacked(old, b[o]).startswith(unpacked(new, a[o]))
    print(f'round 1: {same} of {len(a)} packed streams are the same bytes')
    return same == len(a)


def unpacked(pack, r, seen={}):
    key = pack, r[3]
    if key not in seen:
        place, length, _ = pack.blocks[r[3]]
        pack.f.seek(place)
        seen.clear() if len(seen) > 8 else None
        seen[key] = lzma.decompress(pack.f.read(length))
    return seen[key]


def lists(names):
    return [x for n in names for x in ('--' + n, f'{HERE}/lists/{n}.txt')]


def order(a):
    """The map in the order of the phone, out of the finished one: only its SHA-256 is computed, nothing is written."""
    with open(f'{HERE}/map-order.json', encoding='utf-8') as f:
        known = json.load(f)
    with open(f'{HERE}/map-head.bin', 'rb') as f:
        h = hashlib.sha256(f.read())
    with open(f'{HERE}/map-runs.bin', 'rb') as f:
        runs = list(struct.iter_unpack('<QQ', f.read()))
    with open(f'{a.set}/levels.rpf.gpk', 'rb', buffering=0) as f:
        for place, length in runs:
            f.seek(place)
            while length:
                piece = f.read(min(length, 8 << 20))
                if not piece:
                    raise SystemExit('the map is cut short')
                h.update(piece)
                length -= len(piece)
    print(f'{len(runs)} stretches: ' + ('the same' if h.hexdigest() == known['sha256'] else 'NOT the same'))


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('what', choices=('sound', 'part', 'order'))
    p.add_argument('--game', default=os.path.join(os.path.expanduser('~'), 'Downloads', 'Grand Theft Auto VI', 'GTA-VI').replace('\\', '/'))
    p.add_argument('--port', default='D:/port')
    p.add_argument('--set', default='C:/port/whole-set')
    p.add_argument('--work', default='H:/BareMetal VI rebuild/try-out/prove')
    p.add_argument('--archive', default='levels.rpf')
    p.add_argument('--threads', type=int, default=1)
    p.add_argument('--files', type=int, default=20)
    p.add_argument('--at', type=int, default=20000)
    p.add_argument('--mb', type=int, default=200)
    a = p.parse_args()
    os.makedirs(a.work, exist_ok=True)
    {'sound': sound, 'part': the_part, 'order': order}[a.what](a)


if __name__ == '__main__':
    mp.freeze_support()
    main()
