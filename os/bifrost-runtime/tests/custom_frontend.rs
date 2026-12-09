//! A custom architecture defined outside Bifröst runs through the public frontend API on
//! every available backend.
#![cfg(feature = "interp")]

use bifrost_runtime::{
    core::{
        ArchitectureId, CpuState, CustomState, ExecutionPolicy, ExecutionStrategy, FaultClass,
        GuestAddress as Addr, GuestMemoryRead, GuestTarget, GuestThread, GuestThreadId,
        RegisterLayout, RegisterSpec,
    },
    ir::{
        Endian, FrontendError, GuestFrontend, InstructionBuilder, IntOp, IrFunction, MemoryLayout,
        Register, Type, lift_straight_line,
    },
    memory::{AddressSpace, GuestMemory, Protection},
    raw::{ExecutionBudget, Executor, ExitReason, RawInterpreter, strategy_availability},
};

const ACCUMULATOR: ArchitectureId = ArchitectureId("bifrost.test.acc8");
const A: Register = Register::Custom(0);
const X: Register = Register::Custom(1);
const CODE: Addr = Addr(0x1000);

/// A two-byte accumulator machine: an opcode and an operand.
///
/// | Opcode | Effect |
/// | --- | --- |
/// | `01 nn` | `A = nn` |
/// | `02 nn` | `A = A + nn`, wrapping at 8 bits |
/// | `03 00` | `X = X + A`, wrapping at 12 bits |
/// | `04 aa` | store `A` at `0x1000 + aa` |
/// | `ff nn` | service request `nn` |
struct Accumulator {
    target: GuestTarget,
}

impl Accumulator {
    fn new() -> Self {
        let layout = RegisterLayout::new(
            vec![
                RegisterSpec::integer("a", 8),
                RegisterSpec::integer("x", 12),
            ],
            None,
        )
        .unwrap();
        Self {
            target: GuestTarget::custom(ACCUMULATOR, layout),
        }
    }

    fn lift_one(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: Addr,
    ) -> Result<IrFunction, FrontendError> {
        let mut bytes = [0; 2];
        memory.fetch(pc, &mut bytes).map_err(FrontendError::Fetch)?;
        let [opcode, operand] = bytes;
        let mut ir = InstructionBuilder::new(self.target.clone(), pc, 2);
        match opcode {
            0x01 => {
                let value = ir.constant(Type::I8, u128::from(operand));
                ir.write(A, value);
            }
            0x02 => {
                let a = ir.read(A);
                let value = ir.constant(Type::I8, u128::from(operand));
                let sum = ir.int(IntOp::Add, a, value);
                ir.write(A, sum);
            }
            0x03 => {
                let x = ir.read(X);
                let a = ir.read(A);
                let a = ir.cast(a, Type::I16);
                let sum = ir.int(IntOp::Add, x, a);
                ir.write(X, sum);
            }
            0x04 => {
                let a = ir.read(A);
                let address = ir.constant(Type::I64, u128::from(CODE.0 + u64::from(operand)));
                let address = ir.to_address(address);
                let layout = MemoryLayout {
                    ty: Type::I8,
                    alignment: 1,
                    endian: Endian::Little,
                };
                ir.store(address, a, layout);
            }
            0xff => return ir.finish_service(1, u64::from(operand)),
            _ => {
                return Err(FrontendError::Fault {
                    class: FaultClass::IllegalInstruction,
                    access: None,
                });
            }
        }
        Ok(ir.finish_next())
    }
}

impl GuestFrontend for Accumulator {
    fn target(&self) -> &GuestTarget {
        &self.target
    }

    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: Addr,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError> {
        lift_straight_line(pc, max_instructions, |pc| self.lift_one(memory, pc))
    }
}

fn thread(frontend: &Accumulator) -> GuestThread {
    let layout = frontend.target.register_layout().unwrap().clone();
    let mut state = CustomState::new(ACCUMULATOR, layout);
    state.pc = CODE;
    state.set(1, 0xffe);
    GuestThread {
        id: GuestThreadId(1),
        cpu: CpuState::Custom(Box::new(state)),
        pending_fault: None,
    }
}

/// Sets A, adds with 8-bit wrapping, accumulates into the 12-bit X, then rewrites the add's
/// operand byte. Running the program again must observe the new byte.
const PROGRAM: [u8; 12] = [
    0x01, 0xf0, 0x02, 0x20, 0x03, 0x00, 0x04, 0x03, 0xff, 0x07, 0x99, 0x00,
];

fn memory() -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 1).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory.write(CODE, &PROGRAM).unwrap();
    memory
        .protect(CODE, 4096, Protection::ReadWriteExecute)
        .unwrap();
    memory
}

fn registers(thread: &GuestThread) -> (u128, u128, Addr) {
    let CpuState::Custom(state) = &thread.cpu else {
        unreachable!()
    };
    (state.get(0).unwrap(), state.get(1).unwrap(), state.pc)
}

/// Runs the program twice from the start and checks registers, stores and exits.
fn check(mut run: impl FnMut(&mut GuestThread) -> ExitReason, frontend: &Accumulator) {
    let mut guest = thread(frontend);
    // 0xf0 + 0x20 wraps to 0x10, and 0xffe + 0x10 wraps at 12 bits to 0x00e.
    assert_eq!(
        run(&mut guest),
        ExitReason::Service {
            pc: Addr(CODE.0 + 8),
            code: 1,
            data: 7
        }
    );
    assert_eq!(registers(&guest), (0x10, 0x00e, Addr(CODE.0 + 8)));
    // The store replaced the add's operand with A, so the second pass adds 0x10.
    guest.cpu.set_pc(CODE);
    assert_eq!(
        run(&mut guest),
        ExitReason::Service {
            pc: Addr(CODE.0 + 8),
            code: 1,
            data: 7
        }
    );
    assert_eq!(registers(&guest), (0x00, 0x00e, Addr(CODE.0 + 8)));
    // Opcode 0x99 is undefined.
    guest.cpu.set_pc(Addr(CODE.0 + 10));
    let ExitReason::Fault(fault) = run(&mut guest) else {
        panic!("an undefined opcode faults");
    };
    assert_eq!(
        (fault.class, fault.pc),
        (FaultClass::IllegalInstruction, Addr(CODE.0 + 10))
    );
}

/// The store at offset 2 rewrites the operand of the load at offset 6 in the same straight-line
/// run, so the load must observe the new byte.
const FORWARD: [u8; 10] = [0x01, 0x05, 0x04, 0x07, 0x03, 0x00, 0x01, 0x99, 0xff, 0x02];

fn forward_memory() -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 1).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory.write(CODE, &FORWARD).unwrap();
    memory
        .protect(CODE, 4096, Protection::ReadWriteExecute)
        .unwrap();
    memory
}

fn check_forward(mut run: impl FnMut(&mut GuestThread) -> ExitReason, frontend: &Accumulator) {
    let mut guest = thread(frontend);
    assert!(matches!(
        run(&mut guest),
        ExitReason::Service { data: 2, .. }
    ));
    // A is 5 from the rewritten operand, not 0x99, and X wrapped from 0xffe to 0x003.
    assert_eq!(registers(&guest), (0x05, 0x003, Addr(CODE.0 + 8)));
}

#[test]
fn stores_into_later_instructions_of_a_block_take_effect_on_both_backends() {
    let frontend = Accumulator::new();
    let budget = ExecutionBudget { instructions: 100 };
    let mut memory = forward_memory();
    let mut trace = ();
    let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut memory, &mut trace);
    check_forward(|thread| interpreter.run(thread, budget).unwrap(), &frontend);
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut memory = forward_memory();
        let mut jit =
            RawJit::with_frontend(&frontend, &mut memory, &mut trace, SystemJitMemory).unwrap();
        check_forward(|thread| jit.run(thread, budget).unwrap(), &frontend);
    }
}

#[test]
fn custom_frontend_runs_on_the_interpreter_with_self_modifying_code() {
    let frontend = Accumulator::new();
    let mut memory = memory();
    let mut trace = ();
    let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut memory, &mut trace);
    let budget = ExecutionBudget { instructions: 100 };
    check(|thread| interpreter.run(thread, budget).unwrap(), &frontend);
    let mut value = [0; 1];
    memory.read(Addr(CODE.0 + 3), &mut value).unwrap();
    assert_eq!(value, [0x00]);
}

#[test]
fn availability_reports_frontend_targets_and_rejects_missing_backends() {
    let frontend = Accumulator::new();
    let availability = strategy_availability(frontend.target(), true);
    assert!(availability.check(ExecutionStrategy::Interpreter).is_ok());
    assert!(availability.check(ExecutionStrategy::Aot).is_err());
    assert!(
        ExecutionPolicy::only(ExecutionStrategy::Native)
            .resolve(&availability)
            .is_err()
    );
    // Without a frontend the custom target cannot run.
    assert!(
        strategy_availability(frontend.target(), false)
            .check(ExecutionStrategy::Interpreter)
            .is_err()
    );
}

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
#[test]
fn custom_frontend_runs_on_the_jit_with_the_same_results() {
    use bifrost_runtime::raw::{RawJit, SystemJitMemory};

    let frontend = Accumulator::new();
    let mut memory = memory();
    let mut trace = ();
    let mut jit =
        RawJit::with_frontend(&frontend, &mut memory, &mut trace, SystemJitMemory).unwrap();
    let budget = ExecutionBudget { instructions: 100 };
    check(|thread| jit.run(thread, budget).unwrap(), &frontend);
}

#[test]
fn executors_count_instructions_retired_before_service_exits() {
    let frontend = Accumulator::new();
    let budget = ExecutionBudget { instructions: 100 };
    let mut memory = memory();
    let mut trace = ();
    let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut memory, &mut trace);
    let mut guest = thread(&frontend);
    interpreter.run(&mut guest, budget).unwrap();
    // Four instructions retire; the service instruction does not.
    assert_eq!(interpreter.retired_instructions(), 4);
    guest.cpu.set_pc(CODE);
    interpreter
        .run(&mut guest, ExecutionBudget { instructions: 2 })
        .unwrap();
    assert_eq!(interpreter.retired_instructions(), 6);
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut memory = self::memory();
        let mut jit =
            RawJit::with_frontend(&frontend, &mut memory, &mut trace, SystemJitMemory).unwrap();
        let mut guest = thread(&frontend);
        jit.run(&mut guest, budget).unwrap();
        assert_eq!(jit.retired_instructions(), 4);
    }
}

/// The accumulator with a different translation key, as a reconfigured frontend would have.
struct Reconfigured(Accumulator);

impl GuestFrontend for Reconfigured {
    fn target(&self) -> &GuestTarget {
        self.0.target()
    }

    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: Addr,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError> {
        self.0.lift(memory, pc, max_instructions)
    }

    fn translation_key(&self) -> u64 {
        7
    }
}

/// Sets A to 5, adds 1, then requests service 2. Nothing writes memory, so translations
/// stay valid between runs.
fn plain_memory() -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 1).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory
        .write(CODE, &[0x01, 0x05, 0x02, 0x01, 0xff, 0x02])
        .unwrap();
    memory
        .protect(CODE, 4096, Protection::ReadWriteExecute)
        .unwrap();
    memory
}

#[test]
fn detached_executors_resume_with_their_translations() {
    let frontend = Accumulator::new();
    let other = Reconfigured(Accumulator::new());
    let budget = ExecutionBudget { instructions: 100 };
    let mut memory = plain_memory();
    let mut trace = ();
    let mut guest = thread(&frontend);
    let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut memory, &mut trace);
    interpreter.run(&mut guest, budget).unwrap();
    let state = interpreter.detach();
    let first = state.cache_stats();
    assert_eq!(state.retired_instructions(), 2);
    // The embedder can use its memory between runs.
    let mut byte = [0; 1];
    memory.read(CODE, &mut byte).unwrap();
    let mut interpreter = RawInterpreter::attach(state, &frontend, &mut memory, &mut trace);
    guest.cpu.set_pc(CODE);
    interpreter.run(&mut guest, budget).unwrap();
    let second = interpreter.cache_stats();
    assert_eq!(second.misses, first.misses, "nothing is lifted again");
    assert!(second.hits > first.hits);
    assert_eq!(interpreter.retired_instructions(), 4);
    // A frontend with another translation key starts from an empty cache.
    let interpreter = RawInterpreter::attach(interpreter.detach(), &other, &mut memory, &mut trace);
    assert_eq!(interpreter.cache_stats().resident, 0);

    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut memory = plain_memory();
        let mut guest = thread(&frontend);
        let mut jit =
            RawJit::with_frontend(&frontend, &mut memory, &mut trace, SystemJitMemory).unwrap();
        jit.run(&mut guest, budget).unwrap();
        let state = jit.detach();
        let first = state.cache_stats();
        assert!(first.resident > 0);
        let mut jit = RawJit::attach(state, &frontend, &mut memory, &mut trace);
        guest.cpu.set_pc(CODE);
        jit.run(&mut guest, budget).unwrap();
        assert_eq!(
            jit.cache_stats().misses,
            first.misses,
            "nothing is compiled again"
        );
        assert_eq!(registers(&guest).0, 6);
        let jit = RawJit::attach(jit.detach(), &other, &mut memory, &mut trace);
        assert_eq!(jit.cache_stats().resident, 0);
    }
}

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
/// Guest RAM with one device register at `DEVICE` that records writes and counts reads.
struct DeviceMemory {
    ram: AddressSpace,
    writes: Vec<u8>,
    reads: std::cell::Cell<u8>,
}

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
const DEVICE: Addr = Addr(0x10f0);

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
impl GuestMemoryRead for DeviceMemory {
    fn read(
        &self,
        address: Addr,
        output: &mut [u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
        if address == DEVICE {
            self.reads.set(self.reads.get() + 1);
            output.fill(self.reads.get());
            return Ok(());
        }
        self.ram.read(address, output)
    }

    fn fetch(
        &self,
        address: Addr,
        output: &mut [u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
        self.ram.fetch(address, output)
    }

    fn code_page(&self, address: Addr) -> Option<bifrost_runtime::core::CodePage> {
        self.ram.code_page(address)
    }
}

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
impl GuestMemory for DeviceMemory {
    fn write(
        &mut self,
        address: Addr,
        bytes: &[u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
        if address == DEVICE {
            self.writes.extend_from_slice(bytes);
            return Ok(());
        }
        self.ram.write(address, bytes)
    }
}

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
#[test]
fn the_jit_runs_over_embedder_memory_with_devices() {
    use bifrost_runtime::raw::{RawJit, SystemJitMemory};

    let frontend = Accumulator::new();
    // A = 42, store A to the device twice, then request service 1.
    let program = [0x01, 0x2a, 0x04, 0xf0, 0x02, 0x01, 0x04, 0xf0, 0xff, 0x01];
    let mut ram = AddressSpace::new(4096, 1).unwrap();
    ram.map(CODE, 4096, Protection::ReadWrite).unwrap();
    ram.write(CODE, &program).unwrap();
    ram.protect(CODE, 4096, Protection::ReadExecute).unwrap();
    let mut memory = DeviceMemory {
        ram,
        writes: Vec::new(),
        reads: std::cell::Cell::new(0),
    };
    assert_eq!(memory.identity(), None);
    let mut trace = ();
    let mut guest = thread(&frontend);
    let mut jit =
        RawJit::with_frontend(&frontend, &mut memory, &mut trace, SystemJitMemory).unwrap();
    for _ in 0..2 {
        guest.cpu.set_pc(CODE);
        let exit = jit
            .run(&mut guest, ExecutionBudget { instructions: 100 })
            .unwrap();
        assert!(matches!(exit, ExitReason::Service { data: 1, .. }));
    }
    assert!(
        jit.cache_stats().hits > 0,
        "translations are reused over embedder memory"
    );
    // The device saw every store, and RAM at its address never changed.
    assert_eq!(jit.memory_mut().writes, [42, 43, 42, 43]);
    let mut byte = [0xff; 1];
    jit.memory_mut().ram.read(DEVICE, &mut byte).unwrap();
    assert_eq!(byte, [0]);
}
