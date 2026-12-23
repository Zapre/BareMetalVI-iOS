"""The proven set of files, and whether the phone holds it.

  whole_set.py seal  <state folder of whole_check> <out.json> [--game <original folder>]
  whole_set.py check <published-....json> <out.json>

seal   takes the files a finished whole_check run proved (they must not have changed since), reads each in full and
       writes name, size and SHA-256. Refuses a run that is not COMPLETE for the whole game. If films were cut out of
       the packs, the film file the run was given is part of the set.
check  needs no game data and does not touch the phone: it compares the receipt of what is on the phone with the list.
Last line: PROVEN SET, NOT PROVEN YET (a file whose digest nobody read back), or NOT THE PROVEN SET.
"""
import hashlib, json, os, re, sys

ROOT = '/Documents/bootpack/'
ENDS = ('.gpk', '.gpk.done', '.gpk.add', '.gpk.more', '.gpk.extra')
LAYERS = ENDS[2:]
FILMS, ALONE = ROOT + 'films/films.bin', ROOT + 'films/films.alone'
EXE = ('game_scarlett_master.exe', 'Bink2Scarlett.dll', 'XboxBvhBuilder.dll', 'amd_fidelityfx_loader_xbox.dll',
       'libHttpClient.GDK.dll', 'msvcp140.dll', 'vcruntime140.dll', 'vcruntime140_1.dll')


def sha(path):
    h = hashlib.sha256()
    with open(path, 'rb') as f:
        for b in iter(lambda: f.read(8 << 20), b''):
            h.update(b)
    return h.hexdigest()


def proved(state, whole=True):
    """[(name on the phone, path, size, time)] from the journals' first lines."""
    lines = open(os.path.join(state, 'verdict.txt'), encoding='utf-8').read().splitlines()
    if not lines[-1].startswith('COMPLETE: the game:' if whole else 'COMPLETE:'):
        raise SystemExit('this run does not prove the whole game: ' + lines[-1])
    out = []
    for line in lines[:-1]:
        archive = re.match(r'complete (.+?): zlib ', line)[1]
        with open(os.path.join(state, archive.replace('/', '_') + '.journal'), encoding='utf-8') as f:
            key = f.readline().rstrip('\n').split(' | ')
        assert key[1] == archive
        got = [re.fullmatch(r'(.+) (?:None|Some\(\((\d+), (\d+)\)\))', k) for k in key[2:] if k.endswith(('None', '))'))]
        for g in got:
            end = next((e for e in reversed(ENDS) if g and g[1].endswith(e)), None)
            if g and g[2] and g[1].endswith('.bin') and ' film-file' in line:
                out.append((FILMS, g[1], int(g[2]), int(g[3])))
            if end and g[2] and '/unseen/' not in g[1].replace('\\', '/'):
                out.append((ROOT + archive + end, g[1], int(g[2]), int(g[3])))
    return lines, out


def seal(state, to, game=None, whole=True):
    lines, files = proved(state, whole)
    helped = [n for n in os.listdir(state) if n.endswith('.journal') and 'compressor Some' in open(os.path.join(state, n), encoding='utf-8').readline()]
    names, result = {}, {}
    for name, path, size, when in files:
        names.setdefault(name, []).append((path, size, when))
    for name, found in sorted(names.items()):
        # the index pack has the same name as the pack under test: it is the first of two, and goes
        path, size, when = found[-1]
        s = os.stat(path)
        if (s.st_size, s.st_mtime_ns // 100) != (size, when // 100):
            raise SystemExit(f'{path} changed since it was proved')
        if len({f[1:] for f in found}) > 1 and name == FILMS:
            raise SystemExit('the archives were proved with different film files')
        result[name] = [size, sha(path)]
    loose = {}
    if game:
        for n in EXE:
            p = os.path.join(game, n)
            loose['/Documents/game/' + n] = [os.path.getsize(p), sha(p)]
    with open(to, 'w', encoding='utf-8') as f:
        json.dump(dict(verdict=lines[-1], needs_compressor=bool(helped), archives=len(lines) - 1, bytes=sum(v[0] for v in result.values()), files=result, loose=loose), f, indent=1)
    print(len(result), 'files,', sum(v[0] for v in result.values()), 'bytes sealed')


def check(receipt, sealed):
    active, digests = dict(receipt['active']), dict(receipt.get('digests', {}))
    # (swap.py keeps the film file apart from the archives)
    film = receipt.get('films')
    if film:
        active[FILMS], digests[FILMS] = film['file'], film['sha256']
    want = sealed['files']
    absent, other, unread, extra = [], [], [], []
    for name, (size, digest) in sorted(want.items()):
        if name not in active:
            absent.append(name)
        elif active[name][0] != size or (name in digests and digests[name] != digest):
            other.append(name)
        elif name not in digests:
            unread.append(name)
    # a layer nobody proved can change what a pack answers
    extra = [n for n in sorted(active) if n.endswith(ENDS) and n not in want]
    loose = [n for n in sealed.get('loose', {}) if n not in active]
    for what, names in (('not on the phone', absent), ('another file', other), ('on the phone, not in the set', extra),
                        ('same size, but its content was never read back', unread), ('not covered by this receipt', loose)):
        if names:
            print(f'{what}: {len(names)}')
            for n in names[:400]:
                print('   ', n)
    print('proof:', sealed['verdict'])
    if sealed.get('needs_compressor'):
        print('this set was proved with a libdeflate 12 compressor: true only for an app that has one')
    if FILMS in want:
        print(f'this set holds the films of the film file nowhere else: the phone also needs {ALONE} and BAREMETAL_FILMS=on, and must have played one')
        if not (film or {}).get('played'):
            unread.append('a launch in which the phone played the film file')
    bad = absent or other or extra
    word = 'NOT THE PROVEN SET' if bad else 'NOT PROVEN YET' if unread or loose else 'PROVEN SET'
    print(f'{word}: {len(want) - len(absent) - len(other) - len(unread)} of {len(want)} files are the proven ones by SHA-256')
    return word


if __name__ == '__main__':
    a = sys.argv[1:]
    if len(a) >= 3 and a[0] == 'seal':
        seal(a[1], a[2], a[a.index('--game') + 1] if '--game' in a else None)
    elif len(a) == 3 and a[0] == 'check':
        sys.exit(0 if check(json.load(open(a[1])), json.load(open(a[2]))) == 'PROVEN SET' else 1)
    else:
        raise SystemExit(__doc__)
