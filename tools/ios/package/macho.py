"""What the loader and the app ask of an arm64 program or library: its name, what it needs, its platform, its exports.

    python macho.py <file>              one file
    python macho.py <old> <new>         where the two differ
"""
import struct
import sys
from pathlib import Path

IOS = 2     # LC_BUILD_VERSION's platform number


def about(b):
    """Of the bytes of a 64-bit Mach-O file; ValueError for anything else."""
    if len(b) < 32 or struct.unpack_from('<I', b)[0] != 0xfeedfacf:
        raise ValueError('not a 64-bit Mach-O file')
    _, cpu, sub, kind, commands, _, _, _ = struct.unpack_from('<8I', b)
    out = {'cpu': (cpu, sub, kind), 'name': None, 'needs': set(), 'platform': None, 'signature': False, 'exports': set()}

    def text(at, offset):
        return b[at + offset:b.index(b'\0', at + offset)].decode()

    at = 32
    for _ in range(commands):
        command, size = struct.unpack_from('<2I', b, at)
        command &= 0x7fffffff
        if command == 0xd:
            out['name'] = text(at, struct.unpack_from('<I', b, at + 8)[0])
        elif command in (0xc, 0x18, 0x1f):
            out['needs'].add(text(at, struct.unpack_from('<I', b, at + 8)[0]))
        elif command == 0x32:
            out['platform'] = struct.unpack_from('<2I', b, at + 8)
        elif command == 0x1d:
            out['signature'] = True
        elif command == 2:
            symbols, count, strings, _ = struct.unpack_from('<4I', b, at + 8)
            for i in range(count):
                name, kind = struct.unpack_from('<IB', b, symbols + 16 * i)
                if kind & 1 and not kind & 0x10 and kind & 0xe and not kind & 0xe0:
                    out['exports'].add(text(strings, name))
        at += size
    return out


def unlike(old, new):
    """The difference of two values of `about`, in words."""
    if isinstance(old, set):
        gone, more = sorted(old - new), sorted(new - old)
        return f'gone {gone[:6]} ({len(gone)}), new {more[:6]} ({len(more)})'
    return f'{old} against {new}'


if __name__ == '__main__':
    files = [about(Path(p).read_bytes()) for p in sys.argv[1:3]]
    if not files:
        sys.exit(__doc__)
    for k, v in files[0].items():
        if len(files) == 1:
            print(k, len(v) if k == 'exports' else sorted(v) if isinstance(v, set) else v)
        else:
            print(k, 'same' if v == files[1][k] else unlike(v, files[1][k]))
