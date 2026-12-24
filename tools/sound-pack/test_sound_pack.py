"""python -B test_sound_pack.py : no game data; needs libopus (LIBOPUS) as the encoder does."""
import json, os, struct, subprocess, sys, tempfile, unittest, zlib
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import awc_reencode as R, sound_pack as P
from awc_format import Awc, Encoder, T_DATA, T_MUSIC, T_SEEK, T_SFX, pack_frames

HERE = os.path.dirname(os.path.abspath(__file__))


def tone(seconds, ch, f, seed=1):
    n = int(seconds * 50) * 960; t = np.arange(n) / 48000; noise = np.random.default_rng(seed).normal(0, 0.02, (n, ch))
    return (np.stack([0.3 * np.sin(2 * np.pi * (f + 90 * c) * t) * (0.6 + 0.4 * np.sin(2 * np.pi * 1.5 * t)) for c in range(ch)], 1) + noise).astype(np.float32)


def opus(pcm, kbps):
    e = Encoder(pcm.shape[1], kbps * 1000 * pcm.shape[1])
    return [e.encode(pcm[i:i + 960].tobytes()) for i in range(0, len(pcm), 960)]


def container(streams):
    """An ADAT file: streams = [(id, [(tag kind, payload)])]"""
    n = sum(len(t) for _, t in streams); table = 16 + 4 * len(streams); at = table + 8 * n; body, words = b'', b''
    for _, tags in streams:
        for kind, b in tags:
            pad = -(at + len(body)) % 16; body += bytes(pad); words += struct.pack('<Q', kind << 56 | len(b) << 28 | at + len(body)); body += b
    return struct.pack('<4sIII', b'ADAT', 0xFF000001, len(streams), at) + b''.join(struct.pack('<I', len(t) << 29 | i) for i, t in streams) + words + body


def effect(packets, ch, name):
    data, seek = R.build_sfx(packets, ch); head = bytearray(32); struct.pack_into('<I', head, 0, (len(packets) - 2) * 960 * ch); struct.pack_into('<H', head, 8, 48000); head[0x1c], head[0x1d] = 0x0B, ch
    return name, [(T_SFX, bytes(head)), (T_SEEK, seek), (T_DATA, data), (0x5C, b'lips' * 9)]


def several(all_packets, chs, bsize, per):
    """Music in several streams: `per` packets a block, and each block begins with the last two of the one before."""
    blocks, n = [], len(all_packets[0])
    for a in range(0, n, per):
        b = max(0, a - 2); run = [p[b:a + per] for p in all_packets]
        blocks.append(([(-1, len(pack_frames(r)[1]), (a - b) * 960, min(per, n - a) * 960 * c, 0, 0) for r, c in zip(run, chs)], run, [b * 960 * c for c in chs]))
    data = R.build_blocks(blocks, bsize, chs)
    head = struct.pack('<III', len(blocks), bsize, len(chs)) + b''.join(struct.pack('<IIhHBBH', 77 + k, (n - 2) * 960 * c, 0, 48000, 0x0B, c, 0) for k, c in enumerate(chs))
    return container([(0, [(T_MUSIC, head), (T_SEEK, struct.pack(f'<{len(blocks)}I', *(a * 960 * chs[0] for a in range(0, n, per)))), (T_DATA, data)])] + [(77 + k, []) for k in range(len(chs))])


class Encoding(unittest.TestCase):
    def test_two_channels_stay_two_and_get_smaller(self):
        a = container([effect(opus(tone(6, 2, 440), 64), 2, 5), effect(opus(tone(6, 1, 300), 60), 1, 6)])
        out, rep = R.reencode(a)
        self.assertEqual((rep['reencoded'], rep['skipped']), (2, {}))
        b = Awc(out); self.assertEqual(b.sfx_header(0)['channels'], 2); self.assertLess(len(out), 0.5 * len(a))
        self.assertTrue(R.all_960([p for f in R.split_frames(b.payload(b.find(0, T_DATA))) for p in f], 2))
        self.assertEqual(b.payload(b.streams[0][1][3]), b'lips' * 9)

    def test_the_length_of_two_channels_is_not_counted_twice(self):
        # 40 kb/s in all, 20 a channel: above the 16 that count as low already (the head's sample count holds both channels)
        self.assertEqual(R.reencode(container([effect(opus(tone(6, 2, 440), 20), 2, 5)]), min_gain=0)[1]['skipped'], {})

    def test_a_loop_closes_as_it_did(self):
        # five seconds that go on into themselves: many tones of whole periods, loud, two different channels
        n = 250 * 960; t = np.arange(-960, n + 960) / n; care, plain = [], []
        for seed in (9, 11, 12):
            rng = np.random.default_rng(seed); pcm = np.zeros((n + 1920, 2), np.float32)
            for c in range(2):
                for f in rng.integers(300, 12_000, 90): pcm[:, c] += 0.03 * np.sin(2 * np.pi * (f * t + rng.random()))
            old = opus(pcm, 96); out, rep = R.reencode(container([effect(old, 2, 5)])); m = rep['metrics'][0]
            care.append(abs(m['loop_new'] - m['loop_old'])); plain.append(abs(R.seam(R.transcode(old, 2, 24_000, 1275)[0], 2, (0, n)) - m['loop_old']))
            new = [p for f in R.split_frames(Awc(out).payload(Awc(out).find(0, T_DATA))) for p in f]; size = [len(p) for p in new]
            self.assertGreater(min(size[:2] + size[-3:-1]), 2 * np.median(size)); self.assertLess(sum(size), 1.3 * np.median(size) * len(size))
            # and the first packet needs none before it: the second sounds the same after other sound
            self.assertLess(np.abs(R.decode(new[100:140] + new[:3], 2)[-960:] - R.decode(new[:3], 2)[-960:]).max(), 0.01)
        self.assertLess(max(care), 0.3); self.assertGreater(max(plain), 0.9)   # (plain: what it is without that care)

    def test_a_loop_that_begins_later_is_cared_for_there(self):
        # its start counts one channel, its length both: two channels, 400 packets, back to packet 299
        name, tags = effect(opus(tone(8, 2, 440), 96), 2, 5); head = bytearray(tags[0][1]); struct.pack_into('<i', head, 4, 298 * 960); tags[0] = T_SFX, bytes(head)
        out, _ = R.reencode(container([(name, tags)])); b = Awc(out); self.assertEqual(b.sfx_header(0)['loop'], (298 * 960, 398 * 960))
        size = [len(p) for f in R.split_frames(b.payload(b.find(0, T_DATA))) for p in f]
        self.assertGreater(min(size[297:302]), 2 * np.median(size)); self.assertLess(max(size[148:153]), 1.5 * np.median(size))

    def test_music_in_several_streams_keeps_its_blocks(self):
        chs = [1, 2, 1]; a = several([opus(tone(9, c, 200 + 60 * k, k), 64) for k, c in enumerate(chs)], chs, 0x20000, 130)
        out, rep = R.reencode(a, multi_kbps=24)
        self.assertEqual((rep['reencoded'], rep['skipped']), (3, {}))
        x, y = R.parse_blocks(Awc(a)), R.parse_blocks(Awc(out))
        self.assertEqual([[len(p) for p in per] for _, per, _ in x], [[len(p) for p in per] for _, per, _ in y])
        self.assertEqual([[(i[0], *i[2:]) for i in infos] for infos, _, _ in x], [[(i[0], *i[2:]) for i in infos] for infos, _, _ in y])
        # the packets a block repeats are the ones the block before ended with
        self.assertEqual(y[1][1][1][:2], y[0][1][1][-2:])
        self.assertLess(len(zlib.compress(out)), 0.6 * len(zlib.compress(a)))
        self.assertTrue(all(m['band_db'] < 3 for m in rep['metrics']))

    def test_a_layout_that_is_not_known_is_left_alone(self):
        a = bytearray(several([opus(tone(6, 1, 200), 64)] * 2, [1, 1], 0x20000, 130)); aw = Awc(bytes(a)); t = aw.find(0, T_DATA)
        a[t.off + 0x20000 - 5] = 9                          # a byte where every known file has zeros
        self.assertEqual(R.reencode(bytes(a))[1]['skipped'], {'layout rebuild mismatch': 1})


class Packing(unittest.TestCase):
    def test_a_new_file_goes_into_its_range_and_nothing_else_moves(self):
        with tempfile.TemporaryDirectory() as d:
            p = lambda *n: os.path.join(d, *n); rng = np.random.default_rng(3)
            old = rng.integers(0, 40, 300_000, 'u1').tobytes(); new = rng.integers(0, 30, 70_000, 'u1').tobytes(); stream = zlib.compress(bytes(90_000))
            orig = old + stream + rng.integers(0, 9, 700_000, 'u1').tobytes(); open(p('o'), 'wb').write(orig); s = 300_000 + len(stream)
            stored = [P.join([(P.DEFLATE, zlib.compress(x[i:i + (1 << 18)], 9, -15)) for i in range(0, len(x), 1 << 18)]) for x in (orig[:300_000], orig[s:])]; at, body = 48, b''; rows = []
            for lo, n, dsz, b, codec in ((0, 300_000, 300_000, stored[0], P.CHUNKED), (300_000, len(stream), 90_000, b'an xz stream as it is', P.XZ), (s, 700_000, 700_000, stored[1], P.CHUNKED)):
                rows.append((lo, n, dsz, at + len(body), len(b), codec, 0, 18 if codec == P.CHUNKED else 0, 0)); body += b
            t = np.array(rows, P.ROW); end = 48 + len(body)
            open(p('in.gpk'), 'wb').write(struct.pack('<4sIQIIQQQ', b'GPK2', 2, len(orig), 3, 0, end, end + 96, 0) + body + t.tobytes()); json.dump({'n film': 7, 'n CPU ms': 5}, open(p('in.gpk.done'), 'w'))
            os.mkdir(p('awc')); open(p('awc', 'x.awc'), 'wb').write(new); off = 100_001
            open(p('awc', 'manifest.jsonl'), 'w').write(json.dumps(dict(offset=off, size=120_000, new_size=len(new), file='x.awc')) + '\n')
            run = lambda *more: subprocess.run([sys.executable, '-B', os.path.join(HERE, 'sound_pack.py'), p('in.gpk'), p('o'), p('out.gpk'), '--awc', p('awc'), '--jobs', '1', *more], capture_output=True, text=True)
            r = run('--seconds', '0.000001'); self.assertEqual(r.returncode, 3, r.stdout + r.stderr); self.assertFalse(os.path.exists(p('out.gpk')))
            r = run(); self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            _, size, rows, _ = P.read_pack(p('out.gpk')); pack = open(p('out.gpk'), 'rb').read(); got = b''
            for e in rows:
                b = pack[e['at']:e['at'] + e['len']]
                if e['codec'] == P.XZ: self.assertEqual(b, b'an xz stream as it is'); got += stream; continue
                if e['codec'] == P.CHUNKED:
                    n = -(-int(e['dsz']) >> 18); w = struct.unpack_from(f'<{n}I', b); q = 4 * n; x = b''
                    for v in w: x += P.unpack(v >> 30, b[q:q + (v & 0x3FFFFFFF)]); q += v & 0x3FFFFFFF
                    b = x
                got += b + bytes(int(e['osz']) - len(b))
            self.assertEqual(got, orig[:off] + new + bytes(50_000) + orig[off + 120_000:]); self.assertEqual([int(e['flags']) for e in rows if e['flags']], [9])
            self.assertEqual(open(p('out.gpk.new.cmd')).read().split(), ['crc', str(off), '120000', str(zlib.crc32(new + bytes(50_000)))])
            # one of the new files exchanged for the original's bytes: the reader's answer is the original again, the rest is untouched
            r = subprocess.run([sys.executable, '-B', os.path.join(HERE, 'sound_patch.py'), p('out.gpk'), p('o'), '--awc', p('awc'), '--original', str(off)], capture_output=True, text=True); self.assertEqual(r.returncode, 0, r.stdout + r.stderr)
            after = P.read_pack(p('out.gpk'))[2]; q = open(p('out.gpk'), 'rb').read(); i = int(np.flatnonzero(after['orig'] == off)[0]); e = after[i]
            self.assertEqual([k for k in range(len(rows)) if after[k] != rows[k]], [i]); b = q[e['at']:e['at'] + e['len']]; w = struct.unpack_from('<I', b)[0]; self.assertEqual(P.unpack(w >> 30, b[4:]), orig[off:off + 120_000])
            end = min(int(x['at']) for x in after[i:i + 1]); self.assertEqual(q[48:end], pack[48:end]); self.assertEqual(open(p('out.gpk.new.cmd')).read().split()[3], str(zlib.crc32(orig[off:off + 120_000])))
            pack = q
            m = json.load(open(p('out.gpk.done'))); self.assertEqual((m['n film'], m['pack'], m['original'], m['n CPU ms']), (7, len(pack), len(orig), 5))

    def test_a_new_file_never_goes_over_a_packed_stream(self):
        t = np.array([(0, 100, 100, 48, 10, P.CHUNKED, 0, 18, 0), (100, 50, 90, 58, 10, P.XZ, 0, 0, 0)], P.ROW)
        with self.assertRaises(SystemExit): P.plan(t, {60: (70, 'x', 20)}, 'pack', 'orig')


if __name__ == '__main__':
    unittest.main()
