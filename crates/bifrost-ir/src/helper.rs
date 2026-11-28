use bifrost_core::{CpuState, GuestAddress};
use std::fmt;

/// Names a helper called by [`crate::Op::Helper`]. A frontend that emits helpers also supplies
/// a [`StateHelpers`] implementation for them.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct HelperId(pub u16);

/// A typed helper failure. The helper leaves guest state unchanged when it fails.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct HelperFailure {
    pub helper: HelperId,
    /// A helper-defined reason code.
    pub code: u32,
    /// Helper-defined detail for the reason code.
    pub detail: u64,
}

impl HelperFailure {
    /// The executor has no implementation for the requested helper.
    pub const UNAVAILABLE: u32 = 0;
}

impl fmt::Display for HelperFailure {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.code == Self::UNAVAILABLE {
            write!(f, "IR helper {} is unavailable", self.helper.0)
        } else {
            write!(
                f,
                "IR helper {} failed with code {} ({:#x})",
                self.helper.0, self.code, self.detail
            )
        }
    }
}

impl std::error::Error for HelperFailure {}

/// Implements the helpers that a frontend emits as [`crate::Op::Helper`] operations.
///
/// Backends call the helper with the thread's architectural registers synchronized and with
/// the guest PC of the calling instruction. The CPU state's PC field is unspecified.
pub trait StateHelpers {
    fn call(
        &self,
        helper: HelperId,
        data: u64,
        pc: GuestAddress,
        cpu: &mut CpuState,
    ) -> Result<(), HelperFailure>;
}

/// A helper table without entries.
#[derive(Clone, Copy, Debug, Default)]
pub struct NoHelpers;

impl StateHelpers for NoHelpers {
    fn call(
        &self,
        helper: HelperId,
        _: u64,
        _: GuestAddress,
        _: &mut CpuState,
    ) -> Result<(), HelperFailure> {
        Err(HelperFailure {
            helper,
            code: HelperFailure::UNAVAILABLE,
            detail: 0,
        })
    }
}
