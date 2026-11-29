//! The integer semantics of IR operations on constant bits.
//!
//! Values are the low `ty.bit_width()` bits of a `u128`, with the rest clear. The
//! interpreter evaluates with these functions and the optimizer folds constants with them,
//! so both agree by construction.

use crate::{IntOp, IntPredicate, ShiftCount, ShiftOp, Type};

/// All ones in the low `width` bits.
pub const fn mask(width: u32) -> u128 {
    if width >= 128 {
        u128::MAX
    } else {
        (1 << width) - 1
    }
}

/// Keeps the low bits of `bits` that `ty` holds.
pub const fn truncate(ty: Type, bits: u128) -> u128 {
    bits & mask(ty.bit_width())
}

/// `bits` of type `ty` as a signed number.
pub const fn signed(ty: Type, bits: u128) -> i128 {
    let shift = 128 - ty.bit_width();
    ((bits << shift) as i128) >> shift
}

/// `lhs op rhs` for two values of type `ty`.
pub fn integer(ty: Type, op: IntOp, lhs: u128, rhs: u128) -> u128 {
    let result = match op {
        IntOp::Add => lhs.wrapping_add(rhs),
        IntOp::Sub => lhs.wrapping_sub(rhs),
        IntOp::Mul => lhs.wrapping_mul(rhs),
        IntOp::MulHighUnsigned => lhs.wrapping_mul(rhs) >> 64,
        IntOp::MulHighSigned => {
            let lhs = i128::from(lhs as i64);
            let rhs = i128::from(rhs as i64);
            (lhs.wrapping_mul(rhs) >> 64) as u128
        }
        IntOp::DivUnsigned => lhs.checked_div(rhs).unwrap_or(0),
        IntOp::DivSigned => {
            let lhs = lhs as i64;
            let rhs = rhs as i64;
            if rhs == 0 {
                0
            } else {
                lhs.wrapping_div(rhs) as u128
            }
        }
        IntOp::And => lhs & rhs,
        IntOp::Or => lhs | rhs,
        IntOp::Xor => lhs ^ rhs,
    };
    truncate(ty, result)
}

/// Whether `lhs predicate rhs` holds for two values of type `ty`.
pub fn compare(ty: Type, predicate: IntPredicate, lhs: u128, rhs: u128) -> bool {
    match predicate {
        IntPredicate::Eq => lhs == rhs,
        IntPredicate::Ne => lhs != rhs,
        IntPredicate::SignedLt => signed(ty, lhs) < signed(ty, rhs),
        IntPredicate::SignedLe => signed(ty, lhs) <= signed(ty, rhs),
        IntPredicate::UnsignedLt => lhs < rhs,
        IntPredicate::UnsignedLe => lhs <= rhs,
    }
}

/// `bits` of type `ty` shifted or rotated by `count` under `rule`.
pub fn shift(ty: Type, op: ShiftOp, bits: u128, count: u128, rule: ShiftCount) -> u128 {
    let width = ty.bit_width();
    let count = match rule {
        ShiftCount::Mask5 => (count & 31) as u32,
        ShiftCount::Mask6 => (count & 63) as u32,
        ShiftCount::ModuloWidth => (count % u128::from(width)) as u32,
    };
    let rotate_left = |count: u32| {
        if count == 0 {
            bits
        } else {
            (bits << count) | (bits >> (width - count))
        }
    };
    let result = match op {
        ShiftOp::Left if count < width => bits << count,
        ShiftOp::LogicalRight if count < width => bits >> count,
        ShiftOp::Left | ShiftOp::LogicalRight => 0,
        ShiftOp::ArithmeticRight => (signed(ty, bits) >> count.min(width - 1)) as u128,
        ShiftOp::RotateLeft => rotate_left(count % width),
        ShiftOp::RotateRight => rotate_left((width - count % width) % width),
    };
    truncate(ty, result)
}
