//! Lifts ARM64 vector registers, floating-point register moves and vector memory accesses.

use super::*;

/// Returns `None` when the operation belongs to another instruction class.
pub(super) fn lift(ir: &mut Builder, instruction: DecodedInstruction) -> Option<Exit> {
    let next = instruction.next_pc();
    Some(match instruction.operation() {
        Operation::VectorLaneMemory {
            vector,
            base,
            lane,
            size_log2,
            load,
            writeback,
        } => {
            let original = ir.memory_base(base, load);
            let updated = writeback.map(|offset| {
                let offset = ir.operand(offset);
                ir.binary(IntOp::Add, original, offset)
            });
            let address = ir.address(original);
            let ty = [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)];
            let layout = MemoryLayout { ty, ..QWORD };
            let access = if load {
                MemoryAccess::Read
            } else {
                MemoryAccess::Write
            };
            let guard = ir.value(|out| Op::Guard {
                out,
                address,
                access,
                layout,
            });
            let register = Register::Arm64(Arm64Reg::V(vector));
            let vector = ir.value(|out| Op::ReadRegister { out, register });
            if load {
                let value = ir.value(|out| Op::Load { out, guard, layout });
                let value = ir.value(|out| Op::VectorInsert {
                    out,
                    vector,
                    lane,
                    value,
                });
                ir.emit(Op::WriteRegister { register, value });
            } else {
                let value = ir.value(|out| Op::VectorExtract {
                    out,
                    vector,
                    lane,
                    ty,
                });
                ir.emit(Op::Store {
                    guard,
                    value,
                    layout,
                });
            }
            if let Some(updated) = updated {
                ir.write(base, updated);
            }
            ir.next(next)
        }
        Operation::CopyVectorLane {
            dst,
            src,
            dst_lane,
            src_lane,
            size_log2,
        } => {
            let src = Register::Arm64(Arm64Reg::V(src));
            let dst = Register::Arm64(Arm64Reg::V(dst));
            let source = ir.value(|out| Op::ReadRegister { out, register: src });
            let vector = ir.value(|out| Op::ReadRegister { out, register: dst });
            let ty = [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)];
            let value = ir.value(|out| Op::VectorExtract {
                out,
                vector: source,
                lane: src_lane,
                ty,
            });
            let value = ir.value(|out| Op::VectorInsert {
                out,
                vector,
                lane: dst_lane,
                value,
            });
            ir.emit(Op::WriteRegister {
                register: dst,
                value,
            });
            ir.next(next)
        }
        Operation::VectorCountOnes {
            dst,
            src,
            full_width,
        } => {
            let register = Register::Arm64(Arm64Reg::V(src));
            let value = ir.value(|out| Op::ReadRegister { out, register });
            let counts = ir.value(|out| Op::VectorCountOnes { out, value });
            let value = if full_width {
                counts
            } else {
                let low = ir.value(|out| Op::VectorLow {
                    out,
                    value: counts,
                    ty: Type::I64,
                });
                ir.value(|out| Op::VectorFromLow { out, value: low })
            };
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::V(dst)),
                value,
            });
            ir.next(next)
        }
        Operation::VectorReverse {
            dst,
            src,
            size_log2,
            container_log2,
            full_width,
        } => {
            let register = Register::Arm64(Arm64Reg::V(src));
            let source = ir.value(|out| Op::ReadRegister { out, register });
            let lanes = (if full_width { 16 } else { 8 }) >> size_log2;
            let flip = (1 << (container_log2 - size_log2)) - 1;
            let mapping: Vec<_> = (0..lanes).map(|lane| Some((0, lane ^ flip))).collect();
            let value = permute_lanes(ir, &[source], size_log2, &mapping);
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::V(dst)),
                value,
            });
            ir.next(next)
        }
        Operation::VectorAddAcross {
            dst,
            src,
            size_log2,
            full_width,
        } => {
            let ty = match size_log2 {
                0 => Type::I8,
                1 => Type::I16,
                2 => Type::I32,
                _ => unreachable!("invalid ADDV lane size"),
            };
            let lanes = (if full_width { 16 } else { 8 }) >> size_log2;
            let register = Register::Arm64(Arm64Reg::V(src));
            let vector = ir.value(|out| Op::ReadRegister { out, register });
            let mut sum = ir.value(|out| Op::VectorLow {
                out,
                value: vector,
                ty,
            });
            for lane in 1..lanes {
                let value = ir.value(|out| Op::VectorExtract {
                    out,
                    vector,
                    lane,
                    ty,
                });
                sum = ir.binary(IntOp::Add, sum, value);
            }
            let value = ir.value(|out| Op::VectorFromLow { out, value: sum });
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::V(dst)),
                value,
            });
            ir.next(next)
        }
        Operation::MoveVectorImmediate { vector, bits } => {
            let value = ir.value(|out| Op::Const {
                out,
                ty: Type::V128,
                bits,
            });
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::V(vector)),
                value,
            });
            ir.next(next)
        }
        Operation::FloatSystemRegister { reg, status, read } => {
            let register = Register::Arm64(if status {
                Arm64Reg::Fpsr
            } else {
                Arm64Reg::Fpcr
            });
            if read {
                let value = ir.value(|out| Op::ReadRegister { out, register });
                let value = ir.cast(value, Type::I64);
                ir.write(reg, value);
            } else {
                let value = ir.read(reg);
                // The base register profile exposes cumulative status, rounding,
                // NaN, flush, precision, and exception-enable fields.
                let mask = if status { 0xf800_009f } else { 0x07c8_9f00 };
                let value = ir.with_immediate(IntOp::And, value, mask);
                let value = ir.cast(value, Type::I32);
                ir.emit(Op::WriteRegister { register, value });
            }
            ir.next(next)
        }
        Operation::FloatConditionalSelect {
            dst,
            lhs,
            rhs,
            condition,
            double,
        } => {
            let ty = if double { Type::I64 } else { Type::I32 };
            let mut scalar = |vector| {
                let register = Register::Arm64(Arm64Reg::V(vector));
                let value = ir.value(|out| Op::ReadRegister { out, register });
                ir.value(|out| Op::VectorLow { out, value, ty })
            };
            let yes = scalar(lhs);
            let no = scalar(rhs);
            let condition = ir.condition(condition);
            let value = ir.value(|out| Op::Select {
                out,
                condition,
                yes,
                no,
            });
            // Scalar FP writes clear the rest of the destination vector.
            let value = ir.value(|out| Op::VectorFromLow { out, value });
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::V(dst)),
                value,
            });
            ir.next(next)
        }
        Operation::MoveFloatRegister { dst, src, double } => {
            let ty = if double { Type::I64 } else { Type::I32 };
            let source = Register::Arm64(Arm64Reg::V(src));
            let vector = ir.value(|out| Op::ReadRegister {
                out,
                register: source,
            });
            let value = ir.value(|out| Op::VectorLow {
                out,
                value: vector,
                ty,
            });
            let value = ir.value(|out| Op::VectorFromLow { out, value });
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::V(dst)),
                value,
            });
            ir.next(next)
        }
        Operation::MoveFloatImmediate {
            vector,
            immediate,
            double,
        } => {
            let (ty, exponent_width, fraction_width) = if double {
                (Type::I64, 11, 52)
            } else {
                (Type::I32, 8, 23)
            };
            let selector = u128::from((immediate >> 6) & 1);
            let exponent = ((selector ^ 1) << (exponent_width - 1))
                | ((selector * ((1 << (exponent_width - 3)) - 1)) << 2)
                | u128::from((immediate >> 4) & 3);
            let bits = (u128::from(immediate >> 7) << (exponent_width + fraction_width))
                | (exponent << fraction_width)
                | (u128::from(immediate & 15) << (fraction_width - 4));
            let value = ir.value(|out| Op::Const { out, ty, bits });
            let value = ir.value(|out| Op::VectorFromLow { out, value });
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::V(vector)),
                value,
            });
            ir.next(next)
        }
        Operation::MoveVectorBits {
            integer,
            vector,
            to_vector,
            word,
        } => {
            let register = Register::Arm64(Arm64Reg::V(vector));
            let ty = if word { Type::I32 } else { Type::I64 };
            if to_vector {
                let value = ir.read(integer);
                let value = if word { ir.cast(value, ty) } else { value };
                let value = ir.value(|out| Op::VectorFromLow { out, value });
                ir.emit(Op::WriteRegister { register, value });
            } else {
                let value = ir.value(|out| Op::ReadRegister { out, register });
                let value = ir.value(|out| Op::VectorLow { out, value, ty });
                let value = if word {
                    ir.cast(value, Type::I64)
                } else {
                    value
                };
                ir.write(integer, value);
            }
            ir.next(next)
        }
        Operation::VectorRegisterOffsetMemory {
            reg,
            base,
            index,
            extend,
            scale,
            size_log2,
            load,
        } => {
            let address = ir.register_offset_address(base, index, extend, scale, size_log2, load);
            let address = ir.address(address);
            access_vector(ir, reg, address, size_log2, load);
            ir.next(next)
        }
        Operation::VectorMemory {
            reg,
            base,
            offset,
            size_log2,
            load,
            addressing,
        } => {
            let original = ir.memory_base(base, load);
            let updated = ir.with_immediate(IntOp::Add, original, offset);
            let address = ir.address(if addressing == PairAddressing::PostIndex {
                original
            } else {
                updated
            });
            access_vector(ir, reg, address, size_log2, load);
            if addressing != PairAddressing::Offset {
                ir.write(base, updated);
            }
            ir.next(next)
        }
        Operation::VectorPair {
            first,
            second,
            size_log2,
            base,
            offset,
            load,
            addressing,
        } => {
            let original = ir.memory_base(base, load);
            let updated = ir.with_immediate(IntOp::Add, original, offset);
            let address = ir.address(if addressing == PairAddressing::PostIndex {
                original
            } else {
                updated
            });
            let access = if load {
                MemoryAccess::Read
            } else {
                MemoryAccess::Write
            };
            let (ty, layout) = match size_log2 {
                2 => (Type::I32, QWORD),
                3 => (Type::I64, MemoryLayout::I64_PAIR_LE),
                _ => (Type::V128, MemoryLayout::V128_PAIR_LE),
            };
            let guard = ir.value(|out| Op::Guard {
                out,
                address,
                access,
                layout,
            });
            let first_reg = Register::Arm64(Arm64Reg::V(first));
            let second_reg = Register::Arm64(Arm64Reg::V(second));
            if load {
                let (first, second) = if ty == Type::I32 {
                    let pair = ir.value(|out| Op::Load { out, guard, layout });
                    let first = ir.cast(pair, Type::I32);
                    let high = ir.shift_register(pair, RegisterShift::LogicalRight, 32, false);
                    (first, ir.cast(high, Type::I32))
                } else {
                    let first = ir.fresh_value();
                    let second = ir.fresh_value();
                    ir.emit(if ty == Type::I64 {
                        Op::LoadPair64 {
                            first,
                            second,
                            guard,
                        }
                    } else {
                        Op::LoadPair128 {
                            first,
                            second,
                            guard,
                        }
                    });
                    (first, second)
                };
                for (register, value) in [(first_reg, first), (second_reg, second)] {
                    let value = if ty == Type::V128 {
                        value
                    } else {
                        ir.value(|out| Op::VectorFromLow { out, value })
                    };
                    ir.emit(Op::WriteRegister { register, value });
                }
            } else {
                let first = ir.value(|out| Op::ReadRegister {
                    out,
                    register: first_reg,
                });
                let second = ir.value(|out| Op::ReadRegister {
                    out,
                    register: second_reg,
                });
                if ty == Type::V128 {
                    ir.emit(Op::StorePair128 {
                        first,
                        second,
                        guard,
                    });
                } else {
                    let first = ir.value(|out| Op::VectorLow {
                        out,
                        value: first,
                        ty,
                    });
                    let second = ir.value(|out| Op::VectorLow {
                        out,
                        value: second,
                        ty,
                    });
                    if ty == Type::I64 {
                        ir.emit(Op::StorePair64 {
                            first,
                            second,
                            guard,
                        });
                    } else {
                        let low = ir.cast(first, Type::I64);
                        let high = ir.cast(second, Type::I64);
                        let high = ir.shift_register(high, RegisterShift::Left, 32, false);
                        let value = ir.binary(IntOp::Or, low, high);
                        ir.emit(Op::Store {
                            guard,
                            value,
                            layout,
                        });
                    }
                }
            }
            if addressing != PairAddressing::Offset {
                ir.write(base, updated);
            }
            ir.next(next)
        }
        _ => return None,
    })
}

/// Loads or stores the low `1 << size_log2` bytes of a vector register at a guest address.
/// Loads clear the rest of the register.
fn access_vector(ir: &mut Builder, reg: u8, address: ValueId, size_log2: u8, load: bool) {
    let access = if load {
        MemoryAccess::Read
    } else {
        MemoryAccess::Write
    };
    let ty = [Type::I8, Type::I16, Type::I32, Type::I64, Type::V128][usize::from(size_log2)];
    let layout = MemoryLayout { ty, ..QWORD };
    let guard = ir.value(|out| Op::Guard {
        out,
        address,
        access,
        layout,
    });
    let register = Register::Arm64(Arm64Reg::V(reg));
    if load {
        let value = ir.value(|out| Op::Load { out, guard, layout });
        let value = if ty == Type::V128 {
            value
        } else {
            ir.value(|out| Op::VectorFromLow { out, value })
        };
        ir.emit(Op::WriteRegister { register, value });
    } else {
        let value = ir.value(|out| Op::ReadRegister { out, register });
        let value = if ty == Type::V128 {
            value
        } else {
            ir.value(|out| Op::VectorLow { out, value, ty })
        };
        ir.emit(Op::Store {
            guard,
            value,
            layout,
        });
    }
}

/// Builds a vector whose lane `i` is `sources[mapping[i].0]` lane `mapping[i].1`, with lanes of
/// `1 << size_log2` bytes. `None` and lanes past the mapping are zero.
fn permute_lanes(
    ir: &mut Builder,
    sources: &[ValueId],
    size_log2: u8,
    mapping: &[Option<(usize, u8)>],
) -> ValueId {
    let ty = [Type::I8, Type::I16, Type::I32, Type::I64][usize::from(size_log2)];
    let mut vector = ir.value(|out| Op::Const {
        out,
        ty: Type::V128,
        bits: 0,
    });
    for (lane, selection) in mapping.iter().enumerate() {
        let Some((source, source_lane)) = *selection else {
            continue;
        };
        let value = ir.value(|out| Op::VectorExtract {
            out,
            vector: sources[source],
            lane: source_lane,
            ty,
        });
        vector = ir.value(|out| Op::VectorInsert {
            out,
            vector,
            lane: lane as u8,
            value,
        });
    }
    vector
}
