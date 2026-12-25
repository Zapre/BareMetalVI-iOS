#!/usr/bin/env python3
"""Builds the four small programs of the folder "BareMetal VI rebuild" without a word about this PC in them: compilers write the
folders of the sources into messages and asserts, and with them the name of whoever is signed in.

  build_tools.py OUT [--port D:/port] [--target FOLDER]     OUT/gpk_check.exe, dump.exe, halfpack.exe, bcert.dll

gpk_check and dump (the app's own reader of packs) come from this tree, halfpack and bcert (pictures at half size) from the
workshop's gta6-port/tools. The code is the same as before; prove it with the old ones on real input before using new ones."""
import argparse
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '..', '..'))
VS = r'C:\Program Files\Microsoft Visual Studio\2022\Community\VC\Auxiliary\Build\vcvars64.bat'


def flags(port):
    """What rustc writes instead of the real folders. The more exact ones last: the last one that fits counts."""
    cargo = os.environ.get('CARGO_HOME') or os.path.join(os.path.expanduser('~'), '.cargo')
    index = os.path.join(cargo, 'registry', 'src')
    names = [(os.path.expanduser('~'), 'home'), (port, 'src'), (ROOT, 'baremetal')] + [(os.path.join(index, n), 'crates') for n in (os.listdir(index) if os.path.isdir(index) else ())]
    return [f'--remap-path-prefix={os.path.normpath(a)}={b}' for a, b in names] + ['-Cstrip=symbols', '-Clink-arg=/PDBALTPATH:%_PDB%']


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('out')
    p.add_argument('--port', default='D:/port')
    p.add_argument('--target', help='folder for what the compilers leave behind; OUT/target if not named')
    a = p.parse_args()
    out, target = os.path.abspath(a.out), os.path.abspath(a.target or os.path.join(a.out, 'target'))
    tools = os.path.abspath(f'{a.port}/gta6-port/tools')
    os.makedirs(target, exist_ok=True)
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags(os.path.abspath(a.port))), CARGO_TARGET_DIR=target)
    env.pop('RUSTFLAGS', None)
    for manifest, names in ((f'{ROOT}/tools/gpk-check/Cargo.toml', ('gpk_check', 'dump')), (f'{tools}/ttsynth/halfpack/Cargo.toml', ('halfpack',))):
        subprocess.run(['cargo', 'build', '--release', '--locked', '--offline', '--manifest-path', manifest, *(x for n in names for x in ('--bin', n))], env=env, check=True, cwd=target)
        for n in names:
            shutil.copyfile(f'{target}/release/{n}.exe', f'{out}/{n}.exe')
    source = os.path.abspath(f'{a.port}/tools/dl_bc7enc/bc7enc_rdo-master')
    with open(f'{target}/bcert.cmd', 'w') as f:  # as bcert/build.cmd, with short names in the asserts
        f.write(f'@call "{VS}" >nul\n@cd /d "{target}"\ncl /nologo /O2 /EHsc /std:c++17 /DNOMINMAX /LD /d1trimfile:"{source}\\\\" /d1trimfile:"{tools}\\\\" /I"{source}" "{tools}\\bcert\\bcert.cpp" '
                f'"{source}\\ert.cpp" "{source}\\rgbcx.cpp" "{source}\\bc7decomp.cpp" /Fe:bcert.dll\n')
    subprocess.run(['cmd', '/c', f'{target}\\bcert.cmd'], check=True)
    shutil.copyfile(f'{target}/bcert.dll', f'{out}/bcert.dll')
    print('built: ' + ', '.join(sorted(n for n in os.listdir(out) if n.endswith(('.exe', '.dll')))))


if __name__ == '__main__':
    sys.exit(main())
