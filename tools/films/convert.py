#!/usr/bin/env python3
"""Converts clips of the title to AV1 (10 bits, at most 1280x720 either way) from the picture planes its own film
library decodes, for pack_films.py.

    python -B tools/films/convert.py --index clips.json --game GAME --library Bink2Scarlett.dll --ffmpeg ffmpeg.exe \\
                                     --out DIR [--crf crf.json] [--only NAME,..] [--minutes M]

The planes go to the encoder as they are, but for the range (limited, 10 bits) and the size: no change of matrix, which
costs precision, and time on the phone. The matte keeps its full range. `crf.json`: {name: [crf, crf of the matte]};
a clip that is not in it gets 38 and 24. Each clip becomes DIR/NAME.mkv, with DIR/NAME.json to say what was done
(`"matrices": 0`: how many times its colours went from BT.601 to BT.709). Clips that are there already are skipped, so
the run can be ended and begun again. The game's folder is only read. Two encoder threads.
"""
import argparse
import ctypes as C
import json
import os
import struct
import subprocess
import sys
import threading
import time

ARCHIVES = {
    "movies": "movies.rpf",
    "story000": "pack/story000/story000.rpf",
    "core_restofworld": "pack/core_restofworld/core_restofworld.rpf",
    "story000_restofworld": "pack/story000_restofworld/story000_restofworld.rpf",
}
ALPHA = 0x10_0000


def coded_size(w, h):
    f = min(1.0, 1280 / max(w, h), 720 / min(w, h))
    return (w, h) if f >= 1 else tuple(max(2, round(v * f / 2) * 2) for v in (w, h))


class Library:
    """The film library, with a clip in memory as its file."""

    def __init__(self, path):
        os.add_dll_directory(os.path.dirname(os.path.abspath(path)))
        self.dll = C.WinDLL(os.path.abspath(path))
        self.data, self.at = b"", 0
        slot = C.POINTER(C.c_uint64)

        @C.CFUNCTYPE(C.c_int32, slot, C.c_char_p, slot)
        def opened(s, name, size):
            s[0], self.at = 1, 0
            return 1

        @C.CFUNCTYPE(C.c_uint64, slot, C.c_void_p, C.c_uint64)
        def read(s, to, n):
            part = self.data[self.at:self.at + n]
            C.memmove(to, part, len(part))
            self.at += len(part)
            return len(part)

        @C.CFUNCTYPE(None, slot, C.c_uint64)
        def seek(s, at):
            self.at = at

        @C.CFUNCTYPE(None, slot)
        def closed(s):
            pass

        self.keep = (opened, read, seek, closed)
        self.does("BinkSetOSFileCallbacks", None, *(C.cast(f, C.c_void_p) for f in self.keep))
        self.does("BinkSetSoundTrack", C.c_int32, C.c_uint32(0), C.c_void_p())

    def does(self, name, result, *args):
        f = getattr(self.dll, name)
        f.restype = result
        return f(*args)

    def frames(self, data):
        """The planes of every frame, without what the library adds at the right and below: Y, blue, red, matte."""
        self.data = data
        film = self.does("BinkOpen", C.c_void_p, C.c_char_p(b"clip"), C.c_uint32(0x4000 | 0x440 | ALPHA))
        if not film:
            raise RuntimeError("the library does not open the clip")
        h = C.c_void_p(film)
        w, height, count = (C.c_uint32 * 3).from_address(film)
        info = (C.c_uint32 * 128)()
        self.does("BinkGetFrameBuffersInfo", None, h, info)
        planes = {}
        for b in range(info[0]):
            for p in range(5):
                at = 6 + 20 * b + 4 * p
                if info[at + 2]:
                    stride, rows = (info[1], info[2]) if p in (0, 3, 4) else (info[3], info[4])
                    memory = C.create_string_buffer(stride * rows + 64)
                    start = -C.addressof(memory) % 64
                    C.cast(C.byref(info, 4 * at), C.POINTER(C.c_uint64))[0] = C.addressof(memory) + start
                    info[at + 3] = stride
                    planes[b, p] = memory, start, stride
        self.does("BinkRegisterFrameBuffers", None, h, info)
        half = (w + 1) // 2, (height + 1) // 2
        try:
            for i in range(count):
                self.does("BinkDoFrame", C.c_int32, h)
                out = []
                for p, (pw, ph) in ((0, (w, height)), (2, half), (1, half), (3, (w, height))):
                    if (info[5], p) in planes:
                        memory, start, stride = planes[info[5], p]
                        raw = memoryview(memory)[start:start + stride * ph]
                        out.append(raw if stride == pw else b"".join(raw[y * stride:y * stride + pw] for y in range(ph)))
                yield out
                self.does("BinkNextFrame", None, h)
        finally:
            self.does("BinkClose", None, h)


def encoder(ffmpeg, size, coded, pixels, rate, crf, matte, out):
    w, h = size
    key = max(1, round(10 * rate[0] / rate[1]))
    limits = "in_range=pc:out_range=pc" if matte else "in_range=pc:out_range=tv"
    # (both ends of the scaler and the encoder are told the same matrix: nothing may change it on the way)
    colour = "" if matte else ":in_color_matrix=smpte170m:out_color_matrix=smpte170m"
    shape = f"scale={coded[0]}:{coded[1]}:{limits}{colour}:flags=lanczos+accurate_rnd+full_chroma_int,format=yuv420p10le"
    shape += ",setparams=range=pc" if matte else ",setparams=range=tv:colorspace=smpte170m"
    tags = ["-color_range", "pc"] if matte else ["-color_range", "tv", "-colorspace", "smpte170m"]
    return subprocess.Popen(
        [ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-n", "-f", "rawvideo", "-pix_fmt", pixels, "-color_range", "pc",
         *([] if matte else ["-colorspace", "smpte170m"]), "-s", f"{w}x{h}", "-framerate", f"{rate[0]}/{rate[1]}", "-i", "-",
         "-vf", shape, "-c:v", "libsvtav1", "-preset", "5", "-crf", str(crf), "-g", str(key), "-svtav1-params",
         "tune=0:enable-qm=1:qm-min=0:lp=2", *tags, "-f", "ivf", out], stdin=subprocess.PIPE)


def convert(args, library, c, crf):
    w, h = c["width"], c["height"]
    size, coded, rate = (w, h), coded_size(w, h), (c["rate"], c["div"])
    with open(os.path.join(args.game, ARCHIVES[c["archive"]]), "rb") as f:
        f.seek(c["offset"])
        data = f.read(c["size"])
    base = os.path.join(args.out, c["name"])
    parts = [f"{base}.{os.getpid()}.{k}.ivf" for k in range(1 + bool(c["flags"] & ALPHA))]
    started = time.time()
    runs = [encoder(args.ffmpeg, size, coded, "yuv420p", rate, crf[0], False, parts[0])]
    if len(parts) > 1:
        runs.append(encoder(args.ffmpeg, size, coded, "gray", rate, crf[1], True, parts[1]))
    try:
        frames = 0
        for planes in library.frames(data):
            for plane in planes[:3]:
                runs[0].stdin.write(plane)
            if len(runs) > 1:
                runs[1].stdin.write(planes[3])
            frames += 1
        for r in runs:
            r.stdin.close()
        if any(r.wait(timeout=600) for r in runs) or frames != c["frames"]:
            raise RuntimeError(f"the encoder failed, or {frames} frames for {c['frames']}")
        whole = f"{base}.{os.getpid()}.mkv"
        inputs = [x for p in parts for x in ("-i", p)]
        maps = [x for k in range(len(parts)) for x in ("-map", f"{k}:v")]
        subprocess.run([args.ffmpeg, "-hide_banner", "-loglevel", "error", "-nostdin", "-n", *inputs, *maps, "-c", "copy", whole],
                       check=True, timeout=600)
        length = os.path.getsize(whole)
        with open(base + ".json", "w", encoding="utf-8") as f:
            json.dump(dict(matrices=0, crf=crf, bytes=length, seconds=round(time.time() - started, 1)), f)
        os.replace(whole, base + ".mkv")
        return length
    finally:
        for r in runs:
            if r.poll() is None:
                r.kill()
        for p in parts:
            if os.path.exists(p):
                os.remove(p)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for name in ("index", "game", "library", "ffmpeg", "out"):
        p.add_argument("--" + name, required=True)
    p.add_argument("--crf")
    p.add_argument("--only")
    p.add_argument("--minutes", type=float, default=1e9)
    args = p.parse_args()
    clips = json.load(open(args.index, encoding="utf-8"))
    crfs = json.load(open(args.crf, encoding="utf-8")) if args.crf else {}
    if args.only:
        order = {n: i for i, n in enumerate(args.only.split(","))}
        clips = sorted((c for c in clips if c["name"] in order), key=lambda c: order[c["name"]])
    os.makedirs(args.out, exist_ok=True)
    library, end, failed = Library(args.library), time.time() + 60 * args.minutes, 0
    for c in clips:
        if os.path.exists(os.path.join(args.out, c["name"] + ".mkv")):
            continue
        if time.time() > end:
            print("the time is over")
            break
        started = time.time()
        try:
            length = convert(args, library, c, crfs.get(c["name"], [38, 24]))
            print(f"{c['name']} {c['width']}x{c['height']} {c['frames']} frames {length} bytes in {time.time() - started:.1f} s", flush=True)
        except (RuntimeError, OSError, subprocess.SubprocessError) as e:
            failed += 1
            print(f"{c['name']} FAILED: {e}", flush=True)
    return bool(failed)


if __name__ == "__main__":
    sys.exit(main())
