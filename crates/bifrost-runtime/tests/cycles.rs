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
        .unwrap()
        .with_cycle_counter(1)
        .unwrap();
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
