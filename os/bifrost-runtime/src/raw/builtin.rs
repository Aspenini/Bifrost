//! The built-in x86 and AArch64 lifters as [`GuestFrontend`]s, so the executors run every
//! architecture through one path.
//!
//! Lifter errors that are not guest faults travel as [`FrontendError::Other`] and come back
//! out of the executors as [`ExecutionError::Lift`](super::ExecutionError::Lift) or
//! [`ExecutionError::Arm64Lift`](super::ExecutionError::Arm64Lift), as before.

use bifrost_core::GuestIsa;
#[cfg(any(
    feature = "guest-x86_32",
    feature = "guest-x86_64",
    feature = "guest-aarch64"
))]
use bifrost_core::{GuestAddress, GuestMemoryRead, GuestTarget};
use bifrost_ir::GuestFrontend;
#[cfg(any(
    feature = "guest-x86_32",
    feature = "guest-x86_64",
    feature = "guest-aarch64"
))]
use bifrost_ir::{FrontendError, InstructionLifter, IrFunction};

/// The bare target for a built-in ISA.
#[cfg(any(
    feature = "guest-x86_32",
    feature = "guest-x86_64",
    feature = "guest-aarch64"
))]
fn bare(isa: GuestIsa) -> GuestTarget {
    use bifrost_core::{AbiId, GuestOs};
    GuestTarget::new(isa, GuestOs::None, AbiId::Bare, Default::default())
        .expect("built-in ISAs have a bare target")
}

#[cfg(feature = "guest-x86_32")]
struct X86_32Frontend(GuestTarget);

#[cfg(feature = "guest-x86_32")]
impl GuestFrontend for X86_32Frontend {
    fn target(&self) -> &GuestTarget {
        &self.0
    }

    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError> {
        bifrost_lifter_x86::X86_32Lifter
            .lift_block_limited(memory, pc, &Default::default(), max_instructions)
            .map_err(|error| FrontendError::Other(Box::new(error)))
    }
}

/// Lifts x86-64 code with the built-in decoder and lifter.
#[cfg(feature = "guest-x86_64")]
pub struct X86_64Frontend {
    target: GuestTarget,
}

#[cfg(feature = "guest-x86_64")]
impl X86_64Frontend {
    pub fn new() -> Self {
        Self {
            target: bare(GuestIsa::X86_64),
        }
    }
}

#[cfg(feature = "guest-x86_64")]
impl Default for X86_64Frontend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "guest-x86_64")]
impl GuestFrontend for X86_64Frontend {
    fn target(&self) -> &GuestTarget {
        &self.target
    }

    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError> {
        bifrost_lifter_x86::X86Lifter
            .lift_block_limited(memory, pc, &Default::default(), max_instructions)
            .map_err(|error| FrontendError::Other(Box::new(error)))
    }
}

/// Lifts AArch64 code with the built-in decoder and lifter, and runs its state helpers.
#[cfg(feature = "guest-aarch64")]
pub struct Arm64Frontend {
    target: GuestTarget,
}

#[cfg(feature = "guest-aarch64")]
impl Arm64Frontend {
    pub fn new() -> Self {
        Self {
            target: bare(GuestIsa::AArch64),
        }
    }
}

#[cfg(feature = "guest-aarch64")]
impl Default for Arm64Frontend {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(feature = "guest-aarch64")]
impl GuestFrontend for Arm64Frontend {
    fn target(&self) -> &GuestTarget {
        &self.target
    }

    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError> {
        bifrost_lifter_arm64::Arm64Lifter
            .lift_block_limited(memory, pc, &Default::default(), max_instructions)
            .map_err(|error| FrontendError::Other(Box::new(error)))
    }

    fn helpers(&self) -> &dyn bifrost_ir::StateHelpers {
        &bifrost_lifter_arm64::Arm64Helpers
    }
}

/// The shared built-in frontend for `isa`, which the executors validated as built in.
pub(crate) fn frontend(isa: GuestIsa) -> &'static dyn GuestFrontend {
    match isa {
        #[cfg(feature = "guest-x86_32")]
        GuestIsa::X86_32 => {
            static X86_32: std::sync::LazyLock<X86_32Frontend> =
                std::sync::LazyLock::new(|| X86_32Frontend(bare(GuestIsa::X86_32)));
            &*X86_32
        }
        #[cfg(feature = "guest-x86_64")]
        GuestIsa::X86_64 => {
            static X86_64: std::sync::LazyLock<X86_64Frontend> =
                std::sync::LazyLock::new(X86_64Frontend::new);
            &*X86_64
        }
        #[cfg(feature = "guest-aarch64")]
        GuestIsa::AArch64 => {
            static ARM64: std::sync::LazyLock<Arm64Frontend> =
                std::sync::LazyLock::new(Arm64Frontend::new);
            &*ARM64
        }
        _ => unreachable!("executor targets are validated at construction"),
    }
}
