//! Cycle-counted execution: frontends charge instruction costs to a cycle counter register,
//! and executors stop at the first instruction boundary at or after a deadline.
#![cfg(feature = "interp")]

use bifrost_runtime::{
    core::{
        ArchitectureId, CpuState, CustomState, GuestAddress as Addr, GuestMemoryRead, GuestTarget,
        GuestThread, GuestThreadId, RegisterLayout, RegisterSpec,
    },
    ir::{
        FrontendError, GuestFrontend, InstructionBuilder, IntOp, IntPredicate, IrFunction,
        Register, Type, lift_straight_line,
    },
    memory::{AddressSpace, GuestMemory, Protection},
    raw::{ExecutionBudget, ExecutionError, ExitReason, RawInterpreter},
};

const TIMED: ArchitectureId = ArchitectureId("bifrost.test.timed");
const A: Register = Register::Custom(0);
const CYCLES: Register = Register::Custom(1);
const CODE: Addr = Addr(0x1000);

/// Two-byte instructions with fixed and data-dependent costs.
///
/// | Opcode | Effect | Cycles |
/// | --- | --- | --- |
/// | `02 nn` | `A += nn` | 8 |
/// | `05 nn` | jump to `0x1000 + nn` | 12 |
/// | `04 aa` | store `A` at `0x2000 + aa`, 4 cycles in | 8 |
/// | `06 nn` | skip the next instruction when `A == nn` | 8, or 12 when skipping |
/// | `ff nn` | service request `nn` | charged by the embedder |
struct Timed {
    target: GuestTarget,
    counts: bool,
}

impl Timed {
    fn new(counts: bool) -> Self {
        let layout = RegisterLayout::new(
            vec![
                RegisterSpec::integer("a", 8),
                RegisterSpec::integer("cycles", 64),
            ],
            None,
        )
        .unwrap();
        // Without a declared counter the executors cannot tell time.
        let layout = if counts {
            layout.with_cycle_counter(1).unwrap()
        } else {
            layout
        };
        Self {
            target: GuestTarget::custom(TIMED, layout),
            counts,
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
            0x02 => {
                ir.charge_cycles(CYCLES, 8);
                let a = ir.read(A);
                let value = ir.constant(Type::I8, u128::from(operand));
                let sum = ir.int(IntOp::Add, a, value);
                ir.write(A, sum);
                Ok(ir.finish_next())
            }
            0x05 => {
                ir.charge_cycles(CYCLES, 12);
                let target = ir.address(Addr(CODE.0 + u64::from(operand)));
                Ok(ir.finish_jump(target))
            }
            0x06 => {
                let a = ir.read(A);
                let value = ir.constant(Type::I8, u128::from(operand));
                let skip = ir.compare(IntPredicate::Eq, a, value);
                let long = ir.constant(Type::I64, 12);
                let short = ir.constant(Type::I64, 8);
                let cost = ir.select(skip, long, short);
                ir.add_cycles(CYCLES, cost);
                let following = ir.address(Addr(pc.0 + 4));
                let next = ir.address(Addr(pc.0 + 2));
                let target = ir.select(skip, following, next);
                Ok(ir.finish_jump(target))
            }
            0x04 => {
                // The store happens 4 cycles in, and the instruction takes 8.
                ir.charge_cycles(CYCLES, 4);
                let a = ir.read(A);
                let address = ir.address(Addr(0x2000 + u64::from(operand)));
                ir.store(
                    address,
                    a,
                    bifrost_runtime::ir::MemoryLayout {
                        ty: Type::I8,
                        alignment: 1,
                        endian: bifrost_runtime::ir::Endian::Little,
                    },
                );
                ir.charge_cycles(CYCLES, 4);
                Ok(ir.finish_next())
            }
            0xff => ir.finish_service(1, u64::from(operand)),
            _ => Err(FrontendError::Other("undefined opcode".into())),
        }
    }
}

impl GuestFrontend for Timed {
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

    fn max_cycles_per_instruction(&self) -> Option<u32> {
        self.counts.then_some(12)
    }
}

fn memory(program: &[u8]) -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 1).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory.write(CODE, program).unwrap();
    memory.protect(CODE, 4096, Protection::ReadExecute).unwrap();
    memory
}

fn thread(frontend: &Timed) -> GuestThread {
    let mut state = CustomState::new(TIMED, frontend.target.register_layout().unwrap().clone());
    state.pc = CODE;
    GuestThread {
        id: GuestThreadId(1),
        cpu: CpuState::Custom(Box::new(state)),
        pending_fault: None,
    }
}

fn read(thread: &GuestThread) -> (u64, u128, Addr) {
    let CpuState::Custom(state) = &thread.cpu else {
        unreachable!()
    };
    (state.cycles().unwrap(), state.get(0).unwrap(), state.pc)
}

/// `A += 1` then jump back: 20 cycles per iteration, with boundaries at 8, 20, 28, 40, ...
const LOOP: [u8; 4] = [0x02, 0x01, 0x05, 0x00];

/// Calls `run(thread, budget, deadline)` on each available backend.
fn each_backend(
    program: &[u8],
    frontend: &Timed,
    mut check: impl FnMut(
        &mut dyn FnMut(&mut GuestThread, u64, u64) -> Result<ExitReason, ExecutionError>,
        &mut GuestThread,
    ),
) {
    let mut trace = ();
    let mut ram = memory(program);
    let mut guest = thread(frontend);
    let mut interpreter = RawInterpreter::with_frontend(frontend, &mut ram, &mut trace);
    check(
        &mut |thread, budget, deadline| {
            interpreter.run_until_cycle(
                thread,
                ExecutionBudget {
                    instructions: budget,
                },
                deadline,
            )
        },
        &mut guest,
    );
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut ram = memory(program);
        let mut guest = thread(frontend);
        let mut jit =
            RawJit::with_frontend(frontend, &mut ram, &mut trace, SystemJitMemory).unwrap();
        check(
            &mut |thread, budget, deadline| {
                jit.run_until_cycle(
                    thread,
                    ExecutionBudget {
                        instructions: budget,
                    },
                    deadline,
                )
            },
            &mut guest,
        );
    }
}

#[test]
fn runs_stop_at_the_first_boundary_at_or_after_the_deadline() {
    let frontend = Timed::new(true);
    each_backend(&LOOP, &frontend, |run, guest| {
        // 100 is a boundary: five iterations exactly.
        assert_eq!(run(guest, 1_000, 100).unwrap(), ExitReason::BudgetExhausted);
        assert_eq!(read(guest), (100, 5, CODE));
        // 101 falls inside the add, so the run finishes it and stops at 108.
        run(guest, 1_000, 101).unwrap();
        assert_eq!(read(guest), (108, 6, Addr(CODE.0 + 2)));
        // A deadline that has passed runs nothing.
        run(guest, 1_000, 50).unwrap();
        assert_eq!(read(guest).0, 108);
        // Long runs still end exactly on boundaries.
        run(guest, u64::MAX, 20_000).unwrap();
        // 1000 iterations wrap the 8-bit A to 1000 mod 256.
        assert_eq!(read(guest), (20_000, 232, CODE));
        // The instruction budget can end a run first.
        run(guest, 3, 1_000_000).unwrap();
        assert_eq!(read(guest).0, 20_028);
    });
}

#[test]
fn data_dependent_costs_are_charged() {
    // A = 1; skip if A == 1 (12 cycles, taken); the skipped add; A += 2 (8 cycles); service.
    let program = [0x02, 0x01, 0x06, 0x01, 0x02, 0x40, 0x02, 0x02, 0xff, 0x07];
    let frontend = Timed::new(true);
    each_backend(&program, &frontend, |run, guest| {
        let exit = run(guest, 100, 1_000).unwrap();
        assert!(matches!(exit, ExitReason::Service { data: 7, .. }));
        assert_eq!(read(guest), (8 + 12 + 8, 3, Addr(CODE.0 + 8)));
    });
}

#[test]
fn untimed_frontends_cannot_run_to_deadlines() {
    let frontend = Timed::new(false);
    each_backend(&LOOP, &frontend, |run, guest| {
        assert!(matches!(
            run(guest, 10, 100),
            Err(ExecutionError::CyclesUnavailable)
        ));
    });
}

#[test]
fn cycle_counters_must_be_64_bit_integers() {
    let layout = RegisterLayout::new(
        vec![
            RegisterSpec::integer("a", 8),
            RegisterSpec::integer("cycles", 64),
        ],
        None,
    )
    .unwrap();
    assert!(layout.clone().with_cycle_counter(0).is_err());
    assert!(layout.clone().with_cycle_counter(2).is_err());
    assert_eq!(
        layout.with_cycle_counter(1).unwrap().cycle_counter(),
        Some(1)
    );
}

#[test]
fn engines_keep_executors_between_runs_and_follow_the_policy() {
    use bifrost_runtime::{
        core::{ExecutionPolicy, ExecutionStrategy, FallbackPolicy},
        raw::Engine,
    };
    let frontend = Timed::new(true);
    let mut strategies = vec![ExecutionStrategy::Interpreter];
    if cfg!(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    )) {
        strategies.push(ExecutionStrategy::Jit);
    }
    for strategy in strategies {
        let mut ram = memory(&LOOP);
        let mut guest = thread(&frontend);
        let mut engine =
            Engine::new(&ExecutionPolicy::only(strategy), &frontend, &mut ram).unwrap();
        assert_eq!(engine.strategy(), strategy);
        for frame in 1..=5u64 {
            let (exit, retired) = engine
                .run(
                    &frontend,
                    &mut ram,
                    &mut guest,
                    ExecutionBudget {
                        instructions: u64::MAX,
                    },
                    Some(frame * 1_000),
                )
                .unwrap();
            assert_eq!(exit, ExitReason::BudgetExhausted);
            assert_eq!(
                retired, 100,
                "50 iterations of two instructions per 1000 cycles"
            );
            // The machine owns its memory between runs.
            let mut code = [0; 2];
            ram.read(CODE, &mut code).unwrap();
            assert_eq!(code, [0x02, 0x01]);
        }
        assert_eq!(read(&guest), (5_000, 250, CODE));
    }
    // Policies resolve against what this build and host provide.
    let mut ram = memory(&LOOP);
    let auto = ExecutionPolicy::new(
        vec![ExecutionStrategy::Native, ExecutionStrategy::Interpreter],
        FallbackPolicy::NextAvailable,
    )
    .unwrap();
    assert_eq!(
        Engine::new(&auto, &frontend, &mut ram).unwrap().strategy(),
        ExecutionStrategy::Interpreter
    );
    assert!(matches!(
        Engine::new(
            &ExecutionPolicy::only(ExecutionStrategy::Aot),
            &frontend,
            &mut ram
        ),
        Err(ExecutionError::Policy(_))
    ));
}

/// Guest RAM that records the time of every data access.
struct Clocked {
    ram: AddressSpace,
    now: u64,
    writes: Vec<(u64, u64)>,
}

impl GuestMemoryRead for Clocked {
    fn read(
        &self,
        address: Addr,
        output: &mut [u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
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

impl GuestMemory for Clocked {
    fn set_time(&mut self, cycles: u64) {
        self.now = cycles;
    }

    fn write(
        &mut self,
        address: Addr,
        bytes: &[u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
        self.writes.push((self.now, address.0));
        self.ram.write(address, bytes)
    }
}

#[test]
fn memories_see_the_cycle_of_each_access() {
    use bifrost_runtime::{
        core::{ExecutionPolicy, ExecutionStrategy},
        raw::Engine,
    };
    // A += 1 (8); store at 12; store at 20; service.
    let program = [0x02, 0x01, 0x04, 0x00, 0x04, 0x01, 0xff, 0x01];
    let frontend = Timed::new(true);
    let mut strategies = vec![ExecutionStrategy::Interpreter];
    if cfg!(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    )) {
        strategies.push(ExecutionStrategy::Jit);
    }
    for strategy in strategies {
        let mut ram = AddressSpace::new(4096, 2).unwrap();
        ram.map(CODE, 0x2000, Protection::ReadWrite).unwrap();
        ram.write(CODE, &program).unwrap();
        ram.protect(CODE, 0x1000, Protection::ReadExecute).unwrap();
        let mut memory = Clocked {
            ram,
            now: 0,
            writes: Vec::new(),
        };
        let mut guest = thread(&frontend);
        let mut engine =
            Engine::new(&ExecutionPolicy::only(strategy), &frontend, &mut memory).unwrap();
        for _ in 0..2 {
            guest.cpu.set_pc(CODE);
            engine
                .run(
                    &frontend,
                    &mut memory,
                    &mut guest,
                    ExecutionBudget { instructions: 100 },
                    None,
                )
                .unwrap();
        }
        assert_eq!(
            memory.writes,
            [(12, 0x2000), (20, 0x2001), (36, 0x2000), (44, 0x2001)],
            "{strategy:?}"
        );
    }
}

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
#[test]
fn tiered_jits_compile_only_hot_complete_blocks() {
    use bifrost_runtime::raw::{Executor, RawJit, SystemJitMemory};
    let frontend = Timed::new(true);
    let mut trace = ();
    // LOOP is one complete two-instruction block.
    let mut ram = memory(&LOOP);
    let mut guest = thread(&frontend);
    let mut jit = RawJit::with_frontend(&frontend, &mut ram, &mut trace, SystemJitMemory).unwrap();
    jit.set_tiering(Some(3));
    // Each run executes the block twice; the third execution compiles it.
    let twice = ExecutionBudget { instructions: 4 };
    jit.run(&mut guest, twice).unwrap();
    assert_eq!(jit.cache_stats().resident, 0, "still interpreted");
    jit.run(&mut guest, twice).unwrap();
    assert_eq!(jit.cache_stats().resident, 1, "compiled once hot");
    let before = jit.cache_stats().hits;
    jit.run(&mut guest, twice).unwrap();
    assert!(jit.cache_stats().hits > before, "and run compiled");
    assert_eq!(read(&guest), (120, 6, CODE));
    // Runs cut short inside the block are interpreted however often they happen.
    let mut ram = memory(&LOOP);
    let mut guest = thread(&frontend);
    let mut jit = RawJit::with_frontend(&frontend, &mut ram, &mut trace, SystemJitMemory).unwrap();
    jit.set_tiering(Some(3));
    for _ in 0..20 {
        jit.run(&mut guest, ExecutionBudget { instructions: 1 })
            .unwrap();
    }
    assert_eq!(jit.cache_stats().resident, 0);
    assert_eq!(read(&guest), (200, 10, CODE));
}

/// Two banks of code at the same address, with code-page generations that name the bank.
struct Banked {
    banks: [Vec<u8>; 2],
    bank: usize,
}

impl GuestMemoryRead for Banked {
    fn read(
        &self,
        address: Addr,
        output: &mut [u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
        let offset = address
            .0
            .checked_sub(CODE.0)
            .ok_or(bifrost_runtime::core::MemoryError::Unmapped(address))?
            as usize;
        let bank = &self.banks[self.bank];
        let bytes = bank
            .get(offset..offset + output.len())
            .ok_or(bifrost_runtime::core::MemoryError::Unmapped(address))?;
        output.copy_from_slice(bytes);
        Ok(())
    }

    fn fetch(
        &self,
        address: Addr,
        output: &mut [u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
        self.read(address, output)
    }

    fn code_page(&self, address: Addr) -> Option<bifrost_runtime::core::CodePage> {
        (address.0 >= CODE.0).then_some(bifrost_runtime::core::CodePage {
            start: CODE,
            len: 0x1000,
            generation: self.bank as u64 + 1,
            writable: false,
        })
    }
}

impl GuestMemory for Banked {
    fn write(&mut self, address: Addr, _: &[u8]) -> Result<(), bifrost_runtime::core::MemoryError> {
        Err(bifrost_runtime::core::MemoryError::Unmapped(address))
    }
}

#[test]
fn translations_of_switched_banks_stay_cached() {
    // Bank 0 adds 1, bank 1 adds 2; both then request service 7.
    let mut memory = Banked {
        banks: [vec![0x02, 0x01, 0xff, 0x07], vec![0x02, 0x02, 0xff, 0x07]],
        bank: 0,
    };
    let frontend = Timed::new(true);
    let mut trace = ();
    let mut guest = thread(&frontend);
    let budget = ExecutionBudget { instructions: 10 };
    let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut memory, &mut trace);
    let mut expected_a = 0;
    for bank in [0, 1, 0, 1, 0] {
        guest.cpu.set_pc(CODE);
        interpreter.memory_mut().write(CODE, &[]).ok();
        let state = interpreter.detach();
        memory.bank = bank;
        interpreter = RawInterpreter::attach(state, &frontend, &mut memory, &mut trace);
        let exit =
            bifrost_runtime::raw::Executor::run(&mut interpreter, &mut guest, budget).unwrap();
        assert!(matches!(exit, ExitReason::Service { data: 7, .. }));
        expected_a += bank as u128 + 1;
        assert_eq!(read(&guest).1, expected_a);
    }
    // Each bank's block was lifted once; switching back found it again.
    let stats = interpreter.cache_stats();
    assert_eq!((stats.misses, stats.resident), (2, 2), "{stats:?}");
}

/// RAM that asks the executor to stop after any write to `0x2001`.
struct Interrupting {
    ram: AddressSpace,
    now: u64,
    request: Option<u64>,
}

impl GuestMemoryRead for Interrupting {
    fn read(
        &self,
        address: Addr,
        output: &mut [u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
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

impl GuestMemory for Interrupting {
    fn set_time(&mut self, cycles: u64) {
        self.now = cycles;
    }

    fn take_deadline_request(&mut self) -> Option<u64> {
        self.request.take()
    }

    fn write(
        &mut self,
        address: Addr,
        bytes: &[u8],
    ) -> Result<(), bifrost_runtime::core::MemoryError> {
        if address == Addr(0x2001) {
            self.request = Some(self.now);
        }
        self.ram.write(address, bytes)
    }
}

#[test]
fn memory_requests_stop_runs_after_the_requesting_instruction() {
    use bifrost_runtime::{
        core::{ExecutionPolicy, ExecutionStrategy},
        raw::Engine,
    };
    // A += 1; store at $2000; store at $2001, which asks to stop; A += 1; A += 1; service.
    let program = [
        0x02, 0x01, 0x04, 0x00, 0x04, 0x01, 0x02, 0x01, 0x02, 0x01, 0xff, 0x01,
    ];
    let frontend = Timed::new(true);
    let mut strategies = vec![ExecutionStrategy::Interpreter];
    if cfg!(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    )) {
        strategies.push(ExecutionStrategy::Jit);
    }
    for strategy in strategies {
        let mut ram = AddressSpace::new(4096, 2).unwrap();
        ram.map(CODE, 0x2000, Protection::ReadWrite).unwrap();
        ram.write(CODE, &program).unwrap();
        ram.protect(CODE, 0x1000, Protection::ReadExecute).unwrap();
        let mut memory = Interrupting {
            ram,
            now: 0,
            request: None,
        };
        let mut engine =
            Engine::new(&ExecutionPolicy::only(strategy), &frontend, &mut memory).unwrap();
        // Run the program enough times for the JIT to compile its block.
        for _ in 0..60 {
            let mut guest = thread(&frontend);
            let (exit, retired) = engine
                .run(
                    &frontend,
                    &mut memory,
                    &mut guest,
                    ExecutionBudget { instructions: 100 },
                    Some(1_000),
                )
                .unwrap();
            assert_eq!(exit, ExitReason::BudgetExhausted, "{strategy:?}");
            // Three instructions retired; the run stopped at the boundary after the store.
            assert_eq!(
                (retired, read(&guest)),
                (3, (24, 1, Addr(CODE.0 + 6))),
                "{strategy:?}"
            );
        }
        assert!(
            strategy == ExecutionStrategy::Interpreter
                || engine.cache_stats().is_some_and(|stats| stats.resident > 0),
            "the JIT compiled the block"
        );
    }
}
