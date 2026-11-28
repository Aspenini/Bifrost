//! Decodes A64 integer data-processing encodings.

use super::*;

/// Returns `None` when the word belongs to another instruction class.
pub(super) fn decode(word: u32, pc: GuestAddress) -> Option<Operation> {
    let dst = reg(word, false);
    let lhs = reg(word >> 5, false);
    if word & 0x7fa0_0000 == 0x1380_0000 {
        let wide = word >> 31 != 0;
        let shift = ((word >> 10) & 63) as u8;
        if (word & (1 << 22) != 0) != wide || (!wide && shift >= 32) {
            return Some(Operation::Undefined);
        }
        return Some(Operation::Extract {
            dst,
            high: lhs,
            low: reg(word >> 16, false),
            shift,
            word: !wide,
        });
    }
    if word & 0x7fe0_e000 == 0x1ac0_4000 {
        let size = ((word >> 10) & 3) as u8;
        if (word >> 31 != 0) != (size == 3) {
            return Some(Operation::Undefined);
        }
        return Some(Operation::Crc32(Crc32 {
            dst: (word & 31) as u8,
            accumulator: ((word >> 5) & 31) as u8,
            input: ((word >> 16) & 31) as u8,
            bytes: 1 << size,
            castagnoli: word & (1 << 12) != 0,
        }));
    }
    if word & 0x7fff_fc00 == 0x5ac0_0000 {
        return Some(Operation::ReverseBits {
            dst,
            src: lhs,
            word: word >> 31 == 0,
        });
    }
    if matches!(word & 0x7fff_fc00, 0x5ac0_0400 | 0x5ac0_0800 | 0x5ac0_0c00) {
        let container_log2 = ((word >> 10) & 3) as u8;
        let src = reg(word >> 5, false);
        let word = word >> 31 == 0;
        if word && container_log2 == 3 {
            return Some(Operation::Undefined);
        }
        return Some(Operation::ReverseBytes {
            dst,
            src,
            word,
            container_log2,
        });
    }
    if matches!(word & 0x7fff_fc00, 0x5ac0_1000 | 0x5ac0_1400) {
        return Some(Operation::CountLeadingBits {
            dst,
            src: lhs,
            word: word >> 31 == 0,
            sign: word & (1 << 10) != 0,
        });
    }
    if word & 0x1f00_0000 == 0x1000_0000 {
        let imm = ((word >> 5) & 0x7ffff) << 2 | ((word >> 29) & 3);
        let displacement = sign_extend(imm, 21);
        let address = if word >> 31 == 0 {
            pc.0.wrapping_add_signed(displacement)
        } else {
            (pc.0 & !0xfff).wrapping_add_signed(displacement << 12)
        };
        return Some(Operation::Move {
            dst,
            src: Operand::Immediate(address),
        });
    }
    if let kind @ (0x1280_0000 | 0x5280_0000 | 0x7280_0000) = word & 0xffc0_0000 {
        let bits = ((word >> 5) & 0xffff) as u16;
        let shift = (((word >> 21) & 1) * 16) as u8;
        if kind == 0x7280_0000 {
            return Some(Operation::MoveKeepWord { dst, bits, shift });
        }
        let value = u32::from(bits) << shift;
        let value = if kind == 0x1280_0000 { !value } else { value };
        return Some(Operation::Move {
            dst,
            src: Operand::Immediate(u64::from(value)),
        });
    }
    if let kind @ (0x9280_0000 | 0xd280_0000 | 0xf280_0000) = word & 0xff80_0000 {
        let bits = ((word >> 5) & 0xffff) as u16;
        let shift = ((word >> 21) & 3) as u8 * 16;
        let value = u64::from(bits) << shift;
        return Some(match kind {
            0x9280_0000 => Operation::Move {
                dst,
                src: Operand::Immediate(!value),
            },
            0xd280_0000 => Operation::Move {
                dst,
                src: Operand::Immediate(value),
            },
            _ => Operation::MoveKeep { dst, bits, shift },
        });
    }
    match word & 0xffe0_ffe0 {
        0x2a00_03e0 => {
            return Some(Operation::MoveWord {
                dst,
                src: reg(word >> 16, false),
            });
        }
        0xaa00_03e0 => {
            return Some(Operation::Move {
                dst,
                src: Operand::Register(reg(word >> 16, false)),
            });
        }
        _ => {}
    }
    if word & 0x1f00_0000 == 0x0a00_0000 {
        let narrow = word >> 31 == 0;
        let amount = ((word >> 10) & 63) as u8;
        if narrow && amount >= 32 {
            return Some(Operation::Undefined);
        }
        let shift = RegisterShift::decode(word >> 22);
        return Some(Operation::LogicalRegister {
            kind: logical_kind(word),
            dst,
            lhs,
            rhs: reg(word >> 16, false),
            shift,
            amount,
            invert: word & (1 << 21) != 0,
            word: narrow,
        });
    }
    if word & 0x1f80_0000 == 0x1100_0000 {
        let shift = if word & (1 << 22) == 0 { 0 } else { 12 };
        let rhs = Operand::Immediate(u64::from((word >> 10) & 0xfff) << shift);
        return Some(arithmetic(
            word,
            reg(word, word & (1 << 29) == 0),
            reg(word >> 5, true),
            rhs,
        ));
    }
    if word & 0x1f80_0000 == 0x1200_0000 {
        let narrow = word >> 31 == 0;
        let kind = logical_kind(word);
        let Some(mask) = logical_immediate_mask(word, if narrow { 32 } else { 64 }) else {
            return Some(Operation::Undefined);
        };
        return Some(Operation::LogicalImmediate {
            kind,
            dst: reg(word, kind != Logical::Ands),
            src: lhs,
            mask,
            word: narrow,
        });
    }
    if word & 0x1f80_0000 == 0x1300_0000 {
        let narrow = word >> 31 == 0;
        let width = if narrow { 32 } else { 64 };
        let r = ((word >> 16) & 63) as u8;
        let s = ((word >> 10) & 63) as u8;
        if (word & (1 << 22) == 0) != narrow || r >= width || s >= width {
            return Some(Operation::Undefined);
        }
        let kind = match (word >> 29) & 3 {
            0 => Bitfield::Signed,
            1 => Bitfield::Merge,
            2 => Bitfield::Unsigned,
            _ => return Some(Operation::Undefined),
        };
        let (src_start, dst_start, len) = if s < r {
            (0, width - r, s + 1)
        } else {
            (r, 0, s - r + 1)
        };
        return Some(Operation::Bitfield {
            kind,
            dst,
            src: lhs,
            src_start,
            dst_start,
            len,
            word: narrow,
        });
    }
    if word & 0x1fe0_0000 == 0x0b20_0000 {
        let shift = ((word >> 10) & 7) as u8;
        if shift > 4 {
            return Some(Operation::Undefined);
        }
        let option = (word >> 13) & 7;
        return Some(arithmetic(
            word,
            reg(word, word & (1 << 29) == 0),
            reg(word >> 5, true),
            Operand::Extended {
                reg: reg(word >> 16, false),
                bits: 8 << (option & 3),
                signed: option & 4 != 0,
                shift,
            },
        ));
    }
    if word & 0x1f20_0000 == 0x0b00_0000 {
        let rhs = reg(word >> 16, false);
        let shift = RegisterShift::decode(word >> 22);
        let amount = ((word >> 10) & 63) as u8;
        let narrow = word >> 31 == 0;
        if shift == RegisterShift::RotateRight || (narrow && amount >= 32) {
            return Some(Operation::Undefined);
        }
        if amount == 0 {
            return Some(arithmetic(word, dst, lhs, Operand::Register(rhs)));
        }
        return Some(Operation::ArithmeticShifted {
            dst,
            lhs,
            rhs,
            shift,
            amount,
            sub: word & (1 << 30) != 0,
            flags: word & (1 << 29) != 0,
            word: narrow,
        });
    }
    if word & 0x3fe0_0410 == 0x3a40_0000 {
        let rhs = if word & (1 << 11) == 0 {
            Operand::Register(reg(word >> 16, false))
        } else {
            Operand::Immediate(u64::from((word >> 16) & 31))
        };
        return Some(Operation::ConditionalCompare {
            lhs,
            rhs,
            condition: ((word >> 12) & 15) as u8,
            fallback: (word & 15) as u8,
            sub: word & (1 << 30) != 0,
            word: word >> 31 == 0,
        });
    }
    if word & 0x3fe0_0800 == 0x1a80_0000 {
        let otherwise = match (word & (1 << 30) != 0, word & (1 << 10) != 0) {
            (false, false) => ConditionalElse::Keep,
            (false, true) => ConditionalElse::Increment,
            (true, false) => ConditionalElse::Invert,
            (true, true) => ConditionalElse::Negate,
        };
        return Some(Operation::ConditionalSelect {
            dst,
            lhs,
            rhs: reg(word >> 16, false),
            condition: ((word >> 12) & 15) as u8,
            otherwise,
            word: word >> 31 == 0,
        });
    }
    if word & 0x7fe0_f800 == 0x1ac0_0800 {
        return Some(Operation::Divide {
            dst,
            lhs,
            rhs: reg(word >> 16, false),
            signed: word & (1 << 10) != 0,
            word: word >> 31 == 0,
        });
    }
    if word & 0x7fe0_f000 == 0x1ac0_2000 {
        return Some(Operation::VariableShift {
            dst,
            src: lhs,
            count: reg(word >> 16, false),
            shift: RegisterShift::decode(word >> 10),
            word: word >> 31 == 0,
        });
    }
    if let kind @ (0x9b40_7c00 | 0x9bc0_7c00) = word & 0xffe0_fc00 {
        return Some(Operation::MultiplyHigh {
            dst,
            lhs,
            rhs: reg(word >> 16, false),
            signed: kind == 0x9b40_7c00,
        });
    }
    let multiply_extend = match word & 0xffe0_0000 {
        0x1b00_0000 | 0x9b00_0000 => Some(AddressExtend::Doubleword),
        0x9ba0_0000 => Some(AddressExtend::UnsignedWord),
        0x9b20_0000 => Some(AddressExtend::SignedWord),
        _ => None,
    };
    if let Some(extend) = multiply_extend {
        return Some(Operation::MultiplyAccumulate {
            dst,
            lhs,
            rhs: reg(word >> 16, false),
            accumulator: reg(word >> 10, false),
            sub: word & (1 << 15) != 0,
            word: word >> 31 == 0,
            extend,
        });
    }
    None
}
