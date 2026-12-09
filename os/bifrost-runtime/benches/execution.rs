//! Guest execution throughput for small loop kernels on each backend.
//!
//! Run with `cargo bench --locked -p bifrost-runtime --all-features`. Pass a kernel or
//! backend name to filter, for example `cargo bench ... -- arm64-fp`. The harness has no
//! dependencies: it reports the median of several timed runs after a warm-up run.

use bifrost_runtime::{
    core::{
        AbiId, Arm64State, CpuState, GuestAddress as Addr, GuestIsa, GuestOs, GuestTarget,
        GuestThread, GuestThreadId,
    },
    memory::{AddressSpace, GuestMemory, Protection},
    raw::{ExecutionBudget, Executor, ExitReason, RawInterpreter},
};
use std::time::{Duration, Instant};

const CODE: Addr = Addr(0x1000);
const DATA: Addr = Addr(0x10000);
const DATA_BYTES: u64 = 0x4000;
const ITERATIONS: u64 = 1000;
const SAMPLES: usize = 7;

struct Kernel {
    name: &'static str,
    isa: GuestIsa,
    code: Vec<u8>,
    /// Guest instructions retired by one run.
    instructions: u64,
}

fn arm64(words: &[u32]) -> Vec<u8> {
    words.iter().flat_map(|word| word.to_le_bytes()).collect()
}

fn kernels() -> Vec<Kernel> {
    let n = ITERATIONS;
    vec![
        Kernel {
            name: "arm64-alu",
            isa: GuestIsa::AArch64,
            // movz x1, #1000; loop: add x0, x0, #1; add x2, x2, x0; eor x3, x3, x2;
            // sub x1, x1, #1; cbnz x1, loop; svc #0
            code: arm64(&[
                0xd280_7d01,
                0x9100_0400,
                0x8b00_0042,
                0xca02_0063,
                0xd100_0421,
                0xb5ff_ff81,
                0xd400_0001,
            ]),
            instructions: 1 + 5 * n,
        },
        Kernel {
            // The arm64-alu work six times per iteration: the difference from arm64-alu per
            // guest instruction is the cost of entering and leaving a block.
            name: "arm64-alu-long",
            isa: GuestIsa::AArch64,
            // movz x1, #1000; loop: 6 x (add x0, x0, #1; add x2, x2, x0; eor x3, x3, x2);
            // sub x1, x1, #1; cbnz x1, loop; svc #0
            code: arm64(
                &std::iter::once(0xd280_7d01)
                    .chain([0x9100_0400, 0x8b00_0042, 0xca02_0063].repeat(6))
                    .chain([0xd100_0421, 0xb5ff_fda1, 0xd400_0001])
                    .collect::<Vec<_>>(),
            ),
            instructions: 1 + 20 * n,
        },
        Kernel {
            name: "arm64-copy",
            isa: GuestIsa::AArch64,
            // movz x1, #1000; loop: ldr x4, [x5], #8; str x4, [x6], #8;
            // sub x1, x1, #1; cbnz x1, loop; svc #0
            code: arm64(&[
                0xd280_7d01,
                0xf840_84a4,
                0xf800_84c4,
                0xd100_0421,
                0xb5ff_ffa1,
                0xd400_0001,
            ]),
            instructions: 1 + 4 * n,
        },
        Kernel {
            name: "arm64-fp",
            isa: GuestIsa::AArch64,
            // movz x1, #1000; loop: fmadd d0, d1, d2, d0; fadd d3, d3, d1;
            // sub x1, x1, #1; cbnz x1, loop; svc #0
            code: arm64(&[
                0xd280_7d01,
                0x1f42_0020,
                0x1e61_2863,
                0xd100_0421,
                0xb5ff_ffa1,
                0xd400_0001,
            ]),
            instructions: 1 + 4 * n,
        },
        Kernel {
            name: "x86-alu",
            isa: GuestIsa::X86_64,
            // mov rcx, 1000; loop: add rax, rcx; add rdx, rax; sub rcx, 1; jne loop; ud2
            code: vec![
                0x48, 0xb9, 0xe8, 0x03, 0, 0, 0, 0, 0, 0, 0x48, 0x01, 0xc8, 0x48, 0x01, 0xc2, 0x48,
                0x83, 0xe9, 0x01, 0x75, 0xf4, 0x0f, 0x0b,
            ],
            instructions: 1 + 4 * n,
        },
        Kernel {
            name: "x86-copy",
            isa: GuestIsa::X86_64,
            // mov rcx, 1000; loop: mov rax, [rsi]; mov [rdi], rax; add rsi, 8; add rdi, 8;
            // sub rcx, 1; jne loop; ud2
            code: vec![
                0x48, 0xb9, 0xe8, 0x03, 0, 0, 0, 0, 0, 0, 0x48, 0x8b, 0x06, 0x48, 0x89, 0x07, 0x48,
                0x83, 0xc6, 0x08, 0x48, 0x83, 0xc7, 0x08, 0x48, 0x83, 0xe9, 0x01, 0x75, 0xec, 0x0f,
                0x0b,
            ],
            instructions: 1 + 6 * n,
        },
    ]
}

fn memory(kernel: &Kernel) -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 16).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory.write(CODE, &kernel.code).unwrap();
    memory.protect(CODE, 4096, Protection::ReadExecute).unwrap();
    memory.map(DATA, DATA_BYTES, Protection::ReadWrite).unwrap();
    memory
}

fn thread(isa: GuestIsa) -> GuestThread {
    let cpu = match isa {
        GuestIsa::AArch64 => {
            let mut state = Arm64State {
                pc: CODE,
                ..Default::default()
            };
            state.x[5] = DATA.0;
            state.x[6] = DATA.0 + DATA_BYTES / 2;
            state.v[1] = u128::from(1.000_001f64.to_bits());
            state.v[2] = u128::from(0.5f64.to_bits());
            CpuState::AArch64(Box::new(state))
        }
        _ => {
            let mut cpu = CpuState::X86_64(Box::default());
            cpu.set_pc(CODE);
            if let CpuState::X86_64(state) = &mut cpu {
                state.gpr[6] = DATA.0;
                state.gpr[7] = DATA.0 + DATA_BYTES / 2;
            }
            cpu
        }
    };
    GuestThread {
        id: GuestThreadId(1),
        cpu,
        pending_fault: None,
    }
}

fn finished(exit: ExitReason) -> bool {
    matches!(
        exit,
        ExitReason::Arm64SupervisorCall { .. } | ExitReason::Fault(_)
    )
}

/// Times complete kernel runs on one executor, reusing its translation cache.
fn measure(kernel: &Kernel, executor: &mut impl Executor) -> Duration {
    let budget = ExecutionBudget {
        instructions: kernel.instructions + 1,
    };
    let mut samples = Vec::with_capacity(SAMPLES);
    for sample in 0..=SAMPLES {
        let mut thread = thread(kernel.isa);
        let start = Instant::now();
        let exit = executor.run(&mut thread, budget).unwrap();
        let elapsed = start.elapsed();
        assert!(finished(exit), "{} stopped with {exit:?}", kernel.name);
        if sample != 0 {
            samples.push(elapsed);
        }
    }
    samples.sort();
    samples[samples.len() / 2]
}

fn report(kernel: &Kernel, backend: &str, time: Duration) {
    let mips = kernel.instructions as f64 / time.as_secs_f64() / 1e6;
    println!(
        "{:<12} {:<12} {:>10.1} us {:>9.1} M guest instructions/s",
        kernel.name,
        backend,
        time.as_secs_f64() * 1e6,
        mips
    );
}

fn main() {
    let filters: Vec<String> = std::env::args()
        .skip(1)
        .filter(|arg| !arg.starts_with('-'))
        .collect();
    let selected = |name: &str| filters.is_empty() || filters.iter().any(|f| name.contains(f));
    for kernel in kernels() {
        let target =
            GuestTarget::new(kernel.isa, GuestOs::None, AbiId::Bare, Default::default()).unwrap();
        if selected(&format!("{} interpreter", kernel.name)) {
            let mut memory = memory(&kernel);
            let mut trace = ();
            let mut engine = RawInterpreter::new(&target, &mut memory, &mut trace).unwrap();
            report(&kernel, "interpreter", measure(&kernel, &mut engine));
        }
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        if selected(&format!("{} jit", kernel.name)) {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            let mut memory = memory(&kernel);
            let mut trace = ();
            let mut engine =
                RawJit::new(&target, &mut memory, &mut trace, SystemJitMemory).unwrap();
            report(&kernel, "jit", measure(&kernel, &mut engine));
        }
    }
}
