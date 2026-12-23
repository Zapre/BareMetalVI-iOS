#!/usr/bin/env python3
"""Checks a film file against what it was made from, with code other than the packer's.

    python -B tools/films/check_pack.py films.bin --converted DIR --index clips.json --game GAME --ffmpeg ffmpeg.exe

For every clip: the pictures' units are, one by one, the packets FFmpeg finds in the converted file (length, checksum,
key frames); the sound clip has the original's header, key frames and sound packets, and so its length in frames, its
rate and its tracks; the range it stands for in the archive is the clip's and holds nothing else.
Reads only. The last line is `ok` or `FAILED`.
"""
import argparse
import json
import os
import struct
import subprocess
import sys
import zlib
from concurrent.futures import ThreadPoolExecutor


def packets(ffmpeg, path, stream):
    """(length, Adler-32 the way FFmpeg has it, key) of every packet."""
    r = subprocess.run([ffmpeg, "-v", "error", "-i", path, "-map", f"0:v:{stream}", "-c", "copy", "-f", "framecrc", "-"],
                       capture_output=True, text=True, timeout=300, check=True)
    out = []
    for line in r.stdout.splitlines():
        if line.startswith("#"):
            continue
        f = [x.strip() for x in line.split(",")]
        flags = next((x for x in f[6:] if x.startswith("F=")), "F=0x1")
        out.append((int(f[4]), int(f[5], 16), int(flags[2:], 16) & 1))
    return out


def sound_packets(d):
    frames, tracks = struct.unpack_from("<I", d, 8)[0], struct.unpack_from("<I", d, 40)[0]
    table = struct.unpack_from(f"<{frames + 1}I", d, 48 + 12 * tracks)
    out = []
    for i in range(frames):
        at = table[i] & ~1
        for _ in range(tracks):
            n = 4 + struct.unpack_from("<I", d, at)[0]
            out.append(d[at:at + n])
            at += n
        assert at <= table[i + 1] & ~1
    return [t & 1 for t in table[:frames]], out


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument("films")
    for name in ("converted", "index", "game", "ffmpeg"):
        p.add_argument("--" + name, required=True)
    a = p.parse_args()
    clips = {(c["archive"], c["offset"]): c for c in json.load(open(a.index, encoding="utf-8"))}
    f = open(a.films, "rb")
    magic, version, count, index_at, index_len, crc, archives, length = struct.unpack("<8sIIQQIIQ", f.read(48))
    f.seek(index_at)
    index = f.read(index_len)
    bad = []
    if magic != b"BMFILMS1" or version != 2 or zlib.crc32(index) != crc or f.seek(0, 2) != length:
        bad.append("the header or the index")
    names = [index[64 * i:64 * i + 64].rstrip(b"\0").decode() for i in range(archives)]
    files = [open(f"{a.game}/{n}", "rb") for n in names]
    short = [n.split("/")[-1].removesuffix(".rpf") for n in names]
    seen = 0

    def one(i):
        r = struct.unpack_from("<II4Q10I2Q8I", index, 64 * archives + 128 * i)
        archive, matte, start, end, size, sound_at, sound_len, sound_crc = r[:8]
        shape, coded, second, places = r[8:13], r[13:15], r[15], r[16:18]
        c = clips[short[archive], start]
        converted = next(p for d in a.converted.split(";") for p in [f"{d}/{c['name']}.mkv"] if os.path.exists(p))
        matte &= 1
        with open(a.films, "rb") as g, open(f"{a.game}/{names[archive]}", "rb") as o:
            o.seek(start)
            d = o.read(end - start)
            g.seek(sound_at)
            s = g.read(sound_len)
            wrong = []
            if size != c["size"] or any(d[size:]):
                wrong.append("range")
            if shape != (c["width"], c["height"], c["frames"], c["rate"], c["div"]):
                wrong.append("shape")
            tracks = c["tracks"]
            # the header but for the clip's length and that of its largest frame
            if d[:4] + d[8:12] + d[16:48 + 12 * tracks] != s[:4] + s[8:12] + s[16:48 + 12 * tracks]:
                wrong.append("header")
            if zlib.crc32(s) != sound_crc or sound_packets(d[:size]) != sound_packets(s):
                wrong.append("sound")
            n = 0
            for k in range(1 + matte):
                g.seek(places[k])
                config = struct.unpack("<I", g.read(4))[0]
                g.read(config + -config % 4)
                table = struct.unpack(f"<{2 * c['frames']}I", g.read(8 * c["frames"]))
                units = []
                for j in range(c["frames"]):
                    unit = g.read(table[2 * j] & 0x7FFFFFFF)
                    # (FFmpeg starts this sum at 0)
                    units.append((len(unit), zlib.adler32(unit, 0), table[2 * j] >> 31))
                    if zlib.crc32(unit) != table[2 * j + 1]:
                        wrong.append(f"checksum of unit {j}")
                n += len(units)
                if units != packets(a.ffmpeg, converted, k):
                    wrong.append(f"pictures of stream {k}")
        return c["name"], wrong, n

    with ThreadPoolExecutor(2) as pool:
        for name, wrong, n in pool.map(one, range(count)):
            seen += n
            if wrong:
                bad.append(f"{name}: {', '.join(wrong)}")
    missing = len(clips) - count
    for b in bad[:20]:
        print(b)
    print(f"{count} clips, {seen} pictures, {missing} clips of the list are not in the file")
    print("FAILED" if bad else "ok")
    return bool(bad)


if __name__ == "__main__":
    sys.exit(main())
