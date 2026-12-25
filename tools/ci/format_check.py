#!/usr/bin/env python3
"""rustfmt, for a tree that was never formatted as a whole.

  python tools/ci/format_check.py            fails if a .rs file outside unformatted.txt differs from rustfmt
  python tools/ci/format_check.py --shrink   takes the files out of unformatted.txt that are formatted or gone

`unformatted.txt` names the files that differed on 25 December 2026. It may only get shorter: a new file must be
formatted, and a file that was formatted stays so. The tree is not formatted in one go on purpose. That would touch every
file the original project still changes, and any edit under crates/baremetal-shader moves the name of the folder in which
the phone looks for its translated graphics programs (docs/ios.md, "The graphics programs").
"""
import argparse
import os
import subprocess
import sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
LIST = os.path.join(ROOT, 'tools', 'ci', 'unformatted.txt')


def relative(path, root=ROOT):
    """A path as cargo fmt prints it, as git writes it."""
    path = path.strip().removeprefix('\\\\?\\')
    return os.path.relpath(path, root).replace('\\', '/')


def verdict(differ, listed, there):
    """(files that must be formatted, files whose line can go), from sets of paths."""
    return sorted(differ - listed), sorted(p for p in listed if p not in differ or p not in there)


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('--shrink', action='store_true')
    a = p.parse_args()
    r = subprocess.run(['cargo', 'fmt', '--all', '--', '--check', '-l'], cwd=ROOT, capture_output=True, text=True, encoding='utf-8')
    differ = {relative(line) for line in r.stdout.splitlines() if line.strip()}
    if r.returncode and not differ:
        sys.exit(f'cargo fmt failed:\n{r.stderr}')
    with open(LIST, encoding='utf-8') as f:
        lines = f.read().splitlines()
    head = [x for x in lines if x.startswith('#')]
    listed = {x for x in lines if x and not x.startswith('#')}
    there = {x for x in listed if os.path.exists(os.path.join(ROOT, x))}
    wrong, done = verdict(differ, listed, there)
    if a.shrink and done:
        with open(LIST, 'w', encoding='utf-8', newline='\n') as f:
            f.write('\n'.join(head + sorted(listed - set(done))) + '\n')
        print(f'{len(done)} lines taken out')
        done = []
    for x in wrong:
        print(f'not formatted: {x} (rustfmt --edition 2024 {x})')
    for x in done:
        print(f'formatted or gone, its line can go (--shrink): {x}')
    print(f'{len(differ)} files differ from rustfmt, {len(listed)} are listed')
    sys.exit(1 if wrong or done else 0)


if __name__ == '__main__':
    main()
