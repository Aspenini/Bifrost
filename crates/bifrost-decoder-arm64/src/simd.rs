//! Decodes A64 vector register and vector memory encodings.

use super::*;

/// Returns `None` when the word belongs to another instruction class.
pub(super) fn decode(word: u32) -> Option<Operation> {
    let dst = reg(word, false);
    let lhs = reg(word >> 5, false);
    if matches!(
        word & 0xffff_fc00,
        0x1e26_0000 | 0x1e27_0000 | 0x9e66_0000 | 0x9e67_0000
    ) {
        let to_vector = word & (1 << 16) != 0;
        return Some(Operation::MoveVectorBits {
            integer: if to_vector { lhs } else { dst },
            vector: if to_vector {
                (word & 31) as u8
            } else {
                ((word >> 5) & 31) as u8
            },
            to_vector,
            word: word >> 31 == 0,
        });
    }
    if word & 0xffe0_8400 == 0x6e00_0400 {
        let imm5 = ((word >> 16) & 31) as u8;
        let size_log2 = imm5.trailing_zeros() as u8;
        if size_log2 > 3 {
            return Some(Operation::Unsupported);
        }
        return Some(Operation::CopyVectorLane {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            dst_lane: imm5 >> (size_log2 + 1),
            src_lane: (((word >> 11) & 15) as u8) >> size_log2,
            size_log2,
        });
    }
    if word & 0xbfff_fc00 == 0x0e20_5800 {
        return Some(Operation::VectorCountOnes {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            full_width: word & (1 << 30) != 0,
        });
    }
    if let Some(operation) = decode_element_move(word) {
        return Some(operation);
    }
    if word & 0x9f20_0400 == 0x0e20_0400 {
        let unsigned = word & (1 << 29) != 0;
        let size_log2 = ((word >> 22) & 3) as u8;
        let full_width = word & (1 << 30) != 0;
        let (dst, lhs, rhs) = (
            (word & 31) as u8,
            ((word >> 5) & 31) as u8,
            ((word >> 16) & 31) as u8,
        );
        let opcode = (word >> 11) & 31;
        if opcode == 3 {
            use VectorLogicalKind::*;
            let kind = [
                [And, AndNot, Or, OrNot],
                [ExclusiveOr, Select, InsertIfTrue, InsertIfFalse],
            ][usize::from(unsigned)][usize::from(size_log2)];
            return Some(Operation::VectorLogical {
                dst,
                lhs,
                rhs,
                full_width,
                kind,
            });
        }
        use VectorIntegerKind::*;
        let kind = match (opcode, unsigned) {
            (0x10, false) => Some(Add),
            (0x10, true) => Some(Subtract),
            (0x13, false) => Some(Multiply),
            (0x11, true) => Some(CompareEqual),
            (0x06, false) => Some(CompareSignedGreater),
            (0x07, false) => Some(CompareSignedGreaterOrEqual),
            (0x06, true) => Some(CompareUnsignedHigher),
            (0x07, true) => Some(CompareUnsignedHigherOrSame),
            (0x11, false) => Some(CompareTest),
            (0x0c, false) => Some(SignedMaximum),
            (0x0d, false) => Some(SignedMinimum),
            (0x0c, true) => Some(UnsignedMaximum),
            (0x0d, true) => Some(UnsignedMinimum),
            _ => None,
        };
        if let Some(kind) = kind {
            // 64-bit lanes need a full vector, and multiply and min/max have no 64-bit form.
            let no_doubleword = matches!(
                kind,
                Multiply | SignedMaximum | SignedMinimum | UnsignedMaximum | UnsignedMinimum
            );
            if size_log2 == 3 && (!full_width || no_doubleword) {
                return Some(Operation::Undefined);
            }
            return Some(Operation::VectorInteger {
                dst,
                lhs,
                rhs,
                size_log2,
                full_width,
                kind,
            });
        }
    }
    let reverse = match word & 0xbf3f_fc00 {
        0x0e20_0800 => Some(3), // REV64
        0x2e20_0800 => Some(2), // REV32
        0x0e20_1800 => Some(1), // REV16
        _ => None,
    };
    if let Some(container_log2) = reverse {
        let size_log2 = ((word >> 22) & 3) as u8;
        if size_log2 >= container_log2 {
            return Some(Operation::Undefined);
        }
        return Some(Operation::VectorReverse {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            size_log2,
            container_log2,
            full_width: word & (1 << 30) != 0,
        });
    }
    if word & 0xbf3f_fc00 == 0x0e31_b800 {
        let size_log2 = ((word >> 22) & 3) as u8;
        let full_width = word & (1 << 30) != 0;
        if size_log2 == 3 || (size_log2 == 2 && !full_width) {
            return Some(Operation::Unsupported);
        }
        return Some(Operation::VectorAddAcross {
            dst: (word & 31) as u8,
            src: ((word >> 5) & 31) as u8,
            size_log2,
            full_width,
        });
    }
    if word & 0x9ff8_0c00 == 0x0f00_0400 {
        let cmode = (word >> 12) & 15;
        let op = word & (1 << 29) != 0;
        let immediate = u64::from(((word >> 11) & 0xe0) | ((word >> 5) & 31));
        let lane = match (cmode, op) {
            (0 | 2 | 4 | 6, false) => (immediate << (4 * cmode)) * 0x0000_0001_0000_0001,
            (8 | 10, false) => (immediate << (4 * (cmode - 8))) * 0x0001_0001_0001_0001,
            (12 | 13, false) => {
                let shift = 8 * (cmode - 11);
                ((immediate << shift) | ((1 << shift) - 1)) * 0x0000_0001_0000_0001
            }
            (14, false) => immediate * 0x0101_0101_0101_0101,
            (14, true) => (0..8).fold(0, |lane, byte| {
                let mask = 255 * ((immediate >> byte) & 1);
                lane | (mask << (8 * byte))
            }),
            _ => return Some(Operation::Unsupported),
        };
        let lane = u128::from(lane);
        let bits = if word & (1 << 30) != 0 {
            lane | (lane << 64)
        } else {
            lane
        };
        return Some(Operation::MoveVectorImmediate {
            vector: (word & 31) as u8,
            bits,
        });
    }
    if word & 0xbf20_0000 == 0x0d00_0000 {
        let size = ((word >> 10) & 3) as u8;
        let selector = ((word >> 10) & 7) as u8 | (((word >> 30) & 1) as u8) << 3;
        let (size_log2, lane) = match (word >> 13) & 7 {
            0 => (0, selector),
            2 if size & 1 == 0 => (1, selector >> 1),
            4 if size == 0 => (2, selector >> 2),
            4 if size == 1 && selector & 4 == 0 => (3, selector >> 3),
            _ => return Some(Operation::Unsupported),
        };
        let index = reg(word >> 16, false);
        let writeback = if word & (1 << 23) != 0 {
            Some(if index == Reg::Zero {
                Operand::Immediate(1 << size_log2)
            } else {
                Operand::Register(index)
            })
        } else {
            if (word >> 16) & 31 != 0 {
                return Some(Operation::Undefined);
            }
            None
        };
        return Some(Operation::VectorLaneMemory {
            vector: (word & 31) as u8,
            base: reg(word >> 5, true),
            lane,
            size_log2,
            load: word & (1 << 22) != 0,
            writeback,
        });
    }
    None
}

/// DUP, INS from a general register, UMOV, SMOV and scalar DUP use an imm5 element selector.
fn decode_element_move(word: u32) -> Option<Operation> {
    let imm5 = ((word >> 16) & 31) as u8;
    let size_log2 = imm5.trailing_zeros() as u8;
    let lane = imm5.checked_shr(u32::from(size_log2) + 1).unwrap_or(0);
    let full_width = word & (1 << 30) != 0;
    let dst = (word & 31) as u8;
    let src = ((word >> 5) & 31) as u8;
    let general = reg(word >> 5, false);
    let vector_lanes = (if full_width { 16 } else { 8 }) >> size_log2.min(3);
    Some(match word & 0xbfe0_fc00 {
        // DUP (element) and DUP (general)
        0x0e00_0400 | 0x0e00_0c00 => {
            let from_general = word & (1 << 11) != 0;
            if size_log2 > 3 || (size_log2 == 3 && !full_width) {
                return Some(Operation::Undefined);
            }
            let source = if from_general {
                ElementSource::General(general)
            } else {
                ElementSource::Lane { vector: src, lane }
            };
            Operation::VectorDuplicate {
                dst,
                source,
                size_log2,
                lanes: vector_lanes,
            }
        }
        // INS (general) exists only with Q set.
        0x0e00_1c00 if full_width && size_log2 <= 3 => Operation::InsertGeneral {
            dst,
            lane,
            src: general,
            size_log2,
        },
        // UMOV uses Q for doubleword elements. SMOV uses Q for an X destination.
        0x0e00_3c00 | 0x0e00_2c00 => {
            let signed = word & (1 << 12) == 0;
            let valid = if signed {
                size_log2 < 2 || (size_log2 == 2 && full_width)
            } else {
                size_log2 <= 3 && full_width == (size_log2 == 3)
            };
            if !valid {
                return Some(Operation::Undefined);
            }
            Operation::ExtractToGeneral {
                dst: reg(word, false),
                src,
                lane,
                size_log2,
                signed,
                word: !full_width,
            }
        }
        _ if word & 0xffe0_fc00 == 0x5e00_0400 => {
            if size_log2 > 3 {
                return Some(Operation::Undefined);
            }
            Operation::VectorDuplicate {
                dst,
                source: ElementSource::Lane { vector: src, lane },
                size_log2,
                lanes: 1,
            }
        }
        _ => return None,
    })
}
