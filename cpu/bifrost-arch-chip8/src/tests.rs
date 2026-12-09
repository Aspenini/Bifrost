//! Self-authored CHIP-8 programs run on every available backend.

use super::*;
use bifrost_runtime::{
    core::{CpuState, GuestThread, GuestThreadId},
    memory::{AddressSpace, GuestMemory, Protection},
    raw::{ExecutionBudget, Executor, ExitReason, RawInterpreter},
};

/// `F00A` stops test programs: the harness treats a key wait as the end.
const HALT: [u8; 2] = [0xf0, 0x0a];

fn memory(program: &[u8]) -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 2).unwrap();
    memory
        .map(GuestAddress(0), 0x1000, Protection::ReadWrite)
        .unwrap();
    memory
        .map(GuestAddress(STACK_BASE), 0x1000, Protection::ReadWrite)
        .unwrap();
    memory.write(GuestAddress(PROGRAM_START), program).unwrap();
    memory
        .protect(GuestAddress(0), 0x1000, Protection::ReadWriteExecute)
        .unwrap();
    memory
}

fn thread(chip8: &Chip8) -> GuestThread {
    GuestThread {
        id: GuestThreadId(1),
        cpu: CpuState::Custom(Box::new(chip8.new_state())),
        pending_fault: None,
    }
}

fn state(thread: &GuestThread) -> &CustomState {
    let CpuState::Custom(state) = &thread.cpu else {
        unreachable!()
    };
    state
}

fn state_mut(thread: &mut GuestThread) -> &mut CustomState {
    let CpuState::Custom(state) = &mut thread.cpu else {
        unreachable!()
    };
    state
}

/// The outcome of a test run: the exit, registers, PC and RAM.
#[derive(Debug, PartialEq)]
struct Outcome {
    exit: ExitReason,
    registers: Vec<u128>,
    pc: GuestAddress,
    ram: Vec<u8>,
}

/// Runs until the first exit that the harness does not handle. Draw, key and random
/// services get fixed answers, so both backends see identical inputs.
fn drive(
    executor: &mut dyn Executor<Error = bifrost_runtime::raw::ExecutionError>,
    thread: &mut GuestThread,
) -> ExitReason {
    loop {
        let exit = executor
            .run(
                thread,
                ExecutionBudget {
                    instructions: 10_000,
                },
            )
            .unwrap();
        let ExitReason::Service { pc, code, data } = exit else {
            return exit;
        };
        let state = state_mut(thread);
        match Service::decode(code, data).expect("a CHIP-8 service") {
            Service::WaitKey { .. } => return exit,
            Service::Random { x, mask } => {
                state.set(u16::from(x), u128::from(0x5a & mask));
            }
            Service::Draw { .. } => {
                state.set(0xf, 1);
            }
            // Every key reads as pressed in this harness.
            Service::SkipIfKey { pressed: true, .. } => {
                state.pc = Service::resume_pc(Service::resume_pc(pc));
                continue;
            }
            _ => {}
        }
        state.pc = Service::resume_pc(pc);
    }
}

fn outcome(thread: &GuestThread, exit: ExitReason, memory: &AddressSpace) -> Outcome {
    let mut ram = vec![0; 0x1000];
    memory.read(GuestAddress(0), &mut ram).unwrap();
    Outcome {
        exit,
        registers: state(thread).registers().to_vec(),
        pc: state(thread).pc,
        ram,
    }
}

/// Runs `program` on the interpreter and, where available, the JIT, checks that both agree,
/// and returns the interpreter's outcome.
fn run(chip8: &Chip8, program: &[u8]) -> Outcome {
    let mut trace = ();
    let mut ram = memory(program);
    let mut guest = thread(chip8);
    let interpreted = {
        let mut interpreter = RawInterpreter::with_frontend(chip8, &mut ram, &mut trace);
        drive(&mut interpreter, &mut guest)
    };
    let interpreted = outcome(&guest, interpreted, &ram);
    #[cfg(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut ram = memory(program);
        let mut guest = thread(chip8);
        let compiled = {
            let mut jit =
                RawJit::with_frontend(chip8, &mut ram, &mut trace, SystemJitMemory).unwrap();
            drive(&mut jit, &mut guest)
        };
        assert_eq!(
            outcome(&guest, compiled, &ram),
            interpreted,
            "JIT and interpreter differ"
        );
    }
    interpreted
}

fn program(words: &[u16]) -> Vec<u8> {
    let mut bytes: Vec<u8> = words.iter().flat_map(|word| word.to_be_bytes()).collect();
    bytes.extend_from_slice(&HALT);
    bytes
}

fn schip() -> Chip8 {
    let cpu = descriptor()
        .resolve(&CpuConfig::new("chip8").revision("schip-1.1"))
        .unwrap();
    Chip8::new(&cpu).unwrap()
}

#[test]
fn arithmetic_sets_flags_after_results() {
    let out = run(
        &Chip8::cosmac_vip(),
        &program(&[
            0x6005, // V0 = 5
            0x61ff, // V1 = 0xff
            0x8014, // V0 += V1 -> 4, VF = 1
            0x6203, // V2 = 3
            0x8025, // V0 -= V2 -> 1, VF = 1 (no borrow)
            0x6310, // V3 = 0x10
            0x8307, // V3 = V0 - V3 -> 0xf1, VF = 0 (borrow)
            0x6481, // V4 = 0x81
            0x8546, // V5 = V4 >> 1 (VIP shifts VY) -> 0x40
            0x86f4, // V6 += VF (1 from the shift) -> 1
            0x8f4e, // VF = V4 << 1 -> flag 1 overwrites the result
            0x7aff, // VA += 0xff without a flag -> 0xff
        ]),
    );
    let r = &out.registers;
    assert_eq!(&r[..7], &[1, 0xff, 3, 0xf1, 0x81, 0x40, 1]);
    assert_eq!(r[0xa], 0xff);
    assert_eq!(r[0xf], 1);
    assert_eq!(out.pc, GuestAddress(PROGRAM_START + 24));
}

#[test]
fn quirks_follow_the_revision() {
    let words = [
        0x6181, // V1 = 0x81
        0x6203, // V2 = 3
        0x8126, // SHR V1, V2
        0x6f07, // VF = 7
        0x8121, // V1 |= V2
        0xa300, // I = 0x300
        0xf155, // store V0..V1
    ];
    let vip = run(&Chip8::cosmac_vip(), &program(&words));
    // VIP: V1 = V2 >> 1 = 1, then 1 | 3 = 3 with VF reset, and I advances by X + 1.
    assert_eq!((vip.registers[1], vip.registers[0xf]), (3, 0));
    assert_eq!(vip.registers[I as usize], 0x302);
    let sc = run(&schip(), &program(&words));
    // SCHIP: V1 = V1 >> 1 = 0x40, then 0x43 with VF kept, and I unchanged.
    assert_eq!((sc.registers[1], sc.registers[0xf]), (0x43, 7));
    assert_eq!(sc.registers[I as usize], 0x300);
    assert_eq!(&sc.ram[0x300..0x302], &[0, 0x43]);
}

#[test]
fn calls_return_through_the_stack_and_skips_select_targets() {
    let out = run(
        &Chip8::cosmac_vip(),
        &program(&[
            0x2210, // 0x200: CALL 0x210
            0x3007, // 0x202: skip if V0 == 7 (it is)
            0x6199, // 0x204: skipped
            0x4007, // 0x206: skip if V0 != 7 (it is not)
            0x6201, // 0x208: V2 = 1
            0x5010, // 0x20a: skip if V0 == V1 (0 != 7)
            0x6302, // 0x20c: V3 = 2
            0x120e, // 0x20e: JP 0x20e, an endless loop
            0x6007, // 0x210: V0 = 7
            0x00ee, // 0x212: RET
        ]),
    );
    // The jump at 0x20e loops forever, so the budget ends the run with the PC there.
    assert_eq!(out.exit, ExitReason::BudgetExhausted);
    assert_eq!(out.pc, GuestAddress(0x20e));
    let r = &out.registers;
    assert_eq!((r[0], r[1], r[2], r[3]), (7, 0, 1, 2));
    assert_eq!(r[SP as usize], 0);
}

#[test]
fn bcd_fonts_loads_and_computed_jumps() {
    let out = run(
        &Chip8::cosmac_vip(),
        &program(&[
            0x60fe, // V0 = 254
            0xa400, // I = 0x400
            0xf033, // BCD -> 2, 5, 4
            0xf265, // load V0..V2, I -> 0x403
            0x6a0b, // VA = 0xb
            0xfa29, // I = font digit B
            0x6004, // V0 = 4
            0xb21a, // JP V0 + 0x21a -> 0x21e
            0x6599, // 0x210: skipped
            0x6599, 0x6599, 0x6599, 0x6599, 0x6599, // 0x21a
            0x6599, // 0x21c
            0x6577, // 0x21e: V5 = 0x77
        ]),
    );
    assert_eq!(&out.ram[0x400..0x403], &[2, 5, 4]);
    let r = &out.registers;
    assert_eq!((r[0], r[1], r[2]), (4, 5, 4));
    assert_eq!(r[I as usize], u128::from(FONT_BASE + 0xb * 5));
    assert_eq!(r[5], 0x77);
}

#[test]
fn timers_index_and_services() {
    let out = run(
        &Chip8::cosmac_vip(),
        &program(&[
            0x6033, // V0 = 0x33
            0xf015, // DT = V0
            0xf018, // ST = V0
            0xf107, // V1 = DT
            0xa0ff, // I = 0xff
            0xf01e, // I += V0
            0xc30f, // V3 = random & 0x0f (harness: 0x5a & 0x0f = 0x0a)
            0xd125, // draw (harness sets VF = 1)
            0xe49e, // skip if key V4 pressed (harness: pressed)
            0x6799, // skipped
            0xe5a1, // skip if not pressed: falls through
            0x6801, // V8 = 1
        ]),
    );
    let r = &out.registers;
    assert_eq!((r[DT as usize], r[ST as usize], r[1]), (0x33, 0x33, 0x33));
    assert_eq!(r[I as usize], 0x132);
    assert_eq!((r[3], r[0xf], r[7], r[8]), (0x0a, 1, 0, 1));
    assert!(matches!(out.exit, ExitReason::Service { .. }));
}

#[test]
fn stores_into_the_next_instruction_take_effect() {
    // FX55 rewrites the instruction at 0x208 from `6100` to `6142` before it runs.
    let out = run(
        &Chip8::cosmac_vip(),
        &program(&[
            0x6142, // V1 = 0x42
            0x6061, // V0 = 0x61
            0xa208, // I = 0x208
            0xf155, // store V0, V1 at 0x208
            0x6100, // becomes 6142
            0x6200, // V2 = 0
        ]),
    );
    assert_eq!(&out.ram[0x208..0x20a], &[0x61, 0x42]);
    assert_eq!(out.registers[1], 0x42);
    // The rewritten program keeps its new behaviour when it runs again.
    let again = run(&Chip8::cosmac_vip(), &out.ram[0x200..0x20e]);
    assert_eq!(again.registers[1], 0x42);
}

#[test]
fn undefined_and_unsupported_opcodes_fault() {
    for opcode in [0x0123u16, 0x5121, 0x800f, 0xe1ff, 0xf1ff, 0x00ff, 0xf130] {
        let out = run(&Chip8::cosmac_vip(), &opcode.to_be_bytes());
        let ExitReason::Fault(fault) = out.exit else {
            panic!("{opcode:04x} should fault, got {:?}", out.exit);
        };
        assert_eq!(fault.class, FaultClass::IllegalInstruction, "{opcode:04x}");
        assert_eq!(fault.pc, GuestAddress(PROGRAM_START));
    }
    // SUPER-CHIP decodes its own instructions as services.
    let chip = schip();
    for (opcode, service) in [
        (0x00ffu16, Service::HighResolution),
        (0x00c3, Service::ScrollDown { n: 3 }),
        (0x00fd, Service::Exit),
        (0xf375, Service::SaveFlags { x: 3 }),
    ] {
        let mut ram = memory(&opcode.to_be_bytes());
        let mut trace = ();
        let mut guest = thread(&chip);
        let mut interpreter = RawInterpreter::with_frontend(&chip, &mut ram, &mut trace);
        let exit = interpreter
            .run(&mut guest, ExecutionBudget { instructions: 1 })
            .unwrap();
        let ExitReason::Service { code, data, .. } = exit else {
            panic!("{opcode:04x}: {exit:?}");
        };
        assert_eq!(Service::decode(code, data), Some(service));
    }
    let big = run(&chip, &program(&[0x6a0b, 0xfa30]));
    assert_eq!(
        big.registers[I as usize],
        u128::from(BIG_FONT_BASE + 0xb * 10)
    );
}

#[test]
fn configurations_are_checked_and_fingerprinted() {
    let family = descriptor();
    assert!(matches!(
        family.resolve(&CpuConfig::new("chip8").enable("schip")),
        Err(bifrost_arch::ConfigError::ExtensionUnavailable { .. })
    ));
    let other = bifrost_arch::ArchitectureDescriptor::builder("other")
        .revision(Revision::new("a", &[]))
        .endianness(&[Endianness::Little])
        .address_bits(&[16])
        .build()
        .unwrap()
        .resolve(&CpuConfig::new("other"))
        .unwrap();
    assert_eq!(Chip8::new(&other).unwrap_err(), WrongArchitecture("other"));
    let vip = Chip8::cosmac_vip();
    assert!(!vip.schip());
    assert!(vip.quirks().display_wait);
    assert_ne!(vip.fingerprint(), schip().fingerprint());
    let custom = family
        .resolve(&CpuConfig::new("chip8").set("memory-increment", "x"))
        .unwrap();
    assert_eq!(
        Chip8::new(&custom).unwrap().quirks().memory_increment,
        MemoryIncrement::X
    );
}

#[test]
fn every_service_round_trips() {
    for service in [
        Service::Clear,
        Service::Draw { x: 1, y: 2, n: 15 },
        Service::SkipIfKey {
            x: 9,
            pressed: false,
        },
        Service::WaitKey { x: 3 },
        Service::Random { x: 4, mask: 0xf0 },
        Service::ScrollDown { n: 7 },
        Service::ScrollRight,
        Service::ScrollLeft,
        Service::Exit,
        Service::LowResolution,
        Service::HighResolution,
        Service::SaveFlags { x: 7 },
        Service::LoadFlags { x: 2 },
    ] {
        let (code, data) = service.encode();
        assert_eq!(Service::decode(code, data), Some(service));
    }
    assert_eq!(Service::decode(99, 0), None);
}

#[test]
fn disassembly_names_every_instruction_class() {
    for (opcode, text) in [
        (0x00e0, "CLS"),
        (0x00ee, "RET"),
        (0x1234, "JP 0x234"),
        (0x2abc, "CALL 0xABC"),
        (0x3a12, "SE VA, 0x12"),
        (0x8124, "ADD V1, V2"),
        (0x812e, "SHL V1, V2"),
        (0xb123, "JP V0, 0x123"),
        (0xd12f, "DRW V1, V2, 15"),
        (0xe19e, "SKP V1"),
        (0xf133, "LD B, V1"),
        (0xf165, "LD V1, [I]"),
        (0x00c4, "SCD 4"),
        (0x5121, "DW 0x5121"),
    ] {
        assert_eq!(disassemble(opcode), text);
    }
}
