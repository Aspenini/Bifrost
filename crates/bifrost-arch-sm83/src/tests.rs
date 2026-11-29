//! The SM83 frontend checked against an independent reference model, documented cycle
//! costs and hand-written programs, on the interpreter and the JIT.

use super::*;
use bifrost_runtime::{
    core::{CpuState, GuestThread, GuestThreadId},
    memory::{AddressSpace, Protection},
    raw::{ExecutionBudget, Executor, ExitReason, RawInterpreter},
};

const ORIGIN: u16 = 0x0100;

/// Registers in layout order.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
struct Regs {
    a: u8,
    f: u8,
    b: u8,
    c: u8,
    d: u8,
    e: u8,
    h: u8,
    l: u8,
    sp: u16,
}

impl Regs {
    fn get8(&self, code: u8) -> u8 {
        [self.b, self.c, self.d, self.e, self.h, self.l, 0, self.a][usize::from(code & 7)]
    }

    fn set8(&mut self, code: u8, value: u8) {
        match code & 7 {
            0 => self.b = value,
            1 => self.c = value,
            2 => self.d = value,
            3 => self.e = value,
            4 => self.h = value,
            5 => self.l = value,
            7 => self.a = value,
            _ => unreachable!("(HL) is memory"),
        }
    }

    fn hl(&self) -> u16 {
        u16::from_be_bytes([self.h, self.l])
    }
}

/// A small deterministic generator for test inputs.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }

    fn byte(&mut self) -> u8 {
        self.next() as u8
    }

    fn regs(&mut self) -> Regs {
        Regs {
            a: self.byte(),
            f: self.byte() & 0xf0,
            b: self.byte(),
            c: self.byte(),
            d: self.byte(),
            e: self.byte(),
            // HL points into work RAM so memory operands stay away from the code.
            h: 0xc0 | (self.byte() & 0x1f),
            l: self.byte(),
            sp: 0xd000 | u16::from(self.byte()) << 2,
        }
    }
}

fn memory(program: &[u8]) -> AddressSpace {
    let mut memory = AddressSpace::new(0x1000, 32).unwrap();
    memory
        .map(GuestAddress(0), 0x1_0000, Protection::ReadWrite)
        .unwrap();
    memory
        .map(GuestAddress(SCRATCH), 0x1000, Protection::ReadWrite)
        .unwrap();
    memory
        .write(GuestAddress(u64::from(ORIGIN)), program)
        .unwrap();
    memory
        .protect(GuestAddress(0), 0x1_0000, Protection::ReadWriteExecute)
        .unwrap();
    memory
}

fn thread(regs: Regs) -> GuestThread {
    let mut state = Sm83::dmg().new_state(ORIGIN);
    for (index, value) in [
        regs.a, regs.f, regs.b, regs.c, regs.d, regs.e, regs.h, regs.l,
    ]
    .into_iter()
    .enumerate()
    {
        state.set(index as u16, u128::from(value));
    }
    state.set(SP, u128::from(regs.sp));
    GuestThread {
        id: GuestThreadId(1),
        cpu: CpuState::Custom(Box::new(state)),
        pending_fault: None,
    }
}

fn state(thread: &GuestThread) -> &CustomState {
    let CpuState::Custom(state) = &thread.cpu else {
        unreachable!()
    };
    state
}

fn read_regs(thread: &GuestThread) -> Regs {
    let state = state(thread);
    let byte = |index| state.get(index).unwrap() as u8;
    Regs {
        a: byte(A),
        f: byte(F),
        b: byte(B),
        c: byte(C),
        d: byte(D),
        e: byte(E),
        h: byte(H),
        l: byte(L),
        sp: state.get(SP).unwrap() as u16,
    }
}

/// Everything a run can change.
#[derive(Debug, PartialEq)]
struct Outcome {
    exit: ExitReason,
    regs: Regs,
    pc: u64,
    cycles: u64,
    ime: u128,
    ram: Vec<u8>,
}

/// Runs `instructions` instructions of `program` from `regs` on each available backend,
/// requires identical outcomes, and returns it.
fn run(program: &[u8], regs: Regs, memory_setup: &[(u16, u8)], instructions: u64) -> Outcome {
    let frontend = Sm83::dmg();
    let budget = ExecutionBudget { instructions };
    let prepare = || {
        let mut ram = memory(program);
        for &(address, value) in memory_setup {
            ram.write(GuestAddress(u64::from(address)), &[value])
                .unwrap();
        }
        ram
    };
    let observe = |exit, guest: &GuestThread, ram: &AddressSpace| {
        let mut bytes = vec![0; 0x1_0000];
        ram.read(GuestAddress(0), &mut bytes).unwrap();
        let mut scratch = vec![0; 4];
        ram.read(GuestAddress(SCRATCH), &mut scratch).unwrap();
        bytes.extend(scratch);
        Outcome {
            exit,
            regs: read_regs(guest),
            pc: state(guest).pc.0,
            cycles: state(guest).cycles().unwrap(),
            ime: state(guest).get(IME).unwrap(),
            ram: bytes,
        }
    };
    let mut trace = ();
    let mut ram = prepare();
    let mut guest = thread(regs);
    let exit = {
        let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut ram, &mut trace);
        interpreter.run(&mut guest, budget).unwrap()
    };
    let interpreted = observe(exit, &guest, &ram);
    #[cfg(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut ram = prepare();
        let mut guest = thread(regs);
        let exit = {
            let mut jit =
                RawJit::with_frontend(&frontend, &mut ram, &mut trace, SystemJitMemory).unwrap();
            jit.run(&mut guest, budget).unwrap()
        };
        let compiled = observe(exit, &guest, &ram);
        if compiled != interpreted {
            let differing: Vec<_> = (0..interpreted.ram.len())
                .filter(|&i| interpreted.ram[i] != compiled.ram[i])
                .take(8)
                .collect();
            panic!(
                "JIT and interpreter differ on {program:02x?}:\n{:?} {:?} {} {}\n{:?} {:?} {} {}\nRAM {differing:x?}",
                interpreted.exit,
                interpreted.regs,
                interpreted.pc,
                interpreted.cycles,
                compiled.exit,
                compiled.regs,
                compiled.pc,
                compiled.cycles
            );
        }
    }
    interpreted
}

// ---- Reference model -------------------------------------------------------------------

fn flags(z: bool, n: bool, h: bool, c: bool) -> u8 {
    u8::from(z) << 7 | u8::from(n) << 6 | u8::from(h) << 5 | u8::from(c) << 4
}

/// `ADD`..`CP` on `A` and `v`: the new `A` and `F`.
fn reference_alu(op: u8, a: u8, v: u8, f: u8) -> (u8, u8) {
    let carry = i16::from(f & FLAG_C != 0);
    match op {
        0 | 1 => {
            let cin = if op == 1 { carry as u16 } else { 0 };
            let sum = u16::from(a) + u16::from(v) + cin;
            let half = u16::from(a & 0xf) + u16::from(v & 0xf) + cin > 0xf;
            (sum as u8, flags(sum as u8 == 0, false, half, sum > 0xff))
        }
        2 | 3 | 7 => {
            let cin = if op == 3 { carry } else { 0 };
            let difference = i16::from(a) - i16::from(v) - cin;
            let half = i16::from(a & 0xf) - i16::from(v & 0xf) - cin < 0;
            let result = if op == 7 { a } else { difference as u8 };
            (
                result,
                flags(difference as u8 == 0, true, half, difference < 0),
            )
        }
        4 => (a & v, flags(a & v == 0, false, true, false)),
        5 => (a ^ v, flags(a ^ v == 0, false, false, false)),
        _ => (a | v, flags(a | v == 0, false, false, false)),
    }
}

/// The `CB` rotate and shift group: the result and `F`.
fn reference_shift(op: u8, v: u8, f: u8) -> (u8, u8) {
    let carry_in = f & FLAG_C != 0;
    let (result, carry) = match op {
        0 => (v.rotate_left(1), v & 0x80 != 0),
        1 => (v.rotate_right(1), v & 1 != 0),
        2 => (v << 1 | u8::from(carry_in), v & 0x80 != 0),
        3 => (v >> 1 | u8::from(carry_in) << 7, v & 1 != 0),
        4 => (v << 1, v & 0x80 != 0),
        5 => (((v as i8) >> 1) as u8, v & 1 != 0),
        6 => ((v & 0x0f) << 4 | (v & 0xf0) >> 4, false),
        _ => (v >> 1, v & 1 != 0),
    };
    (result, flags(result == 0, false, false, carry))
}

fn reference_daa(a: u8, f: u8) -> (u8, u8) {
    let (n, h, c) = (f & FLAG_N != 0, f & FLAG_H != 0, f & FLAG_C != 0);
    let mut correction = 0u8;
    let mut carry = c;
    if h || (!n && a & 0x0f > 9) {
        correction |= 0x06;
    }
    if c || (!n && a > 0x99) {
        correction |= 0x60;
        carry = true;
    }
    let result = if n {
        a.wrapping_sub(correction)
    } else {
        a.wrapping_add(correction)
    };
    (result, flags(result == 0, n, false, carry))
}

// ---- Tests -----------------------------------------------------------------------------

#[test]
fn arithmetic_and_logic_match_the_reference() {
    let mut rng = Rng(0x5eed_0001);
    for opcode in (0x80u8..=0xbf).chain([0xc6, 0xce, 0xd6, 0xde, 0xe6, 0xee, 0xf6, 0xfe]) {
        for _ in 0..24 {
            let before = rng.regs();
            let operand = rng.byte();
            let memory_value = rng.byte();
            let out = run(
                &[opcode, operand],
                before,
                &[(before.hl(), memory_value)],
                1,
            );
            let value = match opcode {
                0xc0.. => operand,
                _ if opcode & 7 == 6 => memory_value,
                _ => before.get8(opcode & 7),
            };
            let (a, f) = reference_alu((opcode >> 3) & 7, before.a, value, before.f);
            let mut expected = before;
            expected.a = a;
            expected.f = f;
            assert_eq!(
                out.regs,
                expected,
                "{}",
                disassemble(ORIGIN, &[opcode, operand])
            );
        }
    }
}

#[test]
fn every_cb_instruction_matches_the_reference() {
    let mut rng = Rng(0x5eed_0002);
    for second in 0..=255u8 {
        for _ in 0..8 {
            let before = rng.regs();
            let memory_value = rng.byte();
            let out = run(&[0xcb, second], before, &[(before.hl(), memory_value)], 1);
            let target = second & 7;
            let value = if target == 6 {
                memory_value
            } else {
                before.get8(target)
            };
            let bit = 1u8 << ((second >> 3) & 7);
            let mut expected = before;
            let result = match second >> 6 {
                0 => {
                    let (result, f) = reference_shift((second >> 3) & 7, value, before.f);
                    expected.f = f;
                    Some(result)
                }
                1 => {
                    expected.f = flags(value & bit == 0, false, true, before.f & FLAG_C != 0);
                    None
                }
                2 => Some(value & !bit),
                _ => Some(value | bit),
            };
            if let Some(result) = result {
                if target == 6 {
                    assert_eq!(out.ram[usize::from(before.hl())], result);
                } else {
                    expected.set8(target, result);
                }
            }
            assert_eq!(
                out.regs,
                expected,
                "{}",
                disassemble(ORIGIN, &[0xcb, second])
            );
        }
    }
}

#[test]
fn daa_matches_the_reference_for_every_input() {
    for a in 0..=255u8 {
        for f in [0x00, 0x10, 0x20, 0x30, 0x40, 0x50, 0x60, 0x70, 0x80] {
            let before = Regs {
                a,
                f,
                ..Regs::default()
            };
            let out = run(&[0x27], before, &[], 1);
            assert_eq!(
                (out.regs.a, out.regs.f),
                reference_daa(a, f),
                "A={a:02x} F={f:02x}"
            );
        }
    }
}

#[test]
fn increments_rotates_and_sixteen_bit_arithmetic_match_the_reference() {
    let mut rng = Rng(0x5eed_0003);
    for _ in 0..64 {
        let before = rng.regs();
        // INC and DEC keep the carry flag.
        for (code, increment) in (0..8u8).flat_map(|code| [(code, true), (code, false)]) {
            if code == 6 {
                continue;
            }
            let opcode = code << 3 | if increment { 4 } else { 5 };
            let out = run(&[opcode], before, &[], 1);
            let value = before.get8(code);
            let (result, half) = if increment {
                (value.wrapping_add(1), value & 0xf == 0xf)
            } else {
                (value.wrapping_sub(1), value & 0xf == 0)
            };
            let mut expected = before;
            expected.set8(code, result);
            expected.f = flags(result == 0, !increment, half, before.f & FLAG_C != 0);
            assert_eq!(out.regs, expected, "{}", disassemble(ORIGIN, &[opcode]));
        }
        // RLCA, RRCA, RLA and RRA clear Z.
        for (op, opcode) in [(0, 0x07), (1, 0x0f), (2, 0x17), (3, 0x1f)] {
            let out = run(&[opcode], before, &[], 1);
            let (result, f) = reference_shift(op, before.a, before.f);
            assert_eq!((out.regs.a, out.regs.f), (result, f & !FLAG_Z));
        }
        // ADD HL, rr keeps Z.
        for (pair, opcode) in [(0, 0x09), (1, 0x19), (2, 0x29), (3, 0x39)] {
            let out = run(&[opcode], before, &[], 1);
            let hl = before.hl();
            let value = [
                u16::from_be_bytes([before.b, before.c]),
                u16::from_be_bytes([before.d, before.e]),
                hl,
                before.sp,
            ][pair];
            let sum = u32::from(hl) + u32::from(value);
            let half = (hl & 0xfff) + (value & 0xfff) > 0xfff;
            assert_eq!(
                (u16::from_be_bytes([out.regs.h, out.regs.l]), out.regs.f),
                (
                    sum as u16,
                    before.f & FLAG_Z | flags(false, false, half, sum > 0xffff)
                )
            );
        }
        // ADD SP, e8 and LD HL, SP + e8 take their flags from the low byte.
        let offset = rng.byte();
        let sum = before.sp.wrapping_add(offset as i8 as u16);
        let f = flags(
            false,
            false,
            (before.sp & 0xf) + u16::from(offset & 0xf) > 0xf,
            (before.sp & 0xff) + u16::from(offset) > 0xff,
        );
        let out = run(&[0xe8, offset], before, &[], 1);
        assert_eq!((out.regs.sp, out.regs.f), (sum, f));
        let out = run(&[0xf8, offset], before, &[], 1);
        assert_eq!(
            (u16::from_be_bytes([out.regs.h, out.regs.l]), out.regs.f),
            (sum, f)
        );
        // CPL, SCF and CCF.
        let z = before.f & FLAG_Z;
        let out = run(&[0x2f], before, &[], 1);
        assert_eq!(
            (out.regs.a, out.regs.f),
            (!before.a, before.f | FLAG_N | FLAG_H)
        );
        assert_eq!(run(&[0x37], before, &[], 1).regs.f, z | FLAG_C);
        assert_eq!(
            run(&[0x3f], before, &[], 1).regs.f,
            z | (before.f & FLAG_C ^ FLAG_C)
        );
    }
}

/// Documented T-cycle costs, with the not-taken cost for conditional instructions.
fn documented_cost(opcode: u8) -> Option<u64> {
    let z = opcode & 7;
    Some(match opcode {
        0x10 | 0x76 | 0xcb | 0xd9 | 0xfb => return None,
        0xd3 | 0xdb | 0xdd | 0xe3 | 0xe4 | 0xeb | 0xec | 0xed | 0xf4 | 0xfc | 0xfd => {
            return None;
        }
        0x08 => 20,
        0x01 | 0x11 | 0x21 | 0x31 => 12,
        0x34..=0x36 => 12,
        0x18 => 12,
        0x20 | 0x28 | 0x30 | 0x38 => 8,
        0x00..=0x3f if matches!(z, 1 | 2 | 3 | 6) || opcode & 0x0f == 0x09 => 8,
        0x00..=0x3f => 4,
        0x40..=0xbf if z == 6 || (0x70..=0x77).contains(&opcode) => 8,
        0x40..=0xbf => 4,
        0xc0 | 0xc8 | 0xd0 | 0xd8 => 8,
        0xc1 | 0xd1 | 0xe1 | 0xf1 => 12,
        0xc2 | 0xca | 0xd2 | 0xda => 12,
        0xc3 => 16,
        0xc4 | 0xcc | 0xd4 | 0xdc => 12,
        0xc5 | 0xd5 | 0xe5 | 0xf5 => 16,
        0xc9 => 16,
        0xcd => 24,
        0xe0 | 0xf0 => 12,
        0xe2 | 0xf2 => 8,
        0xe8 => 16,
        0xe9 => 4,
        0xea | 0xfa => 16,
        0xf3 => 4,
        0xf8 => 12,
        0xf9 => 8,
        _ if z == 6 => 8,
        _ => 16,
    })
}

#[test]
fn every_instruction_charges_its_documented_cost() {
    // Z and C are set, so NZ and NC are not taken and Z and C are.
    let set = Regs {
        f: FLAG_Z | FLAG_C,
        h: 0xc0,
        sp: 0xd000,
        ..Regs::default()
    };
    for opcode in 0..=255u8 {
        let Some(expected) = documented_cost(opcode) else {
            continue;
        };
        let program = [opcode, 0x00, 0xc1];
        let flags_clear = Regs { f: 0, ..set };
        let conditional = matches!(opcode & 0xe7, 0x20 | 0xc0 | 0xc2 | 0xc4);
        // NZ and NC are false when the flags are set; Z and C are false when they are clear.
        let not_taken = if opcode & 0x08 == 0 { set } else { flags_clear };
        let out = run(&program, not_taken, &[], 1);
        assert_eq!(out.cycles, expected, "{}", disassemble(ORIGIN, &program));
        if conditional {
            let taken = if opcode & 0x08 == 0 { flags_clear } else { set };
            let extra = match opcode & 0xc7 {
                0x00 => 4,
                0xc0 => 12,
                0xc2 => 4,
                _ => 12,
            };
            let out = run(&program, taken, &[], 1);
            assert_eq!(
                out.cycles,
                expected + extra,
                "taken {}",
                disassemble(ORIGIN, &program)
            );
        }
    }
    for second in 0..=255u8 {
        let memory = second & 7 == 6;
        let expected = match (memory, second >> 6) {
            (false, _) => 8,
            (true, 1) => 12,
            (true, _) => 16,
        };
        assert_eq!(run(&[0xcb, second], set, &[], 1).cycles, expected);
    }
}

#[test]
fn loads_stack_calls_and_returns() {
    #[rustfmt::skip]
    let program = [
        0x31, 0x00, 0xd0,       // 0100 LD SP, $D000
        0x21, 0x00, 0xc0,       // 0103 LD HL, $C000
        0x3e, 0x12,             // 0106 LD A, $12
        0x22,                   // 0108 LD (HL+), A
        0x3e, 0x34,             // 0109 LD A, $34
        0x32,                   // 010B LD (HL-), A   ; $C001 = $34, HL = $C000
        0x2a,                   // 010C LD A, (HL+)   ; A = $12
        0x08, 0x10, 0xc0,       // 010D LD ($C010), SP
        0xe0, 0x80,             // 0110 LDH ($FF80), A
        0x0e, 0x80,             // 0112 LD C, $80
        0xf2,                   // 0114 LD A, ($FF00+C)
        0x01, 0xff, 0x0f,       // 0115 LD BC, $0FFF
        0xc5,                   // 0118 PUSH BC
        0xf1,                   // 0119 POP AF        ; F keeps only its high nibble
        0xaf,                   // 011A XOR A         ; Z set, so NZ is false
        0xc4, 0x00, 0x02,       // 011B CALL NZ, $0200 ; not taken
        0xcd, 0x30, 0x01,       // 011E CALL $0130
        0xea, 0x20, 0xc0,       // 0121 LD ($C020), A ; A = $55 from the call
        0xf3,                   // 0124 DI
        0x76,                   // 0125 HALT
        0, 0, 0, 0, 0, 0, 0, 0, 0, 0,
        0x3e, 0x55,             // 0130 LD A, $55
        0xc8,                   // 0132 RET Z (Z is clear after the load? XOR set it)
        0x00,                   // 0133
    ];
    let out = run(&program, Regs::default(), &[], 100);
    assert_eq!(
        out.exit,
        ExitReason::Service {
            pc: GuestAddress(0x125),
            code: 1,
            data: 0
        }
    );
    assert_eq!(&out.ram[0xc000..0xc002], &[0x12, 0x34]);
    assert_eq!(&out.ram[0xc010..0xc012], &[0x00, 0xd0]);
    assert_eq!(out.ram[0xff80], 0x12);
    assert_eq!(out.ram[0xc020], 0x55);
    assert_eq!(out.regs.sp, 0xd000);
    assert_eq!(out.ime, 0);
    // The untaken CALL NZ wrote only to the scratch location: both bytes land there, so the
    // low byte of the return address remains.
    assert_eq!(&out.ram[0x1_0000..0x1_0000 + 2], &[0x1e, 0x00]);
    assert_eq!(&out.ram[0xcffe..0xd000], &[0x21, 0x01]);
    let cycles = 12
        + 12
        + 8
        + 8
        + 8
        + 8
        + 8
        + 20
        + 12
        + 8
        + 8
        + 12
        + 16
        + 12
        + 4
        + 12
        + 24
        + 8
        + 20
        + 16
        + 4;
    assert_eq!(out.cycles, cycles);
}

#[test]
fn jumps_wrap_and_branch_on_flags() {
    #[rustfmt::skip]
    let program = [
        0x06, 0x03,             // 0100 LD B, $03
        0x05,                   // 0102 DEC B
        0x20, 0xfd,             // 0103 JR NZ, $0102
        0x21, 0x0b, 0x01,       // 0105 LD HL, $010B
        0xe9,                   // 0108 JP HL
        0x00, 0x00,
        0xc3, 0x10, 0x01,       // 010B JP $0110
        0x00, 0x00,
        0xff,                   // 0110 RST $38
    ];
    let mut setup = vec![(0x0038, 0xd9)]; // RETI at the vector
    setup.push((0x0039, 0x00));
    let out = run(
        &program,
        Regs {
            sp: 0xd000,
            ..Regs::default()
        },
        &setup,
        100,
    );
    assert_eq!(
        out.exit,
        ExitReason::Service {
            pc: GuestAddress(0x38),
            code: 4,
            data: 0
        }
    );
    assert_eq!(out.regs.b, 0);
    assert_eq!(&out.ram[0xcffe..0xd000], &[0x11, 0x01]);
    assert_eq!(out.cycles, 8 + 3 * 4 + 2 * 12 + 8 + 12 + 4 + 16 + 16);
}

#[test]
fn services_and_illegal_opcodes() {
    for (opcode, service) in [
        (0x76, Service::Halt),
        (0x10, Service::Stop),
        (0xfb, Service::EnableInterrupts),
        (0xd9, Service::ReturnFromInterrupt),
    ] {
        let out = run(&[opcode, 0x00], Regs::default(), &[], 1);
        let ExitReason::Service { code, pc, .. } = out.exit else {
            panic!("{opcode:02x}: {:?}", out.exit);
        };
        assert_eq!(Service::decode(code), Some(service));
        assert_eq!(pc, GuestAddress(u64::from(ORIGIN)));
        assert_eq!(out.cycles, 0, "the machine charges services");
    }
    for opcode in [
        0xd3, 0xdb, 0xdd, 0xe3, 0xe4, 0xeb, 0xec, 0xed, 0xf4, 0xfc, 0xfd,
    ] {
        let out = run(&[opcode], Regs::default(), &[], 1);
        let ExitReason::Fault(fault) = out.exit else {
            panic!("{opcode:02x} should fault");
        };
        assert_eq!(fault.class, FaultClass::IllegalInstruction);
    }
}

#[test]
fn interrupt_entry_and_return_restore_the_program() {
    let frontend = Sm83::dmg();
    let mut ram = memory(&[]);
    let mut state = frontend.new_state(0x1234);
    state.set(SP, 0xd000);
    state.set(IME, 1);
    dispatch_interrupt(&mut state, &mut ram, 0x40).unwrap();
    assert_eq!(state.pc, GuestAddress(0x40));
    assert_eq!(state.get(IME), Some(0));
    assert_eq!(state.cycles(), Some(20));
    let mut pushed = [0; 2];
    ram.read(GuestAddress(0xcffe), &mut pushed).unwrap();
    assert_eq!(pushed, [0x34, 0x12]);
    return_from_interrupt(&mut state, &mut ram).unwrap();
    assert_eq!(state.pc, GuestAddress(0x1234));
    assert_eq!(state.get(SP), Some(0xd000));
    assert_eq!(state.get(IME), Some(1));
    assert_eq!(state.cycles(), Some(36));
}

#[test]
fn random_programs_agree_on_both_backends() {
    let mut rng = Rng(0x5eed_0004);
    // Everything except control flow, services and undefined opcodes.
    let candidates: Vec<u8> = (0..=255u8)
        .filter(|&opcode| {
            !matches!(
                opcode,
                0x10 | 0x18 | 0x20 | 0x28 | 0x30 | 0x38 | 0x76 | 0xc0..=0xc5 | 0xc7..=0xcd
                    | 0xcf..=0xd5 | 0xd7 | 0xd8..=0xdf | 0xe3 | 0xe4 | 0xe7 | 0xe9 | 0xeb..=0xed
                    | 0xef | 0xf3 | 0xf4 | 0xf7 | 0xfb..=0xfd | 0xff
            )
        })
        .collect();
    for _ in 0..40 {
        let mut program = Vec::new();
        for _ in 0..48 {
            let opcode = candidates[(rng.next() as usize) % candidates.len()];
            program.push(opcode);
            for _ in 1..instruction_length(opcode) {
                // Operands point into work RAM where they are addresses.
                program.push(0xc0 | (rng.byte() & 0x1f));
            }
        }
        program.push(0x76);
        // `run` panics if the backends disagree.
        run(&program, rng.regs(), &[], 1_000);
    }
}

#[test]
fn runs_stop_at_cycle_deadlines() {
    // INC A; JR -3: 4 + 12 = 16 cycles per iteration.
    let frontend = Sm83::dmg();
    let mut ram = memory(&[0x3c, 0x18, 0xfd]);
    let mut trace = ();
    let mut guest = thread(Regs::default());
    let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut ram, &mut trace);
    interpreter
        .run_until_cycle(
            &mut guest,
            ExecutionBudget {
                instructions: u64::MAX,
            },
            70_224,
        )
        .unwrap();
    // One Game Boy frame is 70224 T-cycles, exactly 4389 iterations, so the run ends on it.
    assert_eq!(state(&guest).cycles(), Some(70_224));
    assert_eq!(read_regs(&guest).a, (4389 % 256) as u8);
    // A deadline inside an instruction finishes it: 70225 lands after the next INC A.
    interpreter
        .run_until_cycle(
            &mut guest,
            ExecutionBudget {
                instructions: u64::MAX,
            },
            70_225,
        )
        .unwrap();
    assert_eq!(state(&guest).cycles(), Some(70_228));
}

#[test]
fn lengths_and_mnemonics() {
    assert_eq!(instruction_length(0xcb), 2);
    assert_eq!(instruction_length(0x36), 2);
    assert_eq!(instruction_length(0xcd), 3);
    assert_eq!(instruction_length(0x08), 3);
    assert_eq!(instruction_length(0x10), 2);
    for (bytes, text) in [
        (&[0x00][..], "NOP"),
        (&[0x31, 0xfe, 0xff], "LD SP, $FFFE"),
        (&[0x20, 0xfe], "JR NZ, $0100"),
        (&[0xcb, 0x7c], "BIT 7, H"),
        (&[0xcb, 0x36], "SWAP (HL)"),
        (&[0xe0, 0x40], "LDH ($FF40), A"),
        (&[0xf8, 0xfe], "LD HL, SP-2"),
        (&[0xd3], "DB $D3"),
    ] {
        assert_eq!(disassemble(ORIGIN, bytes), text);
    }
    let cgb = descriptor()
        .resolve(&CpuConfig::new("sm83").revision("cgb"))
        .unwrap();
    assert!(Sm83::new(&cgb).unwrap().double_speed());
    assert!(!Sm83::dmg().double_speed());
}

/// Records the cycle of every data access.
struct Clocked {
    ram: AddressSpace,
    now: u64,
    accesses: Vec<(u64, u64, bool)>,
}

impl GuestMemoryRead for Clocked {
    fn read(&self, address: GuestAddress, output: &mut [u8]) -> Result<(), MemoryError> {
        self.ram.read(address, output)
    }

    fn fetch(&self, address: GuestAddress, output: &mut [u8]) -> Result<(), MemoryError> {
        self.ram.fetch(address, output)
    }

    fn code_page(&self, address: GuestAddress) -> Option<bifrost_core::CodePage> {
        self.ram.code_page(address)
    }
}

impl GuestMemory for Clocked {
    fn set_time(&mut self, cycles: u64) {
        self.now = cycles;
    }

    fn write(&mut self, address: GuestAddress, bytes: &[u8]) -> Result<(), MemoryError> {
        self.accesses.push((self.now, address.0, true));
        self.ram.write(address, bytes)
    }
}

#[test]
fn accesses_happen_at_their_m_cycle() {
    use bifrost_core::{ExecutionPolicy, ExecutionStrategy};
    use bifrost_runtime::raw::Engine;
    #[rustfmt::skip]
    let program = [
        0x77,             // 0100 LD (HL), A: 0-8, writes at 8
        0x08, 0x00, 0xc1, // 0101 LD ($C100), SP: 8-28, writes at 8 + 16 and 8 + 20
        0xc5,             // 0104 PUSH BC: 28-44, writes at 28 + 8 and 28 + 12
        0xcd, 0x0a, 0x01, // 0105 CALL $010A: 44-68, writes at 44 + 16 and 44 + 20
        0x00, 0x00,
        0x76,             // 010A HALT
    ];
    let frontend = Sm83::dmg();
    let mut strategies = vec![ExecutionStrategy::Interpreter];
    if cfg!(all(
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    )) {
        strategies.push(ExecutionStrategy::Jit);
    }
    for strategy in strategies {
        let mut memory = Clocked {
            ram: memory(&program),
            now: 0,
            accesses: Vec::new(),
        };
        let mut guest = thread(Regs {
            h: 0xc0,
            sp: 0xd000,
            ..Regs::default()
        });
        let mut engine =
            Engine::new(&ExecutionPolicy::only(strategy), &frontend, &mut memory).unwrap();
        engine
            .run(
                &frontend,
                &mut memory,
                &mut guest,
                ExecutionBudget { instructions: 10 },
                None,
            )
            .unwrap();
        let times: Vec<u64> = memory.accesses.iter().map(|access| access.0).collect();
        assert_eq!(times, [8, 24, 28, 36, 40, 60, 64], "{strategy:?}");
        assert_eq!(state(&guest).cycles(), Some(8 + 20 + 16 + 24));
    }
}
