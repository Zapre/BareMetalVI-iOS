#!/usr/bin/env python3
"""Packs the graphics programs made for the iPhone into two files, ready for a set (make_set.py --graphics OUT).

  pack_graphics.py LIBRARIES [--translations FOLDER] --to OUT

LIBRARIES     the folder examples/prebake.rs filled: PREBUILT, one file for each Metal library (its name is its key), and
              compile-once/ with the list of what the app makes ready before the first start
FOLDER        the shaders as the app's translator writes them, in a folder named after the translator (16 letters and
              digits): <translator>/ab/cdef... Not needed for a picture, they save the phone the work.
OUT           gets library-cache/ and translations/<translator>/

An iPhone cannot make these programs itself: Apple's converter runs on a computer only. Without them the game has no
picture. They are tens of thousands of small files, too many for a cable and for a check at every start, hence the two
files `entries.bmc` (read by crates/baremetal-metal/src/packed_cache.rs): `BMCACHE1`, how many rows, the CRC-32 of the
rows; the rows in the order of their keys: key (32 bytes), place (8), size here (4), size unpacked (4); then the entries,
each by itself: zlib, or as it is where that is not smaller. Entries that are the same are there once."""

import argparse
import concurrent.futures
import hashlib
import os
import re
import shutil
import struct
import sys
import time
import zlib

NAME = 'entries.bmc'
MOST_ROWS, MOST_BYTES = 200_000, 16 << 20
LISTS = ('created-pipelines.bin', 'created-shaders.bin', 'limits')
KEY = re.compile('[0-9a-f]{64}')
TRANSLATOR = re.compile('[0-9a-f]{16}')


class Problem(Exception):
    """Something the person has to put right; the text says what."""


def libraries(folder):
    """[(key, path)] of the Metal libraries in `folder`."""
    with os.scandir(folder) as found:
        return sorted((e.name, e.path) for e in found if KEY.fullmatch(e.name) and e.is_file())


def translations(folder):
    """[(key, path)] of `folder`/ab/cdef..."""
    out = []
    for shard in os.scandir(folder):
        if len(shard.name) == 2 and shard.is_dir():
            out += [(shard.name + e.name, e.path) for e in os.scandir(shard.path) if KEY.fullmatch(shard.name + e.name)]
    return sorted(out)


def squeeze(paths):
    """What the pack holds of each file: (unpacked size, SHA-256, bytes)."""
    out = []
    for path in paths:
        with open(path, 'rb') as f:
            data = f.read()
        small = zlib.compress(data, 9)
        out.append((len(data), hashlib.sha256(data).digest(), small if len(small) < len(data) else data))
    return out


def pack(entries, target, jobs=4, quiet=False):
    """Writes `entries` to `target`; gives (rows, bytes before, bytes now)."""
    if not entries:
        raise Problem('There are no graphics programs in this folder.')
    if len(entries) > MOST_ROWS:
        raise Problem(f'{len(entries)} files are more than the app reads ({MOST_ROWS}).')
    os.makedirs(os.path.dirname(target), exist_ok=True)
    rows, places, before, told = [], {}, 0, time.monotonic()
    groups = [entries[i:i + 64] for i in range(0, len(entries), 64)]
    with open(target + '.new', 'wb') as out, concurrent.futures.ProcessPoolExecutor(jobs) as pool:
        at = 16 + 48 * len(entries)
        out.seek(at)
        for group, packed in zip(groups, pool.map(squeeze, [[path for _, path in g] for g in groups])):
            for (key, path), (size, digest, data) in zip(group, packed):
                if not 0 < size <= MOST_BYTES:
                    raise Problem(f'{path} has {size} bytes: it is damaged. Make it again.')
                if digest not in places:
                    places[digest] = at, len(data)
                    out.write(data)
                    at += len(data)
                rows.append(struct.pack('<32sQII', bytes.fromhex(key), *places[digest], size))
                before += size
            if not quiet and time.monotonic() - told > 10:
                told = time.monotonic()
                print(f'{len(rows)} of {len(entries)}, {before / 1e9:.1f} GB read', flush=True)
        rows = b''.join(rows)
        out.seek(0)
        out.write(b'BMCACHE1' + struct.pack('<II', len(entries), zlib.crc32(rows)) + rows)
        out.flush()
        os.fsync(out.fileno())
    os.replace(target + '.new', target)
    return len(entries), before, at


def read(path):
    """{key: bytes} of a pack, as the app would find them."""
    with open(path, 'rb') as f:
        data = f.read()
    count, crc = struct.unpack_from('<II', data, 8)
    rows = data[16:16 + 48 * count]
    if data[:8] != b'BMCACHE1' or zlib.crc32(rows) != crc:
        raise Problem(f'{path} is damaged.')
    out = {}
    for key, at, stored, size in struct.iter_unpack('<32sQII', rows):
        piece = data[at:at + stored]
        out[key.hex()] = piece if stored == size else zlib.decompress(piece)
    return out


def main(argv=None):
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('libraries')
    p.add_argument('--translations')
    p.add_argument('--to', required=True)
    p.add_argument('--jobs', type=int, default=4)
    a = p.parse_args(argv)
    try:
        home = os.path.join(a.to, 'library-cache')
        if not os.path.isfile(os.path.join(a.libraries, 'PREBUILT')):
            raise Problem(f'PREBUILT is missing in {a.libraries}: this is not the folder with the Metal libraries.')
        work = [(libraries(a.libraries), home)]
        if a.translations:
            translator = os.path.basename(os.path.normpath(a.translations))
            if not TRANSLATOR.fullmatch(translator):
                raise Problem(f'{a.translations} is not named after a translator (16 letters and digits).')
            work.append((translations(a.translations), os.path.join(a.to, 'translations', translator)))
        for entries, folder in work:
            rows, before, now = pack(entries, os.path.join(folder, NAME), max(1, a.jobs))
            print(f'{folder}: {rows} programs, {before / 1e9:.2f} GB, now {now / 1e9:.2f} GB')
        shutil.copyfile(os.path.join(a.libraries, 'PREBUILT'), os.path.join(home, 'PREBUILT'))
        for name in LISTS:
            source = os.path.join(a.libraries, 'compile-once', name)
            if os.path.isfile(source):
                os.makedirs(os.path.join(home, 'compile-once'), exist_ok=True)
                shutil.copyfile(source, os.path.join(home, 'compile-once', name))
        print(f'Done. Now: make_set.py ... --graphics "{a.to}"')
        return 0
    except Problem as e:
        print(f'\nThis does not work yet:\n{e}', file=sys.stderr)
        return 1


if __name__ == '__main__':
    sys.exit(main())
