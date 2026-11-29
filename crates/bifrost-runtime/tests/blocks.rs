//! Multi-instruction blocks keep per-instruction budgets, faults, traces and helper results.

#![cfg(all(
    feature = "interp",
    any(feature = "guest-x86_64", feature = "guest-aarch64")
))]

use bifrost_runtime::{
    core::{
        AbiId, CpuState, FaultClass, GuestAddress as Addr, GuestIsa, GuestOs, GuestTarget,
        GuestThread, GuestThreadId, TraceEvent, TraceSink,
    },
    memory::{AddressSpace, GuestMemory, Protection},
    raw::{CacheStats, ExecutionBudget, ExecutionError, Executor, ExitReason, RawInterpreter},
};

const CODE: Addr = Addr(0x1000);
const DATA: Addr = Addr(0x2000);

#[derive(Clone, Copy, Debug)]
enum Backend {
    Interpreter,
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    Jit,
}

const BACKENDS: &[Backend] = &[
    Backend::Interpreter,
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    Backend::Jit,
];

#[derive(Default)]
struct Trace(Vec<TraceEvent>);

impl TraceSink for Trace {
    fn record(&mut self, event: TraceEvent) {
        self.0.push(event);
    }
}

impl Trace {
    fn steps(&self) -> Vec<u64> {
        self.0
            .iter()
            .filter_map(|event| match event {
                TraceEvent::Step { pc, .. } => Some(pc.0 - CODE.0),
                _ => None,
            })
            .collect()
    }
}

struct Run {
    exits: Vec<Result<ExitReason, ExecutionError>>,
    // Only the AArch64 tests check translation counts.
    #[cfg_attr(not(feature = "guest-aarch64"), allow(dead_code))]
    stats: CacheStats,
    trace: Trace,
}

fn target(isa: GuestIsa) -> GuestTarget {
    GuestTarget::new(isa, GuestOs::None, AbiId::Bare, Default::default()).unwrap()
}

fn memory(code: &[u8]) -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 2).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory.write(CODE, code).unwrap();
    memory.protect(CODE, 4096, Protection::ReadExecute).unwrap();
    memory.map(DATA, 4096, Protection::Guard).unwrap();
    memory
}

/// Runs `thread` once per budget, each time from where the previous run stopped.
fn run(backend: Backend, code: &[u8], thread: &mut GuestThread, budgets: &[u64]) -> Run {
    let isa = thread.cpu.isa();
    let mut memory = memory(code);
    let mut trace = Trace::default();
    let budget = |instructions| ExecutionBudget { instructions };
    let (exits, stats) = match backend {
        Backend::Interpreter => {
            let mut engine = RawInterpreter::new(&target(isa), &mut memory, &mut trace).unwrap();
            let exits = budgets
                .iter()
                .map(|&n| engine.run(thread, budget(n)))
                .collect();
            (exits, engine.cache_stats())
        }
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        Backend::Jit => {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            let mut engine =
                RawJit::new(&target(isa), &mut memory, &mut trace, SystemJitMemory).unwrap();
            let exits = budgets
                .iter()
                .map(|&n| engine.run(thread, budget(n)))
                .collect();
            (exits, engine.cache_stats())
        }
    };
    Run {
        exits,
        stats,
        trace,
    }
}

#[cfg(feature = "guest-aarch64")]
mod arm64 {
    use super::*;
    use bifrost_runtime::core::Arm64State;

    const MOVZ_X0_1: u32 = 0xd280_0020;
    const MOVZ_X0_5: u32 = 0xd280_00a0;
    const ADD_X0_1: u32 = 0x9100_0400;
    const ADD_X0_2: u32 = 0x9100_0800;
    const FADD_D0_D1_D2: u32 = 0x1e62_2820;
    const LDR_X2_X1: u32 = 0xf940_0022;
    const SVC_0: u32 = 0xd400_0001;

    fn bytes(words: &[u32]) -> Vec<u8> {
        words.iter().flat_map(|word| word.to_le_bytes()).collect()
    }

    fn thread(setup: impl FnOnce(&mut Arm64State)) -> GuestThread {
        let mut state = Arm64State {
            pc: CODE,
            sp: Addr(0x3000),
            ..Default::default()
        };
        state.x[1] = DATA.0;
        setup(&mut state);
        GuestThread {
            id: GuestThreadId(1),
            cpu: CpuState::AArch64(Box::new(state)),
            pending_fault: None,
        }
    }

    fn state(thread: &GuestThread) -> &Arm64State {
        let CpuState::AArch64(state) = &thread.cpu else {
            panic!("ARM64 fixture state");
        };
        state
    }

    const PROGRAM: [u32; 5] = [MOVZ_X0_1, ADD_X0_1, FADD_D0_D1_D2, ADD_X0_2, SVC_0];

    fn fp_operands(state: &mut Arm64State) {
        state.v[1] = u128::from(1.5f64.to_bits());
        state.v[2] = u128::from(2.25f64.to_bits());
    }

    #[test]
    fn one_block_runs_integer_and_floating_point_work_up_to_a_supervisor_call() {
        for &backend in BACKENDS {
            let mut thread = thread(fp_operands);
            let run = run(backend, &bytes(&PROGRAM), &mut thread, &[100]);
            assert_eq!(
                run.exits[0].as_ref().unwrap(),
                &ExitReason::Arm64SupervisorCall {
                    pc: Addr(CODE.0 + 16),
                    immediate: 0
                },
                "{backend:?}"
            );
            assert_eq!(state(&thread).x[0], 4, "{backend:?}");
            assert_eq!(state(&thread).v[0], u128::from(3.75f64.to_bits()));
            assert_eq!(thread.cpu.pc(), Addr(CODE.0 + 16));
            assert_eq!(run.trace.steps(), [0, 4, 8, 12, 16], "{backend:?}");
            assert_eq!(
                run.stats,
                CacheStats {
                    hits: 0,
                    misses: 1,
                    resident: 1
                },
                "{backend:?} translates the program as one block"
            );
        }
    }

    #[test]
    fn budgets_stop_inside_a_block_and_resume_at_the_next_instruction() {
        for &backend in BACKENDS {
            let mut thread = thread(fp_operands);
            let run = run(backend, &bytes(&PROGRAM), &mut thread, &[2, 1, 100]);
            assert!(matches!(run.exits[0], Ok(ExitReason::BudgetExhausted)));
            assert!(matches!(run.exits[1], Ok(ExitReason::BudgetExhausted)));
            assert!(matches!(
                run.exits[2],
                Ok(ExitReason::Arm64SupervisorCall { .. })
            ));
            assert_eq!(state(&thread).x[0], 4, "{backend:?}");
            assert_eq!(state(&thread).v[0], u128::from(3.75f64.to_bits()));
            assert_eq!(run.trace.steps(), [0, 4, 8, 12, 16], "{backend:?}");
        }
    }

    #[test]
    fn a_data_fault_inside_a_block_keeps_earlier_effects_and_reports_its_own_pc() {
        let program = bytes(&[MOVZ_X0_5, LDR_X2_X1, ADD_X0_1]);
        for &backend in BACKENDS {
            let mut thread = thread(|_| {});
            let run = run(backend, &program, &mut thread, &[100]);
            let Ok(ExitReason::Fault(fault)) = run.exits[0] else {
                panic!("{backend:?}: expected a guarded load fault");
            };
            assert_eq!(fault.pc, Addr(CODE.0 + 4));
            assert_eq!(fault.class, FaultClass::Guard);
            assert_eq!(thread.cpu.pc(), Addr(CODE.0 + 4));
            assert_eq!(state(&thread).x[0], 5, "{backend:?}");
            assert_eq!(state(&thread).x[2], 0);
            assert_eq!(run.trace.steps(), [0, 4], "{backend:?}");
            assert!(matches!(run.trace.0.last(), Some(TraceEvent::Fault(_))));
        }
    }

    #[test]
    fn an_unsupported_fpcr_inside_a_block_stops_at_the_floating_point_instruction() {
        let program = bytes(&[MOVZ_X0_5, FADD_D0_D1_D2, ADD_X0_1]);
        for &backend in BACKENDS {
            let mut thread = thread(|state| {
                fp_operands(state);
                state.fpcr = 1 << 8;
            });
            let run = run(backend, &program, &mut thread, &[100]);
            assert!(
                matches!(
                    run.exits[0],
                    Err(ExecutionError::UnsupportedArm64Fpcr { pc, fpcr: 0x100 })
                        if pc == Addr(CODE.0 + 4)
                ),
                "{backend:?}: {:?}",
                run.exits[0]
            );
            assert_eq!(state(&thread).x[0], 5, "{backend:?}");
            assert_eq!(state(&thread).v[0], 0);
            assert_eq!(thread.cpu.pc(), Addr(CODE.0 + 4));
        }
    }
}

#[cfg(feature = "guest-x86_64")]
mod x86 {
    use super::*;

    /// mov rax, 40; add rax, 2; mov rax, [rbx]; ud2
    const PROGRAM: &[u8] = &[
        0x48, 0xb8, 40, 0, 0, 0, 0, 0, 0, 0, 0x48, 0x83, 0xc0, 0x02, 0x48, 0x8b, 0x03, 0x0f, 0x0b,
    ];

    fn thread(rbx: u64) -> GuestThread {
        let mut cpu = CpuState::X86_64(Box::default());
        cpu.set_pc(CODE);
        let CpuState::X86_64(state) = &mut cpu else {
            unreachable!()
        };
        state.gpr[3] = rbx;
        GuestThread {
            id: GuestThreadId(1),
            cpu,
            pending_fault: None,
        }
    }

    fn rax(thread: &GuestThread) -> u64 {
        let CpuState::X86_64(state) = &thread.cpu else {
            panic!("x86-64 fixture state");
        };
        state.gpr[0]
    }

    #[test]
    fn faults_inside_a_block_report_the_faulting_instruction() {
        for &backend in BACKENDS {
            let mut thread = thread(DATA.0);
            let run = run(backend, PROGRAM, &mut thread, &[100]);
            let Ok(ExitReason::Fault(fault)) = run.exits[0] else {
                panic!("{backend:?}: expected a guarded load fault");
            };
            assert_eq!(fault.pc, Addr(CODE.0 + 14), "{backend:?}");
            assert_eq!(rax(&thread), 42, "{backend:?}");
            assert_eq!(run.trace.steps(), [0, 10, 14], "{backend:?}");
        }
    }

    #[test]
    fn budgets_split_blocks_and_illegal_instructions_end_them() {
        for &backend in BACKENDS {
            let mut thread = thread(CODE.0);
            let run = run(backend, PROGRAM, &mut thread, &[1, 100]);
            assert!(matches!(run.exits[0], Ok(ExitReason::BudgetExhausted)));
            let Ok(ExitReason::Fault(fault)) = run.exits[1] else {
                panic!("{backend:?}: expected UD2 to fault");
            };
            assert_eq!(fault.class, FaultClass::IllegalInstruction);
            assert_eq!(fault.pc, Addr(CODE.0 + 17), "{backend:?}");
            // The load reads the first eight code bytes.
            assert_eq!(
                rax(&thread),
                u64::from_le_bytes([0x48, 0xb8, 40, 0, 0, 0, 0, 0])
            );
            assert_eq!(run.trace.steps(), [0, 10, 14, 17], "{backend:?}");
        }
    }
}
