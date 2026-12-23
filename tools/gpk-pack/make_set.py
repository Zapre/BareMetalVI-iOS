#!/usr/bin/env python3
"""Makes the whole set of packs with repack.py and proves every one of them with gpk_check.

  make_set.py --game GAME --packs DIR --out DIR --check gpk_check.exe [--put ARCHIVE=DIR ...] [--from ARCHIVE=DIR ...]
              [--hot LIST] [--plain LIST] [--never LIST] [--films LIST] [--solid KiB] [--jobs N] [--only ARCHIVE ...] [--dry]

GAME, --packs (the finished packs to start from) and the packs of --from are only read. A pack of the set goes to --out, or
for --put to that folder, under its path in the game folder + `.gpk`; nothing is replaced. Start it again after a stop: finished packs
are kept, a half made one goes on. After each pack gpk_check asks the app's own reader for every byte range and every
stream (`whole`), and that everything reduced is what the pack it was made from gives; its last line goes to
OUT/proof.txt. A proof holds for the file as it was then: size and time. Room is reckoned before anything is written, per drive, with
--keep-free GB (60 for D:, 15 else) to stay empty at the end; --part begins all the same and makes what fits. With --films
the set is whole only together with that list's film file (whole_check --films proves it). The run ends with exit status 1 if one archive has no proof."""
import argparse, os, shutil, subprocess, sys, time

HERE = os.path.dirname(os.path.abspath(__file__))


def pairs(xs):
    return {k.lower(): v for k, v in (x.split('=', 1) for x in xs)}


def room(names, src, out, drive):
    """Bytes still to be written by drive: about what the pack each is made from has, less what a stopped run left."""
    want = {}
    for n in names:
        if os.path.exists(src(n)) and not os.path.exists(out(n)):
            begun = os.path.getsize(out(n) + '.part') if os.path.exists(out(n) + '.part') else 0
            d = drive(out(n))
            want[d] = want.get(d, 0) + max(0, 1.03 * os.path.getsize(src(n)) - begun)
    return want


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for k in ('game', 'packs', 'out', 'check'):
        a.add_argument('--' + k, required=True)
    a.add_argument('--put', action='append', default=[]); a.add_argument('--from', dest='base', action='append', default=[])
    for k in ('hot', 'plain', 'never', 'films', 'solid'):
        a.add_argument('--' + k)
    a.add_argument('--keep-free', type=float); a.add_argument('--part', action='store_true')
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
        proved = {l.split('\t')[0]: l.split('\t')[1] for l in open(proof, encoding='utf-8') if '\tok like-source ' in l}
    drive = lambda p: os.path.splitdrive(os.path.abspath(p))[0].upper()
    floor = lambda d: 1e9 * (a.keep_free if a.keep_free is not None else 60 if d == 'D:' else 15)
    want = room(names, lambda n: os.path.join(base.get(n.lower(), a.packs), n + '.gpk'), lambda n: os.path.join(put.get(n.lower(), a.out), n + '.gpk'), drive)
    short = {d: w + floor(d) - shutil.disk_usage(d + '/').free for d, w in want.items() if w}
    for d, s in sorted(short.items()):
        print(f'{d} {want[d] / 1e9:.1f} GB to write, {shutil.disk_usage(d + "/").free / 1e9:.1f} free, {floor(d) / 1e9:.0f} stay free: ' + (f'{s / 1e9:.1f} GB TOO LITTLE' if s > 0 else 'enough'), flush=True)
    if any(s > 0 for s in short.values()) and not a.dry and not a.part:
        print('nothing written: free some room, give other folders with --put, or --part to make what fits')
        return 1
    for n in names:
        src = os.path.join(base.get(n.lower(), a.packs), n + '.gpk')
        out = os.path.join(put.get(n.lower(), a.out), n + '.gpk')
        if not os.path.exists(src):
            bad.append(n); print(f'NO PACK {src}', flush=True); continue
        if a.dry:
            print(f'{n}: {src} ({os.path.getsize(src) / 1e9:.3f} GB) -> {out}'); continue
        if not os.path.exists(out):
            free = shutil.disk_usage(drive(out) + '/').free
            if free < 1.05 * os.path.getsize(src) + floor(drive(out)):
                bad.append(n); print(f'NO ROOM for {out}: {free / 1e9:.1f} GB free', flush=True); continue
            more = [x for k in ('hot', 'plain', 'never', 'films', 'solid') if getattr(a, k) for x in ('--' + k, getattr(a, k))]
            if subprocess.run([sys.executable, '-B', os.path.join(HERE, 'repack.py'), src, os.path.join(a.game, n), out, '--name', n, '--jobs', str(a.jobs), *more]).returncode:
                bad.append(n); print(f'FAILED to pack {n}', flush=True); continue
        size, stamp = os.path.getsize(out), f'{os.path.getsize(out)} {os.stat(out).st_mtime_ns}'
        total += size
        if proved.get(n) != stamp:
            r = subprocess.run([a.check, out, out + '.more', os.path.join(a.game, n), str(a.jobs), src], input='whole\n', text=True, capture_output=True)
            last = (r.stdout.strip().splitlines() or [r.stderr.strip() or 'no answer'])[-1]
            with open(proof, 'a', encoding='utf-8', newline='\n') as f:
                f.write(f'{n}\t{stamp}\t{last}\n')
            print(f'{n}: {last}', flush=True)
            if r.returncode or not last.startswith('ok like-source '):
                bad.append(n)
        print(f'  {total / 1e9:.2f} GB so far, {time.time() - t0:.0f} s', flush=True)
    if a.dry:
        return 1 if bad else 0
    print(f'{len(names) - len(bad)} of {len(names)} archives made and proved, {total / 1e9:.2f} GB' + (f'; NOT: {", ".join(bad)}' if bad else ''))
    return 1 if bad else 0


if __name__ == '__main__':
    sys.exit(main())
