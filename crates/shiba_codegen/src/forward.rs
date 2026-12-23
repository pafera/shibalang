//! Two clean-ups Cranelift does not do, run on optimized bodies after
//! inlining: branches a dominating branch decided, and loads of a value
//! stored on every path into a join.
//!
//! Cranelift forwards a store to a load it dominates, but a loop that keeps a
//! field in memory (`v.len` across `v.push(x)`) stores at the end of each
//! iteration and loads at the start of the next, through the loop header.
//! When every edge into a join ends with a store to (or load of) exactly the
//! address a later load reads, and nothing between may write memory there,
//! the load becomes a block parameter of the join.

use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::entity::EntityRef;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::condcodes::{CondCode, IntCC};
use cranelift_codegen::ir::{
    Block, BlockArg, BlockCall, Function, Inst, InstructionData, Opcode, StackSlot, Type, Value,
    ValueDef,
};
use cranelift_codegen::loop_analysis::LoopAnalysis;
use rustc_hash::{FxHashMap, FxHashSet};

/// How many blocks a search walks up through single predecessors.
const DEPTH: usize = 16;

/// What an address is relative to.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Base {
    Slot(StackSlot),
    Value(Value),
}

/// The bytes an access touches.
#[derive(Clone, Copy, PartialEq, Eq)]
struct Key {
    base: Base,
    offset: i64,
    size: i64,
}

impl Key {
    /// Whether an access to `other` cannot touch `self`.
    fn disjoint(self, other: Key) -> bool {
        match (self.base, other.base) {
            (Base::Slot(a), Base::Slot(b)) if a != b => true,
            (a, b) if a == b => {
                self.offset + self.size <= other.offset || other.offset + other.size <= self.offset
            }
            _ => false,
        }
    }
}

/// What an instruction does to the memory a key names.
enum Effect {
    /// Stores or loads exactly the key, with this value.
    Exact(Value),
    /// May write it.
    Clobber,
    Nothing,
}

/// Forward values into joins across `func`.
pub(crate) fn run(func: &mut Function) {
    let cfg = ControlFlowGraph::with_function(func);
    let Some(entry) = func.layout.entry_block() else {
        return;
    };
    let mut loads = Vec::new();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            if func.dfg.insts[inst].opcode() == Opcode::Load {
                loads.push(inst);
            }
        }
    }
    for load in loads {
        forward(func, &cfg, entry, load);
    }
}

fn forward(func: &mut Function, cfg: &ControlFlowGraph, entry: Block, load: Inst) {
    let InstructionData::Load { arg, offset, .. } = func.dfg.insts[load] else {
        return;
    };
    let result = func.dfg.first_result(load);
    let ty = func.dfg.value_type(result);
    let Some(key) = key(func, arg, i64::from(offset), ty) else {
        return;
    };
    // Up to the join, nothing may write the key; a value found on the way is
    // Cranelift's own forwarding.
    let Some(mut block) = func.layout.inst_block(load) else {
        return;
    };
    let mut at = func.layout.prev_inst(load);
    let mut seen = FxHashSet::default();
    let join = loop {
        while let Some(inst) = at {
            if !matches!(effect(func, inst, key, ty), Effect::Nothing) {
                return;
            }
            at = func.layout.prev_inst(inst);
        }
        if block == entry || !seen.insert(block) || seen.len() > DEPTH {
            return;
        }
        let mut preds = cfg.pred_iter(block);
        match (preds.next(), preds.next()) {
            (Some(pred), None) => {
                block = pred.block;
                at = Some(pred.inst);
            }
            (Some(_), Some(_)) => break block,
            _ => return,
        }
    };
    let mut incoming: Vec<(Inst, Value)> = Vec::new();
    for pred in cfg.pred_iter(join) {
        if incoming.iter().any(|&(inst, _)| inst == pred.inst) {
            continue;
        }
        if !matches!(
            func.dfg.insts[pred.inst],
            InstructionData::Jump { .. } | InstructionData::Brif { .. }
        ) {
            return;
        }
        let Some(value) = available(func, cfg, entry, pred.block, pred.inst, key, ty) else {
            return;
        };
        incoming.push((pred.inst, value));
    }
    let param = func.dfg.append_block_param(join, ty);
    for (branch, value) in incoming {
        let dfg = &mut func.dfg;
        for call in dfg.insts[branch]
            .branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)
        {
            if call.block(&dfg.value_lists) == join {
                call.append_argument(value, &mut dfg.value_lists);
            }
        }
    }
    func.dfg.clear_results(load);
    func.dfg.change_to_alias(result, param);
    func.layout.remove_inst(load);
}

/// The value at `key` when `block` reaches `last`, if every path there
/// stores or loads it after anything that may write it.
fn available(
    func: &Function,
    cfg: &ControlFlowGraph,
    entry: Block,
    mut block: Block,
    last: Inst,
    key: Key,
    ty: Type,
) -> Option<Value> {
    let mut at = Some(last);
    for _ in 0..DEPTH {
        while let Some(inst) = at {
            match effect(func, inst, key, ty) {
                Effect::Exact(value) => return Some(value),
                Effect::Clobber => return None,
                Effect::Nothing => at = func.layout.prev_inst(inst),
            }
        }
        if block == entry {
            return None;
        }
        let mut preds = cfg.pred_iter(block);
        let (Some(pred), None) = (preds.next(), preds.next()) else {
            return None;
        };
        block = pred.block;
        at = Some(pred.inst);
    }
    None
}

fn effect(func: &Function, inst: Inst, key: Key, ty: Type) -> Effect {
    let data = &func.dfg.insts[inst];
    let opcode = data.opcode();
    match *data {
        InstructionData::Load {
            opcode: Opcode::Load,
            arg,
            offset,
            ..
        } => {
            let result = func.dfg.first_result(inst);
            let found = self::key(func, arg, i64::from(offset), func.dfg.value_type(result));
            return if found == Some(key) && func.dfg.value_type(result) == ty {
                Effect::Exact(result)
            } else {
                Effect::Nothing
            };
        }
        InstructionData::Store {
            opcode,
            args: [value, addr],
            offset,
            ..
        } => {
            let stored = func.dfg.value_type(value);
            let size = if opcode == Opcode::Store {
                stored
            } else {
                // A narrowing store writes fewer bytes than the value has.
                match opcode {
                    Opcode::Istore8 => cranelift_codegen::ir::types::I8,
                    Opcode::Istore16 => cranelift_codegen::ir::types::I16,
                    Opcode::Istore32 => cranelift_codegen::ir::types::I32,
                    _ => return Effect::Clobber,
                }
            };
            let Some(found) = self::key(func, addr, i64::from(offset), size) else {
                return Effect::Clobber;
            };
            if opcode == Opcode::Store && found == key && stored == ty {
                return Effect::Exact(func.dfg.resolve_aliases(value));
            }
            return if found.disjoint(key) {
                Effect::Nothing
            } else {
                Effect::Clobber
            };
        }
        _ => {}
    }
    if opcode.can_store()
        || opcode.is_call()
        || opcode.other_side_effects()
        || opcode.can_trap()
        || matches!(opcode, Opcode::Fence)
    {
        Effect::Clobber
    } else {
        Effect::Nothing
    }
}

/// The bytes `size` of an access at `addr + offset`.
fn key(func: &Function, addr: Value, mut offset: i64, size: Type) -> Option<Key> {
    let mut value = func.dfg.resolve_aliases(addr);
    let base = loop {
        let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
            break Base::Value(value);
        };
        match func.dfg.insts[inst] {
            InstructionData::StackAddr {
                opcode: Opcode::StackAddr,
                stack_slot,
                offset: at,
            } => {
                offset = offset.checked_add(i64::from(at))?;
                break Base::Slot(stack_slot);
            }
            InstructionData::Binary {
                opcode: Opcode::Iadd,
                args: [a, b],
            } => {
                let (a, b) = (func.dfg.resolve_aliases(a), func.dfg.resolve_aliases(b));
                if let Some(imm) = iconst(func, b) {
                    offset = offset.checked_add(imm)?;
                    value = a;
                } else if let Some(imm) = iconst(func, a) {
                    offset = offset.checked_add(imm)?;
                    value = b;
                } else {
                    break Base::Value(value);
                }
            }
            _ => break Base::Value(value),
        }
    };
    let size = i64::from(size.bytes());
    offset.checked_add(size)?;
    Some(Key { base, offset, size })
}

/// The constant `value` is, if it is one.
fn iconst(func: &Function, value: Value) -> Option<i64> {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    match func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => Some(imm.bits()),
        _ => None,
    }
}

/// Turn each branch a dominating branch already decided into a jump: the
/// bounds check `j < s.len()` inside `while j < s.len()`.
pub(crate) fn fold_branches(func: &mut Function, domtree: &DominatorTree) {
    let cfg = ControlFlowGraph::with_function(func);
    let blocks: Vec<Block> = func.layout.blocks().collect();
    for block in blocks {
        let Some(branch) = func.layout.last_inst(block) else {
            continue;
        };
        let InstructionData::Brif {
            arg,
            blocks: [then, otherwise],
            ..
        } = func.dfg.insts[branch]
        else {
            continue;
        };
        let Some(test) = condition(func, arg) else {
            continue;
        };
        let Some(known) = decided(func, &cfg, domtree, block, test) else {
            continue;
        };
        let destination = if known { then } else { otherwise };
        func.dfg.insts[branch] = InstructionData::Jump {
            opcode: Opcode::Jump,
            destination,
        };
    }
}

/// A comparison `a cc b`, whether the branch takes it as is or negated.
type Test = (IntCC, Value, Value, bool);

/// Whether `test` holds on entry to `block`, when a branch decides it on the
/// only edge into a block that dominates `block`.
fn decided(
    func: &Function,
    cfg: &ControlFlowGraph,
    domtree: &DominatorTree,
    mut block: Block,
    test: Test,
) -> Option<bool> {
    for _ in 0..DEPTH * 4 {
        let mut preds = cfg.pred_iter(block);
        let (Some(pred), None) = (preds.next(), preds.next()) else {
            // Every path in passes the immediate dominator.
            block = domtree.idom(block)?;
            continue;
        };
        if pred.block == block {
            return None;
        }
        if let InstructionData::Brif {
            arg,
            blocks: [then, otherwise],
            ..
        } = func.dfg.insts[pred.inst]
        {
            let then = then.block(&func.dfg.value_lists);
            let otherwise = otherwise.block(&func.dfg.value_lists);
            if then != otherwise {
                if let Some((cc, a, b, sense)) = condition(func, arg) {
                    // Whether `a cc b` holds on this edge.
                    let holds = (block == then) == sense;
                    if (cc, a, b) == (test.0, test.1, test.2) {
                        return Some(holds == test.3);
                    }
                    // `a < b` rules out the overflow `a + 1 < a` (or `< 1`).
                    if cc == IntCC::UnsignedLessThan
                        && holds
                        && test.0 == IntCC::UnsignedLessThan
                        && (test.2 == a || iconst(func, test.2) == Some(1))
                        && increments(func, test.1, a)
                    {
                        return Some(!test.3);
                    }
                }
            }
        }
        block = pred.block;
    }
    None
}

/// Whether `sum` is `value + 1`.
fn increments(func: &Function, sum: Value, value: Value) -> bool {
    let ValueDef::Result(inst, 0) = func.dfg.value_def(func.dfg.resolve_aliases(sum)) else {
        return false;
    };
    match func.dfg.insts[inst] {
        InstructionData::Binary {
            opcode: Opcode::Iadd,
            args: [a, b],
        } => {
            let (a, b) = (func.dfg.resolve_aliases(a), func.dfg.resolve_aliases(b));
            (a == value && iconst(func, b) == Some(1)) || (b == value && iconst(func, a) == Some(1))
        }
        _ => false,
    }
}

/// The comparison a `brif` on `value` tests, normalized so that a test and its
/// negation compare equal apart from their sense.
fn condition(func: &Function, value: Value) -> Option<Test> {
    let value = func.dfg.resolve_aliases(value);
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    let InstructionData::IntCompare { cond, args, .. } = func.dfg.insts[inst] else {
        return None;
    };
    let a = func.dfg.resolve_aliases(args[0]);
    let b = func.dfg.resolve_aliases(args[1]);
    // `flag == 1`, `flag != 0` and their negations test a comparison's flag.
    if matches!(cond, IntCC::Equal | IntCC::NotEqual) && func.dfg.value_type(a).bits() == 8 {
        if let (Some(inner), Some(bit @ (0 | 1))) = (condition(func, a), iconst(func, b)) {
            let same = (cond == IntCC::Equal) == (bit == 1);
            return Some((inner.0, inner.1, inner.2, inner.3 == same));
        }
    }
    Some(match cond {
        IntCC::NotEqual
        | IntCC::SignedGreaterThanOrEqual
        | IntCC::UnsignedGreaterThanOrEqual
        | IntCC::SignedGreaterThan
        | IntCC::UnsignedGreaterThan => (cond.complement(), a, b, false),
        _ => (cond, a, b, true),
    })
}

/// Blank every detached branch. The e-graph turns a `brif` into a `jump` that
/// reuses its `BlockCall`, so the detached `brif` shares the list; resizing the
/// list frees it under the other, which `resolve_all_aliases` then trips on.
pub(crate) fn blank_detached_branches(func: &mut Function) {
    for index in 0..func.dfg.num_insts() {
        let inst = Inst::new(index);
        if func.layout.inst_block(inst).is_none() && func.dfg.insts[inst].opcode().is_branch() {
            func.dfg.insts[inst] = InstructionData::NullAry {
                opcode: Opcode::Nop,
            };
        }
    }
}

/// Turn each `brif` on a constant into a jump: `while needs_drop::<T>() && …`
/// once `T` is known. Returns whether any changed.
pub(crate) fn fold_constant_branches(func: &mut Function) -> bool {
    let mut changed = false;
    let blocks: Vec<Block> = func.layout.blocks().collect();
    for block in blocks {
        let Some(branch) = func.layout.last_inst(block) else {
            continue;
        };
        let InstructionData::Brif {
            arg,
            blocks: [then, otherwise],
            ..
        } = func.dfg.insts[branch]
        else {
            continue;
        };
        let Some(known) = constant(func, arg, 0) else {
            continue;
        };
        func.dfg.insts[branch] = InstructionData::Jump {
            opcode: Opcode::Jump,
            destination: if known != 0 { then } else { otherwise },
        };
        changed = true;
    }
    changed
}

/// The value of `value` zero-extended to 64 bits, if it is a constant.
fn constant(func: &Function, value: Value, depth: u32) -> Option<u64> {
    constant_given(func, value, &[], depth)
}

/// [`constant`], with each block parameter in `given` taking its argument.
fn constant_given(
    func: &Function,
    value: Value,
    given: &[(Value, Value)],
    depth: u32,
) -> Option<u64> {
    if depth > 8 {
        return None;
    }
    let value = func.dfg.resolve_aliases(value);
    let bits = func.dfg.value_type(value).bits();
    if bits > 64 || !func.dfg.value_type(value).is_int() {
        return None;
    }
    let mask = if bits == 64 {
        u64::MAX
    } else {
        (1 << bits) - 1
    };
    if let Some(&(_, arg)) = given.iter().find(|(param, _)| *param == value) {
        return constant_given(func, arg, given, depth + 1).map(|x| x & mask);
    }
    let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
        return None;
    };
    let get = |v: Value| constant_given(func, v, given, depth + 1);
    let signed = |v: Value, x: u64| {
        let width = func.dfg.value_type(func.dfg.resolve_aliases(v)).bits();
        let shift = 64 - width;
        ((x << shift) as i64) >> shift
    };
    let result = match func.dfg.insts[inst] {
        InstructionData::UnaryImm {
            opcode: Opcode::Iconst,
            imm,
        } => imm.bits() as u64,
        InstructionData::Unary { opcode, arg } => {
            let x = get(arg)?;
            match opcode {
                Opcode::Uextend | Opcode::Ireduce => x,
                Opcode::Sextend => signed(arg, x) as u64,
                Opcode::Bnot => !x,
                _ => return None,
            }
        }
        InstructionData::Binary {
            opcode,
            args: [a, b],
        } => {
            let (x, y) = (get(a)?, get(b)?);
            binary(opcode, x, y, bits)?
        }
        InstructionData::IntCompare {
            cond, args: [a, b], ..
        } => {
            let (x, y) = (get(a)?, get(b)?);
            compare(cond, x, y, signed(a, x), signed(b, y))
        }
        _ => return None,
    };
    Some(result & mask)
}

/// `x op y` on `bits`-wide integers, before masking.
fn binary(opcode: Opcode, x: u64, y: u64, bits: u32) -> Option<u64> {
    let shift = u32::try_from(y % u64::from(bits)).ok()?;
    Some(match opcode {
        Opcode::Band => x & y,
        Opcode::Bor => x | y,
        Opcode::Bxor => x ^ y,
        Opcode::Iadd => x.wrapping_add(y),
        Opcode::Isub => x.wrapping_sub(y),
        Opcode::Ishl => x << shift,
        Opcode::Ushr => (x & (u64::MAX >> (64 - bits))) >> shift,
        _ => return None,
    })
}

/// `x cc y` as 0 or 1, with `sx` and `sy` their signed values.
fn compare(cond: IntCC, x: u64, y: u64, sx: i64, sy: i64) -> u64 {
    u64::from(match cond {
        IntCC::Equal => x == y,
        IntCC::NotEqual => x != y,
        IntCC::UnsignedLessThan => x < y,
        IntCC::UnsignedLessThanOrEqual => x <= y,
        IntCC::UnsignedGreaterThan => x > y,
        IntCC::UnsignedGreaterThanOrEqual => x >= y,
        IntCC::SignedLessThan => sx < sy,
        IntCC::SignedLessThanOrEqual => sx <= sy,
        IntCC::SignedGreaterThan => sx > sy,
        IntCC::SignedGreaterThanOrEqual => sx >= sy,
    })
}

/// Move each constant that takes more than one instruction to build out of
/// the loops it is used in, to the block before the outermost one. The
/// e-graph rematerializes constants where they are used, so a `% 3` in a loop
/// rebuilds its 64-bit magic number on every iteration.
pub(crate) fn hoist_constants(func: &mut Function, domtree: &DominatorTree, loops: &LoopAnalysis) {
    let mut moves = Vec::new();
    for block in func.layout.blocks() {
        let Some(mut lp) = loops.innermost_loop(block) else {
            continue;
        };
        while let Some(parent) = loops.loop_parent(lp) {
            lp = parent;
        }
        let Some(target) = domtree.idom(loops.loop_header(lp)) else {
            continue;
        };
        for inst in func.layout.block_insts(block) {
            if let InstructionData::UnaryImm {
                opcode: Opcode::Iconst,
                imm,
            } = func.dfg.insts[inst]
            {
                let ty = func.dfg.value_type(func.dfg.first_result(inst));
                if ty.bits() == 64 && pieces(imm.bits() as u64) > 0 {
                    moves.push((inst, target, ty, imm.bits()));
                }
            }
        }
    }
    let mut placed: FxHashMap<(Block, Type, i64), Value> = FxHashMap::default();
    for (inst, target, ty, bits) in moves {
        let result = func.dfg.first_result(inst);
        func.layout.remove_inst(inst);
        if let Some(&value) = placed.get(&(target, ty, bits)) {
            func.dfg.clear_results(inst);
            func.dfg.change_to_alias(result, value);
            continue;
        }
        let Some(last) = func.layout.last_inst(target) else {
            continue;
        };
        func.layout.insert_inst(inst, last);
        placed.insert((target, ty, bits), result);
    }
}

/// How many instructions a 64-bit constant takes on aarch64: one per 16-bit
/// piece that is not all zeros (or all ones, built from the inverse).
fn pieces(bits: u64) -> usize {
    let chunks = (0..4).map(|at| (bits >> (16 * at)) & 0xffff);
    let zeros = chunks.clone().filter(|&chunk| chunk != 0).count();
    let ones = chunks.filter(|&chunk| chunk != 0xffff).count();
    zeros.min(ones).max(1)
}

/// Send each edge into a block that only tests its parameters straight to
/// the side the test takes for that edge's arguments, when they decide it:
/// `&&`, `||` and a `match` on an `Option` just built pass a constant into a
/// join only to branch on it again. Returns whether any edge moved.
pub(crate) fn thread_jumps(func: &mut Function) -> bool {
    // The blocks each value is used in.
    let mut users: FxHashMap<Value, Vec<Block>> = FxHashMap::default();
    let mut succs: FxHashMap<Block, Vec<Block>> = FxHashMap::default();
    let mut preds: FxHashMap<Block, Vec<Inst>> = FxHashMap::default();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            let mut note = |value: Value| {
                let list = users.entry(func.dfg.resolve_aliases(value)).or_default();
                if list.last() != Some(&block) {
                    list.push(block);
                }
            };
            for &arg in func.dfg.inst_args(inst) {
                note(arg);
            }
            for call in func.dfg.insts[inst]
                .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
            {
                for arg in call.args(&func.dfg.value_lists) {
                    if let Some(value) = arg.as_value() {
                        note(value);
                    }
                }
                let target = call.block(&func.dfg.value_lists);
                succs.entry(block).or_default().push(target);
                let entry = preds.entry(target).or_default();
                if !entry.contains(&inst) {
                    entry.push(inst);
                }
            }
        }
    }
    let mut changed = false;
    let blocks: Vec<Block> = func.layout.blocks().collect();
    for &block in &blocks {
        if func.dfg.num_block_params(block) == 0 {
            continue;
        }
        let Some(branch) = func.layout.last_inst(block) else {
            continue;
        };
        let InstructionData::Brif {
            arg: test,
            blocks: [then, otherwise],
            ..
        } = func.dfg.insts[branch]
        else {
            continue;
        };
        // Only pure tests, which the moved edges can skip.
        let pure = func.layout.block_insts(block).all(|inst| {
            inst == branch
                || matches!(
                    func.dfg.insts[inst].opcode(),
                    Opcode::Iconst
                        | Opcode::Icmp
                        | Opcode::Iadd
                        | Opcode::Isub
                        | Opcode::Ishl
                        | Opcode::Ushr
                        | Opcode::Uextend
                        | Opcode::Sextend
                        | Opcode::Ireduce
                        | Opcode::Band
                        | Opcode::Bor
                        | Opcode::Bxor
                        | Opcode::Bnot
                )
        });
        if !pure {
            continue;
        }
        let params: Vec<Value> = func.dfg.block_params(block).to_vec();
        // The values the block defines, and where else they are used.
        let mut own: FxHashSet<Value> = params.iter().copied().collect();
        for inst in func.layout.block_insts(block) {
            own.extend(func.dfg.inst_results(inst).iter().copied());
        }
        let mut used_in: FxHashSet<Block> = FxHashSet::default();
        for value in &own {
            for &user in users.get(value).map_or(&[][..], Vec::as_slice) {
                if user != block {
                    used_in.insert(user);
                }
            }
        }
        let pool = &func.dfg.value_lists;
        let targets = [
            (then.block(pool), then.args(pool).collect::<Vec<_>>()),
            (
                otherwise.block(pool),
                otherwise.args(pool).collect::<Vec<_>>(),
            ),
        ];
        let mut safe: [Option<bool>; 2] = [None, None];
        for &pred in preds.get(&block).map_or(&[][..], Vec::as_slice) {
            if pred == branch
                || !matches!(
                    func.dfg.insts[pred],
                    InstructionData::Jump { .. } | InstructionData::Brif { .. }
                )
            {
                continue;
            }
            let count = func.dfg.insts[pred]
                .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
                .len();
            for at in 0..count {
                let call = func.dfg.insts[pred]
                    .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)[at];
                if call.block(&func.dfg.value_lists) != block {
                    continue;
                }
                let Some(args) = call
                    .args(&func.dfg.value_lists)
                    .map(|arg| arg.as_value())
                    .collect::<Option<Vec<Value>>>()
                else {
                    continue;
                };
                let given: Vec<(Value, Value)> = params.iter().copied().zip(args).collect();
                let Some(known) = constant_given(func, test, &given, 0) else {
                    continue;
                };
                let side = usize::from(known == 0);
                let (target, target_args) = &targets[side];
                if *target == block {
                    continue;
                }
                if *safe[side].get_or_insert_with(|| exposed(block, &used_in, &succs, *target)) {
                    continue;
                }
                // A parameter becomes the edge's argument; any other value
                // the block defines is not available on the new edge.
                let Some(new_args) = target_args
                    .iter()
                    .map(|arg| {
                        let value = func.dfg.resolve_aliases(arg.as_value()?);
                        match given.iter().find(|(param, _)| *param == value) {
                            Some(&(_, arg)) => Some(BlockArg::Value(arg)),
                            None if own.contains(&value) => None,
                            None => Some(BlockArg::Value(value)),
                        }
                    })
                    .collect::<Option<Vec<BlockArg>>>()
                else {
                    continue;
                };
                let dfg = &mut func.dfg;
                let fresh = BlockCall::new(*target, new_args, &mut dfg.value_lists);
                dfg.insts[pred]
                    .branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)[at] =
                    fresh;
                // Later checks walk the new edge too.
                if let Some(from) = func.layout.inst_block(pred) {
                    succs.entry(from).or_default().push(*target);
                }
                changed = true;
            }
        }
    }
    changed
}

/// Whether a block in `used_in`, which uses values `block` defines, is
/// reachable from `target` without passing `block`, which then would no
/// longer dominate it.
fn exposed(
    block: Block,
    used_in: &FxHashSet<Block>,
    succs: &FxHashMap<Block, Vec<Block>>,
    target: Block,
) -> bool {
    if used_in.is_empty() {
        return false;
    }
    let mut seen = FxHashSet::default();
    let mut work = vec![target];
    while let Some(at) = work.pop() {
        if at == block || !seen.insert(at) {
            continue;
        }
        if used_in.contains(&at) || seen.len() > 512 {
            return true;
        }
        work.extend(succs.get(&at).map_or(&[][..], Vec::as_slice));
    }
    false
}

/// Merge each block entered only by an argument-free jump into the block
/// that jumps, so the chains inlining leaves are one block and the tests at
/// their ends are next to the values they test.
pub(crate) fn merge_blocks(func: &mut Function) {
    let Some(entry) = func.layout.entry_block() else {
        return;
    };
    let mut incoming: FxHashMap<Block, usize> = FxHashMap::default();
    for block in func.layout.blocks() {
        if let Some(last) = func.layout.last_inst(block) {
            for call in func.dfg.insts[last]
                .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
            {
                *incoming
                    .entry(call.block(&func.dfg.value_lists))
                    .or_default() += 1;
            }
        }
    }
    let blocks: Vec<Block> = func.layout.blocks().collect();
    for block in blocks {
        if !func.layout.is_block_inserted(block) {
            continue;
        }
        while let Some(last) = func.layout.last_inst(block) {
            let InstructionData::Jump { destination, .. } = func.dfg.insts[last] else {
                break;
            };
            let next = destination.block(&func.dfg.value_lists);
            if next == block
                || next == entry
                || destination.len(&func.dfg.value_lists) != 0
                || func.dfg.num_block_params(next) != 0
                || incoming.get(&next) != Some(&1)
                || func.layout.is_cold(next) != func.layout.is_cold(block)
            {
                break;
            }
            func.layout.remove_inst(last);
            while let Some(inst) = func.layout.first_inst(next) {
                func.layout.remove_inst(inst);
                func.layout.append_inst(inst, block);
            }
            func.layout.remove_block(next);
        }
    }
}
