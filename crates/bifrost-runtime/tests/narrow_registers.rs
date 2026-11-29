//! Custom registers narrower than their IR type keep only their declared bits, including
//! when compiled code reads one back within the block that wrote it.
#![cfg(feature = "interp")]

use bifrost_runtime::{
    core::{
        ArchitectureId, CpuState, CustomState, GuestAddress as Addr, GuestMemoryRead, GuestTarget,
        GuestThread, GuestThreadId, RegisterLayout, RegisterSpec,
    },
    ir::{
        FrontendError, GuestFrontend, InstructionBuilder, IntOp, IrFunction, Register, Type,
        lift_straight_line,
    },
    memory::{AddressSpace, GuestMemory, Protection},
    raw::{ExecutionBudget, Executor, ExitReason, RawInterpreter},
};

const NARROW: ArchitectureId = ArchitectureId("bifrost.test.narrow");
const NIBBLE: Register = Register::Custom(0);
const WIDE: Register = Register::Custom(1);
const CODE: Addr = Addr(0x1000);

/// `01 nn` writes `nn` to the 4-bit register, `02 00` copies it plus zero to the 8-bit one,
/// and `ff 00` requests a service.
struct Narrow {
    target: GuestTarget,
}

impl Narrow {
    fn new() -> Self {
        let layout = RegisterLayout::new(
            vec![
                RegisterSpec::integer("nibble", 4),
                RegisterSpec::integer("wide", 8),
            ],
            None,
        )
        .unwrap();
        Self {
            target: GuestTarget::custom(NARROW, layout),
        }
    }

    fn lift_one(
        &self,
        memory: &dyn GuestMemoryRead,
        pc: Addr,
    ) -> Result<IrFunction, FrontendError> {
        let mut bytes = [0; 2];
        memory.fetch(pc, &mut bytes).map_err(FrontendError::Fetch)?;
        let mut ir = InstructionBuilder::new(self.target.clone(), pc, 2);
        match bytes[0] {
            0x01 => {
                let value = ir.constant(Type::I8, u128::from(bytes[1]));
                ir.write(NIBBLE, value);
                Ok(ir.finish_next())
            }
            0x02 => {
                let nibble = ir.read(NIBBLE);
                // Adding a zero that is not a constant keeps the read from being folded away.
                let wide = ir.read(WIDE);
                let zero = ir.int(IntOp::Xor, wide, wide);
                let sum = ir.int(IntOp::Add, nibble, zero);
                ir.write(WIDE, sum);
                Ok(ir.finish_next())
            }
            0xff => ir.finish_service(1, 0),
            _ => Err(FrontendError::Other("undefined opcode".into())),
        }
    }
}

impl GuestFrontend for Narrow {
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

const PROGRAM: [u8; 6] = [0x01, 0xab, 0x02, 0x00, 0xff, 0x00];

fn memory() -> AddressSpace {
    let mut memory = AddressSpace::new(4096, 1).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory.write(CODE, &PROGRAM).unwrap();
    memory.protect(CODE, 4096, Protection::ReadExecute).unwrap();
    memory
}

fn thread(frontend: &Narrow) -> GuestThread {
    let mut state = CustomState::new(NARROW, frontend.target.register_layout().unwrap().clone());
    state.pc = CODE;
    GuestThread {
        id: GuestThreadId(1),
        cpu: CpuState::Custom(Box::new(state)),
        pending_fault: None,
    }
}

fn registers(thread: &GuestThread) -> (u128, u128) {
    let CpuState::Custom(state) = &thread.cpu else {
        unreachable!()
    };
    (state.get(0).unwrap(), state.get(1).unwrap())
}

fn check(executor: &mut dyn Executor<Error = bifrost_runtime::raw::ExecutionError>) {
    let frontend = Narrow::new();
    let mut guest = thread(&frontend);
    let budget = ExecutionBudget { instructions: 10 };
    let exit = executor.run(&mut guest, budget).unwrap();
    assert!(
        matches!(exit, ExitReason::Service { code: 1, .. }),
        "{exit:?}"
    );
    // The 4-bit register holds 0xb, and the copy sees 0xb, not 0xab.
    assert_eq!(registers(&guest), (0xb, 0xb));
}

#[test]
fn interpreter_keeps_declared_bits() {
    let frontend = Narrow::new();
    let mut trace = ();
    let mut ram = memory();
    let mut interpreter = RawInterpreter::with_frontend(&frontend, &mut ram, &mut trace);
    check(&mut interpreter);
}

#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
#[test]
fn compiled_code_keeps_declared_bits() {
    use bifrost_runtime::raw::{RawJit, SystemJitMemory};
    let frontend = Narrow::new();
    let mut trace = ();
    let mut ram = memory();
    let mut jit = RawJit::with_frontend(&frontend, &mut ram, &mut trace, SystemJitMemory).unwrap();
    check(&mut jit);
}
