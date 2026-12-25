#!/usr/bin/env python3
"""Builds the four small programs of the folder "BareMetal VI rebuild" without a word about this PC in them: compilers write the
folders of the sources into messages and asserts, and with them the name of whoever is signed in.

  build_tools.py OUT --bc7enc FOLDER [--target FOLDER]     OUT/gpk_check.exe, dump.exe, halfpack.exe, bcert.dll

gpk_check and dump are the app's own reader of packs (tools/gpk-check, dump.rs), halfpack and bcert make pictures at half size and
blocks that pack better (stage1). OUT and --target lie outside the repository.

--bc7enc is a copy of https://github.com/richgel999/bc7enc_rdo, commit b9438627eef73a1157e84201b6fa6eb2ffd6d9f0 (MIT or public
domain): bcert is made of three of its files. They are compared with the ones the present set was made with; others may give
other bytes. Without it the other three programs are built.

It needs Windows, the Rust of rust-toolchain.toml, and Visual Studio 2022 or its Build Tools with the C++ part. After a change prove the new
programs with prove.py, or with `rebuild.py --only` on an archive whose sum is known."""
import argparse
import hashlib
import os
import shutil
import subprocess
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.abspath(os.path.join(HERE, '..', '..'))
BC7ENC = {
    'ert.cpp': '850ce25d56df0e61ece830a2770c6d7723a9c10feacea7f53f34af475881c80f',
    'ert.h': '051df16e896a766fc5df86cf923252b4e081eb9b1be4411b40172d4ddfdfc763',
    'rgbcx.cpp': '059243ce8e8e3ec634bc1e3da3996115aaf36196a8d75a24d3dbb3c8bfe0ca98',
    'rgbcx.h': '111bd4c0211eca172bec9d757e2e597a47c4e4731bb122c9e8761dca85711bba',
    'rgbcx_table4.h': '5051cf4ce17cb1f9d011ef788b7c8d174f2270532da0514c9f394830bab72f36',
    'rgbcx_table4_small.h': 'd484802656fb7f2249674263bbb14399ab9ccb2a997ac0030e51b17a4bf8595f',
    'bc7decomp.cpp': 'cfbe156926ebd96443b4407a9da1b5b7a424fdf989fedca3cf2fd0515e0c368a',
    'bc7decomp.h': 'cbba8778640e0021f55ca686b6bc19e6960032539084c70af698922b05c5b242',
}


def flags(*more):
    """What rustc writes instead of the real folders. The more exact ones last: the last one that fits counts."""
    cargo = os.environ.get('CARGO_HOME') or os.path.join(os.path.expanduser('~'), '.cargo')
    index = os.path.join(cargo, 'registry', 'src')
    names = [(os.path.expanduser('~'), 'home')] + [(m, 'src') for m in more] + [(ROOT, 'baremetal')]
    names += [(os.path.join(index, n), 'crates') for n in (os.listdir(index) if os.path.isdir(index) else ())]
    return [f'--remap-path-prefix={os.path.normpath(a)}={b}' for a, b in names] + ['-Cstrip=symbols', '-Clink-arg=/PDBALTPATH:%_PDB%']


def visual_studio():
    """The file that sets the C++ compiler up."""
    where = os.path.join(os.environ.get('ProgramFiles(x86)', ''), 'Microsoft Visual Studio', 'Installer', 'vswhere.exe')
    if os.path.exists(where):
        ask = [where, '-latest', '-products', '*', '-requires', 'Microsoft.VisualStudio.Component.VC.Tools.x86.x64', '-property', 'installationPath']
        found = subprocess.run(ask, capture_output=True, text=True).stdout.strip()
        if found:
            return os.path.join(found, 'VC', 'Auxiliary', 'Build', 'vcvars64.bat')
    raise SystemExit('Visual Studio with its C++ part was not found (vswhere.exe names none).')


def another(folder):
    """The files of bc7enc_rdo that are missing or not the ones the present set was made with."""
    wrong = []
    for name, digest in BC7ENC.items():
        path = os.path.join(folder, name)
        if not os.path.isfile(path):
            wrong.append(name + ' (missing)')
            continue
        with open(path, 'rb') as f:  # (git may have changed the ends of the lines)
            if hashlib.sha256(f.read().replace(b'\r\n', b'\n')).hexdigest() != digest:
                wrong.append(name)
    return wrong


def bcert(source, target, out):
    """bcert.dll, with short names in the asserts."""
    ours = os.path.join(HERE, 'stage1', 'bcert')
    with open(f'{target}/bcert.cmd', 'w') as f:
        f.write(f'@call "{visual_studio()}" >nul\n@cd /d "{target}"\ncl /nologo /O2 /EHsc /std:c++17 /DNOMINMAX /LD /d1trimfile:"{source}\\\\" /d1trimfile:"{ours}\\\\" /I"{source}" "{ours}\\bcert.cpp" '
                f'"{source}\\ert.cpp" "{source}\\rgbcx.cpp" "{source}\\bc7decomp.cpp" /Fe:bcert.dll\n')
    subprocess.run(['cmd', '/c', f'{target}\\bcert.cmd'], check=True)
    shutil.copyfile(f'{target}/bcert.dll', f'{out}/bcert.dll')


def main():
    p = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    p.add_argument('out')
    p.add_argument('--bc7enc', help='folder with bc7enc_rdo; without it bcert.dll is left out')
    p.add_argument('--target', help='folder for what the compilers leave behind; OUT/target if not named')
    p.add_argument('--jobs', type=int, default=0, help='programs of the compiler at one time; 0: as cargo likes')
    a = p.parse_args()
    out, target = os.path.abspath(a.out), os.path.abspath(a.target or os.path.join(a.out, 'target'))
    for folder in (out, target):
        if (os.path.normcase(folder) + os.sep).startswith(os.path.normcase(ROOT) + os.sep):
            p.error(f'{folder} lies in the repository')
    if a.bc7enc and (wrong := another(a.bc7enc)):
        print(f'{a.bc7enc}: other files than the present set was made with: {", ".join(wrong)}. The result may have other bytes.')
        if any(w.endswith('(missing)') for w in wrong):
            return 1
    os.makedirs(out, exist_ok=True)
    os.makedirs(target, exist_ok=True)
    env = dict(os.environ, CARGO_ENCODED_RUSTFLAGS='\x1f'.join(flags()), CARGO_TARGET_DIR=target)
    env.pop('RUSTFLAGS', None)
    jobs = ['-j', str(a.jobs)] if a.jobs else []
    for manifest, names in ((f'{ROOT}/tools/gpk-check/Cargo.toml', ('gpk_check', 'dump')), (f'{HERE}/stage1/ttsynth/halfpack/Cargo.toml', ('halfpack',))):
        # (cwd: the folder decides which Rust is taken, rust-toolchain.toml)
        subprocess.run(['cargo', 'build', '--release', '--locked', *jobs, '--manifest-path', manifest, *(x for n in names for x in ('--bin', n))], env=env, check=True, cwd=ROOT)
        for n in names:
            shutil.copyfile(f'{target}/release/{n}.exe', f'{out}/{n}.exe')
    if a.bc7enc:
        bcert(os.path.abspath(a.bc7enc), target, out)
    print('built: ' + ', '.join(sorted(n for n in os.listdir(out) if n.endswith(('.exe', '.dll')))))
    return 0


if __name__ == '__main__':
    sys.exit(main())
