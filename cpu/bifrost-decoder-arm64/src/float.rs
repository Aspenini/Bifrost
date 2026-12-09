//! Decodes A64 scalar and vector floating-point encodings.

use super::*;

/// Returns `None` when the word belongs to another instruction class.
pub(super) fn decode(word: u32) -> Option<Operation> {
    let scalar_opcode = word & 0xffbf_fc00;
    let scalar_sign = matches!(scalar_opcode, 0x1e20_c000 | 0x1e21_4000 | 0x1e21_c000);
    let vector_sign = word & 0x9fbf_fc00 == 0x0ea0_f800;
    if scalar_sign || vector_sign {
        let double = word & (1 << 22) != 0;
        let quad = word & (1 << 30) != 0;
        if vector_sign && double && !quad {
            return Some(Operation::Undefined);
        }
        return Some(Operation::FloatUnary(FloatUnary {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            lanes: if scalar_sign {
                1
            } else if quad && !double {
                4
            } else {
                2
            },
            double,
            kind: if scalar_opcode == 0x1e21_c000 {
                FloatUnaryKind::SquareRoot
            } else if (scalar_sign && scalar_opcode == 0x1e21_4000)
                || (vector_sign && word & (1 << 29) != 0)
            {
                FloatUnaryKind::Negate
            } else {
                FloatUnaryKind::Absolute
            },
        }));
    }
    if word & 0xffa0_0c00 == 0x1e20_0400 {
        return Some(Operation::FloatCompare(FloatCompare {
            lhs: ((word >> 5) & 31) as u8,
            rhs: Some(((word >> 16) & 31) as u8),
            double: word & (1 << 22) != 0,
            signal_quiet_nan: word & 16 != 0,
            when: Some(CompareCondition {
                code: ((word >> 12) & 15) as u8,
                fallback_nzcv: (word & 15) as u8,
            }),
        }));
    }
    if word & 0xffa0_0c00 == 0x1e20_0c00 {
        return Some(Operation::FloatConditionalSelect {
            dst: (word & 31) as u8,
            lhs: ((word >> 5) & 31) as u8,
            rhs: ((word >> 16) & 31) as u8,
            condition: ((word >> 12) & 15) as u8,
            double: word & (1 << 22) != 0,
        });
    }
    if word & 0xffa0_fc07 == 0x1e20_2000 {
        let rhs = ((word >> 16) & 31) as u8;
        let zero = word & 8 != 0;
        if zero && rhs != 0 {
            return Some(Operation::Undefined);
        }
        return Some(Operation::FloatCompare(FloatCompare {
            lhs: ((word >> 5) & 31) as u8,
            rhs: (!zero).then_some(rhs),
            double: word & (1 << 22) != 0,
            signal_quiet_nan: word & 16 != 0,
            when: None,
        }));
    }
    let binary = match word & 0xffa0_fc00 {
        0x1e20_0800 => Some(FloatBinaryKind::Multiply),
        0x1e20_1800 => Some(FloatBinaryKind::Divide),
        0x1e20_2800 => Some(FloatBinaryKind::Add),
        0x1e20_3800 => Some(FloatBinaryKind::Subtract),
        0x1e20_4800 => Some(FloatBinaryKind::Maximum),
        0x1e20_5800 => Some(FloatBinaryKind::Minimum),
        0x1e20_6800 => Some(FloatBinaryKind::MaximumNumber),
        0x1e20_7800 => Some(FloatBinaryKind::MinimumNumber),
        _ => None,
    };
    if let Some(kind) = binary {
        return Some(Operation::FloatBinary(FloatBinary {
            dst: (word & 31) as u8,
            lhs: ((word >> 5) & 31) as u8,
            rhs: ((word >> 16) & 31) as u8,
            double: word & (1 << 22) != 0,
            kind,
        }));
    }
    if word & 0x7fbe_fc00 == 0x1e22_0000 {
        return Some(Operation::IntegerToFloat(IntegerToFloat {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            word: word >> 31 == 0,
            double: word & (1 << 22) != 0,
            signed: word & (1 << 16) == 0,
            lanes: 0,
            fraction_bits: 0,
        }));
    }
    if word & 0x7fbe_fc00 == 0x1e38_0000 {
        return Some(Operation::FloatToInteger(FloatToInteger {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            word: word >> 31 == 0,
            double: word & (1 << 22) != 0,
            signed: word & (1 << 16) == 0,
            lanes: 0,
            fraction_bits: 0,
        }));
    }
    // Fixed-point conversions between W/X registers and S/D registers.
    if matches!(word & 0x7fbe_0000, 0x1e02_0000 | 0x1e18_0000) {
        let scale = ((word >> 10) & 63) as u8;
        let gpr_word = word >> 31 == 0;
        if gpr_word && scale < 32 {
            return Some(Operation::Undefined);
        }
        let dst = (word & 31) as u8;
        let src = ((word >> 5) & 31) as u8;
        let double = word & (1 << 22) != 0;
        let signed = word & (1 << 16) == 0;
        let fraction_bits = 64 - scale;
        return Some(if word & (1 << 20) == 0 {
            Operation::IntegerToFloat(IntegerToFloat {
                dst,
                src,
                word: gpr_word,
                double,
                signed,
                lanes: 0,
                fraction_bits,
            })
        } else {
            Operation::FloatToInteger(FloatToInteger {
                dst,
                src,
                word: gpr_word,
                double,
                signed,
                lanes: 0,
                fraction_bits,
            })
        });
    }
    let conversion = word & 0x9fbf_fc00;
    if matches!(
        conversion,
        0x0e21_d800 | 0x0ea1_b800 | 0x1e21_d800 | 0x1ea1_b800
    ) {
        let scalar = word & (1 << 28) != 0;
        let quad = word & (1 << 30) != 0;
        let double = word & (1 << 22) != 0;
        if (scalar || double) && !quad {
            return Some(Operation::Undefined);
        }
        let lanes = if scalar {
            1
        } else if quad && !double {
            4
        } else {
            2
        };
        let dst = (word & 31) as u8;
        let src = ((word >> 5) & 31) as u8;
        let signed = word & (1 << 29) == 0;
        return Some(if word & (1 << 23) == 0 {
            Operation::IntegerToFloat(IntegerToFloat {
                dst,
                src,
                word: !double,
                double,
                signed,
                lanes,
                fraction_bits: 0,
            })
        } else {
            Operation::FloatToInteger(FloatToInteger {
                dst,
                src,
                word: !double,
                double,
                signed,
                lanes,
                fraction_bits: 0,
            })
        });
    }
    if word & 0xff80_0000 == 0x1f00_0000 {
        let subtract = word & (1 << 15) != 0;
        let negate = word & (1 << 21) != 0;
        return Some(Operation::FloatMultiplyAdd(FloatMultiplyAdd {
            dst: (word & 31) as u8,
            lhs: ((word >> 5) & 31) as u8,
            rhs: ((word >> 16) & 31) as u8,
            addend: ((word >> 10) & 31) as u8,
            double: word & (1 << 22) != 0,
            negate_product: subtract ^ negate,
            negate_addend: negate,
        }));
    }
    if matches!(word & 0xffff_fc00, 0x1e22_c000 | 0x1e62_4000) {
        return Some(Operation::FloatConvert(FloatConvert {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            to_double: word & (1 << 22) == 0,
        }));
    }
    if word & 0xffbf_fc00 == 0x1e20_4000 {
        return Some(Operation::MoveFloatRegister {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            double: word & (1 << 22) != 0,
        });
    }
    if word & 0xffa0_1fe0 == 0x1e20_1000 {
        return Some(Operation::MoveFloatImmediate {
            vector: (word & 31) as u8,
            immediate: ((word >> 13) & 255) as u8,
            double: word & (1 << 22) != 0,
        });
    }
    None
}
