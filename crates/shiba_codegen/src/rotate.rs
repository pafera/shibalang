//! Loop rotation: a `while` loop tests at its top and jumps back at its
//! bottom, two branches an iteration. Copying the test to the end of each
//! back edge leaves one conditional branch an iteration.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::dominator_tree::DominatorTree;
use cranelift_codegen::flowgraph::ControlFlowGraph;
use cranelift_codegen::ir::{
    Block, BlockArg, BlockCall, Function, Inst, InstructionData, Opcode, Value,
};
use rustc_hash::FxHashMap;

/// The most instructions a loop test may have to be copied.
const MAX_TEST: usize = 8;

/// Rotate every loop whose header only tests and branches. Returns whether
/// any changed.
pub(crate) fn run(func: &mut Function) -> bool {
    // Every use names a value itself, so the maps below see each use.
    func.dfg.resolve_all_aliases();
    let mut changed = false;
    let blocks: Vec<Block> = func.layout.blocks().collect();
    let mut cfg = ControlFlowGraph::with_function(func);
    let mut domtree = DominatorTree::with_function(func, &cfg);
    for header in blocks {
        if rotate(func, &cfg, &domtree, header) {
            changed = true;
            cfg.compute(func);
            domtree.compute(func, &cfg);
        }
    }
    changed
}

fn rotate(
    func: &mut Function,
    cfg: &ControlFlowGraph,
    domtree: &DominatorTree,
    header: Block,
) -> bool {
    let Some(entry) = func.layout.entry_block() else {
        return false;
    };
    let Some(branch) = func.layout.last_inst(header) else {
        return false;
    };
    let InstructionData::Brif {
        arg: test,
        blocks: [then, otherwise],
        ..
    } = func.dfg.insts[branch]
    else {
        return false;
    };
    let body = then.block(&func.dfg.value_lists);
    let exit = otherwise.block(&func.dfg.value_lists);
    if body == exit || body == header || exit == header || body == entry || exit == entry {
        return false;
    }
    if !domtree.is_reachable(header) {
        return false;
    }
    // The test: pure instructions only, few of them.
    let test_insts: Vec<Inst> = func
        .layout
        .block_insts(header)
        .filter(|&inst| inst != branch)
        .collect();
    if test_insts.len() > MAX_TEST
        || !test_insts.iter().all(|&inst| {
            let opcode = func.dfg.insts[inst].opcode();
            !(opcode.can_load()
                || opcode.can_store()
                || opcode.is_call()
                || opcode.is_branch()
                || opcode.other_side_effects()
                || opcode.can_trap())
        })
    {
        return false;
    }
    // The back edges: plain jumps from blocks inside the loop.
    let mut back = Vec::new();
    for pred in cfg.pred_iter(header) {
        if domtree.dominates(header, pred.block, &func.layout) {
            let InstructionData::Jump { destination, .. } = func.dfg.insts[pred.inst] else {
                return false;
            };
            if destination
                .args(&func.dfg.value_lists)
                .any(|arg| arg.as_value().is_none())
            {
                return false;
            }
            back.push(pred.inst);
        }
    }
    if back.is_empty() {
        return false;
    }
    // The body and the exit are entered from the header only.
    for block in [body, exit] {
        let mut preds = cfg.pred_iter(block);
        match (preds.next(), preds.next()) {
            (Some(pred), None) if pred.inst == branch => {}
            _ => return false,
        }
    }
    // The values the header defines that are used elsewhere: each becomes a
    // parameter of the body and of the exit.
    let mut own: Vec<Value> = func.dfg.block_params(header).to_vec();
    for &inst in &test_insts {
        own.extend(func.dfg.inst_results(inst).iter().copied());
    }
    let mut outside: Vec<Value> = Vec::new();
    let mut users: Vec<Inst> = Vec::new();
    for block in func.layout.blocks() {
        if block == header {
            continue;
        }
        let in_body = domtree.dominates(body, block, &func.layout);
        let in_exit = domtree.dominates(exit, block, &func.layout);
        for inst in func.layout.block_insts(block) {
            let mut uses = false;
            let mut values = Vec::new();
            collect_values(func, inst, &mut values);
            for value in values {
                if own.contains(&value) {
                    uses = true;
                    if !outside.contains(&value) {
                        outside.push(value);
                    }
                }
            }
            if uses {
                // Dead code may use them from elsewhere; leave such loops.
                if !in_body && !in_exit {
                    return false;
                }
                users.push(inst);
            }
        }
    }
    let mut to_body: FxHashMap<Value, Value> = FxHashMap::default();
    let mut to_exit: FxHashMap<Value, Value> = FxHashMap::default();
    for &value in &outside {
        let ty = func.dfg.value_type(value);
        to_body.insert(value, func.dfg.append_block_param(body, ty));
        to_exit.insert(value, func.dfg.append_block_param(exit, ty));
    }
    for inst in users {
        let Some(block) = func.layout.inst_block(inst) else {
            continue;
        };
        let map = if domtree.dominates(body, block, &func.layout) {
            &to_body
        } else {
            &to_exit
        };
        let dfg = &mut func.dfg;
        dfg.insts[inst].map_values(
            &mut dfg.value_lists,
            &mut dfg.jump_tables,
            &mut dfg.exception_tables,
            |value| map.get(&value).copied().unwrap_or(value),
        );
    }
    // The header passes on what it defined.
    {
        let dfg = &mut func.dfg;
        for call in dfg.insts[branch]
            .branch_destination_mut(&mut dfg.jump_tables, &mut dfg.exception_tables)
        {
            call.extend(
                outside.iter().map(|&value| BlockArg::Value(value)),
                &mut dfg.value_lists,
            );
        }
    }
    // Each back edge runs a copy of the test and branches itself.
    let params: Vec<Value> = func.dfg.block_params(header).to_vec();
    for jump in back {
        let InstructionData::Jump { destination, .. } = func.dfg.insts[jump] else {
            continue;
        };
        let args: Vec<Value> = destination
            .args(&func.dfg.value_lists)
            .filter_map(|arg| arg.as_value())
            .collect();
        let mut copies: FxHashMap<Value, Value> = params.iter().copied().zip(args).collect();
        let mut pos = FuncCursor::new(func).at_inst(jump);
        for &inst in &test_insts {
            let copy = pos.func.dfg.clone_inst(inst);
            let dfg = &mut pos.func.dfg;
            dfg.insts[copy].map_values(
                &mut dfg.value_lists,
                &mut dfg.jump_tables,
                &mut dfg.exception_tables,
                |value| copies.get(&value).copied().unwrap_or(value),
            );
            for (&old, &new) in pos
                .func
                .dfg
                .inst_results(inst)
                .iter()
                .zip(pos.func.dfg.inst_results(copy))
            {
                copies.insert(old, new);
            }
            pos.insert_inst(copy);
        }
        let get = |value: Value| copies.get(&value).copied().unwrap_or(value);
        let dfg = &mut func.dfg;
        let branch_data = dfg.insts[branch];
        let InstructionData::Brif {
            blocks: [then, otherwise],
            ..
        } = branch_data
        else {
            unreachable!("the header ends with a brif");
        };
        let then_args: Vec<BlockArg> = then
            .args(&dfg.value_lists)
            .map(|arg| arg.map_value(&get))
            .collect();
        let otherwise_args: Vec<BlockArg> = otherwise
            .args(&dfg.value_lists)
            .map(|arg| arg.map_value(&get))
            .collect();
        let then = BlockCall::new(body, then_args, &mut dfg.value_lists);
        let otherwise = BlockCall::new(exit, otherwise_args, &mut dfg.value_lists);
        dfg.insts[jump] = InstructionData::Brif {
            opcode: Opcode::Brif,
            arg: get(test),
            blocks: [then, otherwise],
        };
    }
    true
}

/// Every value `inst` uses.
fn collect_values(func: &Function, inst: Inst, out: &mut Vec<Value>) {
    let dfg = &func.dfg;
    out.extend_from_slice(dfg.inst_args(inst));
    for call in dfg.insts[inst].branch_destination(&dfg.jump_tables, &dfg.exception_tables) {
        out.extend(call.args(&dfg.value_lists).filter_map(|arg| arg.as_value()));
    }
}
