#!/usr/bin/env python3
"""edits.py SEED STEPS [daemon]: a two-package project; each step changes one or two files to another variant,
then `check` in place (incremental) is compared with `check` of a clean copy. With `daemon` the edited one uses a daemon of its own."""
import sys,os,random,subprocess,shutil,re,collections
WORK=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),'work'); N=os.environ['NEWB']
seed,steps=int(sys.argv[1]),int(sys.argv[2]); daemon='daemon' in sys.argv; R=random.Random(seed)
W=f'{WORK}/tmp/edit{seed}{"d" if daemon else ""}'; shutil.rmtree(W,ignore_errors=True)
V={}
V['dep/src/lib.shiba']=lambda c:f'''pub trait DTr {{
    type X
    fn d(&self, x: &str) -> {c("&'static str","&str","Al<'_>")}
    fn e(&self) -> Self::X
}}
pub trait Sup<'t>{c("",": 't")} {{
    type Y
    fn y(&self) -> {c("Self::Y","&'t str")}
}}
pub type Al<'a> = {c("&'a str","&'static str")}
pub type Hd<'a> = {c("DS<'a>","DS<'static>")}
pub struct DS{c("<'a>","")} {{
    pub s: {c("&'static str","&'static str")}
}}
'''.replace("DS<'a> {\n    pub s: &'static str","DS<'a> {\n    pub s: &'a str")
V['app/src/tr.shiba']=lambda c:f'''use dep::Sup
use pkg::al::Own
pub trait Tr{c("",": Sup<'static>",": 'static","")} {{
    type X
    type G<'g>
    const C: fn({c("&'static str","&str")}) -> &'static str
    fn m<'a>(&self, x: &'a str) -> {c("&'a str","&'static str","Own<'a>")}
    fn g(&self) -> {c("Self::X","Self::G<'_>","&str")}
}}
'''
V['app/src/al.shiba']=lambda c:f'''pub type Own<'a> = {c("&'a str","&'static str")}
pub type Val<'a> = {c("&'a str","&'static str")}
'''
V['app/src/st.shiba']=lambda c:c('''pub struct S<'q> {
    pub s: &'q str
}
''','''use std::cell::Cell
pub struct S<'q> {
    pub s: &'q str
    pub c: Cell<Option<&'q str>>
}
''','''pub struct S {
    pub s: &'static str
}
''')
V['app/src/im.shiba']=lambda c:f'''use dep::{{Al, DS, DTr, Hd, Sup}}
use pkg::al::{{Own, Val}}
use pkg::st::S
use pkg::tr::Tr
impl{c("<'t>"," ")} Sup<{c("'t","'static")}> for S{c("<'_>","")} {{
    type Y = &'static str
    fn y(&self) -> &'static str {{ "y" }}
}}
impl Tr for S{c("<'_>","")} {{
    type X = {c("&'static str","&'static str","Val<'static>")}
    type G<'g> = {c("&'g str","Val<'g>","&'static str")}
    const C: fn({c("&'static str","&str")}) -> &'static str = |x| "c"
    fn m<'a>(&self, x: &'a str) -> {c("&'a str","Own<'a>","&'static str")} {{ {c("x",'"m"')} }}
    fn g(&self) -> {c("&'static str","&str","Self::X","Self::G<'_>")} {{ {c('"m"',"self.s",'"m"')} }}
}}
'''.replace("impl  Sup<'t>","impl<'t> Sup<'t>")
V['app/src/id.shiba']=lambda c:f'''use dep::{{Al, DS, DTr, Hd}}
impl DTr for {c("DS","DS<'_>","Hd<'_>","DS<'static>")} {{
    type X = {c("&'static str","Al<'static>")}
    fn d(&self, x: &str) -> {c("&'static str","Al<'_>","&str")} {{ {c('"d"',"self.s")} }}
    fn e(&self) -> {c("Self::X","&'static str")} {{ {c('"e"',"self.s")} }}
}}
'''
V['app/src/main.shiba']=lambda c:f'''use dep::{{DS, DTr}}
use pkg::st::S
use pkg::tr::Tr
fn f<T: Tr>(t: &T, x: &str) -> usize {{ t.m(x).len() }}
fn h<'a, T: DTr>(t: &T, x: &'a str) -> {c("usize","&'a str","&'static str","usize")} {{ t.d(x){c(".len()","","","")} }}
fn main() {{
    println!("{{}}", 1)
}}
'''
for k in('id',): pass
TOML={'dep/shiba.toml':'[package]\nname = "dep"\nversion = "0.1.0"\n','app/shiba.toml':'[package]\nname = "app"\nversion = "0.1.0"\n\n[dependencies]\ndep = { path = "../dep" }\n'}
SHAPE={}
def make(k,shape):
    it=iter(shape); return V[k](lambda *a:a[next(it)%len(a)])
def rnd(): return [R.randrange(60) for _ in range(12)]
def put(root,k,t):
    p=f'{root}/{k}'; os.makedirs(os.path.dirname(p),exist_ok=True)
    if not os.path.exists(p) or open(p).read()!=t: open(p,'w').write(t)
env=dict(os.environ)
env.update(SHIBA_DAEMON='0',SHIBA_SHARED_CACHE='')
denv=dict(env,SHIBA_DAEMON='1',SHIBA_HOME=W+'/home',SHIBA_DAEMON_IDLE='60',XDG_RUNTIME_DIR=W+'/r') if daemon else env
os.makedirs(W+'/home',exist_ok=True); os.makedirs(W+'/r',mode=0o700)
def chk(root,e):
    try:p=subprocess.run([N,'check','--errors-only','--error-limit','0'],cwd=root+'/app',env=e,capture_output=True,text=True,timeout=90)
    except subprocess.TimeoutExpired: return 'TIMEOUT'
    return f'{p.returncode}\n'+p.stdout+p.stderr
inc=W+'/x/p'; cl=W+'/y/p'
for k in V: SHAPE[k]=[0]*12
T=collections.Counter()
def norm(s): return re.sub(r'(?m)^.*(Finished|Checking|checked|in \d).*\n','',s).replace('/y/p','/x/p')
prev=None
for st in range(steps):
    back=prev is False and R.random()<.6 and seed!=1   # undo the last edit: bad to good
    if back: SHAPE.update(LAST)
    elif prev or st==0: LAST={k:list(v) for k,v in SHAPE.items()}
    for k in ([] if st==0 or back else R.sample(sorted(V),R.choice([1,1,1,2]))):
        s=list(SHAPE[k]); s[R.randrange(12)]=R.randrange(60)
        if R.random()<.25: s=[0]*12
        elif R.random()<.2: s=[x if R.random()<.7 else R.randrange(60) for x in s]
        SHAPE[k]=s
    for root in(inc,):
        for k,t in TOML.items(): put(root,k,t)
        for k in V: put(root,k,make(k,SHAPE[k]))
    shutil.rmtree(cl,ignore_errors=True)
    for k,t in TOML.items(): put(cl,k,t)
    for k in V: put(cl,k,make(k,SHAPE[k]))
    a,b=norm(chk(inc,denv)),norm(chk(cl,env)); ok=b[0]=='0'; T[('good' if prev else 'bad' if prev is not None else 'start')+'->'+('good' if ok else 'bad')]+=1; prev=ok
    for c in set(re.findall(r'E\d{4}',b)): T[c]+=1
    if a!=b or 'panick' in a+b or 'TIMEOUT' in a+b:
        T['DIFFERENT']+=1; q=f'{WORK}/out/edit{seed}{"d" if daemon else ""}-{st}'; shutil.rmtree(q,ignore_errors=True); shutil.copytree(cl,q,ignore=shutil.ignore_patterns('target')); open(q+'/inc.txt','w').write(a); open(q+'/clean.txt','w').write(b); print('DIFFERENT',q,flush=True)
if daemon: print(subprocess.run([N,'daemon','stop'],env=denv,capture_output=True,text=True))
print(dict(T)); shutil.rmtree(W,ignore_errors=True)
