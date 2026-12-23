//! Inlining small functions into their callers, in optimized builds.

use std::borrow::Cow;

use cranelift_codegen::entity::EntityRef;
use cranelift_codegen::inline::{Inline, InlineCommand};
use cranelift_codegen::ir::{
    ExternalName, FuncRef, Function, GlobalValueData, Inst, InstructionData, Opcode, StackSlot,
    Value,
};
use cranelift_module::FuncId;
use rustc_hash::FxHashMap;

/// The most instructions, jumps aside, outside cold blocks a function inlined into its
/// callers may have, once optimized.
pub(crate) const SMALL: usize = 100;

/// The limit for a function marked `#[inline]`.
pub(crate) const HINTED: usize = 300;

/// The most stack, in bytes, an inlined callee may add to its caller.
const MAX_FRAME: u64 = 16 * 1024;

/// Whether `func` is small enough to inline: at most `limit` instructions
/// outside cold (panic) blocks, at most `MAX_FRAME` bytes of stack, and no
/// call that could make it recursive.
pub(crate) fn small(func: &Function, limit: usize) -> bool {
    // A callee's stack slots join every caller's frame, even on paths that
    // never call it; a big one would overflow the caller's stack.
    let frame: u64 = func
        .sized_stack_slots
        .values()
        .map(|slot| u64::from(slot.size))
        .sum();
    if frame > MAX_FRAME {
        return false;
    }
    let mut count = 0;
    for block in func.layout.blocks() {
        let cold = func.layout.is_cold(block);
        for inst in func.layout.block_insts(block) {
            // A jump mostly lowers to nothing once blocks are laid out.
            count += usize::from(!cold && func.dfg.insts[inst].opcode() != Opcode::Jump);
            if count > limit {
                return false;
            }
            if let InstructionData::Call { func_ref, .. } = func.dfg.insts[inst] {
                if callee(func, func_ref) == Some(own_id(func)) {
                    return false;
                }
            }
        }
    }
    true
}

/// Inlines the small functions, by their ids, into one caller.
pub(crate) struct Inliner {
    small: FxHashMap<FuncId, Function>,
    caller: FuncId,
    /// Each inlined copy: its callee and its first slot in the caller.
    sites: Vec<(FuncId, usize)>,
}

impl Inliner {
    /// Prepare to inline the small functions `caller` calls. Cranelift's
    /// inliner copies a callee's symbol global values as they are, naming
    /// the callee's own external names, so each callee is given a copy whose
    /// symbols name entries declared in `caller` instead.
    pub(crate) fn new<'s>(
        caller: &mut Function,
        id: FuncId,
        small: &dyn Fn(FuncId) -> Option<&'s Function>,
    ) -> Inliner {
        let mut called = Vec::new();
        for block in caller.layout.blocks() {
            for inst in caller.layout.block_insts(block) {
                if let InstructionData::Call { func_ref, .. } = caller.dfg.insts[inst] {
                    if let Some(callee) = callee(caller, func_ref) {
                        if !called.iter().any(|&(seen, _)| seen == callee) {
                            if let Some(body) = small(callee) {
                                called.push((callee, body));
                            }
                        }
                    }
                }
            }
        }
        let mut copies = FxHashMap::default();
        for (callee, body) in called {
            let mut body = body.clone();
            let names = body.params.user_named_funcs().clone();
            for data in body.global_values.values_mut() {
                if let GlobalValueData::Symbol {
                    name: ExternalName::User(name),
                    ..
                } = data
                {
                    *name = caller.declare_imported_user_function(names[*name].clone());
                }
            }
            copies.insert(callee, body);
        }
        Inliner {
            small: copies,
            caller: id,
            sites: Vec::new(),
        }
    }

    /// Point each later inlined copy of a callee at the first copy's
    /// slots. Copies never overlap (none is inlined into another) and a
    /// callee's slots are dead outside it, so they can share; otherwise a
    /// callee inlined at 30 sites adds 30 frames' worth to a recursive caller.
    pub(crate) fn share_slots(&self, func: &mut Function) {
        let mut first: FxHashMap<FuncId, usize> = FxHashMap::default();
        let mut map: FxHashMap<StackSlot, StackSlot> = FxHashMap::default();
        for &(id, at) in &self.sites {
            let base = *first.entry(id).or_insert(at);
            if base != at {
                for i in 0..self.small[&id].sized_stack_slots.len() {
                    map.insert(StackSlot::new(at + i), StackSlot::new(base + i));
                }
            }
        }
        if map.is_empty() {
            return;
        }
        let insts: Vec<Inst> = func
            .layout
            .blocks()
            .flat_map(|block| func.layout.block_insts(block))
            .collect();
        for inst in insts {
            if let InstructionData::StackAddr { stack_slot, .. } = &mut func.dfg.insts[inst] {
                if let Some(&to) = map.get(stack_slot) {
                    *stack_slot = to;
                }
            }
        }
        // Emptied, and unkeyed so the unwind table skips them.
        for &slot in map.keys() {
            func.sized_stack_slots[slot].size = 0;
            func.sized_stack_slots[slot].key = None;
        }
    }
}

impl Inline for Inliner {
    fn inline(
        &mut self,
        caller: &Function,
        _inst: Inst,
        _opcode: Opcode,
        callee_ref: FuncRef,
        _args: &[Value],
    ) -> InlineCommand<'_> {
        let Some(id) = callee(caller, callee_ref) else {
            return InlineCommand::KeepCall;
        };
        let Some(body) = self.small.get(&id) else {
            return InlineCommand::KeepCall;
        };
        let signature = caller.dfg.ext_funcs[callee_ref].signature;
        if id == self.caller || caller.dfg.signatures[signature] != body.signature {
            return InlineCommand::KeepCall;
        }
        self.sites.push((id, caller.sized_stack_slots.len()));
        InlineCommand::Inline {
            callee: Cow::Borrowed(body),
            visit_callee: false,
        }
    }
}

/// `built` reordered so each function comes after the functions it calls,
/// cycles aside: depth-first postorder from each in the original order.
pub(crate) fn bottom_up(built: Vec<(FuncId, Function)>) -> Vec<(FuncId, Function)> {
    let index: FxHashMap<FuncId, usize> = built
        .iter()
        .enumerate()
        .map(|(at, (id, _))| (*id, at))
        .collect();
    let calls: Vec<Vec<usize>> = built
        .iter()
        .map(|(_, func)| {
            let mut out = Vec::new();
            for block in func.layout.blocks() {
                for inst in func.layout.block_insts(block) {
                    if let InstructionData::Call { func_ref, .. } = func.dfg.insts[inst] {
                        if let Some(&at) = callee(func, func_ref).and_then(|id| index.get(&id)) {
                            out.push(at);
                        }
                    }
                }
            }
            out
        })
        .collect();
    let mut order = Vec::with_capacity(built.len());
    let mut seen = vec![false; built.len()];
    for root in 0..built.len() {
        if seen[root] {
            continue;
        }
        seen[root] = true;
        // (function, next call to visit)
        let mut stack = vec![(root, 0)];
        while let Some((at, next)) = stack.last_mut() {
            if let Some(&to) = calls[*at].get(*next) {
                *next += 1;
                if !seen[to] {
                    seen[to] = true;
                    stack.push((to, 0));
                }
            } else {
                order.push(*at);
                stack.pop();
            }
        }
    }
    let mut slots: Vec<Option<(FuncId, Function)>> = built.into_iter().map(Some).collect();
    order
        .into_iter()
        .filter_map(|at| slots[at].take())
        .collect()
}

/// The function a reference in `func` names, when it is one of this module's.
pub(crate) fn callee(func: &Function, callee_ref: FuncRef) -> Option<FuncId> {
    let ExternalName::User(name) = func.dfg.ext_funcs[callee_ref].name else {
        return None;
    };
    let user = &func.params.user_named_funcs()[name];
    (user.namespace == 0).then(|| FuncId::from_u32(user.index))
}

/// The id a function was declared under, which its name records.
fn own_id(func: &Function) -> FuncId {
    match &func.name {
        cranelift_codegen::ir::UserFuncName::User(name) => FuncId::from_u32(name.index),
        cranelift_codegen::ir::UserFuncName::Testcase(_) => FuncId::from_u32(u32::MAX),
    }
}
