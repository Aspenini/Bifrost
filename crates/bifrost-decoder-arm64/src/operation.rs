//! Decoded A64 operations and their operands.

use bifrost_core::{Arm64CounterRegister, Arm64PointerAuth, GuestAddress};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Crc32 {
    pub dst: u8,
    pub accumulator: u8,
    pub input: u8,
    pub bytes: u8,
    pub castagnoli: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FloatMultiplyAdd {
    pub dst: u8,
    pub lhs: u8,
    pub rhs: u8,
    pub addend: u8,
    pub double: bool,
    pub negate_product: bool,
    pub negate_addend: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct IntegerToFloat {
    pub dst: u8,
    pub src: u8,
    pub word: bool,
    pub double: bool,
    pub signed: bool,
    /// Zero selects a general-purpose source. Otherwise this is the SIMD lane count.
    pub lanes: u8,
    /// The source is a fixed-point value with this many fractional bits.
    pub fraction_bits: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FloatToInteger {
    pub dst: u8,
    pub src: u8,
    pub word: bool,
    pub double: bool,
    pub signed: bool,
    /// Zero selects a general-purpose destination. Otherwise this is the SIMD lane count.
    pub lanes: u8,
    /// The destination is a fixed-point value with this many fractional bits.
    pub fraction_bits: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FloatBinaryKind {
    Add,
    Subtract,
    Multiply,
    Divide,
    /// FMAX and FMIN propagate any NaN operand.
    Maximum,
    Minimum,
    /// FMAXNM and FMINNM prefer a number over a single quiet NaN.
    MaximumNumber,
    MinimumNumber,
}

/// Lane-wise integer operations from the vector three-same group.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VectorIntegerKind {
    Add,
    Subtract,
    Multiply,
    /// Comparisons write all ones to a lane where the comparison holds and zero otherwise.
    CompareEqual,
    CompareSignedGreater,
    CompareSignedGreaterOrEqual,
    CompareUnsignedHigher,
    CompareUnsignedHigherOrSame,
    /// CMTST sets a lane when the two lanes share a set bit.
    CompareTest,
    SignedMaximum,
    SignedMinimum,
    UnsignedMaximum,
    UnsignedMinimum,
}

/// Bitwise operations from the vector three-same group. The insert forms also read the
/// destination register.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum VectorLogicalKind {
    And,
    AndNot,
    Or,
    OrNot,
    ExclusiveOr,
    /// BSL selects bits from the first source where the destination is set.
    Select,
    /// BIT inserts first-source bits where the second source is set.
    InsertIfTrue,
    /// BIF inserts first-source bits where the second source is clear.
    InsertIfFalse,
}

/// The source of a DUP or scalar element move.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ElementSource {
    Lane { vector: u8, lane: u8 },
    General(Reg),
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FloatBinary {
    pub dst: u8,
    pub lhs: u8,
    pub rhs: u8,
    pub double: bool,
    pub kind: FloatBinaryKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FloatCompare {
    pub lhs: u8,
    pub rhs: Option<u8>,
    pub double: bool,
    pub signal_quiet_nan: bool,
    pub when: Option<CompareCondition>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct CompareCondition {
    pub code: u8,
    pub fallback_nzcv: u8,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FloatUnary {
    pub dst: u8,
    pub src: u8,
    pub lanes: u8,
    pub double: bool,
    pub kind: FloatUnaryKind,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum FloatUnaryKind {
    Absolute,
    Negate,
    SquareRoot,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FloatConvert {
    pub dst: u8,
    pub src: u8,
    pub to_double: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Reg {
    X(u8),
    Sp,
    Zero,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Operand {
    Register(Reg),
    Immediate(u64),
    Extended {
        reg: Reg,
        bits: u8,
        signed: bool,
        shift: u8,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Logical {
    And,
    Orr,
    Eor,
    Ands,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RegisterShift {
    Left,
    LogicalRight,
    ArithmeticRight,
    RotateRight,
}

impl RegisterShift {
    pub(crate) fn decode(bits: u32) -> Self {
        match bits & 3 {
            0 => Self::Left,
            1 => Self::LogicalRight,
            2 => Self::ArithmeticRight,
            _ => Self::RotateRight,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Bitfield {
    Signed,
    Merge,
    Unsigned,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ConditionalElse {
    Keep,
    Increment,
    Invert,
    Negate,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum AddressExtend {
    UnsignedWord,
    SignedWord,
    Doubleword,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum PairAddressing {
    Offset,
    PostIndex,
    PreIndex,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Operation {
    Nop,
    Move {
        dst: Reg,
        src: Operand,
    },
    MoveWord {
        dst: Reg,
        src: Reg,
    },
    MoveKeep {
        dst: Reg,
        bits: u16,
        shift: u8,
    },
    MoveKeepWord {
        dst: Reg,
        bits: u16,
        shift: u8,
    },
    Arithmetic {
        dst: Reg,
        lhs: Reg,
        rhs: Operand,
        sub: bool,
        flags: bool,
    },
    ArithmeticWord {
        dst: Reg,
        lhs: Reg,
        rhs: Operand,
        sub: bool,
        flags: bool,
    },
    ArithmeticShifted {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        shift: RegisterShift,
        amount: u8,
        sub: bool,
        flags: bool,
        word: bool,
    },
    MultiplyAccumulate {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        accumulator: Reg,
        sub: bool,
        word: bool,
        extend: AddressExtend,
    },
    MultiplyHigh {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        signed: bool,
    },
    Divide {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        signed: bool,
        word: bool,
    },
    LogicalImmediate {
        kind: Logical,
        dst: Reg,
        src: Reg,
        mask: u64,
        word: bool,
    },
    LogicalRegister {
        kind: Logical,
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        shift: RegisterShift,
        amount: u8,
        invert: bool,
        word: bool,
    },
    Bitfield {
        kind: Bitfield,
        dst: Reg,
        src: Reg,
        src_start: u8,
        dst_start: u8,
        len: u8,
        word: bool,
    },
    Extract {
        dst: Reg,
        high: Reg,
        low: Reg,
        shift: u8,
        word: bool,
    },
    ReverseBits {
        dst: Reg,
        src: Reg,
        word: bool,
    },
    ReverseBytes {
        dst: Reg,
        src: Reg,
        word: bool,
        container_log2: u8,
    },
    CountLeadingBits {
        dst: Reg,
        src: Reg,
        word: bool,
        sign: bool,
    },
    VariableShift {
        dst: Reg,
        src: Reg,
        count: Reg,
        shift: RegisterShift,
        word: bool,
    },
    Memory {
        reg: Reg,
        base: Reg,
        offset: u64,
        load: bool,
    },
    ByteMemory {
        reg: Reg,
        base: Reg,
        offset: u64,
        load: bool,
    },
    HalfwordMemory {
        reg: Reg,
        base: Reg,
        offset: u64,
        load: bool,
    },
    CompareExchange {
        expected: Reg,
        replacement: Reg,
        base: Reg,
        size_log2: u8,
        acquire: bool,
        release: bool,
    },
    AtomicSwap {
        dst: Reg,
        src: Reg,
        base: Reg,
        size_log2: u8,
        acquire: bool,
        release: bool,
    },
    AtomicAdd {
        dst: Reg,
        addend: Reg,
        base: Reg,
        size_log2: u8,
        acquire: bool,
        release: bool,
    },
    AtomicBitUpdate {
        dst: Reg,
        mask: Reg,
        set: bool,
        base: Reg,
        size_log2: u8,
        acquire: bool,
        release: bool,
    },
    OrderedMemory {
        reg: Reg,
        base: Reg,
        size_log2: u8,
        load: bool,
    },
    WordMemory {
        reg: Reg,
        base: Reg,
        offset: u64,
        load: bool,
    },
    LoadSignedImmediate {
        dst: Reg,
        base: Reg,
        offset: u64,
        size_log2: u8,
        word: bool,
    },
    IndexedMemory {
        reg: Reg,
        base: Reg,
        offset: u64,
        load: bool,
        size_log2: u8,
        pre_index: bool,
    },
    RegisterOffsetMemory {
        reg: Reg,
        base: Reg,
        index: Reg,
        extend: AddressExtend,
        scale: bool,
        size_log2: u8,
        load: bool,
        signed: bool,
        word: bool,
    },
    WordPair {
        first: Reg,
        second: Reg,
        base: Reg,
        offset: u64,
        load: bool,
        addressing: PairAddressing,
    },
    DoublePair {
        first: Reg,
        second: Reg,
        base: Reg,
        offset: u64,
        load: bool,
        addressing: PairAddressing,
    },
    VectorPair {
        first: u8,
        second: u8,
        size_log2: u8,
        base: Reg,
        offset: u64,
        load: bool,
        addressing: PairAddressing,
    },
    /// B, H, S, D and Q loads and stores addressed by a base and an extended index.
    VectorRegisterOffsetMemory {
        reg: u8,
        base: Reg,
        index: Reg,
        extend: AddressExtend,
        scale: bool,
        size_log2: u8,
        load: bool,
    },
    VectorMemory {
        reg: u8,
        base: Reg,
        offset: u64,
        size_log2: u8,
        load: bool,
        addressing: PairAddressing,
    },
    MoveVectorBits {
        integer: Reg,
        vector: u8,
        to_vector: bool,
        word: bool,
    },
    MoveFloatImmediate {
        vector: u8,
        immediate: u8,
        double: bool,
    },
    /// FCSEL copies the first S/D source when the condition holds and the second otherwise.
    FloatConditionalSelect {
        dst: u8,
        lhs: u8,
        rhs: u8,
        condition: u8,
        double: bool,
    },
    MoveFloatRegister {
        dst: u8,
        src: u8,
        double: bool,
    },
    FloatSystemRegister {
        reg: Reg,
        status: bool,
        read: bool,
    },
    MoveVectorImmediate {
        vector: u8,
        bits: u128,
    },
    CopyVectorLane {
        dst: u8,
        src: u8,
        dst_lane: u8,
        src_lane: u8,
        size_log2: u8,
    },
    VectorCountOnes {
        dst: u8,
        src: u8,
        full_width: bool,
    },
    VectorInteger {
        dst: u8,
        lhs: u8,
        rhs: u8,
        size_log2: u8,
        full_width: bool,
        kind: VectorIntegerKind,
    },
    VectorLogical {
        dst: u8,
        lhs: u8,
        rhs: u8,
        full_width: bool,
        kind: VectorLogicalKind,
    },
    /// DUP copies one element to `lanes` destination lanes and clears the rest. Scalar DUP
    /// (MOV from an element) uses one lane.
    VectorDuplicate {
        dst: u8,
        source: ElementSource,
        size_log2: u8,
        lanes: u8,
    },
    /// INS from a general-purpose register preserves the other destination lanes.
    InsertGeneral {
        dst: u8,
        lane: u8,
        src: Reg,
        size_log2: u8,
    },
    /// UMOV and SMOV copy an element to a W or X register.
    ExtractToGeneral {
        dst: Reg,
        src: u8,
        lane: u8,
        size_log2: u8,
        signed: bool,
        word: bool,
    },
    /// REV16, REV32 and REV64 reverse the elements within each container.
    VectorReverse {
        dst: u8,
        src: u8,
        size_log2: u8,
        container_log2: u8,
        full_width: bool,
    },
    VectorAddAcross {
        dst: u8,
        src: u8,
        size_log2: u8,
        full_width: bool,
    },
    VectorLaneMemory {
        vector: u8,
        base: Reg,
        lane: u8,
        size_log2: u8,
        load: bool,
        writeback: Option<Operand>,
    },
    FloatMultiplyAdd(FloatMultiplyAdd),
    IntegerToFloat(IntegerToFloat),
    FloatToInteger(FloatToInteger),
    FloatBinary(FloatBinary),
    FloatCompare(FloatCompare),
    FloatUnary(FloatUnary),
    FloatConvert(FloatConvert),
    Crc32(Crc32),
    Branch {
        target: GuestAddress,
        link: bool,
    },
    BranchFlags {
        target: GuestAddress,
        condition: u8,
    },
    BranchZero {
        target: GuestAddress,
        reg: Reg,
        nonzero: bool,
    },
    BranchZeroWord {
        target: GuestAddress,
        reg: Reg,
        nonzero: bool,
    },
    BranchBit {
        target: GuestAddress,
        reg: Reg,
        bit: u8,
        nonzero: bool,
    },
    ConditionalSelect {
        dst: Reg,
        lhs: Reg,
        rhs: Reg,
        condition: u8,
        otherwise: ConditionalElse,
        word: bool,
    },
    ConditionalCompare {
        lhs: Reg,
        rhs: Operand,
        condition: u8,
        fallback: u8,
        sub: bool,
        word: bool,
    },
    Return(Reg),
    BranchRegister {
        reg: Reg,
        link: bool,
    },
    SupervisorCall {
        immediate: u16,
    },
    ReadThreadPointer {
        dst: Reg,
        read_only: bool,
    },
    ReadCounter {
        register: Arm64CounterRegister,
        rt: u8,
    },
    WriteThreadPointer {
        src: Reg,
    },
    PointerAuth(Arm64PointerAuth),
    Fence,
    InstructionSyncBarrier,
    Undefined,
    Unsupported,
}
