//! Random well-typed Shibalang programs and their expected output.
//!
//! A program is generated as a small IR, printed as source, and run by an
//! interpreter that models drop order. Ints stay small by construction: every
//! arithmetic result is reduced `% 1000`, so no overflow can occur.

#![allow(dead_code)]

use std::fmt::Write;

pub struct Rng(pub u64);

impl Rng {
    pub fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
    pub fn below(&mut self, n: u64) -> u64 {
        self.next() % n
    }
    pub fn chance(&mut self, pct: u64) -> bool {
        self.below(100) < pct
    }
}

#[derive(Clone, Debug)]
enum E {
    Lit(i64),
    Var(usize),
    Bin(char, Box<E>, Box<E>),
    PtF(usize, bool),
    At(usize, usize),
    VLen(usize),
    SLen(usize),
    DId(usize),
    DAt(usize, usize),
    Area(usize),
    Call(usize, Box<E>),
    Clo(usize, Box<E>),
    MClo(usize),
    Temp(i64),
}

#[derive(Clone, Debug)]
struct Cond(E, &'static str, E);

#[derive(Clone, Debug)]
enum Src {
    Make(i64),
    Var(usize),
}

#[derive(Clone, Debug)]
enum S {
    LetInt(usize, bool, E),
    SetInt(usize, E),
    Print(E),
    PrintLit(String),
    If(Cond, Vec<S>, Vec<S>),
    For(usize, i64, Vec<S>),
    While(usize, i64, Vec<S>),
    Break,
    Continue,
    Block(Vec<S>),
    LetPt(usize, E, E),
    SetPt(usize, bool, E),
    LetShape(usize, u8, i64, i64),
    LetVec(usize),
    Push(usize, E),
    LetStr(usize, String),
    PushStr(usize, String),
    PrintStr(usize),
    LetD(usize, bool, i64),
    SetD(usize, i64),
    TempD(i64),
    Eat(usize),
    Pass(usize),
    LetDVec(usize),
    PushD(usize, Src),
    LetClo(usize, usize, i64),
    LetMClo(usize, usize),
    LetSlot(usize, Option<i64>),
    MatchSlot(usize),
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Ty {
    Int,
    Pt,
    Shape,
    Vec,
    Str,
    D,
    DVec,
    Clo,
    MClo,
    Slot,
}

struct Var {
    ty: Ty,
    mutable: bool,
    loops: usize,
    moved: bool,
    len: usize,
    decl_block: usize,
}

pub struct Program {
    funcs: Vec<(i64, i64)>,
    body: Vec<S>,
}

struct Gen {
    rng: Rng,
    vars: Vec<Var>,
    scopes: Vec<(usize, Vec<usize>)>,
    next_block: usize,
    loops: usize,
    funcs: Vec<(i64, i64)>,
    fuel: i32,
}

impl Gen {
    fn visible(&self, ty: Ty, ok: impl Fn(&Var) -> bool) -> Vec<usize> {
        let mut out = Vec::new();
        for (_, ids) in &self.scopes {
            for &id in ids {
                let v = &self.vars[id];
                if v.ty == ty && !v.moved && ok(v) {
                    out.push(id);
                }
            }
        }
        out
    }

    fn pick(&mut self, ids: &[usize]) -> Option<usize> {
        if ids.is_empty() {
            None
        } else {
            Some(ids[self.rng.below(ids.len() as u64) as usize])
        }
    }

    fn declare(&mut self, ty: Ty, mutable: bool) -> usize {
        let id = self.vars.len();
        let block = self.scopes.last().expect("a scope").0;
        self.vars.push(Var {
            ty,
            mutable,
            loops: self.loops,
            moved: false,
            len: 0,
            decl_block: block,
        });
        self.scopes.last_mut().expect("a scope").1.push(id);
        id
    }

    fn cur_block(&self) -> usize {
        self.scopes.last().expect("a scope").0
    }

    /// Variables of `ty` declared in the current block and loop.
    fn local(&self, ty: Ty) -> Vec<usize> {
        let (b, l) = (self.cur_block(), self.loops);
        self.visible(ty, |v| v.decl_block == b && v.loops == l)
    }

    fn expr(&mut self, depth: u32, temps: bool) -> E {
        let n = if depth == 0 { 3 } else { 14 };
        for _ in 0..8 {
            match self.rng.below(n) {
                0 | 1 => return E::Lit(self.rng.below(100) as i64),
                2 => {
                    let ids = self.visible(Ty::Int, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::Var(v);
                    }
                }
                3 | 4 => {
                    let op = ['+', '-', '*'][self.rng.below(3) as usize];
                    let l = self.expr(depth - 1, temps);
                    let r = self.expr(depth - 1, temps);
                    return E::Bin(op, Box::new(l), Box::new(r));
                }
                5 => {
                    let ids = self.visible(Ty::Pt, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::PtF(v, self.rng.chance(50));
                    }
                }
                6 => {
                    let ids = self.visible(Ty::Vec, |v| v.len > 0);
                    if let Some(v) = self.pick(&ids) {
                        let i = self.rng.below(self.vars[v].len as u64) as usize;
                        return E::At(v, i);
                    }
                }
                7 => {
                    let ids = self.visible(Ty::Vec, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::VLen(v);
                    }
                    let ids = self.visible(Ty::Str, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::SLen(v);
                    }
                }
                8 => {
                    let ids = self.visible(Ty::D, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::DId(v);
                    }
                }
                9 => {
                    let ids = self.visible(Ty::DVec, |v| v.len > 0);
                    if let Some(v) = self.pick(&ids) {
                        let i = self.rng.below(self.vars[v].len as u64) as usize;
                        return E::DAt(v, i);
                    }
                }
                10 => {
                    let ids = self.visible(Ty::Shape, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::Area(v);
                    }
                }
                11 => {
                    if !self.funcs.is_empty() {
                        let k = self.rng.below(self.funcs.len() as u64) as usize;
                        return E::Call(k, Box::new(self.expr(depth - 1, temps)));
                    }
                }
                12 => {
                    let ids = self.visible(Ty::Clo, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::Clo(v, Box::new(self.expr(depth - 1, temps)));
                    }
                    let ids = self.visible(Ty::MClo, |_| true);
                    if let Some(v) = self.pick(&ids) {
                        return E::MClo(v);
                    }
                }
                _ => {
                    if temps {
                        return E::Temp(1 + self.rng.below(99) as i64);
                    }
                }
            }
        }
        E::Lit(self.rng.below(100) as i64)
    }

    fn cond(&mut self) -> Cond {
        let ops = ["<", ">", "==", "!=", "<=", ">="];
        let op = ops[self.rng.below(6) as usize];
        Cond(self.expr(2, false), op, self.expr(1, false))
    }

    fn word(&mut self) -> String {
        let n = 1 + self.rng.below(4);
        (0..n)
            .map(|_| (b'a' + self.rng.below(26) as u8) as char)
            .collect()
    }

    /// Mark a variable as consumed.
    fn consume(&mut self, v: usize) {
        self.vars[v].moved = true;
    }

    /// Variables that may be moved here: declared in this loop nesting.
    fn movable(&self, ty: Ty) -> Vec<usize> {
        let l = self.loops;
        self.visible(ty, |v| v.loops == l)
    }

    fn block(&mut self, count: u64, depth: u32) -> Vec<S> {
        self.next_block += 1;
        let id = self.next_block;
        self.scopes.push((id, Vec::new()));
        let mut out = Vec::new();
        for _ in 0..count {
            if self.fuel <= 0 {
                break;
            }
            self.fuel -= 1;
            if let Some(s) = self.stmt(depth) {
                out.push(s);
            }
        }
        self.scopes.pop();
        pad_tail(&mut out);
        out
    }

    fn stmt(&mut self, depth: u32) -> Option<S> {
        for _ in 0..10 {
            let s = self.stmt_try(depth);
            if s.is_some() {
                return s;
            }
        }
        None
    }

    fn sub(&mut self, depth: u32) -> Vec<S> {
        let n = 1 + self.rng.below(4);
        self.block(n, depth - 1)
    }

    fn stmt_try(&mut self, depth: u32) -> Option<S> {
        let k = self.rng.below(34);
        match k {
            0 | 1 => {
                let e = self.expr(3, true);
                let m = self.rng.chance(60);
                let v = self.declare(Ty::Int, m);
                Some(S::LetInt(v, m, e))
            }
            2 | 3 => {
                let ids = self.visible(Ty::Int, |v| v.mutable);
                let v = self.pick(&ids)?;
                Some(S::SetInt(v, self.expr(3, true)))
            }
            4 | 5 => Some(S::Print(self.expr(3, true))),
            6 => {
                let w = self.word();
                Some(S::PrintLit(w))
            }
            7 | 8 if depth > 0 => {
                let c = self.cond();
                let a = self.sub(depth);
                let b = if self.rng.chance(50) {
                    self.sub(depth)
                } else {
                    Vec::new()
                };
                Some(S::If(c, a, b))
            }
            9 | 10 if depth > 0 => {
                let n = 1 + self.rng.below(4) as i64;
                self.loops += 1;
                self.next_block += 1;
                let bid = self.next_block;
                self.scopes.push((bid, Vec::new()));
                let v = self.declare(Ty::Int, false);
                let w = self.rng.chance(40);
                let mut body = Vec::new();
                for _ in 0..=self.rng.below(5) {
                    if self.fuel <= 0 {
                        break;
                    }
                    self.fuel -= 1;
                    if let Some(s) = self.stmt(depth - 1) {
                        body.push(s);
                    }
                }
                self.scopes.pop();
                pad_tail(&mut body);
                self.loops -= 1;
                // `w` loops count up from 0 first thing, so their var is mutable.
                self.vars[v].mutable = false;
                Some(if w {
                    S::While(v, n, body)
                } else {
                    S::For(v, n, body)
                })
            }
            11 if self.loops > 0 => {
                let c = Cond(
                    self.expr(1, false),
                    ["<", ">", "=="][self.rng.below(3) as usize],
                    self.expr(1, false),
                );
                let jump = if self.rng.chance(50) {
                    S::Break
                } else {
                    S::Continue
                };
                Some(S::If(c, vec![jump], Vec::new()))
            }
            12 if depth > 0 => Some(S::Block(self.sub(depth))),
            13 => {
                let (x, y) = (self.expr(2, true), self.expr(2, true));
                let v = self.declare(Ty::Pt, true);
                Some(S::LetPt(v, x, y))
            }
            14 => {
                let ids = self.visible(Ty::Pt, |_| true);
                let v = self.pick(&ids)?;
                let f = self.rng.chance(50);
                Some(S::SetPt(v, f, self.expr(2, true)))
            }
            15 => {
                let kind = self.rng.below(3) as u8;
                let (a, b) = (self.rng.below(100) as i64, self.rng.below(100) as i64);
                let v = self.declare(Ty::Shape, false);
                Some(S::LetShape(v, kind, a, b))
            }
            16 => Some(S::LetVec(self.declare(Ty::Vec, true))),
            17 | 18 => {
                let ids = self.local(Ty::Vec);
                let v = self.pick(&ids)?;
                let e = self.expr(2, true);
                self.vars[v].len += 1;
                Some(S::Push(v, e))
            }
            19 => {
                let w = self.word();
                let v = self.declare(Ty::Str, true);
                self.vars[v].len = w.len();
                Some(S::LetStr(v, w))
            }
            20 => {
                let ids = self.local(Ty::Str);
                let v = self.pick(&ids)?;
                let w = self.word();
                self.vars[v].len += w.len();
                Some(S::PushStr(v, w))
            }
            21 => {
                let ids = self.visible(Ty::Str, |_| true);
                Some(S::PrintStr(self.pick(&ids)?))
            }
            22 | 23 => {
                let id = 1 + self.rng.below(99) as i64;
                let m = self.rng.chance(50);
                let v = self.declare(Ty::D, m);
                Some(S::LetD(v, m, id))
            }
            24 => {
                let ids = self.visible(Ty::D, |v| v.mutable && v.loops == self.loops);
                let v = self.pick(&ids)?;
                Some(S::SetD(v, 1 + self.rng.below(99) as i64))
            }
            25 => Some(S::TempD(1 + self.rng.below(99) as i64)),
            26 => {
                let ids = self.movable(Ty::D);
                let v = self.pick(&ids)?;
                self.consume(v);
                Some(S::Eat(v))
            }
            27 => {
                let ids = self.visible(Ty::D, |v| v.mutable && v.loops == self.loops);
                Some(S::Pass(self.pick(&ids)?))
            }
            28 => Some(S::LetDVec(self.declare(Ty::DVec, true))),
            29 => {
                let ids = self.local(Ty::DVec);
                let dv = self.pick(&ids)?;
                let src = if self.rng.chance(50) {
                    let ids = self.movable(Ty::D);
                    match self.pick(&ids) {
                        Some(v) => {
                            self.consume(v);
                            Src::Var(v)
                        }
                        None => Src::Make(1 + self.rng.below(99) as i64),
                    }
                } else {
                    Src::Make(1 + self.rng.below(99) as i64)
                };
                self.vars[dv].len += 1;
                Some(S::PushD(dv, src))
            }
            30 => {
                let ids = self.visible(Ty::Int, |v| !v.mutable);
                let cap = self.pick(&ids)?;
                let mul = self.rng.below(10) as i64;
                let v = self.declare(Ty::Clo, false);
                Some(S::LetClo(v, cap, mul))
            }
            31 => {
                let ids = self.movable(Ty::D);
                let d = self.pick(&ids)?;
                self.consume(d);
                let v = self.declare(Ty::MClo, false);
                Some(S::LetMClo(v, d))
            }
            32 => {
                let id = self.rng.chance(60).then(|| 1 + self.rng.below(99) as i64);
                Some(S::LetSlot(self.declare(Ty::Slot, false), id))
            }
            _ => {
                let ids = self.movable(Ty::Slot);
                let v = self.pick(&ids)?;
                self.consume(v);
                Some(S::MatchSlot(v))
            }
        }
    }
}

fn has_temp(e: &E) -> bool {
    match e {
        E::Temp(_) => true,
        E::Bin(_, l, r) => has_temp(l) || has_temp(r),
        E::Call(_, a) | E::Clo(_, a) => has_temp(a),
        _ => false,
    }
}

/// A tail expression's temporaries outlive the block's locals (SPEC), so a
/// block never ends in a statement that has any.
fn pad_tail(body: &mut Vec<S>) {
    let tail_temp = match body.last() {
        Some(S::Print(e) | S::SetInt(_, e) | S::SetPt(_, _, e) | S::Push(_, e)) => has_temp(e),
        _ => false,
    };
    if tail_temp {
        body.push(S::PrintLit("end".into()));
    }
}

pub fn generate(seed: u64) -> Program {
    let mut g = Gen {
        rng: Rng(seed ^ 0xD1B5_4A32_D192_ED03),
        vars: Vec::new(),
        scopes: Vec::new(),
        next_block: 0,
        loops: 0,
        funcs: Vec::new(),
        fuel: 40,
    };
    for _ in 0..g.rng.below(3) {
        let f = (g.rng.below(10) as i64, g.rng.below(100) as i64);
        g.funcs.push(f);
    }
    let n = 6 + g.rng.below(14);
    let body = g.block(n, 3);
    Program {
        funcs: g.funcs,
        body,
    }
}

// ---- printing ----

/// Whether closure `v` captures its whole `D`. Reading `d.id` alone copies the
/// field, and `d` drops where it was declared, as in Rust.
fn takes_whole(v: usize) -> bool {
    v.is_multiple_of(2)
}

fn name(v: usize) -> String {
    format!("v{v}")
}

fn paren(e: &E) -> String {
    match e {
        E::Bin(..) => format!("({})", ex(e)),
        _ => ex(e),
    }
}

fn ex(e: &E) -> String {
    match e {
        E::Lit(n) => n.to_string(),
        E::Var(v) => name(*v),
        E::Bin(op, l, r) => format!("({} {} {}) % 1000", paren(l), op, paren(r)),
        E::PtF(v, x) => format!("{}.{}", name(*v), if *x { "x" } else { "y" }),
        E::At(v, i) => format!("{}[{}]", name(*v), i),
        E::VLen(v) | E::SLen(v) => format!("({}.len() as i32)", name(*v)),
        E::DId(v) => format!("{}.id", name(*v)),
        E::DAt(v, i) => format!("{}[{}].id", name(*v), i),
        E::Area(v) => format!("area(&{})", name(*v)),
        E::Call(k, a) => format!("h{k}({})", ex(a)),
        E::Clo(v, a) => format!("{}({})", name(*v), ex(a)),
        E::MClo(v) => format!("{}()", name(*v)),
        E::Temp(id) => format!("make({id}).id"),
    }
}

fn block(out: &mut String, body: &[S], ind: usize) {
    for s in body {
        stmt(out, s, ind);
    }
}

fn stmt(out: &mut String, s: &S, ind: usize) {
    let pad = "    ".repeat(ind);
    let w = |out: &mut String, text: String| {
        let _ = writeln!(out, "{pad}{text}");
    };
    match s {
        S::LetInt(v, m, e) => w(
            out,
            format!(
                "let {}{} = {}",
                if *m { "mut " } else { "" },
                name(*v),
                ex(e)
            ),
        ),
        S::SetInt(v, e) => w(out, format!("{} = {}", name(*v), ex(e))),
        S::Print(e) => w(out, format!("println(\"{{}}\", {})", ex(e))),
        S::PrintLit(t) => w(out, format!("println(\"{t}\")")),
        S::If(c, a, b) => {
            w(out, format!("if {} {} {} {{", ex(&c.0), c.1, ex(&c.2)));
            block(out, a, ind + 1);
            if b.is_empty() {
                w(out, "}".into());
            } else {
                w(out, "} else {".into());
                block(out, b, ind + 1);
                w(out, "}".into());
            }
        }
        S::For(v, n, body) => {
            w(out, format!("for {} in 0..{n}i32 {{", name(*v)));
            block(out, body, ind + 1);
            w(out, "}".into());
        }
        S::While(v, n, body) => {
            w(out, format!("let mut {} = 0", name(*v)));
            w(out, format!("while {} < {n} {{", name(*v)));
            w(out, format!("    {0} = {0} + 1", name(*v)));
            block(out, body, ind + 1);
            w(out, "}".into());
        }
        S::Break => w(out, "break".into()),
        S::Continue => w(out, "continue".into()),
        S::Block(body) => {
            w(out, "{".into());
            block(out, body, ind + 1);
            w(out, "}".into());
        }
        S::LetPt(v, x, y) => w(
            out,
            format!("let mut {} = P {{ x: {}, y: {} }}", name(*v), ex(x), ex(y)),
        ),
        S::SetPt(v, x, e) => w(
            out,
            format!("{}.{} = {}", name(*v), if *x { "x" } else { "y" }, ex(e)),
        ),
        S::LetShape(v, k, a, b) => {
            let val = match k {
                0 => "Shape::Empty".to_string(),
                1 => format!("Shape::Circle({a})"),
                _ => format!("Shape::Rect {{ w: {a}, h: {b} }}"),
            };
            w(out, format!("let {} = {val}", name(*v)));
        }
        S::LetVec(v) => w(out, format!("let mut {}: Vec<i32> = Vec::new()", name(*v))),
        S::Push(v, e) => w(out, format!("{}.push({})", name(*v), ex(e))),
        S::LetStr(v, t) => w(out, format!("let mut {} = String::from(\"{t}\")", name(*v))),
        S::PushStr(v, t) => w(out, format!("{}.push_str(\"{t}\")", name(*v))),
        S::PrintStr(v) => w(out, format!("println(\"{{}}\", {}.as_str())", name(*v))),
        S::LetD(v, m, id) => w(
            out,
            format!(
                "let {}{} = make({id})",
                if *m { "mut " } else { "" },
                name(*v)
            ),
        ),
        S::SetD(v, id) => w(out, format!("{} = make({id})", name(*v))),
        S::TempD(id) => w(out, format!("ignore(make({id}))")),
        S::Eat(v) => w(out, format!("eat({})", name(*v))),
        S::Pass(v) => w(out, format!("{0} = pass({0})", name(*v))),
        S::LetDVec(v) => w(out, format!("let mut {}: Vec<D> = Vec::new()", name(*v))),
        S::PushD(dv, src) => {
            let a = match src {
                Src::Make(id) => format!("make({id})"),
                Src::Var(v) => name(*v),
            };
            w(out, format!("{}.push({a})", name(*dv)));
        }
        S::LetClo(v, cap, mul) => w(
            out,
            format!(
                "let {} = fn(x: i32) -> i32 {{ return (x * {mul} + {}) % 1000 }}",
                name(*v),
                name(*cap)
            ),
        ),
        S::LetMClo(v, d) => w(
            out,
            format!(
                "let {} = move fn() -> i32 {{ return {}.id }}",
                name(*v),
                if takes_whole(*v) {
                    format!("(&{})", name(*d))
                } else {
                    name(*d)
                }
            ),
        ),
        S::LetSlot(v, id) => {
            let val = match id {
                Some(id) => format!("Slot::Full(make({id}))"),
                None => "Slot::Empty".to_string(),
            };
            w(out, format!("let {} = {val}", name(*v)));
        }
        S::MatchSlot(v) => {
            w(out, format!("match {} {{", name(*v)));
            w(out, "    Slot::Full(x) => {".into());
            w(out, "        println(\"got {}\", x.id)".into());
            w(out, "    }".into());
            w(out, "    Slot::Empty => {".into());
            w(out, "        println(\"none\")".into());
            w(out, "    }".into());
            w(out, "}".into());
        }
    }
}

const PRELUDE: &str = "use std::vec::Vec
use std::ops::Drop

struct D {
    id: i32
}

impl Drop for D {
    fn drop(&mut self) {
        println(\"drop {}\", self.id)
    }
}

struct P {
    x: i32
    y: i32
}

enum Shape {
    Empty
    Circle(i32)
    Rect {
        w: i32
        h: i32
    }
}

enum Slot {
    Empty
    Full(D)
}

fn area(s: &Shape) -> i32 {
    match s {
        Shape::Empty => {
            return 0
        }
        Shape::Circle(r) => {
            return *r * *r
        }
        Shape::Rect { w, h } => {
            return *w * *h
        }
    }
}

fn make(n: i32) -> D {
    return D { id: n }
}

fn ignore(d: D) {
}

fn eat(d: D) {
    println(\"eat {}\", d.id)
}

fn pass(d: D) -> D {
    println(\"pass {}\", d.id)
    return d
}
";

impl Program {
    pub fn source(&self) -> String {
        let mut out = String::from(PRELUDE);
        for (k, (a, b)) in self.funcs.iter().enumerate() {
            let _ = write!(
                out,
                "\nfn h{k}(x: i32) -> i32 {{\n    return (x * {a} + {b}) % 1000\n}}\n"
            );
        }
        out.push_str("\nfn main() {\n");
        block(&mut out, &self.body, 1);
        out.push_str("    return\n}\n");
        out
    }

    /// The stdout a correct compiler's program prints.
    pub fn expected(&self) -> String {
        let mut it = Interp {
            vals: Vec::new(),
            out: String::new(),
            funcs: &self.funcs,
            temps: Vec::new(),
        };
        it.run(&self.body);
        it.out
    }
}

// ---- interpreter ----

#[derive(Clone, Debug)]
enum Val {
    Unset,
    Int(i64),
    Pt(i64, i64),
    Shape(u8, i64, i64),
    Vec(Vec<i64>),
    Str(String),
    D(Option<i64>),
    DVec(Vec<i64>),
    Clo(i64, i64),
    /// The id it returns, and whether it owns the `D`.
    MClo(Option<i64>, bool),
    Slot(Option<i64>),
}

#[derive(PartialEq)]
enum Flow {
    Normal,
    Break,
    Continue,
}

struct Interp<'a> {
    vals: Vec<Val>,
    out: String,
    funcs: &'a [(i64, i64)],
    temps: Vec<i64>,
}

impl Interp<'_> {
    fn run(&mut self, body: &[S]) {
        let mut declared = Vec::new();
        self.exec_all(body, &mut declared);
        self.drop_all(&declared);
    }

    fn say(&mut self, t: String) {
        self.out.push_str(&t);
        self.out.push('\n');
    }

    fn set(&mut self, v: usize, val: Val) {
        if self.vals.len() <= v {
            self.vals.resize(v + 1, Val::Unset);
        }
        self.vals[v] = val;
    }

    fn int(&self, v: usize) -> i64 {
        match self.vals[v] {
            Val::Int(n) => n,
            _ => panic!("generator bug: v{v} is not an int"),
        }
    }

    fn drop_id(&mut self, id: i64) {
        self.say(format!("drop {id}"));
    }

    fn drop_all(&mut self, declared: &[usize]) {
        for &v in declared.iter().rev() {
            match std::mem::replace(&mut self.vals[v], Val::Unset) {
                Val::D(Some(id)) | Val::MClo(Some(id), true) | Val::Slot(Some(id)) => {
                    self.drop_id(id);
                }
                Val::DVec(ids) => ids.into_iter().for_each(|id| self.drop_id(id)),
                _ => {}
            }
        }
    }

    fn eval(&mut self, e: &E) -> i64 {
        match e {
            E::Lit(n) => *n,
            E::Var(v) => self.int(*v),
            E::Bin(op, l, r) => {
                let (a, b) = (self.eval(l), self.eval(r));
                (match op {
                    '+' => a + b,
                    '-' => a - b,
                    _ => a * b,
                }) % 1000
            }
            E::PtF(v, x) => match self.vals[*v] {
                Val::Pt(a, b) => {
                    if *x {
                        a
                    } else {
                        b
                    }
                }
                _ => panic!("generator bug: point"),
            },
            E::At(v, i) => match &self.vals[*v] {
                Val::Vec(items) => items[*i],
                _ => panic!("generator bug: vec"),
            },
            E::VLen(v) | E::SLen(v) => match &self.vals[*v] {
                Val::Vec(items) => items.len() as i64,
                Val::Str(t) => t.len() as i64,
                _ => panic!("generator bug: len"),
            },
            E::DId(v) => match self.vals[*v] {
                Val::D(Some(id)) => id,
                _ => panic!("generator bug: D"),
            },
            E::DAt(v, i) => match &self.vals[*v] {
                Val::DVec(ids) => ids[*i],
                _ => panic!("generator bug: dvec"),
            },
            E::Area(v) => match self.vals[*v] {
                Val::Shape(0, ..) => 0,
                Val::Shape(1, a, _) => a * a,
                Val::Shape(_, a, b) => a * b,
                _ => panic!("generator bug: shape"),
            },
            E::Call(k, a) => {
                let x = self.eval(a);
                let (m, c) = self.funcs[*k];
                (x * m + c) % 1000
            }
            E::Clo(v, a) => {
                let x = self.eval(a);
                match self.vals[*v] {
                    Val::Clo(m, c) => (x * m + c) % 1000,
                    _ => panic!("generator bug: closure"),
                }
            }
            E::MClo(v) => match self.vals[*v] {
                Val::MClo(Some(id), _) => id,
                _ => panic!("generator bug: move closure"),
            },
            E::Temp(id) => {
                self.temps.push(*id);
                *id
            }
        }
    }

    /// Evaluate a statement's expression; its temporaries drop afterwards.
    fn eval_stmt(&mut self, e: &E) -> i64 {
        let n = self.eval(e);
        self.flush_temps();
        n
    }

    fn flush_temps(&mut self) {
        while let Some(id) = self.temps.pop() {
            self.drop_id(id);
        }
    }

    fn exec_all(&mut self, body: &[S], declared: &mut Vec<usize>) -> Flow {
        for s in body {
            let f = self.exec(s, declared);
            if f != Flow::Normal {
                return f;
            }
        }
        Flow::Normal
    }

    fn scoped(&mut self, body: &[S]) -> Flow {
        let mut declared = Vec::new();
        let f = self.exec_all(body, &mut declared);
        self.drop_all(&declared);
        f
    }

    fn cond(&mut self, c: &Cond) -> bool {
        let (a, b) = (self.eval(&c.0), self.eval(&c.2));
        match c.1 {
            "<" => a < b,
            ">" => a > b,
            "==" => a == b,
            "!=" => a != b,
            "<=" => a <= b,
            _ => a >= b,
        }
    }

    fn take_d(&mut self, v: usize) -> i64 {
        match std::mem::replace(&mut self.vals[v], Val::D(None)) {
            Val::D(Some(id)) => id,
            other => panic!("generator bug: moved a {other:?}"),
        }
    }

    fn exec(&mut self, s: &S, declared: &mut Vec<usize>) -> Flow {
        match s {
            S::LetInt(v, _, e) => {
                let n = self.eval_stmt(e);
                self.set(*v, Val::Int(n));
                declared.push(*v);
            }
            S::SetInt(v, e) => {
                let n = self.eval_stmt(e);
                self.set(*v, Val::Int(n));
            }
            S::Print(e) => {
                let n = self.eval(e);
                self.say(n.to_string());
                self.flush_temps();
            }
            S::PrintLit(t) => self.say(t.clone()),
            S::If(c, a, b) => {
                let branch = if self.cond(c) { a } else { b };
                return self.scoped(branch);
            }
            S::For(v, n, body) | S::While(v, n, body) => {
                let mut i = 0;
                while i < *n {
                    i += 1;
                    self.set(*v, Val::Int(i - 1));
                    if matches!(s, S::While(..)) {
                        self.set(*v, Val::Int(i));
                    }
                    let mut inner = vec![*v];
                    let f = self.exec_all(body, &mut inner);
                    inner.remove(0);
                    self.drop_all(&inner);
                    if f == Flow::Break {
                        break;
                    }
                }
            }
            S::Break => return Flow::Break,
            S::Continue => return Flow::Continue,
            S::Block(body) => return self.scoped(body),
            S::LetPt(v, x, y) => {
                let (a, b) = (self.eval(x), self.eval(y));
                self.flush_temps();
                self.set(*v, Val::Pt(a, b));
                declared.push(*v);
            }
            S::SetPt(v, x, e) => {
                let n = self.eval_stmt(e);
                if let Val::Pt(a, b) = &mut self.vals[*v] {
                    if *x {
                        *a = n;
                    } else {
                        *b = n;
                    }
                }
            }
            S::LetShape(v, k, a, b) => {
                self.set(*v, Val::Shape(*k, *a, *b));
                declared.push(*v);
            }
            S::LetVec(v) => {
                self.set(*v, Val::Vec(Vec::new()));
                declared.push(*v);
            }
            S::Push(v, e) => {
                let n = self.eval_stmt(e);
                if let Val::Vec(items) = &mut self.vals[*v] {
                    items.push(n);
                }
            }
            S::LetStr(v, t) => {
                self.set(*v, Val::Str(t.clone()));
                declared.push(*v);
            }
            S::PushStr(v, t) => {
                if let Val::Str(s) = &mut self.vals[*v] {
                    s.push_str(t);
                }
            }
            S::PrintStr(v) => {
                if let Val::Str(t) = &self.vals[*v] {
                    let t = t.clone();
                    self.say(t);
                }
            }
            S::LetD(v, _, id) => {
                self.set(*v, Val::D(Some(*id)));
                declared.push(*v);
            }
            S::SetD(v, id) => {
                if let Val::D(Some(old)) = std::mem::replace(&mut self.vals[*v], Val::D(Some(*id)))
                {
                    self.drop_id(old);
                }
            }
            S::TempD(id) => self.drop_id(*id),
            S::Eat(v) => {
                let id = self.take_d(*v);
                self.say(format!("eat {id}"));
                self.drop_id(id);
            }
            S::Pass(v) => {
                if let Val::D(Some(id)) = self.vals[*v] {
                    self.say(format!("pass {id}"));
                }
            }
            S::LetDVec(v) => {
                self.set(*v, Val::DVec(Vec::new()));
                declared.push(*v);
            }
            S::PushD(dv, src) => {
                let id = match src {
                    Src::Make(id) => *id,
                    Src::Var(v) => self.take_d(*v),
                };
                if let Val::DVec(ids) = &mut self.vals[*dv] {
                    ids.push(id);
                }
            }
            S::LetClo(v, cap, mul) => {
                let c = self.int(*cap);
                self.set(*v, Val::Clo(*mul, c));
                declared.push(*v);
            }
            S::LetMClo(v, d) if takes_whole(*v) => {
                let id = self.take_d(*d);
                self.set(*v, Val::MClo(Some(id), true));
                declared.push(*v);
            }
            S::LetMClo(v, d) => {
                let id = self.eval(&E::DId(*d));
                self.set(*v, Val::MClo(Some(id), false));
                declared.push(*v);
            }
            S::LetSlot(v, id) => {
                self.set(*v, Val::Slot(*id));
                declared.push(*v);
            }
            S::MatchSlot(v) => match std::mem::replace(&mut self.vals[*v], Val::Slot(None)) {
                Val::Slot(Some(id)) => {
                    self.say(format!("got {id}"));
                    self.drop_id(id);
                }
                _ => self.say("none".into()),
            },
        }
        Flow::Normal
    }
}
