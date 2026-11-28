//! Lifts ARM64 scalar, ordered, atomic and paired general-register memory accesses.

use super::*;

/// Returns `None` when the operation belongs to another instruction class.
pub(super) fn lift(ir: &mut Builder, instruction: DecodedInstruction) -> Option<Exit> {
    let next = instruction.next_pc();
    Some(match instruction.operation() {
        Operation::Memory {
            reg,
            base,
            offset,
            load,
        }
        | Operation::ByteMemory {
            reg,
            base,
            offset,
            load,
        }
        | Operation::HalfwordMemory {
            reg,
            base,
            offset,
            load,
        }
        | Operation::WordMemory {
            reg,
            base,
            offset,
            load,
        } => {
            let ty = match instruction.operation() {
                Operation::ByteMemory { .. } => Type::I8,
                Operation::HalfwordMemory { .. } => Type::I16,
                Operation::WordMemory { .. } => Type::I32,
                _ => Type::I64,
            };
            let base = ir.memory_base(base, load);
            let address = ir.with_immediate(IntOp::Add, base, offset);
            ir.access_scalar(reg, address, MemoryLayout { ty, ..QWORD }, load);
            ir.next(next)
        }
        Operation::IndexedMemory {
            reg,
            base,
            offset,
            load,
            size_log2,
            pre_index,
        } => {
            let original = ir.memory_base(base, load);
            let updated = ir.with_immediate(IntOp::Add, original, offset);
            ir.access_scalar(
                reg,
                if pre_index { updated } else { original },
                MemoryLayout {
                    ty: [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)],
                    ..QWORD
                },
                load,
            );
            ir.write(base, updated);
            ir.next(next)
        }
        Operation::CompareExchange {
            expected,
            replacement,
            base,
            size_log2,
            acquire,
            release,
        } => {
            let base = ir.memory_base(base, false);
            let address = ir.address(base);
            let ty = [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)];
            let layout = MemoryLayout {
                ty,
                alignment: 1 << size_log2,
                endian: Endian::Little,
            };
            let guard = ir.value(|out| Op::Guard {
                out,
                address,
                access: MemoryAccess::Write,
                layout,
            });
            let compare = ir.read(expected);
            let compare = ir.cast(compare, ty);
            let store = ir.read(replacement);
            let store = ir.cast(store, ty);
            if release {
                ir.emit(Op::Fence);
            }
            let result = ir.value(|out| Op::CompareExchange {
                out,
                guard,
                expected: compare,
                replacement: store,
                layout,
            });
            if acquire {
                ir.emit(Op::Fence);
            }
            let bits = ir.cast(result, Type::I64);
            ir.write(expected, bits);
            ir.next(next)
        }
        Operation::LoadSignedImmediate {
            dst,
            base,
            offset,
            size_log2,
            word,
        } => {
            let base = ir.memory_base(base, true);
            let address = ir.with_immediate(IntOp::Add, base, offset);
            ir.load_signed(dst, address, size_log2, word);
            ir.next(next)
        }
        Operation::OrderedMemory {
            reg,
            base,
            size_log2,
            load,
        } => {
            let address = ir.memory_base(base, load);
            let ty = [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)];
            let layout = MemoryLayout {
                ty,
                alignment: 1 << size_log2,
                ..QWORD
            };
            if !load {
                ir.emit(Op::Fence);
            }
            ir.access_scalar(reg, address, layout, load);
            if load && reg != Reg::Zero {
                ir.emit(Op::Fence);
            }
            ir.next(next)
        }
        Operation::AtomicSwap {
            dst,
            src: operand,
            base,
            size_log2,
            acquire,
            release,
        }
        | Operation::AtomicAdd {
            dst,
            addend: operand,
            base,
            size_log2,
            acquire,
            release,
        }
        | Operation::AtomicBitUpdate {
            dst,
            mask: operand,
            base,
            size_log2,
            acquire,
            release,
            ..
        } => {
            let base = ir.memory_base(base, false);
            let address = ir.address(base);
            let ty = [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)];
            let layout = MemoryLayout {
                ty,
                alignment: 1 << size_log2,
                ..QWORD
            };
            let guard = ir.value(|out| Op::Guard {
                out,
                address,
                access: MemoryAccess::Write,
                layout,
            });
            let operand = ir.read(operand);
            let operand = ir.cast(operand, ty);
            if release {
                ir.emit(Op::Fence);
            }
            let result = ir.value(|out| match instruction.operation() {
                Operation::AtomicSwap { .. } => Op::AtomicSwap {
                    out,
                    guard,
                    replacement: operand,
                    layout,
                },
                Operation::AtomicBitUpdate { set, .. } => Op::AtomicBitUpdate {
                    out,
                    guard,
                    mask: operand,
                    set,
                    layout,
                },
                _ => Op::AtomicAdd {
                    out,
                    guard,
                    addend: operand,
                    layout,
                },
            });
            if acquire {
                ir.emit(Op::Fence);
            }
            let bits = ir.cast(result, Type::I64);
            ir.write(dst, bits);
            ir.next(next)
        }
        Operation::RegisterOffsetMemory {
            reg,
            base,
            index,
            extend,
            scale,
            size_log2,
            load,
            signed,
            word,
        } => {
            let base = ir.memory_base(base, load);
            let index = ir.read(index);
            let index = ir.extend_word(index, extend);
            let offset = ir.shift_register(
                index,
                RegisterShift::Left,
                if scale { size_log2 } else { 0 },
                false,
            );
            let address = ir.binary(IntOp::Add, base, offset);
            if signed {
                ir.load_signed(reg, address, size_log2, word);
            } else {
                let ty = [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)];
                ir.access_scalar(reg, address, MemoryLayout { ty, ..QWORD }, load);
            }
            ir.next(next)
        }
        Operation::WordPair {
            first,
            second,
            base,
            offset,
            load,
            addressing,
        }
        | Operation::DoublePair {
            first,
            second,
            base,
            offset,
            load,
            addressing,
        } => {
            let double = matches!(instruction.operation(), Operation::DoublePair { .. });
            let layout = if double {
                MemoryLayout::I64_PAIR_LE
            } else {
                QWORD
            };
            let original = ir.memory_base(base, load);
            let updated = ir.with_immediate(IntOp::Add, original, offset);
            let address = if addressing == PairAddressing::PostIndex {
                original
            } else {
                updated
            };
            let address = ir.address(address);
            let access = if load {
                MemoryAccess::Read
            } else {
                MemoryAccess::Write
            };
            // Guard the entire pair before changing memory or registers.
            let guard = ir.value(|out| Op::Guard {
                out,
                address,
                access,
                layout,
            });
            if double && load {
                let low = ir.fresh_value();
                let high = ir.fresh_value();
                ir.emit(Op::LoadPair64 {
                    first: low,
                    second: high,
                    guard,
                });
                ir.write(first, low);
                ir.write(second, high);
            } else if double {
                let first = ir.read(first);
                let second = ir.read(second);
                ir.emit(Op::StorePair64 {
                    first,
                    second,
                    guard,
                });
            } else if load {
                let pair = ir.value(|out| Op::Load {
                    out,
                    guard,
                    layout: QWORD,
                });
                let low = ir.with_immediate(IntOp::And, pair, u64::from(u32::MAX));
                let high = ir.shifted_mask(pair, 32, u64::from(u32::MAX));
                ir.write(first, low);
                ir.write(second, high);
            } else {
                let low = ir.read(first);
                let low = ir.with_immediate(IntOp::And, low, u64::from(u32::MAX));
                let high = ir.read(second);
                let count = ir.integer(32);
                let high = ir.value(|out| Op::Shift {
                    out,
                    op: ShiftOp::Left,
                    value: high,
                    count,
                    rule: ShiftCount::Mask6,
                });
                let value = ir.binary(IntOp::Or, low, high);
                ir.emit(Op::Store {
                    guard,
                    value,
                    layout: QWORD,
                });
            }
            if addressing != PairAddressing::Offset {
                ir.write(base, updated);
            }
            ir.next(next)
        }
        _ => return None,
    })
}
