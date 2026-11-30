//! Block-local optimization: constant folding, algebraic simplification and dead-code
//! elimination.
//!
//! The pass never changes which guest instructions a block covers, what they write to
//! registers or memory, or where they can fault or exit, so a block can still stop after
//! any instruction. Every guest instruction keeps at least one operation.

use crate::{
    IntOp, IntPredicate, IrBlock, IrFunction, Op, Type, ValueId,
    eval::{self, mask},
};
use std::collections::{HashMap, HashSet};

/// Simplifies every block of `function` and returns how many operations were removed.
pub fn optimize(function: &mut IrFunction) -> usize {
    function.blocks.iter_mut().map(optimize_block).sum()
}

fn optimize_block(block: &mut IrBlock) -> usize {
    fold(block);
    eliminate_dead(block)
}

/// A known integer constant.
#[derive(Clone, Copy)]
struct Known {
    ty: Type,
    bits: u128,
}

/// Replaces operations on constants with constants, and forwards trivial results.
fn fold(block: &mut IrBlock) {
    let mut known: HashMap<ValueId, Known> = HashMap::new();
    let mut alias: HashMap<ValueId, ValueId> = HashMap::new();
    let resolve = |alias: &HashMap<ValueId, ValueId>, value: ValueId| {
        alias.get(&value).copied().unwrap_or(value)
    };
    for instruction in &mut block.instructions {
        let op = instruction.op.map_values(|value| resolve(&alias, value));
        let get = |value: ValueId| known.get(&value).copied();
        let constant = |out: ValueId, ty: Type, bits: u128| Op::Const {
            out,
            ty,
            bits: eval::truncate(ty, bits),
        };
        instruction.op = match op {
            Op::Const { out, ty, bits } if foldable(ty) => {
                known.insert(out, Known { ty, bits });
                op
            }
            Op::Int {
                out,
                op: int,
                lhs,
                rhs,
            } => match (get(lhs), get(rhs)) {
                (Some(l), Some(r)) => constant(out, l.ty, eval::integer(l.ty, int, l.bits, r.bits)),
                (_, Some(r)) => match simplify(int, r) {
                    Some(Simplified::Value) => {
                        alias.insert(out, lhs);
                        op
                    }
                    Some(Simplified::Constant(bits)) => constant(out, r.ty, bits),
                    None => op,
                },
                (Some(l), _) if commutes(int) => match simplify(int, l) {
                    Some(Simplified::Value) => {
                        alias.insert(out, rhs);
                        op
                    }
                    Some(Simplified::Constant(bits)) => constant(out, l.ty, bits),
                    None => op,
                },
                _ if lhs == rhs && matches!(int, IntOp::Sub | IntOp::Xor) => {
                    match known_type(&known, lhs) {
                        Some(ty) => constant(out, ty, 0),
                        None => op,
                    }
                }
                _ if lhs == rhs && matches!(int, IntOp::And | IntOp::Or) => {
                    alias.insert(out, lhs);
                    op
                }
                _ => op,
            },
            Op::Compare {
                out,
                predicate,
                lhs,
                rhs,
            } => match (get(lhs), get(rhs)) {
                (Some(l), Some(r)) => constant(
                    out,
                    Type::I1,
                    u128::from(eval::compare(l.ty, predicate, l.bits, r.bits)),
                ),
                _ if lhs == rhs => {
                    let holds = matches!(
                        predicate,
                        IntPredicate::Eq | IntPredicate::SignedLe | IntPredicate::UnsignedLe
                    );
                    constant(out, Type::I1, u128::from(holds))
                }
                _ => op,
            },
            Op::Shift {
                out,
                op: shift,
                value,
                count,
                rule,
            } => match (get(value), get(count)) {
                (Some(v), Some(c)) => {
                    constant(out, v.ty, eval::shift(v.ty, shift, v.bits, c.bits, rule))
                }
                _ => op,
            },
            Op::IntCast { out, value, ty } if foldable(ty) => match get(value) {
                Some(v) => constant(out, ty, v.bits),
                None => op,
            },
            Op::Select {
                out,
                condition,
                yes,
                no,
            } => {
                match get(condition) {
                    Some(c) => {
                        alias.insert(out, if c.bits == 0 { no } else { yes });
                    }
                    None if yes == no => {
                        alias.insert(out, yes);
                    }
                    None => {}
                }
                op
            }
            other => other,
        };
        if let Op::Const { out, ty, bits } = instruction.op
            && foldable(ty)
        {
            known.insert(out, Known { ty, bits });
        }
    }
    block.exit = block
        .exit
        .clone()
        .map_values(|value| resolve(&alias, value));
}

/// Integer types that fold through `u128` arithmetic.
const fn foldable(ty: Type) -> bool {
    matches!(ty, Type::I1 | Type::I8 | Type::I16 | Type::I32 | Type::I64)
}

fn known_type(known: &HashMap<ValueId, Known>, value: ValueId) -> Option<Type> {
    known.get(&value).map(|known| known.ty)
}

const fn commutes(op: IntOp) -> bool {
    matches!(
        op,
        IntOp::Add | IntOp::Mul | IntOp::And | IntOp::Or | IntOp::Xor
    )
}

/// The result of an operation with one constant operand that does not need computing.
enum Simplified {
    /// The other operand.
    Value,
    Constant(u128),
}

/// Identities for `x op constant`, which commuting operations also have on the left.
fn simplify(op: IntOp, constant: Known) -> Option<Simplified> {
    let all = mask(constant.ty.bit_width());
    match (op, constant.bits) {
        (IntOp::Add | IntOp::Sub | IntOp::Or | IntOp::Xor, 0) => Some(Simplified::Value),
        (IntOp::Mul | IntOp::DivUnsigned | IntOp::DivSigned, 1) => Some(Simplified::Value),
        (IntOp::And | IntOp::Mul, 0) => Some(Simplified::Constant(0)),
        (IntOp::And, bits) if bits == all => Some(Simplified::Value),
        (IntOp::Or, bits) if bits == all => Some(Simplified::Constant(all)),
        _ => None,
    }
}

/// The value an operation defines when it has no effect besides defining it.
const fn pure_output(op: &Op) -> Option<ValueId> {
    match *op {
        Op::Const { out, .. }
        | Op::Int { out, .. }
        | Op::Compare { out, .. }
        | Op::Shift { out, .. }
        | Op::ReverseBits { out, .. }
        | Op::CountLeadingBits { out, .. }
        | Op::Select { out, .. }
        | Op::IntToAddress { out, .. }
        | Op::AddressToInt { out, .. }
        | Op::IntCast { out, .. }
        | Op::VectorLow { out, .. }
        | Op::VectorFromLow { out, .. }
        | Op::VectorCountOnes { out, .. }
        | Op::VectorExtract { out, .. }
        | Op::VectorInsert { out, .. }
        | Op::ReadRegister { out, .. }
        | Op::Deadline { out } => Some(out),
        _ => None,
    }
}

/// Removes pure operations whose results are unused, and side exits that never leave.
fn eliminate_dead(block: &mut IrBlock) -> usize {
    let mut live: HashSet<ValueId> = HashSet::new();
    let _ = block.exit.clone().map_values(|value| {
        live.insert(value);
        value
    });
    let never_true: HashSet<ValueId> = block
        .instructions
        .iter()
        .filter_map(|instruction| match instruction.op {
            Op::Const {
                out,
                ty: Type::I1,
                bits: 0,
            } => Some(out),
            _ => None,
        })
        .collect();
    let mut keep = vec![true; block.instructions.len()];
    // Whether the instruction being walked, from its last operation back, kept one yet.
    let mut pc_kept = false;
    for (index, instruction) in block.instructions.iter().enumerate().rev() {
        let pc = instruction.pc;
        if block
            .instructions
            .get(index + 1)
            .is_none_or(|next| next.pc != pc)
        {
            pc_kept = false;
        }
        let first_of_pc = index == 0 || block.instructions[index - 1].pc != pc;
        let output = pure_output(&instruction.op);
        let dead = match (instruction.op, output) {
            (Op::ExitIf { condition, .. }, _) => never_true.contains(&condition),
            (_, Some(out)) => !live.contains(&out),
            _ => false,
        };
        // A guest instruction whose operations are all dead keeps its first one, so the
        // block still covers it.
        if dead && !(first_of_pc && !pc_kept) {
            keep[index] = false;
            continue;
        }
        pc_kept = true;
        let _ = instruction.op.map_values(|value| {
            if Some(value) != output {
                live.insert(value);
            }
            value
        });
    }
    let before = block.instructions.len();
    let mut flags = keep.into_iter();
    block.instructions.retain(|_| flags.next().unwrap_or(true));
    before - block.instructions.len()
}
