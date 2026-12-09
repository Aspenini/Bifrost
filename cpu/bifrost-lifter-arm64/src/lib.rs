//! Lift the bare ARM64 scalar profile to verified-backend-neutral Bifröst IR.
//!
//! # Raw ARM64 profile
//!
//! The raw profile uses little-endian A64 instructions and serialized execution over owned normal
//! guest memory. Every instruction fetch requires four-byte PC alignment and execute permission.
//! The decoder preserves the instruction word and PC. It reports words outside the listed profile
//! as unsupported. UDF produces a guest illegal-instruction fault.
//!
//! | Family | Accepted forms |
//! | --- | --- |
//! | MOV | MOVZ, MOVN and MOVK to W or X registers, and MOV from a W or X register via the unshifted ORR alias |
//! | Arithmetic | 32-bit and 64-bit ADD, ADDS, SUB and SUBS with imm12 (optional LSL #12) or register LSL, LSR and ASR, including CMP/CMN and immediate moves to/from WSP or SP |
//! | Multiply | 32-bit and 64-bit MADD and MSUB, including MUL and MNEG |
//! | Address generation | ADR and ADRP |
//! | Logical | 32-bit and 64-bit AND, ORR, EOR and ANDS with a bitmask immediate or shifted register, plus shifted-register BIC, ORN, EON and BICS |
//! | Bitfield | 32-bit and 64-bit BFM, SBFM and UBFM, including immediate shift and sign-extension aliases. EXTR includes the immediate ROR alias. |
//! | Bit operations | 32-bit and 64-bit RBIT, CLZ, CLS, REV, and REV16, plus REV32 on 64-bit registers. |
//! | Checksums | CRC32 and CRC32C with byte, halfword, word, and doubleword input. |
//! | Variable shifts | 32-bit and 64-bit LSLV, LSRV, ASRV and RORV |
//! | Conditional select | 32-bit and 64-bit CSEL, CSINC, CSINV and CSNEG |
//! | Conditional compare | 32-bit and 64-bit CCMP and CCMN with a register or immediate |
//! | Memory | 32-bit and 64-bit unsigned scaled immediate and signed pre/post-indexed LDR/STR, signed unscaled immediate LDUR/STUR, unsigned immediate LDRB/STRB, and signed unscaled immediate LDURB/STURB with Xn or SP base |
//! | Register-offset memory | Unsigned byte, halfword, word and doubleword loads and stores, plus LDRSB, LDRSH and LDRSW, with Xn or SP base and UXTW, SXTW, SXTX or LSL offset. |
//! | Paired memory | 32-bit and 64-bit general-purpose pairs and 32-bit, 64-bit and 128-bit SIMD pairs. Supports signed-offset, pre-index and post-index forms with an Xn or SP base and distinct LDP destinations. |
//! | Atomic memory | LDADD, LDCLR, LDSET, and SWP for 8-, 16-, 32-, and 64-bit values, including acquire and release forms and zero-register destinations. |
//! | SIMD scalar and vector transfers | B, H, S, D and Q loads and stores with scaled or unscaled immediate offsets, including pre-index and post-index writeback, or with a register offset using UXTW, SXTW, SXTX or LSL and an optional access-size scale. FMOV supports S/D immediates, same-width S/D register moves, and bit transfers between W/S or X/D registers. |
//! | SIMD population count and reduction | CNT counts set bits in each byte of 8B and 16B vectors. ADDV sums byte, halfword, or word lanes into a scalar, wrapping at the lane width. Both instructions clear unused destination bits. |
//! | Scalar floating point | Binary32 and binary64 fused multiply-add/subtract (FMADD, FMSUB, FNMADD, FNMSUB), FADD, FSUB, FMUL, FDIV, FMAX, FMIN, FMAXNM, FMINNM, FCMP, FCMPE, FCCMP, FCCMPE and FCSEL, and unscaled SCVTF/UCVTF from W/X registers. Both backends run these instructions through the ARM64 frontend's IR helper, with one exact rounding path, with cumulative FPSR flags, FPCR rounding modes, default-NaN, and flush-to-zero support. Other FPCR controls are reported as unsupported. |
//! | SIMD immediates and lane copies | Integer MOVI, including byte masks in 64-bit lanes. Vector-element INS copies a byte, halfword, word, or doubleword lane and preserves the other destination lanes. REV16, REV32, and REV64 reverse the byte, halfword, or word elements in each 16-, 32-, or 64-bit container of 64-bit and 128-bit vectors. |
//! | SIMD integer arithmetic and logic | ADD, SUB, CMEQ, CMGT, CMGE, CMHI, CMHS, and CMTST on byte, halfword, word, and doubleword lanes. MUL, SMAX, SMIN, UMAX, and UMIN on byte, halfword, and word lanes. Comparisons write all ones to lanes where they hold. AND, BIC, ORR, ORN, EOR, BSL, BIT, and BIF operate on 64-bit and 128-bit vectors. 64-bit forms clear the upper half. |
//! | SIMD element moves | DUP from an element or a W/X register, INS from a W/X register, UMOV, SMOV, and scalar DUP (MOV) from an element. |
//! | SIMD lanes | Single-register LD1/ST1 for one B/H/S/D lane, including immediate and register post-index forms. |
//! | Floating-point system registers | MRS and MSR for FPCR and FPSR in the base AArch64 profile. Guest writes ignore reserved bits. |
//! | Floating-point precision and unary operations | Scalar FSQRT and FCVT between binary32 and binary64. FABS and FNEG for scalars and 2S/4S/2D vectors in the supported FPCR profile. |
//! | Integer and floating-point conversions | Unscaled SCVTF, UCVTF, FCVTZS, and FCVTZU with binary32 or binary64 and W/X registers or SIMD S/D, 2S/4S/2D lanes. Float-to-integer conversions saturate and update cumulative exception flags. Scalar SCVTF, UCVTF, FCVTZS, and FCVTZU also convert between W/X fixed-point values and S/D registers with 1 to 64 fractional bits, or up to 32 for W registers. |
//! | Branch | B, BL, B.cond, BR, BLR, 32-bit and 64-bit CBZ/CBNZ, TBZ/TBNZ, RET Xn |
//! | Miscellaneous | NOP, DMB ISH, DSB ISH, DSB SY, ISB SY, UDF. ISB uses the raw runtime's instruction boundary and translated-code generation checks. |
//! | Supervisor call | SVC with a 16-bit immediate, reported to the caller as an execution exit |
//! | Pointer authentication | Register PAC/AUT, PACIASP/PACIBSP, AUTIASP/AUTIBSP, RETAA/RETAB and XPACI/XPACD/XPACLRI produce typed host exits before modifying guest state |
//!
//! Register 31 denotes SP where the immediate arithmetic encoding permits it and XZR in the listed
//! zero-register forms. ADDS/SUBS set N, Z, C and V without changing SP. SUBS sets C when there is
//! no unsigned borrow. BL writes the next guest PC to X30, and RET reads its destination register.
//! The next fetch detects a misaligned return destination.
//!
//! The memory profile orders guest accesses within a serialized execution session. Both backends
//! enforce 16-byte stack-pointer alignment before applying an offset and support the DMB ISH fence.
//! SIMD register pairs check the full memory range before updating registers or committing a store.
//! The baseline profile requires no optional ISA features.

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
