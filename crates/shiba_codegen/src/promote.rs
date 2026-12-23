//! Promoting stack slots whose address never escapes to SSA values, in
//! optimized builds after inlining.
//!
//! The backend keeps every aggregate in a stack slot and moves it word by
//! word, so an `Option<usize>` or a `Vec` local lives in memory even once all
//! the code touching it is inlined. A slot qualifies when its address is only
//! offset by constants and used as the address of loads and stores that each
//! stay within one 8-byte word. Each word becomes a variable: a store merges
//! its bytes in, a load shifts them out, and every join gets a parameter per
//! word, which `remove_constant_phis` then prunes.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{
    types, Block, Function, Inst, InstBuilder, InstructionData, Opcode, StackSlot, Type, Value,
    ValueDef,
};
use rustc_hash::{FxHashMap, FxHashSet};

/// The largest slot promoted, in bytes.
const MAX_SLOT: u32 = 256;

/// The most block parameters the pass may add, which bounds its work.
const MAX_PARAMS: usize = 100_000;

/// One access: the slot, the byte offset in it, the bytes in memory, and the
/// type of the value loaded or stored.
#[derive(Clone, Copy)]
struct Access {
    slot: StackSlot,
    offset: u32,
    mem: Type,
}

/// Promote what qualifies in `func`. Returns whether anything changed.
pub(crate) fn run(func: &mut Function) -> bool {
    let Some(entry) = func.layout.entry_block() else {
        return false;
    };
    let mut ok: Vec<bool> = func
        .sized_stack_slots
        .values()
        .map(|data| data.size <= MAX_SLOT)
        .collect();
    if !ok.iter().any(|&good| good) {
        return false;
    }
    // Every access, and which slots an unknown use of their address rules out.
    let mut accesses: FxHashMap<Inst, Access> = FxHashMap::default();
    for block in func.layout.blocks() {
        for inst in func.layout.block_insts(block) {
            let data = &func.dfg.insts[inst];
            let (addr, offset, mem, stored) = match *data {
                InstructionData::Load {
                    opcode,
                    arg,
                    offset,
                    ..
                } => {
                    let result = func.dfg.value_type(func.dfg.first_result(inst));
                    let mem = match opcode {
                        Opcode::Load => result,
                        Opcode::Uload8 | Opcode::Sload8 => types::I8,
                        Opcode::Uload16 | Opcode::Sload16 => types::I16,
                        Opcode::Uload32 | Opcode::Sload32 => types::I32,
                        _ => types::INVALID,
                    };
                    (arg, i64::from(offset), mem, None)
                }
                InstructionData::Store {
                    opcode,
                    args: [value, addr],
                    offset,
                    ..
                } => {
                    let mem = match opcode {
                        Opcode::Store => func.dfg.value_type(value),
                        Opcode::Istore8 => types::I8,
                        Opcode::Istore16 => types::I16,
                        Opcode::Istore32 => types::I32,
                        _ => types::INVALID,
                    };
                    (addr, i64::from(offset), mem, Some(value))
                }
                _ => {
                    // Deriving an address by a constant is not a use; any
                    // other use of one lets it escape.
                    if derived(func, inst).is_none() {
                        for arg in func.dfg.inst_values(inst) {
                            if let Some((slot, _)) = address(func, arg) {
                                ok[slot.as_u32() as usize] = false;
                            }
                        }
                    }
                    continue;
                }
            };
            if let Some((slot, _)) = stored.and_then(|value| address(func, value)) {
                ok[slot.as_u32() as usize] = false;
            }
            let Some((slot, base)) = address(func, addr) else {
                continue;
            };
            let index = slot.as_u32() as usize;
            let at = base + offset;
            let size = i64::from(mem.bytes());
            let fits = matches!(
                mem,
                types::I8 | types::I16 | types::I32 | types::I64 | types::F32 | types::F64
            ) && at >= 0
                && at + size <= i64::from(func.sized_stack_slots[slot].size)
                && at / 8 == (at + size - 1) / 8;
            if !fits || !ok[index] {
                ok[index] = false;
                continue;
            }
            accesses.insert(
                inst,
                Access {
                    slot,
                    offset: at as u32,
                    mem,
                },
            );
        }
    }
    accesses.retain(|_, access| ok[access.slot.as_u32() as usize]);
    if accesses.is_empty() {
        return false;
    }
    // One variable per 8-byte word of each promoted slot.
    let mut first_var = vec![usize::MAX; ok.len()];
    let mut vars = 0;
    for (slot, data) in &func.sized_stack_slots {
        let index = slot.as_u32() as usize;
        if ok[index] {
            first_var[index] = vars;
            vars += data.size.div_ceil(8) as usize;
        }
    }
    let cfg = ControlFlowGraph::with_function(func);
    let blocks: Vec<Block> = func.layout.blocks().collect();
    let mut joins = Vec::new();
    for &block in &blocks {
        let preds: Vec<_> = cfg.pred_iter(block).collect();
        if block == entry && !preds.is_empty() {
            return false;
        }
        if preds.len() >= 2 {
            for pred in &preds {
                if !matches!(
                    func.dfg.insts[pred.inst],
                    InstructionData::Jump { .. }
                        | InstructionData::Brif { .. }
                        | InstructionData::BranchTable { .. }
                ) {
                    return false;
                }
            }
            joins.push(block);
        }
    }
    if joins.len().saturating_mul(vars) > MAX_PARAMS {
        return false;
    }
    let var_of =
        |access: &Access| first_var[access.slot.as_u32() as usize] + access.offset as usize / 8;

    // Values at the start of each block: parameters at joins, zero in the
    // entry block (the slot is uninitialized there).
    let zero = {
        let first = func.layout.first_inst(entry);
        let mut pos = FuncCursor::new(func);
        match first {
            Some(inst) => pos.goto_inst(inst),
            None => pos.goto_bottom(entry),
        }
        pos.ins().iconst(types::I64, 0)
    };
    let mut start: FxHashMap<Block, Vec<Value>> = FxHashMap::default();
    for &join in &joins {
        let params = (0..vars)
            .map(|_| func.dfg.append_block_param(join, types::I64))
            .collect();
        start.insert(join, params);
    }
    let mut order = reverse_postorder(func, entry);
    let mut in_order = vec![false; func.dfg.num_blocks()];
    for &block in &order {
        in_order[block.as_u32() as usize] = true;
    }
    order.extend(
        blocks
            .iter()
            .copied()
            .filter(|block| !in_order[block.as_u32() as usize]),
    );
    let mut end: FxHashMap<Block, Vec<Value>> = FxHashMap::default();
    for &block in &order {
        // A single predecessor comes first unless the block is unreachable.
        let mut cur = match start.get(&block) {
            Some(values) => values.clone(),
            None => cfg
                .pred_iter(block)
                .next()
                .and_then(|pred| end.get(&pred.block).cloned())
                .unwrap_or_else(|| vec![zero; vars]),
        };
        let insts: Vec<_> = func.layout.block_insts(block).collect();
        for inst in insts {
            let Some(access) = accesses.get(&inst).copied() else {
                continue;
            };
            let var = var_of(&access);
            let shift = i64::from(access.offset % 8) * 8;
            let mut pos = FuncCursor::new(func).at_inst(inst);
            let opcode = pos.func.dfg.insts[inst].opcode();
            if opcode.can_load() {
                let result = pos.func.dfg.first_result(inst);
                let ty = pos.func.dfg.value_type(result);
                let mut word = cur[var];
                if shift > 0 {
                    word = pos.ins().ushr_imm_u(word, shift);
                }
                let int = int_of(access.mem);
                if int != types::I64 {
                    word = pos.ins().ireduce(int, word);
                }
                let value = match opcode {
                    Opcode::Load if access.mem.is_float() => pos.ins().bitcast(
                        access.mem,
                        cranelift_codegen::ir::MemFlagsData::new(),
                        word,
                    ),
                    Opcode::Load => word,
                    Opcode::Sload8 | Opcode::Sload16 | Opcode::Sload32 => {
                        pos.ins().sextend(ty, word)
                    }
                    _ => pos.ins().uextend(ty, word),
                };
                pos.func.dfg.clear_results(inst);
                pos.func.dfg.change_to_alias(result, value);
            } else {
                let InstructionData::Store {
                    args: [value, _], ..
                } = pos.func.dfg.insts[inst]
                else {
                    unreachable!("an access is a load or a store");
                };
                let mut bits = value;
                let ty = pos.func.dfg.value_type(value);
                if ty.is_float() {
                    bits = pos.ins().bitcast(
                        int_of(ty),
                        cranelift_codegen::ir::MemFlagsData::new(),
                        bits,
                    );
                }
                let int = int_of(access.mem);
                if pos.func.dfg.value_type(bits) != int {
                    bits = pos.ins().ireduce(int, bits);
                }
                if int != types::I64 {
                    bits = pos.ins().uextend(types::I64, bits);
                }
                cur[var] = if int == types::I64 {
                    bits
                } else {
                    let mask = ((1u64 << int.bits()) - 1) << shift;
                    let kept = pos.ins().band_imm_s(cur[var], !mask as i64);
                    if shift > 0 {
                        bits = pos.ins().ishl_imm_u(bits, shift);
                    }
                    pos.ins().bor(kept, bits)
                };
            }
            // An unwind table reads a keyed slot: its stores stay.
            if !(opcode.can_store() && func.sized_stack_slots[access.slot].key.is_some()) {
                func.layout.remove_inst(inst);
            }
        }
        end.insert(block, cur);
    }
    for &join in &joins {
        let mut seen = Vec::new();
        for pred in cfg.pred_iter(join) {
            if seen.contains(&pred.inst) {
                continue;
            }
            seen.push(pred.inst);
            let values = end[&pred.block].clone();
            let dfg = &mut func.dfg;
            for call in dfg.insts[pred.inst]
                .branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)
            {
                if call.block(&dfg.value_lists) == join {
                    call.extend(values.iter().copied(), &mut dfg.value_lists);
                }
            }
        }
    }
    let keyed: FxHashSet<StackSlot> = func
        .sized_stack_slots
        .iter()
        .filter(|(slot, data)| data.key.is_some() && ok[slot.as_u32() as usize])
        .map(|(slot, _)| slot)
        .collect();
    if !keyed.is_empty() {
        trim_keyed(func, &keyed);
    }
    true
}

/// Only an unwind table reads a promoted keyed slot, and only under a
/// call. Drop each store to one that a later store in its block overwrites
/// before a call, that a return follows, or that writes the constant the
/// slot already holds.
fn trim_keyed(func: &mut Function, keyed: &FxHashSet<StackSlot>) {
    type Key = (StackSlot, i64, i64);
    let blocks: Vec<Block> = func.layout.blocks().collect();
    for block in blocks {
        let mut pending: FxHashMap<Key, Inst> = FxHashMap::default();
        let mut known: FxHashMap<Key, i64> = FxHashMap::default();
        let insts: Vec<Inst> = func.layout.block_insts(block).collect();
        for inst in insts {
            let opcode = func.dfg.insts[inst].opcode();
            if opcode.is_call() {
                pending.clear();
                continue;
            }
            if opcode.is_return() {
                for (_, dead) in pending.drain() {
                    func.layout.remove_inst(dead);
                }
                continue;
            }
            let (slot, at, value) = match func.dfg.insts[inst] {
                InstructionData::Store {
                    args: [value, addr],
                    offset,
                    ..
                } => match address(func, addr) {
                    Some((slot, base)) => (slot, base + i64::from(offset), value),
                    None => continue,
                },
                _ => continue,
            };
            if !keyed.contains(&slot) {
                continue;
            }
            let size = i64::from(match opcode {
                Opcode::Istore8 => 1,
                Opcode::Istore16 => 2,
                Opcode::Istore32 => 4,
                _ => func.dfg.value_type(value).bytes(),
            });
            let key = (slot, at, size);
            let constant = iconst(func, func.dfg.resolve_aliases(value));
            if constant.is_some() && known.get(&key).copied() == constant {
                func.layout.remove_inst(inst);
                continue;
            }
            let overlaps = |other: &Key| {
                other.0 == slot && other != &key && other.1 < at + size && at < other.1 + other.2
            };
            pending.retain(|other, _| !overlaps(other));
            known.retain(|other, _| !overlaps(other));
            if let Some(dead) = pending.insert(key, inst) {
                func.layout.remove_inst(dead);
            }
            match constant {
                Some(bits) => known.insert(key, bits),
                None => known.remove(&key),
            };
        }
    }
}

/// The integer type as wide as `ty`.
fn int_of(ty: Type) -> Type {
    match ty {
        types::F32 => types::I32,
        types::F64 => types::I64,
        ty => ty,
    }
}

/// The slot and offset `value` addresses, if it is a stack slot's address
/// plus constants.
fn address(func: &Function, value: Value) -> Option<(StackSlot, i64)> {
    let mut value = func.dfg.resolve_aliases(value);
    let mut offset = 0i64;
    for _ in 0..64 {
        let ValueDef::Result(inst, 0) = func.dfg.value_def(value) else {
            return None;
        };
        if let InstructionData::StackAddr {
            opcode: Opcode::StackAddr,
            stack_slot,
            offset: at,
        } = func.dfg.insts[inst]
        {
            return Some((stack_slot, offset.checked_add(i64::from(at))?));
        }
        let (base, by) = derived(func, inst)?;
        offset = offset.checked_add(by)?;
        value = base;
    }
    None
}

/// The value `inst` adds a constant to, and the constant.
fn derived(func: &Function, inst: Inst) -> Option<(Value, i64)> {
    match func.dfg.insts[inst] {
        InstructionData::Binary {
            opcode: Opcode::Iadd,
            args: [a, b],
        } => {
            let (a, b) = (func.dfg.resolve_aliases(a), func.dfg.resolve_aliases(b));
            if let Some(imm) = iconst(func, b) {
                Some((a, imm))
            } else {
                iconst(func, a).map(|imm| (b, imm))
            }
        }
        _ => None,
    }
}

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

/// The blocks reachable from `entry`, each after its dominators.
fn reverse_postorder(func: &Function, entry: Block) -> Vec<Block> {
    let mut seen = vec![false; func.dfg.num_blocks()];
    let mut post = Vec::new();
    let mut stack: Vec<(Block, Vec<Block>)> = vec![(entry, successors(func, entry))];
    seen[entry.as_u32() as usize] = true;
    while let Some((block, next)) = stack.last_mut() {
        if let Some(succ) = next.pop() {
            if !seen[succ.as_u32() as usize] {
                seen[succ.as_u32() as usize] = true;
                let succs = successors(func, succ);
                stack.push((succ, succs));
            }
        } else {
            post.push(*block);
            stack.pop();
        }
    }
    post.reverse();
    post
}

fn successors(func: &Function, block: Block) -> Vec<Block> {
    let mut out = Vec::new();
    if let Some(last) = func.layout.last_inst(block) {
        for call in func.dfg.insts[last]
            .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
        {
            out.push(call.block(&func.dfg.value_lists));
        }
    }
    out
}

/// Remove each block parameter that every incoming edge passes the same
/// value for (or the parameter itself), until none is left. Unlike
/// `remove_constant_phis`, a parameter fed one other parameter goes too.
pub(crate) fn remove_trivial_params(func: &mut Function) {
    let cfg = ControlFlowGraph::with_function(func);
    let blocks: Vec<Block> = func.layout.blocks().collect();
    let mut preds: FxHashMap<Block, Vec<Inst>> = FxHashMap::default();
    for &block in &blocks {
        let mut insts: Vec<Inst> = cfg.pred_iter(block).map(|pred| pred.inst).collect();
        insts.sort_unstable();
        insts.dedup();
        // Arguments of other branches are not all plain values.
        let plain = insts.iter().all(|&inst| {
            matches!(
                func.dfg.insts[inst],
                InstructionData::Jump { .. } | InstructionData::Brif { .. }
            )
        });
        if plain && !insts.is_empty() {
            preds.insert(block, insts);
        }
    }
    let mut changed = true;
    while changed {
        changed = false;
        for &block in &blocks {
            let Some(insts) = preds.get(&block) else {
                continue;
            };
            let mut index = func.dfg.num_block_params(block);
            while index > 0 {
                index -= 1;
                let param = func.dfg.block_params(block)[index];
                let Some(value) = same_arg(func, insts, block, index, param) else {
                    continue;
                };
                for &inst in insts {
                    let dfg = &mut func.dfg;
                    for call in dfg.insts[inst]
                        .branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)
                    {
                        if call.block(&dfg.value_lists) == block {
                            call.remove(index, &mut dfg.value_lists);
                        }
                    }
                }
                func.dfg.remove_block_param(param);
                func.dfg.change_to_alias(param, value);
                changed = true;
            }
        }
    }
}

/// The one value other than `param` that the branches `insts` pass to
/// parameter `index` of `block`, if there is exactly one.
fn same_arg(
    func: &Function,
    insts: &[Inst],
    block: Block,
    index: usize,
    param: Value,
) -> Option<Value> {
    let mut same = None;
    for &inst in insts {
        for call in func.dfg.insts[inst]
            .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
        {
            if call.block(&func.dfg.value_lists) != block {
                continue;
            }
            let arg = call.args(&func.dfg.value_lists).nth(index)?.as_value()?;
            let arg = func.dfg.resolve_aliases(arg);
            if arg == param || same == Some(arg) {
                continue;
            }
            if same.is_some() {
                return None;
            }
            same = Some(arg);
        }
    }
    same
}

/// Remove the block parameters nothing reads but the branches into other
/// unread parameters: what promotion leaves for words read on one path only.
pub(crate) fn remove_dead_params(func: &mut Function) {
    let cfg = ControlFlowGraph::with_function(func);
    let blocks: Vec<Block> = func.layout.blocks().collect();
    let mut live: FxHashSet<Value> = FxHashSet::default();
    // Branch arguments by the parameter they feed.
    let mut feeds: FxHashMap<Value, Vec<Value>> = FxHashMap::default();
    for &block in &blocks {
        for inst in func.layout.block_insts(block) {
            for &arg in func.dfg.inst_args(inst) {
                live.insert(func.dfg.resolve_aliases(arg));
            }
            for call in func.dfg.insts[inst]
                .branch_destination(&func.dfg.jump_tables, &func.dfg.exception_tables)
            {
                let target = call.block(&func.dfg.value_lists);
                let params = func.dfg.block_params(target);
                for (at, arg) in call.args(&func.dfg.value_lists).enumerate() {
                    if let (Some(value), Some(&param)) = (arg.as_value(), params.get(at)) {
                        feeds
                            .entry(param)
                            .or_default()
                            .push(func.dfg.resolve_aliases(value));
                    }
                }
            }
        }
    }
    // Only blocks entered by plain jumps and branches lose parameters.
    let removable = |func: &Function, block: Block| {
        let mut preds = cfg.pred_iter(block).peekable();
        preds.peek().is_some()
            && preds.all(|pred| {
                matches!(
                    func.dfg.insts[pred.inst],
                    InstructionData::Jump { .. } | InstructionData::Brif { .. }
                )
            })
    };
    for &block in &blocks {
        if !removable(func, block) {
            live.extend(func.dfg.block_params(block).iter().copied());
        }
    }
    let mut work: Vec<Value> = live.iter().copied().collect();
    while let Some(value) = work.pop() {
        if let Some(args) = feeds.get(&value) {
            for &arg in args {
                if live.insert(arg) {
                    work.push(arg);
                }
            }
        }
    }
    for &block in &blocks {
        if !removable(func, block) {
            continue;
        }
        let preds: Vec<Inst> = cfg.pred_iter(block).map(|pred| pred.inst).collect();
        let mut index = func.dfg.num_block_params(block);
        while index > 0 {
            index -= 1;
            let param = func.dfg.block_params(block)[index];
            if live.contains(&param) {
                continue;
            }
            let mut done = Vec::new();
            for &inst in &preds {
                if done.contains(&inst) {
                    continue;
                }
                done.push(inst);
                let dfg = &mut func.dfg;
                for call in dfg.insts[inst]
                    .branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)
                {
                    if call.block(&dfg.value_lists) == block {
                        call.remove(index, &mut dfg.value_lists);
                    }
                }
            }
            func.dfg.remove_block_param(param);
        }
    }
}
