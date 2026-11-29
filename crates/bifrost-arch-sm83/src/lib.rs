//! The Sharp SM83 instruction set, the CPU of the Game Boy and Game Boy Color, as a
//! cycle-counting Bifröst guest frontend.
//!
//! [`Sm83`] lifts every documented SM83 instruction, including the `CB`-prefixed set, to
//! Bifröst IR. Each instruction charges its documented cost in T-cycles (4.194304 MHz on a
//! Game Boy) to the [`CYCLES`] register, so machines run it to event deadlines with
//! `run_until_cycle` on the interpreter or the JIT.
//!
//! **State.** [`registers`] lays out `A`, `F`, `B`, `C`, `D`, `E`, `H`, `L`, `SP`, the
//! interrupt master enable and the cycle counter. The low nibble of `F` always reads zero.
//!
//! **Memory.** Guest addresses are the 16-bit SM83 addresses. Conditional calls and returns
//! that are not taken direct their stack access to [`SCRATCH`], just past the 16-bit space,
//! so no guest-visible memory is touched; machines map a small read-write region there.
//!
//! **Services.** `HALT`, `STOP`, `EI` and `RETI` end the run as [`Service`] exits because
//! they interact with the machine's interrupt controller. [`return_from_interrupt`] and
//! [`dispatch_interrupt`] perform the CPU side of `RETI` and of interrupt entry.
//! Undefined opcodes fault as illegal instructions.

use bifrost_arch::{
    ArchitectureDescriptor, CpuConfig, Endianness, Extension, ResolvedCpu, Revision,
};
use bifrost_core::{
    ArchitectureId, CustomState, FaultClass, GuestAddress, GuestMemory, GuestMemoryRead,
    GuestTarget, MemoryError, RegisterLayout, RegisterSpec,
};
use bifrost_ir::{
    Endian, FrontendError, GuestFrontend, InstructionBuilder, IntOp, IntPredicate, IrFunction,
    MemoryLayout, Register, ShiftCount, ShiftOp, Type, ValueId, lift_straight_line,
};
use std::fmt;

mod disassemble;

pub use disassemble::{disassemble, instruction_length};

/// The architecture name used in configurations, targets and snapshots.
pub const ARCHITECTURE: ArchitectureId = ArchitectureId("sm83");

pub const A: u16 = 0;
pub const F: u16 = 1;
pub const B: u16 = 2;
pub const C: u16 = 3;
pub const D: u16 = 4;
pub const E: u16 = 5;
pub const H: u16 = 6;
pub const L: u16 = 7;
pub const SP: u16 = 8;
/// The interrupt master enable, 0 or 1.
pub const IME: u16 = 9;
/// T-cycles executed, the layout's cycle counter.
pub const CYCLES: u16 = 10;

/// Where conditional calls and returns that are not taken direct their stack access.
pub const SCRATCH: u64 = 0x1_0000;

/// Flag bits of `F`.
pub const FLAG_Z: u8 = 0x80;
pub const FLAG_N: u8 = 0x40;
pub const FLAG_H: u8 = 0x20;
pub const FLAG_C: u8 = 0x10;

/// The most T-cycles one instruction takes: a taken conditional call.
pub const MAX_CYCLES: u32 = 24;

/// The SM83 register layout with its cycle counter.
pub fn registers() -> RegisterLayout {
    let byte = |name| RegisterSpec::integer(name, 8);
    RegisterLayout::new(
        vec![
            byte("a"),
            byte("f"),
            byte("b"),
            byte("c"),
            byte("d"),
            byte("e"),
            byte("h"),
            byte("l"),
            RegisterSpec::integer("sp", 16),
            byte("ime"),
            RegisterSpec::integer("cycles", 64),
        ],
        Some(SP),
    )
    .and_then(|layout| layout.with_cycle_counter(CYCLES))
    .expect("the SM83 layout is valid")
}

/// The SM83 family: the Game Boy's DMG CPU, and the Game Boy Color's CGB CPU with its
/// double-speed mode, which `STOP` enters when the machine has armed it.
pub fn descriptor() -> ArchitectureDescriptor {
    ArchitectureDescriptor::builder(ARCHITECTURE.name())
        .revision(Revision::new("dmg", &[]))
        .revision(Revision::new("cgb", &["double-speed"]))
        .extension(Extension::new("double-speed").since("cgb"))
        .endianness(&[Endianness::Little])
        .address_bits(&[16])
        .build()
        .expect("the SM83 descriptor is valid")
}

/// Instructions that the machine completes.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    /// `HALT`: wait for an interrupt. Costs 4 T-cycles.
    Halt,
    /// `STOP`: enter very-low-power mode, or switch speed on the CGB. Two bytes long.
    Stop,
    /// `EI`: enable interrupts after the next instruction. Costs 4 T-cycles.
    EnableInterrupts,
    /// `RETI`: [`return_from_interrupt`] does the CPU's part.
    ReturnFromInterrupt,
}

impl Service {
    const fn encode(self) -> u32 {
        match self {
            Self::Halt => 1,
            Self::Stop => 2,
            Self::EnableInterrupts => 3,
            Self::ReturnFromInterrupt => 4,
        }
    }

    pub const fn decode(code: u32) -> Option<Self> {
        match code {
            1 => Some(Self::Halt),
            2 => Some(Self::Stop),
            3 => Some(Self::EnableInterrupts),
            4 => Some(Self::ReturnFromInterrupt),
            _ => None,
        }
    }

    /// The length of the service instruction in bytes.
    pub const fn length(self) -> u64 {
        match self {
            Self::Stop => 2,
            _ => 1,
        }
    }
}

/// A configuration for another architecture.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WrongArchitecture(pub &'static str);

impl fmt::Display for WrongArchitecture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "configuration is for `{}`, not sm83", self.0)
    }
}

impl std::error::Error for WrongArchitecture {}

/// The SM83 frontend for one resolved configuration.
#[derive(Clone, Debug)]
pub struct Sm83 {
    target: GuestTarget,
    double_speed: bool,
    fingerprint: u64,
}

impl Sm83 {
    pub fn new(cpu: &ResolvedCpu) -> Result<Self, WrongArchitecture> {
        if cpu.architecture() != ARCHITECTURE.name() {
            return Err(WrongArchitecture(cpu.architecture()));
        }
        Ok(Self {
            target: GuestTarget::custom(ARCHITECTURE, registers()),
            double_speed: cpu.has("double-speed"),
            fingerprint: cpu.fingerprint(),
        })
    }

    /// The default DMG configuration.
    pub fn dmg() -> Self {
        let cpu = descriptor()
            .resolve(&CpuConfig::new(ARCHITECTURE.name()))
            .expect("the default configuration resolves");
        Self::new(&cpu).expect("sm83 configuration")
    }

    /// Whether `STOP` can switch to double speed, for the machine.
    pub const fn double_speed(&self) -> bool {
        self.double_speed
    }

    /// A zeroed thread state at `pc`.
    pub fn new_state(&self, pc: u16) -> CustomState {
        let mut state = CustomState::new(ARCHITECTURE, registers());
        state.pc = GuestAddress(u64::from(pc));
        state
    }

    fn lift_one(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
    ) -> Result<IrFunction, FrontendError> {
        let mut bytes = [0; 3];
        memory
            .fetch(pc, &mut bytes[..1])
            .map_err(FrontendError::Fetch)?;
        let len = instruction_length(bytes[0]);
        if len > 1 {
            memory
                .fetch(GuestAddress(pc.0 + 1), &mut bytes[1..usize::from(len)])
                .map_err(FrontendError::Fetch)?;
        }
        let ir = InstructionBuilder::new(self.target.clone(), pc, u32::from(len));
        let lift = Lift {
            ir,
            pc: pc.0 as u16,
            len: u64::from(len),
            charged: 0,
        };
        lift.instruction(bytes)
    }
}

impl GuestFrontend for Sm83 {
    fn target(&self) -> &GuestTarget {
        &self.target
    }

    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError> {
        lift_straight_line(pc, max_instructions, |pc| self.lift_one(memory, pc))
    }

    fn translation_key(&self) -> u64 {
        self.fingerprint
    }

    fn max_cycles_per_instruction(&self) -> Option<u32> {
        Some(MAX_CYCLES)
    }
}

fn illegal() -> FrontendError {
    FrontendError::Fault {
        class: FaultClass::IllegalInstruction,
        access: None,
    }
}

const BYTE: MemoryLayout = MemoryLayout {
    ty: Type::I8,
    alignment: 1,
    endian: Endian::Little,
};

/// How an instruction leaves one flag.
#[derive(Clone, Copy)]
enum Flag {
    Keep,
    Clear,
    Set,
    /// Set when the `I1` value is true.
    Is(ValueId),
}

/// Register indices of the 8-bit operand encoding; 6 is `(HL)`.
const R8: [u16; 8] = [B, C, D, E, H, L, u16::MAX, A];

/// Emits the IR of one instruction.
///
/// Cycles are charged as the instruction progresses: its fetch first, then 4 T-cycles for
/// each memory access, so the cycle counter at an access is the end of that access's
/// M-cycle. The remainder of the documented cost is charged when the instruction ends.
struct Lift {
    ir: InstructionBuilder,
    pc: u16,
    /// The instruction length in bytes; each byte is a 4-cycle fetch.
    len: u64,
    /// Cycles charged so far.
    charged: u64,
}

impl Lift {
    fn k8(&mut self, value: u8) -> ValueId {
        self.ir.constant(Type::I8, u128::from(value))
    }

    fn k16(&mut self, value: u16) -> ValueId {
        self.ir.constant(Type::I16, u128::from(value))
    }

    fn get(&mut self, register: u16) -> ValueId {
        self.ir.read(Register::Custom(register))
    }

    fn set(&mut self, register: u16, value: ValueId) {
        self.ir.write(Register::Custom(register), value);
    }

    fn charge(&mut self, cycles: u64) {
        if cycles > 0 {
            self.ir.charge_cycles(Register::Custom(CYCLES), cycles);
            self.charged += cycles;
        }
    }

    /// Charges the instruction's fetch, if not yet charged, and the access's own M-cycle.
    fn before_access(&mut self) {
        let fetch = self.len * 4;
        self.charge(fetch.saturating_sub(self.charged));
        self.charge(4);
    }

    /// Charges what remains of the instruction's documented cost.
    fn cost(&mut self, cycles: u64) {
        debug_assert!(cycles >= self.charged, "costs cover every access");
        self.charge(cycles - self.charged);
    }

    fn cost_if(&mut self, condition: ValueId, taken: u64, not_taken: u64) {
        let taken = self
            .ir
            .constant(Type::I64, u128::from(taken - self.charged));
        let not_taken = self
            .ir
            .constant(Type::I64, u128::from(not_taken - self.charged));
        let cycles = self.ir.select(condition, taken, not_taken);
        self.ir.add_cycles(Register::Custom(CYCLES), cycles);
    }

    fn op(&mut self, op: IntOp, a: ValueId, b: ValueId) -> ValueId {
        self.ir.int(op, a, b)
    }

    fn cast(&mut self, value: ValueId, ty: Type) -> ValueId {
        self.ir.cast(value, ty)
    }

    fn ult(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.ir.compare(IntPredicate::UnsignedLt, a, b)
    }

    fn eq(&mut self, a: ValueId, b: ValueId) -> ValueId {
        self.ir.compare(IntPredicate::Eq, a, b)
    }

    fn is_zero8(&mut self, value: ValueId) -> ValueId {
        let zero = self.k8(0);
        self.eq(value, zero)
    }

    /// `true` as 1 and `false` as 0, in an 8-bit value.
    fn bit8(&mut self, condition: ValueId) -> ValueId {
        let one = self.k8(1);
        let zero = self.k8(0);
        self.ir.select(condition, one, zero)
    }

    fn nonzero8(&mut self, value: ValueId) -> ValueId {
        let zero = self.k8(0);
        self.ir.compare(IntPredicate::Ne, value, zero)
    }

    fn shift8(&mut self, op: ShiftOp, value: ValueId, count: u8) -> ValueId {
        let count = self.k8(count);
        self.ir.shift(op, value, count, ShiftCount::ModuloWidth)
    }

    /// Whether `F` has a flag set, as `I1`.
    fn flag(&mut self, mask: u8) -> ValueId {
        let f = self.get(F);
        let mask = self.k8(mask);
        let bits = self.op(IntOp::And, f, mask);
        self.nonzero8(bits)
    }

    /// The carry flag as 0 or 1.
    fn carry(&mut self) -> ValueId {
        let f = self.get(F);
        let bit = self.shift8(ShiftOp::LogicalRight, f, 4);
        let one = self.k8(1);
        self.op(IntOp::And, bit, one)
    }

    fn flags(&mut self, z: Flag, n: Flag, h: Flag, c: Flag) {
        let old = if [z, n, h, c].iter().any(|flag| matches!(flag, Flag::Keep)) {
            Some(self.get(F))
        } else {
            None
        };
        let mut f = self.k8(0);
        for (flag, mask) in [(z, FLAG_Z), (n, FLAG_N), (h, FLAG_H), (c, FLAG_C)] {
            let bits = match flag {
                Flag::Clear => continue,
                Flag::Set => self.k8(mask),
                Flag::Keep => {
                    let mask = self.k8(mask);
                    self.op(IntOp::And, old.expect("read when kept"), mask)
                }
                Flag::Is(condition) => {
                    let set = self.k8(mask);
                    let clear = self.k8(0);
                    self.ir.select(condition, set, clear)
                }
            };
            f = self.op(IntOp::Or, f, bits);
        }
        self.set(F, f);
    }

    fn pair(&mut self, high: u16, low: u16) -> ValueId {
        let high = self.get(high);
        let low = self.get(low);
        let high = self.cast(high, Type::I16);
        let low = self.cast(low, Type::I16);
        let eight = self.k16(8);
        let high = self
            .ir
            .shift(ShiftOp::Left, high, eight, ShiftCount::ModuloWidth);
        self.op(IntOp::Or, high, low)
    }

    fn set_pair(&mut self, high: u16, low: u16, value: ValueId) {
        let eight = self.k16(8);
        let upper = self
            .ir
            .shift(ShiftOp::LogicalRight, value, eight, ShiftCount::ModuloWidth);
        let upper = self.cast(upper, Type::I8);
        let lower = self.cast(value, Type::I8);
        self.set(high, upper);
        self.set(low, lower);
    }

    /// `BC`, `DE`, `HL` or `SP`.
    fn r16(&mut self, code: u8) -> ValueId {
        match code & 3 {
            0 => self.pair(B, C),
            1 => self.pair(D, E),
            2 => self.pair(H, L),
            _ => self.get(SP),
        }
    }

    fn set_r16(&mut self, code: u8, value: ValueId) {
        match code & 3 {
            0 => self.set_pair(B, C, value),
            1 => self.set_pair(D, E, value),
            2 => self.set_pair(H, L, value),
            _ => self.set(SP, value),
        }
    }

    /// A 16-bit address widened for memory access.
    fn wide(&mut self, address: ValueId) -> ValueId {
        self.cast(address, Type::I64)
    }

    /// Loads a byte. A `timed` access charges its M-cycle first.
    fn load_at(&mut self, wide: ValueId, timed: bool) -> ValueId {
        if timed {
            self.before_access();
        }
        let address = self.ir.to_address(wide);
        self.ir.load(address, BYTE)
    }

    fn store_at(&mut self, wide: ValueId, value: ValueId, timed: bool) {
        if timed {
            self.before_access();
        }
        let address = self.ir.to_address(wide);
        self.ir.store(address, value, BYTE);
    }

    fn load(&mut self, address: ValueId) -> ValueId {
        let wide = self.wide(address);
        self.load_at(wide, true)
    }

    fn store(&mut self, address: ValueId, value: ValueId) {
        let wide = self.wide(address);
        self.store_at(wide, value, true);
    }

    /// The 8-bit operand `code`, where 6 reads `(HL)`.
    fn r8(&mut self, code: u8) -> ValueId {
        if code & 7 == 6 {
            let hl = self.pair(H, L);
            self.load(hl)
        } else {
            self.get(R8[usize::from(code & 7)])
        }
    }

    fn set_r8(&mut self, code: u8, value: ValueId) {
        if code & 7 == 6 {
            let hl = self.pair(H, L);
            self.store(hl, value);
        } else {
            self.set(R8[usize::from(code & 7)], value);
        }
    }

    /// The condition of a conditional jump, call or return, as `I1`.
    fn condition(&mut self, code: u8) -> ValueId {
        let (mask, set) = match code & 3 {
            0 => (FLAG_Z, false),
            1 => (FLAG_Z, true),
            2 => (FLAG_C, false),
            _ => (FLAG_C, true),
        };
        let flag = self.flag(mask);
        if set {
            flag
        } else {
            let no = self.ir.constant(Type::I1, 0);
            self.eq(flag, no)
        }
    }

    /// Selects the stack address when `taken`, and [`SCRATCH`] otherwise.
    fn stack_address(&mut self, address: ValueId, taken: Option<ValueId>) -> ValueId {
        let wide = self.wide(address);
        match taken {
            None => wide,
            Some(taken) => {
                let scratch = self.ir.constant(Type::I64, u128::from(SCRATCH));
                self.ir.select(taken, wide, scratch)
            }
        }
    }

    /// Pushes a 16-bit value, high byte first. When `taken` is false the stack pointer is
    /// unchanged and the bytes go to [`SCRATCH`].
    fn push(&mut self, value: ValueId, taken: Option<ValueId>) {
        let sp = self.get(SP);
        let one = self.k16(1);
        let two = self.k16(2);
        let high_at = self.op(IntOp::Sub, sp, one);
        let low_at = self.op(IntOp::Sub, sp, two);
        let eight = self.k16(8);
        let high = self
            .ir
            .shift(ShiftOp::LogicalRight, value, eight, ShiftCount::ModuloWidth);
        let high = self.cast(high, Type::I8);
        let low = self.cast(value, Type::I8);
        // Conditional pushes are untimed, so an untaken branch costs only its fetch.
        let timed = taken.is_none();
        let high_at = self.stack_address(high_at, taken);
        self.store_at(high_at, high, timed);
        let low_at = self.stack_address(low_at, taken);
        self.store_at(low_at, low, timed);
        let moved = self.op(IntOp::Sub, sp, two);
        let new_sp = match taken {
            None => moved,
            Some(taken) => self.ir.select(taken, moved, sp),
        };
        self.set(SP, new_sp);
    }

    /// Pops a 16-bit value. When `taken` is false the stack pointer is unchanged and the
    /// bytes are read from [`SCRATCH`].
    fn pop(&mut self, taken: Option<ValueId>) -> ValueId {
        let sp = self.get(SP);
        let one = self.k16(1);
        let two = self.k16(2);
        let high_at = self.op(IntOp::Add, sp, one);
        let timed = taken.is_none();
        let low_at = self.stack_address(sp, taken);
        let low = self.load_at(low_at, timed);
        let high_at = self.stack_address(high_at, taken);
        let high = self.load_at(high_at, timed);
        let moved = self.op(IntOp::Add, sp, two);
        let new_sp = match taken {
            None => moved,
            Some(taken) => self.ir.select(taken, moved, sp),
        };
        self.set(SP, new_sp);
        let high = self.cast(high, Type::I16);
        let low = self.cast(low, Type::I16);
        let eight = self.k16(8);
        let high = self
            .ir
            .shift(ShiftOp::Left, high, eight, ShiftCount::ModuloWidth);
        self.op(IntOp::Or, high, low)
    }

    fn jump_to(mut self, target: u16) -> IrFunction {
        let target = self.ir.address(GuestAddress(u64::from(target)));
        self.ir.finish_jump(target)
    }

    fn jump_value(mut self, target: ValueId) -> IrFunction {
        let wide = self.wide(target);
        let target = self.ir.to_address(wide);
        self.ir.finish_jump(target)
    }

    fn next(self) -> Result<IrFunction, FrontendError> {
        Ok(self.ir.finish_next())
    }

    fn service(self, service: Service) -> Result<IrFunction, FrontendError> {
        self.ir.finish_service(service.encode(), 0)
    }

    /// `ADD`, `ADC`, `SUB`, `SBC`, `AND`, `XOR`, `OR` or `CP` of `A` and `value`.
    fn alu(&mut self, op: u8, value: ValueId) {
        let a = self.get(A);
        match op & 7 {
            0 | 1 => {
                let carry = if op & 7 == 1 {
                    Some(self.carry())
                } else {
                    None
                };
                let result = self.add8(a, value, carry);
                self.set(A, result);
            }
            2 | 3 | 7 => {
                let carry = if op & 7 == 3 {
                    Some(self.carry())
                } else {
                    None
                };
                let result = self.sub8(a, value, carry);
                if op & 7 != 7 {
                    self.set(A, result);
                }
            }
            logic => {
                let (operation, half) = match logic {
                    4 => (IntOp::And, Flag::Set),
                    5 => (IntOp::Xor, Flag::Clear),
                    _ => (IntOp::Or, Flag::Clear),
                };
                let result = self.op(operation, a, value);
                let zero = self.is_zero8(result);
                self.flags(Flag::Is(zero), Flag::Clear, half, Flag::Clear);
                self.set(A, result);
            }
        }
    }

    fn add8(&mut self, a: ValueId, b: ValueId, carry: Option<ValueId>) -> ValueId {
        let a16 = self.cast(a, Type::I16);
        let b16 = self.cast(b, Type::I16);
        let c16 = match carry {
            Some(carry) => self.cast(carry, Type::I16),
            None => self.k16(0),
        };
        let partial = self.op(IntOp::Add, a16, b16);
        let sum = self.op(IntOp::Add, partial, c16);
        let result = self.cast(sum, Type::I8);
        let nibble = self.k16(0xf);
        let a_low = self.op(IntOp::And, a16, nibble);
        let b_low = self.op(IntOp::And, b16, nibble);
        let low = self.op(IntOp::Add, a_low, b_low);
        let low = self.op(IntOp::Add, low, c16);
        let half = self.ult(nibble, low);
        let byte = self.k16(0xff);
        let full = self.ult(byte, sum);
        let zero = self.is_zero8(result);
        self.flags(Flag::Is(zero), Flag::Clear, Flag::Is(half), Flag::Is(full));
        result
    }

    fn sub8(&mut self, a: ValueId, b: ValueId, carry: Option<ValueId>) -> ValueId {
        let a16 = self.cast(a, Type::I16);
        let b16 = self.cast(b, Type::I16);
        let c16 = match carry {
            Some(carry) => self.cast(carry, Type::I16),
            None => self.k16(0),
        };
        let subtrahend = self.op(IntOp::Add, b16, c16);
        let difference = self.op(IntOp::Sub, a16, subtrahend);
        let result = self.cast(difference, Type::I8);
        let nibble = self.k16(0xf);
        let a_low = self.op(IntOp::And, a16, nibble);
        let b_low = self.op(IntOp::And, b16, nibble);
        let b_low = self.op(IntOp::Add, b_low, c16);
        let half = self.ult(a_low, b_low);
        let borrow = self.ult(a16, subtrahend);
        let zero = self.is_zero8(result);
        self.flags(Flag::Is(zero), Flag::Set, Flag::Is(half), Flag::Is(borrow));
        result
    }

    /// `INC r` or `DEC r`, which keep the carry flag.
    fn step8(&mut self, code: u8, increment: bool) {
        let value = self.r8(code);
        let one = self.k8(1);
        let nibble = self.k8(0xf);
        let low = self.op(IntOp::And, value, nibble);
        let (result, half) = if increment {
            let result = self.op(IntOp::Add, value, one);
            (result, self.eq(low, nibble))
        } else {
            let result = self.op(IntOp::Sub, value, one);
            let zero = self.k8(0);
            (result, self.eq(low, zero))
        };
        let zero = self.is_zero8(result);
        let subtract = if increment { Flag::Clear } else { Flag::Set };
        self.flags(Flag::Is(zero), subtract, Flag::Is(half), Flag::Keep);
        self.set_r8(code, result);
    }

    /// The `CB` rotates and shifts: `RLC`, `RRC`, `RL`, `RR`, `SLA`, `SRA`, `SWAP`, `SRL`.
    /// `accumulator_form` gives the unprefixed `RLCA`, `RRCA`, `RLA` and `RRA` flags.
    fn shift_op(&mut self, op: u8, value: ValueId, accumulator_form: bool) -> ValueId {
        let one = self.k8(1);
        let (result, carry_out) = match op & 7 {
            0 => {
                let out = self.shift8(ShiftOp::LogicalRight, value, 7);
                (self.shift8(ShiftOp::RotateLeft, value, 1), out)
            }
            1 => {
                let out = self.op(IntOp::And, value, one);
                (self.shift8(ShiftOp::RotateRight, value, 1), out)
            }
            2 => {
                let carry = self.carry();
                let out = self.shift8(ShiftOp::LogicalRight, value, 7);
                let shifted = self.shift8(ShiftOp::Left, value, 1);
                (self.op(IntOp::Or, shifted, carry), out)
            }
            3 => {
                let carry = self.carry();
                let top = self.shift8(ShiftOp::Left, carry, 7);
                let out = self.op(IntOp::And, value, one);
                let shifted = self.shift8(ShiftOp::LogicalRight, value, 1);
                (self.op(IntOp::Or, shifted, top), out)
            }
            4 => {
                let out = self.shift8(ShiftOp::LogicalRight, value, 7);
                (self.shift8(ShiftOp::Left, value, 1), out)
            }
            5 => {
                let out = self.op(IntOp::And, value, one);
                (self.shift8(ShiftOp::ArithmeticRight, value, 1), out)
            }
            6 => {
                let zero = self.k8(0);
                (self.shift8(ShiftOp::RotateLeft, value, 4), zero)
            }
            _ => {
                let out = self.op(IntOp::And, value, one);
                (self.shift8(ShiftOp::LogicalRight, value, 1), out)
            }
        };
        let zero = if accumulator_form {
            Flag::Clear
        } else {
            Flag::Is(self.is_zero8(result))
        };
        let carry = self.nonzero8(carry_out);
        self.flags(zero, Flag::Clear, Flag::Clear, Flag::Is(carry));
        result
    }

    fn cb(mut self, opcode: u8) -> Result<IrFunction, FrontendError> {
        let target = opcode & 7;
        let memory = target == 6;
        let value = self.r8(target);
        match opcode >> 6 {
            0 => {
                let result = self.shift_op(opcode >> 3, value, false);
                self.set_r8(target, result);
                self.cost(if memory { 16 } else { 8 });
            }
            1 => {
                let mask = self.k8(1 << ((opcode >> 3) & 7));
                let bit = self.op(IntOp::And, value, mask);
                let zero = self.is_zero8(bit);
                self.flags(Flag::Is(zero), Flag::Clear, Flag::Set, Flag::Keep);
                self.cost(if memory { 12 } else { 8 });
            }
            kind => {
                let bit = 1u8 << ((opcode >> 3) & 7);
                let result = if kind == 2 {
                    let mask = self.k8(!bit);
                    self.op(IntOp::And, value, mask)
                } else {
                    let mask = self.k8(bit);
                    self.op(IntOp::Or, value, mask)
                };
                self.set_r8(target, result);
                self.cost(if memory { 16 } else { 8 });
            }
        }
        self.next()
    }

    /// `SP + e8` with the flags of `ADD SP, e8` and `LD HL, SP + e8`.
    fn sp_offset(&mut self, offset: u8) -> ValueId {
        let sp = self.get(SP);
        let delta = self.k16(offset as i8 as i16 as u16);
        let result = self.op(IntOp::Add, sp, delta);
        let byte = self.k16(u16::from(offset));
        let nibble = self.k16(0xf);
        let low = self.op(IntOp::And, sp, nibble);
        let offset_low = self.op(IntOp::And, byte, nibble);
        let half_sum = self.op(IntOp::Add, low, offset_low);
        let half = self.ult(nibble, half_sum);
        let mask = self.k16(0xff);
        let low = self.op(IntOp::And, sp, mask);
        let full_sum = self.op(IntOp::Add, low, byte);
        let carry = self.ult(mask, full_sum);
        self.flags(Flag::Clear, Flag::Clear, Flag::Is(half), Flag::Is(carry));
        result
    }

    fn daa(&mut self) {
        let a = self.get(A);
        let n = self.flag(FLAG_N);
        let h = self.flag(FLAG_H);
        let c = self.flag(FLAG_C);
        // After an addition, adjust when a digit overflowed or exceeds 9.
        let limit = self.k8(0x99);
        let high = self.ult(limit, a);
        let c8 = self.bit8(c);
        let high8 = self.bit8(high);
        let adjust_high = self.op(IntOp::Or, c8, high8);
        let adjust_high = self.nonzero8(adjust_high);
        let nibble = self.k8(0xf);
        let low = self.op(IntOp::And, a, nibble);
        let nine = self.k8(9);
        let low_over = self.ult(nine, low);
        let h8 = self.bit8(h);
        let low8 = self.bit8(low_over);
        let adjust_low = self.op(IntOp::Or, h8, low8);
        let adjust_low = self.nonzero8(adjust_low);
        let sixty = self.k8(0x60);
        let six = self.k8(0x06);
        let zero = self.k8(0);
        let add_high = self.ir.select(adjust_high, sixty, zero);
        let add_low = self.ir.select(adjust_low, six, zero);
        let add = self.op(IntOp::Or, add_high, add_low);
        let added = self.op(IntOp::Add, a, add);
        // After a subtraction, undo only what the flags record.
        let sub_high = self.ir.select(c, sixty, zero);
        let sub_low = self.ir.select(h, six, zero);
        let sub = self.op(IntOp::Or, sub_high, sub_low);
        let subtracted = self.op(IntOp::Sub, a, sub);
        let result = self.ir.select(n, subtracted, added);
        let carry = self.ir.select(n, c, adjust_high);
        let is_zero = self.is_zero8(result);
        self.flags(Flag::Is(is_zero), Flag::Keep, Flag::Clear, Flag::Is(carry));
        self.set(A, result);
    }

    fn instruction(mut self, bytes: [u8; 3]) -> Result<IrFunction, FrontendError> {
        let opcode = bytes[0];
        let n8 = bytes[1];
        let n16 = u16::from_le_bytes([bytes[1], bytes[2]]);
        let y = (opcode >> 3) & 7;
        let z = opcode & 7;
        let next = self.pc.wrapping_add(u16::from(instruction_length(opcode)));
        match opcode {
            0x00 => self.cost(4),
            0x10 => return self.service(Service::Stop),
            0x76 => return self.service(Service::Halt),
            0xfb => return self.service(Service::EnableInterrupts),
            0xd9 => return self.service(Service::ReturnFromInterrupt),
            0xf3 => {
                let zero = self.k8(0);
                self.set(IME, zero);
                self.cost(4);
            }
            0xcb => return self.cb(n8),
            // LD r16, n16
            0x01 | 0x11 | 0x21 | 0x31 => {
                let value = self.k16(n16);
                self.set_r16(opcode >> 4, value);
                self.cost(12);
            }
            // LD (r16), A and LD A, (r16) through BC, DE, HL+ and HL-.
            0x02 | 0x12 | 0x22 | 0x32 | 0x0a | 0x1a | 0x2a | 0x3a => {
                let pointer = match opcode >> 4 {
                    0 => self.pair(B, C),
                    1 => self.pair(D, E),
                    _ => self.pair(H, L),
                };
                if opcode & 0x08 == 0 {
                    let a = self.get(A);
                    self.store(pointer, a);
                } else {
                    let value = self.load(pointer);
                    self.set(A, value);
                }
                if opcode >> 4 >= 2 {
                    let step = self.k16(1);
                    let op = if opcode >> 4 == 2 {
                        IntOp::Add
                    } else {
                        IntOp::Sub
                    };
                    let moved = self.op(op, pointer, step);
                    self.set_pair(H, L, moved);
                }
                self.cost(8);
            }
            // INC r16 and DEC r16
            0x03 | 0x13 | 0x23 | 0x33 | 0x0b | 0x1b | 0x2b | 0x3b => {
                let value = self.r16(opcode >> 4);
                let one = self.k16(1);
                let op = if opcode & 0x08 == 0 {
                    IntOp::Add
                } else {
                    IntOp::Sub
                };
                let result = self.op(op, value, one);
                self.set_r16(opcode >> 4, result);
                self.cost(8);
            }
            // INC r and DEC r
            _ if opcode < 0x40 && (z == 4 || z == 5) => {
                self.step8(y, z == 4);
                self.cost(if y == 6 { 12 } else { 4 });
            }
            // LD r, n8
            _ if opcode < 0x40 && z == 6 => {
                let value = self.k8(n8);
                self.set_r8(y, value);
                self.cost(if y == 6 { 12 } else { 8 });
            }
            // RLCA, RRCA, RLA, RRA
            0x07 | 0x0f | 0x17 | 0x1f => {
                let a = self.get(A);
                let result = self.shift_op(y, a, true);
                self.set(A, result);
                self.cost(4);
            }
            0x08 => {
                let sp = self.get(SP);
                let address = self.k16(n16);
                let low = self.cast(sp, Type::I8);
                self.store(address, low);
                let eight = self.k16(8);
                let high = self
                    .ir
                    .shift(ShiftOp::LogicalRight, sp, eight, ShiftCount::ModuloWidth);
                let high = self.cast(high, Type::I8);
                let address = self.k16(n16.wrapping_add(1));
                self.store(address, high);
                self.cost(20);
            }
            // ADD HL, r16
            0x09 | 0x19 | 0x29 | 0x39 => {
                let hl = self.pair(H, L);
                let value = self.r16(opcode >> 4);
                let hl32 = self.cast(hl, Type::I32);
                let value32 = self.cast(value, Type::I32);
                let sum = self.op(IntOp::Add, hl32, value32);
                let mask = self.ir.constant(Type::I32, 0xfff);
                let hl_low = self.op(IntOp::And, hl32, mask);
                let value_low = self.op(IntOp::And, value32, mask);
                let low = self.op(IntOp::Add, hl_low, value_low);
                let half = self.ult(mask, low);
                let limit = self.ir.constant(Type::I32, 0xffff);
                let carry = self.ult(limit, sum);
                self.flags(Flag::Keep, Flag::Clear, Flag::Is(half), Flag::Is(carry));
                let result = self.cast(sum, Type::I16);
                self.set_pair(H, L, result);
                self.cost(8);
            }
            0x18 => {
                self.cost(12);
                return Ok(self.jump_to(next.wrapping_add(n8 as i8 as u16)));
            }
            0x20 | 0x28 | 0x30 | 0x38 => {
                let taken = self.condition(y);
                self.cost_if(taken, 12, 8);
                let target = self.k16(next.wrapping_add(n8 as i8 as u16));
                let fall = self.k16(next);
                let target = self.ir.select(taken, target, fall);
                return Ok(self.jump_value(target));
            }
            0x27 => {
                self.daa();
                self.cost(4);
            }
            0x2f => {
                let a = self.get(A);
                let all = self.k8(0xff);
                let result = self.op(IntOp::Xor, a, all);
                self.set(A, result);
                self.flags(Flag::Keep, Flag::Set, Flag::Set, Flag::Keep);
                self.cost(4);
            }
            0x37 => {
                self.flags(Flag::Keep, Flag::Clear, Flag::Clear, Flag::Set);
                self.cost(4);
            }
            0x3f => {
                let carry = self.flag(FLAG_C);
                let no = self.ir.constant(Type::I1, 0);
                let flipped = self.eq(carry, no);
                self.flags(Flag::Keep, Flag::Clear, Flag::Clear, Flag::Is(flipped));
                self.cost(4);
            }
            // LD r, r'
            0x40..=0x7f => {
                let value = self.r8(z);
                self.set_r8(y, value);
                self.cost(if y == 6 || z == 6 { 8 } else { 4 });
            }
            // ALU A, r
            0x80..=0xbf => {
                let value = self.r8(z);
                self.alu(y, value);
                self.cost(if z == 6 { 8 } else { 4 });
            }
            // ALU A, n8
            0xc6 | 0xce | 0xd6 | 0xde | 0xe6 | 0xee | 0xf6 | 0xfe => {
                let value = self.k8(n8);
                self.alu(y, value);
                self.cost(8);
            }
            // RET cc
            0xc0 | 0xc8 | 0xd0 | 0xd8 => {
                let taken = self.condition(y);
                self.cost_if(taken, 20, 8);
                let target = self.pop(Some(taken));
                let fall = self.k16(next);
                let target = self.ir.select(taken, target, fall);
                return Ok(self.jump_value(target));
            }
            0xc9 => {
                let target = self.pop(None);
                self.cost(16);
                return Ok(self.jump_value(target));
            }
            // POP r16
            0xc1 | 0xd1 | 0xe1 | 0xf1 => {
                let value = self.pop(None);
                if opcode == 0xf1 {
                    let eight = self.k16(8);
                    let high =
                        self.ir
                            .shift(ShiftOp::LogicalRight, value, eight, ShiftCount::ModuloWidth);
                    let high = self.cast(high, Type::I8);
                    let low = self.cast(value, Type::I8);
                    let mask = self.k8(0xf0);
                    let low = self.op(IntOp::And, low, mask);
                    self.set(A, high);
                    self.set(F, low);
                } else {
                    self.set_r16((opcode >> 4) & 3, value);
                }
                self.cost(12);
            }
            // PUSH r16
            0xc5 | 0xd5 | 0xe5 | 0xf5 => {
                let value = if opcode == 0xf5 {
                    self.pair(A, F)
                } else {
                    self.r16((opcode >> 4) & 3)
                };
                self.push(value, None);
                self.cost(16);
            }
            // JP cc, n16
            0xc2 | 0xca | 0xd2 | 0xda => {
                let taken = self.condition(y);
                self.cost_if(taken, 16, 12);
                let target = self.k16(n16);
                let fall = self.k16(next);
                let target = self.ir.select(taken, target, fall);
                return Ok(self.jump_value(target));
            }
            0xc3 => {
                self.cost(16);
                return Ok(self.jump_to(n16));
            }
            // CALL cc, n16
            0xc4 | 0xcc | 0xd4 | 0xdc => {
                let taken = self.condition(y);
                self.cost_if(taken, 24, 12);
                let ret = self.k16(next);
                self.push(ret, Some(taken));
                let target = self.k16(n16);
                let fall = self.k16(next);
                let target = self.ir.select(taken, target, fall);
                return Ok(self.jump_value(target));
            }
            0xcd => {
                let ret = self.k16(next);
                self.push(ret, None);
                self.cost(24);
                return Ok(self.jump_to(n16));
            }
            // RST
            0xc7 | 0xcf | 0xd7 | 0xdf | 0xe7 | 0xef | 0xf7 | 0xff => {
                let ret = self.k16(next);
                self.push(ret, None);
                self.cost(16);
                return Ok(self.jump_to(u16::from(y) * 8));
            }
            0xe0 | 0xf0 | 0xe2 | 0xf2 | 0xea | 0xfa => {
                let address = match opcode {
                    0xe0 | 0xf0 => self.k16(0xff00 | u16::from(n8)),
                    0xe2 | 0xf2 => {
                        let c = self.get(C);
                        let c = self.cast(c, Type::I16);
                        let base = self.k16(0xff00);
                        self.op(IntOp::Or, base, c)
                    }
                    _ => self.k16(n16),
                };
                if opcode & 0x10 == 0 {
                    let a = self.get(A);
                    self.store(address, a);
                } else {
                    let value = self.load(address);
                    self.set(A, value);
                }
                self.cost(match opcode {
                    0xe2 | 0xf2 => 8,
                    0xe0 | 0xf0 => 12,
                    _ => 16,
                });
            }
            0xe8 => {
                let result = self.sp_offset(n8);
                self.set(SP, result);
                self.cost(16);
            }
            0xf8 => {
                let result = self.sp_offset(n8);
                self.set_pair(H, L, result);
                self.cost(12);
            }
            0xe9 => {
                self.cost(4);
                let target = self.pair(H, L);
                return Ok(self.jump_value(target));
            }
            0xf9 => {
                let hl = self.pair(H, L);
                self.set(SP, hl);
                self.cost(8);
            }
            // D3, DB, DD, E3, E4, EB, EC, ED, F4, FC and FD lock up real hardware.
            _ => return Err(illegal()),
        }
        if next < self.pc {
            // The instruction ends at the top of the address space; continue at 0.
            return Ok(self.jump_to(next));
        }
        self.next()
    }
}

fn read16(memory: &dyn GuestMemory, address: u16) -> Result<u16, MemoryError> {
    let mut bytes = [0; 2];
    memory.read(GuestAddress(u64::from(address)), &mut bytes[..1])?;
    memory.read(
        GuestAddress(u64::from(address.wrapping_add(1))),
        &mut bytes[1..],
    )?;
    Ok(u16::from_le_bytes(bytes))
}

fn register(state: &CustomState, index: u16) -> u16 {
    state.get(index).unwrap_or_default() as u16
}

fn charge(state: &mut CustomState, cycles: u64) {
    let total = state.cycles().unwrap_or_default().wrapping_add(cycles);
    state.set(CYCLES, u128::from(total));
}

/// The CPU's part of `RETI` at the state's PC: pop the return address, enable interrupts
/// immediately and charge 16 T-cycles.
pub fn return_from_interrupt(
    state: &mut CustomState,
    memory: &mut dyn GuestMemory,
) -> Result<(), MemoryError> {
    let sp = register(state, SP);
    let target = read16(memory, sp)?;
    state.set(SP, u128::from(sp.wrapping_add(2)));
    state.set(IME, 1);
    state.pc = GuestAddress(u64::from(target));
    charge(state, 16);
    Ok(())
}

/// Interrupt entry: disable interrupts, push the PC, jump to `vector` and charge 20
/// T-cycles. The machine acknowledges the interrupt in its own registers.
pub fn dispatch_interrupt(
    state: &mut CustomState,
    memory: &mut dyn GuestMemory,
    vector: u16,
) -> Result<(), MemoryError> {
    let pc = state.pc.0 as u16;
    let sp = register(state, SP);
    let [low, high] = pc.to_le_bytes();
    memory.write(GuestAddress(u64::from(sp.wrapping_sub(1))), &[high])?;
    memory.write(GuestAddress(u64::from(sp.wrapping_sub(2))), &[low])?;
    state.set(SP, u128::from(sp.wrapping_sub(2)));
    state.set(IME, 0);
    state.pc = GuestAddress(u64::from(vector));
    charge(state, 20);
    Ok(())
}

#[cfg(test)]
mod tests;
