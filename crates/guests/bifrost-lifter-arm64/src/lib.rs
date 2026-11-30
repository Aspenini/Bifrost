//! Lift the bare ARM64 scalar profile to verified-backend-neutral Bifröst IR.

mod builder;
mod control;
mod helpers;
mod integer;
mod memory;
mod simd;

use builder::Builder;
pub use helpers::{Arm64Helpers, INSTRUCTION_HELPER, INVALID_HELPER_DATA, UNSUPPORTED_FPCR};

use bifrost_core::{
    AbiId, Arm64CounterRegister, Arm64PointerAuth, CpuFeatureSet, FaultClass, GuestAddress,
    GuestIsa, GuestMemoryRead, GuestOs, GuestTarget, TargetError,
};
use bifrost_decoder_arm64::{
    AddressExtend, Bitfield, ConditionalElse, DecodeError, DecodedInstruction, ElementSource,
    Logical, Operand, Operation, PairAddressing, Reg, RegisterShift, VectorIntegerKind,
    VectorLogicalKind, decode, fetch,
};
use bifrost_ir::*;
use std::fmt;

const NZCV: Register = Register::Arm64(Arm64Reg::Nzcv);
const QWORD: MemoryLayout = MemoryLayout {
    ty: Type::I64,
    alignment: 1,
    endian: Endian::Little,
};

#[derive(Clone, Copy, Debug, Default)]
pub struct Arm64Lifter;

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LiftError {
    Decode(DecodeError),
    Target(TargetError),
    UnsupportedInstruction {
        pc: GuestAddress,
        word: u32,
        features: CpuFeatureSet,
    },
}

impl fmt::Display for LiftError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Decode(error) => error.fmt(f),
            Self::Target(error) => error.fmt(f),
            Self::UnsupportedInstruction { pc, word, features } => write!(
                f,
                "unsupported ARM64 instruction {word:#010x} at {:#x} ({features:?})",
                pc.0
            ),
        }
    }
}

impl std::error::Error for LiftError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Decode(error) => Some(error),
            Self::Target(error) => Some(error),
            _ => None,
        }
    }
}

/// The `Exit::Service` code for an instruction the runtime handles. The data is its word.
pub const SERVICE_INSTRUCTION: u32 = 1;

/// A runtime service requested by an ARM64 block exit.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Arm64Service {
    SupervisorCall {
        immediate: u16,
    },
    ReadCounter {
        register: Arm64CounterRegister,
        rt: u8,
    },
    PointerAuth(Arm64PointerAuth),
}

/// Decodes an `Exit::Service` request emitted by [`Arm64Lifter`] at `pc`.
pub fn service_request(code: u32, data: u64, pc: GuestAddress) -> Option<Arm64Service> {
    if code != SERVICE_INSTRUCTION {
        return None;
    }
    let word = u32::try_from(data).ok()?;
    match decode(word.to_le_bytes(), pc).ok()?.operation() {
        Operation::SupervisorCall { immediate } => Some(Arm64Service::SupervisorCall { immediate }),
        Operation::ReadCounter { register, rt } => Some(Arm64Service::ReadCounter { register, rt }),
        Operation::PointerAuth(operation) => Some(Arm64Service::PointerAuth(operation)),
        _ => None,
    }
}

impl InstructionLifter for Arm64Lifter {
    type Error = LiftError;
    fn guest_isa(&self) -> GuestIsa {
        GuestIsa::AArch64
    }

    /// Instruction synchronization barriers also end a block, so the next block is looked up
    /// again after them.
    fn lift_block_limited(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        features: &CpuFeatureSet,
        max_instructions: u32,
    ) -> Result<IrFunction, LiftError> {
        let mut block = BlockBuilder::new();
        let mut next = pc;
        while block.instruction_count() < max_instructions.max(1) {
            let lifted = fetch(memory, next)
                .map_err(LiftError::Decode)
                .and_then(|instruction| {
                    let barrier =
                        matches!(instruction.operation(), Operation::InstructionSyncBarrier);
                    Ok((self.lift(instruction, features)?, barrier))
                });
            let (function, barrier) = match lifted {
                Ok(lifted) => lifted,
                Err(error) if block.instruction_count() == 0 => return Err(error),
                Err(_) => break,
            };
            let continues = block
                .push(function)
                .expect("single-instruction lifts are contiguous single blocks");
            match block.next_pc() {
                Some(pc) if continues && !barrier => next = pc,
                _ => break,
            }
        }
        Ok(block.finish().expect("the first instruction was lifted"))
    }
}

impl Arm64Lifter {
    pub fn lift(
        &self,
        instruction: DecodedInstruction,
        features: &CpuFeatureSet,
    ) -> Result<IrFunction, LiftError> {
        let target = GuestTarget::new(
            GuestIsa::AArch64,
            GuestOs::None,
            AbiId::Bare,
            features.clone(),
        )
        .map_err(LiftError::Target)?;
        let pc = instruction.pc();
        let next = instruction.next_pc();
        let mut ir = Builder {
            pc,
            instructions: Vec::new(),
            next_id: 0,
        };
        let exit = match instruction.operation() {
            operation if helpers::uses_helper(&operation) => {
                ir.emit(Op::Helper {
                    helper: INSTRUCTION_HELPER,
                    data: u64::from(instruction.word()),
                });
                ir.next(next)
            }
            _ => match integer::lift(&mut ir, instruction)
                .or_else(|| memory::lift(&mut ir, instruction))
                .or_else(|| simd::lift(&mut ir, instruction))
                .or_else(|| control::lift(&mut ir, instruction))
            {
                Some(exit) => exit,
                None => {
                    return Err(LiftError::UnsupportedInstruction {
                        pc,
                        word: instruction.word(),
                        features: features.clone(),
                    });
                }
            },
        };
        Ok(IrFunction {
            target,
            entry: BlockId(0),
            blocks: vec![IrBlock {
                id: BlockId(0),
                span: CodeSpan { start: pc, len: 4 },
                parameters: vec![],
                instructions: ir.instructions,
                exit_pc: pc,
                exit,
            }],
        })
    }
}
