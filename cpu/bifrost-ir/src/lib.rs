//! Bifröst IR v1, a typed, block-local SSA representation of guest effects.
//!
//! # Verification and execution
//!
//! [`IrFunction::verify`] checks an in-memory function before a backend can consume it.
//! Local values are defined once and used only after their definition in the same block.
//! Edges pass typed arguments to the destination block's parameters. Every block must be
//! reachable from the entry. Guest PCs are nondecreasing within their checked code span.
//!
//! Integers wrap at their declared width, and comparisons specify signedness. Shifts and
//! rotates follow their encoded count rule. Guest addresses have a distinct type and convert
//! explicitly to or from `I64`. Register operations name an architectural register and
//! respect its declared type and width. Feature requirements belong to the target profile,
//! and each backend checks its own lowering support.
//!
//! Each memory guard pairs with one load or store at the same guest PC, with matching type,
//! alignment, endianness, and access kind. The access checks the current guest mapping and
//! permissions. Backends preserve the order of checked accesses, register writes, and fences.
//! To get precise restart state, a frontend places checks and potentially faulting accesses
//! before the architectural writes they guard.
//!
//! [`Exit::Service`] returns a frontend-defined request with the guest PC at the service
//! instruction. [`Op::Helper`] can update registers in the block, with earlier writes visible
//! to the helper and later reads seeing its results. [`Op::ExitIf`] retires the current
//! instruction and skips later work when its condition holds. [`Op::Deadline`] exposes the
//! current run's cycle deadline to compiled code.
//!
//! [`BlockBuilder`] joins instructions into a straight-line block. [`optimize`] folds constants
//! using [`eval`], simplifies identities, and removes unused pure operations. Observable
//! effects and per-instruction PCs remain available for bounded execution and tracing.

mod block;
mod build;
pub mod eval;
mod frontend;
mod helper;
mod optimize;
mod remap;
mod verify;

use bifrost_core::{
    CpuFeature, CpuFeatureSet, FaultClass, GuestAddress, GuestIsa, GuestMemoryRead, GuestTarget,
    RegisterKind, RegisterSpec,
};
pub use block::{BlockBuildError, BlockBuilder};
pub use build::{InstructionBuilder, lift_straight_line};
pub use frontend::{FrontendError, GuestFrontend};
pub use helper::{HelperFailure, HelperId, NoHelpers, StateHelpers};
pub use optimize::optimize;
use std::fmt;
pub use verify::{VerifiedIrBlock, VerifiedIrFunction, VerifyError, VerifyErrorKind};

/// The default upper bound on guest instructions in one lifted block.
pub const MAX_BLOCK_INSTRUCTIONS: u32 = 32;

pub const IR_VERSION: u32 = 1;

/// A guest frontend borrows memory for decoding and emits unverified IR for the caller.
/// It must fetch instructions through the execute-permission path of guest memory.
pub trait InstructionLifter {
    type Error: std::error::Error + Send + Sync + 'static;

    fn guest_isa(&self) -> GuestIsa;

    /// Lifts the straight-line block at `pc`, up to [`MAX_BLOCK_INSTRUCTIONS`] guest instructions.
    fn lift_block(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        features: &CpuFeatureSet,
    ) -> Result<IrFunction, Self::Error> {
        self.lift_block_limited(memory, pc, features, MAX_BLOCK_INSTRUCTIONS)
    }

    /// Lifts at least one and at most `max_instructions` guest instructions starting at `pc`.
    ///
    /// A block ends after an instruction that does not fall through to the next one, before an
    /// instruction that cannot be fetched or lifted, or at the limit. Only a failure at `pc`
    /// itself is reported as an error. A runtime that intercepts guest addresses between
    /// instructions must therefore only intercept addresses reached by a control transfer.
    fn lift_block_limited(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        features: &CpuFeatureSet,
        max_instructions: u32,
    ) -> Result<IrFunction, Self::Error>;
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Type {
    I1,
    I8,
    I16,
    I32,
    I64,
    I128,
    F32,
    F64,
    V64,
    V128,
    /// A memory layout for two vectors. It cannot be used as an SSA value.
    V128Pair,
    GuestAddress,
}

impl Type {
    pub const fn bit_width(self) -> u32 {
        match self {
            Self::I1 => 1,
            Self::I8 => 8,
            Self::I16 => 16,
            Self::I32 | Self::F32 => 32,
            Self::I64 | Self::F64 | Self::V64 | Self::GuestAddress => 64,
            Self::I128 | Self::V128 => 128,
            Self::V128Pair => 256,
        }
    }

    pub const fn is_integer(self) -> bool {
        matches!(
            self,
            Self::I1 | Self::I8 | Self::I16 | Self::I32 | Self::I64 | Self::I128
        )
    }

    /// Byte width of values permitted in guest memory operations.
    pub const fn storage_bytes(self) -> Option<u8> {
        match self {
            Self::I1 => None,
            _ => Some((self.bit_width() / 8) as u8),
        }
    }
}

/// The IR type of a custom register: the smallest integer type that holds an integer register's
/// width, a guest address, or a vector.
pub const fn custom_register_type(spec: &RegisterSpec) -> Type {
    match (spec.kind, spec.bits) {
        (RegisterKind::Integer, 1) => Type::I1,
        (RegisterKind::Integer, 2..=8) => Type::I8,
        (RegisterKind::Integer, 9..=16) => Type::I16,
        (RegisterKind::Integer, 17..=32) => Type::I32,
        (RegisterKind::Integer, 33..=64) => Type::I64,
        (RegisterKind::Integer, _) => Type::I128,
        (RegisterKind::Address, _) => Type::GuestAddress,
        (RegisterKind::Vector, 64) => Type::V64,
        (RegisterKind::Vector, _) => Type::V128,
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct BlockId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ValueId(pub u32);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Parameter {
    pub value: ValueId,
    pub ty: Type,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CodeSpan {
    pub start: GuestAddress,
    pub len: u32,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum X86Reg {
    Gpr(u8),
    Xmm(u8),
    Rflags,
    FsBase,
    GsBase,
    Mxcsr,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Arm64Reg {
    X(u8),
    V(u8),
    Sp,
    Nzcv,
    TpidrEl0,
    TpidrroEl0,
    Fpcr,
    Fpsr,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Register {
    X86(X86Reg),
    Arm64(Arm64Reg),
    /// Entry `i` of a custom architecture's [`bifrost_core::RegisterLayout`].
    Custom(u16),
}

impl Register {
    /// The IR type of the register in `target`. A custom integer register uses the smallest
    /// integer type that holds its width, and writes keep only the declared bits.
    pub fn ty_for_target(self, target: &GuestTarget) -> Option<Type> {
        if let Self::Custom(index) = self {
            return Some(custom_register_type(target.register_layout()?.get(index)?));
        }
        self.ty_for(target.isa())
    }

    fn ty_for(self, isa: GuestIsa) -> Option<Type> {
        match (isa, self) {
            (GuestIsa::X86_32, Self::X86(X86Reg::Gpr(i))) if i < 8 => Some(Type::I32),
            (GuestIsa::X86_32, Self::X86(X86Reg::Rflags)) => Some(Type::I32),
            (GuestIsa::X86_64, Self::X86(X86Reg::Gpr(i))) if i < 16 => Some(Type::I64),
            (GuestIsa::X86_64, Self::X86(X86Reg::Xmm(i))) if i < 16 => Some(Type::V128),
            (GuestIsa::X86_64, Self::X86(X86Reg::Rflags)) => Some(Type::I64),
            (GuestIsa::X86_64, Self::X86(X86Reg::FsBase | X86Reg::GsBase)) => {
                Some(Type::GuestAddress)
            }
            (GuestIsa::X86_64, Self::X86(X86Reg::Mxcsr)) => Some(Type::I32),
            (GuestIsa::AArch64, Self::Arm64(Arm64Reg::X(i))) if i < 31 => Some(Type::I64),
            (GuestIsa::AArch64, Self::Arm64(Arm64Reg::V(i))) if i < 32 => Some(Type::V128),
            (
                GuestIsa::AArch64,
                Self::Arm64(Arm64Reg::Sp | Arm64Reg::TpidrEl0 | Arm64Reg::TpidrroEl0),
            ) => Some(Type::GuestAddress),
            (GuestIsa::AArch64, Self::Arm64(Arm64Reg::Nzcv | Arm64Reg::Fpcr | Arm64Reg::Fpsr)) => {
                Some(Type::I32)
            }
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntOp {
    Add,
    Sub,
    Mul,
    MulHighUnsigned,
    MulHighSigned,
    /// Return zero when the divisor is zero.
    DivUnsigned,
    /// Return zero for a zero divisor and the dividend for signed overflow.
    DivSigned,
    And,
    Or,
    Xor,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IntPredicate {
    Eq,
    Ne,
    SignedLt,
    SignedLe,
    UnsignedLt,
    UnsignedLe,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShiftOp {
    Left,
    LogicalRight,
    ArithmeticRight,
    RotateLeft,
    RotateRight,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ShiftCount {
    /// Keep the lowest five or six bits (e.g. x86 scalar shifts).
    Mask5,
    Mask6,
    /// Reduce the unsigned count modulo the value's bit width.
    ModuloWidth,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Endian {
    Little,
    Big,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryAccess {
    Read,
    Write,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum AddressConstraint {
    Canonical48,
}

/// The ordered access sequence is part of the IR. This form has no atomic operations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct MemoryLayout {
    pub ty: Type,
    pub alignment: u8,
    pub endian: Endian,
}

impl MemoryLayout {
    pub const I64_PAIR_LE: Self = Self {
        ty: Type::I128,
        alignment: 1,
        endian: Endian::Little,
    };
    pub const V128_PAIR_LE: Self = Self {
        ty: Type::V128Pair,
        alignment: 1,
        endian: Endian::Little,
    };
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Op {
    RequireFeature(CpuFeature),
    /// Orders prior and subsequent guest data accesses in the serialized memory profile.
    Fence,
    Const {
        out: ValueId,
        ty: Type,
        bits: u128,
    },
    Int {
        out: ValueId,
        op: IntOp,
        lhs: ValueId,
        rhs: ValueId,
    },
    Compare {
        out: ValueId,
        predicate: IntPredicate,
        lhs: ValueId,
        rhs: ValueId,
    },
    Shift {
        out: ValueId,
        op: ShiftOp,
        value: ValueId,
        count: ValueId,
        rule: ShiftCount,
    },
    ReverseBits {
        out: ValueId,
        value: ValueId,
    },
    CountLeadingBits {
        out: ValueId,
        value: ValueId,
        sign: bool,
    },
    Select {
        out: ValueId,
        condition: ValueId,
        yes: ValueId,
        no: ValueId,
    },
    IntToAddress {
        out: ValueId,
        value: ValueId,
    },
    AddressToInt {
        out: ValueId,
        value: ValueId,
    },
    /// Truncates or zero-extends an integer to the target integer type.
    IntCast {
        out: ValueId,
        value: ValueId,
        ty: Type,
    },
    /// Take the least significant bits of a V128 value as a scalar integer.
    VectorLow {
        out: ValueId,
        value: ValueId,
        ty: Type,
    },
    /// Put a scalar integer in the low bits of a zero-filled V128 value.
    VectorFromLow {
        out: ValueId,
        value: ValueId,
    },
    /// Count set bits independently in each byte of a V128 value.
    VectorCountOnes {
        out: ValueId,
        value: ValueId,
    },
    VectorExtract {
        out: ValueId,
        vector: ValueId,
        lane: u8,
        ty: Type,
    },
    VectorInsert {
        out: ValueId,
        vector: ValueId,
        lane: u8,
        value: ValueId,
    },
    /// Checks an instruction target before committing effects, optionally only on a taken edge.
    CheckTarget {
        address: ValueId,
        when: Option<ValueId>,
        constraint: AddressConstraint,
    },
    /// Check a base address before applying an instruction's memory offset.
    CheckMemoryAlignment {
        address: ValueId,
        alignment: u8,
        access: MemoryAccess,
    },
    ReadRegister {
        out: ValueId,
        register: Register,
    },
    WriteRegister {
        register: Register,
        value: ValueId,
    },
    /// Pairs a guest address with the runtime check performed by one access at this PC.
    Guard {
        out: ValueId,
        address: ValueId,
        access: MemoryAccess,
        layout: MemoryLayout,
    },
    Load {
        out: ValueId,
        guard: ValueId,
        layout: MemoryLayout,
    },
    Store {
        guard: ValueId,
        value: ValueId,
        layout: MemoryLayout,
    },
    CompareExchange {
        out: ValueId,
        guard: ValueId,
        expected: ValueId,
        replacement: ValueId,
        layout: MemoryLayout,
    },
    AtomicSwap {
        out: ValueId,
        guard: ValueId,
        replacement: ValueId,
        layout: MemoryLayout,
    },
    AtomicAdd {
        out: ValueId,
        guard: ValueId,
        addend: ValueId,
        layout: MemoryLayout,
    },
    AtomicBitUpdate {
        out: ValueId,
        guard: ValueId,
        mask: ValueId,
        set: bool,
        layout: MemoryLayout,
    },
    /// Read one contiguous 16-byte range into two little-endian scalar values.
    LoadPair64 {
        first: ValueId,
        second: ValueId,
        guard: ValueId,
    },
    /// Write two little-endian scalar values as one contiguous 16-byte range.
    StorePair64 {
        first: ValueId,
        second: ValueId,
        guard: ValueId,
    },
    LoadPair128 {
        first: ValueId,
        second: ValueId,
        guard: ValueId,
    },
    StorePair128 {
        first: ValueId,
        second: ValueId,
        guard: ValueId,
    },
    /// Calls a frontend-defined helper on the architectural registers of the current thread.
    /// Earlier register writes are visible to it, and later register reads observe its writes.
    /// A helper does not change the guest PC or guest memory.
    Helper {
        helper: HelperId,
        data: u64,
    },
    /// Ends the block when `condition` (`I1`) holds and continues at `target`
    /// (`GuestAddress`). The instruction it belongs to retires; its later operations and the
    /// block's later instructions do not run. Frontends use it for conditional effects, such
    /// as a call that pushes only when taken, and runtimes for checks between instructions.
    ExitIf {
        condition: ValueId,
        target: ValueId,
    },
    /// The cycle deadline of the current run as `I64`, or `u64::MAX` when the run has none.
    Deadline {
        out: ValueId,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Instruction {
    pub pc: GuestAddress,
    pub op: Op,
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct Edge {
    pub target: BlockId,
    pub args: Vec<ValueId>,
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Exit {
    Jump(Edge),
    Branch {
        condition: ValueId,
        yes: Edge,
        no: Edge,
    },
    /// Return to the dispatcher with a guest address.
    NextPc(ValueId),
    Trap {
        code: u32,
    },
    Fault(FaultClass),
    /// Return a frontend-defined service request to the runtime. The guest PC stays at the
    /// exit PC, and no operation of the block may share that PC.
    Service {
        code: u32,
        data: u64,
    },
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IrBlock {
    pub id: BlockId,
    pub span: CodeSpan,
    pub parameters: Vec<Parameter>,
    pub instructions: Vec<Instruction>,
    pub exit_pc: GuestAddress,
    pub exit: Exit,
}

impl IrBlock {
    /// The guest PCs of the block's instructions in execution order, including the exit PC.
    pub fn instruction_pcs(&self) -> impl Iterator<Item = GuestAddress> + '_ {
        let mut previous = None;
        self.instructions
            .iter()
            .map(|instruction| instruction.pc)
            .chain(std::iter::once(self.exit_pc))
            .filter(move |&pc| {
                let new = previous != Some(pc);
                previous = Some(pc);
                new
            })
    }

    /// The number of guest instructions covered by the block.
    pub fn instruction_count(&self) -> u32 {
        self.instruction_pcs().count() as u32
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IrFunction {
    /// The decoder/lifter declares required features out of band through the target profile.
    pub target: GuestTarget,
    pub entry: BlockId,
    pub blocks: Vec<IrBlock>,
}

impl IrFunction {
    pub fn verify(self) -> Result<VerifiedIrFunction, VerifyError> {
        verify::verify(self)
    }
}

impl fmt::Display for VerifiedIrFunction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let function = self.as_ref();
        writeln!(
            f,
            "bifrost-ir v{IR_VERSION} {:?} entry b{}",
            function.target.isa(),
            function.entry.0
        )?;
        for block in &function.blocks {
            write!(f, "b{}(", block.id.0)?;
            for (i, param) in block.parameters.iter().enumerate() {
                if i != 0 {
                    write!(f, ", ")?;
                }
                write!(f, "%{}: {:?}", param.value.0, param.ty)?;
            }
            writeln!(f, ") @ {:#x}+{}:", block.span.start.0, block.span.len)?;
            for inst in &block.instructions {
                writeln!(f, "  {:#x}  {:?}", inst.pc.0, inst.op)?;
            }
            writeln!(f, "  {:#x}  {:?}", block.exit_pc.0, block.exit)?;
        }
        Ok(())
    }
}
