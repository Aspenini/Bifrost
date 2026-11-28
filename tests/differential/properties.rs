//! Properties checked by the `fuzz/` targets and by the deterministic `fuzz-smoke` test.
//!
//! Each function accepts arbitrary bytes and panics only when it finds a bug: a panic in
//! Bifröst code, IR that fails verification after lifting, or a disagreement between the
//! interpreter and the JIT on guest state, memory, trace or exit.

#![allow(dead_code)]

use bifrost_runtime::{
    core::{
        AbiId, Arm64State, CpuState, GuestAddress as Addr, GuestIsa, GuestOs, GuestTarget,
        GuestThread, GuestThreadId, TraceEvent, TraceSink,
    },
    memory::{AddressSpace, GuestMemory, GuestMemoryRead, Protection},
    raw::{ExecutionBudget, ExecutionError, Executor, ExitReason, RawInterpreter},
};

const CODE: Addr = Addr(0x1000);
const DATA: Addr = Addr(0x4000);
const PAGE: u64 = 4096;
const MAX_CODE: usize = 256;

/// Valid A64 encodings across the supported classes, with the register fields that structured
/// inputs may replace. Mutating only those fields keeps the words decodable.
const ARM64_TEMPLATES: &[(u32, u32)] = &[
    (0xd280_0520, RD),    // movz x0, #41
    (0xf900_0420, RD_RN), // str x0, [x1]
    (0xd503_3bbf, 0),     // dmb ish
    (0xf940_0422, RD_RN), // ldr x2, [x1, #8]
    (0xb100_0440, RD_RN), // adds x0, x2, #1
    (0xf100_a81f, RN),    // cmp x0, #42
    (0x5400_0061, 0),     // b.ne +12
    (0x9100_0400, RD_RN), // add x0, x0, #1
    (0x8b00_0042, RD_RN), // add x2, x2, x0
    (0xca02_0063, RD_RN), // eor x3, x3, x2
    (0xd100_0421, RD_RN), // sub x1, x1, #1
    (0xb5ff_ff81, RD),    // cbnz x1, -16
    (0xf840_84a4, RD_RN), // ldr x4, [x5], #8
    (0xf800_84c4, RD_RN), // str x4, [x6], #8
    (0x1f42_0020, RD_RN), // fmadd d0, d1, d2, d0
    (0x1e61_2863, RD_RN), // fadd d3, d3, d1
    (0x1e62_2820, RD_RN), // fadd d0, d1, d2
    (0x9ac0_0c20, RD_RN), // sdiv x0, x1, x0
    (0x9b02_7c20, RD_RN), // mul x0, x1, x2
    (0x9ac0_4c20, RD_RN), // crc32x w0, w1, x0
    (0xd65f_03c0, 0),     // ret
    (0xd400_0001, 0),     // svc #0
    (0xd503_201f, 0),     // nop
    (0xd503_3fdf, 0),     // isb
];
const RD: u32 = 0x1f;
const RN: u32 = 0x1f << 5;
const RD_RN: u32 = RD | RN;

/// Instructions accepted by the x86-64 subset, concatenated by structured inputs.
const X86_TEMPLATES: &[&[u8]] = &[
    &[0x48, 0x01, 0xd8],                   // add rax, rbx
    &[0x48, 0x29, 0xd8],                   // sub rax, rbx
    &[0x48, 0x39, 0xd8],                   // cmp rax, rbx
    &[0x48, 0x83, 0xc0, 0xff],             // add rax, -1
    &[0x48, 0x8b, 0x06],                   // mov rax, [rsi]
    &[0x48, 0x89, 0x07],                   // mov [rdi], rax
    &[0x48, 0x8d, 0x44, 0x24, 0x08],       // lea rax, [rsp + 8]
    &[0x48, 0xb9, 3, 0, 0, 0, 0, 0, 0, 0], // mov rcx, 3
    &[0x75, 0x02],                         // jne +2
    &[0x74, 0xfc],                         // je -4
    &[0xe8, 0, 0, 0, 0],                   // call +0
    &[0xc3],                               // ret
    &[0x90],                               // nop
    &[0x0f, 0x0b],                         // ud2
];

/// A small deterministic generator for values derived from fuzz input.
struct Bytes<'a>(&'a [u8]);

impl Bytes<'_> {
    fn byte(&mut self) -> u8 {
        let (&first, rest) = self.0.split_first().unwrap_or((&0, &[]));
        self.0 = rest;
        first
    }

    fn word(&mut self) -> u64 {
        u64::from_le_bytes(std::array::from_fn(|_| self.byte()))
    }

    /// Mostly small values and pointers into the data page, so accesses often succeed.
    fn register(&mut self) -> u64 {
        match self.byte() % 4 {
            0 => u64::from(self.byte()),
            1 | 2 => DATA.0 + u64::from(self.byte()) * 8,
            _ => self.word(),
        }
    }
}

#[derive(Default, PartialEq, Debug)]
struct Trace(Vec<TraceEvent>);

impl TraceSink for Trace {
    fn record(&mut self, event: TraceEvent) {
        self.0.push(event);
    }
}

fn memory(code: &[u8]) -> AddressSpace {
    let mut memory = AddressSpace::new(PAGE as usize, 4).unwrap();
    memory.map(CODE, PAGE, Protection::ReadWrite).unwrap();
    memory.write(CODE, code).unwrap();
    memory.protect(CODE, PAGE, Protection::ReadExecute).unwrap();
    memory.map(DATA, PAGE, Protection::ReadWrite).unwrap();
    memory
}

#[derive(Debug, PartialEq)]
struct Outcome {
    exits: Vec<Result<ExitReason, String>>,
    cpu: CpuState,
    fault: Option<bifrost_runtime::core::GuestFault>,
    data: Vec<u8>,
    trace: Vec<TraceEvent>,
}

fn check_error(error: &ExecutionError) {
    assert!(
        !matches!(error, ExecutionError::Verify(_)),
        "lifted IR failed verification: {error}"
    );
}

fn finish(
    exits: Vec<Result<ExitReason, ExecutionError>>,
    thread: GuestThread,
    memory: &AddressSpace,
    trace: Trace,
) -> Outcome {
    let mut data = vec![0; PAGE as usize];
    memory.read(DATA, &mut data).unwrap();
    Outcome {
        exits: exits
            .into_iter()
            .map(|exit| {
                exit.map_err(|error| {
                    check_error(&error);
                    error.to_string()
                })
            })
            .collect(),
        cpu: thread.cpu,
        fault: thread.pending_fault,
        data,
        trace: trace.0,
    }
}

/// Runs `thread` over `code` once per budget with the interpreter and, where available,
/// the JIT, and requires identical outcomes.
fn compare_backends(isa: GuestIsa, code: &[u8], thread: &GuestThread, budgets: &[u64]) {
    let target = GuestTarget::new(isa, GuestOs::None, AbiId::Bare, Default::default()).unwrap();
    let run =
        |engine: &mut dyn FnMut(&mut GuestThread, u64) -> Result<ExitReason, ExecutionError>| {
            let mut thread = thread.clone();
            let mut exits = Vec::new();
            for &budget in budgets {
                let exit = engine(&mut thread, budget);
                let stop = !matches!(exit, Ok(ExitReason::BudgetExhausted));
                exits.push(exit);
                if stop {
                    break;
                }
            }
            (exits, thread)
        };

    let mut memory_a = memory(code);
    let mut trace_a = Trace::default();
    let (exits, after) = {
        let mut engine = RawInterpreter::new(&target, &mut memory_a, &mut trace_a).unwrap();
        run(&mut |thread, budget| {
            engine.run(
                thread,
                ExecutionBudget {
                    instructions: budget,
                },
            )
        })
    };
    let interpreted = finish(exits, after, &memory_a, trace_a);

    #[cfg(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut memory_b = memory(code);
        let mut trace_b = Trace::default();
        let (exits, after) = {
            let mut engine =
                RawJit::new(&target, &mut memory_b, &mut trace_b, SystemJitMemory).unwrap();
            run(&mut |thread, budget| {
                engine.run(
                    thread,
                    ExecutionBudget {
                        instructions: budget,
                    },
                )
            })
        };
        // A backend may decline an IR form the other supports. That is a capability gap,
        // so only fully comparable runs are checked.
        if exits
            .iter()
            .any(|exit| matches!(exit, Err(ExecutionError::Compile(_))))
        {
            return;
        }
        let compiled = finish(exits, after, &memory_b, trace_b);
        assert_eq!(interpreted, compiled, "interpreter and JIT disagree");
    }
}

fn budgets(input: &mut Bytes<'_>) -> [u64; 3] {
    [
        u64::from(input.byte() % 40) + 1,
        u64::from(input.byte() % 40) + 1,
        256,
    ]
}

/// Raw or template-built A64 code with derived register state.
pub fn arm64_backends(data: &[u8]) {
    let mut input = Bytes(data);
    let structured = input.byte() % 4 != 0;
    let mut state = Arm64State {
        pc: CODE,
        sp: Addr(DATA.0 + PAGE / 2),
        ..Default::default()
    };
    for (index, register) in state.x.iter_mut().enumerate() {
        *register = if index < 8 && input.byte() % 4 != 0 {
            DATA.0 + u64::from(input.byte()) * 8
        } else {
            input.register()
        };
    }
    for vector in &mut state.v[..4] {
        *vector = u128::from(input.word());
    }
    state.nzcv = u32::from(input.byte() & 0xf0) << 24;
    let budgets = budgets(&mut input);
    let mut code = Vec::new();
    while code.len() < MAX_CODE && !input.0.is_empty() {
        let word = if structured {
            let (template, mask) =
                ARM64_TEMPLATES[usize::from(input.byte()) % ARM64_TEMPLATES.len()];
            // Registers 0 to 7 mostly hold data-page pointers.
            let fields = u32::from(input.byte());
            let registers = (fields & 7) | ((fields >> 3) & 7) << 5;
            (template & !mask) | (registers & mask)
        } else {
            u32::from_le_bytes(std::array::from_fn(|_| input.byte()))
        };
        code.extend_from_slice(&word.to_le_bytes());
    }
    let thread = GuestThread {
        id: GuestThreadId(1),
        cpu: CpuState::AArch64(Box::new(state)),
        pending_fault: None,
    };
    compare_backends(GuestIsa::AArch64, &code, &thread, &budgets);
}

/// Raw or template-built x86-64 code with derived register state.
pub fn x86_backends(data: &[u8]) {
    let mut input = Bytes(data);
    let structured = input.byte() % 4 != 0;
    let mut cpu = CpuState::X86_64(Box::default());
    cpu.set_pc(CODE);
    if let CpuState::X86_64(state) = &mut cpu {
        for register in &mut state.gpr {
            *register = input.register();
        }
        state.gpr[4] = DATA.0 + PAGE / 2;
        state.rflags = u64::from(input.byte()) & 0x8d5;
    }
    let budgets = budgets(&mut input);
    let mut code = Vec::new();
    while code.len() < MAX_CODE && !input.0.is_empty() {
        if structured {
            let template = X86_TEMPLATES[usize::from(input.byte()) % X86_TEMPLATES.len()];
            code.extend_from_slice(template);
        } else {
            code.push(input.byte());
        }
    }
    code.truncate(PAGE as usize);
    let thread = GuestThread {
        id: GuestThreadId(1),
        cpu,
        pending_fault: None,
    };
    compare_backends(GuestIsa::X86_64, &code, &thread, &budgets);
}

/// Inspects arbitrary bytes as ELF, PE and Mach-O images. Rejection is fine; panics are not.
pub fn images(data: &[u8]) {
    let _ = bifrost_runtime::process::inspect(data);
    if bifrost_runtime::macho::is_universal(data) {
        let _ = bifrost_runtime::macho::inspect_universal(data);
    }
}
