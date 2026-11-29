//! An executor that a machine keeps between runs while it owns its guest memory.

use super::{
    ExecutionError, GuestFrontend, InterpreterState, RawInterpreter, strategy_availability,
};
use bifrost_core::{ExecutionPolicy, ExecutionStrategy, GuestMemory, GuestThread};
use bifrost_executor::{ExecutionBudget, Executor, ExitReason};

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
type Jit = super::JitState<super::SystemJitMemory>;

enum State {
    Interpreter(Option<InterpreterState>),
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    Jit(Option<Jit>),
}

/// The executor of one guest CPU for a machine that owns the CPU's memory.
///
/// Executors borrow guest memory, so a machine that owns its memory cannot keep one between
/// runs. An `Engine` keeps the detached executor and attaches it to the machine's frontend
/// and memory for each run, so translations, compiled code and counters survive. It is
/// created from an [`ExecutionPolicy`]: the plan's primary strategy is tried first, then its
/// fallbacks, and a strategy whose executor cannot be created, such as a JIT on a host that
/// refuses executable memory, gives way to the next.
///
/// Every run must use the same frontend configuration and memory; a different
/// [`GuestFrontend::translation_key`] or [`bifrost_core::GuestMemoryRead::identity`] discards
/// the kept translations instead of running them.
pub struct Engine {
    strategy: ExecutionStrategy,
    state: State,
}

impl Engine {
    pub fn new<G: GuestMemory>(
        policy: &ExecutionPolicy,
        frontend: &dyn GuestFrontend,
        memory: &mut G,
    ) -> Result<Self, ExecutionError> {
        let availability = strategy_availability(frontend.target(), true);
        let plan = policy
            .resolve(&availability)
            .map_err(ExecutionError::Policy)?;
        let mut last = None;
        for strategy in std::iter::once(plan.primary).chain(plan.fallbacks) {
            match Self::start(strategy, frontend, memory) {
                Ok(state) => return Ok(Self { strategy, state }),
                Err(error) => last = Some(error),
            }
        }
        Err(last.unwrap_or(ExecutionError::Policy(
            bifrost_core::PolicyError::NoneAvailable,
        )))
    }

    #[cfg_attr(
        not(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        )),
        allow(unused_variables)
    )]
    fn start<G: GuestMemory>(
        strategy: ExecutionStrategy,
        frontend: &dyn GuestFrontend,
        memory: &mut G,
    ) -> Result<State, ExecutionError> {
        match strategy {
            ExecutionStrategy::Interpreter => Ok(State::Interpreter(None)),
            #[cfg(all(
                feature = "jit-cranelift",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                any(target_os = "linux", target_os = "windows")
            ))]
            ExecutionStrategy::Jit => {
                let mut trace = ();
                let jit = super::RawJit::with_frontend(
                    frontend,
                    memory,
                    &mut trace,
                    super::SystemJitMemory,
                )?;
                Ok(State::Jit(Some(jit.detach())))
            }
            other => Err(ExecutionError::Policy(
                bifrost_core::PolicyError::Unavailable(other, "this build cannot provide it"),
            )),
        }
    }

    /// The strategy the policy resolved to on this build and host.
    pub const fn strategy(&self) -> ExecutionStrategy {
        self.strategy
    }

    /// Runs like [`Executor::run`], or to a cycle deadline like
    /// [`RawInterpreter::run_until_cycle`] when `deadline` is given, and returns the exit with
    /// the instructions that retired during this run.
    pub fn run<G: GuestMemory>(
        &mut self,
        frontend: &dyn GuestFrontend,
        memory: &mut G,
        thread: &mut GuestThread,
        budget: ExecutionBudget,
        deadline: Option<u64>,
    ) -> Result<(ExitReason, u64), ExecutionError> {
        let mut trace = ();
        match &mut self.state {
            State::Interpreter(slot) => {
                let mut executor = match slot.take() {
                    Some(state) => RawInterpreter::attach(state, frontend, memory, &mut trace),
                    None => RawInterpreter::with_frontend(frontend, memory, &mut trace),
                };
                let before = executor.retired_instructions();
                let exit = match deadline {
                    Some(deadline) => executor.run_until_cycle(thread, budget, deadline),
                    None => executor.run(thread, budget),
                };
                let retired = executor.retired_instructions() - before;
                *slot = Some(executor.detach());
                Ok((exit?, retired))
            }
            #[cfg(all(
                feature = "jit-cranelift",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                any(target_os = "linux", target_os = "windows")
            ))]
            State::Jit(slot) => {
                let mut executor = match slot.take() {
                    Some(state) => super::RawJit::attach(state, frontend, memory, &mut trace),
                    // A run that unwound left no state; start again with an empty cache.
                    None => super::RawJit::with_frontend(
                        frontend,
                        memory,
                        &mut trace,
                        super::SystemJitMemory,
                    )?,
                };
                let before = executor.retired_instructions();
                let exit = match deadline {
                    Some(deadline) => executor.run_until_cycle(thread, budget, deadline),
                    None => executor.run(thread, budget),
                };
                let retired = executor.retired_instructions() - before;
                *slot = Some(executor.detach());
                Ok((exit?, retired))
            }
        }
    }
}
