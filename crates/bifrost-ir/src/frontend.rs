//! Frontends that runtimes can run without built-in knowledge of their instruction set.

use crate::{HelperFailure, IrFunction, NoHelpers, StateHelpers};
use bifrost_core::{
    AccessKind, FaultClass, GuestAddress, GuestMemoryRead, GuestTarget, MemoryError,
};
use std::fmt;

/// An instruction-set frontend: it decodes guest instructions and lifts them to IR for the
/// architecture that [`GuestFrontend::target`] describes. Frontends resolve their CPU
/// configuration when they are constructed, so lifting does not consult configuration flags.
pub trait GuestFrontend: Send + Sync {
    /// The target whose register layout and features the lifted IR uses.
    fn target(&self) -> &GuestTarget;

    /// Lifts at least one and at most `max_instructions` instructions at `pc`. It follows the
    /// block contract of [`crate::InstructionLifter::lift_block_limited`]: only a failure at
    /// `pc` itself is an error.
    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError>;

    /// The helpers that `Op::Helper` instructions of the lifted IR call.
    /// Identifies the translations this frontend produces, such as a fingerprint of its
    /// resolved CPU configuration. Executors discard reattached translations whose key
    /// differs, so frontends whose output depends on configuration return a distinct key per
    /// configuration.
    fn translation_key(&self) -> u64 {
        0
    }

    /// The largest number of clock cycles one instruction can add to the layout's cycle
    /// counter, or `None` when the frontend does not count cycles. It is informational:
    /// executors check deadlines between instructions, so timed runs need only a counter.
    fn max_cycles_per_instruction(&self) -> Option<u32> {
        None
    }

    fn helpers(&self) -> &dyn StateHelpers {
        &NoHelpers
    }

    /// A readable description of a helper failure, for diagnostics.
    fn describe_helper_failure(&self, failure: &HelperFailure) -> String {
        format!("{failure:?}")
    }
}

/// Why a frontend could not lift the instruction at the requested PC.
#[derive(Debug)]
#[non_exhaustive]
pub enum FrontendError {
    /// The instruction bytes could not be fetched. The runtime reports the guest fault.
    Fetch(MemoryError),
    /// A guest-visible fault, such as an undefined or misaligned instruction.
    Fault {
        class: FaultClass,
        access: Option<(GuestAddress, AccessKind)>,
    },
    /// A frontend limitation or defect, which is not a guest fault.
    Other(Box<dyn std::error::Error + Send + Sync>),
}

impl fmt::Display for FrontendError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Fetch(error) => write!(f, "instruction fetch failed: {error}"),
            Self::Fault { class, .. } => write!(f, "instruction raises {class:?}"),
            Self::Other(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for FrontendError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Fetch(error) => Some(error),
            Self::Other(error) => Some(error.as_ref()),
            Self::Fault { .. } => None,
        }
    }
}
