"""PRDX: a reversible, same-size reordering of PRD0 resources (levels.rpf) that LZMA compresses ~8 % smaller
(docs/STORAGE.md). The resource header and objects stay; each data block of the dominant kind is laid out per field:
  0x6c4d9553 (16-byte elements): four u32 columns, the third delta coded (u32 wrap-around);
  0x00000017 (raw buffers of 8-byte records): columns of 4, 2, 1, 1 bytes;
  0xfb42c06a (0x518-byte elements): u32 columns.
Only resources whose header parses and whose blocks lie inside the resource without overlapping are transformed
(`forward` returns None otherwise). `inverse(forward(x)) == x`; the phone applies `inverse` after LZMA.
"""
import struct
import numpy as np

V = 0x50000000
KINDS = {0x6c4d9553: (16, (4, 4, 4, 4), (2,)), 0x17: (8, (4, 2, 1, 1), ()), 0xfb42c06a: (0x518, (4,) * (0x518 // 4), ())}


def blocks(d):
    """[(type, offset, size)] of the blocks to reorder, or None."""
    if len(d) < 0x50 or d[0x10:0x14] != b'0DRP':
        return None
    q = lambda o: struct.unpack_from('<Q', d, o)[0]
    bptr, n = q(0x38) - V, struct.unpack_from('<H', d, 0x4C)[0]
    if not (0 <= bptr and bptr + 16 * n <= len(d)):
        return None
    out, spans = [], []
    for k in range(n):
        t, sz, p = struct.unpack_from('<IIQ', d, bptr + 16 * k)
        o = p - V
        if not (0 <= o and o + sz <= len(d)):
            return None
        spans.append((o, o + sz))
        if t in KINDS and sz >= KINDS[t][0]:
            out.append((t, o, sz))
    spans.sort()
    if any(a[1] > b[0] for a, b in zip(spans, spans[1:])):
        return None
    return out or None


def _perm(buf, rec, widths, delta, inv):
    n = len(buf) // rec
    if n == 0:
        return buf
    body = buf[:n * rec]
    if not inv:
        a = np.frombuffer(body, np.uint8).reshape(n, rec)
        parts, at = [], 0
        for k, w in enumerate(widths):
            f = np.ascontiguousarray(a[:, at:at + w])
            if k in delta:
                v = f.view('<u4').ravel()
                f = np.diff(v, prepend=np.uint32(0)).astype('<u4').view(np.uint8).reshape(n, w)
            parts.append(f.tobytes()); at += w
        return b''.join(parts) + buf[n * rec:]
    a = np.empty((n, rec), np.uint8)
    at = src = 0
    for k, w in enumerate(widths):
        f = np.frombuffer(body, np.uint8, count=n * w, offset=src).reshape(n, w)
        if k in delta:
            f = np.cumsum(f.view('<u4').ravel(), dtype=np.uint32).astype('<u4').view(np.uint8).reshape(n, w)
        a[:, at:at + w] = f
        at += w; src += n * w
    return a.tobytes() + buf[n * rec:]


def _apply(d, inv):
    bl = blocks(d)
    if bl is None:
        return None
    out = bytearray(d)
    for t, o, sz in bl:
        rec, widths, delta = KINDS[t]
        out[o:o + sz] = _perm(bytes(d[o:o + sz]), rec, widths, delta, inv)
    return bytes(out)


def forward(d):
    return _apply(d, False)


def inverse(d):
    return _apply(d, True)
