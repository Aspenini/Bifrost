//! Fixed-width decoder for Bifröst's bare A64 scalar profile.
use bifrost_core::{
    Arm64CounterRegister, Arm64PointerAction, Arm64PointerAuth, Arm64PointerKey,
    Arm64PointerModifier, GuestAddress, GuestMemoryRead, MemoryError,
};
use std::fmt;

pub const INSTRUCTION_BYTES: u64 = 4;

mod branch;
mod float;
mod integer;
mod memory;
mod operation;
mod simd;
mod system;

pub use operation::*;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct DecodedInstruction {
    pc: GuestAddress,
    word: u32,
    operation: Operation,
}

impl DecodedInstruction {
    pub const fn pc(self) -> GuestAddress {
        self.pc
    }
    pub const fn word(self) -> u32 {
        self.word
    }
    pub const fn operation(self) -> Operation {
        self.operation
    }
    pub const fn bytes(self) -> [u8; 4] {
        self.word.to_le_bytes()
    }
    pub const fn next_pc(self) -> GuestAddress {
        GuestAddress(self.pc.0.wrapping_add(INSTRUCTION_BYTES))
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum DecodeError {
    Alignment(GuestAddress),
    Fetch {
        pc: GuestAddress,
        source: MemoryError,
    },
}

impl fmt::Display for DecodeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Alignment(pc) => write!(f, "unaligned ARM64 instruction fetch at {:#x}", pc.0),
            Self::Fetch { pc, source } => {
                write!(f, "ARM64 instruction fetch at {:#x}: {source}", pc.0)
            }
        }
    }
}

impl std::error::Error for DecodeError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Fetch { source, .. } => Some(source),
            Self::Alignment(_) => None,
        }
    }
}

pub fn fetch(
    memory: &dyn GuestMemoryRead,
    pc: GuestAddress,
) -> Result<DecodedInstruction, DecodeError> {
    check_pc(pc)?;
    let mut bytes = [0; 4];
    memory
        .fetch(pc, &mut bytes)
        .map_err(|source| DecodeError::Fetch { pc, source })?;
    decode(bytes, pc)
}

pub fn decode(bytes: [u8; 4], pc: GuestAddress) -> Result<DecodedInstruction, DecodeError> {
    check_pc(pc)?;
    let word = u32::from_le_bytes(bytes);
    Ok(DecodedInstruction {
        pc,
        word,
        operation: operation(word, pc),
    })
}

fn check_pc(pc: GuestAddress) -> Result<(), DecodeError> {
    if pc.0.is_multiple_of(INSTRUCTION_BYTES) {
        Ok(())
    } else {
        Err(DecodeError::Alignment(pc))
    }
}

fn reg(bits: u32, sp: bool) -> Reg {
    match (bits & 31, sp) {
        (31, true) => Reg::Sp,
        (31, false) => Reg::Zero,
        (n, _) => Reg::X(n as u8),
    }
}

fn sign_extend(bits: u32, width: u32) -> i64 {
    let shift = 32 - width;
    i64::from(((bits << shift) as i32) >> shift)
}

fn relative(pc: GuestAddress, bits: u32, width: u32) -> GuestAddress {
    GuestAddress(pc.0.wrapping_add_signed(sign_extend(bits, width) * 4))
}

fn arithmetic(word: u32, dst: Reg, lhs: Reg, rhs: Operand) -> Operation {
    let sub = word & (1 << 30) != 0;
    let flags = word & (1 << 29) != 0;
    if word >> 31 == 0 {
        Operation::ArithmeticWord {
            dst,
            lhs,
            rhs,
            sub,
            flags,
        }
    } else {
        Operation::Arithmetic {
            dst,
            lhs,
            rhs,
            sub,
            flags,
        }
    }
}

fn logical_immediate_mask(instruction: u32, bits: u32) -> Option<u64> {
    let n = (instruction >> 22) & 1;
    let immr = (instruction >> 16) & 0x3f;
    let imms = (instruction >> 10) & 0x3f;
    // The first set bit of N:~imms determines the width of a repeated element.
    let len = ((n << 6) | (!imms & 0x3f)).checked_ilog2()?;
    let width = 1 << len;
    if width < 2 || width > bits {
        return None;
    }
    let ones = (imms & (width - 1)) + 1;
    if ones == width {
        return None;
    }
    let rotation = immr & (width - 1);
    let mut element = (1_u64 << ones) - 1;
    if rotation != 0 {
        element = (element >> rotation) | (element << (width - rotation));
        element &= u64::MAX >> (64 - width);
    }
    let mut mask = 0;
    for offset in (0..bits).step_by(width as usize) {
        mask |= element << offset;
    }
    Some(mask)
}

fn logical_kind(word: u32) -> Logical {
    match (word >> 29) & 3 {
        0 => Logical::And,
        1 => Logical::Orr,
        2 => Logical::Eor,
        _ => Logical::Ands,
    }
}

/// Tries each instruction class in turn. The classes have disjoint encodings.
fn operation(word: u32, pc: GuestAddress) -> Operation {
    system::decode(word)
        .or_else(|| simd::decode(word))
        .or_else(|| float::decode(word))
        .or_else(|| integer::decode(word, pc))
        .or_else(|| memory::decode(word))
        .or_else(|| branch::decode(word, pc))
        .unwrap_or(Operation::Unsupported)
}
