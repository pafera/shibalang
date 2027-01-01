# Random trait and impl method signatures; one line each; rustc's verdict against shiba's.
import random,re,subprocess,sys,os,collections
seed,n=int(sys.argv[1]),int(sys.argv[2]); R=random.Random(seed)
S=os.environ['NEWB']
PRE='''#![allow(dead_code)]
use std::cell::Cell;
struct P;
struct Q<'q> { s: &'q str }
struct V<'q> { s: Cell<Option<&'q str>> }
struct N<'q> { f: fn(&'q str) }
struct W<T> { t: T }
struct M<'q, T> { t: &'q mut T }
trait D<T> { fn d(&self, t: T); }
trait L<'l> { fn l(&self) -> &'l str; }
trait I { type X; }
'''.splitlines()
SELF=True
def leaf(r):
    return R.choice([lambda:('&',r(),'str'),lambda:('&',r(),'str'),lambda:('Q',r()),lambda:('V',r()),lambda:('N',r()),lambda:('dynL',r(),r()),lambda:'u8']+([lambda:'Self',lambda:'Self::X',lambda:'Self::X'] if SELF else []))()
def tree(d,r):
    if d==0 or R.random()<.15: return leaf(r)
    t=lambda:tree(d-1,r)
    k=R.choice(['&','&mut','Vec','Cell','Opt','dynD','dynI','fnin','fnout','fnio','Fnin','Fnio','*mut','*const','tup','W','M','&dynD','&dynI','arr'])
    if k in('&','&mut'): return (k,r(),t())
    if k in('dynD','dynI','&dynD','&dynI','M'): return (k,r(),t())
    if k in('Fnin','Fnio'): return (k,r(),t())
    if k=='tup': return (k,t(),t())
    return (k,t())
def show(t):
    if isinstance(t,str): return t
    if t[0]=='raw': return t[1]
    k=t[0]; a=[show(x) for x in t[1:]]
    sp=lambda r:'' if r=='' else r+' '
    if k=='&': return '&'+sp(a[0])+a[1]
    if k=='&mut': return '&'+sp(a[0])+'mut '+a[1]
    lt=lambda r:"'_" if r=='' else r
    if k in 'QVN': return f'{k}<{lt(a[0])}>'
    if k=='dynL': return f'Box<dyn L<{lt(a[1])}> + {lt(a[0])}>'
    if k=='M': return f'M<{lt(a[0])}, {a[1]}>'
    if k=='dynD': return f'Box<dyn D<{a[1]}> + {lt(a[0])}>'
    if k=='dynI': return f'Box<dyn Iterator<Item = {a[1]}> + {lt(a[0])}>'
    if k=='&dynD': return '&'+sp(a[0])+f'dyn D<{a[1]}>'
    if k=='&dynI': return '&'+sp(a[0])+f'dyn Iterator<Item = {a[1]}>'
    if k=='Vec': return f'Vec<{a[0]}>'
    if k=='Cell': return f'Cell<{a[0]}>'
    if k=='Opt': return f'Option<{a[0]}>'
    if k=='W': return f'W<{a[0]}>'
    if k=='arr': return f'[{a[0]}; 2]'
    if k=='fnin': return f'fn({a[0]})'
    if k=='fnout': return f'fn() -> {a[0]}'
    if k=='fnio': return f'fn({a[0]}) -> {a[0]}'
    if k=='Fnin': return f'Box<dyn Fn({a[1]}) + {lt(a[0])}>'
    if k=='Fnio': return f'Box<dyn Fn({a[1]}) -> {a[1]} + {lt(a[0])}>'
    if k in('*mut','*const'): return f'{k} {a[0]}'
    if k=='tup': return f'({a[0]}, {a[1]})'
    raise Exception(k)
isr=lambda x:isinstance(x,str) and (x=='' or x[0]=="'")
def mut(t,r,p):
    if isr(t): return r() if R.random()<p else t
    if isinstance(t,str): return t
    return tuple([t[0]]+[mut(x,r,p) for x in t[1:]])
HD={'P':'P','T':"Q<'t>",'Q':"Q<'h>",'Qe':"Q<'_>",'Te':"Q<'_>",'We':"W<Q<'_>>",'R':"&Q<'_>",'Rn':"&'h str"}
XS={k:['u8','Self','Vec<Self>','Cell<Self>','fn(Self)','Box<dyn D<Self>>'] for k in HD}
XS['Q']+=["&'h str","V<'h>"]*3; XS['Rn']+=["&'h str","V<'h>"]*3; XS['T']+=["&'t str","N<'t>"]*3
def prog(i):
    hd=R.choice(['P','Q','Qe','T','Te','We','R','Rn'])   # header: none, named, elided, the trait's lifetime
    own=R.choice([[],["'a"],["'a","'b"]])
    tl=["'t"] if hd in('T','Te') else []
    pool=['','',"'static"]+own*2+tl*2
    d=R.choice([1,1,2])
    r=lambda:R.choice(pool)
    has=R.random()<.6
    ins=[tree(d,r) for _ in range(R.choice([0,1,1,2]))]
    out=tree(d,r) if R.random()<.65 else None
    p=R.choice([0,.15,.3])
    ihead=["'h"] if hd in('Q','Rn') else []
    ipool=pool+ihead
    ir=lambda:R.choice(ipool)
    self_=R.random()<.15
    ins2=[mut(x,ir,p) for x in ins]; out2=mut(out,ir,p) if out else None
    exp=HD[hd]; x=R.choice(XS[hd]); sub=lambda t: (t if isr(t) else (R.choice([t,('raw',exp)]) if t=='Self' else R.choice([t,('raw',x.replace('Self',exp) if "'_" not in exp else x)]) if t=='Self::X' else t) if isinstance(t,str) else tuple([t[0]]+[sub(y) for y in t[1:]]))
    ins2=[sub(y) for y in ins2]; out2=sub(out2) if out2 else None
    ren=R.random()<.2 and len(own)==2     # the impl's names swapped
    sw=lambda s:s.replace("'a","'zz").replace("'b","'a").replace("'zz","'b") if ren else s
    wh=''
    if len(own)==2 and R.random()<.35: wh=" where 'b: 'a"
    wh2=wh if R.random()<.8 else ''
    g='<'+', '.join(own)+'>' if own else ''
    def sig(ins,out,rc,f):
        a=([rc] if has else [])+[f'x{j}: {f(show(x))}' for j,x in enumerate(ins)]
        return f'fn f{g}('+', '.join(a)+')'+(f' -> {f(show(out))}' if out else '')
    rc=R.choice(['&self','&self','&mut self','self'])
    st='Self' if self_ else None
    tr=f"K{i}<'t>" if hd in('T','Te') else f'K{i}'
    tb=': Sized'
    ti=f"K{i}<'t>" if hd in('T','Te') else f'K{i}'
    im={'P':'impl','T':"impl<'t>",'Q':"impl<'h>",'Qe':'impl','Te':"impl<'t>",'We':'impl','R':'impl','Rn':"impl<'h>"}[hd]
    ty=HD[hd]
    return f"trait {tr}{tb} {{ type X; {sig(ins,out,rc,lambda s:s)}{wh}; }} {im} {ti} for {ty} {{ type X = {x}; {sig(ins2,out2,rc,sw)}{sw(wh2)} {{ loop {{}} }} }}"
D=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),f'work/tmp/s{seed}'); os.makedirs(D,exist_ok=True)
progs=[prog(i) for i in range(n)]
OK=lambda codes:codes<= {'E0053','E0308'}
def rust(ps):
    open(D+'/p.rs','w').write('\n'.join(PRE+ps+['fn main() {}'])+'\n')
    o=subprocess.run(['rustc','--edition','2024','-Awarnings','--error-format=short','--emit=metadata','-o',D+'/p.rmeta',D+'/p.rs'],capture_output=True,text=True).stderr
    e=collections.defaultdict(set)
    for l in o.splitlines():
        m=re.match(r'.*p\.rs:(\d+):\d+: error(?:\[(E\d+)\])?(.*)',l)
        if m: e[int(m[1])-len(PRE)-1].add(m[2] or m[3])
    return e
# Leave out what is not valid by itself, until only the comparison is left.
while True:
    e=rust(progs); bad={i for i,c in e.items() if not OK(c)}
    if not bad: break
    progs=[p for i,p in enumerate(progs) if i not in bad]
open(D+'/p.shiba','w').write('\n'.join(PRE+progs+['fn main() {}'])+'\n')
def shiba(S):
    o=subprocess.run([S,'check','--errors-only','--error-limit','0','p.shiba'],capture_output=True,text=True,cwd=D,env=dict(os.environ,SHIBA_DAEMON='0',NO_COLOR='1'),timeout=60)
    if o.returncode not in(0,1): print('EXIT',S,o.returncode,o.stderr[-300:])
    s=collections.defaultdict(list)
    for l in (o.stdout+o.stderr).splitlines():
        m=re.match(r'p\.shiba:(\d+):\d+: error\[(E\d+)\]: (.*)',l)
        if m: s[int(m[1])-len(PRE)-1].append(m[2]+' '+m[3])
    return s
s=shiba(S)
def alone(p):
    open(D+'/one.shiba','w').write('\n'.join(PRE+[p,'fn main() {}'])+'\n')
    return subprocess.run([os.environ['OLDB'],'check','--errors-only','one.shiba'],capture_output=True,cwd=D,env=dict(os.environ,SHIBA_DAEMON='0'),timeout=60).returncode!=0
c=collections.Counter()
for i,p in enumerate(progs):
    r,h=bool(e.get(i)),bool(s.get(i))
    k=('both refuse' if r else 'both accept') if r==h else ('UNSOUND?' if r else 'REFUSED')
    if k=='REFUSED' and alone(p): k='refused before'
    # rustc wants a lifetime of a where clause, or of the result alone, at the same place.
    if k=='UNSOUND?':
        a,b=p.split('} impl')
        ins=lambda t: re.search(r'fn f.*?\((.*)\)(?: ->|;| where| \{)',t.split(' -> &')[0]).group(1) if re.search(r'fn f.*?\((.*)\)(?: ->|;| where| \{)',t.split(' -> &')[0]) else t
        own=re.findall(r"'[ab]\b",re.search(r'fn f(<[^>]*>)?',a).group(0))
        if ' where ' in p or any(l not in ins(t.split(') ->')[0]+')') for l in own for t in(a,b)): k='early'
    c[k]+=1
    if k in('UNSOUND?','REFUSED') or '-v' in sys.argv and r!=h: print(k,p,s.get(i,[''])[0][:200] if h else '')
print(seed,len(progs),dict(c))
