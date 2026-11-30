//! Exits for timers, supervisor calls and pointer authentication, and thread pointers.

use super::*;

#[test]
fn generic_timer_reads_exit_without_changing_guest_state() {
    use bifrost_runtime::core::Arm64CounterRegister;

    for (word, register, rt) in [
        (0xd53b_e007, Arm64CounterRegister::Frequency, 7),
        (0xd53b_e020, Arm64CounterRegister::PhysicalCount, 0),
        (0xd53b_e05f, Arm64CounterRegister::VirtualCount, 31),
    ] {
        let (mut memory, mut thread) = memory_and_thread(&[word], Protection::ReadWrite);
        let previous = thread.cpu.clone();
        let expected = ExitReason::Arm64ReadCounter {
            pc: CODE,
            register,
            rt,
        };
        let observed = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .step(&mut thread)
            .unwrap();
        assert_eq!(observed, expected);
        assert_eq!(thread.cpu, previous);
        assert!(thread.pending_fault.is_none());

        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            let observed = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .step(&mut thread)
                .unwrap();
            assert_eq!(observed, expected);
            assert_eq!(thread.cpu, previous);
            assert!(thread.pending_fault.is_none());
        }
    }
}

#[test]
fn supervisor_call_exits_without_changing_guest_state() {
    const IMMEDIATE: u16 = 0x8123;
    let call = 0xd400_0001 | (u32::from(IMMEDIATE) << 5);
    let (mut memory, mut thread) = memory_and_thread(&[call], Protection::ReadWrite);
    let previous = thread.cpu.clone();
    let expected = ExitReason::Arm64SupervisorCall {
        pc: CODE,
        immediate: IMMEDIATE,
    };
    let mut trace = Trace::default();
    let budget = ExecutionBudget { instructions: 1 };
    let observed = RawInterpreter::new(&target(), &mut memory, &mut trace)
        .unwrap()
        .run(&mut thread, budget)
        .unwrap();
    assert_eq!(observed, expected);
    assert_eq!(thread.cpu, previous);
    assert!(thread.pending_fault.is_none());
    assert_eq!(
        trace.0,
        [TraceEvent::Step {
            thread: thread.id,
            pc: CODE
        }]
    );

    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut jit_trace = Trace::default();
        let observed = RawJit::new(&target(), &mut memory, &mut jit_trace, SystemJitMemory)
            .unwrap()
            .run(&mut thread, budget)
            .unwrap();
        assert_eq!(observed, expected);
        assert_eq!(thread.cpu, previous);
        assert!(thread.pending_fault.is_none());
        assert_eq!(jit_trace.0, trace.0);
    }
}

#[test]
fn pointer_authentication_exits_before_modifying_guest_registers() {
    use bifrost_runtime::core::{
        Arm64PointerAction, Arm64PointerAuth, Arm64PointerKey, Arm64PointerModifier,
    };

    let code = [0xdac1_01f0]; // pacia x16, x15
    let (mut memory, mut thread) = memory_and_thread(&code, Protection::ReadWrite);
    let original = thread.clone();
    let expected = ExitReason::Arm64PointerAuth {
        pc: CODE,
        operation: Arm64PointerAuth {
            action: Arm64PointerAction::Sign,
            key: Arm64PointerKey::InstructionA,
            pointer_register: 16,
            modifier: Arm64PointerModifier::Register(15),
        },
    };
    let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .step(&mut thread)
        .unwrap();
    assert_eq!(exit, expected);
    assert_eq!(thread, original);
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let exit = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
            .unwrap()
            .step(&mut thread)
            .unwrap();
        assert_eq!(exit, expected);
        assert_eq!(thread, original);
    }
}

#[test]
fn thread_pointer_instructions_keep_the_read_only_pointer_separate() {
    let (mut memory, mut thread) = memory_and_thread(
        &[0xd51b_d041, 0xd53b_d042, 0xd53b_d063, 0xd51b_d061],
        Protection::ReadWrite,
    );
    let CpuState::AArch64(cpu) = &mut thread.cpu else {
        unreachable!()
    };
    cpu.tpidrro_el0 = Addr(0x1234_5678);
    let original = thread.clone();
    let budget = ExecutionBudget { instructions: 4 };
    let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .run(&mut thread, budget)
        .unwrap();
    assert!(
        matches!(exit, ExitReason::Fault(fault) if fault.class == FaultClass::IllegalInstruction && fault.pc == Addr(CODE.0 + 12))
    );
    assert_eq!(state(&thread).x[2..4], [DATA.0, 0x1234_5678]);
    assert_eq!(state(&thread).tpidr_el0, DATA);
    assert_eq!(state(&thread).tpidrro_el0, Addr(0x1234_5678));
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        let mut jitted = original;
        let actual = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
            .unwrap()
            .run(&mut jitted, budget)
            .unwrap();
        assert_eq!(actual, exit);
        assert_eq!(jitted, thread);
    }
}
