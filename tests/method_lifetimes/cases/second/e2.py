# (e) demand carried by a PARAMETER's type, given as None/empty; and by trait methods, pointers, bounds
pre="""struct V<'b> { r: &'b str }
struct G<'a, T> { r: &'a T }
struct Any<T> { f: T }
fn id<T>(t: T) -> T { t }
fn get<T>() -> Option<T> { None }
fn apply<A, B, C, D, F: FnOnce(A, B, C) -> D>(f: F, a: A, b: B, c: C) -> D { f(a, b, c) }
fn run<A, B, C, D>(f: fn(A, B, C) -> D, a: A, b: B, c: C) -> D { f(a, b, c) }"""
print(pre)
A={'fnp':"fn(&'S V<'h>)",'ref':"&'S V<'h>",'fnret':"fn() -> &'S V<'h>",'g':"G<'S, V<'h>>",'rr':"&'S &'h u8",'box':"Box<dyn Fn(&'S V<'h>)>",'dbl':"fn(fn(&'S V<'h>))"}
C={'call':"evil(None, s, k);",'gen':"evil(get(), s, k);",'item':"let p = evil; p(None, s, k);",'cast':"let p = evil as fn(_, _, _); p(None, s, k);",
'apply':"apply(evil, None, s, k);",'run':"run(evil, None, s, k);",'clo':"let c = |a, b, d| evil(a, b, d); c(None, s, k);",'clo2':"let mut c = || evil(None, s, k); c();",
'box':"let b: Box<dyn Fn(_, _, _)> = Box::new(evil); b(None, s, k);",'any':"let x = Any { f: evil }; (x.f)(None, s, k);",'arr':"let x = [evil]; x[0](None, s, k);",'idp':"id(evil)(None, s, k);",
'hr':"let p: for<'q> fn(Option<ARGq>, &'q str, &mut Vec<&'S str>) = evil; p(None, s, k);",'ann':"let p: fn(Option<_>, &'x str, &mut Vec<&'S str>) = evil; p(None, s, k);",
'refp':"let p = &evil; p(None, s, k);",'some':"Some(s).map(|t| evil(None, t, k));",'dynr':"let f = evil; let p: &dyn Fn(_, _, _) = &f; p(None, s, k);",
'under':"let p: fn(_, _, _) = evil; let q = p; let r = (q, 1); r.0(None, s, k);"}
for S in('static','y'):
  for r,t in A.items():
    for u,c in C.items():
        g="'h" if S=='static' else "'y, 'h"; cg="'x" if S=='static' else "'y, 'x"
        t1=t.replace("'S","'"+S)
        print(f"//# {S}-{r}-{u}\nfn evil<{g}>(n: Option<{t1}>, s: &'h str, keep: &mut Vec<&'{S} str>) {{ keep.push(s); }}")
        print(f"fn c<{cg}>(s: &'x str, k: &mut Vec<&'{S} str>) {{ {c.replace('ARGq',t1.replace(chr(39)+'h',chr(39)+'q')).replace(chr(39)+'S',chr(39)+S)} }}")
# trait methods whose result or argument types show it
T={'fnp':"fn(&'S Self)",'ref':"Option<&'S Self>",'box':"Box<dyn Fn(&'S Self)>",'fnret':"fn() -> &'S Self",'tup':"(u8, fn(&'S Self))",'it':"Option<Self::X<'S>>",'itf':"fn(Self::X<'S>)",'nest':"fn(fn(&'S Self))"}
M={'meth':"v.m(k);",'let':"let f = v.m(k);",'path':"let f = T::m(v, k);",'qpath':"let f = <V<'x> as T>::m(v, k);",'qpath_':"let f = <V as T>::m(v, k);",'gen':"g(v, k);",'genlet':"let f = g(v, k);",'item':"let p = V::m; p(v, k);",'itemq':"let p = <V<'_> as T>::m; p(v, k);",
'dyn':"let d: &dyn D = v; d.d(k);",'clo':"let mut c = || { let f = v.m(k); }; c();",'map':"Some(v).map(|w| w.m(k));",'arr':"let a = [v.m(k)];",'idr':"let f = id(v.m(k));",'any':"let f = Any { f: v.m(k) };",'nest':"let f = id((v.m(k), 1u8)).0;"}
for S in('static','y'):
  for r,t in T.items():
    for u,c in M.items():
      if S=='y' and u=='dyn': continue
      y='' if S=='static' else "<'y>"; ty='T' if S=='static' else "T<'y>"
      t1=t.replace("'S","'"+S);st=f"&mut Vec<&'{S} str>"
      cg="'x" if S=='static' else "'y, 'x"
      # the trait lifetimes are of the trait, so late
      print(f"//# trait-{S}-{r}-{u}\ntrait T{y} {{ type X<'g> where Self: 'g; fn m(&self, keep: {st}) -> {t1}; }}")
      ih="'h" if S=='static' else "'y, 'h"
      print(f"impl<{ih}> {ty} for V<'h> {{ type X<'g> = &'g V<'h> where Self: 'g; fn m(&self, keep: {st}) -> {t1} {{ keep.push(self.r); loop {{}} }} }}")
      if u.startswith('gen'):
        gg="Z: T" if S=='static' else "'y, Z: T<'y>"
        print(f"fn g<{gg}>(z: &Z, keep: {st}) {{ let f = z.m(keep); }}")
      if u=='dyn': print(f"trait D {{ fn d(&self, keep: {st}); }} impl<Z: T> D for Z {{ fn d(&self, keep: {st}) {{ self.m(keep); }} }}")
      c2=c.replace('as T>','as '+ty+'>')
      print(f"fn c<{cg}>(v: &V<'x>, k: {st}) {{ {c2} }}")
