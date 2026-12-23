"""The little of DWARF 4 needed here: functions with their inlined calls, and the line table, of one Mach-O object."""
import struct
def cstr(b,o): return b[o:b.index(b'\0',o)]
class Obj:
    def __init__(s,b):
        s.b=b; s.sec={}; s.sym=[]; n=struct.unpack_from('<I',b,16)[0]; o=32
        for _ in range(n):
            c,z=struct.unpack_from('<II',b,o)
            if c==0x19:
                for i in range(struct.unpack_from('<I',b,o+64)[0]):
                    p=o+72+80*i; nm=b[p:p+16].rstrip(b'\0').decode(); a,sz,off,al,rel,nr=struct.unpack_from('<QQIIII',b,p+32); s.sec[nm]=(a,sz,off,rel,nr,i+1)
            elif c==2: s.st=struct.unpack_from('<IIII',b,o+8)
            o+=z
        so,ns,str_,_=s.st; tx=s.sec.get('__text',(0,0,0,0,0,-1))[5]
        for i in range(ns):
            x,t,sect,d,v=struct.unpack_from('<IBBHQ',b,so+16*i)
            if t&0xe==0xe and sect==tx and not t&0xe0:
                nm=cstr(b,str_+x).decode('latin1')
                if not nm.startswith(('ltmp','l_','L')): s.sym.append((v,nm))
        s.sym.sort()
    def data(s,n):
        a,z,o,*_=s.sec[n]; return s.b[o:o+z]
def uleb(b,i):
    r=b[i]; i+=1
    if r<128: return r,i
    r&=127; k=7
    while 1:
        x=b[i]; i+=1; r|=(x&127)<<k; k+=7
        if x<128: return r,i
def sleb(b,i):
    r=k=0
    while 1:
        x=b[i]; i+=1; r|=(x&127)<<k; k+=7
        if x<128: return (r-(1<<k) if x&64 else r),i
def lines(o):
    """[(address, line, discriminator)], sorted; line 0 rows kept"""
    if '__debug_line' not in o.sec: return []
    b=o.data('__debug_line'); at=0; out=[]
    while at<len(b):
        ln,ver,hl=struct.unpack_from('<IHI',b,at); end=at+4+ln; assert ver==4,ver
        mi,_,_,lb,lr,ob=struct.unpack_from('<BBBbBB',b,at+10); sl=b[at+16:at+16+ob-1]; i=at+10+hl
        ad=0; li=1; di=0
        while i<end:
            op=b[i]; i+=1
            if op>=ob:
                op-=ob; ad+=op//lr*mi; li+=lb+op%lr; out.append((ad,li,di)); di=0
            elif op==0:
                n,i=uleb(b,i); e=b[i]
                if e==1: out.append((ad,0,-1)); ad=0; li=1; di=0
                elif e==2: ad=struct.unpack_from('<Q',b,i+1)[0]
                elif e==4: di,_=uleb(b,i+1)
                i+=n
            elif op==1: out.append((ad,li,di)); di=0
            elif op==2: x,i=uleb(b,i); ad+=x*mi
            elif op==3: x,i=sleb(b,i); li+=x
            elif op in (4,5,12): _,i=uleb(b,i)
            elif op==8: ad+=(255-ob)//lr*mi
            elif op==9: ad+=struct.unpack_from('<H',b,i)[0]; i+=2
        at=end
    # stable by address: the last row at an address is the one in force
    d={}
    for a,l,x in out:
        if x==-1 and a in d: continue
        d[a]=(l,max(x,0))
    return sorted((a,*v) for a,v in d.items())
def functions(o):
    """[low, high, link name, first line, [inlined]] ; inlined = [ranges, link name, first line, call line, discriminator, [inlined]]"""
    if '__debug_info' not in o.sec: return []
    b=o.data('__debug_info'); ab=o.data('__debug_abbrev'); st=o.data('__debug_str'); rg=o.data('__debug_ranges') if '__debug_ranges' in o.sec else b''
    at=0; res=[]; org={}; up=struct.unpack_from; memo={}
    while at<len(b):
        ln,ver,ao,asz=up('<IHIB',b,at); assert ver==4; end=at+4+ln; cu=at; i=at+11
        if ao not in memo:
            T={}; j=ao
            while 1:
                c,j=uleb(ab,j)
                if not c: break
                tag,j=uleb(ab,j); ch=ab[j]; j+=1; L=[]
                while 1:
                    x,j=uleb(ab,j); f,j=uleb(ab,j)
                    if not x and not f: break
                    L.append((x,f))
                T[c]=(tag,ch,L)
            memo[ao]=T
        T=memo[ao]; stack=[]; base=0
        while i<end:
            die=i; c,i=uleb(b,i)
            if not c:
                if stack: stack.pop()
                continue
            tag,ch,L=T[c]; v={}
            for x,f in L:
                if f==0xe: q=up('<I',b,i)[0]; i+=4
                elif f==0xb or f==0xc or f==0x11: q=b[i]; i+=1
                elif f==5 or f==0x12: q=up('<H',b,i)[0]; i+=2
                elif f in(6,0x17,0x13,0x10): q=up('<I',b,i)[0]; i+=4
                elif f==1 or f==7 or f==0x14 or f==0x20: q=up('<Q',b,i)[0]; i+=8
                elif f==0x19: q=1
                elif f==0xf: q,i=uleb(b,i)
                elif f==0xd: q,i=sleb(b,i)
                elif f==0x18 or f==9: q,i=uleb(b,i); i+=q
                elif f==8: e=b.index(b'\0',i); q=b[i:e]; i=e+1
                elif f==0xa: q=b[i]; i+=1+q
                elif f==3: q=up('<H',b,i)[0]; i+=2+q
                elif f==4: q=up('<I',b,i)[0]; i+=4+q
                else: raise ValueError(hex(f))
                if x==0x31 or x==0x47: q=q+cu if f!=0x10 else q
                v[x]=q
            if tag==0x11: base=v.get(0x11,0)
            node=None
            if tag==0x2e:
                nm=v.get(0x6e,v.get(3)); org[die]=(nm,v.get(0x3b),v.get(0x47,v.get(0x31)))
                if 0x12 in v and 0x11 in v: node=[v[0x11],v[0x11]+v[0x12],die,None,[]]; res.append(node)
            elif tag==0x1d:
                if 0x55 in v:
                    r=[]; j=v[0x55]; bs=base
                    while 1:
                        x,y=up('<QQ',rg,j); j+=16
                        if not x and not y: break
                        if x==0xffffffffffffffff: bs=y; continue
                        r.append((bs+x,bs+y))
                else: r=[(v[0x11],v[0x11]+v[0x12])] if 0x11 in v else []
                p=next((s for s in reversed(stack) if s),None)
                if p is not None: node=[r,v[0x31],None,v.get(0x59,0),v.get(0x2136,0),[]]; p[-1].append(node)
            if ch: stack.append(node)
        at=end
    def look(d):
        nm=ln=None
        for _ in range(4):
            if d is None or d not in org: break
            a,l,n=org[d]; nm=nm if nm is not None else a; ln=ln if ln is not None else l; d=n
        if nm is None: return None,ln
        return cstr(st,nm).decode('latin1'),ln
    def fix(k):
        for x in k: x[1],x[2]=look(x[1]); fix(x[5])
    for f in res: f[2],f[3]=look(f[2]); fix(f[4])
    return sorted(res,key=lambda f:f[0])
def members(path):
    b=open(path,'rb').read(); p=8
    while p<len(b):
        h=b[p:p+60]; z=int(h[48:58]); s,e=p+60,p+60+z; p=e+z%2; n=h[:16].strip()
        if n.startswith(b'#1/'): k=int(n[3:]); n=b[s:s+k].rstrip(b'\0'); s+=k
        if b[s:s+4]==b'\xcf\xfa\xed\xfe': yield n.decode(),b[s:e]
if __name__=='__main__':
    import sys,time
    t=time.time(); o=Obj(open(sys.argv[1],'rb').read()); print(len(o.sym),'symbols'); f=functions(o); print(len(f),'functions',f[1][:4],len(f[1][4])); l=lines(o); print(len(l),l[:5],time.time()-t)
