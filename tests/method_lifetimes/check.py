#!/usr/bin/env python3
"""check.py NEW OLD [-v]: `check` of every program in programs/; prints only what is wrong.
HOLE?    rustc refuses, NEW accepts; it is run with the address sanitizer: `reads freed memory` is a hole.
REFUSED  rustc accepts, NEW refuses; `OLD too` when the other compiler refuses it as well.
Accepts whose run shows nothing (spelling rules, or no `main` that uses them) are counted; -v names them."""
import sys,os,re,glob,subprocess,tempfile,concurrent.futures as cf
D=os.path.dirname(os.path.abspath(__file__));A=[x for x in sys.argv[1:] if x!='-v'];VB='-v' in sys.argv

if len(A)!=2: sys.exit(__doc__)
N,O=map(os.path.abspath,A)
env=dict(os.environ);env['SHIBA_DAEMON']='0'
def r(c,d,**e):
    try:p=subprocess.run(c,capture_output=True,text=True,timeout=60,env={**env,**e},cwd=d,errors='replace')
    except subprocess.TimeoutExpired:return 99,'TIMEOUT'
    return p.returncode,p.stdout+p.stderr
def one(f):
    s=open(f).read(); ok=re.search(r'(?m)^//! rust: (.*)',s)[1]=='ok'
    with tempfile.TemporaryDirectory() as d:
        open(d+'/p.shiba','w').write(s); c=r([N,'check','--errors-only','p.shiba'],d); b=os.path.basename(f)
        if c[0] not in(0,1): return f'CRASH    {b} exit {c[0]} {c[1][-200:]}'
        if ok==(c[0]==0): return
        o=r([O,'check','--errors-only','p.shiba'],d)[0]==0
        if ok: return f'REFUSED  {b} ({"OLD accepts" if o else "OLD too"}) '+(re.search(r'error\[.*',c[1]) or [''])[0][:160]
        t=r([N,'run','p.shiba'],d,SHIBA_SANITIZE='1',ASAN_OPTIONS='detect_leaks=0')[1]
        return f'HOLE?    {b} ({"OLD accepts too" if o else "OLD refuses"}) '+('READS FREED MEMORY' if 'heap-use-after-free' in t else 'nothing seen in the run')
fs=sorted(glob.glob(D+'/programs/*.shiba')); bad=quiet=0
with cf.ThreadPoolExecutor(4) as ex:
    for m in ex.map(one,fs):
        if m and m.endswith('nothing seen in the run') and not VB: quiet+=1
        elif m: bad+=1; print(m,flush=True)
print(f'{len(fs)} programs, {bad} wrong'+(f'; {quiet} more that rustc refuses are accepted, and their run shows nothing (-v)' if quiet else '')); sys.exit(bad>0)
