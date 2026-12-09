//! Cranelift machine code for verified Bifröst scalar blocks.
//!
//! A published block runs against a host-owned frame. It calls back into the runtime for
//! checked guest memory accesses and state helpers. Lowering keeps scalar registers in SSA
//! values within the block and flushes dirty registers at exits so faults and side exits leave
//! precise guest state. A helper sees the flushed state and may change it, so cached values are
//! discarded after the callback. Memory callbacks use the current guest cycle count when one
//! is configured.

#[allow(unsafe_code)]
mod execute;
mod lower;

pub use execute::{BlockExit, ExecutionError, PublishedBlock};

use bifrost_codegen::{CodegenBackend, CodegenOptions};
use bifrost_core::{GuestAddress, GuestIsa, HostIsa, HostTarget};
use bifrost_ir::{CodeSpan, VerifiedIrBlock};
use cranelift_codegen::{Context, control::ControlPlane, isa::OwnedTargetIsa, settings};
use std::fmt;

pub const COMPILER_VERSION: &str = "cranelift-0.134.4";
/// The largest number of IR operations accepted for one guest instruction.
const MAX_INSTRUCTION_OPERATIONS: usize = 256;
/// The largest number of IR operations accepted for one block.
const MAX_BLOCK_OPERATIONS: usize = 4096;

/// A host code range and the guest instruction it implements.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct PcRange {
    start: u32,
    end: u32,
    pc: GuestAddress,
}

/// Lowered host code and the guest span it implements.
#[derive(Debug)]
pub struct MachineCode {
    bytes: Vec<u8>,
    guest: CodeSpan,
    guest_isa: GuestIsa,
    pcs: Vec<GuestAddress>,
    map: Vec<PcRange>,
}

impl MachineCode {
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub const fn guest_span(&self) -> CodeSpan {
        self.guest
    }

    /// The guest PCs of the block's instructions in execution order.
    pub fn guest_pcs(&self) -> &[GuestAddress] {
        &self.pcs
    }

    /// Resolves a host offset to the guest instruction it implements. Shared prologue and
    /// epilogue code maps to the nearest preceding instruction, or to the block's first one.
    pub fn guest_pc_at(&self, host_offset: usize) -> Option<GuestAddress> {
        if host_offset >= self.bytes.len() {
            return None;
        }
        let offset = u32::try_from(host_offset).ok()?;
        let preceding = self
            .map
            .iter()
            .filter(|range| range.start <= offset)
            .max_by_key(|range| (range.end > offset, range.start));
        Some(preceding.map_or(self.guest.start, |range| range.pc))
    }
}

#[derive(Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum CompileError {
    Host(String),
    UnsupportedBlock,
    UnsupportedOperation {
        pc: GuestAddress,
        operation: &'static str,
    },
    Codegen(String),
    ExternalRelocation,
    MachineTrap,
}

impl fmt::Display for CompileError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Host(message) => write!(f, "Cranelift host unavailable: {message}"),
            Self::UnsupportedBlock => {
                f.write_str("expected a bounded straight-line scalar block without parameters")
            }
            Self::UnsupportedOperation { pc, operation } => {
                write!(f, "cannot lower {operation} at guest PC {:#x}", pc.0)
            }
            Self::Codegen(message) => write!(f, "Cranelift compilation failed: {message}"),
            Self::ExternalRelocation => f.write_str("machine code requires an external relocation"),
            Self::MachineTrap => f.write_str("machine code contains a host trap"),
        }
    }
}

impl std::error::Error for CompileError {}

pub struct Compiler {
    isa: OwnedTargetIsa,
}

impl Compiler {
    /// Compiles for the baseline ISA and native calling convention of the current host.
    pub fn new() -> Result<Self, CompileError> {
        let builder = cranelift_native::builder_with_options(false)
            .map_err(|error| CompileError::Host(error.into()))?;
        let isa = builder
            .finish(settings::Flags::new(settings::builder()))
            .map_err(|error| CompileError::Host(error.to_string()))?;
        Ok(Self { isa })
    }
}

impl CodegenBackend for Compiler {
    type Artifact = MachineCode;
    type Error = CompileError;

    fn target(&self) -> HostIsa {
        HostTarget::current().isa
    }

    fn compile(
        &mut self,
        block: &VerifiedIrBlock<'_>,
        _: &CodegenOptions,
    ) -> Result<MachineCode, CompileError> {
        let isa = block.target().isa();
        let layout = block.target().register_layout();
        let block = block.as_ref();
        let pcs: Vec<_> = block.instruction_pcs().collect();
        let longest = pcs
            .iter()
            .map(|&pc| {
                block
                    .instructions
                    .iter()
                    .filter(|instruction| instruction.pc == pc)
                    .count()
            })
            .max()
            .unwrap_or(0);
        if !matches!(
            isa,
            GuestIsa::X86_64 | GuestIsa::AArch64 | GuestIsa::Custom(_)
        ) || !block.parameters.is_empty()
            || block.instructions.len() > MAX_BLOCK_OPERATIONS
            || longest > MAX_INSTRUCTION_OPERATIONS
        {
            return Err(CompileError::UnsupportedBlock);
        }

        let mut context = Context::new();
        lower::into_function(&mut context.func, self.isa.as_ref(), block, layout)?;
        let code = context
            .compile(self.isa.as_ref(), &mut ControlPlane::default())
            .map_err(|error| CompileError::Codegen(format!("{:?}", error.inner)))?;
        if !code.buffer.relocs().is_empty() {
            return Err(CompileError::ExternalRelocation);
        }
        if !code.buffer.traps().is_empty() {
            return Err(CompileError::MachineTrap);
        }
        let map = code
            .buffer
            .get_srclocs_sorted()
            .iter()
            .filter(|range| !range.loc.is_default())
            .filter_map(|range| {
                Some(PcRange {
                    start: range.start,
                    end: range.end,
                    pc: block.span.start.checked_add(u64::from(range.loc.bits()))?,
                })
            })
            .collect();
        Ok(MachineCode {
            bytes: code.code_buffer().to_vec(),
            guest: block.span,
            guest_isa: isa,
            pcs,
            map,
        })
    }
}
