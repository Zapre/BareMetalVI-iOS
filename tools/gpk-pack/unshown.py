#!/usr/bin/env python3
"""The list of streams that need not be read, for `BAREMETAL_PACK_UNSHOWN` (crates/baremetal-hle/src/modules/gpk/unshown.rs).

    python -I tools/gpk-pack/unshown.py <folder of finished packs> <gpk-unshown.bin>

The packs are those `repack.py` made for `BAREMETAL_TEXTURE_DROP_TOP_MIP=2,retained`: they leave out the texture levels
that setting never shows (rows DROPPED and LOSSY of TOUCH bytes; a DROPPED row without that mark is a level that is
shown, made again from the one below). The list lets a host treat its old packs of the same archives the same
way. It goes into the host's pack folder. It says where things lie in the user's own files: keep it out of the repository.
"""
import os
import struct
import sys
import zlib

DROPPED, LOSSY, TOUCH = 2, 1, 16  # as in repack.py


def dropped(path):
    """(size of the original, [(offset, stored size), ...] of the rows this pack leaves out, in order)"""
    with open(path, "rb") as f:
        magic, version, size, rows, _, at = struct.unpack("<4sIQIIQ", f.read(32))
        if magic != b"GPK2" or version not in (2, 3):
            raise SystemExit(f"{path}: not a pack")
        f.seek(at)
        table = f.read(32 * rows)
    if len(table) != 32 * rows:
        raise SystemExit(f"{path}: cut short")
    return size, [
        (o, n) for o, n, d, _, _, codec, flags, _ in struct.iter_unpack("<QIIQIBBH", table) if codec == DROPPED and flags & LOSSY and d == TOUCH
    ]


def build(archives):
    """The file for {name: (size of the original, [(offset, stored size), ...])}."""
    out = bytearray(struct.pack("<4sII", b"GPKU", 1, len(archives)))
    for name, (size, streams) in sorted(archives.items()):
        if any(o % 256 or o >> 40 for o, _ in streams):
            raise SystemExit(f"{name}: a stream that does not begin on 256 bytes, or lies past 1 TiB")
        text = name.encode()
        out += struct.pack("<H", len(text)) + text + struct.pack("<QI", size, len(streams))
        for offset, stored in sorted(streams):
            out += struct.pack("<II", offset >> 8, stored)
    return bytes(out + struct.pack("<I", zlib.crc32(out)))


def main(folder, target):
    archives = {}
    for below, _, files in os.walk(folder):
        for file in files:
            if file.endswith(".gpk"):
                path = os.path.join(below, file)
                size, streams = dropped(path)
                if streams:
                    archives[os.path.relpath(path, folder).replace(os.sep, "/")[: -len(".gpk")]] = size, streams
    data = build(archives)
    with open(target, "wb") as f:
        f.write(data)
    count = sum(len(s) for _, s in archives.values())
    stored = sum(n for _, s in archives.values() for _, n in s)
    print(f"{len(archives)} archives, {count} streams ({stored / 1e9:.2f} GB stored); {len(data)} bytes")


if __name__ == "__main__":
    if len(sys.argv) != 3:
        raise SystemExit(__doc__)
    main(*sys.argv[1:])
