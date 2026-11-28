//! Decodes A64 branch and permanently undefined encodings.

use super::*;

/// Returns `None` when the word belongs to another instruction class.
pub(super) fn decode(word: u32, pc: GuestAddress) -> Option<Operation> {
    let dst = reg(word, false);
    let lhs = reg(word >> 5, false);
    if word & 0x7c00_0000 == 0x1400_0000 {
        return Some(Operation::Branch {
            target: relative(pc, word, 26),
            link: word >> 31 != 0,
        });
    }
    if word & 0xff00_0010 == 0x5400_0000 {
        return Some(Operation::BranchFlags {
            target: relative(pc, word >> 5, 19),
            condition: (word & 15) as u8,
        });
    }
    if word & 0x7e00_0000 == 0x3400_0000 {
        let target = relative(pc, word >> 5, 19);
        let nonzero = word & (1 << 24) != 0;
        return Some(if word >> 31 == 0 {
            Operation::BranchZeroWord {
                target,
                reg: dst,
                nonzero,
            }
        } else {
            Operation::BranchZero {
                target,
                reg: dst,
                nonzero,
            }
        });
    }
    if word & 0x7e00_0000 == 0x3600_0000 {
        return Some(Operation::BranchBit {
            target: relative(pc, word >> 5, 14),
            reg: dst,
            bit: (((word >> 31) << 5) | ((word >> 19) & 31)) as u8,
            nonzero: word & (1 << 24) != 0,
        });
    }
    if let kind @ (0xd61f_0000 | 0xd63f_0000) = word & 0xffff_fc1f {
        return Some(Operation::BranchRegister {
            reg: lhs,
            link: kind == 0xd63f_0000,
        });
    }
    if word & 0xffff_fc1f == 0xd65f_0000 && lhs != Reg::Zero {
        return Some(Operation::Return(lhs));
    }
    if word & 0xffff_0000 == 0 {
        return Some(Operation::Undefined);
    } // UDF
    None
}
