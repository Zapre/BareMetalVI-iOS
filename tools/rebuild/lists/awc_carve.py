"""Carve AWC containers out of an archive region (header layout per vgmstream's awc.c: flags 0x00010000 =
u16 tag start per stream, 0x00200000 = base hash + one per stream, then u32 stream infos (3-bit tag
count, 29-bit id), then u64 tags (8-bit type, 28-bit size, 28-bit offset)). The file size is the end of
its furthest tag. usage: python -I awc_carve.py ARCHIVE START_MB LEN_MB OUT_DIR [MAX]"""
import os, struct, sys


def awc_size(d, i):
    flags, entries = struct.unpack_from('<II', d, i + 4)
    if (flags & 0xFF00FFFF) != 0xFF000001 or not 1 <= entries <= 4096:
        return None
    off = i + 0x10
    if flags & 0x00010000:
        off += 2 * entries
    if flags & 0x00200000:
        off += 4 + 4 * entries
    infos = struct.unpack_from(f'<{entries}I', d, off)
    off += 4 * entries
    ntags = sum(x >> 29 for x in infos)
    end = 0
    for k in range(ntags):
        t = struct.unpack_from('<Q', d, off + 8 * k)[0]
        end = max(end, (t & 0x0FFFFFFF) + ((t >> 28) & 0x0FFFFFFF))
    return end if end > 0 else None


if __name__ == '__main__':
    path, start, length, out = sys.argv[1], int(sys.argv[2]) << 20, int(sys.argv[3]) << 20, sys.argv[4]
    mx = int(sys.argv[5]) if len(sys.argv) > 5 else 10 ** 9
    os.makedirs(out, exist_ok=True)
    with open(path, 'rb') as f:
        f.seek(start)
        d = f.read(length + (64 << 20))
    i = d.find(b'ADAT')
    n = 0
    while 0 <= i < length and n < mx:
        try:
            sz = awc_size(d, i)
        except struct.error:
            sz = None
        if sz and i + sz <= len(d):
            open(os.path.join(out, f'awc_{start + i:010x}.awc'), 'wb').write(d[i:i + sz])
            n += 1
            i = d.find(b'ADAT', i + sz)
        else:
            i = d.find(b'ADAT', i + 4)
    print(n, 'AWC files carved')
