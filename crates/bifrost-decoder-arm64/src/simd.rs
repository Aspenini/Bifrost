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
