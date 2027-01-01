#!/usr/bin/env python3
"""pack.py FILE [-v] [-k NAME] [-a]: many cases in ONE program, a `mod` each; one process at a time.
Cases start with `//# name`; what comes before the first is shared. Verdict of a case: is there an error on its lines.
Prints the cases where new and rustc differ (-a: all). Errors: -v. -1: each case as a program of its own."""
import sys,re,json,subprocess,os,shutil
WORK=os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))),'work')
N=os.environ['NEWB'];O=os.environ['OLDB']
a=sys.argv;f=a[1];v='-v' in a;al='-a' in a;k=a[a.index('-k')+1] if '-k' in a else ''
pre,*rest=re.split(r'(?m)^//# (.*)\n',open(f).read())
cs=[(n,b) for n,b in zip(rest[::2],rest[1::2]) if k in n]
env=dict(os.environ);env.update(SHIBA_DAEMON='0',SHIBA_THREADS='1')
def r(c,cwd):
    p=subprocess.run(['prlimit','--as=4294967296','timeout','120','nice','-n','15']+c,capture_output=True,text=True,env=env,cwd=cwd,errors='replace')
    return p.returncode,re.sub(r'\x1b\[[0-9;]*m','',p.stdout+p.stderr)
def judge(cs,D):
    shutil.rmtree(D,ignore_errors=True);os.makedirs(D)
    s='#![allow(warnings)]\n'+pre;own=[]
    for i,(n,b) in enumerate(cs):
        st=s.count('\n')+1
        s+=f'mod c{i} {{ use super::*; // {n}\n'+b.replace('fn main(','pub fn main_(')+'}\n';own.append((st,s.count('\n')))
    s+='fn main() {}\n'
    for e in('rs','shiba'):open(f'{D}/p.{e}','w').write(s)
    out=[]
    for name,c in(('rustc',['rustc','+1.97.1','--edition','2024','-Awarnings','--emit=metadata','-o','p.rmeta','p.rs']),
              ('new',[N,'check','--errors-only','--error-limit','0','--json','p.shiba']),('old',[O,'check','--errors-only','--error-limit','0','--json','p.shiba'])):
        if name!='rustc' and not os.path.exists(c[0]): out.append([None]*len(cs));continue
        rc,t=r(c,D);per=[[] for _ in cs];stray=[]
        if name=='rustc':found=[([int(m[1])] if (m:=re.search(r'p\.rs:(\d+)',b)) else [],b) for b in re.split(r'(?m)^(?=error)',t) if b.startswith('error') and 'aborting' not in b and 'could not' not in b]
        else:
            try:ds=json.loads(t[t.index('{'):])['diagnostics']
            except ValueError:ds=[];stray.append('no JSON: '+t[-300:])
            found=[([d['spans'][0]['line']] if d['spans'] else [],f"error[{d['code']}] {d['spans'][:1] and str(d['spans'][0]['line'])}: {d['message']}") for d in ds if d['severity']=='error']
        for ls,b in found:
            w=[i for i,(x,y) in enumerate(own) if ls and x<=ls[0]<=y]
            if w:per[w[0]].append(b)
            else:stray.append(b[:300])
        if stray:print(f'!! {name}: outside the cases:',*stray[:4],sep='\n')
        if rc and not any(per) and not stray:print(f'!! {name} exit {rc}:',t[-500:])
        out.append(per)
    return out
code=lambda bs:'?' if bs is None else ','.join(dict.fromkeys((re.findall(r'^(?:\S+ )?error\[(\w+)\]',b) or ['err'])[0] for b in bs)) or 'ok'
D=WORK+'/tmp/pack-'+os.path.basename(f)
if '-1' in a:
    R=[[],[],[]]
    for c in cs:
        for x,y in zip(R,judge([c],D)):x+=y
else:R=judge(cs,D)
if '-l' in a:   # lines with an error for rustc and none for new
    ln=lambda bs:{int(m[1]) for b in bs for m in [re.search(r'p\.rs:(\d+)|error\[\w*\] (\d+):',b)] if m for m in [re.search(r'(\d+)',m[0].replace(re.match(r'(error\[\w*\])?',m[0])[0],''))]}
    src=open(D+'/p.shiba').read().split('\n');q=0
    for (n,b),rc,ne in zip(cs,R[0],R[1]):
        for l in sorted(ln(rc)-ln(ne)):q+=1;print('LINE',n,'|',src[l-1][:230],'| new has',code(ne))
    print(q,'lines');sys.exit()
cnt={}
for (n,b),rc,ne,ol in zip(cs,*R):
    t='same' if ne is None or bool(rc)==bool(ne) else('ACCEPTS' if rc else('REFUSED' if ol is not None and not ol else 'refused-b'))
    cnt[t]=cnt.get(t,0)+1
    if al or t!='same':
        print(f'{t:9} {n[:70]:70} rustc={code(rc)} new={code(ne)} old={code(ol)}')
        if v:print('  R '+'\n  R '.join(''.join(rc)[:700].splitlines()));print('  N '+'\n  N '.join(''.join(ne or [])[:900].splitlines()))
print(cnt)
