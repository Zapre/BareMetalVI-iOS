#!/usr/bin/env python3
"""Packs converted films (AV1 in Matroska, one file a clip) into the one file the app plays them from.

    python -B tools/films/pack_films.py --converted DIR --index clips.json --game GAME --ffmpeg ffmpeg.exe --out films.bin
                                      [--only NAME,..]

GAME is the folder of the original game (only read). clips.json lists the clips: name, archive (a key of ARCHIVES), offset, size, width, height, frames, rate, div, tracks, flags. DIR holds NAME.mkv for each of them (more than one DIR,
with ";" between them: the first that has it counts), and NAME.json beside it if convert.py made it.
The output is new or the run stops: nothing is replaced.

What the file holds for a clip (docs/films.md):
  - the "sound clip": the clip's own header, track list and sound packets, bit for bit, with 8 bytes in place of each
    picture. The title's own film library opens and plays it, so time, sound, jumps and loops are its work as before;
  - the pictures: the AV1 units of the converted clip, one a frame, and a second stream with the matte if it has one;
  - a checksum of the third picture as FFmpeg decodes it. Every AV1 decoder must give the same samples, so the app
    can tell on the spot whether the phone's does.
The numbers in the file are little-endian. The output of a run depends on its inputs alone.
"""
import argparse
import json
import os
import struct
import subprocess
import sys
import zlib
from concurrent.futures import ThreadPoolExecutor

ARCHIVES = {
    "movies": "movies.rpf",
    "story000": "pack/story000/story000.rpf",
    "core_restofworld": "pack/core_restofworld/core_restofworld.rpf",
    "story000_restofworld": "pack/story000_restofworld/story000_restofworld.rpf",
}
MAGIC, VERSION = b"BMFILMS1", 2
HEADER, NAME, RECORD = 64, 64, 128
# The picture whose samples the app checks (the last one of a shorter clip).
CHECKED = 2
PAGE = 4096
ALPHA = 0x10_0000
ID = {
    "segment": 0x18538067, "tracks": 0x1654AE6B, "entry": 0xAE, "number": 0xD7, "kind": 0x83, "codec": 0x86,
    "private": 0x63A2, "video": 0xE0, "width": 0xB0, "height": 0xBA, "cluster": 0x1F43B675, "simple": 0xA3,
    "group": 0xA0, "block": 0xA1, "reference": 0xFB, "compression": 0x6D80,
}


class Bad(Exception):
    pass


def need(ok, why):
    if not ok:
        raise Bad(why)


# --- Matroska: as much of it as the converter's files use

def number(d, at, marker):
    """A variable-length number at `at`: (value, next place). With `marker` its length bits stay in (element names)."""
    first = d[at]
    need(first, "a Matroska number of no known length")
    n = 9 - first.bit_length()
    v = int.from_bytes(d[at:at + n], "big")
    return (v if marker else v & ((1 << 7 * n) - 1)), at + n


def elements(d, at, end):
    while at < end:
        name, at = number(d, at, True)
        size_at = at
        size, at = number(d, at, False)
        need(size != (1 << 7 * (at - size_at)) - 1, "a Matroska element of unknown size")
        need(at + size <= end, "a Matroska element runs past its parent")
        yield name, at, at + size
        at += size


def streams(d):
    """The video streams of a file: [{codec, private, width, height, units: [(key, bytes)]}] in the file's order."""
    found, segment = [], next((e for e in elements(d, 0, len(d)) if e[0] == ID["segment"]), None)
    need(segment, "no Matroska segment")

    def block(at, end, key):
        track, at = number(d, at, False)
        flags = d[at + 2]
        need(flags & 0x06 == 0, "laced Matroska blocks")
        for s in found:
            if s["number"] == track:
                s["units"].append((bool(flags & 0x80) if key is None else key, d[at + 3:end]))

    for name, at, end in elements(d, segment[1], segment[2]):
        if name == ID["tracks"]:
            for kind, a, b in elements(d, at, end):
                if kind != ID["entry"]:
                    continue
                t = {n: (x, y) for n, x, y in elements(d, a, b)}
                uint = lambda k, of=t: int.from_bytes(d[of[ID[k]][0]:of[ID[k]][1]], "big")
                if uint("kind") != 1:
                    continue
                need(ID["compression"] not in t, "a compressed Matroska track")
                v = {n: (x, y) for n, x, y in elements(d, *t[ID["video"]])}
                found.append(dict(number=uint("number"), codec=d[slice(*t[ID["codec"]])], units=[],
                                  private=d[slice(*t[ID["private"]])], width=uint("width", v), height=uint("height", v)))
        elif name == ID["cluster"]:
            for kind, a, b in elements(d, at, end):
                if kind == ID["simple"]:
                    block(a, b, None)
                elif kind == ID["group"]:
                    parts = list(elements(d, a, b))
                    key = not any(n == ID["reference"] for n, _, _ in parts)
                    for n, x, y in parts:
                        if n == ID["block"]:
                            block(x, y, key)
    return found


# --- the title's clips

def sound_clip(d, e, taken):
    """The clip `d` with 8 bytes in place of every picture; and where its second frame starts.

    The first frame has some more where that is needed to have the second at a place no other clip of this size and
    length has it (`taken`): the app knows a clip by what the library has read of it."""
    need(d[:4] in (b"KB2j", b"KB2n"), "not a clip of a known revision")
    head = struct.unpack_from("<10I", d, 4)
    need(head[0] + 8 == len(d), "the clip's size is not the one in its header")
    frames, width, height, rate, div, flags, tracks = head[1], *head[4:10]
    for k, v in dict(frames=frames, width=width, height=height, rate=rate, div=div, flags=flags, tracks=tracks).items():
        need(e[k] == v, f"{k} is {v} in the clip and {e[k]} in the list")
    base = 48 + 12 * tracks
    table = struct.unpack_from(f"<{frames + 1}I", d, base)
    out = bytearray(d[:base + 4 * (frames + 1)])
    need(table[0] & ~1 == len(out) and table[frames] & ~1 == len(d), "the first or last frame is not where it should be")
    places, largest = [], 0
    for i in range(frames):
        start = at = table[i] & ~1
        end = table[i + 1] & ~1
        for _ in range(tracks):
            need(at + 4 <= end, "a sound packet outside its frame")
            at += 4 + struct.unpack_from("<I", d, at)[0]
        need(at <= end, "a sound packet outside its frame")
        places.append(len(out) | table[i] & 1)
        size = at - start + 8
        size += -size % 4
        while i == 0 and (width, height, frames, len(out) + size) in taken:
            size += 4
        out += d[start:at]
        out += bytes(size - (at - start))
        largest = max(largest, size)
    places.append(len(out))
    taken.add((width, height, frames, places[1] & ~1))
    struct.pack_into(f"<{frames + 1}I", out, base, *places)
    struct.pack_into("<I", out, 4, len(out) - 8)
    struct.pack_into("<I", out, 12, largest)
    return bytes(out), places[1] & ~1


def stream_block(s, frames):
    """config length, config, then a length (highest bit: a key frame) and a CRC-32 for each unit; and the units."""
    need(s["codec"].rstrip(b"\0") == b"V_AV1", f"codec {s['codec']!r}")
    need(len(s["units"]) == frames, f"{len(s['units'])} units for {frames} frames")
    need(s["units"][0][0], "the first unit is no key frame")
    config = s["private"]
    need(4 <= len(config) < 4096 and config[0] == 0x81, "no AV1 configuration")
    out = bytearray(struct.pack("<I", len(config)) + config + bytes(-len(config) % 4))
    for key, unit in s["units"]:
        need(0 < len(unit) < 1 << 28, "a unit of no bytes")
        out += struct.pack("<II", len(unit) | key << 31, zlib.crc32(unit))
    return bytes(out), b"".join(u for _, u in s["units"])


def decoded(ffmpeg, path, stream, frame, width, height):
    """CRC-32 of a picture's samples: 10 bits in the upper ones of 16, luma, then pairs of blue and red difference."""
    r = subprocess.run([ffmpeg, "-v", "error", "-threads", "1", "-i", path, "-map", f"0:v:{stream}", "-vf",
                        f"select=eq(n\\,{frame}),format=p010le", "-frames:v", "1", "-f", "rawvideo", "-"],
                       capture_output=True, timeout=120)
    size = 2 * width * height + 4 * ((width + 1) // 2) * ((height + 1) // 2)
    need(len(r.stdout) == size, f"FFmpeg decodes {len(r.stdout)} bytes of picture {frame} for {size}")
    return zlib.crc32(r.stdout)


def converted(args, name):
    path = next((p for d in args.converted.split(";") for p in [os.path.join(d, name + ".mkv")] if os.path.exists(p)), None)
    need(path, "not converted")
    return path


def matrices(path, c):
    """How many times the colours went from BT.601 to BT.709: 0 for convert.py's. The converter before it (10 Dec 2026)
    did it twice to clips it searched on as a whole, which FFmpeg did behind its back, and once to the others."""
    note = path[:-4] + ".json"
    if os.path.exists(note):
        return json.load(open(note, encoding="utf-8"))["matrices"]
    return 2 if c["frames"] * c["width"] * c["height"] <= 400 * 1920 * 1080 else 1


def pack(args):
    clips = json.load(open(args.index, encoding="utf-8"))
    only = set(args.only.split(",")) if args.only else None
    clips = [c for c in clips if not only or c["name"] in only]
    used = [a for a in ARCHIVES if any(c["archive"] == a for c in clips)]
    order = {a: i for i, a in enumerate(used)}
    clips = sorted(clips, key=lambda c: (order[c["archive"]], c["offset"]))
    files = {a: open(os.path.join(args.game, p), "rb") for a, p in ARCHIVES.items() if a in used}
    records, left, taken, totals = [], [], set(), dict(original=0, sound=0, pictures=0)

    def pictures(c):
        """Both streams' checksums; an error if FFmpeg cannot decode them."""
        try:
            path = converted(args, c["name"])
            video = streams(open(path, "rb").read())
            at = min(CHECKED, c["frames"] - 1)
            return [decoded(args.ffmpeg, path, k, at, s["width"], s["height"]) for k, s in enumerate(video)]
        except (Bad, subprocess.TimeoutExpired) as e:
            return str(e)

    with open(args.out, "xb") as out, ThreadPoolExecutor(2) as pool:
        out.write(bytes(HEADER))

        def put(b):
            out.write(bytes(-out.tell() % 8))
            at = out.tell()
            out.write(b)
            return at

        for i, (c, checks) in enumerate(zip(clips, pool.map(pictures, clips))):
            try:
                need(not isinstance(checks, str), checks)
                path = converted(args, c["name"])
                times = matrices(path, c)
                f = files[c["archive"]]
                f.seek(c["offset"])
                d = f.read(c["size"])
                end = c["offset"] + c["size"]
                pad = f.read(-end % PAGE)
                end += 0 if any(pad) else len(pad)
                sound, second = sound_clip(d, c, taken)
                video = streams(open(path, "rb").read())
                alpha = bool(c["flags"] & ALPHA)
                need(len(video) == 1 + alpha, f"{len(video)} video streams")
                size = (video[0]["width"], video[0]["height"])
                need(all((s["width"], s["height"]) == size for s in video), "streams of two sizes")
                need(len(sound) <= end - c["offset"], "the sound clip is longer than the clip")
                blocks = [stream_block(s, c["frames"]) for s in video]
            except Bad as e:
                left.append((c["name"], str(e)))
                continue
            sound_at = put(sound)
            at = []
            for table, units in blocks:
                at.append((put(table + units), len(table), zlib.crc32(table)))
            if len(at) == 1:
                at.append((0, 0, 0))
            records.append(struct.pack(
                "<IIQQQQIIIIIIIIIIQQIIIIIIII", order[c["archive"]], int(alpha) | times << 1, c["offset"], end, c["size"],
                sound_at, len(sound), zlib.crc32(sound), c["width"], c["height"], c["frames"], c["rate"], c["div"],
                *size, second, at[0][0], at[1][0], at[0][1], at[0][2], at[1][1], at[1][2], zlib.crc32(d[:PAGE]), c["tracks"], *(checks + [0])[:2]))
            need(len(records[-1]) == RECORD, "record size")
            totals["original"] += c["size"]
            totals["sound"] += len(sound)
            totals["pictures"] += sum(len(t) + len(u) for t, u in blocks)
            if i % 100 == 99:
                print(f"{i + 1} of {len(clips)} clips", flush=True)
        seen = [struct.unpack_from("<III", r, 48) + struct.unpack_from("<I", r, 76) for r in records]
        need(len(set(seen)) == len(seen), "two clips look the same to the app")
        index = b"".join(p.encode().ljust(NAME, b"\0") for p in (ARCHIVES[a] for a in used)) + b"".join(records)
        index_at = put(index)
        length = out.tell()
        out.seek(0)
        out.write(MAGIC + struct.pack("<IIQQIIQ", VERSION, len(records), index_at, len(index), zlib.crc32(index), len(used), length))
    print(json.dumps(dict(clips=len(records), bytes=length, **totals, left_as_they_are=left)))
    return 0


if __name__ == "__main__":
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ("converted", "index", "game", "ffmpeg", "out"):
        p.add_argument("--" + name, required=True)
    p.add_argument("--only")
    sys.exit(pack(p.parse_args()))
