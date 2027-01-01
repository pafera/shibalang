#!/usr/bin/env python3
"""run.py FILE [-v] [-x] [-k NAME]: cases `//# name` after a common start. rustc / new / old verdicts.
-v shows messages; -x runs those new accepts (with the address sanitizer); -a runs all accepted by new."""
import sys,re,subprocess,os,concurrent.futures as cf,shutil
WORK=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),'work')
N=os.environ['NEWB'];O=os.environ['OLDB']
a=sys.argv; f=a[1]; v='-v' in a; x='-x' in a; al='-a' in a; k=a[a.index('-k')+1] if '-k' in a else ''
pre,*rest=re.split(r'(?m)^//# (.*)\n',open(f).read())
progs=[(n,b) for n,b in zip(rest[::2],rest[1::2]) if k in n]
D=WORK+'/tmp/'+os.path.basename(f); shutil.rmtree(D,ignore_errors=True); os.makedirs(D)
env=dict(os.environ); env['SHIBA_DAEMON']='0'
def r(c,cwd,**e):
    try:p=subprocess.run(c,capture_output=True,text=True,timeout=60,env={**env,**e},cwd=cwd,errors='replace')
    except subprocess.TimeoutExpired:return 99,'TIMEOUT'
    return p.returncode,p.stdout+p.stderr
def one(q):
    i,(n,b)=q;w=f'{D}/{i}';os.makedirs(w)
    if 'fn main' not in b:b+='\nfn main() {}\n'
    for e in('rs','shiba'):open(f'{w}/p.{e}','w').write('// '+n+'\n'+pre+b)
    rc=r(['rustc','+1.97.1','--edition','2024','-Awarnings','--emit=metadata','-o','p.rmeta','p.rs'],w)
    ne=r([N,'check','--errors-only','--error-limit','0','p.shiba'],w);ol=r([O,'check','--errors-only','--error-limit','0','p.shiba'],w)
    ou='';ran=None
    if ne[0]==0 and (al or x and rc[0]!=0):
        q=r([N,'run','p.shiba'],w,SHIBA_SANITIZE='1',ASAN_OPTIONS='detect_leaks=0')
        ou=('ASAN! ' if 'AddressSanitizer' in q[1] else '')+f'exit {q[0]}: '+(re.search(r'AddressSanitizer:? ?.*',q[1]) or [q[1]])[0][:230]
    return i,n,rc,ne,ol,ou
codes=lambda t:','.join(dict.fromkeys(re.findall(r'(E\d{4})',t))) or t.strip()[:80]
with cf.ThreadPoolExecutor(4) as ex:
    for i,n,rc,ne,ol,ou in ex.map(one,enumerate(progs)):
        g=lambda z:'ok' if z[0]==0 else codes(z[1])
        rr,nn,oo=rc[0]==0,ne[0]==0,ol[0]==0
        t='same' if rr==nn else('ACCEPTS' if nn else('REFUSED' if oo else 'refused-b'))
        print(f'{t:9}{i:3} {n[:58]:58} rustc={g(rc)} new={g(ne)} old={g(ol)} {ou!r}',flush=True)
        if v: print('   rustc:',rc[1][:500],'\n   new:',ne[1][:900])
