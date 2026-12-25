#!/usr/bin/env python3
"""Eyes and hands for trying the window: finds its parts, presses them, and takes pictures of the window alone (never of the desktop)."""
import ctypes
import ctypes.wintypes as w
import struct
import time
import zlib

u, g = ctypes.WinDLL('user32', use_last_error=True), ctypes.WinDLL('gdi32')
for name in ('GetWindowDC', 'SendMessageW', 'FindWindowW'):
    getattr(u, name).restype = ctypes.c_void_p
for name in ('CreateCompatibleDC', 'CreateCompatibleBitmap', 'SelectObject'):
    getattr(g, name).restype = ctypes.c_void_p
u.SendMessageW.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_void_p, ctypes.c_void_p]
u.PostMessageW.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_void_p, ctypes.c_void_p]
u.SetProcessDpiAwarenessContext(ctypes.c_void_p(-4))
WindowProc = ctypes.WINFUNCTYPE(ctypes.c_bool, ctypes.c_void_p, ctypes.c_void_p)


def text(h):
    b = ctypes.create_unicode_buffer(2000)
    u.SendMessageW(h, 0x0D, 2000, ctypes.cast(b, ctypes.c_void_p))
    return b.value


def windows(pid):
    """The visible windows of a program."""
    out = []

    def one(h, _):
        owner = w.DWORD()
        u.GetWindowThreadProcessId(ctypes.c_void_p(h), ctypes.byref(owner))
        if owner.value == pid and u.IsWindowVisible(ctypes.c_void_p(h)):
            out.append(h)
        return True
    u.EnumWindows(WindowProc(one), None)
    return out


def parts(h):
    """(handle, text) of everything that can be seen in the window."""
    out = []

    def one(c, _):
        if u.IsWindowVisible(ctypes.c_void_p(c)):
            out.append((c, text(c)))
        return True
    u.EnumChildWindows(ctypes.c_void_p(h), WindowProc(one), None)
    return out


def words(h):
    return [t for _, t in parts(h) if t]


def press(h, name):
    c = next(c for c, t in parts(h) if t == name)
    if not u.IsWindowEnabled(ctypes.c_void_p(c)):
        raise RuntimeError(f'{name} cannot be pressed')
    u.PostMessageW(c, 0xF5, None, None)


def until(what, seconds=30):
    end = time.monotonic() + seconds
    while time.monotonic() < end:
        if (found := what()):
            return found
        time.sleep(0.05)
    raise TimeoutError


def picture(h, path):
    r = w.RECT()
    u.GetWindowRect(ctypes.c_void_p(h), ctypes.byref(r))
    x, y = r.right - r.left, r.bottom - r.top
    screen = ctypes.c_void_p(u.GetWindowDC(ctypes.c_void_p(h)))
    dc = ctypes.c_void_p(g.CreateCompatibleDC(screen))
    bitmap = ctypes.c_void_p(g.CreateCompatibleBitmap(screen, x, y))
    g.SelectObject(dc, bitmap)
    u.PrintWindow(ctypes.c_void_p(h), dc, 2)
    head, data = struct.pack('<IiiHHIIiiII', 40, x, -y, 1, 32, 0, 0, 0, 0, 0, 0), ctypes.create_string_buffer(4 * x * y)
    g.GetDIBits(dc, bitmap, 0, y, data, ctypes.create_string_buffer(head, 44), 0)
    g.DeleteObject(bitmap), g.DeleteDC(dc), u.ReleaseDC(ctypes.c_void_p(h), screen)
    d, lines = bytearray(data.raw), bytearray()
    d[0::4], d[2::4] = d[2::4], d[0::4]
    d[3::4] = b'\xff' * (x * y)
    for n in range(y):
        lines += b'\0' + d[4 * x * n:4 * x * (n + 1)]
    piece = lambda kind, body: struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))
    with open(path, 'wb') as f:
        f.write(b'\x89PNG\r\n\x1a\n' + piece(b'IHDR', struct.pack('>2I5B', x, y, 8, 6, 0, 0, 0)) + piece(b'IDAT', zlib.compress(bytes(lines), 6)) + piece(b'IEND', b''))
