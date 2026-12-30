//! Which copies of a generic function come out equal (`SHIBA_COPIES`): a measurement, which
//! changes nothing that is built.
//!
//! A copy's key is its lowered body with each type replaced by its layout. Two copies are
//! equal when their keys are, and what they call and drop is equal in turn. That is found by
//! splitting groups until none splits, so functions that call each other need no order.
//! What is not understood goes in by its type's name, so the count can be too low, not too
//! high. One thing is left out: how many bytes a parameter that is a reference points at,
//! which only LLVM's `dereferenceable` tells, and which a shared copy would not say.

use std::fmt::Write as _;
use std::hash::Hash;
use std::rc::Rc;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_ast::Mutability;
use shiba_borrowck::{drop_method, needs_drop};
use shiba_hir::DefId;
use shiba_sir::{
    AggKind, BinOp, Body, CastKind, Const, ConstKind, DropGuard, Operand, Place, Proj, Rvalue,
    Stmt, Terminator,
};
use shiba_typeck::GlobalCtxt;
use shiba_types::{Substs, Ty, TyKind};

use crate::instance::is_intrinsic;
use crate::{
    const_bytes, frozen, glue_inlines, is_fat_pointer, layout_of, path, symbol, type_key,
    unwrapped, vtable_methods, Abi, Instance, ScalarTy, Variants,
};

/// How many of the largest groups [`Copies::report`] lists.
const LISTED: usize = 20;

/// One copy of a generic function.
#[derive(Debug, Clone)]
pub struct Copy {
    /// Its place among the instances given.
    pub at: usize,
    pub name: String,
    /// Its statements and terminators.
    pub size: usize,
    /// Its address is taken, or a vtable holds it: it keeps its own body.
    pub addressed: bool,
    /// It reads `size_of` or `align_of`, which is the same number in an equal copy.
    pub reads_size: bool,
}

/// What [`equal_copies`] found.
#[derive(Debug, Default)]
pub struct Copies {
    /// The functions with a body, generic or not, and their statements and terminators.
    pub functions: usize,
    pub size: usize,
    /// The copies of generic functions among them.
    pub copies: usize,
    pub copies_size: usize,
    /// The copies that read a type's name, which are equal to no other.
    pub named: usize,
    /// The drop functions of types, and the places of those that an earlier one equals.
    pub glue: usize,
    pub equal_glue: Vec<usize>,
    /// The copies that are equal, two or more in each.
    pub groups: Vec<Vec<Copy>>,
}

impl Copies {
    /// The copies of `group` that could go: all but one of those whose address nothing takes.
    fn removable(group: &[Copy]) -> impl Iterator<Item = &Copy> {
        group.iter().filter(|copy| !copy.addressed).skip(1)
    }

    /// The count as text. `times` holds the nanoseconds the backend took for each instance,
    /// where it was measured.
    #[must_use]
    pub fn report(&self, times: Option<&[u64]>) -> String {
        let share = |part: u64, whole: u64| part as f64 * 100.0 / whole.max(1) as f64;
        let gone = || {
            self.groups
                .iter()
                .flat_map(|group| Copies::removable(group))
        };
        let size = |copies: &mut dyn Iterator<Item = &Copy>| copies.map(|copy| copy.size).sum();
        let count = gone().count();
        let gone_size: usize = size(&mut gone());
        let mut out = String::new();
        let _ = writeln!(
            out,
            "copies: {} functions, {} of them copies of generic ones",
            self.functions, self.copies
        );
        let _ = writeln!(
            out,
            "copies: {} groups of equal copies; {count} copies could go ({:.1}% of the functions)",
            self.groups.len(),
            share(count as u64, self.functions as u64)
        );
        let _ = writeln!(
            out,
            "copies: {} lowered instructions, {} in copies; {gone_size} could go ({:.1}%)",
            self.size,
            self.copies_size,
            share(gone_size as u64, self.size as u64)
        );
        match times {
            Some(times) => {
                let whole: u64 = times.iter().sum();
                let part: u64 = gone().filter_map(|copy| times.get(copy.at)).sum();
                let _ = writeln!(
                    out,
                    "copies: {:.1} ms of code generation by function, over all threads; {:.1} ms could go ({:.1}%)",
                    whole as f64 / 1e6,
                    part as f64 / 1e6,
                    share(part, whole)
                );
            }
            None => out.push_str(
                "copies: no time by function here; take the share of the instructions for it\n",
            ),
        }
        let sized = gone().filter(|copy| copy.reads_size).count();
        let kept: Vec<&Copy> = (self.groups.iter().flatten())
            .filter(|copy| copy.addressed)
            .collect();
        let _ = writeln!(
            out,
            "copies: of those that could go, {sized} read `size_of` or `align_of` ({} instructions)",
            size(&mut gone().filter(|copy| copy.reads_size))
        );
        let _ = writeln!(
            out,
            "copies: kept apart: {} equal ones whose address is taken ({} instructions), {} that read a type's name",
            kept.len(),
            size(&mut kept.iter().copied()),
            self.named
        );
        let _ = write!(
            out,
            "copies: beside these, {} drop functions of types, {} equal to another",
            self.glue,
            self.equal_glue.len()
        );
        if let Some(times) = times {
            let part: u64 = self.equal_glue.iter().filter_map(|&at| times.get(at)).sum();
            let _ = write!(
                out,
                " ({:.1} ms, {:.1}%)",
                part as f64 / 1e6,
                share(part, times.iter().sum())
            );
        }
        out.push('\n');
        let mut groups: Vec<(usize, usize, &[Copy])> = (self.groups.iter())
            .map(|group| {
                let count = Copies::removable(group).count();
                (size(&mut Copies::removable(group)), count, &group[..])
            })
            .filter(|(_, count, _)| *count > 0)
            .collect();
        groups.sort_by_key(|(size, ..)| std::cmp::Reverse(*size));
        for (size, count, group) in groups.into_iter().take(LISTED) {
            let names: Vec<&str> = group.iter().take(3).map(|copy| &copy.name[..]).collect();
            let more = if group.len() > 3 { ", .." } else { "" };
            let _ = writeln!(
                out,
                "copies: {size:7} instructions, {count:4} copies: {}{more}",
                names.join(", ")
            );
        }
        out
    }
}

/// Group the copies among `instances`, whose symbols are `symbols`, by what they do.
pub fn equal_copies(
    ctxt: &GlobalCtxt<'_>,
    package: &str,
    instances: &[Instance],
    symbols: &[String],
) -> Copies {
    let mut keys = Keys::new(ctxt, package, instances, symbols);
    let mut nodes = Vec::with_capacity(instances.len());
    for instance in instances {
        let node = match instance {
            Instance::Fn { def, body, .. } => keys.function(*def, body),
            Instance::DropGlue(ty) => keys.glue(*ty),
            // Told apart by name where a body makes one.
            Instance::Vtable(ty, reference) => {
                for (method, substs) in vtable_methods(ctxt, *ty, reference) {
                    keys.take_address(method, &substs);
                }
                Node::default()
            }
        };
        nodes.push(node);
    }
    // The drop functions that a body needs and the list does not have.
    while nodes.len() < instances.len() + keys.more.len() {
        let ty = keys.more[nodes.len() - instances.len()];
        nodes.push(keys.glue(ty));
    }

    let mut texts = Ids::default();
    let mut class: Vec<u32> = nodes
        .iter()
        .map(|node| texts.of(node.key.clone()))
        .collect();
    let mut known = texts.len();
    loop {
        let mut next = Ids::default();
        class = (nodes.iter().zip(&class))
            .map(|(node, own)| {
                let edges: Vec<u32> = node.edges.iter().map(|&to| class[to]).collect();
                next.of((*own, edges))
            })
            .collect();
        if next.len() == known {
            break;
        }
        known = next.len();
    }

    let mut found = Copies::default();
    let mut groups: FxHashMap<u32, Vec<Copy>> = FxHashMap::default();
    let mut glues: FxHashSet<u32> = FxHashSet::default();
    for (at, (instance, node)) in instances.iter().zip(&nodes).enumerate() {
        match instance {
            Instance::Fn { def, substs, body } => {
                let size = body.blocks.iter().map(|block| block.stmts.len() + 1).sum();
                found.functions += 1;
                found.size += size;
                if substs.tys().next().is_none() {
                    continue;
                }
                found.copies += 1;
                found.copies_size += size;
                found.named += usize::from(node.named);
                let types: Vec<String> = (substs.tys())
                    .map(|ty| ty.display(ctxt.tcx()).to_string())
                    .collect();
                groups.entry(class[at]).or_default().push(Copy {
                    at,
                    name: format!("{}<{}>", path(ctxt, *def), types.join(", ")),
                    size,
                    addressed: keys.addressed.contains(&at),
                    reads_size: node.reads_size,
                });
            }
            Instance::DropGlue(_) => {
                found.glue += 1;
                if !glues.insert(class[at]) {
                    found.equal_glue.push(at);
                }
            }
            Instance::Vtable(..) => {}
        }
    }
    found.groups = groups
        .into_values()
        .filter(|group| group.len() > 1)
        .collect();
    found.groups.sort_by_key(|group| group[0].at);
    found
}

/// Small numbers for equal values.
struct Ids<T>(FxHashMap<T, u32>);

impl<T> Default for Ids<T> {
    fn default() -> Ids<T> {
        Ids(FxHashMap::default())
    }
}

impl<T: Eq + Hash> Ids<T> {
    fn of(&mut self, value: T) -> u32 {
        let next = self.0.len() as u32;
        *self.0.entry(value).or_insert(next)
    }

    fn len(&self) -> usize {
        self.0.len()
    }
}

/// What one function does itself, and the functions it calls, in order.
#[derive(Default)]
struct Node {
    key: Rc<str>,
    edges: Vec<usize>,
    reads_size: bool,
    named: bool,
}

/// A key being written.
#[derive(Default)]
struct Draft {
    text: String,
    edges: Vec<usize>,
    reads_size: bool,
    named: bool,
}

impl Draft {
    fn put(&mut self, part: impl std::fmt::Display) {
        let _ = write!(self.text, "{part} ");
    }

    /// Text that may hold anything, by its length first.
    fn put_bytes(&mut self, bytes: &[u8]) {
        self.put(bytes.len());
        for byte in bytes {
            let _ = write!(self.text, "{byte:02x}");
        }
        self.text.push(' ');
    }

    fn call(&mut self, to: usize) {
        self.text.push_str("@ ");
        self.edges.push(to);
    }

    fn done(self) -> Node {
        Node {
            key: self.text.into(),
            edges: self.edges,
            reads_size: self.reads_size,
            named: self.named,
        }
    }
}

struct Keys<'a, 'pkg> {
    ctxt: &'a GlobalCtxt<'pkg>,
    package: &'a str,
    by_symbol: FxHashMap<&'a str, usize>,
    by_fn: FxHashMap<(DefId, Substs), Option<usize>>,
    by_glue: FxHashMap<Ty, usize>,
    /// The types whose drop function has a node after those of the instances.
    more: Vec<Ty>,
    instances: usize,
    addressed: FxHashSet<usize>,
    shapes: Ids<String>,
    shape_of: FxHashMap<Ty, u32>,
}

impl<'a, 'pkg> Keys<'a, 'pkg> {
    fn new(
        ctxt: &'a GlobalCtxt<'pkg>,
        package: &'a str,
        instances: &[Instance],
        symbols: &'a [String],
    ) -> Keys<'a, 'pkg> {
        let mut by_symbol = FxHashMap::default();
        for (at, symbol) in symbols.iter().enumerate() {
            by_symbol.entry(symbol.as_str()).or_insert(at);
        }
        Keys {
            ctxt,
            package,
            by_symbol,
            by_fn: FxHashMap::default(),
            by_glue: FxHashMap::default(),
            more: Vec::new(),
            instances: instances.len(),
            addressed: FxHashSet::default(),
            shapes: Ids::default(),
            shape_of: FxHashMap::default(),
        }
    }

    fn node_of(&mut self, def: DefId, substs: &Substs) -> Option<usize> {
        let (ctxt, package, by_symbol) = (self.ctxt, self.package, &self.by_symbol);
        *(self.by_fn.entry((def, substs.clone()))).or_insert_with(|| {
            by_symbol
                .get(&symbol(ctxt, package, def, substs)[..])
                .copied()
        })
    }

    fn take_address(&mut self, def: DefId, substs: &Substs) {
        if let Some(at) = self.node_of(def, substs) {
            self.addressed.insert(at);
        }
    }

    /// A function by its name and types: equal to itself only.
    fn exact_fn(&self, draft: &mut Draft, def: DefId, substs: &Substs) {
        draft.put(format_args!("{def:?}"));
        for ty in substs.tys() {
            draft.put(type_key(self.ctxt, ty));
        }
    }

    fn put_call(&mut self, draft: &mut Draft, def: DefId, substs: &Substs) {
        match self.node_of(def, substs) {
            Some(to) => draft.call(to),
            None => self.exact_fn(draft, def, substs),
        }
    }

    /// The call of the drop function of `ty`, if it has one.
    fn put_drop(&mut self, draft: &mut Draft, ty: Ty) {
        match self.ctxt.tcx().kind(ty) {
            TyKind::Slice(inner) => {
                draft.put("each");
                draft.put(self.shape(inner));
                self.put_drop(draft, inner);
            }
            TyKind::Dyn(..) => draft.put("dyn"),
            _ if !needs_drop(self.ctxt, ty) => draft.put("-"),
            _ => {
                let to = match self.by_glue.get(&ty) {
                    Some(&to) => to,
                    None => {
                        let symbol = Instance::DropGlue(ty).symbol(self.ctxt, self.package);
                        let listed = self.by_symbol.get(&symbol[..]).copied();
                        let to = listed.unwrap_or_else(|| {
                            self.more.push(ty);
                            self.instances + self.more.len() - 1
                        });
                        self.by_glue.insert(ty, to);
                        to
                    }
                };
                draft.call(to);
            }
        }
    }

    fn glue(&mut self, ty: Ty) -> Node {
        let ctxt = self.ctxt;
        let mut draft = Draft::default();
        draft.put("glue");
        draft.put(self.shape(ty));
        match ctxt.tcx().kind(ty) {
            TyKind::Adt(def, substs) => {
                if ctxt.tcx().def_name(def).as_str() == "Box" {
                    draft.put("box");
                    for inner in substs.tys() {
                        draft.put(self.shape(inner));
                        self.put_drop(&mut draft, inner);
                    }
                }
                if let Some(method) = drop_method(ctxt, def) {
                    draft.put("drop");
                    self.put_call(&mut draft, method, &substs);
                }
                for variant in ctxt.adt_def(def).iter().flat_map(|adt| &adt.variants) {
                    draft.put("variant");
                    for field in &variant.fields {
                        let field = ctxt.field_ty(field, &substs);
                        draft.put(u8::from(glue_inlines(ctxt, field)));
                        self.put_drop(&mut draft, field);
                    }
                }
            }
            TyKind::Tuple(items) => {
                for item in items {
                    draft.put(u8::from(glue_inlines(ctxt, item)));
                    self.put_drop(&mut draft, item);
                }
            }
            TyKind::Array(inner, _) => self.put_drop(&mut draft, inner),
            TyKind::Closure(_, substs) => {
                if let Some(env) = substs.ty(0) {
                    self.put_drop(&mut draft, env);
                }
            }
            _ => draft.put(type_key(ctxt, ty)),
        }
        draft.done()
    }

    /// The number of the layout of a value of `ty`: two types with one number are held, moved
    /// and passed in the same way. Whether an integer has a sign is not in it.
    fn shape(&mut self, ty: Ty) -> u32 {
        if let Some(&shape) = self.shape_of.get(&ty) {
            return shape;
        }
        let text = self.shape_text(ty);
        let shape = self.shapes.of(text);
        self.shape_of.insert(ty, shape);
        shape
    }

    fn shape_text(&mut self, ty: Ty) -> String {
        let (ctxt, tcx) = (self.ctxt, self.ctxt.tcx());
        let whole = layout_of(ctxt, ty);
        let ty = unwrapped(ctxt, ty);
        let layout = layout_of(ctxt, ty);
        let mut text = format!("{} {} ", whole.size, whole.align);
        let _ = match layout.abi {
            Abi::Scalar(ScalarTy::Int(_) | ScalarTy::Uint(_)) => write!(text, "int "),
            abi => write!(text, "{abi:?} "),
        };
        match tcx.kind(ty) {
            TyKind::Int(_) | TyKind::Uint(_) => {}
            TyKind::Ref(_, mutability, inner) => {
                let kind = match mutability {
                    Mutability::Mut => "mut",
                    Mutability::Not if frozen(ctxt, inner) => "ref",
                    Mutability::Not => "cell",
                };
                let _ = write!(text, "{kind} {}", self.wide(ty));
            }
            TyKind::Ptr(..) => {
                let _ = write!(text, "ptr {}", self.wide(ty));
            }
            TyKind::FnPtr(..) | TyKind::FnDef(..) => text.push_str("code"),
            TyKind::Tuple(items) => {
                self.put_fields(&mut text, &layout.fields, &items);
                text.push_str("fields");
            }
            TyKind::Array(inner, len) => {
                let _ = write!(text, "{:?} of {}", tcx.const_value(len), self.shape(inner));
            }
            TyKind::Closure(_, substs) => {
                let env = substs.ty(0).map(|env| self.shape(env));
                let _ = write!(text, "closure {env:?}");
            }
            TyKind::Adt(def, substs) => {
                let variants: Vec<Vec<Ty>> = (ctxt.adt_def(def).iter())
                    .flat_map(|adt| &adt.variants)
                    .map(|variant| {
                        (variant.fields.iter())
                            .map(|field| ctxt.field_ty(field, &substs))
                            .collect()
                    })
                    .collect();
                match &layout.variants {
                    Variants::Tagged {
                        tag_ty,
                        tag_offset,
                        variants: laid,
                    } => {
                        for (types, laid) in variants.iter().zip(laid) {
                            self.put_fields(&mut text, &laid.fields, types);
                            let _ = write!(text, "size {} | ", laid.size);
                        }
                        let _ = write!(text, "tag {} {tag_offset}", type_key(ctxt, *tag_ty));
                    }
                    shape => {
                        for types in &variants {
                            self.put_fields(&mut text, &layout.fields, types);
                            text.push_str("| ");
                        }
                        let _ = write!(text, "{shape:?}");
                    }
                }
                let _ = write!(text, " {}", self.wide(ty));
            }
            // No other has parts, and what is new here is told apart by name.
            _ => text.push_str(&type_key(ctxt, ty)),
        }
        text
    }

    fn put_fields(&mut self, text: &mut String, offsets: &[u64], types: &[Ty]) {
        for (at, &field) in types.iter().enumerate() {
            let _ = write!(text, "{:?}:{} ", offsets.get(at), self.shape(field));
        }
    }

    /// What the second word of a wide pointer is.
    fn wide(&self, ty: Ty) -> &'static str {
        let tcx = self.ctxt.tcx();
        if !is_fat_pointer(self.ctxt, ty) {
            return "thin";
        }
        let inner = match tcx.kind(ty) {
            TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => Some(inner),
            TyKind::Adt(_, substs) => substs.ty(0),
            _ => None,
        };
        match inner.map(|inner| tcx.kind(inner)) {
            Some(TyKind::Dyn(..)) => "vtable",
            _ => "length",
        }
    }

    /// The type of a value that is computed with: a number by its type, as `/` and `<` need its
    /// sign, and a pointer with what it steps over.
    fn put_operand_type(&mut self, draft: &mut Draft, ty: Ty) {
        match self.ctxt.tcx().kind(ty) {
            TyKind::Int(_) | TyKind::Uint(_) | TyKind::Float(_) => {
                draft.put(type_key(self.ctxt, ty));
            }
            TyKind::Ptr(_, inner) | TyKind::Ref(_, _, inner) => {
                draft.put(self.shape(ty));
                draft.put(self.shape(inner));
            }
            _ => draft.put(self.shape(ty)),
        }
    }

    fn function(&mut self, def: DefId, body: &Body) -> Node {
        let mut draft = Draft::default();
        // Only copies of one function are compared: the places in its panics are its own.
        draft.put(format_args!("fn {def:?} {}", body.arg_count));
        for local in &body.locals {
            draft.put(self.shape(local.ty));
        }
        for one in &body.promoted {
            let data = const_bytes(self.ctxt, one.ty, Some(&one.value));
            draft.put(format_args!("promoted {}", data.align));
            draft.put_bytes(&data.bytes);
            draft.put(format_args!("{:?}", data.relocs));
        }
        for one in &body.unwind {
            draft.put(format_args!(
                "unwind {:?} {:?} {} {:?} {:?}",
                one.flag, one.unless, one.free, one.during, one.fill
            ));
            self.place(&mut draft, body, &one.place);
            let ty = one.place.ty(body, self.ctxt);
            if let (true, TyKind::Adt(_, substs)) = (one.free, self.ctxt.tcx().kind(ty)) {
                for inner in substs.tys() {
                    draft.put(self.shape(inner));
                }
            } else {
                self.put_drop(&mut draft, ty);
            }
        }
        for block in &body.blocks {
            draft.put("block");
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Assign(place, value) => {
                        draft.put("=");
                        self.place(&mut draft, body, place);
                        self.rvalue(&mut draft, body, value);
                    }
                    // Neither backend makes code of these.
                    Stmt::StorageLive(_)
                    | Stmt::StorageDead(_)
                    | Stmt::Mention(_)
                    | Stmt::FakeRead(_)
                    | Stmt::Ascribe(..)
                    | Stmt::Nop => {}
                }
            }
            self.terminator(&mut draft, body, &block.term);
            if matches!(
                block.term,
                Terminator::Call { .. } | Terminator::Assert { .. }
            ) {
                draft.put(format_args!("{:?}", block.term_span));
            }
        }
        draft.done()
    }

    fn terminator(&mut self, draft: &mut Draft, body: &Body, term: &Terminator) {
        match term {
            Terminator::Goto(next) => draft.put(format_args!("goto {}", next.0)),
            Terminator::SwitchInt(value, targets, otherwise) => {
                draft.put("switch");
                self.operand(draft, body, value);
                self.put_type_of(draft, body, value);
                for (value, block) in targets {
                    draft.put(format_args!("{value}:{}", block.0));
                }
                draft.put(otherwise.0);
            }
            Terminator::Return => draft.put("return"),
            Terminator::Unreachable => draft.put("unreachable"),
            Terminator::Call {
                func,
                args,
                dest,
                next,
            } => {
                draft.put("call");
                match func {
                    Operand::Const(Const {
                        kind: ConstKind::FnItem(def, substs),
                        ..
                    }) if is_intrinsic(self.ctxt, *def) => self.intrinsic(draft, *def, substs),
                    Operand::Const(Const {
                        kind: ConstKind::FnItem(def, substs),
                        ..
                    }) => self.put_call(draft, *def, substs),
                    _ => {
                        self.operand(draft, body, func);
                        self.put_type_of(draft, body, func);
                    }
                }
                for arg in args {
                    self.operand(draft, body, arg);
                }
                self.place(draft, body, dest);
                draft.put(next.0);
            }
            Terminator::Drop { place, guard, next } => {
                draft.put("drop");
                self.place(draft, body, place);
                self.put_drop(draft, place.ty(body, self.ctxt));
                match guard {
                    DropGuard::Flag(flag) => draft.put(flag.0),
                    other => draft.put(format_args!("{other:?}")),
                }
                draft.put(next.0);
            }
            Terminator::Assert {
                cond,
                expected,
                code,
                index,
                next,
            } => {
                draft.put(format_args!("assert {expected} {code}"));
                self.operand(draft, body, cond);
                if let Some((index, len)) = index {
                    self.operand(draft, body, index);
                    self.operand(draft, body, len);
                }
                draft.put(next.0);
            }
        }
    }

    fn intrinsic(&mut self, draft: &mut Draft, def: DefId, substs: &Substs) {
        let ctxt = self.ctxt;
        let name = ctxt.pkg().def(def).name;
        draft.put(name.as_str());
        match name.as_str() {
            "size_of" | "align_of" => draft.reads_size = true,
            "type_name" | "type_key" => draft.named = true,
            _ => {}
        }
        for ty in substs.tys() {
            match name.as_str() {
                "size_of"
                | "align_of"
                | "ptr_offset"
                | "ptr_read"
                | "ptr_write"
                | "transmute"
                | "discriminant_value"
                | "slice_len"
                | "slice_ptr"
                | "slice_ptr_mut"
                | "slice_range"
                | "slice_range_mut"
                | "slice_from_raw_parts"
                | "slice_from_raw_parts_mut" => draft.put(self.shape(ty)),
                "needs_drop" => draft.put(needs_drop(ctxt, ty)),
                "drop_in_place" => self.put_drop(draft, ty),
                // By name: arithmetic, and what is not known here.
                _ => draft.put(type_key(ctxt, ty)),
            }
        }
    }

    fn put_type_of(&mut self, draft: &mut Draft, body: &Body, operand: &Operand) {
        let ty = match operand {
            Operand::Copy(place) | Operand::Move(place) => place.ty(body, self.ctxt),
            Operand::Const(constant) => constant.ty,
        };
        self.put_operand_type(draft, ty);
    }

    fn rvalue(&mut self, draft: &mut Draft, body: &Body, value: &Rvalue) {
        match value {
            Rvalue::Use(operand) => self.operand(draft, body, operand),
            Rvalue::Ref(_, place) => {
                draft.put("ref");
                self.place(draft, body, place);
            }
            Rvalue::AddrOf(_, place) => {
                draft.put("addr");
                self.place(draft, body, place);
            }
            Rvalue::BinOp(op, left, right) => {
                self.binary(draft, body, "op", *op, left, right);
            }
            Rvalue::CheckedBinOp(op, left, right) => {
                self.binary(draft, body, "checked", *op, left, right);
            }
            Rvalue::UnOp(op, operand) => {
                draft.put(op.name());
                self.operand(draft, body, operand);
                self.put_type_of(draft, body, operand);
            }
            Rvalue::Cast(kind, operand, to) => {
                draft.put(kind.name());
                self.operand(draft, body, operand);
                self.put_type_of(draft, body, operand);
                self.put_operand_type(draft, *to);
                // The vtable, or the slot of one, is that of the types.
                if *kind == CastKind::Unsize && self.wide(*to) == "vtable" {
                    if let Operand::Copy(place) | Operand::Move(place) = operand {
                        draft.put(type_key(self.ctxt, place.ty(body, self.ctxt)));
                    }
                    draft.put(type_key(self.ctxt, *to));
                }
            }
            Rvalue::Aggregate(kind, operands) => {
                match kind {
                    AggKind::Tuple => draft.put("tuple"),
                    AggKind::Array => draft.put("array"),
                    AggKind::Adt(def, variant, _) => {
                        draft.put(format_args!("adt {def:?} {variant}"));
                    }
                    AggKind::Closure(def, _) => draft.put(format_args!("closure {def:?}")),
                }
                for operand in operands {
                    self.operand(draft, body, operand);
                }
            }
            Rvalue::Repeat(operand, len) => {
                draft.put(format_args!("{:?} of", self.ctxt.tcx().const_value(*len)));
                self.operand(draft, body, operand);
            }
            Rvalue::Len(place) => {
                draft.put("len");
                self.place(draft, body, place);
            }
            Rvalue::Discriminant(place) => {
                draft.put("variant");
                self.place(draft, body, place);
            }
        }
    }

    fn binary(
        &mut self,
        draft: &mut Draft,
        body: &Body,
        kind: &str,
        op: BinOp,
        left: &Operand,
        right: &Operand,
    ) {
        draft.put(kind);
        draft.put(op.name());
        for operand in [left, right] {
            self.operand(draft, body, operand);
            self.put_type_of(draft, body, operand);
        }
    }

    /// A place: each step with the layout of what it leads to.
    fn place(&mut self, draft: &mut Draft, body: &Body, place: &Place) {
        draft.put(format_args!("_{}", place.local.0));
        let mut at = Place::new(place.local);
        for step in &place.proj {
            at.proj.push(*step);
            match step {
                Proj::Deref => draft.put("*"),
                Proj::Field(index) => draft.put(format_args!(".{index}")),
                Proj::Index(local) => draft.put(format_args!("[_{}]", local.0)),
                Proj::ConstIndex(index) => draft.put(format_args!("[{index}]")),
                Proj::Downcast(variant) => draft.put(format_args!("as {variant}")),
            }
            // The type of a variant is that of its enum.
            draft.put(self.shape(at.ty(body, self.ctxt)));
        }
    }

    fn operand(&mut self, draft: &mut Draft, body: &Body, operand: &Operand) {
        match operand {
            // Both read the place.
            Operand::Copy(place) | Operand::Move(place) => self.place(draft, body, place),
            Operand::Const(constant) => self.constant(draft, constant),
        }
    }

    fn constant(&mut self, draft: &mut Draft, constant: &Const) {
        draft.put(self.shape(constant.ty));
        match &constant.kind {
            ConstKind::Str(text) => {
                draft.put("str");
                draft.put_bytes(text.as_str().as_bytes());
            }
            ConstKind::Bytes(bytes) => {
                draft.put("bytes");
                draft.put_bytes(bytes);
            }
            // As a value: its address, which is its own.
            ConstKind::FnItem(def, substs) => {
                self.take_address(*def, substs);
                draft.put("address");
                self.exact_fn(draft, *def, substs);
            }
            ConstKind::ConstData(def, substs) | ConstKind::AssocConst(def, substs) => {
                draft.put("data");
                self.exact_fn(draft, *def, substs);
            }
            ConstKind::Param(ty) => draft.put(type_key(self.ctxt, *ty)),
            other @ (ConstKind::Int(_)
            | ConstKind::Float(_)
            | ConstKind::Bool(_)
            | ConstKind::Char(_)
            | ConstKind::Unit
            | ConstKind::ZeroSized
            | ConstKind::VtableMethod(..)
            | ConstKind::Static(_)
            | ConstKind::Promoted(_)) => draft.put(format_args!("{other:?}")),
        }
    }
}
