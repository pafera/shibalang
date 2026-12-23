#!/usr/bin/env python3
"""Build tests/probes/idiom/corpus.jsonl from PROGRAMS.

Each entry is (name, rust_source, rustc_verdict, expected_output) where the
verdict is either "ok" or an error code, and the shiba is derived from the Rust
by a small, deliberately dumb transliteration: `;` dropped, `|a, b|` closures to
`fn(a, b)`, `println!("...", x)` to `println("...", x)`, `pub`/`fn` kept. Every
row's rustc verdict is then re-measured here, so a row whose Rust does not even
parse cannot be recorded with a made-up code.

    python3 build.py            # measure and write corpus.jsonl
    python3 build.py --show     # print the rows without writing
"""
import json, os, re, subprocess, sys, tempfile

HERE = os.path.dirname(os.path.abspath(__file__))

# (name, rust, shiba) — the shiba is written out where the transliteration
# cannot be trusted, which is most of the interesting rows.
PROGRAMS = []


def add(name, rust, shiba=None):
    PROGRAMS.append((name, rust, shiba))


# ---- indexing and index-assign -------------------------------------------
add("idx/assign_from_index",
    'pub fn f() -> i32 { let mut v = vec![1, 2, 3]; v[0] = v[1]; v[0] }\n'
    'fn main() { println!("{}", f()) }')
add("idx/compound",
    'pub fn f() -> i32 { let mut v = vec![1, 2, 3]; v[0] += v[2]; v[0] }\n'
    'fn main() { println!("{}", f()) }')
add("idx/nested",
    'pub fn f() -> i32 { let mut m = vec![vec![1, 2], vec![3]]; m[0][1] = 9; m[0][1] }\n'
    'fn main() { println!("{}", f()) }')
add("idx/len_index",
    'pub fn f() -> usize { let v = vec![1, 2, 3]; v[v.len() - 1] }\n'
    'fn main() { println!("{}", f()) }')
add("idx/assign_len_index",
    'pub fn f() -> i32 { let mut v = vec![1, 2, 3]; v[v.len() - 1] = 9; v[2] }\n'
    'fn main() { println!("{}", f()) }')
add("idx/slice_mut",
    'pub fn f() -> i32 { let mut a = [1, 2, 3]; let s: &mut [i32] = &mut a; s[0] = 7; a[0] }\n'
    'fn main() { println!("{}", f()) }')
add("idx/out_of_bounds",
    'pub fn f() -> i32 { let v = vec![1, 2, 3]; v[5] }\n'
    'fn main() { println!("{}", f()) }')

# ---- swap, mem::take, mem::replace ---------------------------------------
add("mem/swap",
    'pub fn f() -> (i32, i32) { let mut a = 1; let mut b = 2; std::mem::swap(&mut a, &mut b); (a, b) }\n'
    'fn main() { let (a, b) = f(); println!("{} {}", a, b) }')
add("mem/take_vec",
    'pub fn f() -> usize { let mut v = vec![1, 2, 3]; let w = std::mem::take(&mut v); v.len() + w.len() }\n'
    'fn main() { println!("{}", f()) }')
add("mem/take_string",
    'pub fn f() -> String { let mut s = String::from("ab"); let t = std::mem::take(&mut s); t }\n'
    'fn main() { println!("{}", f()) }')
add("mem/replace",
    'pub fn f() -> String { let mut s = String::from("ab"); let t = std::mem::replace(&mut s, String::from("cd")); t }\n'
    'fn main() { println!("{}", f()) }')
add("mem/swap_in_struct",
    'pub struct S { pub a: i32, pub b: i32 }\n'
    'pub fn f() -> (i32, i32) { let mut s = S { a: 1, b: 2 }; std::mem::swap(&mut s.a, &mut s.b); (s.a, s.b) }\n'
    'fn main() { let (a, b) = f(); println!("{} {}", a, b) }')

# ---- Option / Result combinators -----------------------------------------
add("opt/map_chain",
    'pub fn f() -> Option<i32> { Some(3).map(|x| x + 1).filter(|x| *x > 2) }\n'
    'fn main() { println!("{:?}", f()) }')
add("opt/unwrap_or_else",
    'pub fn f() -> i32 { let o: Option<i32> = None; o.unwrap_or_else(|| 7) }\n'
    'fn main() { println!("{}", f()) }')
add("opt/and_then",
    'pub fn f() -> Option<i32> { Some(3).and_then(|x| if x > 2 { Some(x * 2) } else { None }) }\n'
    'fn main() { println!("{:?}", f()) }')
add("opt/ok_or",
    'pub fn f() -> Result<i32, String> { let o: Option<i32> = None; o.ok_or(String::from("no")) }\n'
    'fn main() { println!("{:?}", f()) }')
add("res/question",
    'pub fn g(x: i32) -> Result<i32, String> { if x > 0 { Ok(x) } else { Err(String::from("neg")) } }\n'
    'pub fn f() -> Result<i32, String> { let v = g(3)?; Ok(v + 1) }\n'
    'fn main() { println!("{:?}", f()) }')
add("res/map_err",
    'pub fn f() -> Result<i32, usize> { let r: Result<i32, String> = Err(String::from("ab")); r.map_err(|e| e.len()) }\n'
    'fn main() { println!("{:?}", f()) }')
add("res/unwrap_or_default",
    'pub fn f() -> i32 { let r: Result<i32, String> = Err(String::from("x")); r.unwrap_or_default() }\n'
    'fn main() { println!("{}", f()) }')

# ---- iterator chains with collect ----------------------------------------
add("iter/collect_vec",
    'pub fn f() -> Vec<i32> { vec![1, 2, 3].iter().map(|x| x * 2).collect() }\n'
    'fn main() { println!("{:?}", f()) }')
add("iter/sum",
    'pub fn f() -> i32 { vec![1, 2, 3].iter().copied().sum() }\n'
    'fn main() { println!("{}", f()) }')
add("iter/count_filter",
    'pub fn f() -> usize { vec![1, 2, 3, 4].into_iter().filter(|x| x % 2 == 0).count() }\n'
    'fn main() { println!("{}", f()) }')
add("iter/zip",
    'pub fn f() -> Vec<i32> { vec![1, 2].iter().copied().zip(vec![10, 20]).map(|(a, b)| a + b).collect() }\n'
    'fn main() { println!("{:?}", f()) }')
add("iter/enumerate",
    'pub fn f() -> Vec<(usize, i32)> { vec![7, 8].into_iter().enumerate().collect() }\n'
    'fn main() { println!("{:?}", f()) }')
add("iter/rev",
    'pub fn f() -> Vec<i32> { let mut v = vec![1, 2, 3]; v.reverse(); v }\n'
    'fn main() { println!("{:?}", f()) }')
add("iter/any_all",
    'pub fn f() -> (bool, bool) { let v = vec![1, 2, 3]; (v.iter().any(|x| *x > 2), v.iter().all(|x| *x > 0)) }\n'
    'fn main() { let (a, b) = f(); println!("{} {}", a, b) }')

# ---- slices and split_at_mut ---------------------------------------------
add("slice/split_at_mut",
    'pub fn f() -> i32 { let mut a = [1, 2, 3, 4]; let (l, r) = a.split_at_mut(2); l[0] += r[0]; a[0] }\n'
    'fn main() { println!("{}", f()) }')
add("slice/windows",
    'pub fn f() -> usize { let a = [1, 2, 3, 4]; a.windows(2).count() }\n'
    'fn main() { println!("{}", f()) }')
add("slice/chunks",
    'pub fn f() -> usize { let a = [1, 2, 3, 4, 5]; a.chunks(2).count() }\n'
    'fn main() { println!("{}", f()) }')
add("slice/first_last",
    'pub fn f() -> (i32, i32) { let a = [1, 2, 3]; (*a.first().unwrap(), *a.last().unwrap()) }\n'
    'fn main() { let (x, y) = f(); println!("{} {}", x, y) }')
add("slice/get",
    'pub fn f() -> Option<i32> { let a = [1, 2, 3]; a.get(1).copied() }\n'
    'fn main() { println!("{:?}", f()) }')
add("slice/binary_search",
    'pub fn f() -> usize { let a = [1, 3, 5, 7]; a.binary_search(&5).unwrap() }\n'
    'fn main() { println!("{}", f()) }')

# ---- String and &str building --------------------------------------------
add("str/push_str",
    'pub fn f() -> String { let mut s = String::from("ab"); s.push_str("cd"); s }\n'
    'fn main() { println!("{}", f()) }')
add("str/format",
    'pub fn f() -> String { let n = 3; format!("v={} n={}", 1, n) }\n'
    'fn main() { println!("{}", f()) }')
add("str/split_collect",
    'pub fn f() -> Vec<&str> { let s = String::from("a b c"); s.split(\' \').collect() }\n'
    'fn main() { println!("{:?}", f()) }')
add("str/chars_count",
    'pub fn f() -> usize { String::from("héllo").chars().count() }\n'
    'fn main() { println!("{}", f()) }')
add("str/trim_parse",
    'pub fn f() -> i32 { let s = "  42 "; s.trim().parse::<i32>().unwrap() }\n'
    'fn main() { println!("{}", f()) }')
add("str/join",
    'pub fn f() -> String { let v = vec!["a", "b", "c"]; v.join("-") }\n'
    'fn main() { println!("{}", f()) }')
add("str/to_uppercase",
    'pub fn f() -> String { String::from("abc").to_uppercase() }\n'
    'fn main() { println!("{}", f()) }')

# ---- match with bindings --------------------------------------------------
add("match/tuple_binding",
    'pub fn f(p: (i32, i32)) -> i32 { match p { (a, b) if a > b => a, (a, b) => b } }\n'
    'fn main() { println!("{}", f((3, 5))) }')
add("match/option_binding",
    'pub fn f(o: Option<i32>) -> i32 { match o { Some(n) => n, None => 0 } }\n'
    'fn main() { println!("{}", f(Some(4))) }')
add("match/nested_enum",
    'pub enum E { A(Option<i32>), B }\n'
    'pub fn f(e: E) -> i32 { match e { E::A(Some(n)) => n, E::A(None) => 1, E::B => 2 } }\n'
    'fn main() { println!("{}", f(E::A(Some(9)))) }')
add("match/string_slice",
    'pub fn f(s: &str) -> usize { match s { "a" => 1, "b" => 2, other => other.len() } }\n'
    'fn main() { println!("{} {}", f("a"), f("xyz")) }')
add("match/range",
    'pub fn f(n: i32) -> &\'static str { match n { 0..=9 => "digit", _ => "other" } }\n'
    'fn main() { println!("{}", f(5)) }')

# ---- struct update, closures in fields ------------------------------------
add("struct/update_syntax",
    'pub struct S { pub a: i32, pub b: i32 }\n'
    'pub fn f() -> S { let s = S { a: 1, b: 2 }; S { a: 5, ..s } }\n'
    'fn main() { let s = f(); println!("{} {}", s.a, s.b) }')
add("struct/closure_field",
    'pub struct H { pub f: fn(i32) -> i32 }\n'
    'pub fn g(x: i32) -> i32 { x * 2 }\n'
    'pub fn f() -> i32 { let h = H { f: g }; (h.f)(3) }\n'
    'fn main() { println!("{}", f()) }')
add("struct/box_dyn_field",
    'pub trait T { fn n(&self) -> i32; }\n'
    'pub struct A {}\n'
    'impl T for A { fn n(&self) -> i32 { 4 } }\n'
    'pub struct H { pub t: Box<dyn T> }\n'
    'pub fn f() -> i32 { let h = H { t: Box::new(A {}) }; h.t.n() }\n'
    'fn main() { println!("{}", f()) }')
add("struct/impl_trait_return",
    'pub fn f() -> impl Iterator<Item = i32> { vec![1, 2, 3].into_iter().map(|x| x + 1) }\n'
    'fn main() { println!("{:?}", f().collect::<Vec<_>>()) }')

# ---- Rc / RefCell ---------------------------------------------------------
add("rc/refcell_borrow_mut",
    'use std::rc::Rc; use std::cell::RefCell;\n'
    'pub fn f() -> i32 { let r = Rc::new(RefCell::new(1)); *r.borrow_mut() += 2; *r.borrow() }\n'
    'fn main() { println!("{}", f()) }')
add("rc/clone_shared",
    'use std::rc::Rc;\n'
    'pub fn f() -> usize { let a = Rc::new(vec![1, 2]); let b = Rc::clone(&a); Rc::strong_count(&a) + b.len() }\n'
    'fn main() { println!("{}", f()) }')
add("rc/refcell_two_borrows",
    'use std::rc::Rc; use std::cell::RefCell;\n'
    'pub fn f() -> i32 { let r = RefCell::new(1); let a = r.borrow(); let b = r.borrow_mut(); *a + *b }\n'
    'fn main() { println!("{}", f()) }')

# ---- array repeats --------------------------------------------------------
add("arr/repeat_copy",
    'pub fn f() -> usize { let a = [0u8; 4]; a.len() }\n'
    'fn main() { println!("{}", f()) }')
add("arr/repeat_string",
    'pub fn f() -> usize { let a = [String::from("hi"); 2]; a.len() }\n'
    'fn main() { println!("{}", f()) }')
add("arr/repeat_zero",
    'pub fn f() -> usize { let a = [String::from("hi"); 0]; a.len() }\n'
    'fn main() { println!("{}", f()) }')
add("arr/repeat_nested",
    'pub fn f() -> usize { let a = [[0u8; 2]; 3]; a.len() }\n'
    'fn main() { println!("{}", f()) }')

# ---- sort, retain, drain --------------------------------------------------
add("coll/sort_by_key",
    'pub fn f() -> Vec<(i32, i32)> { let mut v = vec![(2, 1), (1, 2)]; v.sort_by_key(|p| p.0); v }\n'
    'fn main() { println!("{:?}", f()) }')
add("coll/sort_unstable",
    'pub fn f() -> Vec<i32> { let mut v = vec![3, 1, 2]; v.sort_unstable(); v }\n'
    'fn main() { println!("{:?}", f()) }')
add("coll/retain",
    'pub fn f() -> Vec<i32> { let mut v = vec![1, 2, 3, 4]; v.retain(|x| x % 2 == 0); v }\n'
    'fn main() { println!("{:?}", f()) }')
add("coll/drain_collect",
    'pub fn f() -> Vec<i32> { let mut v = vec![1, 2, 3]; let w: Vec<i32> = v.drain(..).collect(); w }\n'
    'fn main() { println!("{:?}", f()) }')
add("coll/dedup",
    'pub fn f() -> Vec<i32> { let mut v = vec![1, 1, 2, 2, 3]; v.dedup(); v }\n'
    'fn main() { println!("{:?}", f()) }')
add("coll/hashmap_entry",
    'use std::collections::HashMap;\n'
    'pub fn f() -> i32 { let mut m: HashMap<&str, i32> = HashMap::new(); *m.entry("a").or_insert(0) += 1; *m.entry("a").or_insert(0) += 1; m["a"] }\n'
    'fn main() { println!("{}", f()) }')
add("coll/hashset_insert",
    'use std::collections::HashSet;\n'
    'pub fn f() -> usize { let mut s: HashSet<i32> = HashSet::new(); s.insert(1); s.insert(1); s.len() }\n'
    'fn main() { println!("{}", f()) }')

# ---- borrow-shaped programs rustc rejects --------------------------------
add("bad/assign_while_borrowed",
    'pub fn f() -> i32 { let mut x = 1; let r = &x; x = 2; *r }\n'
    'fn main() { println!("{}", f()) }')
add("bad/two_mut_borrows",
    'pub fn f() -> i32 { let mut x = 1; let a = &mut x; let b = &mut x; *a + *b }\n'
    'fn main() { println!("{}", f()) }')
add("bad/return_local_ref",
    'pub fn f() -> &\'static str { let s = String::from("ab"); s.as_str() }\n'
    'fn main() { println!("{}", f()) }')
add("bad/move_then_use",
    'pub fn f() -> usize { let s = String::from("ab"); let t = s; s.len() + t.len() }\n'
    'fn main() { println!("{}", f()) }')
add("bad/index_out_of_bounds_type",
    'pub fn f() -> i32 { let v = vec![1, 2, 3]; v["x"] }\n'
    'fn main() { println!("{}", f()) }')
add("bad/missing_field",
    'pub struct S { pub a: i32 }\n'
    'pub fn f() -> i32 { let s = S { a: 1 }; s.b }\n'
    'fn main() { println!("{}", f()) }')
add("bad/wrong_arg_type",
    'pub fn g(x: i32) -> i32 { x }\n'
    'pub fn f() -> i32 { g("s") }\n'
    'fn main() { println!("{}", f()) }')
add("bad/use_after_drop",
    'pub fn f() -> usize { let v = vec![1, 2]; drop(v); v.len() }\n'
    'fn main() { println!("{}", f()) }')
add("bad/mutate_while_iterating",
    'pub fn f() -> usize { let mut v = vec![1, 2, 3]; for x in &v { v.push(*x); } v.len() }\n'
    'fn main() { println!("{}", f()) }',
    'fn f() -> usize {\n    let mut v = vec![1, 2, 3]\n    for x in &v {\n        v.push(*x)\n    }\n    v.len()\n}\n'
    'fn main() { println!("{}", f()) }')
add("bad/borrow_field_while_mutating",
    'pub struct S { pub a: i32, pub b: i32 }\n'
    'pub fn f() -> i32 { let mut s = S { a: 1, b: 2 }; let r = &s.a; s.b = 3; *r }\n'
    'fn main() { println!("{}", f()) }')



# ---- families: one template, many instantiations -------------------------
# Each family is (name, rust-with-{v}, {v}: [values]). A value may itself be a
# tuple of substitutions. The shiba is derived, so a family costs one line.

FAMILIES = [
    # Collection element types through the same idiom.
    ("fam/vec_sum_{t}", 'pub fn f() -> {t} {{ vec![{a}, {b}, {c}].iter().copied().sum() }}\n'
                        'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b, 'c': c} for t, (a, b, c) in [
         ('i8', (1, 2, 3)), ('i16', (1, 2, 3)), ('i32', (1, 2, 3)), ('i64', (1, 2, 3)),
         ('u8', (1, 2, 3)), ('u16', (1, 2, 3)), ('u32', (1, 2, 3)), ('u64', (1, 2, 3)),
         ('usize', (1, 2, 3)), ('isize', (1, 2, 3)), ('f32', ('1.5', '2.5', '3.0')),
         ('f64', ('1.5', '2.5', '3.0')),
     ]]),
    ("fam/vec_max_{t}", 'pub fn f() -> {t} {{ *vec![{a}, {b}].iter().max().unwrap() }}\n'
                        'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, (a, b) in [
         ('i32', (1, 9)), ('i64', (1, 9)), ('u8', (1, 9)), ('u32', (1, 9)),
         ('usize', (1, 9)), ('char', ("'a'", "'z'")),
     ]]),
    ("fam/vec_index_{t}", 'pub fn f() -> {t} {{ let v = vec![{a}, {b}]; v[1] }}\n'
                          'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, (a, b) in [
         ('i32', (1, 2)), ('i64', (1, 2)), ('u8', (1, 2)), ('u64', (1, 2)),
         ('usize', (1, 2)), ('bool', ('true', 'false')),
     ]]),
    # The same borrow shape over each container.
    ("fam/drain_{t}", 'pub fn f() -> usize {{ let mut v = vec![{a}, {b}]; let w: Vec<{t}> = v.drain(..).collect(); w.len() }}\n'
                      'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, (a, b) in [
         ('i32', (1, 2)), ('i64', (1, 2)), ('u8', (1, 2)),
         ('String', ('String::from("a")', 'String::from("b")')),
     ]]),
    ("fam/retain_{t}", 'pub fn f() -> usize {{ let mut v = vec![{a}, {b}, {c}]; v.retain(|x| *x != {b}); v.len() }}\n'
                       'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b, 'c': c} for t, (a, b, c) in [
         ('i32', (1, 2, 3)), ('i64', (1, 2, 3)), ('u8', (1, 2, 3)), ('usize', (1, 2, 3)),
     ]]),
    # Option over each payload type.
    ("fam/opt_unwrap_{t}", 'pub fn f() -> {t} {{ let o: Option<{t}> = Some({v}); o.unwrap() }}\n'
                           'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '3'), ('i64', '3'), ('u8', '3'), ('usize', '3'), ('bool', 'true'),
         ('char', "'c'"), ('String', 'String::from("s")'),
     ]]),
    ("fam/opt_map_{t}", 'pub fn f() -> Option<{t}> {{ Some({v}).map(|x| x) }}\n'
                        'fn main() {{ println!("{{:?}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '3'), ('i64', '3'), ('u8', '3'), ('usize', '3'),
     ]]),
    # Result over each error type.
    ("fam/res_err_{t}", 'pub fn f() -> Result<i32, {t}> {{ Err({v}) }}\n'
                        'fn main() {{ println!("{{:?}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'), ('String', 'String::from("e")'),
         ("&'static str", '"e"'),
     ]]),
    # String-building idioms over a few inputs.
    ("fam/split_{sep}", "pub fn f() -> usize {{ String::from(\"a{sep}b{sep}c\").split('{sep}').count() }}\n"
                        "fn main() {{ println!(\"{{}}\", f()) }}",
     [{'sep': s} for s in [' ', '-', ',', ':']]),
    ("fam/push_{n}", 'pub fn f() -> usize {{ let mut s = String::from("x"); {body} s.len() }}\n'
                     'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n, 'body': ' '.join(['s.push_str("ab");'] * n)} for n in range(1, 7)]),
    # Struct field shapes.
    ("fam/struct_fields_{n}", 'pub struct S {{ {fields} }}\n'
                             'pub fn f() -> i32 {{ let s = S {{ {init} }}; s.f0 }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n,
       'fields': ' '.join(f'pub f{i}: i32,' for i in range(n)),
       'init': ' '.join(f'f{i}: {i},' for i in range(n))} for n in range(1, 6)]),
    # match arms over each scalar type.
    ("fam/match_{t}", 'pub fn f(x: {t}) -> i32 {{ match x {{ {a} => 1, _ => 0 }} }}\n'
                      'fn main() {{ println!("{{}}", f({a})) }}',
     [{'t': t, 'a': a} for t, a in [
         ('i32', '1'), ('i64', '1'), ('u8', '1'), ('usize', '1'),
         ('char', "'a'"), ('bool', 'true'),
     ]]),
    # Iterator chains with one adapter swapped.
    ("fam/iter_{ad}", 'pub fn f() -> Vec<i32> {{ let v = vec![1, 2, 3, 4]; v.into_iter().{ad}.collect() }}\n'
                      'fn main() {{ println!("{{:?}}", f()) }}',
     [{'ad': a} for a in ['map(|x| x * 2)', 'filter(|x| x % 2 == 0)',
                          'take(2)', 'skip(1)', 'rev()', 'step_by(2)']]),
    # Slice idioms.
    ("fam/slice_{ad}", 'pub fn f() -> usize {{ let a = [1, 2, 3, 4, 5]; a.{ad}.count() }}\n'
                       'fn main() {{ println!("{{}}", f()) }}',
     [{'ad': a} for a in ['windows(2)', 'chunks(2)', 'chunks(3)', 'windows(3)']]),
    # Arithmetic on each integer type.
    ("fam/arith_{t}", 'pub fn f() -> {t} {{ let a: {t} = {a}; let b: {t} = {b}; a * b + a - b }}\n'
                      'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, (a, b) in [
         ('i8', (3, 2)), ('i16', (3, 2)), ('i32', (3, 2)), ('i64', (3, 2)),
         ('u8', (3, 2)), ('u16', (3, 2)), ('u32', (3, 2)), ('u64', (3, 2)),
         ('usize', (3, 2)), ('isize', (3, 2)),
     ]]),
    # Casts.
    ("fam/cast_{t}", 'pub fn f() -> {t} {{ let x: i32 = 7; x as {t} }}\n'
                     'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i8', 'i16', 'i32', 'i64', 'u8', 'u16', 'u32', 'u64',
                         'usize', 'isize', 'f32', 'f64']]),
    # HashMap key types.
    ("fam/hashmap_{t}", 'use std::collections::HashMap;\n'
                        'pub fn f() -> usize {{ let mut m: HashMap<{t}, i32> = HashMap::new(); m.insert({k}, 1); m.len() }}\n'
                        'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'k': k} for t, k in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'), ("&'static str", '"a"'),
     ]]),
    # Closures stored and called.
    ("fam/closure_{t}", 'pub fn f() -> {t} {{ let g = |x: {t}| x; g({v}) }}\n'
                        'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '3'), ('i64', '3'), ('u8', '3'), ('usize', '3'), ('bool', 'true'),
     ]]),
    # The borrow rejects, one per container operation.
    ("fam/bad_alias_{n}", 'pub fn f() -> usize {{ let mut v = vec![1, 2, 3]; {op} v.len() }}\n'
                          'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n, 'op': op, 'sh': sh} for n, (op, sh) in enumerate([
         ('let r = &v; v.push(4); *r.iter().next().unwrap() as usize;',
          'let r = &v\n    v.push(4)\n    *r.iter().next().unwrap() as usize'),
         ('let r = &v[0]; v.push(4); *r as usize;',
          'let r = &v[0]\n    v.push(4)\n    *r as usize'),
         ('for x in &v { v.push(*x); }',
          'for x in &v {\n        v.push(*x)\n    }'),
         ('let r = v.iter(); v.clear(); r.count();',
          'let r = v.iter()\n    v.clear()\n    r.count()'),
     ])],
     'fn f() -> usize {{\n    let mut v = vec![1, 2, 3]\n    {sh}\n    v.len()\n}}\n'
     'fn main() {{ println!("{{}}", f()) }}'),
    # Generic functions instantiated at each type.
    ("fam/generic_{t}", 'pub fn id<T>(x: T) -> T {{ x }}\n'
                        'pub fn f() -> {t} {{ id({v}) }}\n'
                        'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '3'), ('i64', '3'), ('u8', '3'), ('usize', '3'), ('bool', 'true'),
         ('char', "'c'"),
     ]]),
    # Nested containers.
    ("fam/nested_{t}", 'pub fn f() -> usize {{ let v: Vec<Vec<{t}>> = vec![vec![{v}], vec![{v}]]; v.len() + v[0].len() }}\n'
                       'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'),
     ]]),
    # Tuple shapes.
    ("fam/tuple_{n}", 'pub fn f() -> i32 {{ let t = ({items}); {sum} }}\n'
                      'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n, 'items': ', '.join(str(i) for i in range(n)),
       'sum': ' + '.join(f't.{i}' for i in range(n))} for n in range(1, 6)]),
    # ---- second batch: breadth over the same idioms ----
    ("fam/vec_iter_{t}", 'pub fn f() -> {t} {{ let v = vec![{a}, {b}, {c}]; *v.iter().min().unwrap() }}\n'
                         'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b, 'c': c} for t, (a, b, c) in [
         ('i8', (3, 1, 2)), ('i16', (3, 1, 2)), ('i32', (3, 1, 2)), ('i64', (3, 1, 2)),
         ('u8', (3, 1, 2)), ('u16', (3, 1, 2)), ('u32', (3, 1, 2)), ('u64', (3, 1, 2)),
     ]]),
    ("fam/vec_position_{t}", 'pub fn f() -> usize {{ let v = vec![{a}, {b}, {c}]; v.iter().position(|x| *x == {b}).unwrap() }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b, 'c': c} for t, (a, b, c) in [
         ('i32', (3, 1, 2)), ('u8', (3, 1, 2)), ('usize', (3, 1, 2)), ('i64', (3, 1, 2)),
     ]]),
    ("fam/vec_fold_{t}", 'pub fn f() -> {t} {{ vec![{a}, {b}, {c}].iter().copied().fold(0, |x, y| x + y) }}\n'
                         'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b, 'c': c} for t, (a, b, c) in [
         ('i32', (1, 2, 3)), ('i64', (1, 2, 3)), ('u8', (1, 2, 3)), ('u32', (1, 2, 3)),
         ('usize', (1, 2, 3)),
     ]]),
    ("fam/vec_contains_{t}", 'pub fn f() -> bool {{ let v = vec![{a}, {b}]; v.contains(&{b}) }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, (a, b) in [
         ('i32', (1, 2)), ('u8', (1, 2)), ('usize', (1, 2)), ('char', ("'a'", "'b'")),
     ]]),
    ("fam/vec_last_{t}", 'pub fn f() -> {t} {{ let v = vec![{a}, {b}]; *v.last().unwrap() }}\n'
                         'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, (a, b) in [
         ('i32', (1, 2)), ('i64', (1, 2)), ('u8', (1, 2)), ('usize', (1, 2)),
     ]]),
    ("fam/string_len_{n}", 'pub fn f() -> usize {{ String::from("{text}").len() }}\n'
                           'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n, 'text': 'a' * n} for n in [0, 1, 2, 3, 5, 8]]),
    ("fam/string_bytes_{n}", 'pub fn f() -> usize {{ String::from("{text}").bytes().count() }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n, 'text': 'a' * n} for n in [0, 1, 4, 7]]),
    ("fam/string_contains_{w}", 'pub fn f() -> bool {{ String::from("{text}").contains("{w}") }}\n'
                                'fn main() {{ println!("{{}}", f()) }}',
     [{'w': w, 'text': t} for w, t in [
         ('ab', 'xaby'), ('z', 'abc'), ('abc', 'abc'), ('', 'abc'),
     ]]),
    ("fam/str_starts_{w}", 'pub fn f() -> bool {{ "{text}".starts_with("{w}") }}\n'
                           'fn main() {{ println!("{{}}", f()) }}',
     [{'w': w, 'text': t} for w, t in [
         ('ab', 'abcd'), ('b', 'abcd'), ('', 'abc'), ('abcd', 'abc'),
     ]]),
    ("fam/slice_first_{t}", 'pub fn f() -> {t} {{ let a = [{x}, {y}]; *a.first().unwrap() }}\n'
                            'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'x': x, 'y': y} for t, (x, y) in [
         ('i32', (5, 6)), ('u8', (5, 6)), ('usize', (5, 6)), ('i64', (5, 6)),
     ]]),
    ("fam/slice_iter_sum_{t}", 'pub fn f() -> {t} {{ let a = [{x}, {y}, {z}]; a.iter().copied().sum() }}\n'
                               'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'x': x, 'y': y, 'z': z} for t, (x, y, z) in [
         ('i32', (1, 2, 3)), ('u8', (1, 2, 3)), ('u64', (1, 2, 3)), ('usize', (1, 2, 3)),
     ]]),
    ("fam/tuple_swap_{t}", 'pub fn f() -> ({t}, {t}) {{ let mut a: {t} = {x}; let mut b: {t} = {y}; std::mem::swap(&mut a, &mut b); (a, b) }}\n'
                           'fn main() {{ let (a, b) = f(); println!("{{}} {{}}", a, b) }}',
     [{'t': t, 'x': x, 'y': y} for t, (x, y) in [
         ('i32', (1, 2)), ('u8', (1, 2)), ('usize', (1, 2)), ('i64', (1, 2)),
     ]]),
    ("fam/opt_is_some_{t}", 'pub fn f() -> bool {{ let o: Option<{t}> = Some({v}); o.is_some() }}\n'
                            'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'), ('bool', 'true'), ('char', "'c'"),
     ]]),
    ("fam/res_ok_{t}", 'pub fn f() -> bool {{ let r: Result<{t}, i32> = Ok({v}); r.is_ok() }}\n'
                       'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'), ('bool', 'true'),
     ]]),
    ("fam/struct_tuple_{n}", 'pub struct P({fields});\n'
                             'pub fn f() -> i32 {{ let p = P({init}); p.0 }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n,
       'fields': ', '.join('i32' for _ in range(n)),
       'init': ', '.join(str(i) for i in range(n))} for n in range(1, 5)]),
    ("fam/enum_payload_{t}", 'pub enum E {{ A({t}), B }}\n'
                             'pub fn f() -> usize {{ let e = E::A({v}); match e {{ E::A(_) => 1, E::B => 2 }} }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'), ('String', 'String::from("s")'),
         ('bool', 'true'),
     ]]),
    ("fam/while_loop_{n}", 'pub fn f() -> usize {{ let mut i = 0; while i < {n} {{ i += 1; }} i }}\n'
                           'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n} for n in [0, 1, 2, 5, 10]],
     'fn f() -> usize {{\n    let mut i = 0\n    while i < {n} {{\n        i += 1\n    }}\n    i\n}}\n'
     'fn main() {{ println!("{{}}", f()) }}'),
    ("fam/for_loop_{n}", 'pub fn f() -> usize {{ let mut t = 0; for i in 0..{n} {{ t += i; }} t }}\n'
                         'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n} for n in [0, 1, 2, 5, 10]],
     'fn f() -> usize {{\n    let mut t = 0\n    for i in 0..{n} {{\n        t += i\n    }}\n    t\n}}\n'
     'fn main() {{ println!("{{}}", f()) }}'),
    ("fam/if_chain_{n}", 'pub fn f(x: i32) -> i32 {{ {body} 0 }}\n'
                         'fn main() {{ println!("{{}}", f(3)) }}',
     [{'n': n, 'body': ' '.join(f'if x == {i} {{ return {i}; }}' for i in range(n)),
       'shbody': '\n    '.join(f'if x == {i} {{ return {i} }}' for i in range(n))}
      for n in range(1, 5)],
     'fn f(x: i32) -> i32 {{\n    {shbody}\n    0\n}}\n'
     'fn main() {{ println!("{{}}", f(3)) }}'),
    ("fam/bitops_{t}", 'pub fn f() -> {t} {{ let a: {t} = 12; let b: {t} = 10; (a & b) | (a ^ b) }}\n'
                       'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'i64', 'u8', 'u16', 'u32', 'u64', 'usize']]),
    ("fam/shift_{t}", 'pub fn f() -> {t} {{ let a: {t} = 3; ((a as {t}) << 2) >> 1 }}\n'
                      'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'i64', 'u8', 'u16', 'u32', 'u64', 'usize']]),
    ("fam/cmp_{t}", 'pub fn f() -> bool {{ let a: {t} = 3; let b: {t} = 4; a < b }}'
                    '\nfn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i8', 'i32', 'i64', 'u8', 'u32', 'u64', 'usize', 'isize']]),
    ("fam/neg_{t}", 'pub fn f() -> {t} {{ let a: {t} = 3; -a }}\n'
                    'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i8', 'i16', 'i32', 'i64', 'isize']]),
    ("fam/not_{t}", 'pub fn f() -> {t} {{ let a: {t} = 3; !a }}\n'
                    'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'i64', 'u8', 'u32', 'usize']]),
    ("fam/float_ops_{t}", 'pub fn f() -> {t} {{ let a: {t} = 1.5; let b: {t} = 2.0; a * b + a }}\n'
                          'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['f32', 'f64']]),
    ("fam/float_cmp_{t}", 'pub fn f() -> bool {{ let a: {t} = 1.5; a > 1.0 }}\n'
                          'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['f32', 'f64']]),
    ("fam/char_ops_{c}", "pub fn f() -> bool {{ let c = '{c}'; c.is_alphabetic() }}\n"
                         'fn main() {{ println!("{{}}", f()) }}',
     [{'c': c} for c in ['a', 'Z', '1', ' ']]),
    ("fam/vec_of_strings_{n}", 'pub fn f() -> usize {{ let v = vec![String::from("a"), String::from("bb")]; {body} v.len() }}\n'
                               'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n, 'body': ' '.join(['v.push(String::from("c"));'] * n)} for n in range(0, 4)]),
    ("fam/bad_index_type_{k}", 'pub fn f() -> usize {{ let v = vec![1, 2]; v[{i}] }}\n'
                               'fn main() {{ println!("{{}}", f()) }}',
     [{'k': k, 'i': i} for k, i in [
         ('str', '"x"'), ('float', '1.5'), ('bool', 'true'), ('vec', 'vec![1]'),
     ]]),
    ("fam/bad_wrong_return_{t}", 'pub fn f() -> {t} {{ "s" }}\n'
                                 'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'u8', 'usize', 'bool']]),
    ("fam/bad_uninit_{t}", 'pub fn f() -> {t} {{ let x: {t}; x }}\n'
                           'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'u8', 'usize']]),
    # ---- reject families: the same idioms, done wrong ----
    ("fam/bad_move_{t}", 'pub fn f() -> usize {{ let s = String::from("a"); let t = s; let u = s; t.len() + u.len() }}\n'
                         'fn main() {{ println!("{{}}", f()) }}', [{'t': 1}]),
    ("fam/bad_borrow_after_move_{t}", 'pub fn f() -> usize {{ let v = vec![{a}]; let w = v; v.len() + w.len() }}\n'
                                      'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a} for t, a in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'), ('String', 'String::from("s")'),
     ]]),
    ("fam/bad_double_mut_{t}", 'pub fn f() -> {t} {{ let mut x: {t} = 1; let a = &mut x; let b = &mut x; *a + *b }}\n'
                               'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'i64', 'u8', 'usize']]),
    ("fam/bad_write_while_shared_{t}", 'pub fn f() -> {t} {{ let mut x: {t} = 1; let r = &x; x = 2; *r }}\n'
                                       'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'i64', 'u8', 'usize']]),
    ("fam/bad_return_borrow_{t}", 'pub fn f() -> &\'static {t} {{ let x: {t} = 1; &x }}\n'
                                  'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'i64', 'u8', 'usize']]),
    ("fam/bad_mismatch_{t}", 'pub fn f() -> {t} {{ let x: i32 = 1; x }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['String', 'bool', 'char', 'Vec<i32>', 'u8']]),
    ("fam/bad_arg_{t}", 'pub fn g(x: {t}) -> {t} {{ x }}\n'
                        'pub fn f() -> {t} {{ g("wrong") }}\n'
                        'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'u8', 'usize', 'bool', 'f64']]),
    ("fam/bad_field_{f}", 'pub struct S {{ pub a: i32 }}\n'
                          'pub fn f() -> i32 {{ let s = S {{ a: 1 }}; s.{f} }}\n'
                          'fn main() {{ println!("{{}}", f()) }}',
     [{'f': f} for f in ['b', 'c', 'aa', 'len']]),
    ("fam/bad_method_{m}", 'pub fn f() -> usize {{ let v = vec![1, 2]; v.{m}() }}\n'
                           'fn main() {{ println!("{{}}", f()) }}',
     [{'m': m} for m in ['nope', 'len2', 'push2', 'size']]),
    ("fam/bad_unwrap_none_{t}", 'pub fn f() -> {t} {{ let o: Option<{t}> = None; o.unwrap() }}\n'
                                'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'u8', 'usize', 'bool']]),
    ("fam/bad_question_{t}", 'pub fn f() -> {t} {{ let r: Result<{t}, String> = Err(String::from("e")); r? }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'u8', 'usize']]),
    ("fam/bad_index_str_{t}", 'pub fn f() -> {t} {{ let v = vec![1, 2]; v["x"] }}\n'
                              'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'u8', 'usize']]),
    ("fam/bad_iterate_mutate_{t}", 'pub fn f() -> usize {{ let mut v = vec![{a}, {b}]; for x in &v {{ v.push(*x); }} v.len() }}\n'
                                   'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, (a, b) in [
         ('i32', (1, 2)), ('u8', (1, 2)), ('usize', (1, 2)),
     ]],
     'fn f() -> usize {{\n    let mut v = vec![{a}, {b}]\n    for x in &v {{\n        v.push(*x)\n    }}\n    v.len()\n}}\n'
     'fn main() {{ println!("{{}}", f()) }}'),
    ("fam/bad_two_shared_mut_{t}", 'pub fn f() -> {t} {{ let mut v = vec![{a}]; let r = &v; v.push({a}); *r.first().unwrap() }}\n'
                                   'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a} for t, a in [
         ('i32', '1'), ('u8', '1'), ('usize', '1'),
     ]]),
    ("fam/bad_use_after_drop_{t}", 'pub fn f() -> usize {{ let v = vec![{a}]; drop(v); v.len() }}\n'
                                   'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a} for t, a in [
         ('i32', '1'), ('u8', '1'), ('String', 'String::from("s")'),
     ]]),
    ("fam/bad_generic_bound_{t}", 'pub fn f<T: {t}>(x: T) -> T {{ x }}\n'
                                  'pub fn g() -> usize {{ f(vec![1]) .len() }}\n'
                                  'fn main() {{ println!("{{}}", g()) }}',
     [{'t': t} for t in ['Copy + Clone', 'PartialOrd', 'Iterator']]),
    ("fam/bad_missing_semicolon_free_{t}", 'pub fn f() -> {t} {{ let v: Vec<{t}> = vec![]; v[0] }}\n'
                                           'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'u8', 'String']]),
    # ---- third batch: the rejects a program hits while it is being written ----
    ("fam/bad_arity_{n}", 'pub fn g(a: i32, b: i32) -> i32 {{ a + b }}\n'
                          'pub fn f() -> i32 {{ g({args}) }}\n'
                          'fn main() {{ println!("{{}}", f()) }}',
     [{'n': n, 'args': args} for n, args in [
         (1, '1'), (3, '1, 2, 3'), (0, ''),
     ]]),
    ("fam/bad_field_type_{t}", 'pub struct S {{ pub a: i32 }}\n'
                               'pub fn f() -> i32 {{ let s = S {{ a: {v} }}; s.a }}\n'
                               'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('str', '"x"'), ('bool', 'true'), ('vec', 'vec![1]'),
     ]]),
    ("fam/bad_missing_field_{t}", 'pub struct S {{ pub a: i32, pub b: {t} }}\n'
                                  'pub fn f() -> i32 {{ let s = S {{ a: 1 }}; s.a }}\n'
                                  'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'String', 'bool']]),
    ("fam/bad_dup_field_{t}", 'pub struct S {{ pub a: i32, pub b: {t} }}\n'
                              'pub fn f() -> i32 {{ let s = S {{ a: 1, a: 2, b: {v} }}; s.a }}\n'
                              'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('bool', 'true'), ('String', 'String::from("s")'),
     ]]),
    ("fam/bad_shadow_mut_{t}", 'pub fn f() -> {t} {{ let mut v = {a}; let v = v; v }}\n'
                               'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a} for t, a in [
         ('i32', '1'), ('usize', '1'), ('String', 'String::from("s")'),
     ]]),
    ("fam/bad_immut_assign_{t}", 'pub fn f() -> {t} {{ let v = {a}; v = {b}; v }}\n'
                                 'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a, 'b': b} for t, a, b in [
         ('i32', '1', '2'), ('usize', '1', '2'), ('bool', 'true', 'false'),
     ]]),
    ("fam/bad_question_plain_{t}", 'pub fn g(n: {t}) -> {t} {{ n }}\n'
                             'pub fn f() -> {t} {{ let x = g(1)?; x }}\n'
                             'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'usize', 'String']]),
    ("fam/bad_break_outside_{t}", 'pub fn f() -> {t} {{ break; {v} }}\n'
                                  'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('usize', '1'), ('bool', 'true'),
     ]]),
    ("fam/bad_unit_return_{t}", 'pub fn f() {{ {v} }}\n'
                                'fn main() {{ f() }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('String', 'String::from("s")'), ('bool', 'true'),
     ]]),
    ("fam/bad_call_nonfn_{t}", 'pub fn f() -> {t} {{ let n = {a}; n() }}\n'
                               'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a} for t, a in [
         ('i32', '1'), ('usize', '2'), ('bool', 'true'),
     ]]),
    ("fam/bad_index_assign_type_{t}", 'pub fn f() -> i32 {{ let mut v = vec![1, 2]; v[0] = {v}; v[0] }}\n'
                                      'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('str', '"x"'), ('bool', 'true'), ('float', '1.5'),
     ]]),
    ("fam/bad_compare_{t}", 'pub fn f() -> bool {{ let a: {t} = {a}; let b = "s"; a == b }}\n'
                            'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'a': a} for t, a in [
         ('i32', '1'), ('usize', '1'), ('bool', 'true'),
     ]]),
    ("fam/bad_add_types_{t}", 'pub fn f() -> {t} {{ let a: {t} = 1; let b: i32 = 2; a + b }}\n'
                              'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['u8', 'usize', 'String']]),
    ("fam/bad_method_on_{t}", 'pub fn f() -> usize {{ let n: {t} = 1; n.push_str("x") }}\n'
                              'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t} for t in ['i32', 'usize', 'bool']]),
    ("fam/bad_struct_update_{t}", 'pub struct S {{ pub a: i32, pub b: {t} }}\n'
                                  'pub fn f() -> i32 {{ let s = S {{ a: 1, b: {v} }}; let t = S {{ a: 2, ..s }}; t.a }}\n'
                                  'fn main() {{ println!("{{}}", f()) }}',
     [{'t': t, 'v': v} for t, v in [
         ('i32', '1'), ('String', 'String::from("s")'), ('bool', 'true'),
     ]]),
]


def expand():
    """PROGRAMS plus one row per family instantiation.

    A family is (name, rust, values) or (name, rust, values, shiba). The fourth
    is for a shape whose transliteration needs a newline inside a block — a
    `for` body, an `if` chain — which the inline form cannot supply.
    """
    out = list(PROGRAMS)
    for family in FAMILIES:
        name, template, values = family[0], family[1], family[2]
        shiba = family[3] if len(family) > 3 else None
        for value in values:
            out.append((
                name.format(**value),
                template.format(**value),
                shiba.format(**value) if shiba else None,
            ))
    return out


def translit(rust):
    """Rust -> shiba for the rows above.

    The two differ in punctuation only: a statement ends at a newline rather
    than a `;`, and a macro call carries no `!`. A `;` inside `[...]` is a
    repeat's count and stays, and one inside a string literal is text. Braces
    and closures are spelled the same, so nothing else is rewritten.
    """
    s = re.sub(r'#\[[^\]]*\]\s*', '', rust)
    s = re.sub(r'\bpub (fn|struct|enum|trait|use)\b', r'\1', s)
    s = re.sub(r'\bpub ', '', s)
    s = re.sub(r'\b(println|format|print|eprintln|write|panic|assert|assert_eq|assert_ne|vec|matches|debug_assert)!\(',
               r'\1(', s)
    out, depth, in_str, i = [], 0, False, 0
    while i < len(s):
        ch = s[i]
        if in_str:
            out.append(ch)
            if ch == '\\' and i + 1 < len(s):
                out.append(s[i + 1])
                i += 2
                continue
            if ch == '"':
                in_str = False
            i += 1
            continue
        if ch == '"':
            in_str = True
        elif ch in '([{':
            depth += 1
        elif ch in ')]}':
            depth -= 1
        if ch == ';' and depth == 0:
            out.append('\n')
        else:
            out.append(ch)
        i += 1
    return ''.join(out)


def parses(shibac, source, tmp):
    """Whether shibac reads the source at all (E0010 is a parse error)."""
    path = os.path.join(tmp, 'p.shiba')
    open(path, 'w').write(source)
    p = subprocess.run([shibac, 'check', path], capture_output=True, text=True)
    return 'E0010' not in p.stdout + p.stderr, (p.stdout + p.stderr).strip()[:200]


def measure(rust, tmp):
    path = os.path.join(tmp, 'x.rs')
    open(path, 'w').write(rust)
    out = os.path.join(tmp, 'x')
    p = subprocess.run(['rustc', '--edition', '2024', '-o', out, path],
                       capture_output=True, text=True)
    if p.returncode != 0:
        m = re.search(r'error\[(E\d+)\]', p.stderr)
        if not m:
            m = re.search(r'^error: (.+)$', p.stderr, re.M)
        return (m.group(1) if m and m.group(1).startswith('E') else 'error'), None, p.stderr
    run = subprocess.run([out], capture_output=True, text=True, timeout=30)
    return 'ok', (run.stdout, run.returncode), p.stderr


def rustc_version(tmp):
    """The `rustc --version` the verdicts below were measured with."""
    p = subprocess.run(['rustc', '--version'], capture_output=True, text=True)
    return (p.stdout or p.stderr).strip()


def main():
    rows, bad, unparseable = [], [], []
    shibac = os.environ.get('SHIBAC', '')
    version = ''
    with tempfile.TemporaryDirectory() as tmp:
        version = rustc_version(tmp)
        for name, rust, shiba in expand():
            verdict, ran, err = measure(rust, tmp)
            if verdict == 'error':
                bad.append((name, err.strip().splitlines()[:3]))
                continue
            source = shiba if shiba is not None else translit(rust)
            if shibac:
                ok, why = parses(shibac, source, tmp)
                if not ok:
                    unparseable.append((name, source, why))
                    continue
            # The task names the Rust text as part of the row: a later batch
            # re-checks a verdict against the twin, not against `build.py`.
            row = {'name': name, 'shiba': source, 'rust': verdict,
                   'rust_text': rust, 'rustc': version}
            if verdict == 'ok':
                row['out'], row['exit'] = ran
            rows.append(row)
    for name, err in bad:
        print(f'DROPPED {name}: rustc gave no code — {err}', file=sys.stderr)
    for name, source, why in unparseable:
        print(f'UNPARSEABLE {name}: {why}\n  {source!r}', file=sys.stderr)
    if '--show' in sys.argv:
        for r in rows:
            print(json.dumps(r)[:160])
        return 0
    with open(HERE + '/corpus.jsonl', 'w') as f:
        for r in rows:
            f.write(json.dumps(r) + '\n')
    print(f'{len(rows)} rows written, {len(bad)} dropped, {len(unparseable)} unparseable')
    return 0


if __name__ == '__main__':
    sys.exit(main())
