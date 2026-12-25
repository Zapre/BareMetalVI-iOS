#!/usr/bin/env python3
"""Builds "BareMetal VI Rebuild.exe", the window of whole.py, with the C# compiler that lies in every Windows 10 and 11.

  build_window.py OUT       OUT/BareMetal VI Rebuild.exe, about 50 KB

Nothing of this PC gets into it: no debug file is made, and what is built is looked at with the test of gather.py."""
import os
import struct
import subprocess
import sys
import tempfile
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
NAME = 'BareMetal VI Rebuild.exe'
GROUND, LETTERS, ACCENT = (12, 10, 17), (243, 238, 230), (255, 122, 77)
# The icon of the Setup program (apps/baremetal-setup-pc): VI on the dark side of a slanted cut, in a square of 32.
SHAPES = (([(2.56, 7.04), (5.46, 7.04), (7.12, 20.74), (8.78, 7.04), (11.68, 7.04), (9.04, 24.9), (5.2, 24.9)], LETTERS),
          ([(13.28, 7.04), (16.0, 7.04), (16.0, 24.9), (13.28, 24.9)], LETTERS), ([(22.0, 0.0), (32.0, 0.0), (32.0, 32.0), (16.24, 32.0)], ACCENT))
SMALL = (([(1.0, 4.0), (5.4, 4.0), (7.5, 20.0), (9.6, 4.0), (14.0, 4.0), (10.0, 28.0), (5.0, 28.0)], LETTERS),
         ([(16.0, 4.0), (20.0, 4.0), (20.0, 28.0), (16.0, 28.0)], LETTERS), ([(28.0, 0.0), (32.0, 0.0), (32.0, 32.0), (22.24, 32.0)], ACCENT))

# What Windows is told: no special rights, it knows the scaling of each screen, long paths, the present look of dialogs.
MANIFEST = '''<?xml version="1.0" encoding="UTF-8" standalone="yes"?>
<assembly xmlns="urn:schemas-microsoft-com:asm.v1" manifestVersion="1.0">
  <assemblyIdentity version="1.0.0.0" name="BareMetalVI.Rebuild"/>
  <trustInfo xmlns="urn:schemas-microsoft-com:asm.v3">
    <security><requestedPrivileges><requestedExecutionLevel level="asInvoker" uiAccess="false"/></requestedPrivileges></security>
  </trustInfo>
  <compatibility xmlns="urn:schemas-microsoft-com:compatibility.v1">
    <application><supportedOS Id="{8e0f7a12-bfb3-4fe8-b9a5-48fd50a15a9a}"/></application>
  </compatibility>
  <application xmlns="urn:schemas-microsoft-com:asm.v3">
    <windowsSettings>
      <dpiAware xmlns="http://schemas.microsoft.com/SMI/2005/WindowsSettings">true/pm</dpiAware>
      <dpiAwareness xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">PerMonitorV2, PerMonitor</dpiAwareness>
      <longPathAware xmlns="http://schemas.microsoft.com/SMI/2016/WindowsSettings">true</longPathAware>
    </windowsSettings>
  </application>
  <dependency>
    <dependentAssembly><assemblyIdentity type="win32" name="Microsoft.Windows.Common-Controls" version="6.0.0.0" processorArchitecture="*" publicKeyToken="6595b64144ccf1df" language="*"/></dependentAssembly>
  </dependency>
</assembly>
'''


def inside(shape, x, y):
    found, (lx, ly) = False, shape[-1]
    for px, py in shape:
        if (py > y) != (ly > y) and x < (lx - px) * (y - py) / (ly - py) + px:
            found = not found
        lx, ly = px, py
    return found


def picture(size, fine=6):
    """One size of the icon, 32 bits a point, from its lowest line to the highest."""
    shapes, out = SMALL if size <= 24 else SHAPES, bytearray(struct.pack('<3I2H6I', 40, size, 2 * size, 1, 32, 0, 0, 0, 0, 0, 0))
    for y in reversed(range(size)):
        for x in range(size):
            color = [0.0, 0.0, 0.0]
            for n in range(fine * fine):
                at = [(p + (q + 0.5) / fine) * 32 / size for p, q in ((x, n % fine), (y, n // fine))]
                c = next((c for s, c in shapes if inside(s, *at)), GROUND)
                color = [a + b for a, b in zip(color, c)]
            out += bytes(round(v / fine / fine) for v in reversed(color)) + b'\xff'
    return bytes(out) + bytes((size + 31) // 32 * 4 * size)


def png(size):
    """The largest one as .png inside the icon: a tenth of the bytes."""
    data = picture(size, 3)[40:]
    lines = b''.join(b'\0' + bytes(v for x in range(size) for v in (data[at + 4 * x + 2], data[at + 4 * x + 1], data[at + 4 * x], 255)) for at in range((size - 1) * size * 4, -1, -size * 4))
    piece = lambda kind, body: struct.pack('>I', len(body)) + kind + body + struct.pack('>I', zlib.crc32(kind + body))
    return b'\x89PNG\r\n\x1a\n' + piece(b'IHDR', struct.pack('>2I5B', size, size, 8, 6, 0, 0, 0)) + piece(b'IDAT', zlib.compress(lines, 9)) + piece(b'IEND', b'')


def icon():
    images = [(n, picture(n)) for n in (16, 20, 24, 32, 48, 64)] + [(256, png(256))]
    head, at = struct.pack('<3H', 0, 1, len(images)), 6 + 16 * len(images)
    for n, data in images:
        head += struct.pack('<4B2H2I', n & 255, n & 255, 0, 0, 1, 32, len(data), at)
        at += len(data)
    return head + b''.join(d for _, d in images)


def build(out):
    compiler = os.path.join(os.environ['SystemRoot'], 'Microsoft.NET', 'Framework64', 'v4.0.30319', 'csc.exe')
    target = os.path.join(os.path.abspath(out), NAME)
    os.makedirs(os.path.dirname(target), exist_ok=True)
    with tempfile.TemporaryDirectory() as work:
        with open(os.path.join(work, 'window.ico'), 'wb') as f:
            f.write(icon())
        with open(os.path.join(work, 'window.manifest'), 'w', encoding='utf-8') as f:
            f.write(MANIFEST)
        subprocess.run([compiler, '/nologo', '/target:winexe', '/platform:anycpu', '/optimize+', '/debug-', '/warnaserror+', '/codepage:65001', '/out:' + target,
                        '/win32icon:' + os.path.join(work, 'window.ico'), '/win32manifest:' + os.path.join(work, 'window.manifest'),
                        '/reference:System.dll,System.Drawing.dll,System.Windows.Forms.dll', os.path.join(HERE, 'window', 'Window.cs')], check=True)
    return target


if __name__ == '__main__':
    if len(sys.argv) != 2:
        sys.exit(__doc__)
    path = build(sys.argv[1])
    print(f'{path}: {os.path.getsize(path)} bytes')
