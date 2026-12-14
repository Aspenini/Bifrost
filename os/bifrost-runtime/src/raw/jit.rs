use super::cache::BlockCache;
use super::{
    CacheStats, ExecutionError, GuestFrontend, block_limit, check_isa, cycle_source, helper_error,
    lift_block, report_lift_failure, run_blocks, run_timed, service_exit, validate,
};
use bifrost_codegen::{CodegenBackend, CodegenOptions};
use bifrost_codegen_clif::{BlockExit, Compiler, MachineCode, PublishedBlock};
use bifrost_core::GuestMemory;
use bifrost_core::{GuestAddress, GuestIsa, GuestTarget, GuestThread, TraceEvent, TraceSink};
use bifrost_executor::{ExecutionBudget, Executor, ExitReason};
use bifrost_host::jit::JitMemoryManager;
#[cfg(feature = "interp")]
use bifrost_ir::MAX_BLOCK_INSTRUCTIONS;
use bifrost_memory::AddressSpace;

#[cfg(all(
    target_os = "linux",
    any(target_arch = "x86_64", target_arch = "aarch64")
))]
pub use bifrost_host_linux::jit::LinuxJitMemory as SystemJitMemory;
#[cfg(all(
    any(target_arch = "x86_64", target_arch = "aarch64"),
    target_os = "windows"
))]
pub use bifrost_host_windows::jit::WindowsJitMemory as SystemJitMemory;

const DEFAULT_CACHE_CAPACITY: usize = 1024;
/// Executions in the interpreter after which `raw::Engine` compiles a block.
#[cfg(feature = "interp")]
pub(crate) const DEFAULT_TIERING_THRESHOLD: u32 = 50;

/// Blocks the JIT interprets until they are hot, with their execution counts.
#[cfg(feature = "interp")]
struct Tiering {
    threshold: u32,
    cold: BlockCache<bifrost_ir::VerifiedIrFunction>,
    heat: std::collections::HashMap<GuestAddress, u32>,
}

#[cfg(feature = "interp")]
impl Tiering {
    fn new(threshold: u32) -> Self {
        Self {
            threshold: threshold.max(1),
            cold: BlockCache::new(super::DEFAULT_INTERPRETER_CACHE_CAPACITY),
            heat: std::collections::HashMap::new(),
        }
    }

    fn clear(&mut self) {
        self.cold.clear();
        self.heat.clear();
    }
}

/// A detached JIT's compiler, published blocks and counters. See [`RawJit::detach`].
pub struct JitState<M: JitMemoryManager> {
    isa: GuestIsa,
    key: u64,
    compiler: Compiler,
    manager: M,
    cache: BlockCache<PublishedBlock<M::Image>>,
    cache_owner: Option<u64>,
    retired: u64,
    #[cfg(feature = "interp")]
    tiering: Option<Tiering>,
}

impl<M: JitMemoryManager> JitState<M> {
    pub const fn retired_instructions(&self) -> u64 {
        self.retired
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }
}

/// A Cranelift JIT over guest memory `G`, an [`AddressSpace`] unless the embedder supplies
/// its own [`GuestMemory`], such as a machine's memory map with devices.
pub struct RawJit<'a, M: JitMemoryManager, G: GuestMemory = AddressSpace> {
    isa: GuestIsa,
    frontend: &'a dyn GuestFrontend,
    compiler: Compiler,
    memory: &'a mut G,
    trace: &'a mut dyn TraceSink,
    manager: M,
    cache: BlockCache<PublishedBlock<M::Image>>,
    cache_owner: Option<u64>,
    retired: u64,
    #[cfg(feature = "interp")]
    tiering: Option<Tiering>,
    /// The deadline of the current run, or `u64::MAX` for untimed runs.
    deadline: u64,
}

impl<'a, M: JitMemoryManager, G: GuestMemory> RawJit<'a, M, G> {
    #[cfg(all(
        any(
            feature = "linux-elf",
            feature = "windows-pe",
            feature = "macos-standalone"
        ),
        any(target_os = "windows", target_os = "linux"),
        any(target_arch = "x86_64", target_arch = "aarch64")
    ))]
    pub(crate) fn trace_mut(&mut self) -> &mut dyn TraceSink {
        self.trace
    }

    pub fn new(
        target: &GuestTarget,
        memory: &'a mut G,
        trace: &'a mut dyn TraceSink,
        manager: M,
    ) -> Result<Self, ExecutionError> {
        Self::for_isa(validate(target)?, memory, trace, manager)
    }

    pub(crate) fn for_isa(
        isa: GuestIsa,
        memory: &'a mut G,
        trace: &'a mut dyn TraceSink,
        manager: M,
    ) -> Result<Self, ExecutionError> {
        Self::with_frontend(super::builtin::frontend(isa), memory, trace, manager)
    }

    /// Compiles the architecture that `frontend` lifts. Blocks the backend cannot lower fail
    /// with a compile error rather than running another way.
    pub fn with_frontend(
        frontend: &'a dyn GuestFrontend,
        memory: &'a mut G,
        trace: &'a mut dyn TraceSink,
        manager: M,
    ) -> Result<Self, ExecutionError> {
        if frontend.target().isa() == GuestIsa::X86_32 {
            return Err(ExecutionError::UnsupportedTarget(frontend.target().clone()));
        }
        let cache_owner = memory.identity();
        Ok(Self {
            isa: frontend.target().isa(),
            frontend,
            compiler: Compiler::new().map_err(ExecutionError::Compile)?,
            memory,
            trace,
            manager,
            cache: BlockCache::new(DEFAULT_CACHE_CAPACITY),
            cache_owner,
            retired: 0,
            #[cfg(feature = "interp")]
            tiering: None,
            deadline: u64::MAX,
        })
    }

    pub fn memory_mut(&mut self) -> &mut G {
        self.memory
    }

    /// Interprets each block until it has run `threshold` times, then compiles it; `None`
    /// compiles every block on first use. Tiering keeps code that runs rarely, and runs cut
    /// short by budgets or cycle deadlines, out of the compiler: only complete blocks that fit
    /// the requested run are compiled, and shorter runs are interpreted. Compile errors still
    /// surface, when the block first becomes hot.
    #[cfg(feature = "interp")]
    pub fn set_tiering(&mut self, threshold: Option<u32>) {
        self.tiering = threshold.map(Tiering::new);
    }

    /// Bounds the number of resident executable blocks. Zero disables caching.
    pub fn set_cache_capacity(&mut self, capacity: usize) {
        self.cache.set_capacity(capacity);
    }

    pub fn cache_stats(&self) -> CacheStats {
        self.cache.stats()
    }

    /// The guest instructions that [`Executor::run`] has retired since the JIT was created,
    /// including those before a service or fault exit.
    pub const fn retired_instructions(&self) -> u64 {
        self.retired
    }

    /// Runs until the thread's cycle counter reaches `deadline`, with the semantics of
    /// [`super::RawInterpreter::run_until_cycle`].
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

    /// Releases the memory and trace borrows and keeps the compiler, the published blocks and
    /// the retired count, so an embedder that owns its memory can resume with
    /// [`RawJit::attach`] without recompiling.
    pub fn detach(self) -> JitState<M> {
        JitState {
            isa: self.isa,
            key: self.frontend.translation_key(),
            compiler: self.compiler,
            manager: self.manager,
            cache: self.cache,
            cache_owner: self.cache_owner,
            retired: self.retired,
            #[cfg(feature = "interp")]
            tiering: self.tiering,
        }
    }

    /// Resumes a detached JIT. Published blocks are kept only for the same architecture,
    /// [`GuestFrontend::translation_key`] and address space; otherwise they are released.
    pub fn attach(
        state: JitState<M>,
        frontend: &'a dyn GuestFrontend,
        memory: &'a mut G,
        trace: &'a mut dyn TraceSink,
    ) -> Self {
        let mut cache = state.cache;
        #[cfg(feature = "interp")]
        let mut tiering = state.tiering;
        if state.isa != frontend.target().isa() || state.key != frontend.translation_key() {
            cache.clear();
            #[cfg(feature = "interp")]
            if let Some(tiering) = &mut tiering {
                tiering.clear();
            }
        }
        Self {
            isa: frontend.target().isa(),
            frontend,
            compiler: state.compiler,
            memory,
            trace,
            manager: state.manager,
            cache,
            // A different address space is detected and cleared on the next run.
            cache_owner: state.cache_owner,
            retired: state.retired,
            #[cfg(feature = "interp")]
            tiering,
            deadline: u64::MAX,
        }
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
        let pc = thread.cpu.pc();
        if self.cache_owner != self.memory.identity() {
            self.cache.clear();
            #[cfg(feature = "interp")]
            if let Some(tiering) = &mut self.tiering {
                tiering.clear();
            }
            self.cache_owner = self.memory.identity();
        }
        let lift_limit = block_limit(limit);
        let owned;
        let published = match self.cache.find(&*self.memory, pc, lift_limit, false) {
            Some(slot) => self.cache.value(slot),
            None => {
                #[cfg(feature = "interp")]
                if self.tiering.is_some() {
                    return self.run_cold(thread, pc, limit);
                }
                let code = match self.compile(pc, lift_limit) {
                    Ok(code) => code,
                    #[cfg(feature = "guest-x86_64")]
                    Err(error @ ExecutionError::Lift(_)) => {
                        return report_lift_failure(self.trace, thread, error);
                    }
                    #[cfg(feature = "guest-aarch64")]
                    Err(error @ ExecutionError::Arm64Lift(_)) => {
                        return report_lift_failure(self.trace, thread, error);
                    }
                    Err(error @ ExecutionError::Frontend(_)) => {
                        return report_lift_failure(self.trace, thread, error);
                    }
                    Err(error) => return Err(error),
                };
                let span = code.guest_span();
                let count = code.guest_pcs().len() as u32;
                let published = code
                    .publish(&self.manager)
                    .map_err(ExecutionError::Publish)?;
                match self
                    .cache
                    .insert(&*self.memory, pc, lift_limit, span, count, published)
                {
                    Ok(slot) => self.cache.value(slot),
                    Err(published) => {
                        owned = published;
                        &owned
                    }
                }
            }
        };
        let result = published.run_with_deadline(
            thread,
            self.memory,
            self.frontend.helpers(),
            &mut self.deadline,
        );
        let pcs = published.guest_pcs();
        let steps = self.trace.records_steps();
        // Record one step for each guest instruction up to and including `last`.
        let mut record = |last: Option<GuestAddress>| {
            let count = last
                .and_then(|last| pcs.iter().position(|&pc| pc == last))
                .map_or(pcs.len(), |index| index + 1);
            for &pc in &pcs[..count * usize::from(steps)] {
                self.trace.record(TraceEvent::Step {
                    thread: thread.id,
                    pc,
                });
            }
            count as u64
        };
        match result {
            Ok(BlockExit::Dispatch(next)) => {
                let executed = record(None);
                Ok((ExitReason::Dispatch(next), executed))
            }
            Ok(BlockExit::Fault(fault)) => {
                let executed = record(Some(fault.pc)) - 1;
                self.trace.record(TraceEvent::Fault(fault));
                Ok((ExitReason::Fault(fault), executed))
            }
            Ok(BlockExit::Service { pc, code, data }) => {
                let executed = record(Some(pc)) - 1;
                Ok((service_exit(self.isa, pc, code, data), executed))
            }
            Ok(BlockExit::SideExit { pc, next }) => {
                // The instruction that left the block retired.
                let executed = record(Some(pc));
                Ok((ExitReason::Dispatch(next), executed))
            }
            Ok(_) => Err(ExecutionError::UnexpectedIrExit),
            Err(error @ bifrost_codegen_clif::ExecutionError::Helper { pc, failure }) => {
                record(Some(pc));
                Err(helper_error(pc, failure, ExecutionError::Jit(error)))
            }
            Err(error) => Err(ExecutionError::Jit(error)),
        }
    }

    /// Interprets a block that has no compiled code, and compiles it once it is hot.
    #[cfg(feature = "interp")]
    fn run_cold(
        &mut self,
        thread: &mut GuestThread,
        pc: GuestAddress,
        limit: u64,
    ) -> Result<(ExitReason, u64), ExecutionError> {
        let tiering = self
            .tiering
            .as_mut()
            .ok_or(ExecutionError::UnexpectedIrExit)?;
        let (exit, executed, complete) = super::interpret_block(
            &mut tiering.cold,
            self.frontend,
            &mut *self.memory,
            &mut *self.trace,
            thread,
            limit,
            &mut self.deadline,
        )?;
        // Only a complete block that fits the run can replace interpretation.
        let Some(length) = complete.filter(|&length| u64::from(length) <= limit.max(1)) else {
            return Ok((exit, executed));
        };
        let _ = length;
        let count = tiering.heat.entry(pc).or_insert(0);
        *count += 1;
        let hot = *count >= tiering.threshold;
        if hot {
            tiering.heat.remove(&pc);
        }
        if tiering.heat.len() > 1 << 16 {
            tiering.heat.clear();
        }
        if hot {
            let code = self.compile(pc, MAX_BLOCK_INSTRUCTIONS)?;
            let span = code.guest_span();
            let count = code.guest_pcs().len() as u32;
            let published = code
                .publish(&self.manager)
                .map_err(ExecutionError::Publish)?;
            // Memory that does not track pages runs the block interpreted again next time.
            let _ = self.cache.insert(
                &*self.memory,
                pc,
                MAX_BLOCK_INSTRUCTIONS,
                span,
                count,
                published,
            );
        }
        Ok((exit, executed))
    }

    fn compile(&mut self, pc: GuestAddress, limit: u32) -> Result<MachineCode, ExecutionError> {
        let function = lift_block(self.frontend, &*self.memory, pc, limit)?;
        let verified = function.verify().map_err(ExecutionError::Verify)?;
        let block = verified
            .blocks()
            .next()
            .ok_or(ExecutionError::UnexpectedIrExit)?;
        self.compiler
            .compile(&block, &CodegenOptions::default())
            .map_err(ExecutionError::Compile)
    }
}

impl<M: JitMemoryManager, G: GuestMemory> Executor for RawJit<'_, M, G> {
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

#[cfg(feature = "abi-bridge")]
impl<M: JitMemoryManager, G: GuestMemory> bifrost_bridge::BridgeBackend for RawJit<'_, M, G> {
    type Error = ExecutionError;
    fn step(&mut self, thread: &mut GuestThread) -> Result<ExitReason, ExecutionError> {
        RawJit::step(self, thread)
    }
    fn run_block(
        &mut self,
        thread: &mut GuestThread,
        limit: u64,
    ) -> Result<(ExitReason, u64), ExecutionError> {
        RawJit::run_block(self, thread, limit)
    }
    fn memory(&mut self) -> &mut dyn bifrost_core::GuestMemory {
        self.memory_mut()
    }
}
