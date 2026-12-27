//! The frames' unwind tables. A function whose frame holds values a
//! panic must drop gets one record, in a data section the runtime walks
//! (`thread.c`): for each value its frame-pointer offset, the offsets of the
//! flags saying it is live, and its drop glue. Nothing runs on the normal
//! path: the runtime finds a frame from its return address and its values
//! from its frame pointer.
//!
//! The table travels with the code through inlining: each slot holding such
//! a value carries a key naming a descriptor of its entries, with its flags
//! as slot distances, which an inlined copy keeps. A frame's record is read
//! off its slots once laid out, the latest slots (the deepest inlined
//! callee's, then the latest locals) first.

use cranelift_codegen::cursor::{Cursor, FuncCursor};
use cranelift_codegen::entity::EntityRef;
use cranelift_codegen::ir::{types, Function, InstBuilder, StackSlot, StackSlotKey};
use cranelift_codegen::MachBufferFrameLayout;
use cranelift_module::{DataDescription, FuncId, Linkage, Module};

use crate::ModuleCtx;

/// A frame offset not given (no `unless` flag).
const NONE: i32 = i32::MIN;
/// The record of a user `extern "c"` function: a panic reaching it aborts.
const BARRIER: u32 = 1 << 31;
/// The entry's slot holds a pointer to the value, not the value.
pub(crate) const INDIRECT: u32 = 1;
/// Bits 8..16 of `kind` count the link entries after an entry: each
/// loads the pointer at the place so far and adds its `place` to it.
const LINKS: u32 = 8;
/// `unless` is a flag that must be set, not clear.
pub(crate) const NEED: u32 = 2;
/// A fill: copy `size` bytes from the slot at `unless` to the place,
/// then write the flags of the set entries after the links (bits 16..24).
pub(crate) const MOVE: u32 = 4;
const SETS: u32 = 16;
/// Drop the array at the place from the live index at `unless` on,
/// `len` elements of `rest`'s first word bytes each; the second is `len`.
pub(crate) const REST: u32 = 8;
/// Where a `REST` entry's length comes from. An array's is a constant;
/// a slice's is a value, so it lives in a slot the entry reads.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Len {
    Const(u64),
    /// The slot holding it, by its distance from the anchor's.
    Slot(i32),
}
/// Bits 24..32 of `kind` count the entries after the links and sets.
const EXTRA: u32 = 24;
/// The first word of a module's table; the record count follows.
const MAGIC: u64 = 0x5348_4241_554e_5700;
/// The key of a flag's slot, which an inlined copy clears on entry.
const FLAG: u64 = 1 << 63;
/// A slot an unwind entry reads *indirectly*, by frame offset, and
/// which is therefore not an anchor. Promotion must keep its stores too, or a
/// release build's landing pad reads a stale index.
const KEEP: u64 = 1 << 62;

/// One value a slot holds, its flags by their distance in slots.
#[derive(Clone, Debug)]
pub(crate) struct Entry {
    /// The place's slot, by its distance from the anchor's.
    pub(crate) base: i32,
    pub(crate) offset: u32,
    pub(crate) flag: i32,
    pub(crate) unless: Option<i32>,
    pub(crate) kind: u32,
    /// The drop glue; none for a fill, whose word is `size`.
    pub(crate) glue: Option<FuncId>,
    pub(crate) size: u64,
    /// Offsets past each box pointer the place is reached through.
    pub(crate) links: Vec<u32>,
    /// A fill's flag writes: each flag's slot distance, its value.
    pub(crate) sets: Vec<(i32, bool)>,
    /// An array's element size and length, which a `REST` entry drops
    /// from the live index on; the index itself is the extra entry's `place`.
    /// A slice's length is a value, so it may be a slot instead.
    pub(crate) rest: Option<(u64, Len)>,
    /// The slot holding that live index.
    pub(crate) index: Option<i32>,
}

/// A record entry's last word: its glue, or a fill's size.
#[derive(Clone, Copy)]
enum Word {
    Glue(FuncId),
    Size(u64),
}

/// A function's table, laid out.
pub(crate) struct Record {
    func: FuncId,
    len: u32,
    barrier: bool,
    entries: Vec<(i32, i32, i32, u32, Word)>,
}

/// Name `slot`'s entries in its key.
pub(crate) fn anchor(
    m: &mut ModuleCtx<'_, '_>,
    func: &mut Function,
    slot: StackSlot,
    entries: Vec<Entry>,
) {
    m.unwind_descs.push(entries);
    func.sized_stack_slots[slot].key = Some(StackSlotKey::new(m.unwind_descs.len() as u64));
}

/// Whether `key` marks a flag's slot.
pub(crate) fn is_flag(key: Option<StackSlotKey>) -> bool {
    key == Some(StackSlotKey::new(FLAG))
}

/// Mark `slot` as a flag's.
pub(crate) fn flag(func: &mut Function, slot: StackSlot) {
    func.sized_stack_slots[slot].key = Some(StackSlotKey::new(FLAG));
}

/// Mark `slot` as one an unwind entry reads by frame offset. It is not
/// an anchor, so `record` skips it, but promotion keeps the stores into it.
pub(crate) fn keep(func: &mut Function, slot: StackSlot) {
    func.sized_stack_slots[slot].key = Some(StackSlotKey::new(KEEP));
}

/// Clear the flags of the callees inlined into `func`, whose slots start at
/// `from`, on entry: their code sets them only once it runs.
pub(crate) fn clear_inlined(func: &mut Function, from: usize) {
    let flags: Vec<(StackSlot, u32)> = func
        .sized_stack_slots
        .iter()
        .filter(|(slot, data)| slot.index() >= from && data.key == Some(StackSlotKey::new(FLAG)))
        .map(|(slot, data)| (slot, data.size))
        .collect();
    let Some(entry) = func.layout.entry_block() else {
        return;
    };
    let mut pos = FuncCursor::new(func);
    match pos.func.layout.first_inst(entry) {
        Some(inst) => pos.goto_inst(inst),
        None => return,
    }
    for (slot, size) in flags {
        for at in 0..size {
            let zero = pos.ins().iconst(types::I8, 0);
            pos.ins().stack_store(types::I64, zero, slot, at as i32);
        }
    }
}

/// Clear `func`'s flags before each return, in its inlinable copy: once
/// inlined, a flag left set would name a value its caller now owns.
pub(crate) fn clear_on_return(func: &mut Function) {
    let flags: Vec<(StackSlot, u32)> = func
        .sized_stack_slots
        .iter()
        .filter(|(_, data)| is_flag(data.key))
        .map(|(slot, data)| (slot, data.size))
        .collect();
    if flags.is_empty() {
        return;
    }
    let returns: Vec<_> = func
        .layout
        .blocks()
        .filter_map(|block| func.layout.last_inst(block))
        .filter(|&inst| func.dfg.insts[inst].opcode().is_return())
        .collect();
    let mut pos = FuncCursor::new(func);
    for inst in returns {
        pos.goto_inst(inst);
        for &(slot, size) in &flags {
            for at in 0..size {
                let zero = pos.ins().iconst(types::I8, 0);
                pos.ins().stack_store(types::I64, zero, slot, at as i32);
            }
        }
    }
}

/// Lay `id`'s table out from its frame, once its code is `len` bytes.
pub(crate) fn record(
    m: &mut ModuleCtx<'_, '_>,
    id: FuncId,
    len: usize,
    frame: Option<&MachBufferFrameLayout>,
) {
    let barrier = m.unwind_barriers.contains(&id);
    let Some(frame) = frame else {
        if barrier {
            m.fail("a function with an unwind table has no frame layout".to_string());
        }
        return;
    };
    let fp = i64::from(frame.frame_to_fp_offset);
    let at = |slot: usize| -> Option<i32> {
        let slot = frame.stackslots.get(StackSlot::new(slot))?;
        i32::try_from(i64::from(slot.offset) - fp).ok()
    };
    let mut entries = Vec::new();
    let slots: Vec<(StackSlot, u64)> = frame
        .stackslots
        .iter()
        .filter_map(|(slot, data)| Some((slot, data.key?.bits())))
        .filter(|&(_, key)| key != FLAG && key != KEEP)
        .collect();
    for &(slot, key) in slots.iter().rev() {
        let Some(desc) = m.unwind_descs.get(key as usize - 1) else {
            continue;
        };
        let index = slot.index() as i64;
        let near = |delta: i32| usize::try_from(index + i64::from(delta)).ok().and_then(at);
        for entry in desc {
            let unless = entry.unless.map_or(Some(NONE), near);
            let (Some(place), Some(flag), Some(unless)) =
                (near(entry.base), near(entry.flag), unless)
            else {
                m.fail("an unwind table's slot is missing from its frame".to_string());
                return;
            };
            let (Ok(links), Ok(sets), Ok(extra)) = (
                u8::try_from(entry.links.len()),
                u8::try_from(entry.sets.len()),
                u8::try_from(usize::from(entry.rest.is_some()) * 3),
            ) else {
                m.fail("an unwind table's place is too deep".to_string());
                return;
            };
            let word = entry.glue.map_or(Word::Size(entry.size), Word::Glue);
            entries.push((
                place + entry.offset as i32,
                flag,
                unless,
                entry.kind
                    | u32::from(links) << LINKS
                    | u32::from(sets) << SETS
                    | u32::from(extra) << EXTRA,
                word,
            ));
            for &link in &entry.links {
                entries.push((link as i32, 0, NONE, 0, Word::Size(0)));
            }
            for &(set, value) in &entry.sets {
                let Some(set) = near(set) else {
                    m.fail("an unwind table's flag is missing from its frame".to_string());
                    return;
                };
                entries.push((set, i32::from(value), NONE, 0, Word::Size(0)));
            }
            if let Some((size, len)) = &entry.rest {
                entries.push((0, 0, NONE, 0, Word::Size(*size)));
                // `NONE` in the length's `place` says its `size` is the
                // length; a slot there says to read the length from the frame.
                match len {
                    Len::Const(len) => entries.push((NONE, 0, NONE, 0, Word::Size(*len))),
                    Len::Slot(slot) => {
                        let Some(at) = near(*slot) else {
                            m.fail(
                                "an unwind table's length is missing from its frame".to_string(),
                            );
                            return;
                        };
                        entries.push((at, 0, NONE, 0, Word::Size(0)));
                    }
                }
                let Some(index) = entry.index.and_then(near) else {
                    m.fail("an unwind table's index is missing from its frame".to_string());
                    return;
                };
                entries.push((index, 0, NONE, 0, Word::Size(0)));
            }
        }
    }
    if entries.is_empty() && !barrier {
        return;
    }
    let Ok(len) = u32::try_from(len) else {
        m.fail("a function too large for its unwind table".to_string());
        return;
    };
    m.unwind_records.push(Record {
        func: id,
        len,
        barrier,
        entries,
    });
}

/// Define the module's table, when any function has a record.
pub(crate) fn emit(m: &mut ModuleCtx<'_, '_>) {
    let records = std::mem::take(&mut m.unwind_records);
    if records.is_empty() {
        return;
    }
    let word = m.ptr_ty.bytes() as usize;
    let mut bytes = Vec::new();
    let mut desc = DataDescription::new();
    let mut funcs: Vec<(usize, FuncId)> = Vec::new();
    bytes.extend_from_slice(&MAGIC.to_le_bytes());
    bytes.extend_from_slice(&(records.len() as u64).to_le_bytes());
    for record in &records {
        funcs.push((bytes.len(), record.func));
        bytes.extend(std::iter::repeat_n(0, word));
        bytes.extend_from_slice(&record.len.to_le_bytes());
        let count = record.entries.len() as u32 | if record.barrier { BARRIER } else { 0 };
        bytes.extend_from_slice(&count.to_le_bytes());
        for &(place, flag, unless, kind, glue) in &record.entries {
            bytes.extend_from_slice(&place.to_le_bytes());
            bytes.extend_from_slice(&flag.to_le_bytes());
            bytes.extend_from_slice(&unless.to_le_bytes());
            bytes.extend_from_slice(&kind.to_le_bytes());
            match glue {
                Word::Glue(glue) => {
                    funcs.push((bytes.len(), glue));
                    bytes.extend(std::iter::repeat_n(0, word));
                }
                Word::Size(size) => bytes.extend_from_slice(&size.to_le_bytes()[..word]),
            }
        }
    }
    desc.define(bytes.into_boxed_slice());
    desc.set_align(8);
    let section = match m.module.isa().triple().binary_format {
        target_lexicon::BinaryFormat::Macho => "__DATA,__shiba_unw,regular,no_dead_strip",
        // COFF has no `__start_`/`__stop_` symbols: the linker sorts grouped
        // sections by their `$` suffix, and the runtime brackets the records
        // with markers in `.shiba_unw$a` and `.shiba_unw$z` (docs/windows.md).
        target_lexicon::BinaryFormat::Coff => ".shiba_unw$m",
        _ => "shiba_unw",
    };
    desc.set_custom_section(section);
    for (offset, func) in funcs {
        let fref = m.module.declare_func_in_data(func, &mut desc);
        desc.write_function_addr(offset as u32, fref);
    }
    let name = format!("{}::{{unwind}}", m.package);
    let Ok(id) = m.module.declare_data(&name, Linkage::Local, true, false) else {
        m.fail(format!("cannot declare `{name}`"));
        return;
    };
    if m.module.define_data(id, &desc).is_err() {
        m.fail(format!("cannot define `{name}`"));
    }
}

/// Refer to the runtime's panic flags in an object that defines a plain-named function, which
/// foreign code may call, or a plain-named static that points at one. In a static library the
/// flags are an archive member of their own (`panic_unit` in `shiba_driver`), which a linker
/// takes only for a symbol it still misses.
/// Apple's may load the runtime, whose own are weak zeros, first: there the object defines them,
/// also weak, and the first definition counts.
pub(crate) fn name_panic_flags(m: &mut ModuleCtx<'_, '_>, unwinds: bool) {
    let exports = m
        .module
        .declarations()
        .get_functions()
        .any(|(_, function)| {
            let name = function.name.as_deref().unwrap_or(crate::ENTRY);
            function.linkage == Linkage::Export
                && name != crate::ENTRY
                && !shiba_mono::is_mangled(name)
        })
        || m.module.declarations().get_data_objects().any(|(_, data)| {
            data.linkage == Linkage::Export
                && (data.name.as_ref()).is_some_and(|name| m.calling_statics.contains(name))
        });
    if !exports {
        return;
    }
    if m.module.isa().triple().binary_format == target_lexicon::BinaryFormat::Macho {
        for (flag, value) in shiba_mono::PANIC_FLAGS.into_iter().zip([unwinds, false]) {
            let mut desc = DataDescription::new();
            desc.define(u64::from(value).to_le_bytes().into());
            desc.set_align(8);
            let id = (m.module).declare_data(flag, Linkage::Preemptible, false, false);
            if !id.is_ok_and(|id| m.module.define_data(id, &desc).is_ok()) {
                m.fail(format!("cannot define `{flag}`"));
            }
        }
        return;
    }
    let word = m.module.isa().pointer_bytes() as usize;
    let mut desc = DataDescription::new();
    desc.define(vec![0; shiba_mono::PANIC_FLAGS.len() * word].into_boxed_slice());
    desc.set_align(8);
    for (index, flag) in shiba_mono::PANIC_FLAGS.into_iter().enumerate() {
        let Ok(id) = m.module.declare_data(flag, Linkage::Import, false, false) else {
            m.fail(format!("cannot declare `{flag}`"));
            return;
        };
        let value = m.module.declare_data_in_data(id, &mut desc);
        desc.write_data_addr((index * word) as u32, value, 0);
    }
    let name = format!("{}::{{panic_flags}}", m.package);
    let id = m.module.declare_data(&name, Linkage::Local, false, false);
    if id.is_ok_and(|id| m.module.define_data(id, &desc).is_ok()) {
        return;
    }
    m.fail(format!("cannot define `{name}`"));
}
