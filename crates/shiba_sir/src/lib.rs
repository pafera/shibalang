//! SIR: the CFG mid-level IR, and its lowering. Drops are elaborated in `shiba_borrowck`.

mod body;
mod display;
mod lower;

#[cfg(test)]
mod lower_tests;
#[cfg(test)]
mod tests;

pub use body::{
    AggKind, BasicBlock, BinOp, BlockId, Body, CastKind, Const, ConstKind, DropGuard, Fill, Local,
    LocalDecl, Operand, Place, Proj, Promoted, Rvalue, Stmt, Terminator, UnOp, UnwindDrop,
};
pub use display::DisplayBody;
pub use lower::{lower_body, Lowered};
