//! The CHIP-8 instruction set as a Bifröst guest frontend.
//!
//! [`Chip8`] implements [`GuestFrontend`], so CHIP-8 programs run on the Bifröst interpreter
//! and Cranelift JIT through the same block cache, budgets and faults as the built-in guests.
//! The crate defines the instruction set only. Display, keypad, timers, sound and random
//! numbers belong to the machine that embeds it, and reach it as [`Service`] exits.
//!
//! **State.** [`registers`] lays out `V0`–`VF`, `I`, the stack pointer and the delay and sound
//! timers as custom registers. The return stack lives in guest memory at [`STACK_BASE`],
//! outside the CHIP-8 address range, so the machine maps a small region there. The machine
//! decrements the timer registers at 60 Hz between runs.
//!
//! **Configuration.** [`descriptor`] describes the COSMAC VIP and SUPER-CHIP 1.1 revisions and
//! the interpreter quirks that differ between them. [`Chip8::new`] reads a resolved
//! configuration once; lifting consults only plain fields.
//!
//! **Self-modifying code.** CHIP-8 code and data share RAM. Map it read-write-execute, and the
//! runtime ends blocks after stores and re-lifts changed pages.

use bifrost_arch::{
    ArchitectureDescriptor, CpuConfig, Endianness, Extension, OptionSpec, ResolvedCpu, Revision,
};
use bifrost_core::{
    ArchitectureId, CustomState, FaultClass, GuestAddress, GuestMemoryRead, GuestTarget,
    RegisterLayout, RegisterSpec,
};
use bifrost_ir::{
    Endian, FrontendError, GuestFrontend, InstructionBuilder, IntOp, IntPredicate, IrFunction,
    MemoryLayout, Register, ShiftCount, ShiftOp, Type, ValueId, lift_straight_line,
};
use std::fmt;

mod disassemble;

pub use disassemble::disassemble;

/// The architecture name used in configurations, targets and snapshots.
pub const ARCHITECTURE: ArchitectureId = ArchitectureId("chip8");

/// Register index of `I`. `V0`–`VF` are indices 0–15.
pub const I: u16 = 16;
/// Register index of the stack pointer, which counts return addresses on the stack.
pub const SP: u16 = 17;
/// Register index of the delay timer.
pub const DT: u16 = 18;
/// Register index of the sound timer.
pub const ST: u16 = 19;

/// Where programs start.
pub const PROGRAM_START: u64 = 0x200;
/// Where the machine places the 4x5 hexadecimal font, 5 bytes per digit.
pub const FONT_BASE: u16 = 0x050;
/// Where the machine places the SUPER-CHIP 8x10 font, 10 bytes per digit.
pub const BIG_FONT_BASE: u16 = 0x0a0;
/// The guest address of the return stack: 256 two-byte little-endian entries.
pub const STACK_BASE: u64 = 0x1_0000;
/// The size of the return stack region.
pub const STACK_BYTES: u64 = 512;

/// The register layout of CHIP-8 state.
pub fn registers() -> RegisterLayout {
    const NAMES: [&str; 16] = [
        "v0", "v1", "v2", "v3", "v4", "v5", "v6", "v7", "v8", "v9", "va", "vb", "vc", "vd", "ve",
        "vf",
    ];
    let mut specs: Vec<_> = NAMES
        .into_iter()
        .map(|name| RegisterSpec::integer(name, 8))
        .collect();
    specs.push(RegisterSpec::integer("i", 16));
    specs.push(RegisterSpec::integer("sp", 8));
    specs.push(RegisterSpec::integer("dt", 8));
    specs.push(RegisterSpec::integer("st", 8));
    RegisterLayout::new(specs, None).expect("the CHIP-8 layout is valid")
}

/// The CHIP-8 family: COSMAC VIP behaviour by default, and SUPER-CHIP 1.1 with its extension
/// and quirks.
///
/// | Option | VIP | SCHIP | Effect |
/// | --- | --- | --- | --- |
/// | `vf-reset` | true | false | `8XY1`, `8XY2`, `8XY3` clear `VF` |
/// | `memory-increment` | `x-plus-1` | `none` | how `FX55` and `FX65` advance `I` |
/// | `shift-source` | `vy` | `vx` | the register `8XY6` and `8XYE` shift |
/// | `jump-offset` | `v0` | `vx` | the register `BNNN` adds |
/// | `display-wait` | true | false | the machine waits for vertical blank after drawing |
/// | `clip-sprites` | true | true | the machine clips sprites at the screen edge |
pub fn descriptor() -> ArchitectureDescriptor {
    ArchitectureDescriptor::builder(ARCHITECTURE.name())
        .revision(Revision::new("cosmac-vip", &[]))
        .revision(
            Revision::new("schip-1.1", &["schip"])
                .option("vf-reset", false)
                .option("memory-increment", "none")
                .option("shift-source", "vx")
                .option("jump-offset", "vx")
                .option("display-wait", false),
        )
        .extension(Extension::new("schip").since("schip-1.1"))
        .option(OptionSpec::bool("vf-reset", true))
        .option(OptionSpec::choice(
            "memory-increment",
            &["x-plus-1", "x", "none"],
            "x-plus-1",
        ))
        .option(OptionSpec::choice("shift-source", &["vy", "vx"], "vy"))
        .option(OptionSpec::choice("jump-offset", &["v0", "vx"], "v0"))
        .option(OptionSpec::bool("display-wait", true))
        .option(OptionSpec::bool("clip-sprites", true))
        .endianness(&[Endianness::Big])
        .address_bits(&[12])
        .build()
        .expect("the CHIP-8 descriptor is valid")
}

/// How `FX55` and `FX65` leave `I`.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum MemoryIncrement {
    XPlusOne,
    X,
    None,
}

/// Interpreter behaviours that differ between CHIP-8 implementations.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Quirks {
    pub vf_reset: bool,
    pub memory_increment: MemoryIncrement,
    pub shift_uses_vy: bool,
    pub jump_uses_vx: bool,
    /// For the machine: drawing waits for the next frame.
    pub display_wait: bool,
    /// For the machine: sprites are clipped at the screen edge instead of wrapping.
    pub clip_sprites: bool,
}

impl Quirks {
    fn from_cpu(cpu: &ResolvedCpu) -> Self {
        let choice = |name| cpu.choice_option(name).expect("descriptor option");
        Self {
            vf_reset: cpu.bool_option("vf-reset").expect("descriptor option"),
            memory_increment: match choice("memory-increment") {
                "x-plus-1" => MemoryIncrement::XPlusOne,
                "x" => MemoryIncrement::X,
                _ => MemoryIncrement::None,
            },
            shift_uses_vy: choice("shift-source") == "vy",
            jump_uses_vx: choice("jump-offset") == "vx",
            display_wait: cpu.bool_option("display-wait").expect("descriptor option"),
            clip_sprites: cpu.bool_option("clip-sprites").expect("descriptor option"),
        }
    }
}

/// Requests that the machine carries out. The guest PC stays at the instruction; the
/// machine sets it to [`Service::resume_pc`] or later after handling the request.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Service {
    /// `00E0`.
    Clear,
    /// `DXYN`: draw `n` rows (16x16 when `n` is 0 on SUPER-CHIP) from `I` at `(VX, VY)`
    /// and set `VF` to whether any pixel was erased.
    Draw { x: u8, y: u8, n: u8 },
    /// `EX9E` when `pressed`, `EXA1` otherwise: skip the next instruction when key `VX` is in
    /// that state.
    SkipIfKey { x: u8, pressed: bool },
    /// `FX0A`: wait for a key press and release, then store the key in `VX`.
    WaitKey { x: u8 },
    /// `CXNN`: `VX = random & NN`.
    Random { x: u8, mask: u8 },
    /// SUPER-CHIP `00CN`.
    ScrollDown { n: u8 },
    /// SUPER-CHIP `00FB`.
    ScrollRight,
    /// SUPER-CHIP `00FC`.
    ScrollLeft,
    /// SUPER-CHIP `00FD`.
    Exit,
    /// SUPER-CHIP `00FE`.
    LowResolution,
    /// SUPER-CHIP `00FF`.
    HighResolution,
    /// SUPER-CHIP `FX75`: save `V0`–`VX` to the persistent flag registers.
    SaveFlags { x: u8 },
    /// SUPER-CHIP `FX85`: load `V0`–`VX` from the flag registers.
    LoadFlags { x: u8 },
}

impl Service {
    fn encode(self) -> (u32, u64) {
        match self {
            Self::Clear => (1, 0),
            Self::Draw { x, y, n } => (2, u64::from(x) | u64::from(y) << 8 | u64::from(n) << 16),
            Self::SkipIfKey { x, pressed } => (3, u64::from(x) | u64::from(pressed) << 8),
            Self::WaitKey { x } => (4, u64::from(x)),
            Self::Random { x, mask } => (5, u64::from(x) | u64::from(mask) << 8),
            Self::ScrollDown { n } => (6, u64::from(n)),
            Self::ScrollRight => (7, 0),
            Self::ScrollLeft => (8, 0),
            Self::Exit => (9, 0),
            Self::LowResolution => (10, 0),
            Self::HighResolution => (11, 0),
            Self::SaveFlags { x } => (12, u64::from(x)),
            Self::LoadFlags { x } => (13, u64::from(x)),
        }
    }

    /// Decodes a service exit produced by [`Chip8`].
    pub fn decode(code: u32, data: u64) -> Option<Self> {
        let byte = |shift: u32| (data >> shift) as u8;
        Some(match code {
            1 => Self::Clear,
            2 => Self::Draw {
                x: byte(0),
                y: byte(8),
                n: byte(16),
            },
            3 => Self::SkipIfKey {
                x: byte(0),
                pressed: byte(8) != 0,
            },
            4 => Self::WaitKey { x: byte(0) },
            5 => Self::Random {
                x: byte(0),
                mask: byte(8),
            },
            6 => Self::ScrollDown { n: byte(0) },
            7 => Self::ScrollRight,
            8 => Self::ScrollLeft,
            9 => Self::Exit,
            10 => Self::LowResolution,
            11 => Self::HighResolution,
            12 => Self::SaveFlags { x: byte(0) },
            13 => Self::LoadFlags { x: byte(0) },
            _ => return None,
        })
    }

    /// The PC of the instruction after the service instruction at `pc`.
    pub const fn resume_pc(pc: GuestAddress) -> GuestAddress {
        GuestAddress(pc.0.wrapping_add(2))
    }
}

/// A configuration for another architecture.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct WrongArchitecture(pub &'static str);

impl fmt::Display for WrongArchitecture {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(formatter, "configuration is for `{}`, not chip8", self.0)
    }
}

impl std::error::Error for WrongArchitecture {}

/// The CHIP-8 frontend for one resolved configuration.
#[derive(Clone, Debug)]
pub struct Chip8 {
    target: GuestTarget,
    quirks: Quirks,
    schip: bool,
    revision: String,
    fingerprint: u64,
}

const BYTE: MemoryLayout = MemoryLayout {
    ty: Type::I8,
    alignment: 1,
    endian: Endian::Little,
};

const STACK_ENTRY: MemoryLayout = MemoryLayout {
    ty: Type::I16,
    alignment: 2,
    endian: Endian::Little,
};

/// CHIP-8 addresses wrap at 4 KiB.
const ADDRESS_MASK: u128 = 0x0fff;

fn v(x: u16) -> Register {
    Register::Custom(x)
}

impl Chip8 {
    pub fn new(cpu: &ResolvedCpu) -> Result<Self, WrongArchitecture> {
        if cpu.architecture() != ARCHITECTURE.name() {
            return Err(WrongArchitecture(cpu.architecture()));
        }
        Ok(Self {
            target: GuestTarget::custom(ARCHITECTURE, registers()),
            quirks: Quirks::from_cpu(cpu),
            schip: cpu.has("schip"),
            revision: cpu.revision().to_string(),
            fingerprint: cpu.fingerprint(),
        })
    }

    /// The default COSMAC VIP configuration.
    pub fn cosmac_vip() -> Self {
        let cpu = descriptor()
            .resolve(&CpuConfig::new(ARCHITECTURE.name()))
            .expect("the default configuration resolves");
        Self::new(&cpu).expect("chip8 configuration")
    }

    pub const fn quirks(&self) -> Quirks {
        self.quirks
    }

    /// Whether the SUPER-CHIP instructions decode.
    pub const fn schip(&self) -> bool {
        self.schip
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    /// The fingerprint of the resolved configuration, for translation caches.
    pub const fn fingerprint(&self) -> u64 {
        self.fingerprint
    }

    /// A thread state at [`PROGRAM_START`] with every register zero.
    pub fn new_state(&self) -> CustomState {
        let mut state = CustomState::new(ARCHITECTURE, registers());
        state.pc = GuestAddress(PROGRAM_START);
        state
    }

    fn lift_one(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
    ) -> Result<IrFunction, FrontendError> {
        let mut bytes = [0; 2];
        memory.fetch(pc, &mut bytes).map_err(FrontendError::Fetch)?;
        let opcode = u16::from_be_bytes(bytes);
        let ir = InstructionBuilder::new(self.target.clone(), pc, 2);
        self.lift_opcode(ir, opcode)
    }

    fn lift_opcode(
        &self,
        mut ir: InstructionBuilder,
        opcode: u16,
    ) -> Result<IrFunction, FrontendError> {
        let x = (opcode >> 8) & 0xf;
        let y = (opcode >> 4) & 0xf;
        let n = (opcode & 0xf) as u8;
        let nn = (opcode & 0xff) as u8;
        let nnn = opcode & 0xfff;
        let service = |ir: InstructionBuilder, service: Service| {
            let (code, data) = service.encode();
            ir.finish_service(code, data)
        };
        match opcode >> 12 {
            0x0 => match opcode {
                0x00e0 => service(ir, Service::Clear),
                0x00ee => {
                    let sp = ir.read(v(SP));
                    let one = ir.constant(Type::I8, 1);
                    let sp = ir.int(IntOp::Sub, sp, one);
                    ir.write(v(SP), sp);
                    let address = self.stack_address(&mut ir, sp);
                    let target = ir.load(address, STACK_ENTRY);
                    let target = ir.cast(target, Type::I64);
                    let target = ir.to_address(target);
                    Ok(ir.finish_jump(target))
                }
                0x00c0..=0x00cf if self.schip => service(ir, Service::ScrollDown { n }),
                0x00fb if self.schip => service(ir, Service::ScrollRight),
                0x00fc if self.schip => service(ir, Service::ScrollLeft),
                0x00fd if self.schip => service(ir, Service::Exit),
                0x00fe if self.schip => service(ir, Service::LowResolution),
                0x00ff if self.schip => service(ir, Service::HighResolution),
                // `0NNN` calls COSMAC VIP machine code, which this frontend does not run.
                _ => Err(illegal()),
            },
            0x1 => {
                let target = ir.address(GuestAddress(u64::from(nnn)));
                Ok(ir.finish_jump(target))
            }
            0x2 => {
                let sp = ir.read(v(SP));
                let address = self.stack_address(&mut ir, sp);
                let ret = ir.constant(Type::I16, u128::from(ir.next_pc().0));
                ir.store(address, ret, STACK_ENTRY);
                let one = ir.constant(Type::I8, 1);
                let sp = ir.int(IntOp::Add, sp, one);
                ir.write(v(SP), sp);
                let target = ir.address(GuestAddress(u64::from(nnn)));
                Ok(ir.finish_jump(target))
            }
            0x3 | 0x4 => {
                let vx = ir.read(v(x));
                let value = ir.constant(Type::I8, u128::from(nn));
                let predicate = if opcode >> 12 == 0x3 {
                    IntPredicate::Eq
                } else {
                    IntPredicate::Ne
                };
                let skip = ir.compare(predicate, vx, value);
                Ok(self.skip(ir, skip))
            }
            0x5 | 0x9 if n == 0 => {
                let vx = ir.read(v(x));
                let vy = ir.read(v(y));
                let predicate = if opcode >> 12 == 0x5 {
                    IntPredicate::Eq
                } else {
                    IntPredicate::Ne
                };
                let skip = ir.compare(predicate, vx, vy);
                Ok(self.skip(ir, skip))
            }
            0x6 => {
                let value = ir.constant(Type::I8, u128::from(nn));
                ir.write(v(x), value);
                Ok(ir.finish_next())
            }
            0x7 => {
                let vx = ir.read(v(x));
                let value = ir.constant(Type::I8, u128::from(nn));
                let sum = ir.int(IntOp::Add, vx, value);
                ir.write(v(x), sum);
                Ok(ir.finish_next())
            }
            0x8 => self.lift_alu(ir, x, y, n),
            0xa => {
                let value = ir.constant(Type::I16, u128::from(nnn));
                ir.write(v(I), value);
                Ok(ir.finish_next())
            }
            0xb => {
                let register = if self.quirks.jump_uses_vx { x } else { 0 };
                let offset = ir.read(v(register));
                let offset = ir.cast(offset, Type::I16);
                let base = ir.constant(Type::I16, u128::from(nnn));
                let target = ir.int(IntOp::Add, base, offset);
                let mask = ir.constant(Type::I16, ADDRESS_MASK);
                let target = ir.int(IntOp::And, target, mask);
                let target = ir.cast(target, Type::I64);
                let target = ir.to_address(target);
                Ok(ir.finish_jump(target))
            }
            0xc => service(
                ir,
                Service::Random {
                    x: x as u8,
                    mask: nn,
                },
            ),
            0xd => service(
                ir,
                Service::Draw {
                    x: x as u8,
                    y: y as u8,
                    n,
                },
            ),
            0xe if nn == 0x9e || nn == 0xa1 => service(
                ir,
                Service::SkipIfKey {
                    x: x as u8,
                    pressed: nn == 0x9e,
                },
            ),
            0xf => self.lift_misc(ir, x, nn),
            _ => Err(illegal()),
        }
    }

    /// Skips the next instruction when `condition` holds.
    fn skip(&self, mut ir: InstructionBuilder, condition: ValueId) -> IrFunction {
        let next = ir.next_pc();
        let following = ir.address(GuestAddress(next.0 + 2));
        let next = ir.address(next);
        let target = ir.select(condition, following, next);
        ir.finish_jump(target)
    }

    fn stack_address(&self, ir: &mut InstructionBuilder, sp: ValueId) -> ValueId {
        let sp = ir.cast(sp, Type::I64);
        let two = ir.constant(Type::I64, 2);
        let offset = ir.int(IntOp::Mul, sp, two);
        let base = ir.constant(Type::I64, u128::from(STACK_BASE));
        let address = ir.int(IntOp::Add, base, offset);
        ir.to_address(address)
    }

    /// The guest address of `I + offset`, wrapped to the CHIP-8 address range.
    fn data_address(&self, ir: &mut InstructionBuilder, offset: u16) -> ValueId {
        let i = ir.read(v(I));
        let offset = ir.constant(Type::I16, u128::from(offset));
        let address = ir.int(IntOp::Add, i, offset);
        let mask = ir.constant(Type::I16, ADDRESS_MASK);
        let address = ir.int(IntOp::And, address, mask);
        let address = ir.cast(address, Type::I64);
        ir.to_address(address)
    }

    fn lift_alu(
        &self,
        mut ir: InstructionBuilder,
        x: u16,
        y: u16,
        n: u8,
    ) -> Result<IrFunction, FrontendError> {
        let vx = ir.read(v(x));
        let vy = ir.read(v(y));
        let one = ir.constant(Type::I8, 1);
        let zero = ir.constant(Type::I8, 0);
        // The result is written before the flag, so `VF` holds the flag when X is F.
        let (result, flag) = match n {
            0x0 => (vy, None),
            0x1..=0x3 => {
                let op = [IntOp::Or, IntOp::And, IntOp::Xor][usize::from(n - 1)];
                let result = ir.int(op, vx, vy);
                (result, self.quirks.vf_reset.then_some(zero))
            }
            0x4 => {
                let sum = ir.int(IntOp::Add, vx, vy);
                let carry = ir.compare(IntPredicate::UnsignedLt, sum, vx);
                (sum, Some(ir.select(carry, one, zero)))
            }
            0x5 | 0x7 => {
                let (a, b) = if n == 0x5 { (vx, vy) } else { (vy, vx) };
                let difference = ir.int(IntOp::Sub, a, b);
                let borrow = ir.compare(IntPredicate::UnsignedLt, a, b);
                (difference, Some(ir.select(borrow, zero, one)))
            }
            0x6 | 0xe => {
                let source = if self.quirks.shift_uses_vy { vy } else { vx };
                let (op, bit) = if n == 0x6 {
                    (ShiftOp::LogicalRight, 0)
                } else {
                    (ShiftOp::Left, 7)
                };
                let shifted = ir.shift(op, source, one, ShiftCount::ModuloWidth);
                let bit = ir.constant(Type::I8, bit);
                let out = ir.shift(ShiftOp::LogicalRight, source, bit, ShiftCount::ModuloWidth);
                let out = ir.int(IntOp::And, out, one);
                (shifted, Some(out))
            }
            _ => return Err(illegal()),
        };
        ir.write(v(x), result);
        if let Some(flag) = flag {
            ir.write(v(0xf), flag);
        }
        Ok(ir.finish_next())
    }

    fn lift_misc(
        &self,
        mut ir: InstructionBuilder,
        x: u16,
        nn: u8,
    ) -> Result<IrFunction, FrontendError> {
        match nn {
            0x07 => {
                let timer = ir.read(v(DT));
                ir.write(v(x), timer);
            }
            0x0a => {
                let (code, data) = Service::WaitKey { x: x as u8 }.encode();
                return ir.finish_service(code, data);
            }
            0x15 | 0x18 => {
                let value = ir.read(v(x));
                ir.write(v(if nn == 0x15 { DT } else { ST }), value);
            }
            0x1e => {
                let i = ir.read(v(I));
                let vx = ir.read(v(x));
                let vx = ir.cast(vx, Type::I16);
                let sum = ir.int(IntOp::Add, i, vx);
                ir.write(v(I), sum);
            }
            0x29 | 0x30 => {
                let (base, size) = if nn == 0x29 {
                    (FONT_BASE, 5)
                } else if self.schip {
                    (BIG_FONT_BASE, 10)
                } else {
                    return Err(illegal());
                };
                let vx = ir.read(v(x));
                let digit = ir.constant(Type::I8, 0xf);
                let digit = ir.int(IntOp::And, vx, digit);
                let digit = ir.cast(digit, Type::I16);
                let size = ir.constant(Type::I16, size);
                let offset = ir.int(IntOp::Mul, digit, size);
                let base = ir.constant(Type::I16, u128::from(base));
                let address = ir.int(IntOp::Add, base, offset);
                ir.write(v(I), address);
            }
            0x33 => {
                // IR division is defined on 64-bit integers.
                let vx = ir.read(v(x));
                let vx = ir.cast(vx, Type::I64);
                let hundred = ir.constant(Type::I64, 100);
                let ten = ir.constant(Type::I64, 10);
                let hundreds = ir.int(IntOp::DivUnsigned, vx, hundred);
                let tens_total = ir.int(IntOp::DivUnsigned, vx, ten);
                let tens_hundreds = ir.int(IntOp::Mul, hundreds, ten);
                let tens = ir.int(IntOp::Sub, tens_total, tens_hundreds);
                let ones_tens = ir.int(IntOp::Mul, tens_total, ten);
                let ones = ir.int(IntOp::Sub, vx, ones_tens);
                for (offset, digit) in [hundreds, tens, ones].into_iter().enumerate() {
                    let digit = ir.cast(digit, Type::I8);
                    let address = self.data_address(&mut ir, offset as u16);
                    ir.store(address, digit, BYTE);
                }
            }
            0x55 | 0x65 => {
                for register in 0..=x {
                    let address = self.data_address(&mut ir, register);
                    if nn == 0x55 {
                        let value = ir.read(v(register));
                        ir.store(address, value, BYTE);
                    } else {
                        let value = ir.load(address, BYTE);
                        ir.write(v(register), value);
                    }
                }
                let advance = match self.quirks.memory_increment {
                    MemoryIncrement::XPlusOne => Some(x + 1),
                    MemoryIncrement::X => Some(x),
                    MemoryIncrement::None => None,
                };
                if let Some(advance) = advance {
                    let i = ir.read(v(I));
                    let advance = ir.constant(Type::I16, u128::from(advance));
                    let i = ir.int(IntOp::Add, i, advance);
                    ir.write(v(I), i);
                }
            }
            0x75 | 0x85 if self.schip => {
                let x = x as u8;
                let service = if nn == 0x75 {
                    Service::SaveFlags { x }
                } else {
                    Service::LoadFlags { x }
                };
                let (code, data) = service.encode();
                return ir.finish_service(code, data);
            }
            _ => return Err(illegal()),
        }
        Ok(ir.finish_next())
    }
}

fn illegal() -> FrontendError {
    FrontendError::Fault {
        class: FaultClass::IllegalInstruction,
        access: None,
    }
}

impl GuestFrontend for Chip8 {
    fn target(&self) -> &GuestTarget {
        &self.target
    }

    /// Translations depend on the quirks, so they are keyed by the configuration.
    fn translation_key(&self) -> u64 {
        self.fingerprint
    }

    fn lift(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: GuestAddress,
        max_instructions: u32,
    ) -> Result<IrFunction, FrontendError> {
        lift_straight_line(pc, max_instructions, |pc| self.lift_one(memory, pc))
    }
}

#[cfg(test)]
mod tests;
