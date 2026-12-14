//! Bounded executable-image sessions.
//!
//! Use a [`RuntimeProfile`] to prepare a Linux, Windows, or standalone Darwin image when the
//! corresponding Cargo feature is enabled. Preparation validates and maps the image, resolves
//! imports for PE, initializes the guest thread, and selects a backend. The `run_linux` and
//! `run_windows` helpers prepare and run a session in one call where available.
//! The dispatcher handles guest system calls and imported functions between translated blocks.
use crate::{
    RuntimeProfile,
    raw::{ExecutionError, ExitReason, RawInterpreter},
};
#[cfg(feature = "linux-elf")]
use bifrost_core::GuestMemoryRead;
use bifrost_core::{
    AbiId, CpuState, ExecMode, GuestAddress, GuestFault, GuestIsa, GuestMemory, GuestOs,
    GuestTarget, GuestThread, GuestThreadId, TraceEvent, TraceSink, X86State,
};
use bifrost_loader::LoadError;
pub use bifrost_loader::{Format, Metadata};
#[cfg(feature = "linux-elf")]
pub use bifrost_loader_elf::StackAuxv;
#[cfg(feature = "linux-elf")]
pub use bifrost_os_linux::{
    FileAccess, FileProvider, Io, Linux as LinuxServices, OpenFile, OpenOptions, UnknownSyscalls,
    Vfs,
};
#[cfg(feature = "linux-elf")]
use bifrost_os_linux::{Linux, ThreadSyscall, UnsupportedSyscall};
#[cfg(feature = "macos-standalone")]
pub use bifrost_os_macos::Io as DarwinIo;
#[cfg(feature = "windows-pe")]
use bifrost_os_windows::{ApiAction, RETURN_PC, STUB_BASE, Windows};
#[cfg(feature = "windows-pe")]
pub use bifrost_os_windows::{ApiPolicy, Io as WindowsIo};
use std::{collections::VecDeque, fmt};

#[cfg(feature = "linux-elf")]
mod i386;

const QUANTUM: u64 = 64;
#[cfg(feature = "linux-elf")]
const MAX_THREADS: usize = 64;
#[cfg(feature = "linux-elf")]
const THREAD_STACK_BYTES: u64 = 64 * 1024;
#[cfg(feature = "linux-elf")]
const THREAD_STACK_TOP: u64 = 0x7fff_ff00_0000;

#[derive(Clone, Copy, Debug)]
pub struct RunOptions {
    pub execution: ExecMode,
    pub instruction_limit: u64,
}
impl Default for RunOptions {
    fn default() -> Self {
        Self {
            execution: ExecMode::Auto,
            instruction_limit: 1_000_000,
        }
    }
}

/// Arguments, environment, and optional auxiliary data for a Linux guest's initial stack.
#[cfg(feature = "linux-elf")]
#[derive(Default)]
pub struct LinuxStartup<'a> {
    pub args: &'a [&'a [u8]],
    pub environment: &'a [&'a [u8]],
    pub auxv: StackAuxv<'a>,
}

#[derive(Debug)]
#[non_exhaustive]
pub enum RunError {
    Load(LoadError),
    Execution(ExecutionError),
    #[cfg(feature = "linux-elf")]
    Syscall(UnsupportedSyscall),
    #[cfg(feature = "linux-elf")]
    Linker(bifrost_loader_elf::i386::LinkError),
    #[cfg(feature = "macos-standalone")]
    Darwin(bifrost_os_macos::UnsupportedSyscall),
    #[cfg(feature = "windows-pe")]
    Windows(bifrost_os_windows::ApiError),
    #[cfg(feature = "windows-pe")]
    Import {
        module: String,
        symbol: String,
    },
    Mode(crate::UnsupportedExecutionMode),
    Fault(GuestFault),
    Budget,
    AlreadyRun,
    ThreadLimit,
    ThreadEntry(GuestAddress),
    ThreadStack(bifrost_core::MemoryError),
    Backend,
}
impl fmt::Display for RunError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            Self::Execution(error) => error.fmt(f),
            #[cfg(feature = "linux-elf")]
            Self::Syscall(error) => error.fmt(f),
            #[cfg(feature = "linux-elf")]
            Self::Linker(error) => error.fmt(f),
            #[cfg(feature = "macos-standalone")]
            Self::Darwin(error) => error.fmt(f),
            #[cfg(feature = "windows-pe")]
            Self::Windows(error) => error.fmt(f),
            #[cfg(feature = "windows-pe")]
            Self::Import { module, symbol } => write!(f, "unsupported PE import {module}!{symbol}"),
            Self::Mode(error) => error.fmt(f),
            Self::Fault(fault) => write!(
                f,
                "guest thread {} {:?} fault at {:#x} (memory access {:?})",
                fault.thread.0, fault.class, fault.pc.0, fault.memory_access
            ),
            Self::Budget => f.write_str("guest instruction budget exhausted"),
            Self::AlreadyRun => f.write_str("prepared guest process already ran"),
            Self::ThreadLimit => f.write_str("guest thread limit reached"),
            Self::ThreadEntry(pc) => write!(f, "guest thread entry {:#x} is not executable", pc.0),
            Self::ThreadStack(error) => write!(f, "could not map guest thread stack: {error}"),
            Self::Backend => f.write_str("invalid process execution backend"),
        }
    }
}
impl std::error::Error for RunError {}
impl From<LoadError> for RunError {
    fn from(error: LoadError) -> Self {
        Self::Load(error)
    }
}
impl From<ExecutionError> for RunError {
    fn from(error: ExecutionError) -> Self {
        Self::Execution(error)
    }
}

pub fn inspect(bytes: &[u8]) -> Result<Metadata, LoadError> {
    #[cfg(feature = "macho-inspect")]
    if crate::macho::is_universal(bytes) {
        return Err(LoadError::Unsupported(
            "select a Mach-O slice with inspect_universal",
        ));
    }
    #[cfg(feature = "macho-inspect")]
    if bytes.starts_with(crate::macho::MAGIC) {
        #[cfg(feature = "macos-standalone")]
        if let Ok(image) = crate::macho::standalone_image(bytes) {
            return Ok(image.metadata);
        }
        return crate::macho::inspect(bytes);
    }
    #[cfg(feature = "linux-elf")]
    if bytes.starts_with(b"\x7fELF") {
        return Ok(bifrost_loader_elf::parse(bytes)?.image.metadata);
    }
    #[cfg(feature = "windows-pe")]
    if bytes.starts_with(b"MZ") {
        return Ok(bifrost_loader_pe::parse(bytes)?.image.metadata);
    }
    Err(LoadError::Unsupported(
        "unknown or disabled executable format",
    ))
}

#[cfg(feature = "windows-pe")]
pub fn inspect_pe(bytes: &[u8]) -> Result<bifrost_loader_pe::Pe<'_>, LoadError> {
    bifrost_loader_pe::parse(bytes)
}

#[cfg(feature = "windows-pe")]
pub fn run_windows(
    bytes: &[u8],
    io: WindowsIo<'_>,
    policy: ApiPolicy,
    options: RunOptions,
) -> Result<u32, RunError> {
    run_windows_traced(bytes, io, policy, options, &mut ())
}

#[cfg(feature = "windows-pe")]
pub fn run_windows_traced(
    bytes: &[u8],
    io: WindowsIo<'_>,
    policy: ApiPolicy,
    options: RunOptions,
    trace: &mut dyn TraceSink,
) -> Result<u32, RunError> {
    RuntimeProfile::default()
        .prepare_windows(bytes, io, policy, options)?
        .run(trace)
}

#[cfg(feature = "linux-elf")]
pub fn run_linux<'a>(
    bytes: &[u8],
    args: &[&[u8]],
    environment: &[&[u8]],
    io: Io<'a>,
    vfs: &'a Vfs,
    options: RunOptions,
) -> Result<u32, RunError> {
    run_linux_traced(bytes, args, environment, io, vfs, options, &mut ())
}

#[cfg(feature = "linux-elf")]
pub fn run_linux_traced<'a>(
    bytes: &[u8],
    args: &[&[u8]],
    environment: &[&[u8]],
    io: Io<'a>,
    vfs: &'a Vfs,
    options: RunOptions,
    trace: &mut dyn TraceSink,
) -> Result<u32, RunError> {
    RuntimeProfile::default()
        .prepare_linux(bytes, args, environment, io, vfs, options)?
        .run(trace)
}

impl RuntimeProfile {
    /// Maps a fixed Mach-O UNIX-thread image with a minimal Darwin startup stack.
    #[cfg(feature = "macos-standalone")]
    pub fn prepare_macos<'a>(
        &self,
        bytes: &[u8],
        io: DarwinIo<'a>,
        options: RunOptions,
    ) -> Result<PreparedProcess<'a>, RunError> {
        const STACK_TOP: u64 = 0x7fff_ffff_0000;
        const STACK_SIZE: u64 = 64 * bifrost_loader::PAGE;
        let image = crate::macho::standalone_image(bytes)?;
        let mode = self
            .select_execution(bare_target(image.metadata.isa), options.execution)
            .map_err(RunError::Mode)?;
        let mut memory = image.map()?;
        let guard = GuestAddress(STACK_TOP - STACK_SIZE - bifrost_loader::PAGE);
        memory
            .map_guarded_stack(guard, STACK_SIZE)
            .map_err(RunError::ThreadStack)?;
        let mut state = X86State {
            rip: image.metadata.entry,
            ..Default::default()
        };
        state.gpr[4] = STACK_TOP - 32; // Zero argc, argv, environment, and Apple vectors.
        Ok(PreparedProcess::new(
            image.metadata,
            memory,
            CpuState::X86_64(Box::new(state)),
            Services::Darwin(io),
            mode,
            options.instruction_limit,
        ))
    }

    /// Selects the backend and maps a Linux image without executing guest code.
    #[cfg(feature = "linux-elf")]
    pub fn prepare_linux<'a>(
        &self,
        bytes: &[u8],
        args: &[&[u8]],
        environment: &[&[u8]],
        io: Io<'a>,
        vfs: &'a Vfs,
        options: RunOptions,
    ) -> Result<PreparedProcess<'a>, RunError> {
        self.prepare_linux_with_files(bytes, args, environment, io, vfs, options)
    }

    /// Prepares a Linux image with an application-supplied guest filesystem.
    ///
    /// File handles and their contents come from `files`. Bifröst owns the guest file
    /// descriptors, positions, and memory accesses. This lets an embedder serve data from
    /// a separate process or a writable session view.
    #[cfg(feature = "linux-elf")]
    pub fn prepare_linux_with_files<'a>(
        &self,
        bytes: &[u8],
        args: &[&[u8]],
        environment: &[&[u8]],
        io: Io<'a>,
        files: &'a dyn FileProvider,
        options: RunOptions,
    ) -> Result<PreparedProcess<'a>, RunError> {
        self.prepare_linux_with_services(
            bytes,
            LinuxStartup {
                args,
                environment,
                ..LinuxStartup::default()
            },
            Linux::with_files(io, files),
            options,
        )
    }

    /// Prepares a Linux image with an explicitly configured OS service provider.
    #[cfg(feature = "linux-elf")]
    pub fn prepare_linux_with_services<'a>(
        &self,
        bytes: &[u8],
        startup: LinuxStartup<'_>,
        linux: LinuxServices<'a>,
        options: RunOptions,
    ) -> Result<PreparedProcess<'a>, RunError> {
        let elf = bifrost_loader_elf::parse(bytes)?;
        let mode = self
            .select_execution(bare_target(elf.image.metadata.isa), options.execution)
            .map_err(RunError::Mode)?;
        let (memory, state, dynamic) = if elf.is_dynamic_i386() {
            let (memory, state, dynamic) =
                i386::Dynamic::prepare(&elf, startup, linux.file_provider())?;
            (memory, state, Some(Box::new(dynamic)))
        } else {
            let (memory, state) =
                elf.start_process(startup.args, startup.environment, startup.auxv)?;
            (memory, state, None)
        };
        let services = Services::Linux { linux, dynamic };
        Ok(PreparedProcess::new(
            elf.image.metadata,
            memory,
            state,
            services,
            mode,
            options.instruction_limit,
        ))
    }

    /// Resolves all PE imports, selects the provider policy, and maps the image without running it.
    #[cfg(feature = "windows-pe")]
    pub fn prepare_windows<'a>(
        &self,
        bytes: &[u8],
        io: WindowsIo<'a>,
        policy: ApiPolicy,
        options: RunOptions,
    ) -> Result<PreparedProcess<'a>, RunError> {
        let pe = bifrost_loader_pe::parse(bytes)?;
        let targets = pe
            .imports
            .iter()
            .map(|import| {
                bifrost_os_windows::resolve(import.module, import.symbol).ok_or_else(|| {
                    RunError::Import {
                        module: import.module.into(),
                        symbol: import.symbol.into(),
                    }
                })
            })
            .collect::<Result<Vec<_>, _>>()?;
        let mode = self
            .select_execution(bare_target(pe.image.metadata.isa), options.execution)
            .map_err(RunError::Mode)?;
        let services =
            Services::Windows(Windows::new(io, policy, &targets).map_err(RunError::Windows)?);
        let (mut memory, state) = pe.start(&targets, RETURN_PC)?;
        memory
            .map(
                bifrost_core::GuestAddress(STUB_BASE),
                bifrost_loader::PAGE,
                bifrost_core::Protection::Guard,
            )
            .map_err(LoadError::from)?;
        Ok(PreparedProcess::new(
            pe.image.metadata,
            memory,
            CpuState::X86_64(Box::new(state)),
            services,
            mode,
            options.instruction_limit,
        ))
    }
}

/// One executable session with owned guest state and borrowed host I/O.
///
/// Preparation copies the loaded image into guest memory. The caller may release the image
/// bytes before calling [`Self::run`]. A session runs once. Its selected backend and thread
/// snapshots remain accessible after exit, fault, or budget exhaustion.
///
/// For Linux, Rust embedders can enroll up to 64 threads including the initial thread. They
/// run on one host thread in enrollment order, taking turns of at most 64 guest instructions
/// or service boundaries. `sched_yield` gives up the rest of the turn. Threads share an address
/// space, interpreter or JIT dispatch, and one instruction budget. `gettid` identifies the
/// current synthetic thread. `exit` retires one thread, and `exit_group` stops the session.
/// After all threads retire, the process returns the initial thread's status. A fault or an
/// exhausted budget stops the whole session. Windows and standalone Darwin use one guest
/// thread, as do the CLI and C embedding entry points.
pub struct PreparedProcess<'a> {
    metadata: Metadata,
    memory: bifrost_memory::AddressSpace,
    threads: Vec<ThreadSlot>,
    services: Services<'a>,
    mode: ExecMode,
    limit: u64,
    started: bool,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ThreadStatus {
    Runnable,
    Exited(u32),
    Stopped,
}

struct ThreadSlot {
    thread: GuestThread,
    status: ThreadStatus,
}

impl ThreadSlot {
    fn new(id: GuestThreadId, cpu: CpuState) -> Self {
        Self {
            thread: GuestThread {
                id,
                cpu,
                pending_fault: None,
            },
            status: ThreadStatus::Runnable,
        }
    }
}

impl<'a> PreparedProcess<'a> {
    fn new(
        metadata: Metadata,
        memory: bifrost_memory::AddressSpace,
        state: CpuState,
        services: Services<'a>,
        mode: ExecMode,
        limit: u64,
    ) -> Self {
        Self {
            metadata,
            memory,
            services,
            mode,
            limit,
            started: false,
            threads: vec![ThreadSlot::new(GuestThreadId(1), state)],
        }
    }

    pub const fn metadata(&self) -> Metadata {
        self.metadata
    }

    pub const fn execution(&self) -> ExecMode {
        self.mode
    }

    /// Initial guest thread, available before and after execution.
    pub fn thread(&self) -> &GuestThread {
        &self.threads[0].thread
    }

    pub fn threads(&self) -> impl ExactSizeIterator<Item = (&GuestThread, ThreadStatus)> {
        self.threads.iter().map(|slot| (&slot.thread, slot.status))
    }

    /// Registers an additional Linux guest thread before execution.
    ///
    /// For Linux x86-64, `entry` must be executable. The thread starts with `argument` in RDI and its own empty
    /// guarded stack. Terminate it through a guest syscall.
    #[cfg(feature = "linux-elf")]
    pub fn add_linux_thread(
        &mut self,
        entry: GuestAddress,
        argument: u64,
    ) -> Result<GuestThreadId, RunError> {
        if self.started {
            return Err(RunError::AlreadyRun);
        }
        if !matches!(self.services, Services::Linux { .. }) {
            return Err(RunError::Load(LoadError::Unsupported(
                "Linux thread enrollment on a non-Linux image",
            )));
        }
        if self.metadata.isa != GuestIsa::X86_64 {
            return Err(RunError::Load(LoadError::Unsupported(
                "i386 thread enrollment",
            )));
        }
        let index = self.threads.len();
        if index >= MAX_THREADS {
            return Err(RunError::ThreadLimit);
        }
        if !entry.is_canonical_48() || self.memory.fetch(entry, &mut [0]).is_err() {
            return Err(RunError::ThreadEntry(entry));
        }
        let slot_size = THREAD_STACK_BYTES + bifrost_loader::PAGE;
        let guard = GuestAddress(THREAD_STACK_TOP - index as u64 * slot_size);
        let stack = self
            .memory
            .map_guarded_stack(guard, THREAD_STACK_BYTES)
            .map_err(RunError::ThreadStack)?;
        let id = GuestThreadId(index as u64 + 1);
        let mut state = X86State {
            rip: entry,
            ..X86State::default()
        };
        state.gpr[4] = stack.0;
        state.gpr[7] = argument;
        self.threads
            .push(ThreadSlot::new(id, CpuState::X86_64(Box::new(state))));
        Ok(id)
    }

    pub fn run(&mut self, trace: &mut dyn TraceSink) -> Result<u32, RunError> {
        if std::mem::replace(&mut self.started, true) {
            return Err(RunError::AlreadyRun);
        }
        let Self {
            memory,
            threads,
            services,
            mode,
            limit,
            ..
        } = self;
        let result = execute(memory, threads, services, *mode, *limit, trace);
        for slot in threads {
            if slot.status == ThreadStatus::Runnable {
                slot.status = ThreadStatus::Stopped;
            }
        }
        result
    }
}

enum Services<'a> {
    #[cfg(feature = "macos-standalone")]
    Darwin(DarwinIo<'a>),
    #[cfg(feature = "linux-elf")]
    Linux {
        linux: Linux<'a>,
        dynamic: Option<Box<i386::Dynamic>>,
    },
    #[cfg(feature = "windows-pe")]
    Windows(Windows<'a>),
}

impl Services<'_> {
    fn dispatch(
        &mut self,
        thread: &mut GuestThread,
        memory: &mut dyn GuestMemory,
    ) -> Result<Action, RunError> {
        match self {
            #[cfg(feature = "macos-standalone")]
            Self::Darwin(darwin) => {
                let CpuState::X86_64(cpu) = &mut thread.cpu else {
                    return Err(RunError::Backend);
                };
                if !matches_opcode(memory, cpu.rip, [0x0f, 0x05]) {
                    return Ok(Action::Step);
                }
                Ok(
                    match darwin.syscall(cpu, memory).map_err(RunError::Darwin)? {
                        bifrost_os_macos::Action::Continue => Action::Continue,
                        bifrost_os_macos::Action::Exit(status) => Action::ExitGroup(status.into()),
                    },
                )
            }
            #[cfg(feature = "linux-elf")]
            Self::Linux { linux, dynamic } => {
                let pc = thread.cpu.pc();
                let outcome = match &mut thread.cpu {
                    CpuState::X86_64(cpu) if matches_opcode(memory, pc, [0x0f, 0x05]) => {
                        linux.thread_syscall(cpu, thread.id, memory)
                    }
                    CpuState::X86_32(cpu) => {
                        if let Some(dynamic) = dynamic
                            && dynamic.dispatch(cpu, memory, linux.file_provider())?
                        {
                            return Ok(Action::Continue);
                        }
                        if cpu.eip == u32::MAX || !matches_opcode(memory, pc, [0xcd, 0x80]) {
                            return Ok(Action::Step);
                        }
                        linux.i386_syscall(cpu, thread.id, memory)
                    }
                    CpuState::X86_64(_) => return Ok(Action::Step),
                    _ => return Err(RunError::Backend),
                };
                Ok(match outcome.map_err(RunError::Syscall)? {
                    ThreadSyscall::Continue => Action::Continue,
                    ThreadSyscall::Yield => Action::Yield,
                    ThreadSyscall::ExitThread(status) => Action::ExitThread(status.into()),
                    ThreadSyscall::ExitGroup(status) => Action::ExitGroup(status.into()),
                })
            }
            #[cfg(feature = "windows-pe")]
            Self::Windows(windows) => Ok(
                match windows
                    .dispatch(&mut thread.cpu, memory)
                    .map_err(RunError::Windows)?
                {
                    ApiAction::Step => Action::Step,
                    ApiAction::Returned => Action::Continue,
                    ApiAction::Exit(status) => Action::ExitGroup(status),
                },
            ),
        }
    }
}

enum Action {
    Step,
    Continue,
    #[cfg(feature = "linux-elf")]
    Yield,
    #[cfg(feature = "linux-elf")]
    ExitThread(u32),
    ExitGroup(u32),
}

#[cfg(any(feature = "linux-elf", feature = "macos-standalone"))]
fn matches_opcode(memory: &dyn GuestMemory, pc: GuestAddress, expected: [u8; 2]) -> bool {
    let mut opcode = [0; 2];
    memory.fetch(pc, &mut opcode).is_ok() && opcode == expected
}

fn bare_target(isa: GuestIsa) -> GuestTarget {
    GuestTarget::new(isa, GuestOs::None, AbiId::Bare, Default::default())
        .expect("bare execution target")
}

fn execute(
    memory: &mut bifrost_memory::AddressSpace,
    threads: &mut [ThreadSlot],
    services: &mut Services<'_>,
    mode: ExecMode,
    mut remaining: u64,
    trace: &mut dyn TraceSink,
) -> Result<u32, RunError> {
    let target = bare_target(threads[0].thread.cpu.isa());
    let mut engine = match mode {
        ExecMode::Interpreter => {
            Engine::Interpreter(Box::new(RawInterpreter::new(&target, memory, trace)?))
        }
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        ExecMode::Jit => Engine::Jit(Box::new(crate::raw::RawJit::new(
            &target,
            memory,
            trace,
            crate::raw::SystemJitMemory,
        )?)),
        _ => return Err(RunError::Backend),
    };
    let mut ready = (0..threads.len()).collect::<VecDeque<_>>();
    while let Some(index) = ready.pop_front() {
        let slot = &mut threads[index];
        let mut quantum = QUANTUM;
        while quantum != 0 {
            if remaining == 0 {
                return Err(RunError::Budget);
            }
            let limit = quantum.min(remaining);
            let (action, executed) = step_thread(&mut slot.thread, services, &mut engine, limit)?;
            let executed = executed.clamp(1, limit);
            remaining -= executed;
            quantum -= executed;
            match action {
                Action::Continue => {}
                #[cfg(feature = "linux-elf")]
                Action::Yield => break,
                #[cfg(feature = "linux-elf")]
                Action::ExitThread(status) => {
                    slot.status = ThreadStatus::Exited(status);
                    break;
                }
                Action::ExitGroup(status) => {
                    slot.status = ThreadStatus::Exited(status);
                    return Ok(status);
                }
                Action::Step => return Err(RunError::Backend),
            }
        }
        if slot.status == ThreadStatus::Runnable {
            ready.push_back(index);
        }
    }
    match threads[0].status {
        ThreadStatus::Exited(status) => Ok(status),
        _ => Err(RunError::Backend),
    }
}

/// Runs a service at the thread PC, or at most `limit` guest instructions up to the next block
/// boundary. Services are reached by control transfers, which end every block.
fn step_thread(
    thread: &mut GuestThread,
    services: &mut Services<'_>,
    engine: &mut Engine<'_>,
    limit: u64,
) -> Result<(Action, u64), RunError> {
    let pc = thread.cpu.pc();
    let action = services.dispatch(thread, engine.memory());
    if !matches!(&action, Ok(Action::Step)) {
        engine.trace().record(TraceEvent::Step {
            thread: thread.id,
            pc,
        });
        return action.map(|action| (action, 1));
    }
    match engine.run_block(thread, limit)? {
        (ExitReason::Dispatch(_), executed) => Ok((Action::Continue, executed)),
        (ExitReason::Fault(fault), _) => Err(RunError::Fault(fault)),
        _ => Err(RunError::Backend),
    }
}

enum Engine<'a> {
    Interpreter(Box<RawInterpreter<'a>>),
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    Jit(Box<crate::raw::RawJit<'a, crate::raw::SystemJitMemory>>),
}

impl Engine<'_> {
    fn trace(&mut self) -> &mut dyn TraceSink {
        match self {
            Self::Interpreter(engine) => engine.trace_mut(),
            #[cfg(all(
                feature = "jit-cranelift",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                any(target_os = "linux", target_os = "windows")
            ))]
            Self::Jit(engine) => engine.trace_mut(),
        }
    }

    fn memory(&mut self) -> &mut dyn GuestMemory {
        match self {
            Self::Interpreter(engine) => engine.memory_mut(),
            #[cfg(all(
                feature = "jit-cranelift",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                any(target_os = "linux", target_os = "windows")
            ))]
            Self::Jit(engine) => engine.memory_mut(),
        }
    }

    fn run_block(
        &mut self,
        thread: &mut GuestThread,
        limit: u64,
    ) -> Result<(ExitReason, u64), ExecutionError> {
        match self {
            Self::Interpreter(engine) => engine.run_block(thread, limit),
            #[cfg(all(
                feature = "jit-cranelift",
                any(target_arch = "x86_64", target_arch = "aarch64"),
                any(target_os = "linux", target_os = "windows")
            ))]
            Self::Jit(engine) => engine.run_block(thread, limit),
        }
    }
}
