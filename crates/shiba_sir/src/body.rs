//! The SIR definitions: a control-flow graph over locals, places and rvalues.

use shiba_ast::{Mutability, Symbol};
use shiba_hir::DefId;
use shiba_span::Span;
use shiba_typeck::GlobalCtxt;
use shiba_types::{Substs, Ty, TyKind};

use crate::display::DisplayBody;

/// An index into [`Body::locals`]. Local 0 is the return slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Local(pub u32);

impl Local {
    /// The return slot, which every body starts with.
    pub const RETURN: Local = Local(0);

    /// The index into [`Body::locals`].
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// An index into [`Body::blocks`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct BlockId(pub u32);

impl BlockId {
    /// The entry block, which every body starts with.
    pub const START: BlockId = BlockId(0);

    /// The index into [`Body::blocks`].
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// One function or closure body: a CFG over locals.
#[derive(Debug, Clone)]
pub struct Body {
    pub locals: Vec<LocalDecl>,
    pub blocks: Vec<BasicBlock>,
    /// How many locals after the return slot are parameters.
    pub arg_count: usize,
    pub span: Span,
    /// The shared references a match guard sees a binding through,
    /// named as the binding.
    pub guard_views: Box<[Local]>,
    /// The shared references a match guard holds to the places its
    /// arm tests: shallow, as Rust's fake borrows (a write below them is fine).
    pub fake_borrows: Box<[Local]>,
    /// `let` bindings with a written type.
    pub annotated: Vec<Local>,
    /// What a panic drops while unwinding through this frame, in order.
    pub unwind: Vec<UnwindDrop>,
    /// The temporaries promoted to `'static`, in lowering order.
    pub promoted: Vec<Promoted>,
    /// Boxed: rarely any, and `Body` is moved often.
    pub written: Option<Box<Written>>,
    /// The locals in the order their scopes end, where a panic drops them too.
    /// One that no scope holds lives as long as the body, and is not here.
    pub deaths: Box<[Local]>,
}

/// The types of a body as its source writes them, for the lifetimes in them.
#[derive(Debug, Clone, Default)]
pub struct Written {
    /// A fn item named through types that write lifetimes, as typeck's
    /// `user_fns` has it, at the statement that reads it (or, at the block's
    /// statement count, the call that does).
    pub fns: Vec<(BlockId, usize, Ty)>,
    /// A closure's parameters, as typeck's `closure_binds` has them.
    pub binds: Vec<(Local, Ty)>,
}

/// A temporary promoted to `'static`: the value it holds, emitted as a
/// read-only data object rather than built in the frame.
#[derive(Debug, Clone)]
pub struct Promoted {
    pub ty: Ty,
    pub value: shiba_typeck::ConstValue,
    /// The constant of an impl this is a copy of, and what it is read at: the region check
    /// ties the lifetimes in `ty` by it.
    pub read: Option<(DefId, Substs)>,
    /// Locals only for the region check, in a block that never runs and that drop elaboration
    /// leaves out. The first has the same value, and its type ties the lifetimes in `ty`.
    pub like: std::ops::Range<u32>,
}

/// One place a panic drops: when `flag` is set and `unless` is not.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnwindDrop {
    pub place: Place,
    pub flag: Local,
    pub unless: Option<Local>,
    /// Free the box at `place` without dropping its content.
    pub free: bool,
    /// Live only while this flag is set too: what is left of a value
    /// an assignment is dropping. Such entries, and fills, come first.
    pub during: Option<Local>,
    /// No drop: the assignment whose old value's drop panicked.
    pub fill: Option<Fill>,
}

/// Move `from` into the entry's place, then write `sets`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Fill {
    pub from: Local,
    pub sets: Vec<(Local, bool)>,
}

impl UnwindDrop {
    /// The type whose glue the entry runs: `Box<()>` for a free, which
    /// deallocates alone.
    #[must_use]
    pub fn ty(&self, body: &Body, ctxt: &GlobalCtxt<'_>) -> Ty {
        let ty = self.place.ty(body, ctxt);
        let tcx = ctxt.tcx();
        match tcx.kind(ty) {
            TyKind::Adt(def, _) if self.free => {
                let unit = shiba_types::GenericArg::Ty(tcx.unit());
                tcx.intern(TyKind::Adt(def, Substs::new(vec![unit])))
            }
            _ => ty,
        }
    }
}

impl Body {
    /// The body as mono and codegen read it, once borrowck is done:
    /// without the statements both backends lower to nothing (storage
    /// markers, mentions, ascriptions, `Nop`) and borrowck's own tables, each
    /// `Vec` cut to its length. A kept body lives until codegen ends.
    pub fn compact(&mut self) {
        for block in &mut self.blocks {
            if block
                .stmts
                .iter()
                .any(|stmt| !matches!(stmt, Stmt::Assign(..)))
            {
                let mut spans = std::mem::take(&mut block.spans).into_iter();
                let mut kept = Vec::new();
                block.stmts.retain(|stmt| {
                    let span = spans.next();
                    let keep = matches!(stmt, Stmt::Assign(..));
                    if keep {
                        kept.extend(span);
                    }
                    keep
                });
                block.spans = kept;
            }
            block.stmts.shrink_to_fit();
            block.spans.shrink_to_fit();
        }
        self.blocks.shrink_to_fit();
        self.locals.shrink_to_fit();
        self.unwind.shrink_to_fit();
        self.guard_views = Box::default();
        self.fake_borrows = Box::default();
        self.annotated = Vec::new();
        self.written = None;
        self.deaths = Box::default();
    }

    #[must_use]
    pub fn local(&self, local: Local) -> &LocalDecl {
        &self.locals[local.index()]
    }

    pub fn local_mut(&mut self, local: Local) -> &mut LocalDecl {
        &mut self.locals[local.index()]
    }

    #[must_use]
    pub fn block(&self, block: BlockId) -> &BasicBlock {
        &self.blocks[block.index()]
    }

    pub fn block_mut(&mut self, block: BlockId) -> &mut BasicBlock {
        &mut self.blocks[block.index()]
    }

    /// The source span of statement `stmt` of `block`, where
    /// `stmt == block.stmts.len()` names the terminator.
    #[must_use]
    pub fn span_at(&self, block: BlockId, stmt: usize) -> Span {
        let block = self.block(block);
        let span = match block.spans.get(stmt) {
            Some(&span) => span,
            None => block.term_span,
        };
        if span.is_dummy() {
            self.span
        } else {
            span
        }
    }

    /// The blocks `block` may continue to, in the order its terminator lists
    /// them.
    #[must_use]
    pub fn successors(&self, block: BlockId) -> impl DoubleEndedIterator<Item = BlockId> + '_ {
        self.block(block).term.successors()
    }

    /// The predecessors of each block, indexed like [`Body::blocks`], in
    /// ascending block order and without repeats.
    #[must_use]
    pub fn predecessors(&self) -> Vec<Vec<BlockId>> {
        let mut predecessors = vec![Vec::new(); self.blocks.len()];
        for (index, block) in self.blocks.iter().enumerate() {
            for succ in block.term.successors() {
                let list = &mut predecessors[succ.index()];
                let from = BlockId(index as u32);
                if list.last() != Some(&from) {
                    list.push(from);
                }
            }
        }
        predecessors
    }

    /// The blocks reachable from the entry, each before the blocks it
    /// dominates. A block no terminator reaches is not in the result.
    #[must_use]
    pub fn reverse_postorder(&self) -> Vec<BlockId> {
        self.reverse_postorder_cut(|_| false)
    }

    /// [`Body::reverse_postorder`], not following the successors of a block
    /// for which `cut` holds (one ending in a call that never returns).
    pub fn reverse_postorder_cut(&self, cut: impl Fn(BlockId) -> bool) -> Vec<BlockId> {
        if self.blocks.is_empty() {
            return Vec::new();
        }
        let mut visited = vec![false; self.blocks.len()];
        let mut order = Vec::with_capacity(self.blocks.len());
        // The last successor first, so a fall-through edge tends to come out before the jump
        // it shadows.
        let rest = |block| {
            (!cut(block))
                .then(|| self.successors(block).rev())
                .into_iter()
                .flatten()
        };
        let mut stack = vec![(BlockId::START, rest(BlockId::START))];
        visited[BlockId::START.index()] = true;
        while let Some((block, next)) = stack.last_mut() {
            if let Some(succ) = next.next() {
                if !visited[succ.index()] {
                    visited[succ.index()] = true;
                    stack.push((succ, rest(succ)));
                }
            } else {
                order.push(*block);
                stack.pop();
            }
        }
        order.reverse();
        order
    }

    /// Print `self` with local types and variant names read from `ctxt`.
    pub fn display<'a, 'pkg>(&'a self, ctxt: &'a GlobalCtxt<'pkg>) -> DisplayBody<'a, 'pkg> {
        DisplayBody::with_ctxt(self, ctxt)
    }
}

/// One local: its type, whether it may be assigned, and what it is called.
#[derive(Debug, Clone)]
pub struct LocalDecl {
    pub ty: Ty,
    pub mutable: bool,
    pub name: Option<Symbol>,
    pub span: Span,
}

/// A basic block: statements followed by exactly one terminator.
#[derive(Debug, Clone)]
pub struct BasicBlock {
    pub stmts: Vec<Stmt>,
    /// The source span of each statement, so a later pass can point at it.
    pub spans: Vec<Span>,
    pub term: Terminator,
    /// The source span of the terminator.
    pub term_span: Span,
    /// The terminator is an `[]` operator call, which takes `&mut`
    /// before evaluating its argument, as Rust's `AllowTwoPhase::No`. A
    /// `index`/`index_mut` call the user wrote is two-phase, as in Rust.
    pub index_call: bool,
}

impl BasicBlock {
    /// An empty block with no terminator yet.
    #[must_use]
    pub fn new() -> BasicBlock {
        BasicBlock {
            stmts: Vec::new(),
            spans: Vec::new(),
            term: Terminator::Unreachable,
            term_span: Span::dummy(),
            index_call: false,
        }
    }

    /// Append a statement with the source span it was lowered from.
    pub fn push(&mut self, stmt: Stmt, span: Span) {
        self.stmts.push(stmt);
        self.spans.push(span);
    }
}

impl Default for BasicBlock {
    fn default() -> BasicBlock {
        BasicBlock::new()
    }
}

/// One statement of a block.
#[derive(Debug, Clone)]
pub enum Stmt {
    Assign(Place, Rvalue),
    StorageLive(Local),
    StorageDead(Local),
    /// `let _ = place` / `match place { _ => }` — the place's local is
    /// live here, so the loans its value holds stay live, but nothing is read,
    /// moved or borrowed (rustc's `PlaceMention`/`FakeRead`).
    Mention(Place),
    /// A closure's creation reads what its body only mentions: the
    /// place must be initialised and stays live, but nothing is borrowed.
    FakeRead(Place),
    /// The place is checked against the annotated local's written
    /// type; nothing is read, moved or copied.
    Ascribe(Local, Place),
    Nop,
}

/// Where a value lives: a local, plus projections into it.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Place {
    pub local: Local,
    pub proj: Vec<Proj>,
}

impl Place {
    /// The whole of `local`.
    #[must_use]
    pub fn new(local: Local) -> Place {
        Place {
            local,
            proj: Vec::new(),
        }
    }

    /// This place with one more projection.
    #[must_use]
    pub fn project(&self, proj: Proj) -> Place {
        let mut place = self.clone();
        place.proj.push(proj);
        place
    }

    /// The field at `index` of an ADT, tuple or `Box`.
    #[must_use]
    pub fn field(&self, index: u32) -> Place {
        self.project(Proj::Field(index))
    }

    /// What this place points at.
    #[must_use]
    pub fn deref(&self) -> Place {
        self.project(Proj::Deref)
    }

    /// The element at the local holding an index.
    #[must_use]
    pub fn index(&self, local: Local) -> Place {
        self.project(Proj::Index(local))
    }

    /// The element at a constant index.
    #[must_use]
    pub fn const_index(&self, index: u64) -> Place {
        self.project(Proj::ConstIndex(index))
    }

    /// The fields of variant `variant`, for an enum.
    #[must_use]
    pub fn downcast(&self, variant: u32) -> Place {
        self.project(Proj::Downcast(variant))
    }

    /// The type of the value this place names.
    pub fn ty(&self, body: &Body, ctxt: &GlobalCtxt<'_>) -> Ty {
        let tcx = ctxt.tcx();
        let mut ty = body.local(self.local).ty;
        let mut variant: Option<u32> = None;
        for proj in &self.proj {
            ty = match *proj {
                Proj::Deref => match tcx.kind(ty) {
                    TyKind::Ref(_, _, inner) | TyKind::Ptr(_, inner) => inner,
                    // A `Box` is its pointer, at offset 0.
                    TyKind::Adt(adt, substs) if tcx.def_name(adt).as_str() == "Box" => {
                        match substs.ty(0) {
                            Some(inner) => inner,
                            None => return tcx.error(),
                        }
                    }
                    _ => return tcx.error(),
                },
                Proj::Field(index) => match tcx.kind(ty) {
                    TyKind::Tuple(items) => match items.get(index as usize) {
                        Some(&item) => item,
                        None => return tcx.error(),
                    },
                    TyKind::Adt(adt, substs) => {
                        let Some(def) = ctxt.adt_def(adt) else {
                            return tcx.error();
                        };
                        let chosen = match variant.take() {
                            Some(index) => def.variants.get(index as usize),
                            None => def.variants.first(),
                        };
                        let Some(field) = chosen.and_then(|data| data.fields.get(index as usize))
                        else {
                            return tcx.error();
                        };
                        ctxt.field_ty(field, &substs)
                    }
                    _ => return tcx.error(),
                },
                Proj::Index(_) | Proj::ConstIndex(_) => {
                    let base = match tcx.kind(ty) {
                        TyKind::Ref(_, _, inner) => inner,
                        _ => ty,
                    };
                    match tcx.kind(base) {
                        TyKind::Array(inner, _) | TyKind::Slice(inner) => inner,
                        _ => return tcx.error(),
                    }
                }
                Proj::Downcast(index) => {
                    variant = Some(index);
                    ty
                }
            };
        }
        ty
    }
}

impl From<Local> for Place {
    /// The whole of `local`.
    fn from(local: Local) -> Place {
        Place::new(local)
    }
}

/// One step from a place into the value it names.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Proj {
    Deref,
    Field(u32),
    /// An index read from a local, as an array or slice element.
    Index(Local),
    /// An index known while lowering.
    ConstIndex(u64),
    /// The payload of an enum's variant.
    Downcast(u32),
}

/// The right-hand side of an assignment.
#[derive(Debug, Clone)]
pub enum Rvalue {
    Use(Operand),
    /// A reference that may not outlive the value, which borrowck tracks.
    Ref(Mutability, Place),
    /// A raw pointer, whose lifetime nothing tracks.
    AddrOf(Mutability, Place),
    BinOp(BinOp, Operand, Operand),
    /// A `+`, `-` or `*` that overflows into the second half of its result.
    CheckedBinOp(BinOp, Operand, Operand),
    UnOp(UnOp, Operand),
    Cast(CastKind, Operand, Ty),
    Aggregate(AggKind, Vec<Operand>),
    /// An array of `count` copies of a `Copy` operand.
    /// The element and the length, a const argument (concrete after mono).
    Repeat(Operand, Ty),
    /// The length of an array, slice or `str`.
    Len(Place),
    /// The tag of an enum, or the variant index of an ADT.
    Discriminant(Place),
}

/// A value read from somewhere.
#[derive(Debug, Clone)]
pub enum Operand {
    /// A `Copy` read, which leaves the place initialized.
    Copy(Place),
    /// A move, which leaves the place uninitialized.
    Move(Place),
    Const(Const),
}

/// A constant value.
#[derive(Debug, Clone)]
pub struct Const {
    pub ty: Ty,
    pub kind: ConstKind,
    /// For a [`ConstKind::FnItem`], which type arguments the caller
    /// wrote. `None`: none (an inferred instantiation). The region check keeps
    /// a written region as written and renumbers only inferred ones, so
    /// `idt::<&'static str>` pins `'static` while `pick("lit", s, false)` — the
    /// same interned type — stays free.
    pub written: Option<std::sync::Arc<[bool]>>,
}

impl Const {
    /// An integer constant of type `ty`.
    #[must_use]
    pub fn int(ty: Ty, value: u128) -> Const {
        Const {
            ty,
            kind: ConstKind::Int(value),
            written: None,
        }
    }

    /// A boolean constant.
    #[must_use]
    pub fn bool(ty: Ty, value: bool) -> Const {
        Const {
            ty,
            kind: ConstKind::Bool(value),
            written: None,
        }
    }

    /// The `usize` value of the const argument `len`: its number, or the
    /// const parameter mono replaces.
    #[must_use]
    pub fn len(tcx: &shiba_types::TyCtxt, usize: Ty, len: Ty) -> Const {
        let kind = match tcx.const_value(len) {
            Some(value) => ConstKind::Int(u128::from(value)),
            None => ConstKind::Param(len),
        };
        Const {
            ty: usize,
            kind,
            written: None,
        }
    }

    /// The unit constant.
    #[must_use]
    pub fn unit(ty: Ty) -> Const {
        Const {
            ty,
            kind: ConstKind::Unit,
            written: None,
        }
    }
}

/// What a [`Const`] holds.
#[derive(Debug, Clone)]
pub enum ConstKind {
    Int(u128),
    /// The bits of an `f64`; an `f32` constant stores its value as an `f64`.
    Float(u64),
    Bool(bool),
    Char(char),
    Str(Symbol),
    /// A byte string's bytes, which need not be text (`include_bytes`).
    Bytes(std::sync::Arc<[u8]>),
    Unit,
    /// The address of a function, which codegen turns into a pointer.
    FnItem(DefId, Substs),
    /// A method read out of a `dyn` vtable: the trait and the slot it lives in.
    VtableMethod(DefId, u32),
    /// A value with no bytes, such as a unit struct.
    ZeroSized,
    /// The address of a `static`, typed `*mut T`.
    Static(DefId),
    /// The address of a `const` array's one read-only copy, typed `*const T`.
    /// With what the impl or trait it is in is read at, if typeck recorded that: the region
    /// check relates its lifetimes, and nothing after it asks.
    ConstData(DefId, Substs),
    /// The address of a promoted temporary's read-only object, by its index in
    /// [`Body::promoted`], typed `*const T`.
    Promoted(u32),
    /// A const parameter's value, by the const argument that stands for it;
    /// mono makes it an `Int`.
    Param(Ty),
    /// A trait's associated const read through a type parameter or `Self`, at
    /// the trait's arguments then `Self`; mono makes it the impl's value.
    AssocConst(DefId, Substs),
}

/// One kind of numeric or pointer cast.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CastKind {
    IntToInt,
    IntToFloat,
    FloatToInt,
    FloatToFloat,
    PtrToPtr,
    PtrToInt,
    IntToPtr,
    FnToPtr,
    /// An array reference to a slice reference, or a concrete reference to a
    /// `dyn` one.
    Unsize,
}

impl CastKind {
    /// The name the printer and diagnostics use.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            CastKind::IntToInt => "IntToInt",
            CastKind::IntToFloat => "IntToFloat",
            CastKind::FloatToInt => "FloatToInt",
            CastKind::FloatToFloat => "FloatToFloat",
            CastKind::PtrToPtr => "PtrToPtr",
            CastKind::PtrToInt => "PtrToInt",
            CastKind::IntToPtr => "IntToPtr",
            CastKind::FnToPtr => "FnToPtr",
            CastKind::Unsize => "Unsize",
        }
    }
}

/// What an [`Rvalue::Aggregate`] builds.
#[derive(Debug, Clone)]
pub enum AggKind {
    Tuple,
    Array,
    Adt(DefId, u32, Substs),
    Closure(DefId, Substs),
}

/// A binary operation. Comparisons yield a `bool`; the rest yield the operand
/// type. `Offset` moves a raw pointer by a count of elements. `Shl`/`Shr`
/// convert their right operand to the left's type and mask it by the width.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BinOp {
    Add,
    Sub,
    Mul,
    Div,
    Rem,
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
    BitAnd,
    BitOr,
    BitXor,
    Shl,
    Shr,
    Offset,
}

impl BinOp {
    /// The name the printer uses.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            BinOp::Add => "Add",
            BinOp::Sub => "Sub",
            BinOp::Mul => "Mul",
            BinOp::Div => "Div",
            BinOp::Rem => "Rem",
            BinOp::Eq => "Eq",
            BinOp::Ne => "Ne",
            BinOp::Lt => "Lt",
            BinOp::Le => "Le",
            BinOp::Gt => "Gt",
            BinOp::Ge => "Ge",
            BinOp::BitAnd => "BitAnd",
            BinOp::BitOr => "BitOr",
            BinOp::BitXor => "BitXor",
            BinOp::Shl => "Shl",
            BinOp::Shr => "Shr",
            BinOp::Offset => "Offset",
        }
    }

    /// Whether the operation shifts, which makes its right operand a count.
    #[must_use]
    pub fn is_shift(self) -> bool {
        matches!(self, BinOp::Shl | BinOp::Shr)
    }

    /// Whether the operation yields a `bool` instead of its operand type.
    #[must_use]
    pub fn is_comparison(self) -> bool {
        matches!(
            self,
            BinOp::Eq | BinOp::Ne | BinOp::Lt | BinOp::Le | BinOp::Gt | BinOp::Ge
        )
    }

    /// Whether an overflow of the operation is a panic.
    #[must_use]
    pub fn is_checkable(self) -> bool {
        matches!(self, BinOp::Add | BinOp::Sub | BinOp::Mul)
    }
}

/// A unary operation.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UnOp {
    Neg,
    Not,
}

impl UnOp {
    /// The name the printer uses.
    #[must_use]
    pub fn name(self) -> &'static str {
        match self {
            UnOp::Neg => "Neg",
            UnOp::Not => "Not",
        }
    }
}

/// How a block ends.
#[derive(Debug, Clone)]
pub enum Terminator {
    Goto(BlockId),
    /// Compare against each value, in order, then take the last block.
    SwitchInt(Operand, Vec<(u128, BlockId)>, BlockId),
    Return,
    Unreachable,
    Call {
        func: Operand,
        args: Vec<Operand>,
        dest: Place,
        next: BlockId,
    },
    Drop {
        place: Place,
        /// What the unwind table knows about this drop.
        guard: DropGuard,
        next: BlockId,
    },
    /// Panic with `code` unless `cond` is `expected`.
    Assert {
        cond: Operand,
        expected: bool,
        code: &'static str,
        /// The index and the length, for an out-of-bounds report.
        index: Option<(Operand, Operand)>,
        next: BlockId,
    },
}

/// What the unwind table knows about a [`Terminator::Drop`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DropGuard {
    /// Drop elaboration planned this drop, and the place is live only while
    /// the flag local says so.
    Flag(Local),
    /// Drop elaboration planned this drop and the place is always live when
    /// it runs, so no flag guards it.
    Always,
    /// The drop was added after elaboration — monomorphization drops a closure
    /// whose callee kept its environment — so the unwind table does not name
    /// it; a leak on unwind is the worst that can come of that.
    Unplanned,
}

impl Terminator {
    /// The blocks this terminator may continue to.
    #[must_use]
    pub fn successors(&self) -> impl DoubleEndedIterator<Item = BlockId> + '_ {
        let (targets, last) = match self {
            Terminator::SwitchInt(_, targets, otherwise) => (&targets[..], Some(*otherwise)),
            Terminator::Return | Terminator::Unreachable => (&[][..], None),
            Terminator::Goto(next)
            | Terminator::Call { next, .. }
            | Terminator::Drop { next, .. }
            | Terminator::Assert { next, .. } => (&[][..], Some(*next)),
        };
        targets.iter().map(|(_, block)| *block).chain(last)
    }
}
