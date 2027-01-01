#!/usr/bin/env python3
"""fgen.py SEED COUNT: random types with `fn` in them, as the result of a call, used as another such type.
Writes a pack file to stdout (for tools/pack.py)."""
import random,sys
R=random.Random(int(sys.argv[1]));N=int(sys.argv[2])
print("struct V<'b> { r: &'b str }\nstruct Ce<T> { c: std::cell::Cell<T> }\nstruct H<T> { f: fn(T) }\nstruct B<'h> { f: fn(&'h str) -> &'h str }\nfn id<T>(t: T) -> T { t }\ntrait M<'m> { fn mk(&self) -> &'m str; }")
def ty(d,el):
    "a tree; leaves are region slots: ('r', name)"
    rg=lambda:('r',R.choice(['x','x','y','static']+(['']*3 if el else [])))
    k=R.choice(['ref','v']+(['fn']*4+['opt','box','cell','tup','rf','h','b'] if d else []))
    if k=='ref':return ('ref',rg())
    if k=='v':return ('v',rg())
    if k=='b':return ('b',rg())
    if k=='fn':
        n=R.randint(0,2);ins=[ty(d-1,True) for _ in range(n)]
        # elided result only with exactly one lifetime position in the inputs
        cnt=sum(slots(i) for i in ins);
        return (R.choice(['fn','fn','dyn']),ins,ty(d-1,cnt==1 and all(i[0] in('ref','v') for i in ins)) if R.random()<.7 else None)
    if k=='rf':return ('rf',rg(),ty(d-1,el))
    if k=='tup':return ('tup',ty(d-1,el),ty(d-1,el))
    return (k,ty(d-1,el))
def slots(t):
    if t is None:return 0
    if t[0]=='r':return 1
    return sum(slots(i) if isinstance(i,tuple) else sum(map(slots,i)) if isinstance(i,list) else 0 for i in t[1:])
def show(t,m):
    if t is None:return ''
    k=t[0]
    if k=='r':return "'"+m.get(t[1],t[1]) if t[1] else ''
    s=lambda u:show(u,m)
    if k=='ref':return ('&'+s(t[1])+' str').replace('& ','&')
    if k in('v','b'):return {'v':'V','b':'B'}[k]+'<'+(s(t[1]) or "'_")+'>'
    if k in('fn','dyn'):
        q='('+', '.join(map(s,t[1]))+')'+(' -> '+s(t[2]) if t[2] else '')
        return 'fn'+q if k=='fn' else "Box<dyn Fn"+q+">"
    if k=='rf':return ('&'+s(t[1])+' '+s(t[2])).replace('& ','&')
    if k=='tup':return '('+s(t[1])+', '+s(t[2])+')'
    return {'opt':'Option','box':'Box','cell':'Ce','h':'H'}[k]+'<'+s(t[1])+'>'
def mut(t,p):
    if t is None or isinstance(t,str):return t
    if isinstance(t,list):return [mut(i,p) for i in t]
    if t[0]=='r':
        if R.random()<p:return ('r',R.choice(['x','y','static']) if t[1] else R.choice(['x','y','static','']))
        return t
    return tuple(mut(i,p) for i in t)
hasfn=lambda t:'fn(' in show(t,{}) or 'Fn(' in show(t,{}) or 'H<' in show(t,{}) or 'B<' in show(t,{})
i=0
while i<N:
    t=ty(3,False)
    if not hasfn(t) or slots(t)<1:continue
    u=mut(t,R.choice([0,0,.25,.5]));i+=1
    T=show(t,{});U=show(u,{'x':'a','y':'b'})
    if len(T)>140:i-=1;continue
    b=R.choice(["C","let g = C; g","let g: U = C; g","id(C)","let g = id(C); g","let g; g = C; g","let g = (C, 1); g.0","let g = [C]; let [h] = g; h","let c = || C; c()","let g = Some(C); g.unwrap()","if true { C } else { C }"])
    c=R.choice(["p(s, t)"]*4+["p(s, s)","p(t, s)","p(\"\", t)"])
    bd=R.choice(['']*4+[": 'b"]) ; wh=R.choice([None,None,None,"'x: 'y"])
    if R.random()<.15: head="fn p<'x, 'y>(s: &'x str, t: &'y str, g: "+T+") -> "+T;c=c[:-1]+", k)";ex=", k: "+show(t,{'x':'a','y':'b'})
    else: head="fn p<'x, 'y>(s: &'x str, t: &'y str) -> "+T;ex=''
    if wh:head+=" where "+wh
    print(f"//# {i} {b[:20]}\n{head} {{ loop {{}} }}\nfn f<'a{bd}, 'b>(s: &'a str, t: &'b str{ex}) -> {U} {{ {b.replace('C',c).replace(' U ',' '+U+' ')} }}")
