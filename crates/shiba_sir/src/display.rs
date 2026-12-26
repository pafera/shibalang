//! The MIR-like textual form SIR snapshots are written in.

use std::fmt;

use shiba_ast::Mutability;
use shiba_hir::{DefId, VariantKind};
use shiba_typeck::{AdtKind, GlobalCtxt};
use shiba_types::{FloatTy, Ty, TyCtxt, TyKind};

use crate::body::{
    AggKind, Body, Const, ConstKind, Operand, Place, Proj, Rvalue, Stmt, Terminator,
};

/// A [`Body`] printed as MIR-like text, with the types of its locals.
pub struct DisplayBody<'a, 'pkg> {
    body: &'a Body,
    ctxt: Option<&'a GlobalCtxt<'pkg>>,
}

impl<'a, 'pkg> DisplayBody<'a, 'pkg> {
    pub(crate) fn with_ctxt(body: &'a Body, ctxt: &'a GlobalCtxt<'pkg>) -> DisplayBody<'a, 'pkg> {
        DisplayBody {
            body,
            ctxt: Some(ctxt),
        }
    }

    pub(crate) fn bare(body: &'a Body) -> DisplayBody<'a, 'pkg> {
        DisplayBody { body, ctxt: None }
    }
}

impl fmt::Display for Body {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        DisplayBody::bare(self).fmt(f)
    }
}

impl fmt::Display for DisplayBody<'_, '_> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        writeln!(f, "body {{")?;
        for (index, local) in self.body.locals.iter().enumerate() {
            write!(f, "    let ")?;
            if local.mutable {
                write!(f, "mut ")?;
            }
            write!(f, "_{index}: {}", self.ty(local.ty))?;
            match local.name {
                Some(name) => writeln!(f, "; // {}", name.as_str())?,
                None => writeln!(f, ";")?,
            }
        }
        for (index, block) in self.body.blocks.iter().enumerate() {
            writeln!(f)?;
            writeln!(f, "    bb{index}: {{")?;
            for stmt in &block.stmts {
                writeln!(f, "        {};", self.stmt(stmt))?;
            }
            writeln!(f, "        {};", self.term(&block.term))?;
            writeln!(f, "    }}")?;
        }
        write!(f, "}}")
    }
}

impl DisplayBody<'_, '_> {
    fn tcx(&self) -> Option<&TyCtxt<'_>> {
        self.ctxt.map(shiba_typeck::GlobalCtxt::tcx)
    }

    fn ty(&self, ty: Ty) -> String {
        match self.tcx() {
            Some(tcx) => ty.display(tcx).to_string(),
            None => "{ty}".to_string(),
        }
    }

    fn place(&self, place: &Place) -> String {
        let mut text = format!("_{}", place.local.0);
        for proj in &place.proj {
            text = match proj {
                Proj::Deref => format!("(*{text})"),
                Proj::Field(index) => format!("{text}.{index}"),
                Proj::Index(local) => format!("{text}[_{}]", local.0),
                Proj::ConstIndex(index) => format!("{text}[{index}]"),
                Proj::Downcast(variant) => format!("({text} as {variant})"),
            };
        }
        text
    }

    fn operand(&self, operand: &Operand) -> String {
        match operand {
            Operand::Copy(place) => format!("copy {}", self.place(place)),
            Operand::Move(place) => format!("move {}", self.place(place)),
            Operand::Const(value) => format!("const {}", self.constant(value)),
        }
    }

    fn operands(&self, operands: &[Operand]) -> String {
        operands
            .iter()
            .map(|operand| self.operand(operand))
            .collect::<Vec<_>>()
            .join(", ")
    }

    fn constant(&self, constant: &Const) -> String {
        match &constant.kind {
            ConstKind::Int(int) => {
                let integral = match self.tcx() {
                    Some(tcx) => {
                        matches!(tcx.kind_ref(constant.ty), TyKind::Int(_) | TyKind::Uint(_))
                    }
                    None => false,
                };
                if integral {
                    format!("{int}{}", self.ty(constant.ty))
                } else {
                    int.to_string()
                }
            }
            ConstKind::Float(bits) => {
                let value = f64::from_bits(*bits);
                let text = match self.tcx().map(|tcx| tcx.kind(constant.ty)) {
                    Some(TyKind::Float(FloatTy::F32)) => format!("{}", value as f32),
                    _ => format!("{value}"),
                };
                match self.ctxt {
                    Some(_) => format!("{text}{}", self.ty(constant.ty)),
                    None => text,
                }
            }
            ConstKind::Bool(flag) => format!("{flag}"),
            ConstKind::Char(ch) => format!("{ch:?}"),
            ConstKind::Str(symbol) => format!("{:?}", symbol.as_str()),
            ConstKind::Bytes(bytes) => format!("b{:?}", String::from_utf8_lossy(bytes)),
            ConstKind::Unit => "()".to_string(),
            ConstKind::FnItem(id, _) => match self.ctxt {
                Some(ctxt) => format!("fn {}", ctxt.pkg().def(*id).name.as_str()),
                None => format!("fn #{}", id.index),
            },
            ConstKind::VtableMethod(trait_, index) => match self.ctxt {
                Some(ctxt) => format!("vtable {}#{index}", ctxt.pkg().def(*trait_).name.as_str()),
                None => format!("vtable #{}#{index}", trait_.index),
            },
            ConstKind::ZeroSized => "zeroed".to_string(),
            ConstKind::Param(param) => format!("const {}", self.ty(*param)),
            ConstKind::Static(id) => match self.ctxt {
                Some(ctxt) => format!("&raw {}", ctxt.pkg().def(*id).name),
                None => format!("&raw {id:?}"),
            },
            ConstKind::AssocConst(id, _) => match self.ctxt {
                Some(ctxt) => format!("const Self::{}", ctxt.pkg().def(*id).name),
                None => format!("const {id:?}"),
            },
            ConstKind::ConstData(id, _) => match self.ctxt {
                Some(ctxt) => format!("&raw const {}", ctxt.pkg().def(*id).name),
                None => format!("&raw const {id:?}"),
            },
            ConstKind::Promoted(index) => format!("&raw const promoted{index}"),
        }
    }

    fn rvalue(&self, rvalue: &Rvalue) -> String {
        match rvalue {
            Rvalue::Use(operand) => self.operand(operand),
            Rvalue::Ref(mutability, place) => {
                format!("{}{}", ref_prefix(*mutability, "&"), self.place(place))
            }
            Rvalue::AddrOf(mutability, place) => {
                let head = if mutability.is_mut() {
                    "&raw mut "
                } else {
                    "&raw const "
                };
                format!("{head}{}", self.place(place))
            }
            Rvalue::BinOp(op, left, right) => format!(
                "{}({}, {})",
                op.name(),
                self.operand(left),
                self.operand(right)
            ),
            Rvalue::CheckedBinOp(op, left, right) => format!(
                "Checked{}({}, {})",
                op.name(),
                self.operand(left),
                self.operand(right)
            ),
            Rvalue::UnOp(op, operand) => format!("{}({})", op.name(), self.operand(operand)),
            Rvalue::Cast(kind, operand, ty) => format!(
                "{} as {} ({})",
                self.operand(operand),
                self.ty(*ty),
                kind.name()
            ),
            Rvalue::Aggregate(kind, operands) => match kind {
                AggKind::Tuple => format!("({})", self.operands(operands)),
                AggKind::Array => format!("[{}]", self.operands(operands)),
                AggKind::Adt(adt, variant, _) => self.adt(*adt, *variant, operands),
                AggKind::Closure(id, _) => {
                    format!("{{closure #{}}}({})", id.index, self.operands(operands))
                }
            },
            Rvalue::Repeat(operand, count) => {
                format!("[{}; {}]", self.operand(operand), self.ty(*count))
            }
            Rvalue::Len(place) => format!("Len({})", self.place(place)),
            Rvalue::Discriminant(place) => format!("discriminant({})", self.place(place)),
        }
    }

    fn adt(&self, adt: DefId, variant: u32, operands: &[Operand]) -> String {
        let rendered = self.operands(operands);
        let fallback = || format!("Adt(#{}, {variant})({rendered})", adt.index);
        let Some(ctxt) = self.ctxt else {
            return fallback();
        };
        let Some(def) = ctxt.adt_def(adt) else {
            return fallback();
        };
        let Some(data) = def.variants.get(variant as usize) else {
            return fallback();
        };
        let name = ctxt.pkg().def(adt).name;
        let head = match def.kind {
            AdtKind::Struct(_) => name.as_str().to_string(),
            AdtKind::Enum => format!("{}::{}", name.as_str(), data.name.as_str()),
        };
        match data.kind {
            VariantKind::Unit => head,
            VariantKind::Tuple => format!("{head}({rendered})"),
            VariantKind::Struct => {
                let fields: Vec<String> = operands
                    .iter()
                    .enumerate()
                    .map(|(index, operand)| {
                        let field = match data.fields.get(index) {
                            Some(field) => field.name.as_str().to_string(),
                            None => index.to_string(),
                        };
                        format!("{field}: {}", self.operand(operand))
                    })
                    .collect();
                format!("{head} {{ {} }}", fields.join(", "))
            }
        }
    }

    fn stmt(&self, stmt: &Stmt) -> String {
        match stmt {
            Stmt::Assign(place, rvalue) => {
                format!("{} = {}", self.place(place), self.rvalue(rvalue))
            }
            Stmt::StorageLive(local) => format!("StorageLive(_{})", local.0),
            Stmt::StorageDead(local) => format!("StorageDead(_{})", local.0),
            Stmt::Mention(place) => format!("mention {}", self.place(place)),
            Stmt::FakeRead(place) => format!("fake_read {}", self.place(place)),
            Stmt::Ascribe(local, place) => format!("ascribe _{} := {}", local.0, self.place(place)),
            Stmt::Nop => "nop".to_string(),
        }
    }

    fn term(&self, term: &Terminator) -> String {
        match term {
            Terminator::Goto(next) => format!("goto -> bb{}", next.0),
            Terminator::SwitchInt(operand, targets, otherwise) => {
                let mut arms: Vec<String> = targets
                    .iter()
                    .map(|(value, block)| format!("{value}: bb{}", block.0))
                    .collect();
                arms.push(format!("otherwise: bb{}", otherwise.0));
                format!(
                    "switchInt({}) -> [{}]",
                    self.operand(operand),
                    arms.join(", ")
                )
            }
            Terminator::Return => "return".to_string(),
            Terminator::Unreachable => "unreachable".to_string(),
            Terminator::Call {
                func,
                args,
                dest,
                next,
            } => format!(
                "{} = call {}({}) -> bb{}",
                self.place(dest),
                self.operand(func),
                self.operands(args),
                next.0
            ),
            Terminator::Drop { place, next, .. } => {
                format!("drop({}) -> bb{}", self.place(place), next.0)
            }
            Terminator::Assert {
                cond,
                expected,
                code,
                next,
                ..
            } => {
                let negate = if *expected { "" } else { "!" };
                format!(
                    "assert({negate}{}, {code:?}) -> bb{}",
                    self.operand(cond),
                    next.0
                )
            }
        }
    }
}

fn ref_prefix(mutability: Mutability, head: &str) -> String {
    if mutability.is_mut() {
        format!("{head}mut ")
    } else {
        head.to_string()
    }
}
