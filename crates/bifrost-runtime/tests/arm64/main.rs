#![cfg(all(feature = "guest-aarch64", feature = "interp"))]

mod integer;
#[cfg(all(
    feature = "jit-cranelift",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    any(target_os = "linux", target_os = "windows")
))]
mod jit;
mod memory;
mod simd;
mod system;

use bifrost_runtime::{
    core::{
        AbiId, AccessKind, Arm64State, CpuFeature, CpuState, FaultClass, GuestAddress as Addr,
        GuestIsa, GuestOs, GuestTarget, GuestThread, GuestThreadId, TraceEvent, TraceSink,
    },
    memory::{AddressSpace, GuestMemory, GuestMemoryRead, Protection},
    raw::{ExecutionBudget, ExecutionError, Executor, ExitReason, RawInterpreter},
};

use bifrost_testkit::arm64::{MOVE_ADD_AND_CALL, MOVE_ADD_AND_CALL_STEPS, bytes};

const CODE: Addr = Addr(0x1000);

const DATA: Addr = Addr(0x2000);

fn target() -> GuestTarget {
    GuestTarget::new(
        GuestIsa::AArch64,
        GuestOs::None,
        AbiId::Bare,
        Default::default(),
    )
    .unwrap()
}

fn memory_and_thread(words: &[u32], data: Protection) -> (AddressSpace, GuestThread) {
    let mut memory = AddressSpace::new(4096, 2).unwrap();
    memory.map(CODE, 4096, Protection::ReadWrite).unwrap();
    memory.write(CODE, &bytes(words)).unwrap();
    memory.protect(CODE, 4096, Protection::ReadExecute).unwrap();
    memory.map(DATA, 4096, data).unwrap();
    let mut state = Arm64State {
        pc: CODE,
        sp: Addr(0x3000),
        ..Default::default()
    };
    state.x[1] = DATA.0;
    (
        memory,
        GuestThread {
            id: GuestThreadId(1),
            cpu: CpuState::AArch64(Box::new(state)),
            pending_fault: None,
        },
    )
}

#[derive(Default)]
struct Trace(Vec<TraceEvent>);

impl TraceSink for Trace {
    fn record(&mut self, event: TraceEvent) {
        self.0.push(event);
    }
}

fn state(thread: &GuestThread) -> &Arm64State {
    let CpuState::AArch64(state) = &thread.cpu else {
        panic!("ARM64 fixture state");
    };
    state
}
