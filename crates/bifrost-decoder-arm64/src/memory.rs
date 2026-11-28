//! Decodes A64 general-register load, store, atomic and pair encodings.

use super::*;

/// Returns `None` when the word belongs to another instruction class.
pub(super) fn decode(word: u32) -> Option<Operation> {
    let dst = reg(word, false);
    let base = reg(word >> 5, true);
    if let kind @ (0x089f_fc00 | 0x08df_fc00 | 0x38bf_c000) = word & 0x3fff_fc00 {
        return Some(Operation::OrderedMemory {
            reg: dst,
            base,
            size_log2: (word >> 30) as u8,
            load: kind != 0x089f_fc00,
        });
    }
    if word & 0x3fa0_7c00 == 0x08a0_7c00 {
        return Some(Operation::CompareExchange {
            expected: reg(word >> 16, false),
            replacement: dst,
            base,
            size_log2: (word >> 30) as u8,
            acquire: word & (1 << 22) != 0 && dst != Reg::Zero,
            release: word & (1 << 15) != 0,
        });
    }
    let atomic_kind = word & 0x3f20_fc00;
    if matches!(
        atomic_kind,
        0x3820_0000 | 0x3820_1000 | 0x3820_3000 | 0x3820_8000
    ) {
        let operand = reg(word >> 16, false);
        let size_log2 = (word >> 30) as u8;
        let acquire = word & (1 << 23) != 0 && dst != Reg::Zero;
        let release = word & (1 << 22) != 0;
        return Some(match atomic_kind {
            0x3820_8000 => Operation::AtomicSwap {
                dst,
                src: operand,
                base,
                size_log2,
                acquire,
                release,
            },
            0x3820_1000 | 0x3820_3000 => Operation::AtomicBitUpdate {
                dst,
                mask: operand,
                set: word & (1 << 13) != 0,
                base,
                size_log2,
                acquire,
                release,
            },
            _ => Operation::AtomicAdd {
                dst,
                addend: operand,
                base,
                size_log2,
                acquire,
                release,
            },
        });
    }
    let register_extend = match (word >> 13) & 7 {
        2 => Some(AddressExtend::UnsignedWord),
        6 => Some(AddressExtend::SignedWord),
        3 | 7 => Some(AddressExtend::Doubleword),
        _ => None,
    };
    if word & 0x3f20_0c00 == 0x3c20_0800 {
        let quad = word & (1 << 23) != 0;
        if quad && word >> 30 != 0 {
            return Some(Operation::Undefined);
        }
        let Some(extend) = register_extend else {
            return Some(Operation::Undefined);
        };
        return Some(Operation::VectorRegisterOffsetMemory {
            reg: (word & 31) as u8,
            base,
            index: reg(word >> 16, false),
            extend,
            scale: word & (1 << 12) != 0,
            size_log2: if quad { 4 } else { (word >> 30) as u8 },
            load: word & (1 << 22) != 0,
        });
    }
    if word & 0x3f20_0c00 == 0x3820_0800 {
        let size_log2 = (word >> 30) as u8;
        let signed = word & (1 << 23) != 0;
        let opc_low = word & (1 << 22) != 0;
        if signed && (size_log2 == 3 || (size_log2 == 2 && opc_low)) {
            return Some(Operation::Unsupported);
        }
        let Some(extend) = register_extend else {
            return Some(Operation::Undefined);
        };
        return Some(Operation::RegisterOffsetMemory {
            reg: dst,
            base,
            index: reg(word >> 16, false),
            extend,
            scale: word & (1 << 12) != 0,
            size_log2,
            load: signed || opc_low,
            signed,
            word: signed && opc_low,
        });
    }
    let mode = (word >> 10) & 3;
    let vector_scaled = word & 0x3f00_0000 == 0x3d00_0000;
    if vector_scaled || word & 0x3f20_0000 == 0x3c00_0000 {
        let size = word >> 30;
        let quad = word & (1 << 23) != 0;
        if quad && size != 0 {
            return Some(Operation::Undefined);
        }
        let size_log2 = if quad { 4 } else { size as u8 };
        let (offset, addressing) = if vector_scaled {
            (
                u64::from((word >> 10) & 0xfff) << size_log2,
                PairAddressing::Offset,
            )
        } else {
            let addressing = match mode {
                0 => PairAddressing::Offset,
                1 => PairAddressing::PostIndex,
                3 => PairAddressing::PreIndex,
                _ => return Some(Operation::Unsupported),
            };
            (sign_extend(word >> 12, 9) as u64, addressing)
        };
        return Some(Operation::VectorMemory {
            reg: (word & 31) as u8,
            base,
            offset,
            size_log2,
            load: word & (1 << 22) != 0,
            addressing,
        });
    }
    if matches!(mode, 1 | 3) && word & 0x3fa0_0000 == 0x3800_0000 {
        if dst == base {
            return Some(Operation::Unsupported);
        }
        return Some(Operation::IndexedMemory {
            reg: dst,
            base,
            offset: sign_extend(word >> 12, 9) as u64,
            load: word & (1 << 22) != 0,
            size_log2: (word >> 30) as u8,
            pre_index: mode == 3,
        });
    }
    let size_log2 = word >> 30;
    let signed_offset = if word & 0x3f80_0000 == 0x3980_0000 {
        Some(u64::from((word >> 10) & 0xfff) << size_log2)
    } else if word & 0x3fa0_0c00 == 0x3880_0000 {
        Some(sign_extend(word >> 12, 9) as u64)
    } else {
        None
    };
    if let Some(offset) = signed_offset {
        let word = word & (1 << 22) != 0;
        if size_log2 == 3 || (size_log2 == 2 && word) {
            return Some(Operation::Unsupported);
        }
        return Some(Operation::LoadSignedImmediate {
            dst,
            base,
            offset,
            size_log2: size_log2 as u8,
            word,
        });
    }
    let offset = if word & 0x3f80_0000 == 0x3900_0000 {
        Some(u64::from((word >> 10) & 0xfff) << size_log2)
    } else if word & 0x3fa0_0c00 == 0x3800_0000 {
        Some(sign_extend(word >> 12, 9) as u64)
    } else {
        None
    };
    if let Some(offset) = offset {
        let load = word & (1 << 22) != 0;
        return Some(match size_log2 {
            0 => Operation::ByteMemory {
                reg: dst,
                base,
                offset,
                load,
            },
            1 => Operation::HalfwordMemory {
                reg: dst,
                base,
                offset,
                load,
            },
            2 => Operation::WordMemory {
                reg: dst,
                base,
                offset,
                load,
            },
            _ => Operation::Memory {
                reg: dst,
                base,
                offset,
                load,
            },
        });
    }
    if word & 0x7e00_0000 == 0x2800_0000 || word & 0x3e00_0000 == 0x2c00_0000 {
        let addressing = match (word >> 23) & 3 {
            1 => PairAddressing::PostIndex,
            2 => PairAddressing::Offset,
            3 => PairAddressing::PreIndex,
            _ => return Some(Operation::Unsupported),
        };
        let load = word & (1 << 22) != 0;
        let imm = sign_extend(word >> 15, 7);
        if word & (1 << 26) != 0 {
            let first = (word & 31) as u8;
            let second = ((word >> 10) & 31) as u8;
            let size_log2 = (word >> 30) as u8 + 2;
            if size_log2 > 4 || (load && first == second) {
                return Some(Operation::Unsupported);
            }
            return Some(Operation::VectorPair {
                first,
                second,
                size_log2,
                base,
                offset: (imm << size_log2) as u64,
                load,
                addressing,
            });
        }
        let second = reg(word >> 10, false);
        if (load && dst == second)
            || (addressing != PairAddressing::Offset && (base == dst || base == second))
        {
            return Some(Operation::Unsupported);
        }
        return Some(if word >> 31 == 0 {
            Operation::WordPair {
                first: dst,
                second,
                base,
                offset: (imm * 4) as u64,
                load,
                addressing,
            }
        } else {
            Operation::DoublePair {
                first: dst,
                second,
                base,
                offset: (imm * 8) as u64,
                load,
                addressing,
            }
        });
    }
    None
}
