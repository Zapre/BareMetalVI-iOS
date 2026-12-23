#!/usr/bin/env python3
"""Makes the whole set of packs with repack.py and proves every one of them with gpk_check.

  make_set.py --game GAME --packs DIR --out DIR --check gpk_check.exe [--put ARCHIVE=DIR ...] [--from ARCHIVE=DIR ...]
              [--hot LIST] [--plain LIST] [--never LIST] [--films LIST] [--solid KiB] [--jobs N] [--only ARCHIVE ...] [--dry]

GAME, --packs (the finished packs to start from) and the packs of --from are only read. A pack of the set goes to --out, or
for --put to that folder, under its path in the game folder + `.gpk`; nothing is replaced. Start it again after a stop: finished packs
are kept, a half made one goes on. After each pack gpk_check asks the app's own reader for every byte range and every
stream (`whole`); its last line goes to OUT/proof.txt. The run ends with exit status 1 if one archive has no proof."""
import argparse, os, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))


def pairs(xs):
    return {k.lower(): v for k, v in (x.split('=', 1) for x in xs)}


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for k in ('game', 'packs', 'out', 'check'):
        a.add_argument('--' + k, required=True)
    a.add_argument('--put', action='append', default=[]); a.add_argument('--from', dest='base', action='append', default=[])
    for k in ('hot', 'plain', 'never', 'films', 'solid'):
        a.add_argument('--' + k)
    a.add_argument('--jobs', type=int, default=2); a.add_argument('--only', nargs='*'); a.add_argument('--dry', action='store_true')
    a = a.parse_args()
    put, base = pairs(a.put), pairs(a.base)
    names = sorted(os.path.relpath(os.path.join(d, f), a.game).replace('\\', '/') for d, _, fs in os.walk(a.game) for f in fs if f.lower().endswith(('.rpf', '.ttpf')))
    if a.only:
        names = [n for n in names if n.lower() in {x.lower() for x in a.only}]
    # small ones first: a mistake in the arguments shows early
    names.sort(key=lambda n: os.path.getsize(os.path.join(a.game, n)))
    if not a.dry:
        os.makedirs(a.out, exist_ok=True)
    proof, bad, total, t0 = os.path.join(a.out, 'proof.txt'), [], 0, time.time()
    proved = {}
    if os.path.exists(proof):
        proved = {l.split('\t')[0]: l.split('\t')[1] for l in open(proof, encoding='utf-8') if '\tok ' in l}
    for n in names:
        src = os.path.join(base.get(n.lower(), a.packs), n + '.gpk')
        out = os.path.join(put.get(n.lower(), a.out), n + '.gpk')
        if not os.path.exists(src):
            bad.append(n); print(f'NO PACK {src}', flush=True); continue
        if a.dry:
            print(f'{n}: {src} ({os.path.getsize(src) / 1e9:.3f} GB) -> {out}'); continue
        if not os.path.exists(out):
            free = shutil.disk_usage(os.path.splitdrive(os.path.abspath(out))[0] + '/').free
            if free < 1.1 * os.path.getsize(src) + 3e9:
                bad.append(n); print(f'NO ROOM for {out}: {free / 1e9:.1f} GB free', flush=True); continue
            more = [x for k in ('hot', 'plain', 'never', 'films', 'solid') if getattr(a, k) for x in ('--' + k, getattr(a, k))]
            if subprocess.run([sys.executable, '-B', os.path.join(HERE, 'repack.py'), src, os.path.join(a.game, n), out, '--name', n, '--jobs', str(a.jobs), *more]).returncode:
                bad.append(n); print(f'FAILED to pack {n}', flush=True); continue
        size = os.path.getsize(out)
        total += size
        if proved.get(n) != str(size):
            r = subprocess.run([a.check, out, out + '.more', os.path.join(a.game, n), str(a.jobs)], input='whole\n', text=True, capture_output=True)
            last = (r.stdout.strip().splitlines() or [r.stderr.strip() or 'no answer'])[-1]
            with open(proof, 'a', encoding='utf-8', newline='\n') as f:
                f.write(f'{n}\t{size}\t{last}\n')
            print(f'{n}: {last}', flush=True)
            if r.returncode or not last.startswith('ok '):
                bad.append(n)
        print(f'  {total / 1e9:.2f} GB so far, {time.time() - t0:.0f} s', flush=True)
    if a.dry:
        return 1 if bad else 0
    print(f'{len(names) - len(bad)} of {len(names)} archives made and proved, {total / 1e9:.2f} GB' + (f'; NOT: {", ".join(bad)}' if bad else ''))
    return 1 if bad else 0


if __name__ == '__main__':
    sys.exit(main())
