"""Exchanges a few new sound files in a pack sound_pack.py made, without making it again.

  python -B sound_patch.py PACK.gpk ORIGINAL --awc DIR OFFSET [OFFSET ...] [--original OFFSET ...]

Each OFFSET is a new sound file of the pack: it gets what DIR has for it now, or, after --original, the original's own
bytes. The payloads go behind the others, where the tables were, and the tables after them; everything before that stays
as it is, and so does every other row (both are looked at again at the end). The old payloads stay as dead bytes.
The marker goes first and comes last: a run that was stopped leaves a pack without one, to be made again.
"""
import argparse, hashlib, json, os, struct, zlib
import numpy as np
from sound_pack import BLOCKS, CHUNKED, REPLACED, ROW, new_files, read_at, read_pack, work


def digest(path, n):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        f.seek(48); n -= 48
        while n: b = f.read(min(n, 8 << 20)); h.update(b); n -= len(b)
    return h.hexdigest()


def main():
    ap = argparse.ArgumentParser(); ap.add_argument('pack'); ap.add_argument('orig'); ap.add_argument('offsets', type=int, nargs='*')
    ap.add_argument('--awc', required=True); ap.add_argument('--original', type=int, nargs='*', default=[]); a = ap.parse_args()
    version, size, rows, blocks = read_pack(a.pack); before, rows = rows, rows.copy(); repl = new_files([a.awc])
    if os.path.getsize(a.orig) != size: raise SystemExit('the pack is of another original')
    with open(a.pack, 'rb') as f: tables = struct.unpack('<4sIQIIQQQ', f.read(48))[5]
    at, payloads, crc, changed = tables, [], {}, set()
    for lo in sorted({*a.offsets, *a.original}):
        i = [i for i in np.flatnonzero(rows['orig'] == lo) if rows[i]['osz']]
        if len(i) != 1 or not rows[i[0]]['flags'] & REPLACED or rows[i[0]]['codec'] != CHUNKED: raise SystemExit(f'{lo} is no new sound file of this pack')
        r = rows[i[0]]; osz = int(r['osz'])
        if lo in a.original: n, path, start = osz, a.orig, lo
        else:
            if lo not in repl or repl[lo][0] != osz: raise SystemExit(f'{a.awc} has nothing for {lo}')
            _, path, n = repl[lo]; start = 0
        b, codec, shift, c = work(('awc', path, start, n)); q = bytes(osz - n)
        r['dsz'], r['at'], r['len'], r['shift'] = n, at, len(b), shift; at += len(b); payloads.append(b); crc[lo] = zlib.crc32(q, c); changed.add(int(i[0]))
    kept = digest(a.pack, tables); marker = json.load(open(a.pack + '.done')); os.remove(a.pack + '.done')
    with open(a.pack, 'r+b') as f:
        f.seek(tables)
        for b in payloads: f.write(b)
        f.write(rows.tobytes()); f.write(blocks.tobytes()); f.truncate(); f.flush(); os.fsync(f.fileno())
        f.seek(0); f.write(struct.pack('<4sIQIIQQQ', b'GPK2', version, size, len(rows), len(blocks), at, at + 32 * len(rows), 0)); f.flush(); os.fsync(f.fileno())
    _, _, now, same = read_pack(a.pack)
    if digest(a.pack, tables) != kept or same.tobytes() != blocks.tobytes() or any(now[i] != before[i] for i in range(len(now)) if i not in changed): raise SystemExit('something else changed: make the pack again')
    lines = [l.split() for l in open(a.pack + '.new.cmd')]
    with open(a.pack + '.new.cmd', 'w', newline='\n') as f: f.writelines(f'crc {o} {n} {crc.get(int(o), c)}\n' for _, o, n, c in lines)
    marker['pack'] = os.path.getsize(a.pack)
    with open(a.pack + '.done', 'w') as f: json.dump(marker, f)
    print(f'{len(changed)} sound files exchanged, {len(a.original)} of them the original\'s; all other {len(now) - len(changed)} rows and the {tables - 48} bytes of payloads before are the same; {marker["pack"] / 1e9:.3f} GB')


if __name__ == '__main__':
    main()
