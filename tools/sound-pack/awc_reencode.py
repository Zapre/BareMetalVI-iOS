"""Re-encode the Opus audio of AWC containers at lower bitrates, keeping the container layout the game parses.

This is the tool of 10 December (gta6-port tools/awc_reencode.py) and two things more: effects with two channels, and
music in several streams.

What is rewritten (everything else is kept byte for byte, payloads only move up, keeping offset mod 16):
  sfx streams (tag 0x76, Opus 48 kHz, one or two channels, > --min-kbps a channel): data tag (0x800 frames of u16-length-prefixed packets,
    greedy, >= 2 bytes zero at each frame end) and its 0xA3 seek table (u32 cumulative samples per frame start
    + final entry = all packets but the last).
  single-stream music (tag 0x48, Opus 48 kHz, every block skip 0): data tag (blocks of the same block size:
    0x18-byte info + per-frame seek table, padded to 0x800, then the frames; a block holds as many frames as
    leave one spare 0x800 at its end; the last block is cut to its used size, its sample count leaves out the
    stream's final packet), the block count in 0x48 and the 0xA3 block-start table.
  music in several streams (tag 0x48, all Opus 48 kHz): the data tag only. Every block keeps its place, its size, its
    packets of each stream (also the few that the block before had already) and its skip and sample fields; the
    packets are smaller, so each stream has fewer frames, and the rest of the block is zeros.
Packets keep their count and 20 ms duration and are time aligned: packet k of the new stream covers the same
960 samples as packet k of the old one (the encoder's lookahead is compensated), so the header sample counts,
the markers (0xBD), peaks (0x36) and every other tag stay valid unchanged.
Every layout rule is first checked by rebuilding the ORIGINAL packets with the same builder: a stream whose
rebuild is not byte-identical to the original is left untouched (as are dialogue (32 kHz) without --dialogue-kbps, XMA2
and PCM). A stream whose spectrum comes out further from the original than --max-band-db, or a channel of it louder or quieter
as a whole by more than MAX_LEVEL_DB, gets twice and three times the
bits; if that does not do either, it stays as it is.

usage:
  awc_reencode.py decode  FILE.awc OUTDIR             decode every Opus stream to WAV, check durations
  awc_reencode.py file    IN.awc OUT.awc              re-encode one file and verify it
  awc_reencode.py sample  INDEX.jsonl ARCHIVE N OUT   pick N representative AWCs, re-encode, report
  awc_reencode.py batch   INDEX.jsonl ARCHIVE OUTDIR [--workers N]   whole archive, restartable
"""
import argparse, json, multiprocessing as mp, os, struct, sys, time, wave
import numpy as np
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
from awc_format import Awc, Decoder, Encoder, FRAME, T_DATA, T_SEEK, T_MUSIC, T_SFX, CODEC_OPUS, split_frames, pack_frames

SFX_KBPS, MUSIC_KBPS_PER_CH, MIN_KBPS, MIN_GAIN = 12, 12, 16, 0.05  # per channel; what the owner chose by ear on 10 December
MULTI_KBPS = 24    # music in several streams, per channel
MAX_BAND_DB = 3.0  # mean error of the 1/3-octave band levels
MAX_LEVEL_DB = 1.0  # how much louder or quieter a channel may come out as a whole
MAX_SEAM = 2.0     # the step where a loop begins again, against the 99th percentile around it (or 1.5 times the original's)
PK = 960  # samples per packet (20 ms at 48 kHz)


# ---------------------------------------------------------------- packet streams
def all_960(packets, ch):
    """Every packet one 20 ms CELT/any frame (code 0, 20 ms config) with the right channel bit."""
    for p in packets:
        toc = p[0]
        cfg = toc >> 3
        fs20 = (cfg < 12 and cfg & 3 == 1) or (12 <= cfg < 16 and cfg & 1 == 1) or (cfg >= 16 and cfg & 3 == 3)
        if not fs20 or toc & 3 != 0 or ((toc >> 2) & 1) != (ch == 2):
            return False
    return True


def build_sfx(packets, ch):
    data, counts = pack_frames(packets)
    seek, c = [], 0
    for n in counts:
        seek.append(c)
        c += n * PK * ch
    seek.append(c - PK * ch)
    return data, struct.pack(f'<{len(seek)}I', *seek)


def frames_per_block(bsize):
    f = (bsize - 2 * FRAME) // FRAME
    while f > 0 and ((0x18 + 4 * f + FRAME - 1) & ~(FRAME - 1)) + f * FRAME > bsize - FRAME:
        f -= 1
    return f


def build_music(packets, ch, bsize):
    """Single-stream music data + block-start table from the stream's packets."""
    frames, counts = pack_frames(packets)
    nfr = len(counts)
    F = frames_per_block(bsize)
    out, table, cum, k = bytearray(), [], 0, 0
    nblocks = (nfr + F - 1) // F
    for b in range(nblocks):
        fr = counts[k:k + F]
        npk = sum(fr)
        samples = npk * PK * ch - (PK * ch if b == nblocks - 1 else 0)
        hdr = bytearray(struct.pack('<iIIIII', -1, len(fr), 0, samples, 0, 0))
        c = cum
        for n in fr:
            hdr += struct.pack('<I', c)
            c += n * PK * ch
        hdr += b'\0' * (-len(hdr) % FRAME)
        block = hdr + frames[k * FRAME:(k + len(fr)) * FRAME]
        if b < nblocks - 1:
            block += b'\0' * (bsize - len(block))
        table.append(cum)
        cum += samples
        out += block
        k += len(fr)
    return bytes(out), nblocks, struct.pack(f'<{len(table)}I', *table)


def music_packets(a):
    """(packets, channels, bsize) of a single-stream Opus music AWC, or raise ValueError why not."""
    bc, bsize, sh = a.music_header()
    if len(sh) != 1:
        raise ValueError('multi-stream music')
    s = sh[0]
    if s['codec'] != CODEC_OPUS or s['rate'] != 48000 or s['channels'] not in (1, 2):
        raise ValueError('music not Opus 48k mono/stereo')
    ch = s['channels']
    d = a.payload(a.find(0, T_DATA))
    packets = []
    for b in range(bc):
        o = b * bsize
        st, ent, skip, smp, z1, z2 = struct.unpack_from('<iIIIII', d, o)
        if skip:
            raise ValueError('music block with priming skip')
        hdr = (0x18 + 4 * ent + FRAME - 1) & ~(FRAME - 1)
        for f in split_frames(d[o + hdr:o + hdr + ent * FRAME]):
            packets += f
    return packets, ch, bsize


def parse_blocks(a):
    """Music in several streams: [(per-stream infos, per-stream packets, per-stream sample of the first frame)] of each block."""
    bc, bsize, sh = a.music_header()
    d, ns, blocks = a.payload(a.find(0, T_DATA)), len(sh), []
    if not ns or any(s['codec'] != CODEC_OPUS or s['rate'] != 48000 or s['channels'] not in (1, 2) for s in sh):
        raise ValueError('music not Opus 48k mono/stereo')
    for b in range(bc):
        o = b * bsize
        infos = [struct.unpack_from('<iIIIII', d, o + 0x18 * s) for s in range(ns)]
        at, starts = o + 0x18 * ns, []
        for i in infos:
            starts.append(struct.unpack_from('<I', d, at)[0] if i[1] else None)
            at += 4 * i[1]
        at, per = o + ((at - o + FRAME - 1) & ~(FRAME - 1)), []
        for i in infos:
            per.append([p for f in split_frames(d[at:at + i[1] * FRAME]) for p in f])
            at += i[1] * FRAME
        blocks.append((infos, per, starts))
    return blocks


def build_blocks(blocks, bsize, chs):
    """The data tag of parse_blocks' blocks, whatever the size of their packets."""
    out = bytearray()
    for b, (infos, per, starts) in enumerate(blocks):
        frames, hdr, tabs = [pack_frames(p) for p in per], bytearray(), bytearray()
        for i, (_, counts), start, ch in zip(infos, frames, starts, chs):
            hdr += struct.pack('<iIIIII', i[0], len(counts), *i[2:])
            c = start or 0
            for n in counts:
                tabs += struct.pack('<I', c & 0xFFFFFFFF)
                c += n * PK * ch
        hdr += tabs
        block = hdr + b'\0' * (-len(hdr) % FRAME) + b''.join(f for f, _ in frames)
        if len(block) > bsize:
            raise ValueError('block overflow')
        out += block + (b'\0' * (bsize - len(block)) if b < len(blocks) - 1 else b'')
    return bytes(out)


def continuous(blocks, s, ch):
    """Stream s once, in time order, and which packet of it each block starts with (None: the block has none of it)."""
    got, at = {}, []
    for _, per, starts in blocks:
        if not per[s]:
            at.append(None)
            continue
        g, rest = divmod(starts[s], PK * ch)
        if rest:
            raise ValueError('block starts inside a packet')
        at.append(g)
        for k, p in enumerate(per[s]):
            if got.setdefault(g + k, p) != p:
                raise ValueError('blocks disagree about a packet')
    if not got:
        return [], at
    g0 = min(got)
    if len(got) != max(got) - g0 + 1:
        raise ValueError('a packet between two blocks is missing')
    return [got[g0 + k] for k in range(len(got))], [None if g is None else g - g0 for g in at]


# ---------------------------------------------------------------- codec
def decode(packets, ch, reset_at=()):
    """Float32 PCM (n, ch) of a packet run; a fresh decoder at every packet index in reset_at."""
    dec, out, resets = Decoder(ch), [], set(reset_at)
    for i, p in enumerate(packets):
        if i in resets:
            dec = Decoder(ch)
        out.append(dec.decode(p))
    return np.frombuffer(b''.join(out), np.float32).reshape(-1, ch)


_EDGES = [int(100 * 2 ** (i / 3)) for i in range(29)]  # 1/3-octave edges 100 Hz .. 20 kHz
_FREQ = np.fft.rfftfreq(PK, 1 / 48000)
_BANDS = [(_FREQ >= lo) & (_FREQ < hi) for lo, hi in zip(_EDGES[:-1], _EDGES[1:])]
_WIN = np.hanning(PK)


def band_energies(x):
    """dB energy of each 1/3-octave band of each 20 ms frame of x (n*960, ch) (channels averaged)."""
    n = len(x) // PK
    m = x[:n * PK].astype(np.float64).mean(1)
    X = np.abs(np.fft.rfft(m.reshape(n, PK) * _WIN, axis=1)) ** 2
    return (10 * np.log10(np.stack([X[:, b].sum(1) for b in _BANDS], 1) + 1e-12)).astype(np.float32)


class Compare:
    """Accumulates original-vs-new decode statistics chunk by chunk (from sample PK on: the lead-in packet
    before the sound starts is left out): SNR, correlation, worst 100 ms segment SNR over non-quiet segments,
    and the 1/3-octave band-energy error (how well the spectral envelope is kept)."""

    def __init__(self, total):
        self.rr = self.ee = self.rn = self.nn = 0.0
        nseg = total // 4800 + 1
        self.pr, self.pe = np.zeros(nseg), np.zeros(nseg)
        self.by_ch = 0.0  # energy of each channel, the original's and the new one's
        self.E0, self.E1 = [], []

    def add(self, start, r, n):
        if start < PK:
            cut = min(PK - start, len(r))
            r, n, start = r[cut:], n[cut:], start + cut
        if not len(r):
            return
        r, n = r.astype(np.float64), n.astype(np.float64)
        d = r - n
        self.by_ch = self.by_ch + np.stack([(r * r).sum(0), (n * n).sum(0)])
        self.rr += float((r * r).sum()); self.ee += float((d * d).sum())
        self.rn += float((r * n).sum()); self.nn += float((n * n).sum())
        seg = (start + np.arange(len(r))) // 4800
        np.add.at(self.pr, seg, (r * r).sum(1)); np.add.at(self.pe, seg, (d * d).sum(1))
        if start % PK == 0 and len(r) >= PK:
            self.E0.append(band_energies(r)); self.E1.append(band_energies(n))

    def result(self):
        if self.rr < 1e-9:
            return dict(snr=None, corr=None, level_db=0.0, segmin=None, band_db=None, band_db_p95=None, silent=True)
        loud = self.pr > max(1e-6 * 4800, self.pr.max() * 1e-3)
        segmin = float(np.min(10 * np.log10(self.pr[loud] / np.maximum(self.pe[loud], 1e-20)))) if loud.any() else None
        old, new = self.by_ch
        heard = old > old.max() * 1e-3
        level = float(np.abs(10 * np.log10(np.maximum(new[heard], 1e-20) / old[heard])).max())
        bd = bp = None
        if self.E0:
            E0, E1 = np.concatenate(self.E0), np.concatenate(self.E1)
            sel = E0 > E0.max() - 40
            if sel.any():
                dd = np.abs(E0 - E1)[sel]
                bd, bp = round(float(dd.mean()), 2), round(float(np.percentile(dd, 95)), 2)
        return dict(snr=round(10 * np.log10(self.rr / max(self.ee, 1e-20)), 2),
                    corr=round(self.rn / np.sqrt(self.rr * max(self.nn, 1e-30)), 5),
                    segmin=None if segmin is None else round(segmin, 2), level_db=round(level, 2), band_db=bd, band_db_p95=bp)


def seam_packets(loop, count):
    """(packets around both ends of a loop, those of them the title comes to from the end) for loop = (first, end) in the
    head's samples, which begin PK samples into the stream."""
    if not loop:
        return set(), set()
    start, end = (loop[0] + PK) // PK, (loop[1] + PK - 1) // PK
    at = set(range(start - 2, start + 3)) | set(range(end - 2, end + 2))
    return {k for k in at if 0 <= k < count}, {k for k in (start - 1, start) if 0 <= k < count}


def seam(packets, ch, loop):
    """The step from the loop's last sample to its first, against the 99th percentile of the steps of half a second before
    and after, by a decoder begun anew at the loop. (Half of the originals begin with a packet that builds on the one
    before, and would click with a decoder that goes on: the title cannot be doing that.)"""
    first, end = loop[0] + PK, loop[1] + PK
    m, g, e = min(24000, end - first), first // PK, (end - 1) // PK
    a, b = max(0, e - 76), max(0, g - 1)
    tail = decode(packets[a:e + 1], ch)[:end - a * PK]
    x = np.concatenate([tail[-m:], decode(packets[b:g + m // PK + 2], ch)[first - b * PK:][:m]]).astype(np.float64)
    step = np.abs(np.diff(x, axis=0)).max(1)
    return float(step[min(m, len(tail)) - 1] / max(np.percentile(step, 99), 1e-4))


def transcode(packets, ch, bitrate, max_bytes, chunk=1500, voice=False, loop=None):
    """Re-encode a 20 ms packet stream at `bitrate`, time aligned: packet k of the result decodes to the same
    960 samples as packet k of the original (the encoder is fed the decode `lookahead` samples ahead).  No new
    packet is longer than max_bytes.  Streams in chunks; returns (new packets, comparison metrics).
    loop: (first, end) of a looping effect: the few packets around both ends keep the original's rate, or the coding
    errors of the two ends meet in a click each time round."""
    M = len(packets)
    fine, alone = seam_packets(loop, M)
    whole = max(bitrate, int(sum(map(len, packets)) / M * 400), 64000 * ch)
    dec_o, dec_n, enc = Decoder(ch), Decoder(ch), Encoder(ch, bitrate, voice=voice)
    la = enc.lookahead
    cmp_ = Compare(M * PK)
    ref = np.zeros((0, ch), np.float32)   # original decode from sample `ref_at` on
    ref_at, decoded, newpk = 0, 0, []
    for c0 in range(0, M, chunk):
        x = np.frombuffer(b''.join(dec_o.decode(p) for p in packets[c0:c0 + chunk]), np.float32).reshape(-1, ch)
        ref = np.concatenate([ref, x])
        decoded += len(x)
        k0 = len(newpk)
        k1 = M if decoded == M * PK else max(k0, (decoded - la) // PK)
        need = la + k1 * PK - ref_at
        fed = ref[la + k0 * PK - ref_at:need]
        if len(fed) < (k1 - k0) * PK:
            fed = np.concatenate([fed, np.zeros(((k1 - k0) * PK - len(fed), ch), np.float32)])
        fed = np.ascontiguousarray(fed)
        new = []
        for i in range(k1 - k0):
            if fine:
                enc.aim(whole if k0 + i in fine else bitrate, k0 + i in alone)
            new.append(enc.encode(fed[i * PK:(i + 1) * PK].tobytes(), max_bytes))
        newpk += new
        y = np.frombuffer(b''.join(dec_n.decode(p) for p in new), np.float32).reshape(-1, ch)
        cmp_.add(k0 * PK, ref[k0 * PK - ref_at:k1 * PK - ref_at], y)
        drop = k1 * PK - ref_at
        ref, ref_at = ref[drop:], ref_at + drop
    return newpk, cmp_.result()


def transcode_well(packets, ch, kbps, max_bytes, max_band_db, voice=False, loop=None):
    """transcode at `kbps` a channel, or at twice and three times that where the spectrum comes out too far off or a loop
    clicks where the original does not."""
    before = seam(packets, ch, loop) if loop else 0.0
    for f in (1, 2, 3):
        new, m = transcode(packets, ch, f * kbps * 1000 * ch, max_bytes, voice=voice, loop=loop)
        if loop:
            m.update(loop_old=round(before, 2), loop_new=round(seam(new, ch, loop), 2))
            if m['loop_new'] > max(MAX_SEAM, 1.5 * before):
                continue
        if (m['band_db'] is None or m['band_db'] <= max_band_db) and m['level_db'] <= MAX_LEVEL_DB:
            return new, dict(m, kbps=f * kbps)
    raise ValueError('spectrum too far off, or its loop clicks')


def block_starts(packets, bsize):
    """Packet index at which each music block after the first starts."""
    F = frames_per_block(bsize)
    _, counts = pack_frames(packets)
    out, c = [], 0
    for k in range(0, len(counts), F):
        if k:
            out.append(c)
        c += sum(counts[k:k + F])
    return out


def boundary_clicks(packets, ch, starts, warm=50, after=10):
    """For each block start: the largest sample-to-sample step within +-8 samples of the boundary, relative to
    the 99th percentile step of the surrounding 1.2 s, for the continuous decode and for a decode whose decoder
    is reset at the block start (in case the player resets per block).  A click shows as a ratio well above 1."""
    cont, reset = [], []
    for s in starts:
        a = max(0, s - warm)
        x = decode(packets[a:s + after], ch).astype(np.float64)
        r = np.concatenate([x[:(s - a) * PK], decode(packets[s:s + after], ch).astype(np.float64)])
        j = (s - a) * PK
        for sig, out in ((x, cont), (r, reset)):
            dif = np.abs(np.diff(sig, axis=0)).max(1)
            base = np.percentile(dif, 99) if len(dif) else 0
            w = dif[max(0, j - 8):j + 8]
            out.append(float(w.max() / base) if len(w) and base > 0 else 0.0)
    return cont, reset


# ---------------------------------------------------------------- one file
def reencode(buf, sfx_kbps=SFX_KBPS, music_kbps=MUSIC_KBPS_PER_CH, min_kbps=MIN_KBPS, min_gain=MIN_GAIN, dlg_kbps=0,
             multi_kbps=MULTI_KBPS, max_band_db=MAX_BAND_DB):
    """Returns (new_bytes or None if unchanged, report dict).  The output is verified before it is returned."""
    a = Awc(buf)
    rep = dict(kind='music' if a.is_music else 'sfx', streams=0, reencoded=0, skipped={}, metrics=[], audio_in=0, audio_out=0)
    newp, built = {}, {}

    def skip(why):
        rep['skipped'][why] = rep['skipped'].get(why, 0) + 1

    if a.is_music and len(a.music_header()[2]) > 1:
        rep['streams'] = len(a.music_header()[2])
        try:
            d0, d1, new, ms = several(a, multi_kbps, min_kbps, max_band_db)
            if sum(m['bytes_new'] for m in ms) > (1 - min_gain) * sum(m['bytes_old'] for m in ms):
                raise ValueError('gain too small')
            newp[(0, next(ti for ti, t in enumerate(a.streams[0][1]) if t.type == T_DATA))] = d1
            rep['metrics'], rep['reencoded'] = ms, sum(m['kbps'] is not None for m in ms)
            rep['audio_in'], rep['audio_out'] = sum(m['bytes_old'] for m in ms), sum(m['bytes_new'] for m in ms)
            built[0] = ('several', new, None)
        except ValueError as e:
            skip(str(e))
    elif a.is_music:
        rep['streams'] = 1
        try:
            packets, ch, bsize = music_packets(a)
            if not all_960(packets, ch):
                raise ValueError('packets not 20 ms')
            d0, nb0, tab0 = build_music(packets, ch, bsize)
            bc, _, sh = a.music_header()
            if d0 != a.payload(a.find(0, T_DATA)) or tab0 != a.payload(a.find(0, T_SEEK)) or nb0 != bc:
                raise ValueError('layout rebuild mismatch')
            secs = sh[0]['samples'] / ch / 48000
            kbps = len(d0) * 8 / max(secs, 1e-6) / 1000 / ch
            if kbps <= min_kbps:
                raise ValueError('already low bitrate')
            newpk, m = transcode_well(packets, ch, music_kbps, max(map(len, packets)), max_band_db)
            d1, nb1, tab1 = build_music(newpk, ch, bsize)
            if len(d1) > len(d0) * (1 - min_gain):
                raise ValueError('gain too small')
            mus = bytearray(a.payload(a.find(0, T_MUSIC)))
            struct.pack_into('<I', mus, 0, nb1)
            for ti, t in enumerate(a.streams[0][1]):
                if t.type == T_DATA:
                    newp[(0, ti)] = d1
                elif t.type == T_SEEK:
                    newp[(0, ti)] = tab1
                elif t.type == T_MUSIC:
                    newp[(0, ti)] = bytes(mus)
            so, sn = block_starts(packets, bsize), block_starts(newpk, bsize)
            co, ro = boundary_clicks(packets, ch, so)
            cn, rn = boundary_clicks(newpk, ch, sn)
            mx = lambda v: round(max(v), 2) if v else None
            m.update(stream=0, ch=ch, secs=round(len(packets) * PK / 48000, 2), blocks_old=nb0, blocks_new=nb1,
                     click_cont_old=mx(co), click_cont_new=mx(cn), click_reset_old=mx(ro), click_reset_new=mx(rn))
            rep['metrics'].append(m)
            rep['reencoded'] = 1
            rep['audio_in'], rep['audio_out'] = len(d0), len(d1)
            built[0] = ('music', newpk, ch)
        except ValueError as e:
            skip(str(e))
    else:
        for si in range(a.entries):
            h = a.sfx_header(si)
            dt, sk = a.find(si, T_DATA), a.find(si, T_SEEK)
            if h is None or dt is None:
                continue
            rep['streams'] += 1
            if h['codec'] != CODEC_OPUS:
                skip('not Opus'); continue
            dialogue = h['rate'] == 32000  # dialogue: 20 ms Opus packets (48 kHz decode) labelled 32 kHz
            if h['rate'] != 48000 and not (dialogue and dlg_kbps):
                skip(f"rate {h['rate']}"); continue
            ch = h['channels']
            if ch not in (1, 2):
                skip(f"{ch} channels"); continue
            if sk is None:
                skip('no seek table'); continue
            data = a.payload(dt)
            kbps = len(data) * 8 / max(h['samples'] / ch / 48000, 1e-6) / 1000 / ch  # (the head counts both channels' samples)
            if kbps <= (dlg_kbps + 1 if dialogue else min_kbps):
                skip('already low bitrate'); continue
            if len(data) <= FRAME:
                skip('single frame'); continue
            try:
                fr = split_frames(data)
            except ValueError:
                skip('bad framing'); continue
            packets = [p for f in fr for p in f]
            if not packets or not all_960(packets, ch):
                skip('packets not 20 ms'); continue
            d0, s0 = build_sfx(packets, ch)
            if d0 != data or s0 != a.payload(sk):
                skip('layout rebuild mismatch'); continue
            try:
                newpk, m = transcode_well(packets, ch, dlg_kbps if dialogue else sfx_kbps, max(map(len, packets)), max_band_db, voice=dialogue,
                                          loop=h['loop'])
            except ValueError as e:
                skip(str(e)); continue
            d1, s1 = build_sfx(newpk, ch)
            if len(d1) > len(d0) * (1 - min_gain):
                skip('gain too small'); continue
            for ti, t in enumerate(a.streams[si][1]):
                if t is dt:
                    newp[(si, ti)] = d1
                elif t is sk:
                    newp[(si, ti)] = s1
            m.update(stream=si, ch=ch, secs=round(len(packets) * PK / 48000, 2))
            rep['metrics'].append(m)
            rep['reencoded'] += 1
            rep['audio_in'] += len(d0); rep['audio_out'] += len(d1)
            built[si] = ('sfx', newpk, ch)
    if not newp:
        return None, rep
    out = a.rebuild(newp)
    verify_output(a, out, built)
    rep['verified'] = True
    return out, rep


def several(a, kbps, min_kbps, max_band_db):
    """(old data tag, new data tag, new packets of each stream, metrics) of music in several streams, or ValueError why not."""
    blocks = parse_blocks(a)
    _, bsize, sh = a.music_header()
    chs, d0 = [s['channels'] for s in sh], a.payload(a.find(0, T_DATA))
    if build_blocks(blocks, bsize, chs) != d0:
        raise ValueError('layout rebuild mismatch')
    runs = [continuous(blocks, s, ch) for s, ch in enumerate(chs)]
    if not all(all_960(p, ch) for (p, _), ch in zip(runs, chs)):
        raise ValueError('packets not 20 ms')
    new, ms = [], []
    mx = lambda v: round(max(v), 2) if v else None
    for s, ((packets, at), ch) in enumerate(zip(runs, chs)):
        n0 = sum(map(len, packets))
        if n0 * 8 / max(len(packets) * PK / 48, 1) / ch <= min_kbps:  # (also a stream with nothing in it)
            new.append(packets); ms.append(dict(stream=s, ch=ch, kbps=None, bytes_old=n0, bytes_new=n0))
            continue
        pk, m = transcode_well(packets, ch, kbps, max(map(len, packets)), max_band_db)
        starts = [g for g in at[1:] if g]
        (co, ro), (cn, rn) = boundary_clicks(packets, ch, starts), boundary_clicks(pk, ch, starts)
        m.update(stream=s, ch=ch, secs=round(len(packets) * PK / 48000, 2), blocks_old=len(blocks), blocks_new=len(blocks), bytes_old=n0,
                 bytes_new=sum(map(len, pk)), click_cont_old=mx(co), click_cont_new=mx(cn), click_reset_old=mx(ro), click_reset_new=mx(rn))
        new.append(pk); ms.append(m)
    if all(m['kbps'] is None for m in ms):
        raise ValueError('already low bitrate')
    nb = [(infos, [new[s][runs[s][1][b]:][:len(p)] if p else [] for s, p in enumerate(per)], starts) for b, (infos, per, starts) in enumerate(blocks)]
    return d0, build_blocks(nb, bsize, chs), new, ms


def verify_output(a, out, built):
    """Re-parse the output: header bytes and every untouched tag byte-identical, the rewritten streams carry
    exactly the packets that were measured (same count, 20 ms each), their seek/block tables follow the rules,
    sample counts/rates/codec headers unchanged, decoded totals (last seek entry) unchanged."""
    b = Awc(out)
    assert b.entries == a.entries and b.flags == a.flags and b.hsize == a.hsize
    assert out[:a.tag_off] == a.buf[:a.tag_off], 'header bytes changed'
    for si, ((ia, ta), (ib, tb)) in enumerate(zip(a.streams, b.streams)):
        assert ia == ib and len(ta) == len(tb)
        for x, y in zip(ta, tb):
            assert x.type == y.type
            if si in built and x.type in (T_DATA, T_SEEK, T_MUSIC):
                continue
            assert a.payload(x) == b.payload(y), f'tag {x.type:#x} of stream {si} changed'
    for si, (kind, newpk, ch) in built.items():
        if kind == 'several':
            assert all(a.payload(x) == b.payload(y) for x, y in zip(a.streams[0][1], b.streams[0][1]) if x.type != T_DATA)
            old, new = parse_blocks(a), parse_blocks(b)
            assert len(old) == len(new)
            for (i, p, s), (j, q, t) in zip(old, new):
                assert s == t and [len(x) for x in p] == [len(x) for x in q], 'a block has other packets or starts elsewhere'
                assert all(x[0] == y[0] and x[2:] == y[2:] for x, y in zip(i, j)), 'a block field changed'
            for s, h in enumerate(a.music_header()[2]):
                assert continuous(new, s, h['channels'])[0] == newpk[s] and all_960(newpk[s], h['channels']), 'packets differ from the measured ones'
            continue
        if kind == 'music':
            pk, ch2, bsize = music_packets(b)
            bc, _, sh = b.music_header()
            d1, nb, tab = build_music(pk, ch, bsize)
            assert d1 == b.payload(b.find(0, T_DATA)) and nb == bc and tab == b.payload(b.find(0, T_SEEK))
            assert sh[0] == a.music_header()[2][0] and bsize == a.music_header()[1] and ch2 == ch
            pa = a.payload(a.find(0, T_MUSIC)); pb = b.payload(b.find(0, T_MUSIC))
            assert pa[4:] == pb[4:], 'music header beyond the block count changed'
        else:
            assert b.sfx_header(si) == a.sfx_header(si)
            pk = [p for f in split_frames(b.payload(b.find(si, T_DATA))) for p in f]
            d1, s1 = build_sfx(pk, ch)
            assert d1 == b.payload(b.find(si, T_DATA)) and s1 == b.payload(b.find(si, T_SEEK))
            sa = a.payload(a.find(si, T_SEEK))
            assert s1[-4:] == sa[-4:], 'decoded total changed'
        assert pk == newpk and all_960(pk, ch), 'packets differ from the measured ones'


# ---------------------------------------------------------------- CLI: decode
def write_wav(path, pcm, rate):
    x = np.clip(pcm, -1, 1)
    with wave.open(path, 'wb') as w:
        w.setnchannels(pcm.shape[1]); w.setsampwidth(2); w.setframerate(rate)
        w.writeframes((x * 32767).astype('<i2').tobytes())


def cmd_decode(args):
    a = Awc(open(args.file, 'rb').read())
    os.makedirs(args.out, exist_ok=True)
    rows = []
    if a.is_music:
        bc, bsize, sh = a.music_header()
        if len(sh) == 1:
            packets, ch, _ = music_packets(a)
            pcm = decode(packets, ch)
            write_wav(os.path.join(args.out, 'music.wav'), pcm, sh[0]['rate'])
            rows.append(('music', sh[0]['samples'] // ch, len(pcm), len(packets)))
    else:
        for si in range(a.entries):
            h = a.sfx_header(si)
            if not h or h['codec'] != CODEC_OPUS or a.find(si, T_DATA) is None:
                continue
            packets = [p for f in split_frames(a.payload(a.find(si, T_DATA))) for p in f]
            pcm = decode(packets, h['channels'])
            write_wav(os.path.join(args.out, f's{si:04d}_{a.streams[si][0] & 0x1FFFFFFF:08x}.wav'), pcm, h['rate'])
            sk = a.find(si, T_SEEK)
            last = struct.unpack_from('<I', a.payload(sk), sk.size - 4)[0] // h['channels'] if sk else None
            rows.append((si, h['samples'], len(pcm), last))
    bad = 0
    for r in rows:
        # decoded = header samples + 960..1919 (lead-in) + one uncounted final packet
        extra = r[2] - r[1]
        ok = 960 + 960 <= extra < 1920 + 960
        bad += not ok
        print(f'{r[0]}: header samples {r[1]}, decoded {r[2]} (+{extra}), {"ok" if ok else "UNEXPECTED"}')
    print(f'{len(rows)} streams decoded, {bad} with unexpected length')


# ---------------------------------------------------------------- CLI: file / sample / batch
def cmd_file(args):
    buf = open(args.inp, 'rb').read()
    t = time.time()
    out, rep = reencode(buf, **opts_of(args))
    rep['secs_cpu'] = round(time.time() - t, 2)
    if out is not None:
        open(args.out, 'wb').write(out)
    rep['size_in'], rep['size_out'] = len(buf), len(out) if out else len(buf)
    print(json.dumps(rep, indent=1))


def work(job):
    """Worker: (offset, size, archive, outdir, opts) -> manifest record."""
    off, size, archive, outdir, opts = job
    t = time.time()
    with open(archive, 'rb') as f:
        f.seek(off)
        buf = f.read(size)
    rec = dict(offset=off, size=size)
    try:
        out, rep = reencode(buf, **opts)
        rec.update(new_size=len(out) if out else size, streams=rep['streams'], reencoded=rep['reencoded'],
                   kind=rep['kind'], skipped=rep['skipped'], audio_in=rep['audio_in'], audio_out=rep['audio_out'])
        if out is not None:
            ms = rep['metrics']
            snrs = [m['snr'] for m in ms if m.get('snr') is not None]
            segs = [m['segmin'] for m in ms if m.get('segmin') is not None]
            rec.update(snr_min=min(snrs) if snrs else None, snr_mean=round(sum(snrs) / len(snrs), 2) if snrs else None,
                       segsnr_min=min(segs) if segs else None,
                       corr_min=min((m['corr'] for m in ms if m.get('corr') is not None), default=None),
                       level_db_max=max((m['level_db'] for m in ms if m.get('level_db') is not None), default=None),
                       kbps_raised=sum(1 for m in ms if m.get('kbps') and m['kbps'] > min(q['kbps'] for q in ms if q.get('kbps'))),
                       loops=sum('loop_new' in m for m in ms),
                       loop_worst=max(((m['loop_new'], m['loop_old']) for m in ms if 'loop_new' in m), default=None),
                       band_db_max=max((m['band_db'] for m in ms if m.get('band_db') is not None), default=None),
                       band_db_p95_max=max((m['band_db_p95'] for m in ms if m.get('band_db_p95') is not None), default=None))
            if rep['kind'] == 'music':
                rec['music'] = [{k: v for k, v in m.items() if k.startswith(('click', 'blocks', 'kbps'))} for m in ms]
            path = os.path.join(outdir, f'awc_{off:010x}.awc')
            with open(path + '.tmp', 'wb') as g:
                g.write(out)
            os.replace(path + '.tmp', path)
            rec['file'] = os.path.basename(path)
    except Exception as e:
        rec.update(new_size=size, error=repr(e)[:300])
    rec['cpu_s'] = round(time.time() - t, 2)
    return rec


def run_jobs(jobs, manifest, workers, seconds=0):
    done, end = 0, time.time() + seconds
    if seconds:  # (the pool takes from a generator only as it needs them)
        slots = mp.Semaphore(2 * workers)
        def some(all_jobs):
            for j in all_jobs:
                slots.acquire()
                if time.time() > end:
                    return
                yield j
        jobs, count = some(jobs), len(jobs)
    else:
        slots, count = None, len(jobs)
    with mp.Pool(workers) as pool, open(manifest, 'a') as man:
        t0 = time.time()
        for rec in pool.imap_unordered(work, jobs):
            man.write(json.dumps(rec) + '\n'); man.flush()
            if slots:
                slots.release()
            done += 1
            if done % 20 == 0 or done == count:
                print(f'{done}/{count} files, {time.time() - t0:.0f} s', flush=True)


def summarize(manifest, index=None):
    recs = {}
    for l in open(manifest):
        r = json.loads(l)
        recs[r['offset']] = r
    by = {}
    for r in recs.values():
        k = r.get('kind', 'error')
        b = by.setdefault(k, [0, 0, 0, 0, 0])
        b[0] += 1; b[1] += r['size']; b[2] += r['new_size']; b[3] += r.get('reencoded', 0); b[4] += 'error' in r
    tot_in = sum(r['size'] for r in recs.values()); tot_out = sum(r['new_size'] for r in recs.values())
    ai = sum(r.get('audio_in', 0) for r in recs.values()); ao = sum(r.get('audio_out', 0) for r in recs.values())
    lines = [f'{len(recs)} files: {tot_in / 1e9:.3f} GB -> {tot_out / 1e9:.3f} GB (saved {(tot_in - tot_out) / 1e9:.3f} GB, {100 * (1 - tot_out / max(tot_in, 1)):.1f}%)']
    lines.append(f'  re-encoded audio data: {ai / 1e9:.3f} GB -> {ao / 1e9:.3f} GB ({100 * (1 - ao / max(ai, 1)):.1f}% smaller)')
    for k, (n, i, o, s, e) in sorted(by.items()):
        lines.append(f'  {k:6} files {n:5}  {i / 1e9:8.3f} -> {o / 1e9:8.3f} GB  ({100 * (1 - o / max(i, 1)):5.1f}%)  streams re-encoded {s}  errors {e}')
    snr = [r['snr_min'] for r in recs.values() if r.get('snr_min') is not None]
    seg = [r['segsnr_min'] for r in recs.values() if r.get('segsnr_min') is not None]
    cor = [r['corr_min'] for r in recs.values() if r.get('corr_min') is not None]
    bd = [r['band_db_max'] for r in recs.values() if r.get('band_db_max') is not None]
    if bd:
        lines.append(f'  per-file worst-stream 1/3-octave band-energy error: median {sorted(bd)[len(bd) // 2]:.2f} dB, max {max(bd):.2f} dB (p95 within streams max {max(r.get("band_db_p95_max") or 0 for r in recs.values()):.2f} dB)')
    if snr:
        lines.append(f'  per-file worst-stream SNR: min {min(snr):.1f} dB, median {sorted(snr)[len(snr) // 2]:.1f} dB; worst 100 ms segment SNR min {min(seg) if seg else 0:.1f} dB; correlation min {min(cor):.4f}')
    sk = {}
    for r in recs.values():
        for k, v in (r.get('skipped') or {}).items():
            sk[k] = sk.get(k, 0) + v
    lines.append('  streams left as they were: ' + ', '.join(f'{k}: {v}' for k, v in sorted(sk.items(), key=lambda kv: -kv[1])))
    errs = [r for r in recs.values() if 'error' in r]
    for r in errs[:10]:
        lines.append(f"  error at {r['offset']:#x}: {r['error']}")
    return '\n'.join(lines), recs


def opts_of(args):
    return dict(sfx_kbps=args.sfx_kbps, music_kbps=args.music_kbps, min_kbps=args.min_kbps, min_gain=args.min_gain,
                dlg_kbps=args.dialogue_kbps, multi_kbps=args.multi_kbps, max_band_db=args.max_band_db)


def cmd_sample(args):
    """Pick N representative AWCs: single-stream music and 48 kHz mono sfx packs, spread over sizes."""
    import random
    recs = [json.loads(l) for l in open(args.index)]
    rnd = random.Random(1)
    music = [r for r in recs if r.get('music') and sum(v[2] for v in r['cats'].values()) == 1
             and any(k.startswith('music/Opus-VBR/48000') for k in r['cats'])]  # multi-stream music is left alone
    sfx = [r for r in recs if not r.get('music') and r['cats'].get('sfx/Opus-VBR/48000/1ch', [0])[0] > 0]
    music.sort(key=lambda r: r['size']); sfx.sort(key=lambda r: r['size'])
    nm = args.n * 2 // 5
    pick = [music[int(i * (len(music) - 1) / max(nm - 1, 1))] for i in range(nm)]
    ns = args.n - nm
    # sfx: stratified by size, but cap very large packs so the sample stays quick
    small = [r for r in sfx if r['size'] < 64 << 20]
    pick += [small[int(i * (len(small) - 1) / max(ns - 1, 1))] for i in range(ns)]
    os.makedirs(args.out, exist_ok=True)
    man = os.path.join(args.out, 'manifest.jsonl')
    if os.path.exists(man):
        os.remove(man)
    jobs = [(r['off'], r['size'], args.archive, args.out, opts_of(args)) for r in pick]
    run_jobs(jobs, man, args.workers)
    text, _ = summarize(man)
    print(text)


def cmd_batch(args):
    recs = [json.loads(l) for l in open(args.index)]
    os.makedirs(args.out, exist_ok=True)
    man = os.path.join(args.out, 'manifest.jsonl')
    done = set()
    if os.path.exists(man):
        for l in open(man):
            try:
                done.add(json.loads(l)['offset'])
            except Exception:
                pass
    todo = []
    for r in recs:
        if r['off'] in done or 'error' in r:
            continue
        cats = r.get('cats', {})
        if not any(k in cats for k in ('sfx/Opus-VBR/48000/1ch', 'sfx/Opus-VBR/48000/2ch', 'music/Opus-VBR/48000/2ch', 'music/Opus-VBR/48000/1ch')
                   + (('sfx/Opus-VBR/32000/1ch',) if args.dialogue_kbps else ())):
            continue  # nothing eligible: dialogue, XMA2 and PCM files are left alone (not listed)
        todo.append(r)
    todo.sort(key=lambda r: -r['size'])  # big files first for better load balance
    print(f'{len(done)} already done, {len(todo)} to go', flush=True)
    jobs = [(r['off'], r['size'], args.archive, args.out, opts_of(args)) for r in todo]
    run_jobs(jobs, man, args.workers, args.seconds)
    if args.seconds and len({json.loads(l)['offset'] for l in open(man)} & {r['off'] for r in todo}) < len(todo):
        return print('NOT FINISHED: the same command goes on')
    text, _ = summarize(man)
    print(text)
    open(os.path.join(args.out, 'summary.txt'), 'w').write(text + '\n')


def main():
    ap = argparse.ArgumentParser()
    sub = ap.add_subparsers(dest='cmd', required=True)
    for name in ('decode', 'file', 'sample', 'batch', 'summary'):
        p = sub.add_parser(name)
        p.add_argument('--sfx-kbps', type=int, default=SFX_KBPS)
        p.add_argument('--music-kbps', type=int, default=MUSIC_KBPS_PER_CH)
        p.add_argument('--min-kbps', type=int, default=MIN_KBPS)
        p.add_argument('--min-gain', type=float, default=MIN_GAIN)
        p.add_argument('--multi-kbps', type=int, default=MULTI_KBPS, help='music in several streams, per channel')
        p.add_argument('--max-band-db', type=float, default=MAX_BAND_DB)
        p.add_argument('--seconds', type=float, default=0, help='batch: hand out no new file after that; the same command goes on')
        p.add_argument('--dialogue-kbps', type=int, default=0, help='also re-encode dialogue (32 kHz-labelled) streams, as speech, at this bitrate')
        p.add_argument('--workers', type=int, default=4)
        if name == 'decode':
            p.add_argument('file'); p.add_argument('out')
        elif name == 'file':
            p.add_argument('inp'); p.add_argument('out')
        elif name == 'sample':
            p.add_argument('index'); p.add_argument('archive'); p.add_argument('n', type=int); p.add_argument('out')
        elif name == 'batch':
            p.add_argument('index'); p.add_argument('archive'); p.add_argument('out')
        else:
            p.add_argument('manifest')
    args = ap.parse_args()
    if args.cmd == 'summary':
        print(summarize(args.manifest)[0])
        return
    {'decode': cmd_decode, 'file': cmd_file, 'sample': cmd_sample, 'batch': cmd_batch}[args.cmd](args)


if __name__ == '__main__':
    main()
