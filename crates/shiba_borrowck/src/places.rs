//! The places a move can move out of: a local, and the fields of its value.

use std::borrow::Cow;

use rustc_hash::{FxHashMap, FxHashSet};
use shiba_sir::{AggKind, Body, Local, Operand, Place, Proj, Rvalue, Stmt, Terminator};
use shiba_typeck::GlobalCtxt;
use shiba_types::TyKind;

/// An index into a body's [`MovePaths`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct MovePathIndex(pub u32);

impl MovePathIndex {
    /// The index as a `usize`.
    #[must_use]
    pub fn index(self) -> usize {
        self.0 as usize
    }
}

/// A place a move can move out of.
#[derive(Debug, Clone)]
pub struct MovePath {
    /// The place itself.
    pub place: Place,
}

/// Every place of a body a move can move out of.
///
/// A path is a local, optionally projected through fields, variant downcasts
/// and constant indices. A place reached through a dereference or a computed
/// index is not a path: a move out of one is `E0806`. Except the
/// content of a `Box` the body moves out of, `*b`, which `b` owns.
#[derive(Debug)]
pub struct MovePaths {
    paths: Vec<MovePath>,
    index: FxHashMap<Place, MovePathIndex>,
    /// Where each path's subtree ends: one past its last descendant.
    ends: Vec<u32>,
    /// The boxes some move goes through, whose `*b` is a path.
    boxes: FxHashSet<Place>,
}

impl MovePaths {
    /// Collect the paths of `body`, in a deterministic order.
    pub(crate) fn build(body: &Body, ctxt: &GlobalCtxt<'_>) -> MovePaths {
        let boxes = moved_boxes(body, ctxt);
        let mut places: Vec<Place> = (0..body.locals.len())
            .map(|local| Place::new(Local(local as u32)))
            .collect();
        for block in &body.blocks {
            for stmt in &block.stmts {
                if let Stmt::Assign(place, rvalue) = stmt {
                    places.push(place.clone());
                    gather_rvalue(rvalue, &mut places);
                    // An aggregate's fields are paths even when the
                    // body reads none of them, so the loan check can store
                    // each field's loans under its own path.
                    gather_fields(place, rvalue, &mut places);
                }
            }
            gather_terminator(&block.term, &mut places);
        }
        // `p = <temp>` copies the temp's fields to `p`, so a field the
        // body never reads is still a path there.
        let copies: Vec<(Place, Place)> = body
            .blocks
            .iter()
            .flat_map(|block| &block.stmts)
            .filter_map(|stmt| match stmt {
                Stmt::Assign(dest, Rvalue::Use(Operand::Move(src) | Operand::Copy(src))) => {
                    Some((dest.clone(), src.clone()))
                }
                _ => None,
            })
            .collect();
        // By place, the fields of it that are paths.
        let mut fields: FxHashMap<Place, Vec<Proj>> = FxHashMap::default();
        let mut seen: FxHashSet<Place> = FxHashSet::default();
        let mut new = 0;
        for _ in 0..4 {
            for place in &places[new..] {
                let Some((last @ (Proj::Field(_) | Proj::ConstIndex(_)), rest)) =
                    place.proj.split_last()
                else {
                    continue;
                };
                if seen.insert(place.clone()) {
                    let whole = Place {
                        local: place.local,
                        proj: rest.to_vec(),
                    };
                    fields.entry(whole).or_default().push(*last);
                }
            }
            new = places.len();
            for (dest, src) in &copies {
                for last in fields.get(src).into_iter().flatten() {
                    let mut field = dest.clone();
                    field.proj.push(*last);
                    if !seen.contains(&field) {
                        places.push(field);
                    }
                }
            }
            if places.len() == new {
                break;
            }
        }
        // A closure body's capture read only through its reference
        // (`&(*env.0)`) still gets a path, which holds its seeds.
        if is_env(body, Local(1)) {
            let fields: Vec<Place> = places
                .iter()
                .filter(|place| place.local == Local(1))
                .filter_map(|place| {
                    let first = place
                        .proj
                        .iter()
                        .position(|proj| matches!(proj, Proj::Deref))?;
                    Some(Place {
                        local: place.local,
                        proj: place.proj[..first].to_vec(),
                    })
                })
                .collect();
            places.extend(fields);
        }
        if !boxes.is_empty() {
            for place in &mut places {
                *place = canon_in(&boxes, place).into_owned();
            }
        }
        places.retain(|place| is_move_path(&boxes, place));
        let mut all = places.clone();
        for place in &places {
            for len in 0..place.proj.len() {
                all.push(Place {
                    local: place.local,
                    proj: place.proj[..len].to_vec(),
                });
            }
        }
        all.sort_by_cached_key(sort_key);
        all.dedup();
        let mut index = FxHashMap::default();
        let mut paths = Vec::with_capacity(all.len());
        for (position, place) in all.into_iter().enumerate() {
            index.insert(place.clone(), MovePathIndex(position as u32));
            paths.push(MovePath { place });
        }
        // Paths are sorted by `sort_key`, so every place that starts with
        // this one's projection sorts directly after it and before any place
        // that diverges earlier: the subtree is a contiguous run. The stack
        // holds the open runs, each a prefix of the next.
        let mut ends = vec![paths.len() as u32; paths.len()];
        let mut open: Vec<usize> = Vec::new();
        for (index, path) in paths.iter().enumerate() {
            while let Some(&top) = open.last() {
                if is_prefix(&paths[top].place, &path.place) {
                    break;
                }
                ends[top] = index as u32;
                open.pop();
            }
            open.push(index);
        }
        MovePaths {
            paths,
            index,
            ends,
            boxes,
        }
    }

    /// `place` with a moved box's content spelled `*b`, as its path
    /// is: lowering also reaches it through the pointer, `*b.0`.
    pub(crate) fn canon<'p>(&self, place: &'p Place) -> Cow<'p, Place> {
        canon_in(&self.boxes, place)
    }

    /// How many paths the body has.
    pub(crate) fn len(&self) -> usize {
        self.paths.len()
    }

    /// The place a path names.
    pub(crate) fn place(&self, path: MovePathIndex) -> &Place {
        &self.paths[path.index()].place
    }

    /// The path of `place`, if a move can move out of it.
    pub(crate) fn path_of(&self, place: &Place) -> Option<MovePathIndex> {
        self.index.get(self.canon(place).as_ref()).copied()
    }

    /// The path of a whole local.
    pub(crate) fn root(&self, local: Local) -> Option<MovePathIndex> {
        self.path_of(&Place::new(local))
    }

    /// `path` and every path below it.
    pub(crate) fn subtree(&self, path: MovePathIndex) -> impl Iterator<Item = MovePathIndex> {
        (path.0..self.ends[path.index()]).map(MovePathIndex)
    }

    /// Every path strictly below `path`.
    pub(crate) fn descendants(&self, path: MovePathIndex) -> impl Iterator<Item = MovePathIndex> {
        self.subtree(path).skip(1)
    }

    /// Every path strictly above `path`, innermost first.
    pub(crate) fn ancestors(&self, path: MovePathIndex) -> Vec<MovePathIndex> {
        let place = self.place(path);
        (0..place.proj.len())
            .rev()
            .filter_map(|len| {
                self.path_of(&Place {
                    local: place.local,
                    proj: place.proj[..len].to_vec(),
                })
            })
            .collect()
    }
}

fn is_prefix(ancestor: &Place, place: &Place) -> bool {
    ancestor.local == place.local && place.proj.starts_with(&ancestor.proj)
}

/// Every dereference is of a moved box, and nothing is a computed index.
fn is_move_path(boxes: &FxHashSet<Place>, place: &Place) -> bool {
    place.proj.iter().enumerate().all(|(at, proj)| match proj {
        Proj::Index(_) => false,
        Proj::Deref => boxes.contains(&Place {
            local: place.local,
            proj: place.proj[..at].to_vec(),
        }),
        _ => true,
    })
}

/// `place` with `b.0, Deref` of a box in `boxes` written `b, Deref`.
fn canon_in<'p>(boxes: &FxHashSet<Place>, place: &'p Place) -> Cow<'p, Place> {
    if boxes.is_empty() || !place.proj.contains(&Proj::Deref) {
        return Cow::Borrowed(place);
    }
    let mut out = Place::new(place.local);
    let mut at = 0;
    let mut changed = false;
    while at < place.proj.len() {
        let proj = place.proj[at];
        if proj == Proj::Field(0)
            && place.proj.get(at + 1) == Some(&Proj::Deref)
            && boxes.contains(&out)
        {
            changed = true;
            out.proj.push(Proj::Deref);
            at += 2;
            continue;
        }
        out.proj.push(proj);
        at += 1;
    }
    if changed {
        Cow::Owned(out)
    } else {
        Cow::Borrowed(place)
    }
}

/// Each `Box` (std's, by identity) that some move goes through on a
/// chain the body owns: fields, downcasts, constant indices and box derefs,
/// either spelled `*b` or through the pointer, `*b.0`.
fn moved_boxes(body: &Body, ctxt: &GlobalCtxt<'_>) -> FxHashSet<Place> {
    let mut boxes = FxHashSet::default();
    let Some(std_box) = ctxt.lang_item("Box") else {
        return boxes;
    };
    let tcx = ctxt.tcx();
    let mut visit = |operand: &Operand| {
        let Operand::Move(place) = operand else {
            return;
        };
        if !place.proj.contains(&Proj::Deref) {
            return;
        }
        let mut out = Place::new(place.local);
        let mut found = Vec::new();
        let mut at = 0;
        while at < place.proj.len() {
            let boxed = matches!(tcx.kind(out.ty(body, ctxt)),
                TyKind::Adt(adt, _) if adt == std_box);
            match place.proj[at] {
                Proj::Field(0) if boxed && place.proj.get(at + 1) == Some(&Proj::Deref) => {
                    at += 1;
                }
                Proj::Deref if boxed => {}
                Proj::Deref | Proj::Index(_) => return,
                proj => {
                    out.proj.push(proj);
                    at += 1;
                    continue;
                }
            }
            found.push(out.clone());
            out.proj.push(Proj::Deref);
            at += 1;
        }
        boxes.extend(found);
    };
    for block in &body.blocks {
        for stmt in &block.stmts {
            if let Stmt::Assign(_, rvalue) = stmt {
                for_operands(rvalue, &mut visit);
            }
        }
        match &block.term {
            Terminator::Call { func, args, .. } => {
                visit(func);
                args.iter().for_each(&mut visit);
            }
            Terminator::SwitchInt(operand, _, _) => visit(operand),
            Terminator::Assert { cond, .. } => visit(cond),
            Terminator::Drop { .. }
            | Terminator::Goto(_)
            | Terminator::Return
            | Terminator::Unreachable => {}
        }
    }
    boxes
}

fn for_operands(rvalue: &Rvalue, visit: &mut impl FnMut(&Operand)) {
    match rvalue {
        Rvalue::Use(one)
        | Rvalue::Repeat(one, _)
        | Rvalue::UnOp(_, one)
        | Rvalue::Cast(_, one, _) => {
            visit(one);
        }
        Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
            visit(left);
            visit(right);
        }
        Rvalue::Aggregate(_, operands) => operands.iter().for_each(visit),
        Rvalue::Ref(..) | Rvalue::AddrOf(..) | Rvalue::Len(_) | Rvalue::Discriminant(_) => {}
    }
}

/// A total order over places, so building the paths twice gives the same
/// indices.
fn sort_key(place: &Place) -> (u32, Vec<(u8, u64)>) {
    let proj = place
        .proj
        .iter()
        .map(|proj| match proj {
            Proj::Field(index) => (0, u64::from(*index)),
            Proj::Downcast(index) => (1, u64::from(*index)),
            Proj::ConstIndex(index) => (2, *index),
            Proj::Index(local) => (3, u64::from(local.0)),
            Proj::Deref => (4, 0),
        })
        .collect();
    (place.local.0, proj)
}

fn gather_operand(operand: &Operand, out: &mut Vec<Place>) {
    if let Operand::Copy(place) | Operand::Move(place) = operand {
        out.push(place.clone());
    }
}

fn gather_rvalue(rvalue: &Rvalue, out: &mut Vec<Place>) {
    match rvalue {
        Rvalue::Use(operand) | Rvalue::Repeat(operand, _) => gather_operand(operand, out),
        Rvalue::Ref(_, place)
        | Rvalue::AddrOf(_, place)
        | Rvalue::Len(place)
        | Rvalue::Discriminant(place) => out.push(place.clone()),
        Rvalue::BinOp(_, left, right) | Rvalue::CheckedBinOp(_, left, right) => {
            gather_operand(left, out);
            gather_operand(right, out);
        }
        Rvalue::UnOp(_, operand) | Rvalue::Cast(_, operand, _) => gather_operand(operand, out),
        Rvalue::Aggregate(_, operands) => {
            for operand in operands {
                gather_operand(operand, out);
            }
        }
    }
}

/// The paths of an aggregate's fields at `dest`, so the loan check can
/// keep each field's loans apart even when the body reads none of them.
fn gather_fields(dest: &Place, rvalue: &Rvalue, out: &mut Vec<Place>) {
    let Rvalue::Aggregate(kind, operands) = rvalue else {
        return;
    };
    // A closure's captures are its environment, whose fields the body reaches
    // through the env local; the env rule already covers those.
    if matches!(kind, AggKind::Closure(..)) {
        return;
    }
    let downcast = match kind {
        AggKind::Adt(_, variant, _) => Some(Proj::Downcast(*variant)),
        _ => None,
    };
    for index in 0..operands.len() {
        let proj = match kind {
            AggKind::Array => Proj::ConstIndex(index as u64),
            _ => Proj::Field(index as u32),
        };
        // A struct's field has no `Downcast` in front of it; an enum's does.
        let mut place = dest.clone();
        place.proj.push(proj);
        out.push(place);
        if let Some(downcast) = downcast {
            let mut place = dest.clone();
            place.proj.push(downcast);
            place.proj.push(proj);
            out.push(place);
        }
    }
}

fn gather_terminator(term: &Terminator, out: &mut Vec<Place>) {
    match term {
        Terminator::SwitchInt(operand, _, _) => gather_operand(operand, out),
        Terminator::Assert { cond, .. } => gather_operand(cond, out),
        Terminator::Call {
            func, args, dest, ..
        } => {
            gather_operand(func, out);
            for arg in args {
                gather_operand(arg, out);
            }
            out.push(dest.clone());
        }
        Terminator::Drop { place, .. } => out.push(place.clone()),
        Terminator::Goto(_) | Terminator::Return | Terminator::Unreachable => {}
    }
}

/// Whether a `*` of `place` goes through std's `Box`: `place` is a box, or the
/// pointer field in one, which `b.method()` and `b.field` read through. The box
/// owns what it points at, so such a `*` ends no borrow, as a raw pointer's
/// does. Known by identity: a user type called `Box` owns nothing.
pub(crate) fn box_deref(ctxt: &GlobalCtxt<'_>, body: &Body, place: &Place) -> bool {
    let Some(std_box) = ctxt.lang_item("Box") else {
        return false;
    };
    let boxed = |place: &Place| {
        let ty = place.ty(body, ctxt);
        matches!(ctxt.tcx().kind(ty), TyKind::Adt(adt, _) if adt == std_box)
    };
    let owner = match place.proj.split_last() {
        Some((Proj::Field(0), rest)) => boxed(&Place {
            local: place.local,
            proj: rest.to_vec(),
        }),
        _ => false,
    };
    owner || boxed(place)
}

/// Whether `local` is a closure body's captured environment: its first
/// argument, which lowering names `env` and spans like the body.
pub(crate) fn is_env(body: &Body, local: Local) -> bool {
    // The body of a constant may have no local but its result.
    if local != Local(1) || body.arg_count == 0 {
        return false;
    }
    let decl = body.local(local);
    decl.span == body.span && decl.name.is_some_and(|name| name.as_str() == "env")
}

/// How a diagnostic names `local`; the closure environment is not a name the
/// user wrote.
pub(crate) fn local_name(body: &Body, local: Local) -> String {
    if is_env(body, local) {
        return "a captured variable".to_string();
    }
    match body.local(local).name {
        Some(name) => format!("`{}`", name.as_str()),
        // Never `_N`: the user cannot see MIR temporaries.
        None => "a temporary value".to_string(),
    }
}

/// How a diagnostic names a whole place, as rustc does: `*b`, `b.a`,
/// `a[i]`. A place with no projection is just its local.
pub(crate) fn place_name(ctxt: &GlobalCtxt<'_>, body: &Body, place: &shiba_sir::Place) -> String {
    let bare = |text: &str| text.trim_matches('`').to_string();
    // The closure environment has no name the user wrote, so its field index
    // (`.0`) must not appear either; it reads `a captured variable`.
    if is_env(body, place.local) {
        return local_name(body, place.local);
    }
    let mut text = local_name(body, place.local);
    let mut prefix = shiba_sir::Place {
        local: place.local,
        proj: Vec::new(),
    };
    for proj in &place.proj {
        let ty = prefix.ty(body, ctxt);
        text = match proj {
            shiba_sir::Proj::Deref => format!("*{}", bare(&text)),
            shiba_sir::Proj::Field(index) => match field_name(ctxt, ty, *index) {
                Some(name) => format!("{}.{}", bare(&text), name.as_str()),
                None => format!("{}.{index}", bare(&text)),
            },
            shiba_sir::Proj::Index(local) => {
                format!("{}[{}]", bare(&text), bare(&local_name(body, *local)))
            }
            shiba_sir::Proj::ConstIndex(index) => format!("{}[{index}]", bare(&text)),
            // A downcast is not written; the local's name says enough.
            shiba_sir::Proj::Downcast(_) => text,
        };
        prefix.proj.push(*proj);
    }
    // A place that projects is named whole: `*b`, not *`b`.
    if place.proj.is_empty() {
        text
    } else {
        format!("`{}`", bare(&text))
    }
}

/// The name of a struct or enum field, for a place a diagnostic names.
fn field_name(ctxt: &GlobalCtxt<'_>, ty: shiba_types::Ty, index: u32) -> Option<shiba_ast::Symbol> {
    let shiba_types::TyKind::Adt(id, _) = ctxt.tcx().kind(ty) else {
        return None;
    };
    let adt = ctxt.adt_def(id)?;
    let field = adt.variants.first()?.fields.get(index as usize)?;
    Some(field.name)
}
