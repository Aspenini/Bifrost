//! Common embedding API for the bare x86-64 and ARM64 execution profiles and for custom
//! architectures supplied as a [`GuestFrontend`](bifrost_ir::GuestFrontend).
//!
//! # Choosing an executor
//!
//! `Engine` (feature `interp`) keeps an interpreter or tiered JIT between runs and accepts an
//! execution policy. Use `RawInterpreter` or `RawJit` when you need a trace sink, borrowed
//! memory, or direct control of the translation cache. Their built-in constructors use a
//! bare target and select `X86_64Frontend` or `Arm64Frontend`. The `with_frontend`
//! constructors accept any implementation of [`GuestFrontend`](bifrost_ir::GuestFrontend).
//!
//! # Execution and exits
//!
//! The frontend fetches executable guest bytes, lifts a straight-line block, and records a
//! guest PC for each instruction. The runtime verifies and optimizes the block before passing
//! it to the interpreter or the JIT. The caller owns the thread state, entry PC, and memory.
//! [`Executor::run`](bifrost_executor::Executor::run) stops on a fault, service request, or
//! budget limit. On a fault, earlier instructions stay committed and the thread records the
//! faulting PC and any failing memory access. Unsupported instructions and backend failures
//! return a typed [`ExecutionError`](crate::raw::ExecutionError).
//!
//! AArch64 `SVC` and supported pointer-authentication instructions leave execution through
//! typed [`ExitReason`](bifrost_executor::ExitReason) variants. The caller handles the
//! service and updates the guest PC and registers before resuming. A trace sink can request
//! per-instruction steps as well as faults. The unit sink `()` skips step events.
//!
//! # Translation reuse and timing
//!
//! Before reusing a block, the executor checks the generation of each code page the block
//! spans. Stable page generations let a banked memory reuse translations when a bank returns.
//! Memory without generation tracking is translated again on each visit. Cache counters
//! report hits, misses, and resident entries.
//!
//! A cycle-counted frontend identifies a counter register in its layout. Timed runs stop at
//! the first instruction boundary at or after the deadline, or at another exit such as an
//! exhausted instruction budget. The memory implementation can request a nearer deadline
//! during an access. Check the counter to distinguish a reached deadline from a spent budget.
//!
//! # Example
//!
//! Run one x86-64 instruction with `guest-x86_64` and `interp`. Set up writable pages to
//! copy the code in, then change them to executable before starting the thread.
//!
//! ```
//! # #[cfg(all(feature = "guest-x86_64", feature = "interp"))]
//! # fn main() -> Result<(), Box<dyn std::error::Error>> {
//! use bifrost_runtime::core::{
//!     AbiId, CpuState, GuestAddress, GuestIsa, GuestOs, GuestTarget, GuestThread,
//!     GuestThreadId, X86State,
//! };
//! use bifrost_runtime::memory::{AddressSpace, GuestMemory, Protection};
//! use bifrost_runtime::raw::{ExecutionBudget, Executor, ExitReason, RawInterpreter};
//!
//! let entry = GuestAddress(0x1000);
//! let target = GuestTarget::new(GuestIsa::X86_64, GuestOs::None, AbiId::Bare, Default::default())?;
//! let mut memory = AddressSpace::new(4096, 1)?;
//! memory.map(entry, 4096, Protection::ReadWrite)?;
//! memory.write(entry, &[0x48, 0xc7, 0xc0, 42, 0, 0, 0])?; // mov rax, 42
//! memory.protect(entry, 4096, Protection::ReadExecute)?;
//! let mut thread = GuestThread {
//!     id: GuestThreadId(1),
//!     cpu: CpuState::X86_64(Box::new(X86State { rip: entry, ..X86State::default() })),
//!     pending_fault: None,
//! };
//! let exit = RawInterpreter::new(&target, &mut memory, &mut ())?
//!     .run(&mut thread, ExecutionBudget { instructions: 1 })?;
//! assert_eq!(exit, ExitReason::BudgetExhausted);
//! let CpuState::X86_64(cpu) = thread.cpu else { unreachable!() };
//! assert_eq!(cpu.gpr[0], 42);
//! # Ok(())
//! # }
//! # #[cfg(not(all(feature = "guest-x86_64", feature = "interp")))]
//! # fn main() {}
//! ```

#[cfg(any(
    feature = "guest-x86_32",
    feature = "guest-x86_64",
    feature = "guest-aarch64"
))]
use bifrost_core::FaultClass;
#[cfg(feature = "interp")]
use bifrost_core::GuestMemory;
use bifrost_core::{
    AccessKind, ExecutionStrategy, GuestAddress, GuestFault, GuestIsa, GuestMemoryRead,
    GuestTarget, GuestThread, StrategyAvailability, TraceEvent, TraceSink,
};
#[cfg(feature = "interp")]
use bifrost_ir::VerifiedIrFunction;
pub use bifrost_ir::{FrontendError, GuestFrontend};
use bifrost_ir::{HelperFailure, IrFunction, MAX_BLOCK_INSTRUCTIONS, VerifyError};
use std::fmt;

mod builtin;
mod cache;
#[cfg(feature = "interp")]
mod engine;
#[cfg(feature = "jit-cranelift")]
mod jit;
#[cfg(feature = "guest-aarch64")]
pub use builtin::Arm64Frontend;
#[cfg(feature = "guest-x86_64")]
pub use builtin::X86_64Frontend;
pub use cache::CacheStats;
#[cfg(feature = "interp")]
pub use engine::Engine;
#[cfg(feature = "jit-cranelift")]
pub use jit::{JitState, RawJit};

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
pub use jit::SystemJitMemory;

pub use bifrost_executor::{ExecutionBudget, Executor, ExitReason};

#[derive(Debug)]
#[non_exhaustive]
pub enum ExecutionError {
    IsaMismatch(GuestIsa),
    UnsupportedTarget(GuestTarget),
    #[cfg(any(feature = "guest-x86_32", feature = "guest-x86_64"))]
    Lift(bifrost_lifter_x86::LiftError),
    #[cfg(feature = "guest-aarch64")]
    Arm64Lift(bifrost_lifter_arm64::LiftError),
    /// A [`GuestFrontend`] could not lift the instruction, and the failure is not a guest fault.
    Frontend(FrontendError),
    #[cfg(feature = "guest-aarch64")]
    UnsupportedArm64Fpcr {
        pc: GuestAddress,
        fpcr: u32,
    },
    Verify(VerifyError),
    #[cfg(feature = "interp")]
    Interpreter(bifrost_interpreter::InterpreterError),
    #[cfg(feature = "jit-cranelift")]
    Compile(bifrost_codegen_clif::CompileError),
    #[cfg(feature = "jit-cranelift")]
    Publish(std::io::Error),
    #[cfg(feature = "jit-cranelift")]
    Jit(bifrost_codegen_clif::ExecutionError),
    UnexpectedIrExit,
    /// Cycle deadlines need a frontend that reports instruction costs and a layout with a
    /// cycle counter.
    CyclesUnavailable,
    /// An execution policy cannot be satisfied on this build and host.
    Policy(bifrost_core::PolicyError),
}

impl fmt::Display for ExecutionError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::IsaMismatch(actual) => write!(
                f,
                "guest state ISA {actual:?} does not match the executor target"
            ),
            Self::UnsupportedTarget(target) => {
                write!(f, "unsupported raw guest profile: {target:?}")
            }
            #[cfg(any(feature = "guest-x86_32", feature = "guest-x86_64"))]
            Self::Lift(error) => error.fmt(f),
            #[cfg(feature = "guest-aarch64")]
            Self::Arm64Lift(error) => error.fmt(f),
            Self::Frontend(error) => error.fmt(f),
            #[cfg(feature = "guest-aarch64")]
            Self::UnsupportedArm64Fpcr { pc, fpcr } => {
                write!(
                    f,
                    "unsupported ARM64 floating-point control {fpcr:#010x} at {:#x}",
                    pc.0
                )
            }
            Self::Verify(error) => error.fmt(f),
            #[cfg(feature = "interp")]
            Self::Interpreter(error) => error.fmt(f),
            #[cfg(feature = "jit-cranelift")]
            Self::Compile(error) => error.fmt(f),
            #[cfg(feature = "jit-cranelift")]
            Self::Publish(error) => write!(f, "could not publish executable JIT code: {error}"),
            #[cfg(feature = "jit-cranelift")]
            Self::Jit(error) => error.fmt(f),
            Self::UnexpectedIrExit => f.write_str("translated block ended with an unexpected exit"),
            Self::Policy(error) => write!(f, "execution policy: {error}"),
            Self::CyclesUnavailable => f.write_str(
                "cycle deadlines need a frontend with instruction costs and a cycle counter",
            ),
        }
    }
}

impl std::error::Error for ExecutionError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            #[cfg(any(feature = "guest-x86_32", feature = "guest-x86_64"))]
            Self::Lift(error) => Some(error),
            #[cfg(feature = "guest-aarch64")]
            Self::Arm64Lift(error) => Some(error),
            Self::Frontend(error) => Some(error),
            Self::Verify(error) => Some(error),
            #[cfg(feature = "interp")]
            Self::Interpreter(error) => Some(error),
            #[cfg(feature = "jit-cranelift")]
            Self::Compile(error) => Some(error),
            #[cfg(feature = "jit-cranelift")]
            Self::Publish(error) => Some(error),
            #[cfg(feature = "jit-cranelift")]
            Self::Jit(error) => Some(error),
            _ => None,
        }
    }
}

fn validate(target: &GuestTarget) -> Result<GuestIsa, ExecutionError> {
    if crate::supports_raw_profile(target) {
        Ok(target.isa())
    } else {
        Err(ExecutionError::UnsupportedTarget(target.clone()))
    }
}

fn check_isa(expected: GuestIsa, thread: &GuestThread) -> Result<(), ExecutionError> {
    let actual = thread.cpu.isa();
    if actual == expected {
        Ok(())
    } else {
        Err(ExecutionError::IsaMismatch(actual))
    }
}

/// Lifts at most `limit` guest instructions at `pc`.
fn lift(
    frontend: &dyn GuestFrontend,
    memory: &dyn GuestMemoryRead,
    pc: GuestAddress,
    limit: u32,
) -> Result<IrFunction, ExecutionError> {
    frontend.lift(memory, pc, limit).map_err(execution_error)
}

/// The executor error for a frontend's lift failure. The built-in lifters' own errors keep
/// their dedicated variants.
fn execution_error(error: FrontendError) -> ExecutionError {
    match error {
        FrontendError::Other(other) => {
            #[cfg(any(feature = "guest-x86_32", feature = "guest-x86_64"))]
            let other = match other.downcast::<bifrost_lifter_x86::LiftError>() {
                Ok(error) => return ExecutionError::Lift(*error),
                Err(other) => other,
            };
            #[cfg(feature = "guest-aarch64")]
            let other = match other.downcast::<bifrost_lifter_arm64::LiftError>() {
                Ok(error) => return ExecutionError::Arm64Lift(*error),
                Err(other) => other,
            };
            ExecutionError::Frontend(FrontendError::Other(other))
        }
        error => ExecutionError::Frontend(error),
    }
}

/// Lifts and optimizes a block for compilation. With a cycle counter, the block checks the
/// deadline after each instruction, because compiled code cannot otherwise stop inside it.
#[cfg(feature = "jit-cranelift")]
fn lift_block(
    frontend: &dyn GuestFrontend,
    memory: &dyn GuestMemoryRead,
    pc: GuestAddress,
    limit: u32,
) -> Result<IrFunction, ExecutionError> {
    let mut function = confined_block(frontend, memory, pc, limit)?;
    if let Some(counter) = cycle_counter(frontend) {
        insert_deadline_checks(&mut function, counter);
    }
    bifrost_ir::optimize(&mut function);
    Ok(function)
}

/// The frontend layout's cycle counter register, if it has one.
fn cycle_counter(frontend: &dyn GuestFrontend) -> Option<u16> {
    frontend
        .target()
        .register_layout()
        .and_then(bifrost_core::RegisterLayout::cycle_counter)
}

/// After every instruction but the last, leaves the block when the cycle counter has reached
/// the run's deadline, so runs stop at the first instruction boundary at or after it without
/// splitting blocks. Untimed runs use a deadline that is never reached.
#[cfg(feature = "jit-cranelift")]
fn insert_deadline_checks(function: &mut IrFunction, counter: u16) {
    use bifrost_ir::{Instruction, IntPredicate, Op, Register, Type, ValueId};
    let Some(block) = function.blocks.first_mut() else {
        return;
    };
    let mut next_value = 0u32;
    for instruction in &block.instructions {
        let _ = instruction.op.map_values(|value| {
            next_value = next_value.max(value.0 + 1);
            value
        });
    }
    let _ = block.exit.clone().map_values(|value| {
        next_value = next_value.max(value.0 + 1);
        value
    });
    let mut fresh = || {
        let value = ValueId(next_value);
        next_value += 1;
        value
    };
    let original = std::mem::take(&mut block.instructions);
    let mut instructions = Vec::with_capacity(original.len() * 2);
    for (index, instruction) in original.iter().enumerate() {
        instructions.push(*instruction);
        let Some(following) = original.get(index + 1) else {
            continue;
        };
        if following.pc == instruction.pc {
            continue;
        }
        let pc = instruction.pc;
        let (cycles, deadline, reached, target) = (fresh(), fresh(), fresh(), fresh());
        for op in [
            Op::ReadRegister {
                out: cycles,
                register: Register::Custom(counter),
            },
            Op::Deadline { out: deadline },
            Op::Compare {
                out: reached,
                predicate: IntPredicate::UnsignedLe,
                lhs: deadline,
                rhs: cycles,
            },
            Op::Const {
                out: target,
                ty: Type::GuestAddress,
                bits: u128::from(following.pc.0),
            },
            Op::ExitIf {
                condition: reached,
                target,
            },
        ] {
            instructions.push(Instruction { pc, op });
        }
    }
    block.instructions = instructions;
}

/// Lifts a block for execution. When any page of the block is writable, the block ends after
/// its first instruction that writes memory, so a store cannot change an instruction that the
/// block has already lifted. The next block entry then checks the page generations again.
fn confined_block(
    frontend: &dyn GuestFrontend,
    memory: &dyn GuestMemoryRead,
    pc: GuestAddress,
    limit: u32,
) -> Result<IrFunction, ExecutionError> {
    let function = lift(frontend, memory, pc, limit)?;
    let Some(block) = function.blocks.first() else {
        return Ok(function);
    };
    let mut writable = false;
    let end = block.span.start.0.saturating_add(u64::from(block.span.len));
    let mut address = block.span.start.0;
    while address < end && !writable {
        let Some(page) = memory.code_page(GuestAddress(address)) else {
            break;
        };
        writable = page.writable;
        address = page.start.0.saturating_add(page.len.max(1));
    }
    if !writable {
        return Ok(function);
    }
    let Some(write_pc) = block
        .instructions
        .iter()
        .find(|instruction| writes_memory(&instruction.op))
        .map(|instruction| instruction.pc)
    else {
        return Ok(function);
    };
    let pcs: Vec<_> = block.instruction_pcs().collect();
    match pcs.iter().position(|&pc| pc == write_pc) {
        Some(index) if index + 1 < pcs.len() => lift(frontend, memory, pc, index as u32 + 1),
        _ => Ok(function),
    }
}

fn writes_memory(op: &bifrost_ir::Op) -> bool {
    use bifrost_ir::Op;
    matches!(
        op,
        Op::Store { .. }
            | Op::StorePair64 { .. }
            | Op::StorePair128 { .. }
            | Op::CompareExchange { .. }
            | Op::AtomicSwap { .. }
            | Op::AtomicAdd { .. }
            | Op::AtomicBitUpdate { .. }
    )
}

/// Translates a frontend service request into its typed exit.
fn service_exit(isa: GuestIsa, pc: GuestAddress, code: u32, data: u64) -> ExitReason {
    #[cfg(feature = "guest-aarch64")]
    if isa == GuestIsa::AArch64 {
        use bifrost_lifter_arm64::{Arm64Service, service_request};
        match service_request(code, data, pc) {
            Some(Arm64Service::SupervisorCall { immediate }) => {
                return ExitReason::Arm64SupervisorCall { pc, immediate };
            }
            Some(Arm64Service::ReadCounter { register, rt }) => {
                return ExitReason::Arm64ReadCounter { pc, register, rt };
            }
            Some(Arm64Service::PointerAuth(operation)) => {
                return ExitReason::Arm64PointerAuth { pc, operation };
            }
            _ => {}
        }
    }
    let _ = isa;
    ExitReason::Service { pc, code, data }
}

/// Reports frontend helper failures with a dedicated error variant where one exists.
fn helper_error(
    pc: GuestAddress,
    failure: HelperFailure,
    fallback: ExecutionError,
) -> ExecutionError {
    #[cfg(feature = "guest-aarch64")]
    if failure.helper == bifrost_lifter_arm64::INSTRUCTION_HELPER
        && failure.code == bifrost_lifter_arm64::UNSUPPORTED_FPCR
    {
        return ExecutionError::UnsupportedArm64Fpcr {
            pc,
            fpcr: failure.detail as u32,
        };
    }
    let _ = (pc, failure);
    fallback
}

/// Converts a failure to lift the first instruction into a guest fault where one applies.
/// The exit consumes one instruction of the budget.
fn report_lift_failure(
    trace: &mut dyn TraceSink,
    thread: &mut GuestThread,
    error: ExecutionError,
) -> Result<(ExitReason, u64), ExecutionError> {
    let pc = thread.cpu.pc();
    trace.record(TraceEvent::Step {
        thread: thread.id,
        pc,
    });
    let fault = |class, memory_access| {
        Some(GuestFault {
            pc,
            thread: thread.id,
            class,
            memory_access,
        })
    };
    let failure = match &error {
        #[cfg(any(feature = "guest-x86_32", feature = "guest-x86_64"))]
        ExecutionError::Lift(bifrost_lifter_x86::LiftError::Decode(error)) => {
            use bifrost_decoder_x86::DecodeError;
            match error {
                DecodeError::Fetch { source, .. } => {
                    source.guest_fault(pc, thread.id, AccessKind::Execute)
                }
                DecodeError::Invalid { .. } => fault(FaultClass::IllegalInstruction, None),
                DecodeError::NonCanonical { address, .. } => fault(
                    FaultClass::NonCanonicalAddress,
                    Some((*address, AccessKind::Execute)),
                ),
                _ => None,
            }
        }
        ExecutionError::Frontend(FrontendError::Fetch(source)) => {
            source.guest_fault(pc, thread.id, AccessKind::Execute)
        }
        ExecutionError::Frontend(FrontendError::Fault { class, access }) => fault(*class, *access),
        #[cfg(feature = "guest-aarch64")]
        ExecutionError::Arm64Lift(bifrost_lifter_arm64::LiftError::Decode(error)) => {
            use bifrost_decoder_arm64::DecodeError;
            match error {
                DecodeError::Fetch { source, .. } => {
                    source.guest_fault(pc, thread.id, AccessKind::Execute)
                }
                DecodeError::Alignment(address) => {
                    fault(FaultClass::Alignment, Some((*address, AccessKind::Execute)))
                }
                _ => None,
            }
        }
        _ => None,
    };
    let Some(fault) = failure else {
        return Err(error);
    };
    thread.pending_fault = Some(fault);
    trace.record(TraceEvent::Fault(fault));
    Ok((ExitReason::Fault(fault), 1))
}

/// Runs blocks until the budget is spent or an exit other than dispatch occurs, and returns
/// the exit with the number of guest instructions that retired.
fn run_blocks(
    isa: GuestIsa,
    thread: &mut GuestThread,
    budget: ExecutionBudget,
    mut run_block: impl FnMut(&mut GuestThread, u64) -> Result<(ExitReason, u64), ExecutionError>,
) -> Result<(ExitReason, u64), ExecutionError> {
    check_isa(isa, thread)?;
    if let Some(fault) = thread.pending_fault {
        return Ok((ExitReason::Fault(fault), 0));
    }
    let mut remaining = budget.instructions;
    let mut retired = 0u64;
    while remaining != 0 {
        match run_block(thread, remaining)? {
            (ExitReason::Dispatch(_), executed) => {
                retired = retired.saturating_add(executed);
                remaining = remaining.saturating_sub(executed.max(1));
            }
            (reason, executed) => return Ok((reason, retired.saturating_add(executed))),
        }
    }
    Ok((ExitReason::BudgetExhausted, retired))
}

/// Whether the thread's cycle counter has reached `deadline`.
#[cfg(feature = "interp")]
fn deadline_reached(thread: &GuestThread, counter: Option<u16>, deadline: u64) -> bool {
    match (counter, &thread.cpu) {
        (Some(counter), bifrost_core::CpuState::Custom(state)) if deadline != u64::MAX => state
            .get(counter)
            .is_some_and(|cycles| cycles as u64 >= deadline),
        _ => false,
    }
}

/// The cycle counter register for timed runs.
fn cycle_source(frontend: &dyn GuestFrontend) -> Result<u16, ExecutionError> {
    cycle_counter(frontend).ok_or(ExecutionError::CyclesUnavailable)
}

/// Runs whole blocks until the thread's cycle counter reaches the deadline, the instruction
/// budget is spent, or another exit occurs, and returns the exit with the instructions
/// retired. Translated blocks check the deadline after every instruction and leave as soon
/// as it is reached, so the run stops at the first instruction boundary at or after it. Each
/// call of `run_block` returns the deadline as memory requests may have lowered it.
fn run_timed(
    isa: GuestIsa,
    thread: &mut GuestThread,
    budget: ExecutionBudget,
    counter: u16,
    mut run_block: impl FnMut(&mut GuestThread, u64) -> Result<(ExitReason, u64, u64), ExecutionError>,
    mut deadline: u64,
) -> Result<(ExitReason, u64), ExecutionError> {
    check_isa(isa, thread)?;
    if let Some(fault) = thread.pending_fault {
        return Ok((ExitReason::Fault(fault), 0));
    }
    let mut remaining = budget.instructions;
    let mut retired = 0u64;
    loop {
        let bifrost_core::CpuState::Custom(state) = &thread.cpu else {
            return Err(ExecutionError::IsaMismatch(isa));
        };
        let now = state
            .get(counter)
            .ok_or(ExecutionError::CyclesUnavailable)? as u64;
        if remaining == 0 || now >= deadline {
            return Ok((ExitReason::BudgetExhausted, retired));
        }
        let (exit, executed, lowered) = run_block(thread, remaining)?;
        deadline = deadline.min(lowered);
        retired = retired.saturating_add(executed);
        match exit {
            ExitReason::Dispatch(_) => remaining = remaining.saturating_sub(executed.max(1)),
            other => return Ok((other, retired)),
        }
    }
}

/// Which execution strategies this build can use for `target` on the current host. A
/// `frontend` marks targets that run through [`GuestFrontend`] rather than a built-in one.
pub fn strategy_availability(target: &GuestTarget, frontend: bool) -> StrategyAvailability {
    let built_in = crate::supports_raw_profile(target);
    let mut availability = StrategyAvailability::default();
    if cfg!(feature = "interp") && (built_in || frontend) {
        availability.available(ExecutionStrategy::Interpreter);
    } else if cfg!(feature = "interp") {
        availability.unavailable(
            ExecutionStrategy::Interpreter,
            "this build has no lifter for the target and no frontend was given",
        );
    } else {
        availability.unavailable(
            ExecutionStrategy::Interpreter,
            "built without the interp feature",
        );
    }
    let jit_host = cfg!(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ));
    if target.isa() == GuestIsa::X86_32 {
        availability.unavailable(
            ExecutionStrategy::Jit,
            "i386 currently requires the interpreter",
        );
    } else if !cfg!(feature = "jit-cranelift") {
        availability.unavailable(
            ExecutionStrategy::Jit,
            "built without the jit-cranelift feature",
        );
    } else if !jit_host {
        availability.unavailable(
            ExecutionStrategy::Jit,
            "no executable-memory adapter for this host",
        );
    } else if built_in || frontend {
        availability.available(ExecutionStrategy::Jit);
    } else {
        availability.unavailable(
            ExecutionStrategy::Jit,
            "this build has no lifter for the target and no frontend was given",
        );
    }
    availability
        .unavailable(
            ExecutionStrategy::Aot,
            "no ahead-of-time backend is implemented",
        )
        .unavailable(
            ExecutionStrategy::Native,
            "native execution is not implemented",
        );
    availability
}

/// The block instruction limit for a remaining budget of `limit` instructions.
fn block_limit(limit: u64) -> u32 {
    limit.clamp(1, u64::from(MAX_BLOCK_INSTRUCTIONS)) as u32
}

#[cfg(feature = "interp")]
pub(crate) const DEFAULT_INTERPRETER_CACHE_CAPACITY: usize = 1024;

/// Interprets decoded and verified raw guest blocks using the selected baseline guest.
///
/// Verified blocks are reused while the guest memory reports unchanged code pages through
/// [`GuestMemoryRead::code_page`]. Other memory implementations translate on every visit.
/// A detached interpreter's translations and counters. See [`RawInterpreter::detach`].
#[cfg(feature = "interp")]
pub struct InterpreterState {
    isa: GuestIsa,
    key: u64,
    cache: cache::BlockCache<VerifiedIrFunction>,
    retired: u64,
}

#[cfg(feature = "interp")]
impl InterpreterState {
    pub const fn retired_instructions(&self) -> u64 {
        self.retired
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }
}

#[cfg(feature = "interp")]
pub struct RawInterpreter<'a> {
    isa: GuestIsa,
    frontend: &'a dyn GuestFrontend,
    memory: &'a mut dyn GuestMemory,
    trace: &'a mut dyn TraceSink,
    cache: cache::BlockCache<VerifiedIrFunction>,
    retired: u64,
    /// The deadline of the current run, or `u64::MAX` for untimed runs.
    deadline: u64,
}

#[cfg(feature = "interp")]
impl<'a> RawInterpreter<'a> {
    #[cfg(any(
        feature = "linux-elf",
        feature = "windows-pe",
        feature = "macos-standalone"
    ))]
    pub(crate) fn trace_mut(&mut self) -> &mut dyn TraceSink {
        self.trace
    }

    pub fn memory_mut(&mut self) -> &mut dyn GuestMemory {
        self.memory
    }

    pub fn new(
        target: &GuestTarget,
        memory: &'a mut dyn GuestMemory,
        trace: &'a mut dyn TraceSink,
    ) -> Result<Self, ExecutionError> {
        Ok(Self::for_isa(validate(target)?, memory, trace))
    }

    pub(crate) fn for_isa(
        isa: GuestIsa,
        memory: &'a mut dyn GuestMemory,
        trace: &'a mut dyn TraceSink,
    ) -> Self {
        Self {
            isa,
            frontend: builtin::frontend(isa),
            memory,
            trace,
            cache: cache::BlockCache::new(DEFAULT_INTERPRETER_CACHE_CAPACITY),
            retired: 0,
            deadline: u64::MAX,
        }
    }

    /// Interprets the architecture that `frontend` lifts. The frontend's target selects the
    /// guest state the thread must hold.
    pub fn with_frontend(
        frontend: &'a dyn GuestFrontend,
        memory: &'a mut dyn GuestMemory,
        trace: &'a mut dyn TraceSink,
    ) -> Self {
        Self {
            isa: frontend.target().isa(),
            frontend,
            memory,
            trace,
            cache: cache::BlockCache::new(DEFAULT_INTERPRETER_CACHE_CAPACITY),
            retired: 0,
            deadline: u64::MAX,
        }
    }

    /// Bounds the number of resident verified blocks. Zero disables reuse.
    pub fn set_cache_capacity(&mut self, capacity: usize) {
        self.cache.set_capacity(capacity);
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    /// The guest instructions that [`Executor::run`] has retired since the interpreter was
    /// created, including those before a service or fault exit. Machines pace emulated time
    /// by the difference across a run.
    pub const fn retired_instructions(&self) -> u64 {
        self.retired
    }

    /// Runs until the thread's cycle counter reaches `deadline`: the run stops at the first
    /// instruction boundary at or after it, at the end of `budget`, or at another exit. A
    /// reached deadline and a spent budget both return [`ExitReason::BudgetExhausted`]; the
    /// cycle counter tells them apart. The frontend's layout must have a cycle counter.
    pub fn run_until_cycle(
        &mut self,
        thread: &mut GuestThread,
        budget: ExecutionBudget,
        deadline: u64,
    ) -> Result<ExitReason, ExecutionError> {
        let counter = cycle_source(self.frontend)?;
        let isa = self.isa;
        self.deadline = deadline;
        let result = run_timed(
            isa,
            thread,
            budget,
            counter,
            |thread, limit| {
                let (exit, executed) = self.run_block(thread, limit)?;
                Ok((exit, executed, self.deadline))
            },
            deadline,
        );
        self.deadline = u64::MAX;
        let (exit, retired) = result?;
        self.retired = self.retired.saturating_add(retired);
        Ok(exit)
    }

    /// Releases the memory and trace borrows and keeps the verified blocks and the retired
    /// count, so an embedder that owns its memory can resume with [`RawInterpreter::attach`].
    pub fn detach(self) -> InterpreterState {
        InterpreterState {
            isa: self.isa,
            key: self.frontend.translation_key(),
            cache: self.cache,
            retired: self.retired,
        }
    }

    /// Resumes a detached interpreter over `memory`, which must be the memory it ran on.
    /// Translations are kept only for the same architecture and
    /// [`GuestFrontend::translation_key`]; page generations still guard every reuse.
    pub fn attach(
        state: InterpreterState,
        frontend: &'a dyn GuestFrontend,
        memory: &'a mut dyn GuestMemory,
        trace: &'a mut dyn TraceSink,
    ) -> Self {
        let mut interpreter = Self::with_frontend(frontend, memory, trace);
        if state.isa == interpreter.isa && state.key == frontend.translation_key() {
            interpreter.cache = state.cache;
        }
        interpreter.retired = state.retired;
        interpreter
    }

    /// Executes one guest instruction.
    pub fn step(&mut self, thread: &mut GuestThread) -> Result<ExitReason, ExecutionError> {
        self.run_block(thread, 1).map(|(exit, _)| exit)
    }

    /// Executes at most `limit` guest instructions of the block at the thread PC and returns
    /// the exit with the number of instructions that completed.
    pub(crate) fn run_block(
        &mut self,
        thread: &mut GuestThread,
        limit: u64,
    ) -> Result<(ExitReason, u64), ExecutionError> {
        check_isa(self.isa, thread)?;
        if let Some(fault) = thread.pending_fault {
            return Ok((ExitReason::Fault(fault), 0));
        }
        interpret_block(
            &mut self.cache,
            self.frontend,
            &mut *self.memory,
            &mut *self.trace,
            thread,
            limit,
            &mut self.deadline,
        )
        .map(|(exit, executed, _)| (exit, executed))
    }
}

/// Interprets at most `limit` instructions of the block at the thread PC, through `cache`,
/// and returns the exit, the instructions that completed and, for a block that ended before
/// its lift limit, its length.
#[cfg(feature = "interp")]
pub(crate) fn interpret_block(
    cache: &mut cache::BlockCache<VerifiedIrFunction>,
    frontend: &dyn GuestFrontend,
    memory: &mut dyn GuestMemory,
    trace: &mut dyn TraceSink,
    thread: &mut GuestThread,
    limit: u64,
    deadline: &mut u64,
) -> Result<(ExitReason, u64, Option<u32>), ExecutionError> {
    use bifrost_interpreter::{Interpreter, InterpreterError, StepOutcome};

    let isa = frontend.target().isa();
    let pc = thread.cpu.pc();
    let limit = limit.max(1);
    let lift_limit = block_limit(limit);
    let owned;
    let mut complete = None;
    // The interpreter stops after any instruction, so a complete block is always usable.
    let function = match cache.find(&*memory, pc, lift_limit, true) {
        Some(slot) => {
            complete = cache.complete_length(slot);
            cache.value(slot)
        }
        None => {
            // The interpreter checks deadlines itself between instructions.
            let function = match confined_block(frontend, &*memory, pc, lift_limit) {
                Ok(mut function) => {
                    bifrost_ir::optimize(&mut function);
                    function
                }
                Err(error) => {
                    return report_lift_failure(trace, thread, error)
                        .map(|(exit, executed)| (exit, executed, None));
                }
            };
            let block = &function.blocks[0];
            let (span, count) = (block.span, block.instruction_count());
            if count < lift_limit {
                complete = Some(count);
            }
            let verified = function.verify().map_err(ExecutionError::Verify)?;
            match cache.insert(&*memory, pc, lift_limit, span, count, verified) {
                Ok(slot) => cache.value(slot),
                Err(verified) => {
                    owned = verified;
                    &owned
                }
            }
        }
    };
    let mut interpreter = Interpreter::with_helpers(function, &[], frontend.helpers())
        .map_err(ExecutionError::Interpreter)?;
    interpreter.set_deadline(*deadline);
    let counter = cycle_counter(frontend);
    let mut executed = 0;
    let result = loop {
        let outcome = match interpreter.step(thread, memory, trace) {
            Ok(outcome) => outcome,
            Err(error) => {
                break Err(match error {
                    InterpreterError::Helper { pc, failure } => {
                        helper_error(pc, failure, ExecutionError::Interpreter(error))
                    }
                    error => ExecutionError::Interpreter(error),
                });
            }
        };
        match outcome {
            StepOutcome::Continue(next) => {
                executed += 1;
                if executed == limit || deadline_reached(thread, counter, interpreter.deadline()) {
                    break Ok((ExitReason::Dispatch(next), executed, complete));
                }
            }
            StepOutcome::Dispatch(next) => {
                break Ok((ExitReason::Dispatch(next), executed + 1, complete));
            }
            StepOutcome::Fault(fault) => break Ok((ExitReason::Fault(fault), executed, complete)),
            StepOutcome::Service { pc, code, data } => {
                break Ok((service_exit(isa, pc, code, data), executed, complete));
            }
            _ => break Err(ExecutionError::UnexpectedIrExit),
        }
    };
    *deadline = interpreter.deadline();
    result
}

#[cfg(feature = "interp")]
impl Executor for RawInterpreter<'_> {
    type Error = ExecutionError;

    fn run(
        &mut self,
        thread: &mut GuestThread,
        budget: ExecutionBudget,
    ) -> Result<ExitReason, Self::Error> {
        let isa = self.isa;
        let (exit, retired) = run_blocks(isa, thread, budget, |thread, limit| {
            self.run_block(thread, limit)
        })?;
        self.retired = self.retired.saturating_add(retired);
        Ok(exit)
    }
}

#[cfg(all(feature = "interp", feature = "abi-bridge"))]
impl bifrost_bridge::BridgeBackend for RawInterpreter<'_> {
    type Error = ExecutionError;
    fn step(&mut self, thread: &mut GuestThread) -> Result<ExitReason, ExecutionError> {
        RawInterpreter::step(self, thread)
    }
    fn run_block(
        &mut self,
        thread: &mut GuestThread,
        limit: u64,
    ) -> Result<(ExitReason, u64), ExecutionError> {
        RawInterpreter::run_block(self, thread, limit)
    }
    fn memory(&mut self) -> &mut dyn bifrost_core::GuestMemory {
        self.memory
    }
}
