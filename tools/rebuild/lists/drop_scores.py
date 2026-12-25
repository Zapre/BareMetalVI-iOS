"""Score every droppable top level of the .ttpf databases (stage1/ttsynth, src/bin/score.rs; SCORE names another score.exe): how well it is rebuilt from
level 1. Writes OUT (jsonl: file, tex, w, h, fmt, psnr) for stage1/phonepack2.py --drop-scores.
usage: python -I drop_scores.py GAME_DIR MAP.jsonl OUT.jsonl [--min PX]"""
import argparse, collections, json, os, subprocess, tempfile
BC = {71, 72, 77, 78, 80, 81, 83, 84, 98, 99}
ap = argparse.ArgumentParser(); ap.add_argument('game'); ap.add_argument('map'); ap.add_argument('out')
ap.add_argument('--min', type=int, default=1024)
a = ap.parse_args()
exe = os.environ.get('SCORE') or os.path.join(os.path.dirname(os.path.abspath(__file__)), '..', 'stage1', 'ttsynth', 'target', 'release', 'score.exe')
by = collections.defaultdict(list)
for line in open(a.map):
    t = json.loads(line); lv = t['levels']
    if (t['fmt'] in BC and t['dim'] == 3 and t['depth'] <= 1 and t['entries'] > 1 and max(t['w'], t['h']) >= a.min
            and lv[0]['streams'] and lv[1]['streams'] and lv[0]['page'] >= lv[1]['page'] + lv[1]['pages']):
        by[t['file']].append(t)
done = set()
if os.path.exists(a.out):
    done = {(r['file'], r['tex']) for r in map(json.loads, open(a.out))}  # per texture: a fuller map adds textures
with open(a.out, 'a') as out:
    for f, ts in sorted(by.items()):
        ts = [t for t in ts if (f, t['tex']) not in done]
        if not ts:
            continue
        with tempfile.NamedTemporaryFile('w', delete=False, suffix='.txt') as c:
            for t in ts:
                base = min(x['page'] for x in t['levels']); run = max(x['page'] + x['pages'] for x in t['levels']) - base
                c.write(f"{t['tex']} {t['w']} {t['h']} {max(t['depth'], 1)} {t['mips']} {t['fmt']} {t['layout']} {base} {run}\n")
        r = subprocess.run([exe, os.path.join(a.game, f), c.name], capture_output=True, text=True)
        os.remove(c.name)
        meta = {t['tex']: t for t in ts}
        n = skip = 0
        for line in r.stdout.splitlines():
            k, rest = line.split(' ', 1)
            t = meta[int(k)]
            if rest.startswith('skip'):
                skip += 1; continue
            out.write(json.dumps(dict(file=f, tex=t['tex'], w=t['w'], h=t['h'], fmt=t['fmt'], psnr=float(rest))) + '\n'); n += 1
        out.flush()
        print(f'{f}: {n} scored, {skip} skipped', flush=True)
