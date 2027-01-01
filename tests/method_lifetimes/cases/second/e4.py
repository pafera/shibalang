# (e) a callable that relies on 'x: 'y by a parameter's (or its result's) type is moved around, then called with None
print("""struct V<'b> { r: &'b str }
struct Any<T> { f: T }
struct H<T, U> { f: fn(Option<T>, U) }
fn id<T>(t: T) -> T { t }
fn two<T>(a: T, b: T) -> T { a }
fn ap<A, B, C>(f: impl Fn(Option<A>, B) -> C, b: B) -> C { f(None, b) }
fn ap2<A, B, C>(f: fn(Option<A>, B) -> C, b: B) -> C { f(None, b) }
fn ap3<A, B, C>(f: &dyn Fn(Option<A>, B) -> C, b: B) -> C { f(None, b) }
fn bx<A, B, C>(f: impl Fn(Option<A>, B) -> C + 'static) -> Box<dyn Fn(Option<A>, B) -> C> { Box::new(f) }""")
G={'ref':"&'Y V<'x>",'fn':"fn(&'Y V<'x>)",'rr':"&'Y &'x u8",'fr':"fn() -> &'Y V<'x>"}
P={'fnp':("g: fn(Option<T>, &'x str) -> &'Y str","g"),'refp':("g: &fn(Option<T>, &'x str) -> &'Y str","*g"),'box':("g: Box<dyn Fn(Option<T>, &'x str) -> &'Y str>","g"),'dyn':("g: &dyn Fn(Option<T>, &'x str) -> &'Y str","g"),
 'gen':("g: F","g"),'fld':("g: Any<fn(Option<T>, &'x str) -> &'Y str>","g.f"),'opt':("g: Option<fn(Option<T>, &'x str) -> &'Y str>","g.unwrap()"),'mk':("g: fn() -> fn(Option<T>, &'x str) -> &'Y str","g()"),'arr':("g: [fn(Option<T>, &'x str) -> &'Y str; 1]","g[0]"),
 'item':("g: u8","ev")}
B={'call':"(G)(None, s)",'let':"let h = G; h(None, s)",'id':"let h = id(G); h(None, s)",'coe':"let h: fn(_, _) -> _ = G; h(None, s)",'cast':"let h = G as fn(_, _) -> _; h(None, s)",'any':"let h = Any { f: G }; (h.f)(None, s)",'clo':"let h = G; let c = |z| h(None, z); c(s)",'clo2':"let h = G; let c = move || h(None, s); c()",
 'ap':"ap(G, s)",'ap2':"ap2(G, s)",'ap3':"ap3(&G, s)",'two':"two(G, G)(None, s)",'vec':"let v = vec![G]; v[0](None, s)",'if':"let h = if s.len() > 1 { G } else { G }; h(None, s)",'box':"let h: Box<dyn Fn(_, _) -> _ + '_> = Box::new(G); h(None, s)",'dyn':"let h = G; let k: &dyn Fn(_, _) -> _ = &h; k(None, s)",
 'map':"Some(s).map(|z| (G)(None, z)).unwrap()",'loop':"let mut h = G; loop { h = G; break; } h(None, s)",'opt':"Some(G).unwrap()(None, s)",'move':"let h = G; let k = h; let (a, b) = (k, 1); a(None, s)"}
for Y in('static','y'):
  for gn,g in G.items():
    for pn,(p,e) in P.items():
      for bn,b in B.items():
        if pn in('mk','arr') and bn in('two','loop','if','dyn'):continue
        lg="<'x" + (", 'y" if Y=='y' else '')+ (", F: Fn(Option<T>, &'x str) -> &'Y str" if pn=='gen' else '')+">"
        # the demand must not be implied by f's own signature, so the callable comes from an item, or the parameter's type is in a struct that says nothing
        f=lambda q:q.replace('T>',g+'>',1) if 'Option<T>' in q else q
        pre=f"fn ev<'x{', '+chr(39)+'y' if Y=='y' else ''}>(k: Option<{g}>, s: &'x str) -> &'Y str {{ s }}\n" if pn=='item' else ''
        if pn!='item' : continue
        t=pre+f"fn f{lg}(s: &'x str, {f(p)}) -> &'Y str {{ {b.replace('G',e)} }}"
        print(f"//# {Y}-{gn}-{pn}-{bn}\n"+t.replace("'Y","'"+Y))
# the callable is made at an unknown lifetime and its type is only inferred
for Y in('static','y'):
  for gn,g in G.items():
    for bn,b in B.items():
      for mn,m in {'mkfn':"fn mk<'x{Y}>(s: &'x str) -> Option<fn(Option<{g}>, &'x str) -> &'Y str> { None }",'mkbox':"fn mk<'x{Y}>(s: &'x str) -> Option<Box<dyn Fn(Option<{g}>, &'x str) -> &'Y str>> { None }"}.items():
        if mn=='mkbox' and bn in('coe','cast','two','ap2','if','loop'):continue
        l=", 'y" if Y=='y' else ''
        m=m.replace('{Y}',l).replace('{g}',g)
        print(f"//# {Y}-{gn}-{mn}-{bn}\n"+(m+f"\nfn f<'x{l}>(s: &'x str) -> &'Y str {{ {b.replace('G','mk(s).unwrap()')} }}").replace("'Y","'"+Y))
