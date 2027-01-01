# matrix for (e): a call whose result type shows `'h: 'static` (or 'x: 'y) x how the result is used
R={'fnp':"fn(&'S V<'h>)",'fnret':"fn() -> &'S V<'h>",'nest':"fn(fn(&'S V<'h>))",'boxdyn':"Box<dyn Fn(&'S V<'h>)>",
'tup':"(u8, fn(&'S V<'h>))",'opt':"Option<fn(&'S V<'h>)>",'ref':"Option<&'S V<'h>>",'dynp':"Option<Box<dyn P<&'S V<'h>>>>",'st':"(H<'S>, Option<&'S V<'h>>)",'vec':"Vec<fn(&'S V<'h>)>",
'arr':"[fn(&'S V<'h>); 1]",'sref':"&'static fn(&'S V<'h>)", 'inv':"Option<fn(&'S I<'h>)>",'gen':"Option<G<'S, V<'h>>>",'res':"Result<fn(&'S V<'h>), u8>"}
U={'stmt':"leak(s, k);",'under':"let _ = leak(s, k);",'let':"let f = leak(s, k);",'letuse':"let f = leak(s, k); let g = f; let h = &g;",
'drop':"drop(leak(s, k));",'id':"let f = id(leak(s, k));",'ref':"let f = &leak(s, k);",'tuple':"let t = (1, leak(s, k)); let u = t.1;",
'arr':"let t = [leak(s, k)];",'arr2':"let t = [leak(s, k), leak(s, k)];",'holds':"let t = Any { f: leak(s, k) };",'if':"let f = if k.is_empty() { leak(s, k) } else { leak(s, k) };",
'match':"let f = match k.len() { 0 => leak(s, k), _ => panic!() };",'closure':"let mut c = || { leak(s, k); }; c();",'closure2':"let mut c = |x| leak(x, k); c(s);",
'closureret':"let mut c = || leak(s, k); c();",'later':"let f; f = leak(s, k);",'over':"let mut f = leak(s, k); f = leak(s, k);",'some':"let f = Some(leak(s, k)); if let Some(x) = f {}",
'box':"let f = Box::new(leak(s, k));",'vecm':"let f = vec![leak(s, k)];",'call':"mkc(leak(s, k), 1);",'item':"let p = leak; p(s, k);",'block':"let f = { let g = leak(s, k); g };",
'apply':"apply(leak, s, k);",'apply2':"apply(|a, b| leak(a, b), s, k);",'optmap':"Some(s).map(|a| leak(a, k));",'loop':"let f = loop { break leak(s, k); };",'ret':"let f = (|| { return leak(s, k); })();",
'shadow':"let f = leak(s, k); let f = f; let f = (f, 1);",'ascast':"let f = leak as fn(_, _) -> _; f(s, k);",'refm':"let f = &mut leak(s, k);",'hr':"let p: for<'q> fn(&'q str, &mut Vec<&'S str>) -> RET = leak; p(s, k);"}
print("""struct V<'b> { r: &'b str }
struct I<'b> { r: std::cell::Cell<&'b str> }
struct G<'a, T> { r: &'a T }
struct H<'s> { f: fn(&'s V<'s>) }
struct Any<T> { f: T }
trait P<T> { }
fn id<T>(t: T) -> T { t }
fn mkc<T>(t: T, n: u8) -> u8 { n }
fn apply<A, B, C, F: FnOnce(A, B) -> C>(f: F, a: A, b: B) -> C { f(a, b) }""")
for S in('static','y'):
    for r,t in R.items():
        for u,c in U.items():
            g="'h" if S=='static' else "'y, 'h";
            cg="'x" if S=='static' else "'y, 'x"
            t1=t.replace("'S","'"+S)
            print(f"//# {S}-{r}-{u}\nfn leak<{g}>(s: &'h str, keep: &mut Vec<&'{S} str>) -> {t1} {{ keep.push(s); loop {{}} }}")
            print(f"fn c<{cg}>(s: &'x str, k: &mut Vec<&'{S} str>) {{ {c.replace('RET',t1.replace(chr(39)+'h',chr(39)+'q')).replace(chr(39)+'S',chr(39)+S)} }}")
