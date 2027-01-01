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
struct Os<'q: 'static> { s: &'q u8 }
struct Ob<'q, T: 'q> { s: &'q u8, t: T }
struct M<'q, T> { t: &'q mut T }
trait D<T> { fn d(&self, t: T); }
trait L<'l> { fn l(&self) -> &'l str; }
trait I { type X; }
'''.splitlines()
def leaf(r):
    return R.choice([lambda:('&',r(),'str'),lambda:('&',r(),'str'),lambda:('Q',r()),lambda:('V',r()),lambda:('N',r()),lambda:('fnos',r()),lambda:('dynL',r(),r()),lambda:'u8'])()
def tree(d,r):
    if d==0 or R.random()<.15: return leaf(r)
    t=lambda:tree(d-1,r)
    k=R.choice(['&','&mut','Vec','Cell','Opt','dynD','dynI','fnin','fnout','fnio','Fnin','Fnio','*mut','*const','fnob','fnob','fnref','tup','W','M','&dynD','&dynI','arr'])
    if k in('&','&mut'): return (k,r(),t())
    if k=='fnob': return (k,r(),t())
    if k=='fnref': return (k,r(),r(),t())
    if k in('dynD','dynI','&dynD','&dynI','M'): return (k,r(),t())
    if k in('Fnin','Fnio'): return (k,r(),t())
    if k=='tup': return (k,t(),t())
    return (k,t())
def show(t):
    if isinstance(t,str): return t
    k=t[0]; a=[show(x) for x in t[1:]]
    sp=lambda r:'' if r=='' else r+' '
    if k=='&': return '&'+sp(a[0])+a[1]
    if k=='&mut': return '&'+sp(a[0])+'mut '+a[1]
    lt=lambda r:"'_" if r=='' else r
    if k=='fnos': return f'fn(Os<{lt(a[0])}>)'
    if k=='fnob': return f'fn(Ob<{lt(a[0])}, {a[1]}>)'
    if k=='fnref': return f'fn(&{sp(a[0])}&{sp(a[1])}u8, {a[2]}) -> {a[2]}'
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
def prog(i):
    hd=R.choice(['P','P','Q','Qe','T'])   # header: none, named, elided, the trait's lifetime
    own=R.choice([[],["'a"],["'a","'b"]])
    tl=["'t"] if hd=='T' else []
    pool=['','',"'static"]+own*2+tl*2
    d=R.choice([1,1,2])
    r=lambda:R.choice(pool)
    has=R.random()<.6
    ins=[tree(d,r) for _ in range(R.choice([0,1,1,2]))]
    out=tree(d,r) if R.random()<.65 else None
    p=R.choice([0,.15,.3])
    ihead=["'h"] if hd=='Q' else []
    ipool=pool+ihead
    ir=lambda:R.choice(ipool)
    self_=R.random()<.15
    ins2=[mut(x,ir,p) for x in ins]; out2=mut(out,ir,p) if out else None
    ren=R.random()<.2 and len(own)==2     # the impl's names swapped
    sw=lambda s:s.replace("'a","'zz").replace("'b","'a").replace("'zz","'b") if ren else s
    wh=''
    if len(own)==2 and R.random()<.35: wh=" where 'b: 'a"
    wh2=wh if R.random()<.8 else ''
    g='<'+', '.join(own)+'>' if own else ''
    lent=R.random()<.6 and hd!='P'
    ol=R.choice(own+tl) if own+tl else "'static"
    big={'Q':"'h",'Qe':None,'T':"'t",'P':None}[hd]
    oty=R.choice(["&'x Self"]+(["&'x &%s u8"%big,"fn(&'x &%s u8)"%big] if big else []))
    olp=R.choice(['in','in','both'])
    def sig(ins,out,rc,f):
        a=([rc] if has else [])+[f'x{j}: {f(show(x))}' for j,x in enumerate(ins)]
        if lent: a.append(f'xo: Option<@O{f(ol)}@>')
        return f'fn f{g}('+', '.join(a)+')'+(f' -> {f(show(out))}' if out else '')
    rc=R.choice(['&self','&self','&mut self','self'])
    st='Self' if self_ else None
    tr=f"K{i}<'t>" if hd=='T' else f'K{i}'
    tb=': Sized'
    ti=f"K{i}<'t>" if hd=='T' else f'K{i}'
    im={'P':'impl','T':"impl<'t>",'Q':"impl<'h>",'Qe':'impl'}[hd]
    ty={'P':'P','T':"Q<'t>",'Q':"Q<'h>",'Qe':"Q<'_>"}[hd]
    d1="@Dtype O<'x>;@" if lent else ''; d2=f"@Dtype O<'x> = {oty};@" if lent else ''
    return f"trait {tr}{tb} {{ {d1}{sig(ins,out,rc,lambda s:s)}{wh}; }} {im} {ti} for {ty} {{ {d2}{sig(ins2,out2,rc,sw)}{sw(wh2)} {{ loop {{}} }} }}"
rs=lambda p:re.sub(r'@D.*?@','',re.sub(r"@O(.*?)@",r"Cell<&\1 u8>",p))
sh=lambda p:re.sub(r'@D(.*?)@',r'\1 ',re.sub(r"@O(.*?)@",r"Self::O<\1>",p)).replace('; fn','; fn')
D=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),f'work/tmp/g3{seed}'); os.makedirs(D,exist_ok=True)
progs=[prog(i) for i in range(n)]
OK=lambda codes:codes<= {'E0053','E0308'}
def rust(ps):
    open(D+'/p.rs','w').write('\n'.join(PRE+[rs(p) for p in ps]+['fn main() {}'])+'\n')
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
open(D+'/p.shiba','w').write('\n'.join(PRE+[sh(p) for p in progs]+['fn main() {}'])+'\n')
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
    open(D+'/one.shiba','w').write('\n'.join(PRE+[sh(p),'fn main() {}'])+'\n')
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
    if k in('UNSOUND?','REFUSED') or '-v' in sys.argv and r!=h: print(k,sh(p),s.get(i,[''])[0][:200] if h else '')
print(seed,len(progs),dict(c))
