use crate::{AbiId, ArchitectureId, GuestAddress, GuestFault, GuestIsa, GuestOs, GuestThreadId};
use std::collections::BTreeSet;
use std::fmt;
use std::sync::Arc;

mod snapshot;
pub use snapshot::SnapshotError;

#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
#[non_exhaustive]
pub enum CpuFeature {
    Sse2,
    Avx,
    Avx2,
    Neon,
    Lse,
}

impl CpuFeature {
    pub const fn isa(self) -> GuestIsa {
        match self {
            Self::Sse2 | Self::Avx | Self::Avx2 => GuestIsa::X86_64,
            Self::Neon | Self::Lse => GuestIsa::AArch64,
        }
    }
}

#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct CpuFeatureSet(BTreeSet<CpuFeature>);

impl CpuFeatureSet {
    pub fn contains(&self, feature: CpuFeature) -> bool {
        self.0.contains(&feature)
    }

    pub fn iter(&self) -> impl ExactSizeIterator<Item = CpuFeature> + '_ {
        self.0.iter().copied()
    }
}

impl FromIterator<CpuFeature> for CpuFeatureSet {
    fn from_iter<T: IntoIterator<Item = CpuFeature>>(features: T) -> Self {
        Self(features.into_iter().collect())
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestTarget {
    isa: GuestIsa,
    os: GuestOs,
    abi: AbiId,
    features: CpuFeatureSet,
    registers: Option<RegisterLayout>,
}

impl GuestTarget {
    pub fn new(
        isa: GuestIsa,
        os: GuestOs,
        abi: AbiId,
        features: CpuFeatureSet,
    ) -> Result<Self, TargetError> {
        if let GuestIsa::Custom(architecture) = isa {
            return Err(TargetError::MissingRegisterLayout(architecture));
        }
        if !abi.matches(isa, os) {
            return Err(TargetError::AbiMismatch { isa, os, abi });
        }
        if let Some(feature) = features.iter().find(|feature| feature.isa() != isa) {
            return Err(TargetError::FeatureIsaMismatch { isa, feature });
        }
        for (feature, required) in [
            (CpuFeature::Avx2, CpuFeature::Avx),
            (CpuFeature::Avx, CpuFeature::Sse2),
        ] {
            if features.contains(feature) && !features.contains(required) {
                return Err(TargetError::MissingPrerequisite { feature, required });
            }
        }
        Ok(Self {
            isa,
            os,
            abi,
            features,
            registers: None,
        })
    }

    /// A bare target for a custom architecture. Its frontend defines the register layout that
    /// IR register accesses and [`CustomState`] use.
    pub fn custom(architecture: ArchitectureId, registers: RegisterLayout) -> Self {
        Self {
            isa: GuestIsa::Custom(architecture),
            os: GuestOs::None,
            abi: AbiId::Bare,
            features: CpuFeatureSet::default(),
            registers: Some(registers),
        }
    }

    /// The register layout of a custom architecture. Built-in architectures have none.
    pub const fn register_layout(&self) -> Option<&RegisterLayout> {
        self.registers.as_ref()
    }

    pub const fn isa(&self) -> GuestIsa {
        self.isa
    }
    pub const fn os(&self) -> GuestOs {
        self.os
    }
    pub const fn abi(&self) -> AbiId {
        self.abi
    }
    pub const fn features(&self) -> &CpuFeatureSet {
        &self.features
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum TargetError {
    AbiMismatch {
        isa: GuestIsa,
        os: GuestOs,
        abi: AbiId,
    },
    FeatureIsaMismatch {
        isa: GuestIsa,
        feature: CpuFeature,
    },
    MissingPrerequisite {
        feature: CpuFeature,
        required: CpuFeature,
    },
    /// Custom architectures are created with [`GuestTarget::custom`].
    MissingRegisterLayout(ArchitectureId),
}

impl fmt::Display for TargetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::AbiMismatch { isa, os, abi } => {
                write!(f, "ABI {abi:?} does not describe {os:?}/{isa:?}")
            }
            Self::FeatureIsaMismatch { isa, feature } => {
                write!(f, "{feature:?} is not a {isa:?} feature")
            }
            Self::MissingPrerequisite { feature, required } => {
                write!(f, "{feature:?} requires {required:?}")
            }
            Self::MissingRegisterLayout(architecture) => {
                write!(
                    f,
                    "custom architecture {} needs a register layout",
                    architecture.0
                )
            }
        }
    }
}

impl std::error::Error for TargetError {}

/// Scalar i386 state in architectural encoding order, with ESP at index 4.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct X86_32State {
    pub gpr: [u32; 8],
    pub eip: u32,
    pub eflags: u32,
}

impl Default for X86_32State {
    fn default() -> Self {
        Self {
            gpr: [0; 8],
            eip: 0,
            eflags: 2,
        }
    }
}

/// Architectural encoding order, with RSP at index 4. Only full-width registers are modeled.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct X86State {
    pub gpr: [u64; 16],
    pub rip: GuestAddress,
    pub rflags: u64,
    pub fs_base: GuestAddress,
    pub gs_base: GuestAddress,
    pub xmm: [u128; 16],
    pub mxcsr: u32,
}

impl Default for X86State {
    fn default() -> Self {
        Self {
            gpr: [0; 16],
            rip: GuestAddress(0),
            rflags: 2,
            fs_base: GuestAddress(0),
            gs_base: GuestAddress(0),
            xmm: [0; 16],
            mxcsr: 0x1f80,
        }
    }
}

/// X0–X30, separate SP, and NZCV in the architectural bit positions (31–28).
#[derive(Clone, Debug, Default, Eq, PartialEq)]
pub struct Arm64State {
    pub x: [u64; 31],
    pub sp: GuestAddress,
    pub pc: GuestAddress,
    pub nzcv: u32,
    pub tpidr_el0: GuestAddress,
    pub tpidrro_el0: GuestAddress,
    pub v: [u128; 32],
    pub fpcr: u32,
    pub fpsr: u32,
}

/// How IR and backends treat a custom register's bits.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum RegisterKind {
    /// An integer of 1 to 64 bits, or 128 bits.
    Integer,
    /// A 64-bit guest address.
    Address,
    /// A 64-bit or 128-bit vector.
    Vector,
}

/// One architectural register of a custom architecture.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct RegisterSpec {
    pub name: &'static str,
    pub bits: u16,
    pub kind: RegisterKind,
}

impl RegisterSpec {
    pub const fn integer(name: &'static str, bits: u16) -> Self {
        Self {
            name,
            bits,
            kind: RegisterKind::Integer,
        }
    }
}

/// The ordered register file of a custom architecture. IR register `Custom(i)` and
/// [`CustomState`] register `i` refer to entry `i`.
#[derive(Clone, Debug, Eq, Hash, PartialEq)]
pub struct RegisterLayout {
    registers: Arc<[RegisterSpec]>,
    stack_pointer: Option<u16>,
    cycle_counter: Option<u16>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum LayoutError {
    Empty,
    TooManyRegisters,
    /// The register's kind does not allow its width.
    Width(&'static str),
    DuplicateName(&'static str),
    /// The stack pointer index is outside the layout or names a vector register.
    StackPointer(u16),
    /// The cycle counter index is outside the layout or is not a 64-bit integer register.
    CycleCounter(u16),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("a register layout needs at least one register"),
            Self::TooManyRegisters => f.write_str("a register layout has at most 65535 registers"),
            Self::Width(name) => write!(f, "register {name} has an unsupported width"),
            Self::DuplicateName(name) => write!(f, "register {name} appears twice"),
            Self::StackPointer(index) => write!(f, "register {index} cannot be the stack pointer"),
            Self::CycleCounter(index) => {
                write!(f, "register {index} cannot be the cycle counter")
            }
        }
    }
}

impl std::error::Error for LayoutError {}

impl RegisterLayout {
    pub fn new(
        registers: Vec<RegisterSpec>,
        stack_pointer: Option<u16>,
    ) -> Result<Self, LayoutError> {
        if registers.is_empty() {
            return Err(LayoutError::Empty);
        }
        if registers.len() > usize::from(u16::MAX) {
            return Err(LayoutError::TooManyRegisters);
        }
        let mut names = BTreeSet::new();
        for register in &registers {
            let valid = match register.kind {
                RegisterKind::Integer => matches!(register.bits, 1..=64 | 128),
                RegisterKind::Address => register.bits == 64,
                RegisterKind::Vector => matches!(register.bits, 64 | 128),
            };
            if !valid {
                return Err(LayoutError::Width(register.name));
            }
            if !names.insert(register.name) {
                return Err(LayoutError::DuplicateName(register.name));
            }
        }
        if let Some(index) = stack_pointer
            && registers
                .get(usize::from(index))
                .is_none_or(|register| register.kind == RegisterKind::Vector)
        {
            return Err(LayoutError::StackPointer(index));
        }
        Ok(Self {
            registers: registers.into(),
            stack_pointer,
            cycle_counter: None,
        })
    }

    /// Names the 64-bit integer register that counts the guest's clock cycles. Frontends add
    /// each instruction's cost to it, and executors stop at cycle deadlines by reading it.
    pub fn with_cycle_counter(mut self, index: u16) -> Result<Self, LayoutError> {
        let valid = self
            .registers
            .get(usize::from(index))
            .is_some_and(|register| register.kind == RegisterKind::Integer && register.bits == 64);
        if !valid {
            return Err(LayoutError::CycleCounter(index));
        }
        self.cycle_counter = Some(index);
        Ok(self)
    }

    pub const fn cycle_counter(&self) -> Option<u16> {
        self.cycle_counter
    }

    pub fn registers(&self) -> &[RegisterSpec] {
        &self.registers
    }

    pub fn get(&self, index: u16) -> Option<&RegisterSpec> {
        self.registers.get(usize::from(index))
    }

    pub fn index_of(&self, name: &str) -> Option<u16> {
        self.registers
            .iter()
            .position(|register| register.name == name)
            .map(|index| index as u16)
    }

    pub const fn stack_pointer(&self) -> Option<u16> {
        self.stack_pointer
    }
}

/// Register state for a custom architecture. Values are kept at their declared widths.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CustomState {
    architecture: ArchitectureId,
    layout: RegisterLayout,
    pub pc: GuestAddress,
    registers: Vec<u128>,
}

impl CustomState {
    pub fn new(architecture: ArchitectureId, layout: RegisterLayout) -> Self {
        let registers = vec![0; layout.registers().len()];
        Self {
            architecture,
            layout,
            pc: GuestAddress(0),
            registers,
        }
    }

    pub const fn architecture(&self) -> ArchitectureId {
        self.architecture
    }

    pub const fn layout(&self) -> &RegisterLayout {
        &self.layout
    }

    /// The register's bits, or `None` outside the layout.
    /// The guest clock cycles counted so far, when the layout has a cycle counter.
    pub fn cycles(&self) -> Option<u64> {
        let counter = self.layout.cycle_counter()?;
        self.get(counter).map(|cycles| cycles as u64)
    }

    pub fn get(&self, index: u16) -> Option<u128> {
        self.registers.get(usize::from(index)).copied()
    }

    /// Stores the low bits that fit the register. Returns `false` outside the layout.
    pub fn set(&mut self, index: u16, bits: u128) -> bool {
        let Some(spec) = self.layout.get(index) else {
            return false;
        };
        let mask = u128::MAX >> (128 - u32::from(spec.bits));
        self.registers[usize::from(index)] = bits & mask;
        true
    }

    pub fn registers(&self) -> &[u128] {
        &self.registers
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum CpuState {
    X86_32(Box<X86_32State>),
    X86_64(Box<X86State>),
    AArch64(Box<Arm64State>),
    Custom(Box<CustomState>),
}

impl CpuState {
    pub const fn isa(&self) -> GuestIsa {
        match self {
            Self::X86_32(_) => GuestIsa::X86_32,
            Self::X86_64(_) => GuestIsa::X86_64,
            Self::AArch64(_) => GuestIsa::AArch64,
            Self::Custom(state) => GuestIsa::Custom(state.architecture),
        }
    }

    pub const fn pc(&self) -> GuestAddress {
        match self {
            Self::X86_32(state) => GuestAddress(state.eip as u64),
            Self::X86_64(state) => state.rip,
            Self::AArch64(state) => state.pc,
            Self::Custom(state) => state.pc,
        }
    }

    pub fn set_pc(&mut self, pc: GuestAddress) {
        match self {
            Self::X86_32(state) => state.eip = pc.0 as u32,
            Self::X86_64(state) => state.rip = pc,
            Self::AArch64(state) => state.pc = pc,
            Self::Custom(state) => state.pc = pc,
        }
    }

    /// The stack pointer, or zero for a custom architecture without one.
    pub fn sp(&self) -> GuestAddress {
        match self {
            Self::X86_32(state) => GuestAddress(state.gpr[4] as u64),
            Self::X86_64(state) => GuestAddress(state.gpr[4]),
            Self::AArch64(state) => state.sp,
            Self::Custom(state) => GuestAddress(
                state
                    .layout
                    .stack_pointer()
                    .and_then(|index| state.get(index))
                    .unwrap_or(0) as u64,
            ),
        }
    }
}

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct GuestThread {
    pub id: GuestThreadId,
    pub cpu: CpuState,
    pub pending_fault: Option<GuestFault>,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_abi_and_feature_prerequisites() {
        assert!(matches!(
            GuestTarget::new(
                GuestIsa::AArch64,
                GuestOs::Linux,
                AbiId::LinuxSysvAmd64,
                CpuFeatureSet::default()
            ),
            Err(TargetError::AbiMismatch { .. })
        ));
        assert!(matches!(
            GuestTarget::new(
                GuestIsa::X86_64,
                GuestOs::None,
                AbiId::Bare,
                [CpuFeature::Neon].into_iter().collect()
            ),
            Err(TargetError::FeatureIsaMismatch { .. })
        ));
        assert!(matches!(
            GuestTarget::new(
                GuestIsa::X86_64,
                GuestOs::Linux,
                AbiId::LinuxSysvAmd64,
                [CpuFeature::Avx2].into_iter().collect()
            ),
            Err(TargetError::MissingPrerequisite { .. })
        ));
        let features = [
            CpuFeature::Avx2,
            CpuFeature::Sse2,
            CpuFeature::Avx,
            CpuFeature::Avx2,
        ]
        .into_iter()
        .collect();
        let target = GuestTarget::new(
            GuestIsa::X86_64,
            GuestOs::Linux,
            AbiId::LinuxSysvAmd64,
            features,
        )
        .unwrap();
        assert_eq!(
            target.features().iter().collect::<Vec<_>>(),
            [CpuFeature::Sse2, CpuFeature::Avx, CpuFeature::Avx2]
        );
    }

    #[test]
    fn exposes_architectural_stack_and_program_counters() {
        let mut x86 = X86State {
            rip: GuestAddress(0x1000),
            ..X86State::default()
        };
        x86.gpr[4] = 0x8000;
        let arm = Arm64State {
            sp: GuestAddress(0x8000),
            pc: GuestAddress(0x1000),
            ..Arm64State::default()
        };
        for state in [
            CpuState::X86_64(Box::new(x86)),
            CpuState::AArch64(Box::new(arm)),
        ] {
            assert_eq!(state.pc(), GuestAddress(0x1000));
            assert_eq!(state.sp(), GuestAddress(0x8000));
        }
    }
}
