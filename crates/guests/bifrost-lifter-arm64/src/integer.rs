//! Lifts ARM64 integer moves, logic, bit manipulation, arithmetic and conditional operations.

use super::*;

/// Returns `None` when the operation belongs to another instruction class.
pub(super) fn lift(ir: &mut Builder, instruction: DecodedInstruction) -> Option<Exit> {
    let next = instruction.next_pc();
    Some(match instruction.operation() {
        Operation::Nop => ir.next(next),
        Operation::Move { dst, src } => {
            let value = ir.operand(src);
            ir.write(dst, value);
            ir.next(next)
        }
        Operation::MoveWord { dst, src } => {
            let source = ir.read(src);
            let value = ir.with_immediate(IntOp::And, source, u64::from(u32::MAX));
            ir.write(dst, value);
            ir.next(next)
        }
        Operation::MoveKeep { dst, bits, shift } | Operation::MoveKeepWord { dst, bits, shift } => {
            let current = ir.read(dst);
            let limit = if matches!(instruction.operation(), Operation::MoveKeepWord { .. }) {
                u64::from(u32::MAX)
            } else {
                u64::MAX
            };
            let kept = ir.with_immediate(IntOp::And, current, !(0xffff_u64 << shift) & limit);
            let result = ir.with_immediate(IntOp::Or, kept, u64::from(bits) << shift);
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::LogicalImmediate {
            kind,
            dst,
            src,
            mask,
            word,
        } => {
            let lhs = ir.read(src);
            let rhs = ir.integer(mask);
            ir.logical(kind, dst, lhs, rhs, word);
            ir.next(next)
        }
        Operation::LogicalRegister {
            kind,
            dst,
            lhs,
            rhs,
            shift,
            amount,
            invert,
            word,
        } => {
            let lhs = ir.read(lhs);
            let rhs = ir.read(rhs);
            let mut rhs = ir.shift_register(rhs, shift, amount, word);
            if invert {
                rhs = ir.with_immediate(IntOp::Xor, rhs, u64::MAX);
            }
            ir.logical(kind, dst, lhs, rhs, word);
            ir.next(next)
        }
        Operation::Extract {
            dst,
            high,
            low,
            shift,
            word,
        } => {
            let low = ir.read(low);
            let low = ir.shift_register(low, RegisterShift::LogicalRight, shift, word);
            let result = if shift == 0 {
                if word {
                    ir.extend_register(low, 32, false)
                } else {
                    low
                }
            } else {
                let high = ir.read(high);
                let width = if word { 32 } else { 64 };
                let high = ir.shift_register(high, RegisterShift::Left, width - shift, word);
                ir.binary(IntOp::Or, high, low)
            };
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::Bitfield {
            kind,
            dst,
            src,
            src_start,
            dst_start,
            len,
            word,
        } => {
            let mask = u64::MAX >> (64 - len);
            let source = ir.read(src);
            let field = ir.shift_register(source, RegisterShift::LogicalRight, src_start, false);
            let field = ir.with_immediate(IntOp::And, field, mask);
            let field = ir.shift_register(field, RegisterShift::Left, dst_start, false);
            let mut result = match kind {
                Bitfield::Signed => {
                    let padding = 64 - dst_start - len;
                    let value = ir.shift_register(field, RegisterShift::Left, padding, false);
                    ir.shift_register(value, RegisterShift::ArithmeticRight, padding, false)
                }
                Bitfield::Merge => {
                    let original = ir.read(dst);
                    let kept = ir.with_immediate(IntOp::And, original, !(mask << dst_start));
                    ir.binary(IntOp::Or, field, kept)
                }
                Bitfield::Unsigned => field,
            };
            if word {
                result = ir.with_immediate(IntOp::And, result, u64::from(u32::MAX));
            }
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::ReverseBits { dst, src, word } => {
            let value = ir.read(src);
            let value = if word {
                ir.cast(value, Type::I32)
            } else {
                value
            };
            let result = ir.value(|out| Op::ReverseBits { out, value });
            let result = if word {
                ir.cast(result, Type::I64)
            } else {
                result
            };
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::ReverseBytes {
            dst,
            src,
            word,
            container_log2,
        } => {
            let mut value = ir.read(src);
            // Swap adjacent byte groups, doubling the group width at each stage.
            let stages = [
                (8, 0x00ff_00ff_00ff_00ff),
                (16, 0x0000_ffff_0000_ffff),
                (32, 0x0000_0000_ffff_ffff),
            ];
            for (shift, mask) in stages.into_iter().take(usize::from(container_log2)) {
                let low = ir.with_immediate(IntOp::And, value, mask);
                let low = ir.shift_register(low, RegisterShift::Left, shift, false);
                let high = ir.shift_register(value, RegisterShift::LogicalRight, shift, false);
                let high = ir.with_immediate(IntOp::And, high, mask);
                value = ir.binary(IntOp::Or, low, high);
            }
            if word {
                value = ir.extend_register(value, 32, false);
            }
            ir.write(dst, value);
            ir.next(next)
        }
        Operation::CountLeadingBits {
            dst,
            src,
            word,
            sign,
        } => {
            let value = ir.read(src);
            let value = if word {
                ir.cast(value, Type::I32)
            } else {
                value
            };
            let result = ir.value(|out| Op::CountLeadingBits { out, value, sign });
            let result = if word {
                ir.cast(result, Type::I64)
            } else {
                result
            };
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::VariableShift {
            dst,
            src,
            count,
            shift,
            word,
        } => {
            let value = ir.read(src);
            let count = ir.read(count);
            let result = ir.shifted(value, shift, count, word);
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::Arithmetic {
            dst,
            lhs,
            rhs,
            sub,
            flags,
        }
        | Operation::ArithmeticWord {
            dst,
            lhs,
            rhs,
            sub,
            flags,
        } => {
            let word = matches!(instruction.operation(), Operation::ArithmeticWord { .. });
            let lhs = ir.read(lhs);
            let rhs = ir.operand(rhs);
            ir.arithmetic(dst, lhs, rhs, sub, flags, word);
            ir.next(next)
        }
        Operation::ArithmeticShifted {
            dst,
            lhs,
            rhs,
            shift,
            amount,
            sub,
            flags,
            word,
        } => {
            let lhs = ir.read(lhs);
            let rhs = ir.read(rhs);
            let rhs = ir.shift_register(rhs, shift, amount, word);
            ir.arithmetic(dst, lhs, rhs, sub, flags, word);
            ir.next(next)
        }
        Operation::MultiplyAccumulate {
            dst,
            lhs,
            rhs,
            accumulator,
            sub,
            word,
            extend,
        } => {
            let lhs = ir.read(lhs);
            let rhs = ir.read(rhs);
            let lhs = ir.extend_word(lhs, extend);
            let rhs = ir.extend_word(rhs, extend);
            let accumulator = ir.read(accumulator);
            let product = ir.binary(IntOp::Mul, lhs, rhs);
            let mut result = ir.binary(
                if sub { IntOp::Sub } else { IntOp::Add },
                accumulator,
                product,
            );
            if word {
                result = ir.with_immediate(IntOp::And, result, u64::from(u32::MAX));
            }
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::MultiplyHigh {
            dst,
            lhs,
            rhs,
            signed,
        } => {
            let lhs = ir.read(lhs);
            let rhs = ir.read(rhs);
            let op = if signed {
                IntOp::MulHighSigned
            } else {
                IntOp::MulHighUnsigned
            };
            let result = ir.binary(op, lhs, rhs);
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::Divide {
            dst,
            lhs,
            rhs,
            signed,
            word,
        } => {
            let lhs = ir.read(lhs);
            let rhs = ir.read(rhs);
            let extend = match (word, signed) {
                (true, true) => AddressExtend::SignedWord,
                (true, false) => AddressExtend::UnsignedWord,
                (false, _) => AddressExtend::Doubleword,
            };
            let lhs = ir.extend_word(lhs, extend);
            let rhs = ir.extend_word(rhs, extend);
            let op = if signed {
                IntOp::DivSigned
            } else {
                IntOp::DivUnsigned
            };
            let mut result = ir.binary(op, lhs, rhs);
            if word {
                result = ir.with_immediate(IntOp::And, result, u64::from(u32::MAX));
            }
            ir.write(dst, result);
            ir.next(next)
        }
        Operation::ConditionalCompare {
            lhs,
            rhs,
            condition,
            fallback,
            sub,
            word,
        } => {
            let lhs = ir.read(lhs);
            let rhs = ir.operand(rhs);
            let (lhs, rhs, result) = ir.arithmetic_values(lhs, rhs, sub, word);
            let yes = ir.arithmetic_flags(lhs, rhs, result, sub, if word { 0 } else { 32 });
            let no = ir.integer(u64::from(fallback) << 28);
            let condition = ir.condition(condition);
            let flags = ir.value(|out| Op::Select {
                out,
                condition,
                yes,
                no,
            });
            ir.write_flags(flags);
            ir.next(next)
        }
        Operation::ConditionalSelect {
            dst,
            lhs,
            rhs,
            condition,
            otherwise,
            word,
        } => {
            let yes = ir.read(lhs);
            let rhs = ir.read(rhs);
            let no = match otherwise {
                ConditionalElse::Keep => rhs,
                ConditionalElse::Increment => ir.with_immediate(IntOp::Add, rhs, 1),
                ConditionalElse::Invert => ir.with_immediate(IntOp::Xor, rhs, u64::MAX),
                ConditionalElse::Negate => {
                    let zero = ir.integer(0);
                    ir.binary(IntOp::Sub, zero, rhs)
                }
            };
            let condition = ir.condition(condition);
            let mut result = ir.value(|out| Op::Select {
                out,
                condition,
                yes,
                no,
            });
            if word {
                result = ir.with_immediate(IntOp::And, result, u64::from(u32::MAX));
            }
            ir.write(dst, result);
            ir.next(next)
        }
        _ => return None,
    })
}
