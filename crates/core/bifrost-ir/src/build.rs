//! Construction helpers for guest frontends.

use crate::{
    BlockBuilder, BlockId, CodeSpan, Exit, FrontendError, Instruction, IntOp, IntPredicate,
    IrBlock, IrFunction, MemoryAccess, MemoryLayout, Op, Register, ShiftCount, ShiftOp, Type,
    ValueId,
};
use bifrost_core::{GuestAddress, GuestTarget};

/// Emits the IR for one guest instruction as a single block. Every operation is placed at the
/// instruction's PC, and the block ends with one of the finishing methods.
#[derive(Debug)]
pub struct InstructionBuilder {
    target: GuestTarget,
    pc: GuestAddress,
    len: u32,
    instructions: Vec<Instruction>,
    next_value: u32,
}

impl InstructionBuilder {
    /// Starts the instruction of `len` bytes at `pc`.
    pub fn new(target: GuestTarget, pc: GuestAddress, len: u32) -> Self {
        Self {
            target,
            pc,
            len,
            instructions: Vec::new(),
            next_value: 0,
        }
    }

    pub const fn pc(&self) -> GuestAddress {
        self.pc
    }

    /// The address of the following instruction.
    pub const fn next_pc(&self) -> GuestAddress {
        GuestAddress(self.pc.0.wrapping_add(self.len as u64))
    }

    /// A value number that no operation has defined yet.
    pub fn fresh(&mut self) -> ValueId {
        let value = ValueId(self.next_value);
        self.next_value += 1;
        value
    }

    /// Appends an operation built by the caller, such as a helper call.
    pub fn op(&mut self, op: Op) {
        self.instructions.push(Instruction { pc: self.pc, op });
    }

    fn value(&mut self, make: impl FnOnce(ValueId) -> Op) -> ValueId {
        let out = self.fresh();
        self.op(make(out));
        out
    }

    pub fn constant(&mut self, ty: Type, bits: u128) -> ValueId {
        self.value(|out| Op::Const { out, ty, bits })
    }

    pub fn address(&mut self, address: GuestAddress) -> ValueId {
        self.constant(Type::GuestAddress, u128::from(address.0))
    }

    pub fn read(&mut self, register: Register) -> ValueId {
        self.value(|out| Op::ReadRegister { out, register })
    }

    pub fn write(&mut self, register: Register, value: ValueId) {
        self.op(Op::WriteRegister { register, value });
    }

    pub fn int(&mut self, op: IntOp, lhs: ValueId, rhs: ValueId) -> ValueId {
        self.value(|out| Op::Int { out, op, lhs, rhs })
    }

    pub fn compare(&mut self, predicate: IntPredicate, lhs: ValueId, rhs: ValueId) -> ValueId {
        self.value(|out| Op::Compare {
            out,
            predicate,
            lhs,
            rhs,
        })
    }

    pub fn shift(
        &mut self,
        op: ShiftOp,
        value: ValueId,
        count: ValueId,
        rule: ShiftCount,
    ) -> ValueId {
        self.value(|out| Op::Shift {
            out,
            op,
            value,
            count,
            rule,
        })
    }

    pub fn select(&mut self, condition: ValueId, yes: ValueId, no: ValueId) -> ValueId {
        self.value(|out| Op::Select {
            out,
            condition,
            yes,
            no,
        })
    }

    /// Truncates or zero-extends an integer.
    pub fn cast(&mut self, value: ValueId, ty: Type) -> ValueId {
        self.value(|out| Op::IntCast { out, value, ty })
    }

    /// Converts a 64-bit integer to a guest address.
    pub fn to_address(&mut self, value: ValueId) -> ValueId {
        self.value(|out| Op::IntToAddress { out, value })
    }

    /// Loads from a guest address value through its own access guard.
    pub fn load(&mut self, address: ValueId, layout: MemoryLayout) -> ValueId {
        let guard = self.value(|out| Op::Guard {
            out,
            address,
            access: MemoryAccess::Read,
            layout,
        });
        self.value(|out| Op::Load { out, guard, layout })
    }

    /// Stores to a guest address value through its own access guard.
    pub fn store(&mut self, address: ValueId, value: ValueId, layout: MemoryLayout) {
        let guard = self.value(|out| Op::Guard {
            out,
            address,
            access: MemoryAccess::Write,
            layout,
        });
        self.op(Op::Store {
            guard,
            value,
            layout,
        });
    }

    /// Adds `cycles`, a 64-bit value, to the cycle counter register `counter`.
    pub fn add_cycles(&mut self, counter: Register, cycles: ValueId) {
        let total = self.read(counter);
        let total = self.int(IntOp::Add, total, cycles);
        self.write(counter, total);
    }

    /// Adds a fixed number of cycles to the cycle counter register `counter`.
    pub fn charge_cycles(&mut self, counter: Register, cycles: u64) {
        let cycles = self.constant(Type::I64, u128::from(cycles));
        self.add_cycles(counter, cycles);
    }

    /// Continues at the following instruction, which lets a block grow past this one.
    pub fn finish_next(mut self) -> IrFunction {
        let next = self.address(self.next_pc());
        self.finish(Exit::NextPc(next))
    }

    /// Continues at a computed guest address, which ends the block.
    pub fn finish_jump(self, target: ValueId) -> IrFunction {
        self.finish(Exit::NextPc(target))
    }

    /// Ends the instruction with any exit.
    pub fn finish(self, exit: Exit) -> IrFunction {
        IrFunction {
            target: self.target,
            entry: BlockId(0),
            blocks: vec![IrBlock {
                id: BlockId(0),
                span: CodeSpan {
                    start: self.pc,
                    len: self.len,
                },
                parameters: Vec::new(),
                instructions: self.instructions,
                exit_pc: self.pc,
                exit,
            }],
        }
    }

    /// Hands the instruction to the embedder as a service request. The guest PC stays at
    /// the instruction, which therefore has no operations of its own.
    pub fn finish_service(self, code: u32, data: u64) -> Result<IrFunction, FrontendError> {
        if !self.instructions.is_empty() {
            return Err(FrontendError::Other(
                "a service instruction cannot have operations at its own PC".into(),
            ));
        }
        Ok(self.finish(Exit::Service { code, data }))
    }
}

/// Lifts straight-line instructions starting at `pc` with `lift_one`, following the
/// [`crate::InstructionLifter::lift_block_limited`] contract. The block ends at the first
/// instruction that does not fall through, at `max_instructions`, or before an instruction
/// that fails to lift. Only a failure at `pc` is returned.
pub fn lift_straight_line(
    pc: GuestAddress,
    max_instructions: u32,
    mut lift_one: impl FnMut(GuestAddress) -> Result<IrFunction, FrontendError>,
) -> Result<IrFunction, FrontendError> {
    let mut block = BlockBuilder::new();
    let mut next = pc;
    while block.instruction_count() < max_instructions.max(1) {
        let function = match lift_one(next) {
            Ok(function) => function,
            Err(error) if block.instruction_count() == 0 => return Err(error),
            Err(_) => break,
        };
        let continues = block.push(function).map_err(|error| {
            FrontendError::Other(format!("cannot join instructions: {error:?}").into())
        })?;
        let Some(following) = block.next_pc() else {
            break;
        };
        next = following;
        if !continues {
            break;
        }
    }
    block
        .finish()
        .ok_or_else(|| FrontendError::Other("no instruction was lifted".into()))
}
