#!/usr/bin/env python3
"""Puts the app together: our own parts (tools/app, plain files) and the 18 libraries that arm_program.py made from the game.

  app_package.py --libraries FOLDER --out FOLDER          OUT/BareMetalVI.ipa, not signed

It needs no app as input. Every file is compared with the known one before it goes in and read back out of the finished package.
From another program: app_package.make(libraries, out, tell) gives the path; Problem and Failed as in arm_program."""

import argparse
import hashlib
import json
import os
import sys
import zipfile

HERE = os.path.dirname(os.path.abspath(__file__))
sys.path.insert(0, HERE)
from arm_program import AGAIN, Failed, Problem, patient, size  # noqa: E402

NAME = 'BareMetalVI.ipa'
PARTS = os.path.join(os.path.dirname(HERE), 'app')
DATE = (2026, 1, 1, 0, 0, 0)  # the same for all: the same parts give the same package


def make(libraries, out, tell=None):
    with open(os.path.join(HERE, 'app.json'), encoding='utf-8') as f:
        entries = json.load(f)['entries']
    total, done = 2 * sum(e.get('bytes', 0) for e in entries), 0
    where = lambda e: os.path.join(libraries, e['library']) if 'library' in e else os.path.join(PARTS, *e['part'].split('/'))
    for e in entries:
        if 'bytes' in e and size(where(e)) != e['bytes']:
            raise Problem(f'The translated program is not complete: {e["library"]} is missing. Start again.' if 'library' in e else f'A part of the app is missing or damaged: app/{e["part"]}. {AGAIN}')
    target = out if out.lower().endswith('.ipa') else os.path.join(out, NAME)
    os.makedirs(os.path.dirname(target), exist_ok=True)
    pending = target + '.part'

    def told(n):
        nonlocal done
        done += n
        if tell:
            tell(100 * done / total, None, 'Making the app')
    try:
        with zipfile.ZipFile(pending, 'w') as z:
            for e in entries:
                info = zipfile.ZipInfo(e['name'], DATE)
                info.create_system, info.external_attr = 3, e['mode'] << 16 | (0x10 if e['name'].endswith('/') else 0)
                if 'bytes' not in e:
                    z.writestr(info, b'')
                    continue
                info.compress_type, info.file_size, h = zipfile.ZIP_DEFLATED if e['packed'] else zipfile.ZIP_STORED, e['bytes'], hashlib.sha256()
                with open(where(e), 'rb') as f, z.open(info, 'w') as to:
                    while piece := f.read(4 << 20):
                        h.update(piece)
                        to.write(piece)
                        told(len(piece))
                if h.hexdigest() != e['sha256']:
                    raise Problem(f'{e["library"]} is not the right one. Start again.' if 'library' in e else f'A part of the app is damaged: app/{e["part"]}. {AGAIN}')
        with zipfile.ZipFile(pending) as z:
            if z.namelist() != [e['name'] for e in entries]:
                raise Failed('the package has other files than it has to')
            for e in entries:
                if 'bytes' in e:
                    h = hashlib.sha256()
                    with z.open(e['name']) as f:
                        while piece := f.read(4 << 20):
                            h.update(piece)
                            told(len(piece))
                    if h.hexdigest() != e['sha256']:
                        raise Failed(f'{e["name"]} came out of the package as something else: the drive may be failing')
        patient(os.replace, pending, target)
    finally:
        if os.path.exists(pending):
            patient(os.remove, pending)
    return target


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--libraries', '--program', required=True, help='the folder with the 18 libraries')
    p.add_argument('--game', help='not needed; whole.py names it to every step')
    p.add_argument('--out', required=True, help='a folder, or the name of the .ipa')
    p.add_argument('--lines', action='store_true', help='lines "PROGRESS <per cent> -1 <what>" for a program that starts this one')
    a = p.parse_args()
    last = [-1]

    def tell(percent, _, text):
        if int(percent) > last[0]:
            last[0] = int(percent)
            print(f'PROGRESS {percent:.1f} -1 {text}', flush=True)
    try:
        path = make(os.path.abspath(a.libraries), os.path.abspath(a.out), tell if a.lines else None)
        print(f'The app is finished: {path}\nIt is not signed yet: sign it as always, then install it.')
        return 0
    except (Problem, Failed) as e:
        print(f'\nThis does not work yet:\n{e}')
        return 1
    except KeyboardInterrupt:
        print('\nStopped. Start it again.')
        return 2
    except OSError as e:
        print('\nThe drive is full. Make room, then start again.' if e.errno == 28 else f'\nWindows says: {e.strerror or e}' + (f' ({e.filename})' if e.filename else ''))
        return 1


if __name__ == '__main__':
    sys.exit(main())
