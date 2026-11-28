//! Emits IR operations for one ARM64 instruction.

use super::*;

pub(super) struct Builder {
    pub(super) pc: GuestAddress,
    pub(super) instructions: Vec<Instruction>,
    pub(super) next_id: u32,
}

impl Builder {
    pub(super) fn emit(&mut self, op: Op) {
        self.instructions.push(Instruction { pc: self.pc, op });
    }

    pub(super) fn value(&mut self, make: impl FnOnce(ValueId) -> Op) -> ValueId {
        let out = self.fresh_value();
        self.emit(make(out));
        out
    }

    pub(super) fn fresh_value(&mut self) -> ValueId {
        let id = ValueId(self.next_id);
        self.next_id += 1;
        id
    }

    pub(super) fn constant(&mut self, ty: Type, bits: u64) -> ValueId {
        self.value(|out| Op::Const {
            out,
            ty,
            bits: bits.into(),
        })
    }

    pub(super) fn integer(&mut self, bits: u64) -> ValueId {
        self.constant(Type::I64, bits)
    }

    pub(super) fn operand(&mut self, operand: Operand) -> ValueId {
        match operand {
            Operand::Register(reg) => self.read(reg),
            Operand::Immediate(value) => self.integer(value),
            Operand::Extended {
                reg,
                bits,
                signed,
                shift,
            } => {
                let value = self.read(reg);
                let value = self.extend_register(value, bits, signed);
                self.shift_register(value, RegisterShift::Left, shift, false)
            }
        }
    }

    pub(super) fn read(&mut self, reg: Reg) -> ValueId {
        match reg {
            Reg::Zero => self.integer(0),
            Reg::Sp => {
                let value = self.value(|out| Op::ReadRegister {
                    out,
                    register: Register::Arm64(Arm64Reg::Sp),
                });
                self.value(|out| Op::AddressToInt { out, value })
            }
            Reg::X(index) => self.value(|out| Op::ReadRegister {
                out,
                register: Register::Arm64(Arm64Reg::X(index)),
            }),
        }
    }

    pub(super) fn write(&mut self, reg: Reg, value: ValueId) {
        let (register, value) = match reg {
            Reg::Zero => return,
            Reg::Sp => (Arm64Reg::Sp, self.address(value)),
            Reg::X(index) => (Arm64Reg::X(index), value),
        };
        self.emit(Op::WriteRegister {
            register: Register::Arm64(register),
            value,
        });
    }

    pub(super) fn address(&mut self, value: ValueId) -> ValueId {
        self.value(|out| Op::IntToAddress { out, value })
    }

    pub(super) fn next(&mut self, pc: GuestAddress) -> Exit {
        Exit::NextPc(self.constant(Type::GuestAddress, pc.0))
    }

    pub(super) fn branch(
        &mut self,
        condition: ValueId,
        target: GuestAddress,
        next: GuestAddress,
    ) -> Exit {
        let yes = self.constant(Type::GuestAddress, target.0);
        let no = self.constant(Type::GuestAddress, next.0);
        Exit::NextPc(self.value(|out| Op::Select {
            out,
            condition,
            yes,
            no,
        }))
    }

    pub(super) fn binary(&mut self, op: IntOp, lhs: ValueId, rhs: ValueId) -> ValueId {
        self.value(|out| Op::Int { out, op, lhs, rhs })
    }

    pub(super) fn with_immediate(&mut self, op: IntOp, lhs: ValueId, imm: u64) -> ValueId {
        let rhs = self.integer(imm);
        self.binary(op, lhs, rhs)
    }

    pub(super) fn compare(
        &mut self,
        predicate: IntPredicate,
        lhs: ValueId,
        rhs: ValueId,
    ) -> ValueId {
        self.value(|out| Op::Compare {
            out,
            predicate,
            lhs,
            rhs,
        })
    }

    pub(super) fn test_zero(&mut self, value: ValueId, nonzero: bool) -> ValueId {
        let zero = self.integer(0);
        self.compare(
            if nonzero {
                IntPredicate::Ne
            } else {
                IntPredicate::Eq
            },
            value,
            zero,
        )
    }

    pub(super) fn cast(&mut self, value: ValueId, ty: Type) -> ValueId {
        self.value(|out| Op::IntCast { out, value, ty })
    }

    pub(super) fn shift_register(
        &mut self,
        value: ValueId,
        shift: RegisterShift,
        amount: u8,
        word: bool,
    ) -> ValueId {
        if amount == 0 {
            return value;
        }
        let count = self.integer(u64::from(amount));
        self.shifted(value, shift, count, word)
    }

    pub(super) fn shifted(
        &mut self,
        value: ValueId,
        shift: RegisterShift,
        count: ValueId,
        word: bool,
    ) -> ValueId {
        let value = if word {
            self.cast(value, Type::I32)
        } else {
            value
        };
        let op = match shift {
            RegisterShift::Left => ShiftOp::Left,
            RegisterShift::LogicalRight => ShiftOp::LogicalRight,
            RegisterShift::ArithmeticRight => ShiftOp::ArithmeticRight,
            RegisterShift::RotateRight => ShiftOp::RotateRight,
        };
        let result = self.value(|out| Op::Shift {
            out,
            value,
            count,
            op,
            rule: ShiftCount::ModuloWidth,
        });
        if word {
            self.cast(result, Type::I64)
        } else {
            result
        }
    }

    pub(super) fn logical(
        &mut self,
        kind: Logical,
        dst: Reg,
        lhs: ValueId,
        rhs: ValueId,
        word: bool,
    ) {
        let op = match kind {
            Logical::And | Logical::Ands => IntOp::And,
            Logical::Orr => IntOp::Or,
            Logical::Eor => IntOp::Xor,
        };
        let mut result = self.binary(op, lhs, rhs);
        if word {
            result = self.with_immediate(IntOp::And, result, u64::from(u32::MAX));
        }
        if kind == Logical::Ands {
            let flags = self.nz_flags(result, if word { 0 } else { 32 });
            self.write_flags(flags);
        }
        self.write(dst, result);
    }

    pub(super) fn arithmetic(
        &mut self,
        dst: Reg,
        lhs: ValueId,
        rhs: ValueId,
        sub: bool,
        flags: bool,
        word: bool,
    ) {
        let (lhs, rhs, result) = self.arithmetic_values(lhs, rhs, sub, word);
        if flags {
            let flags = self.arithmetic_flags(lhs, rhs, result, sub, if word { 0 } else { 32 });
            self.write_flags(flags);
        }
        self.write(dst, result);
    }

    pub(super) fn arithmetic_values(
        &mut self,
        mut lhs: ValueId,
        mut rhs: ValueId,
        sub: bool,
        word: bool,
    ) -> (ValueId, ValueId, ValueId) {
        if word {
            lhs = self.with_immediate(IntOp::And, lhs, u64::from(u32::MAX));
            rhs = self.with_immediate(IntOp::And, rhs, u64::from(u32::MAX));
        }
        let mut result = self.binary(if sub { IntOp::Sub } else { IntOp::Add }, lhs, rhs);
        if word {
            result = self.with_immediate(IntOp::And, result, u64::from(u32::MAX));
        }
        (lhs, rhs, result)
    }

    pub(super) fn access_scalar(
        &mut self,
        reg: Reg,
        address: ValueId,
        layout: MemoryLayout,
        load: bool,
    ) {
        let ty = layout.ty;
        let address = self.address(address);
        let access = if load {
            MemoryAccess::Read
        } else {
            MemoryAccess::Write
        };
        let guard = self.value(|out| Op::Guard {
            out,
            address,
            access,
            layout,
        });
        if load {
            let value = self.value(|out| Op::Load { out, guard, layout });
            let value = if ty != Type::I64 {
                self.cast(value, Type::I64)
            } else {
                value
            };
            self.write(reg, value);
        } else {
            let value = self.read(reg);
            let value = if ty != Type::I64 {
                self.cast(value, ty)
            } else {
                value
            };
            self.emit(Op::Store {
                guard,
                value,
                layout,
            });
        }
    }

    pub(super) fn load_signed(&mut self, reg: Reg, address: ValueId, size_log2: u8, word: bool) {
        let address = self.address(address);
        let ty = [Type::I8, Type::I16, Type::I32][usize::from(size_log2)];
        let layout = MemoryLayout { ty, ..QWORD };
        let guard = self.value(|out| Op::Guard {
            out,
            address,
            access: MemoryAccess::Read,
            layout,
        });
        let value = self.value(|out| Op::Load { out, guard, layout });
        let value = self.cast(value, Type::I64);
        let value = self.extend_register(value, 8 << size_log2, true);
        let value = if word {
            self.extend_register(value, 32, false)
        } else {
            value
        };
        self.write(reg, value);
    }

    pub(super) fn extend_word(&mut self, value: ValueId, extend: AddressExtend) -> ValueId {
        match extend {
            AddressExtend::UnsignedWord => self.extend_register(value, 32, false),
            AddressExtend::SignedWord => self.extend_register(value, 32, true),
            AddressExtend::Doubleword => value,
        }
    }

    pub(super) fn extend_register(&mut self, value: ValueId, bits: u8, signed: bool) -> ValueId {
        let padding = 64 - bits;
        if padding == 0 {
            value
        } else if signed {
            let low = self.shift_register(value, RegisterShift::Left, padding, false);
            self.shift_register(low, RegisterShift::ArithmeticRight, padding, false)
        } else {
            self.with_immediate(IntOp::And, value, u64::MAX >> padding)
        }
    }

    /// Adds an extended index, scaled by the access size when `scale` is set, to the base.
    pub(super) fn register_offset_address(
        &mut self,
        base: Reg,
        index: Reg,
        extend: AddressExtend,
        scale: bool,
        size_log2: u8,
        load: bool,
    ) -> ValueId {
        let base = self.memory_base(base, load);
        let index = self.read(index);
        let index = self.extend_word(index, extend);
        let offset = self.shift_register(
            index,
            RegisterShift::Left,
            if scale { size_log2 } else { 0 },
            false,
        );
        self.binary(IntOp::Add, base, offset)
    }

    pub(super) fn memory_base(&mut self, base: Reg, load: bool) -> ValueId {
        let value = self.read(base);
        if base == Reg::Sp {
            let address = self.address(value);
            let access = if load {
                MemoryAccess::Read
            } else {
                MemoryAccess::Write
            };
            self.emit(Op::CheckMemoryAlignment {
                address,
                alignment: 16,
                access,
            });
        }
        value
    }

    pub(super) fn shifted_mask(&mut self, value: ValueId, shift: u64, mask: u64) -> ValueId {
        let count = self.integer(shift);
        let value = self.value(|out| Op::Shift {
            out,
            op: ShiftOp::LogicalRight,
            value,
            count,
            rule: ShiftCount::Mask6,
        });
        self.with_immediate(IntOp::And, value, mask)
    }

    pub(super) fn mask_if(&mut self, condition: ValueId, mask: u64, no: ValueId) -> ValueId {
        let yes = self.integer(mask);
        self.value(|out| Op::Select {
            out,
            condition,
            yes,
            no,
        })
    }

    pub(super) fn nz_flags(&mut self, result: ValueId, sign_shift: u64) -> ValueId {
        let zero = self.integer(0);
        let n = self.shifted_mask(result, sign_shift, 1 << 31);
        let is_zero = self.compare(IntPredicate::Eq, result, zero);
        let z = self.mask_if(is_zero, 1 << 30, zero);
        self.binary(IntOp::Or, n, z)
    }

    pub(super) fn arithmetic_flags(
        &mut self,
        lhs: ValueId,
        rhs: ValueId,
        result: ValueId,
        sub: bool,
        sign_shift: u64,
    ) -> ValueId {
        let nz = self.nz_flags(result, sign_shift);
        let zero = self.integer(0);
        let carry = if sub {
            self.compare(IntPredicate::UnsignedLe, rhs, lhs)
        } else {
            self.compare(IntPredicate::UnsignedLt, result, lhs)
        };
        let c = self.mask_if(carry, 1 << 29, zero);
        let sign_change = self.binary(IntOp::Xor, lhs, result);
        let affected = self.binary(IntOp::Xor, if sub { lhs } else { result }, rhs);
        let overflow = self.binary(IntOp::And, sign_change, affected);
        let v = self.shifted_mask(overflow, sign_shift + 3, 1 << 28);
        let cv = self.binary(IntOp::Or, c, v);
        self.binary(IntOp::Or, nz, cv)
    }

    pub(super) fn write_flags(&mut self, flags: ValueId) {
        let value = self.cast(flags, Type::I32);
        self.emit(Op::WriteRegister {
            register: NZCV,
            value,
        });
    }

    pub(super) fn condition(&mut self, code: u8) -> ValueId {
        if code >= 14 {
            return self.constant(Type::I1, 1);
        }
        let flags = self.value(|out| Op::ReadRegister {
            out,
            register: NZCV,
        });
        let flags = self.cast(flags, Type::I64);
        let zero = self.integer(0);
        let bit = |ir: &mut Self, mask| {
            let value = ir.with_immediate(IntOp::And, flags, mask);
            ir.compare(IntPredicate::Ne, value, zero)
        };
        let result = match code >> 1 {
            0 => bit(self, 1 << 30), // EQ
            1 => bit(self, 1 << 29), // CS
            2 => bit(self, 1 << 31), // MI
            3 => bit(self, 1 << 28), // VS
            4 => {
                // HI
                let c = bit(self, 1 << 29);
                let z = bit(self, 1 << 30);
                let clear_z = self.invert(z);
                self.binary(IntOp::And, c, clear_z)
            }
            5 | 6 => {
                // GE, GT
                let n = bit(self, 1 << 31);
                let v = bit(self, 1 << 28);
                let equal = self.compare(IntPredicate::Eq, n, v);
                if code >> 1 == 5 {
                    equal
                } else {
                    let z = bit(self, 1 << 30);
                    let clear_z = self.invert(z);
                    self.binary(IntOp::And, equal, clear_z)
                }
            }
            _ => unreachable!("decoded four-bit condition"),
        };
        if code & 1 == 0 {
            result
        } else {
            self.invert(result)
        }
    }

    pub(super) fn invert(&mut self, value: ValueId) -> ValueId {
        let one = self.constant(Type::I1, 1);
        self.binary(IntOp::Xor, value, one)
    }
}
