#!/usr/bin/env python3
"""rgen.py SEED COUNT [MODE]: random traits, impls and callers, in batches of modules; rustc against new and old.
Each batch is checked, modules with errors are taken out, and the rest is checked again till it is clean.
Differences go to out/rgen-SEED.txt. MODE: sig (bodies loop), clause (sig with a clause stronger in the impl), call (also callers), body (bodies return a parameter)."""
import sys,re,subprocess,os,random,collections,shutil,concurrent.futures as cf
WORK=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),'work')
N=os.environ['NEWB'];O=os.environ['OLDB']
PRE='''#![allow(dead_code,unused,non_camel_case_types)]
use std::cell::{Cell,RefCell}; use std::rc::Rc;
pub struct Q<'q> { pub s: &'q str }
pub struct V<'q> { pub s: Cell<Option<&'q str>> }
pub struct C2<'q> { pub f: fn(&'q str) }
pub struct W<T> { pub t: T }
pub trait Sh { fn sh(&self) -> u8; }
pub trait L<'l> { fn l(&self) -> &'l str; }
pub trait D<T> { fn d(&self, t: T); }
pub trait It { type I; }
pub type Al<'z> = Q<'z>;
pub type Rf<'z, T> = &'z T;
'''
class G:
    def __init__(s,R): s.R=R
    def tree(s,d,pool,leaves):
        R=s.R; r=lambda:R.choice(pool); t=lambda:s.tree(d-1,pool,leaves)
        if d<=0 or R.random()<.2:
            if leaves and R.random()<.5:
                l=R.choice(leaves); return ('leaf',l,r()) if l=='G' else ('leaf',l)
            return R.choice([lambda:('ref',r(),'str'),lambda:('ref',r(),'str'),lambda:('Q',r()),lambda:('V',r()),lambda:('C2',r()),lambda:('Two',r(),r()),lambda:('Al',r()),lambda:('dynL',r(),r()),lambda:('dynSh',r()),lambda:('hr',R.randrange(9)),lambda:('u8',)])()
        k=R.choice(['ref','ref','mut','Rf','Vec','Cell','Opt','W','tup','fnin','fnout','fnio','Fn','Fnio','dynD','dynI','rdynD','rdynSh','arr','Rc','fnref'])
        if k in('ref','mut','Rf'): return (k,r(),t())
        if k=='fnref': return (k,r(),t(),t())
        if k=='tup': return (k,t(),t())
        if k in('Fn','Fnio','dynD','dynI','rdynD'): return (k,r(),t())
        if k=='rdynSh': return (k,r())
        return (k,t())
HR=["fn(&str) -> &str","fn(&str, &str) -> u8","fn(&str) -> &'static str","fn(&'static str) -> &str","Box<dyn Fn(&str) -> &str>","fn(Q<'_>) -> Q<'_>","fn(&Q<'_>) -> u8","fn(&str) -> Q<'_>","fn(&mut Vec<&str>)"]
def isr(x): return isinstance(x,str) and (x=='' or x[0]=="'")
def show(t,leaf):
    if isinstance(t,str): return t
    k=t[0]; sp=lambda r:'' if r=='' else r+' '; lt=lambda r:r or "'_"; S=lambda x:show(x,leaf)
    if k=='leaf': return leaf(t)
    if k=='u8': return k
    if k=='hr': return HR[t[1]] if isinstance(t[1],int) else t[1]
    if k=='ref': return '&'+sp(t[1])+S(t[2])
    if k=='mut': return '&'+sp(t[1])+'mut '+S(t[2])
    if k=='Rf': return f'Rf<{lt(t[1])}, {S(t[2])}>'
    if k in('Q','V','C2','Al'): return f'{k}<{lt(t[1])}>'
    if k=='Two': return f'(Q<{lt(t[1])}>, C2<{lt(t[2])}>)'
    if k=='dynL': return f'Box<dyn L<{lt(t[1])}> + {lt(t[2])}>'
    if k=='dynSh': return 'Box<dyn Sh>' if t[1]=='' else f'Box<dyn Sh + {t[1]}>'
    if k=='rdynSh': return f'&{sp(t[1])}dyn Sh'
    if k=='Opt': return f'Option<{S(t[1])}>'
    if k in('Vec','Cell','W','Rc'): return f'{k}<{S(t[1])}>'
    if k=='tup': return f'({S(t[1])}, {S(t[2])})'
    if k=='arr': return f'[{S(t[1])}; 2]'
    if k=='fnin': return f'fn({S(t[1])})'
    if k=='fnout': return f'fn() -> {S(t[1])}'
    if k=='fnio': return f'fn({S(t[1])}) -> {S(t[1])}'
    if k=='fnref': return f'fn(&{sp(t[1])}{S(t[2])}) -> {S(t[3])}'
    if k=='Fn': return f'Box<dyn Fn({S(t[2])}) + {lt(t[1])}>'
    if k=='Fnio': return f'Box<dyn Fn({S(t[2])}) -> {S(t[2])} + {lt(t[1])}>'
    if k=='dynD': return f'Box<dyn D<{S(t[2])}> + {lt(t[1])}>'
    if k=='dynI': return f'Box<dyn Iterator<Item = {S(t[2])}> + {lt(t[1])}>'
    if k=='rdynD': return f'&{sp(t[1])}dyn D<{S(t[2])}>'
    raise Exception(k)
def rmap(t,f):
    if isr(t): return f(t)
    if not isinstance(t,tuple): return t
    return (t[0],)+tuple(rmap(x,f) for x in t[1:]) if t[0]!='leaf' else t[:2]+tuple(f(x) for x in t[2:])
def prog(seed,mode):
    if mode=='clause':
        # a signature pair as of `sig`, and a clause that is stronger in the impl: never to be accepted
        p=prog(seed,'sig').split('\n'); k=0
        for i,l in enumerate(p):
            if l.startswith('  fn m'):
                a=l[6:]; b="'zb"+(", 'zb2" if 0 else ''); lf="'zb" if k==0 else "'static"; k+=1
                if a.startswith('<'):
                    g,a=a[1:].split('>',1); g=[x.strip() for x in g.split(',')]
                else: g=[]
                g=[x for x in g if x[0]=="'"]+["'zb"]+[x for x in g if x[0]!="'"]+[f'Zz: L<{lf}>']
                a='(zz: Option<(Zz, &'+"'zb u8)>"+('' if a[1]==')' else ', ')+a[1:]
                for rv in("&'a self","self: &'a Self","&mut self","&self","self"):
                    if f', {rv}' in a[:60]:
                        t=a.index(f', {rv}'); rest=a[t+2+len(rv):]; a='('+rv+', '+a[1:t]+rest; break
                p[i]='  fn m<'+', '.join(g)+'>'+a
        return '\n'.join(p)
    R=random.Random(seed); g=G(R); c=R.choice; ch=lambda p:R.random()<p
    # header: (declared lifetimes, type params, written, the same with all named, more lifetimes)
    H=c([([],'','P','P',[]),([],'','P','P',[]),(['h'],'',"Q<'h>","Q<'h>",[]),([],'',"Q<'_>","Q<'n>",['n']),([],'',"Q","Q<'n>",['n']),([],'','&P',"&'n P",['n']),(['h'],'',"&Q<'h>","&'n Q<'h>",['n']),
      ([],'',"&Q<'_>","&'n Q<'o>",['n','o']),(['h'],'',"(Q<'h>, C2<'_>)","(Q<'h>, C2<'n>)",['n']),([],'',"V<'_>","V<'n>",['n']),([],'',"C2<'_>","C2<'n>",['n']),([],'T','T','T',[]),([],'T','&T',"&'n T",['n']),([],'T','W<T>','W<T>',[]),
      ([],'',"Box<dyn L<'_> + '_>","Box<dyn L<'n> + 'o>",['n','o']),([],'',"&dyn Sh","&'n (dyn Sh + 'n)",['n']),([],'',"Box<dyn Sh>","Box<dyn Sh>",[]),([],'',"Al<'_>","Q<'n>",['n']),(['h'],'',"Q<'h>","Q<'h>",[]),([],'',"Q<'static>","Q<'static>",[]),([],'',"(Q<'_>, &str)","(Q<'n>, &'o str)",['n','o'])])
    hl=["'"+x for x in H[0]]; hn=["'"+x for x in H[4]]
    tl=c([[],[],["'t"],["'t","'u"]]); rp=ch(.3)
    il=list(hl)
    for x in tl:
        if ch(.5): il.append("'i"+x[1:])
    targ=[c(il+["'static"]) if il else "'static" for x in tl]
    for x in list(il):
        if x not in targ and x not in hl: il.remove(x)
    if tl and not hl and ch(.15): targ[0]="'_"
    amb=il+["'static"]
    hasX=ch(.5); hasG=ch(.35); hasY=ch(.25); hasC=ch(.25); own=c([[],["'a"],["'a"],["'a","'b"]]); mt=ch(.2)
    dep=lambda:c([0,1,1,2])
    Rval=g.tree(1,amb,['Self'] if ch(.3) else []) if rp else None
    Xval=g.tree(1,amb,['Self'] if ch(.15) else []) if hasX else None
    Gval=g.tree(1,amb+["'g","'g","'g"],['Self'] if ch(.3) else []) if hasG else None
    Yval=g.tree(1,amb,[]) if hasY else None
    Yl=ch(.4) and bool(tl)
    leaves=['Self']+(['X']*2 if hasX else [])+(['G']*2 if hasG else [])+(['Y'] if hasY else [])+(['R'] if rp else [])+(['U'] if mt else [])
    pool=['','']+["'static"]+own*2+tl*2
    recv=c(['','self','&self','&self',"&mut self"]+(["&'a self","self: &'a Self"] if own else []))
    ins=[g.tree(dep(),pool,leaves) for _ in range(c([0,1,1,2]))]
    out=g.tree(dep(),pool,leaves) if ch(.75) else None
    if mode=='body' and ins: out=ins[0]
    ow="Sup<'t>" if Yl else 'Sup'
    def tleaf(t):
        k=t[1]
        return {'Self':'Self','X':'Self::X','R':'R','U':'U','Y':f'<Self as {ow}>::Y'}.get(k) or f"Self::G<{t[2] or chr(39)+'_'}>"
    owi=ow.replace("'t",targ[0]) if tl else ow
    wr=lambda t:show(t,ileaf)
    selfnm=H[2] if ("'_" not in H[2] and '&' not in H[2] and H[2]!='Q') else None
    def sub(m): return lambda r:m.get(r,r)
    def ileaf(t):
        k=t[1]
        if k=='Self': return selfnm if selfnm and ch(.4) else 'Self'
        if k=='U': return 'U'
        if k=='R': return show(Rval,ileaf)
        if k=='X': return 'Self::X' if ch(.5) else show(Xval,ileaf)
        if k=='Y': return f'<Self as {owi}>::Y' if ch(.5) else show(Yval,ileaf)
        if ch(.5): return f"Self::G<{t[2] or chr(39)+'_'}>"
        return show(rmap(Gval,lambda r:(t[2] or "'_") if r=="'g" else r),ileaf).replace("&'_ ",'&')
    p=c([0,0,.12,.3]); ipool=['']+own*2+il+["'static"]
    sm=dict(zip(tl,targ))
    def im(t):
        t=rmap(t,sub(sm)); return rmap(t,lambda r:c(ipool) if ch(p) else r)
    iown=list(own)
    iins=[im(t) for t in ins]; iout=im(out) if out is not None else None
    irecv=recv
    if ch(.12) and recv.startswith('&') : irecv=c(['&self'] + (["&'a self"] if own else [])) if 'mut' not in recv else recv
    if ch(.12) and own:   # leave all of the impl's names out
        f=lambda r:'' if r in own else r
        iins=[rmap(t,f) for t in iins]; iout=iout and rmap(iout,f); iown=[]; irecv=irecv.replace("'a ",'')
    bnd=c(['','','',' where '+c(["'a: 'b","'b: 'a","'a: 'static"])]) if len(own)==2 else c(['','','','',' where '+c((["'a: 't"] if tl and own else [])+(["Self: 'a","'a: 'static"] if own else [])+(["U: 'a"] if own and mt else [])+['i32: Copy'][:0]) if own else ''])
    ib=bnd.replace("'t",targ[0]) if tl else bnd
    if ch(.1): ib=''
    if len(iown)<len(own): ib='' ;
    ps=lambda rc,i,s:', '.join(([rc] if rc else [])+[f'p{n}: {s(t)}' for n,t in enumerate(i)])
    gen=lambda o:('<'+', '.join(o+(['U'] if mt else []))+'>') if o or mt else ''
    tg=tl+(['R'] if rp else []); st=' + '.join(([ow] if hasY else [])+(["'t"] if tl and ch(.12) else []))
    s=[]
    if H[2]=='P' or 'P' in H[2]: s.append('pub struct P {}')
    if hasY: s.append(f"pub trait Sup{chr(60)+chr(39)+'t>' if Yl else ''} {{ type Y; }}")
    s.append(f"pub trait Tr{'<'+', '.join(tg)+'>' if tg else ''}{': '+st if st else ''} {{")
    gw=''
    if hasX: s.append('  type X;')
    if hasG: s.append(f"  type G<'g>{gw};")
    Ct=g.tree(dep(),["'static"]+tl*2,[l for l in leaves if l in('X','Y','R','Self')]) if hasC else None
    if hasC: s.append(f'  const C: Option<{show(Ct,tleaf)}>;')
    s.append(f"  fn m{gen(own)}({ps(recv,ins,lambda t:show(t,tleaf))}){' -> '+show(out,tleaf) if out is not None else ''}{bnd}"+(' where Self: Sized' if not bnd else ', Self: Sized')+';'); s.append('}')
    ig=il+(['T'] if H[1] else []); igs='<'+', '.join(ig)+'>' if ig else ''
    if hasY: s.append(f"impl{igs} {owi} for {H[2]} {{ type Y = {show(Yval,ileaf)}; }}")
    ta=targ+([show(Rval,ileaf)] if rp else [])
    s.append(f"impl{igs} Tr{'<'+', '.join(ta)+'>' if ta else ''} for {H[2]} {{")
    if hasX: s.append(f'  type X = {show(Xval,ileaf)};')
    if hasG: s.append(f"  type G<'g> = {show(Gval,ileaf)}{gw};")
    if hasC:
        ci=rmap(Ct,sub(sm)); ci=rmap(ci,lambda r:c(amb) if ch(p) else r); s.append(f'  const C: Option<{show(ci,ileaf)}> = None;')
    body='p0' if mode=='body' and ins else 'loop {}'
    s.append(f"  fn m{gen(iown)}({ps(irecv,iins,wr)}){' -> '+wr(iout) if iout is not None else ''}{ib} {{ {body} }}"); s.append('}')
    if mode=='call' and out is not None and not H[1]:
        # a caller of the concrete type, all lifetimes named
        nm=H[3]; cl=sorted(set(il+hn+["'c","'d"]+own))
        cp=cl+["'static"]
        def cleaf(t):
            k=t[1]
            if k=='Self': return nm
            if k=='U': return 'u8'
            v={'R':Rval,'X':Xval,'Y':Yval}.get(k)
            if k=='G': v=rmap(Gval,lambda r:t[2] if r=="'g" else r)
            return show(v,cleaf)
        fill=lambda t:rmap(rmap(t,sub(sm)),lambda r:c(cp) if r=='' or r=="'_" else (c(cp) if ch(.15) else r))
        rt={'':'', 'self':nm}.get(recv, '&'+("'a " if own else "'c ")+('mut ' if 'mut' in recv else '')+nm)
        a=([f's: {rt}'] if recv else [])+[f'p{n}: {show(fill(t),cleaf)}' for n,t in enumerate(ins)]
        nn=['p%d'%n for n in range(len(ins))]
        tr='Tr'+('<'+', '.join([x if x!="'_" else "'c" for x in targ]+([show(Rval,cleaf)] if rp else []))+'>' if ta else '')
        call=c(['ufcs','ufcs','dot']) if recv else 'ufcs'
        e=f"s.m({', '.join(nn)})" if call=='dot' else f"<{nm} as {tr}>::m({', '.join((['s'] if recv else [])+nn)})"
        s.append(f"fn call<{', '.join(cl)}>({', '.join(a)}) -> {show(fill(out),cleaf)} {{ {e} }}")
    return '\n'.join(s)
env=dict(os.environ); env['SHIBA_DAEMON']='0'
def cmd(kind,w):
    if kind=='rustc': c=['rustc','+1.97.1','--edition','2024','-Awarnings','--emit=metadata','--error-format=short','-o','p.rmeta','p.rs']
    else: c=[N if kind=='new' else O,'check','--errors-only','--error-limit','0','p.shiba']
    try:p=subprocess.run(c,capture_output=True,text=True,timeout=90,env=env,cwd=w,errors='replace')
    except subprocess.TimeoutExpired:return 99,'TIMEOUT'
    return p.returncode,p.stdout+p.stderr
def judge(kind,ps,w):
    """name -> list of codes ([] accepted)"""
    left=dict(ps); res={}
    for turn in range(12):
        src=PRE; at=[]; line=src.count('\n')+1
        for n,b in left.items():
            m=f'mod m{n} {{ use super::*;\n{b}\n}}\nfn use_{n}() {{}}\n'; k=m.count('\n'); at.append((line,line+k-1,n)); src+=m; line+=k
        src+='fn main() {}\n'
        open(f'{w}/p.{"rs" if kind=="rustc" else "shiba"}','w').write(src)
        rc,out=cmd(kind,w)
        if rc==0: break
        bad=collections.defaultdict(list)
        if kind=='rustc': hits=[(int(l),c or ('SIG' if 'match' in m else 'GATBOUND' if 'missing required bound' in m else 'LIFE' if 'live long' in m else 'E?')) for l,c,m in re.findall(r'(?m)^p\.rs:(\d+):\d+: error(?:\[(E\d+)\])?:? ?(.*)',out)]
        else:
            hits=[(int(l),c+' '+m[:200]) for l,c,m in re.findall(r'(?m)^p\.shiba:(\d+):\d+: error\[(E\d+)\]: (.*)',out)]
        for l,c in hits:
            for a,b,n in at:
                if a<=l<=b: bad[n].append(c)
        if not bad:
            if len(left)==1: res[next(iter(left))]=['CRASH '+out[:300]]; left={}; break
            # unknown place: halve
            items=list(left.items()); h=len(items)//2; res.update(judge(kind,items[:h],w)); res.update(judge(kind,items[h:],w)); return res
        for n,c in bad.items(): res[n]=c; left.pop(n)
        if not left: break
    for n in left: res[n]=[] if rc==0 else ['TURNS']
    return res
def batch(a):
    seed,b,size,mode=a; w=f'{WORK}/tmp/rgen{seed}-{mode}/{b}'; os.makedirs(w,exist_ok=True)
    ps=[(b*size+i,prog(seed*10**7+b*size+i,mode)) for i in range(size)]
    r={k:judge(k,ps,w) for k in('rustc','new','old')}; shutil.rmtree(w)
    return [(n,p,r['rustc'][n],r['new'][n],r['old'][n]) for n,p in ps]
if __name__=='__main__':
    seed,count=int(sys.argv[1]),int(sys.argv[2]); mode=sys.argv[3] if len(sys.argv)>3 else 'sig'; size=40
    os.makedirs(WORK+'/out',exist_ok=True); fo=open(f'{WORK}/out/rgen-{mode}-{seed}.txt','w'); T=collections.Counter(); K=collections.Counter()
    import signal
    def end(*a):
        print('STOPPED BY TIME; so far',dict(T),dict(K),flush=True); os._exit(3)
    signal.signal(signal.SIGTERM,end)
    with cf.ThreadPoolExecutor(4) as ex:
        for res in ex.map(batch,[(seed,b,size,mode) for b in range(count//size)]):
            for n,p,r,ne,ol in res:
                t=('ok' if not r else 'no')+('ok' if not ne else 'no')+('ok' if not ol else 'no'); T[t]+=1
                if bool(r)!=bool(ne) or any('CRASH' in x for x in ne):
                    kind={'okno':'REFUSED','nook':'ACCEPTS'}.get(t[:4],'CRASH')
                    if kind=='REFUSED' and any(x[:5]=='E0010' for x in ne): K['syntax']+=1; continue
                    kind+=('' if bool(ne)!=bool(ol) else '-old-too')
                    K[kind+' '+','.join(sorted(set(x.split()[0] for x in (r or ne))))]+=1
                    fo.write(f'//# {seed}/{n} {kind} rustc={",".join(sorted(set(r))) or "ok"} new={" | ".join(ne)[:300] or "ok"} old={" | ".join(ol)[:120] or "ok"}\n{p}\n'); fo.flush()
    print('rustc/new/old',dict(T)); [print(k,v) for k,v in sorted(K.items())]
