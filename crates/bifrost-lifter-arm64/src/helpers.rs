//! Runtime helpers for ARM64 instructions that IR does not express directly.

mod crc;
mod float;

use bifrost_core::{CpuState, GuestAddress};
use bifrost_decoder_arm64::{Operation, decode};
use bifrost_ir::{HelperFailure, HelperId, StateHelpers};

/// Executes the instruction word in the operation data on the thread's registers.
pub const INSTRUCTION_HELPER: HelperId = HelperId(1);

/// The FPCR enables behavior outside the modeled profile. The detail holds the FPCR value.
pub const UNSUPPORTED_FPCR: u32 = 1;
/// The operation data does not encode an instruction that has a helper.
pub const INVALID_HELPER_DATA: u32 = 2;

/// Implements the helpers emitted by [`crate::Arm64Lifter`]: floating-point arithmetic,
/// comparisons and conversions with FPCR rounding and FPSR status, and CRC32 checksums.
#[derive(Clone, Copy, Debug, Default)]
pub struct Arm64Helpers;

impl StateHelpers for Arm64Helpers {
    fn call(
        &self,
        helper: HelperId,
        data: u64,
        pc: GuestAddress,
        cpu: &mut CpuState,
    ) -> Result<(), HelperFailure> {
        let failure = |code| HelperFailure {
            helper,
            code,
            detail: data,
        };
        if helper != INSTRUCTION_HELPER {
            return Err(failure(HelperFailure::UNAVAILABLE));
        }
        let CpuState::AArch64(cpu) = cpu else {
            return Err(failure(INVALID_HELPER_DATA));
        };
        let word = u32::try_from(data).map_err(|_| failure(INVALID_HELPER_DATA))?;
        let instruction =
            decode(word.to_le_bytes(), pc).map_err(|_| failure(INVALID_HELPER_DATA))?;
        match instruction.operation() {
            Operation::FloatMultiplyAdd(op) => float::multiply_add(cpu, op),
            Operation::IntegerToFloat(op) => float::integer_to_float(cpu, op),
            Operation::FloatToInteger(op) => float::float_to_integer(cpu, op),
            Operation::FloatBinary(op) => float::binary(cpu, op),
            Operation::FloatCompare(op) => float::compare(cpu, op),
            Operation::FloatUnary(op) => float::unary(cpu, op),
            Operation::FloatConvert(op) => float::convert(cpu, op),
            Operation::Crc32(op) => {
                crc::execute(cpu, op);
                Ok(())
            }
            _ => Err(failure(INVALID_HELPER_DATA)),
        }
    }
}

/// Whether the lifter executes `operation` through [`INSTRUCTION_HELPER`].
pub(crate) const fn uses_helper(operation: &Operation) -> bool {
    matches!(
        operation,
        Operation::FloatMultiplyAdd(_)
            | Operation::IntegerToFloat(_)
            | Operation::FloatToInteger(_)
            | Operation::FloatBinary(_)
            | Operation::FloatCompare(_)
            | Operation::FloatUnary(_)
            | Operation::FloatConvert(_)
            | Operation::Crc32(_)
    )
}
