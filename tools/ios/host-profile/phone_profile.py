"""Phone recordings -> a sample profile (LLVM text form) of the app's own code, for `build_ipa.py --host-profile`.

    python phone_profile.py --program BareMetal --library libbaremetal_ios.a --out phone.prof
                            --tools FOLDER_WITH_trace_read.py [--nm llvm-nm] [--skip TAKE ...] RECORDINGS_FOLDER ...

--program is the executable that ran on the phone while the recordings were made, --library the static library of the
same commit, built again with `-Cdebuginfo=1` (see README.md). Only the innermost program counter of samples in the
app's own executable is used. Its samples are spread over the basic block it is in: count = samples / instructions * 1000.
Reads files only; the output holds function names, line offsets and counts of our own code.
"""
import argparse, bisect, json, struct, sys
import subprocess as sp
from collections import Counter, defaultdict
from concurrent.futures import ProcessPoolExecutor
from functools import partial
from pathlib import Path
from dwarf4 import Obj, functions, lines, members


def program(path, nm):
    b = open(path, 'rb').read(); o = 32; r = {}
    for _ in range(struct.unpack_from('<I', b, 16)[0]):
        c, z = struct.unpack_from('<II', b, o)
        if c == 0x1b: h = b[o + 8:o + 24].hex().upper(); r['uuid'] = '-'.join((h[:8], h[8:12], h[12:16], h[16:20], h[20:]))
        if c == 0x19:
            seg = b[o + 8:o + 24].rstrip(b'\0')
            if seg == b'__TEXT': r['base'], r['size'] = struct.unpack_from('<QQ', b, o + 24)
            for i in range(struct.unpack_from('<I', b, o + 64)[0]):
                p = o + 72 + 80 * i
                if b[p:p + 16].rstrip(b'\0') == b'__text' and seg == b'__TEXT': r['text'] = struct.unpack_from('<QQI', b, p + 32)
        o += z
    TA, TZ, _ = r['text']; r['bytes'] = b; r['names'] = []
    for l in sp.run([nm, '--numeric-sort', '--defined-only', str(path)], capture_output=True, text=True, errors='replace').stdout.splitlines():
        p = l.split(' ', 2)
        if len(p) == 3 and p[1] in 'tT' and TA <= int(p[0], 16) < TA + TZ: r['names'].append((int(p[0], 16), p[2]))
    return r


def one(d, tools, uuid, size, process):
    """(take, {offset in the program: samples} or None, note)"""
    sys.path.insert(0, tools); sys.dont_write_bytecode = True
    try:
        import trace_report as t
        from trace_read import rows, samples
        d = Path(d); ss = t.shot(next(p for p in (d / 'samples.stackshot0', d / 'both.stackshot0') if p.exists()))
        me = next((k for k, v in ss['task_snapshots'].items() if str(v.get('task_snapshot', {}).get('ts_p_comm', '')) == process), None)
        if me is None: return str(d), None, 'app not running'
        base = next((int(i['imageLoadAddress']) for i in ss['task_snapshots'][me].get('dyld_load_info', []) if str(i['imageUUID']).upper() == uuid), None)
        if base is None: return str(d), None, 'another build'
        c = Counter()
        for x in samples(rows(d / 'samples.kdbuf')):
            if x[3] == int(me) and not x[4] and x[5] and 0 <= x[5][0] - base < size: c[x[5][0] - base] += 1
        return str(d), dict(c), ''
    except Exception as e: return str(d), None, repr(e)[:200]


def text(x,base,n): return struct.unpack_from(f'<{n//4}I',x,base)
def mask(w):   # what the linker fills in
    if w&0x7c000000==0x14000000: return w&0xfc000000
    if w&0x1f000000==0x10000000: return w&0x9f00001f
    if w&0x1f000000==0x11000000 or w&0x3b000000==0x39000000: return w&~0x3ffc00
    return w
M32=(1<<32)-1
def target(w,pc):   # where a jump goes: (position, always), counted in instructions like pc
    if w&0x7c000000==0x14000000 and not w>>31: d=w&0x3ffffff; return pc+(d-(1<<26) if d>>25 else d),True
    if w&0xff000010==0x54000000 or w&0x7e000000==0x34000000: d=w>>5&0x7ffff; return pc+(d-(1<<19) if d>>18 else d),False
    if w&0x7e000000==0x36000000: d=w>>5&0x3fff; return pc+(d-(1<<14) if d>>13 else d),False
    if w&0xfffffc1f in(0xd65f0000,0xd61f0000) or w&0xffe0001f==0xd4200000: return None,True
def base_disc(d):
    if d&1: return 0
    d>>=1; return ((d>>1)&0xfe0)|(d&0x1f) if d&0x20 else d&0x1f

class Node:
    __slots__=('body','kids','head')
    def __init__(s): s.body={}; s.kids={}; s.head=0
def total(n): return sum(n.body.values())+sum(total(k) for k in n.kids.values())
def ent(n): return n.head or (n.body[min(n.body)] if n.body else max((ent(k) for k in n.kids.values()),default=0))
def loc(k): return f'{k[0]}.{k[1]}' if k[1] else str(k[0])
def emit(n,d,w):
    p=' '*d; items=[(k,None,v) for k,v in n.body.items()]+[(k[:2],k[2],v) for k,v in n.kids.items()]
    for k,g,v in sorted(((k,g,v) for k,g,v in items if g is None)): w.append(f'{p}{loc(k)}: {v}')
    for k,g,v in sorted(((k,g,v) for k,g,v in items if g is not None),key=lambda x:(x[0],x[1])):
        w.append(f'{p}{loc(k)}: {g}:{total(v)}'); emit(v,d+1,w)


def main():
    a = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    for x in ('--program', '--library', '--out', '--tools'): a.add_argument(x, required=True)
    a.add_argument('--nm', default='llvm-nm'); a.add_argument('--process', default='BareMetal'); a.add_argument('--skip', action='append', default=[])
    a.add_argument('recordings', nargs='+', type=Path); a = a.parse_args()
    P = program(a.program, a.nm); TA, TZ, TO = P['text']; b = P['bytes']; sy = P['names']; sa = [x for x, _ in sy]; libp = a.library; out = a.out; pc = Counter()
    takes = sorted({str(p.parent) for r in a.recordings for p in r.glob('**/samples.kdbuf')})
    with ProcessPoolExecutor(2) as ex:
        for d, c, note in ex.map(partial(one, tools=a.tools, uuid=P['uuid'], size=P['size'], process=a.process), takes):
            if any(s in Path(d).as_posix() for s in a.skip): c, note = None, 'left out'
            print(Path(d).as_posix(), note or f'{sum(c.values())} samples in the program')
            for k, n in (c or {}).items(): pc[P['base'] + k] += n
    fn = defaultdict(Counter)
    for x, n in pc.items():
        if TA <= x < TA + TZ: i = bisect.bisect_right(sa, x) - 1; fn[i][x - sa[i]] += n
    tot = sum(pc.values()); want = {sy[i][1] for i in fn}
    prof={}; where=Counter(); miss=Counter(); per=Counter()
    have={}
    for name,data in members(libp):
        if b'__debug_info' not in data[:8192]: continue
        ob=Obj(data); 
        if not any(n in want for _,n in ob.sym): continue
        try: fs=functions(ob); ln=lines(ob)
        except AssertionError as e: print('skipped',name,e); continue
        la=[x[0] for x in ln]; low=[f[0] for f in fs]; tb=ob.sec['__text'][2]; tz=ob.sec['__text'][1]
        ends=[v for v,_ in ob.sym]+[tz]
        at=defaultdict(list)
        for k,(v,n) in enumerate(ob.sym): at[n].append((v,next(e for e in ends[k+1:] if e>v) if any(e>v for e in ends[k+1:k+9]) else tz))
        for i in fn:
            n=sy[i][1]
            if n not in at or have.get(i)=='ok': continue
            z=(sa[i+1] if i+1<len(sa) else TA+TZ)-sa[i]
            best=None
            for v,e in at[n]:
                if e-v!=z: continue
                A=text(b,TO+sa[i]-TA,z); B=text(data,tb+v,z)
                if sum(mask(x)==mask(y) for x,y in zip(A,B))>=0.7*len(A): best=v; code=A; break   # the linker relaxes address pairs
            if best is None: have[i]='diff'; continue
            j=bisect.bisect_right(low,best)-1
            if j<0 or not fs[j][0]<=best<fs[j][1] or not fs[j][3] or fs[j][2] is None: have[i]='nodbg'; continue
            have[i]='ok'; F=fs[j]; N=z//4; lead={0}
            for k,w in enumerate(code):
                t=target(w,k)
                if t:
                    lead.add(k+1)
                    if t[0] is not None and 0<=t[0]<N: lead.add(t[0])
            L=sorted(x for x in lead if x<N)+[N]; S=[0]*N
            for off,c in fn[i].items(): S[off//4]+=c
            top=prof.setdefault(F[2],Node())
            for x,y in zip(L,L[1:]):
                c=sum(S[x:y])
                if not c: continue
                q=max(1,round(1000*c/(y-x)))
                if x==0: top.head+=q
                for k in range(x,y):
                    ad=best+4*k; r=bisect.bisect_right(la,ad)-1
                    if r<0: continue
                    _,line,disc=ln[r]
                    nd=top; start=F[3]; kids=F[4]
                    while 1:
                        hit=next((h for h in kids if any(p<=ad<w for p,w in h[0])),None)
                        if hit is None: break
                        if hit[1] is None or not hit[2]: nd=None; break
                        key=((hit[3]-start)&0xffff,base_disc(hit[4]),hit[1]); nx=nd.kids.get(key)
                        if nx is None: nx=nd.kids[key]=Node()
                        nd=nx; start=hit[2]; kids=hit[5]
                    if nd is None or not line: continue
                    key=((line-start)&0xffff,base_disc(disc)); nd.body[key]=max(nd.body.get(key,0),q)
    for i,c in fn.items():
        s=sum(c.values()); where[have.get(i,'no object')]+=s
        if have.get(i)!='ok': miss[sy[i][1][:110]]+=s
    w=[]
    for n,v in sorted(prof.items(),key=lambda x:-total(x[1])): w.append(f'{n}:{total(v)}:{v.head}'); emit(v,1,w)
    open(out,'w',newline='\n').write('\n'.join(w)+'\n')
    print('samples',tot,'by result',dict(where),'functions in the profile',len(prof),'lines',len(w)); [print('  not used',c,n) for n,c in miss.most_common(12)]


if __name__ == '__main__': main()
