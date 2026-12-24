"""AWC (RAGE audio wave container) parsing/serialising plus Opus-VBR framing and a ctypes libopus binding.

Layout (this game: little-endian 'ADAT', per vgmstream's awc.c / awc_streamfile.h):
  0x00 'ADAT', u32 flags (0xFF00xx01; 0x00010000 = u16 tag-start per stream, 0x00200000 = base hash + one per
  stream, 0x00040000 multichannel), u32 entries, u32 header size, [u16 tag start * entries], [u32 base hash +
  u32 hash * entries], u32 info * entries (3-bit tag count, 29-bit id), u64 tag * total (8-bit type, 28-bit size,
  28-bit offset), then the tag payloads.
Opus VBR data: 0x800-byte frames, each a run of u16-length-prefixed Opus packets then zero padding.
sfx (tag 0x76 'format2'): data tag = frames; seek table 0xA3 = u32 cumulative sample (all channels) at the start
  of every frame, plus a final entry = total decoded samples.
music (tag 0x48 'streamformat' on stream id 0): u32 block count, u32 block size, u32 streams, 0x10-byte stream
  headers (u32 hash, u32 samples*ch, s16 headroom, u16 rate, u8 codec, u8 channels, u16); data tag = blocks of
  `block size` bytes (the last one cut to its used size): per-stream 0x18-byte infos (s32 -1, u32 frames,
  u32 skip, u32 samples, 0, 0), per-stream u32 seek tables (cumulative global sample of each frame), zero pad to
  0x800, then each stream's frames.  The 0xA3 tag of stream 0 = u32 cumulative sample at each block start.
"""
import ctypes, os, struct

FRAME = 0x800
T_DATA, T_SEEK, T_MUSIC, T_SFX = 0x55, 0xA3, 0x48, 0x76
CODEC_OPUS = 0x0B
CODEC_NAMES = {0x00: 'PCM', 0x01: 'PCMBE', 0x02: 'PCMF?', 0x04: 'IMA', 0x05: 'XMA2', 0x07: 'MPEG', 0x08: 'Vorbis',
               0x0B: 'Opus-VBR', 0x0D: 'Opus-CBR', 0x0F: 'ATRAC9'}


class Tag:
    __slots__ = ('type', 'size', 'off')

    def __init__(self, typ, size, off):
        self.type, self.size, self.off = typ, size, off

    def __repr__(self):
        return f'Tag({self.type:#04x}, off={self.off:#x}, size={self.size:#x})'


class Awc:
    """A parsed AWC.  `streams` = [(info_word, [Tag...])]; payloads are read from `buf` by tag offset."""

    def __init__(self, buf):
        buf = bytes(buf)
        if buf[:4] != b'ADAT':
            raise ValueError('not an ADAT AWC')
        self.buf = buf
        self.flags, self.entries, self.hsize = struct.unpack_from('<III', buf, 4)
        if (self.flags & 0xFF00FFFF) != 0xFF000001:
            raise ValueError(f'unknown flags {self.flags:#x}')
        off = 0x10
        if self.flags & 0x10000:
            off += 2 * self.entries
        if self.flags & 0x200000:
            off += 4 + 4 * self.entries
        self.info_off = off
        infos = struct.unpack_from(f'<{self.entries}I', buf, off)
        off += 4 * self.entries
        self.tag_off = off
        self.streams = []
        for info in infos:
            tags = []
            for _ in range(info >> 29):
                t = struct.unpack_from('<Q', buf, off)[0]
                off += 8
                tags.append(Tag(t >> 56, (t >> 28) & 0xFFFFFFF, t & 0xFFFFFFF))
            self.streams.append((info, tags))
        self.tag_end = off
        self.size = max([self.tag_end] + [t.off + t.size for _, ts in self.streams for t in ts])

    def payload(self, tag):
        return self.buf[tag.off:tag.off + tag.size]

    def find(self, si, typ):
        for t in self.streams[si][1]:
            if t.type == typ:
                return t
        return None

    @property
    def is_music(self):
        return self.entries > 0 and (self.streams[0][0] & 0x1FFFFFFF) == 0 and self.find(0, T_MUSIC) is not None

    # ---- music ----
    def music_header(self):
        p = self.payload(self.find(0, T_MUSIC))
        bc, bsize, ns = struct.unpack_from('<III', p, 0)
        sh = []
        for i in range(ns):
            h, samples, headroom, rate, codec, ch, x = struct.unpack_from('<IIhHBBH', p, 12 + 16 * i)
            sh.append(dict(hash=h, samples=samples, rate=rate, codec=codec, channels=ch))
        return bc, bsize, sh

    # ---- sfx ----
    def sfx_header(self, si):
        t = self.find(si, T_SFX)
        if t is None:
            return None
        p = self.payload(t)
        samples, again = struct.unpack_from('<Ii', p, 0)
        ch = p[0x1d]
        # (`again`: the sample a looping sound goes back to, -1: none; the loop's end is its last sample. Unlike `samples` it
        # counts one channel: it is never above samples / channels, and there the sound before the end comes a second time)
        loop = (again, samples // ch) if ch in (1, 2) and 0 <= again < samples // ch - 2 * 960 else None
        return dict(samples=samples, rate=struct.unpack_from('<H', p, 8)[0], codec=p[0x1c], channels=ch, loop=loop)

    def rebuild(self, new_payloads):
        """Serialise with some payloads replaced: new_payloads = {(stream, tag_index): bytes}.  Payloads keep
        their original order, each at the first offset after the previous one that keeps its original offset
        mod 16 (gaps zero-filled, and checked to be zero in the original).  Header bytes are kept, tag words rewritten."""
        items = []  # (orig_off, orig_size, key)
        for si, (_, tags) in enumerate(self.streams):
            for ti, t in enumerate(tags):
                items.append((t.off, t.size, (si, ti)))
        items.sort()
        out = bytearray(self.buf[:min(self.hsize, items[0][0]) if items else self.hsize])
        placed = {}
        prev_end = len(out)
        for off, size, key in items:
            if off < prev_end:
                raise ValueError(f'overlapping payloads at {off:#x}')
            new_off = len(out) + ((off - len(out)) % 16)   # first spot keeping offset mod 16
            if any(self.buf[prev_end:off]):
                raise ValueError(f'non-zero bytes between payloads before {off:#x}')
            out += b'\0' * (new_off - len(out))
            data = new_payloads.get(key)
            if data is None:
                data = self.buf[off:off + size]
            out += data
            placed[key] = (new_off, len(data))
            prev_end = max(prev_end, off + size)
        # tag words
        k = self.tag_off
        for si, (_, tags) in enumerate(self.streams):
            for ti, t in enumerate(tags):
                no, ns = placed[(si, ti)][:2]
                assert ns < 1 << 28 and no < 1 << 28
                struct.pack_into('<Q', out, k, (t.type << 56) | (ns << 28) | no)
                k += 8
        return bytes(out)


# ---- Opus-VBR 0x800 framing ----
def split_frames(data):
    """Packets of every 0x800 frame: list of lists of bytes."""
    frames = []
    for f in range(0, len(data) - len(data) % FRAME, FRAME):
        pk, pos = [], 0
        while pos <= FRAME - 2:
            n = data[f + pos] | data[f + pos + 1] << 8
            if n == 0:
                break
            if pos + 2 + n > FRAME:
                raise ValueError(f'packet crosses frame at {f + pos:#x}')
            pk.append(data[f + pos + 2:f + pos + 2 + n])
            pos += 2 + n
        frames.append(pk)
    return frames


def pack_frames(packets, slack=2):
    """Greedy packing into 0x800 frames keeping `slack` bytes free at the end of every frame (so a zero length
    always terminates it, like the originals).  Returns (bytes, packets per frame list)."""
    out, counts, cur, n = bytearray(), [], bytearray(), 0
    for p in packets:
        if len(cur) + 2 + len(p) > FRAME - slack:
            out += cur + b'\0' * (FRAME - len(cur)); counts.append(n); cur, n = bytearray(), 0
        cur += struct.pack('<H', len(p)) + p
        n += 1
    if n:
        out += cur + b'\0' * (FRAME - len(cur)); counts.append(n)
    return bytes(out), counts


def toc_samples(p):
    """Samples (at 48 kHz, per channel) of one Opus packet from its TOC."""
    toc = p[0]
    cfg = toc >> 3
    if cfg < 12:
        fs = (480, 960, 1920, 2880)[cfg & 3]
    elif cfg < 16:
        fs = (480, 960)[cfg & 1]
    else:
        fs = (120, 240, 480, 960)[cfg & 3]
    c = toc & 3
    n = 1 if c == 0 else 2 if c in (1, 2) else (p[1] & 0x3F)
    return fs * n


# ---- libopus via ctypes ----
_DLL = None
OPUS_APPLICATION_AUDIO, OPUS_APPLICATION_RESTRICTED_LOWDELAY, OPUS_APPLICATION_VOIP = 2049, 2051, 2048
SIGNAL_VOICE = 3001
SET_BITRATE, SET_VBR, SET_VBR_CONSTRAINT, SET_COMPLEXITY, GET_LOOKAHEAD = 4002, 4006, 4020, 4010, 4027
SET_SIGNAL, SET_BANDWIDTH, SET_LSB_DEPTH = 4024, 4008, 4036
BANDWIDTH_FULLBAND = 1105
OPUS_RESET_STATE = 4028
SET_FORCE_MODE, MODE_CELT_ONLY = 11002, 1002  # opus_private.h; handled by every libopus encoder
SET_PACKET_LOSS_PERC = 4014


def lib():
    global _DLL
    if _DLL is None:
        path = os.environ.get('LIBOPUS', r'D:\port\tools\libopus\opus.dll')
        _DLL = ctypes.CDLL(path)
        _DLL.opus_encoder_create.restype = ctypes.c_void_p
        _DLL.opus_encoder_create.argtypes = [ctypes.c_int32, ctypes.c_int, ctypes.c_int, ctypes.POINTER(ctypes.c_int)]
        _DLL.opus_decoder_create.restype = ctypes.c_void_p
        _DLL.opus_decoder_create.argtypes = [ctypes.c_int32, ctypes.c_int, ctypes.POINTER(ctypes.c_int)]
        _DLL.opus_encode_float.argtypes = [ctypes.c_void_p, ctypes.c_void_p, ctypes.c_int, ctypes.c_char_p, ctypes.c_int32]
        _DLL.opus_decode_float.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_int32, ctypes.c_void_p, ctypes.c_int, ctypes.c_int]
        _DLL.opus_encoder_destroy.argtypes = [ctypes.c_void_p]
        _DLL.opus_decoder_destroy.argtypes = [ctypes.c_void_p]
        _DLL.opus_encoder_ctl.argtypes = [ctypes.c_void_p, ctypes.c_int]
    return _DLL


class Decoder:
    def __init__(self, channels):
        L = lib()
        err = ctypes.c_int()
        self.ch = channels
        self.h = L.opus_decoder_create(48000, channels, ctypes.byref(err))
        if err.value:
            raise RuntimeError(f'opus_decoder_create {err.value}')
        self.buf = (ctypes.c_float * (5760 * channels))()

    def decode(self, packet):
        n = lib().opus_decode_float(self.h, packet, len(packet), self.buf, 5760, 0)
        if n < 0:
            raise ValueError(f'opus decode error {n}')
        return bytes(memoryview(self.buf).cast('B')[:4 * n * self.ch])

    def __del__(self):
        if getattr(self, 'h', None):
            lib().opus_decoder_destroy(self.h)


class Encoder:
    def __init__(self, channels, bitrate, complexity=10, lowdelay=True, voice=False):
        """voice: speech (dialogue) at low bitrates - VOIP application, SILK/hybrid allowed, the encoder picks the
        bandwidth; otherwise CELT fullband as the music and effects originals."""
        L = lib()
        err = ctypes.c_int()
        self.ch = channels
        app = OPUS_APPLICATION_VOIP if voice else OPUS_APPLICATION_RESTRICTED_LOWDELAY if lowdelay else OPUS_APPLICATION_AUDIO
        self.h = L.opus_encoder_create(48000, channels, app, ctypes.byref(err))
        if err.value:
            raise RuntimeError(f'opus_encoder_create {err.value}')
        ctl = L.opus_encoder_ctl
        ctls = [(SET_BITRATE, bitrate), (SET_VBR, 1), (SET_VBR_CONSTRAINT, 0), (SET_COMPLEXITY, complexity)]
        if voice:
            ctls.append((SET_SIGNAL, SIGNAL_VOICE))
        else:
            ctls.append((SET_BANDWIDTH, BANDWIDTH_FULLBAND))  # fullband like the originals (TOC 0xF8/0xFC)
        if not lowdelay and not voice:
            ctls.append((SET_FORCE_MODE, MODE_CELT_ONLY))  # keep the originals' CELT-only 20 ms packets
        for req, val in ctls:
            r = ctl(self.h, req, ctypes.c_int32(val))
            if r:
                raise RuntimeError(f'ctl {req} -> {r}')
        la = ctypes.c_int32()
        ctl(self.h, GET_LOOKAHEAD, ctypes.byref(la))
        self.lookahead = la.value
        self.out = ctypes.create_string_buffer(1500)

    def aim(self, bitrate, alone=False):
        """The rate of the packets from here on; alone: they do not build on the levels of the packet before (the
        encoder is told that every packet gets lost; the control that forbids it does nothing for these packets)."""
        for req, val in ((SET_BITRATE, bitrate), (SET_PACKET_LOSS_PERC, 100 * alone)):
            r = lib().opus_encoder_ctl(self.h, req, ctypes.c_int32(val))
            if r:
                raise RuntimeError(f'ctl {req} -> {r}')

    def encode(self, pcm960, max_bytes=1275):
        """pcm960: float32 bytes for 960 frames (interleaved); the packet is at most max_bytes long."""
        n = lib().opus_encode_float(self.h, pcm960, 960, self.out, min(max_bytes, 1275))
        if n < 0:
            raise ValueError(f'opus encode error {n}')
        return self.out.raw[:n]

    def __del__(self):
        if getattr(self, 'h', None):
            lib().opus_encoder_destroy(self.h)
