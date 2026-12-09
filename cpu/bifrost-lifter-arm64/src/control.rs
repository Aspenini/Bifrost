//! Lifts ARM64 branches, system registers, barriers and runtime service requests.

use super::*;

/// Returns `None` when the operation belongs to another instruction class.
pub(super) fn lift(ir: &mut Builder, instruction: DecodedInstruction) -> Option<Exit> {
    let next = instruction.next_pc();
    Some(match instruction.operation() {
        Operation::Branch { target, link } => {
            if link {
                let lr = ir.integer(next.0);
                ir.write(Reg::X(30), lr);
            }
            ir.next(target)
        }
        Operation::BranchFlags { target, condition } => {
            let take = ir.condition(condition);
            ir.branch(take, target, next)
        }
        Operation::BranchZero {
            target,
            reg,
            nonzero,
        }
        | Operation::BranchZeroWord {
            target,
            reg,
            nonzero,
        } => {
            let mut value = ir.read(reg);
            if matches!(instruction.operation(), Operation::BranchZeroWord { .. }) {
                value = ir.with_immediate(IntOp::And, value, u64::from(u32::MAX));
            }
            let take = ir.test_zero(value, nonzero);
            ir.branch(take, target, next)
        }
        Operation::BranchBit {
            target,
            reg,
            bit,
            nonzero,
        } => {
            let value = ir.read(reg);
            let value = ir.with_immediate(IntOp::And, value, 1 << bit);
            let take = ir.test_zero(value, nonzero);
            ir.branch(take, target, next)
        }
        Operation::Return(reg) | Operation::BranchRegister { reg, .. } => {
            let destination = ir.read(reg);
            if matches!(
                instruction.operation(),
                Operation::BranchRegister { link: true, .. }
            ) {
                let lr = ir.integer(next.0);
                ir.write(Reg::X(30), lr);
            }
            Exit::NextPc(ir.address(destination))
        }
        Operation::SupervisorCall { .. }
        | Operation::ReadCounter { .. }
        | Operation::PointerAuth(_) => Exit::Service {
            code: SERVICE_INSTRUCTION,
            data: u64::from(instruction.word()),
        },
        Operation::ReadThreadPointer { dst, read_only } => {
            let register = Register::Arm64(if read_only {
                Arm64Reg::TpidrroEl0
            } else {
                Arm64Reg::TpidrEl0
            });
            let pointer = ir.value(|out| Op::ReadRegister { out, register });
            let bits = ir.value(|out| Op::AddressToInt {
                out,
                value: pointer,
            });
            ir.write(dst, bits);
            ir.next(next)
        }
        Operation::WriteThreadPointer { src } => {
            let bits = ir.read(src);
            let value = ir.address(bits);
            ir.emit(Op::WriteRegister {
                register: Register::Arm64(Arm64Reg::TpidrEl0),
                value,
            });
            ir.next(next)
        }
        Operation::Fence => {
            ir.emit(Op::Fence);
            ir.next(next)
        }
        // Blocks end after the barrier, and the executor checks code generations
        // before it runs the next translated block.
        Operation::InstructionSyncBarrier => ir.next(next),
        Operation::Undefined => Exit::Fault(FaultClass::IllegalInstruction),
        _ => return None,
    })
}
