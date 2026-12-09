//! Agreement between the interpreter and the Cranelift backend.

use super::*;

#[test]
fn arm64_jit_agrees_on_guest_state_faults_and_trace() {
    use bifrost_runtime::raw::{RawJit, SystemJitMemory};

    for (program, count, protection, return_address) in [
        (
            &MOVE_ADD_AND_CALL[..],
            MOVE_ADD_AND_CALL_STEPS,
            Protection::ReadWrite,
            0,
        ),
        (&[0xf900_0420][..], 1, Protection::Read, 0),
        (&[0xf940_0420][..], 1, Protection::Guard, 0),
        (&[0x0000_0000][..], 1, Protection::ReadWrite, 0),
        (&[0xd65f_03c0][..], 2, Protection::ReadWrite, CODE.0 + 1),
        (&[0xd65f_03c0][..], 2, Protection::ReadWrite, 0x6000),
    ] {
        let (mut interpreted_memory, mut interpreted_thread) =
            memory_and_thread(program, protection);
        if let CpuState::AArch64(cpu) = &mut interpreted_thread.cpu {
            cpu.x[30] = return_address;
        }
        let mut jitted_thread = interpreted_thread.clone();
        let mut jitted_memory = memory_and_thread(program, protection).0;
        let mut jitted_trace = Trace::default();
        let mut interpreted_trace = Trace::default();
        let budget = ExecutionBudget {
            instructions: count,
        };
        let expected =
            RawInterpreter::new(&target(), &mut interpreted_memory, &mut interpreted_trace)
                .unwrap()
                .run(&mut interpreted_thread, budget)
                .unwrap();
        let actual = RawJit::new(
            &target(),
            &mut jitted_memory,
            &mut jitted_trace,
            SystemJitMemory,
        )
        .unwrap()
        .run(&mut jitted_thread, budget)
        .unwrap();
        assert_eq!(actual, expected);
        assert_eq!(jitted_thread, interpreted_thread);
        assert_eq!(jitted_trace.0, interpreted_trace.0);
        if protection == Protection::ReadWrite {
            let (mut expected, mut actual) = ([0; 16], [0; 16]);
            interpreted_memory.read(DATA, &mut expected).unwrap();
            jitted_memory.read(DATA, &mut actual).unwrap();
            assert_eq!(actual, expected);
        }
    }

    let (mut memory, mut thread) = memory_and_thread(&[0xd400_0002], Protection::ReadWrite);
    let before = thread.clone();
    let error = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
        .unwrap()
        .step(&mut thread)
        .unwrap_err();
    assert!(matches!(
        error,
        ExecutionError::Arm64Lift(bifrost_lifter_arm64::LiftError::UnsupportedInstruction {
            pc: CODE,
            word: 0xd400_0002,
            ..
        })
    ));
    assert_eq!(thread, before);
}

#[test]
fn arm64_cache_checks_all_code_page_generations() {
    use bifrost_runtime::raw::{RawJit, SystemJitMemory};

    let mut memory = AddressSpace::new(2, 2).unwrap();
    memory.map(CODE, 4, Protection::ReadWrite).unwrap();
    memory.write(CODE, &0xd280_0020_u32.to_le_bytes()).unwrap(); // MOVZ X0,#1
    memory.protect(CODE, 4, Protection::Execute).unwrap();
    let second_page = Addr(CODE.0 + 2);
    let mut trace = ();
    let mut jit = RawJit::new(&target(), &mut memory, &mut trace, SystemJitMemory).unwrap();
    let mut thread = memory_and_thread(&[], Protection::None).1;
    for _ in 0..2 {
        thread.cpu.set_pc(CODE);
        assert_eq!(
            jit.step(&mut thread).unwrap(),
            ExitReason::Dispatch(Addr(CODE.0 + 4))
        );
        assert_eq!(state(&thread).x[0], 1);
    }
    assert_eq!(jit.cache_stats().hits, 1);
    jit.memory_mut()
        .protect(second_page, 2, Protection::ReadWrite)
        .unwrap();
    jit.memory_mut()
        .write(second_page, &0x9280_u16.to_le_bytes())
        .unwrap(); // MOVN X0,#1
    jit.memory_mut()
        .protect(second_page, 2, Protection::Execute)
        .unwrap();
    thread.cpu.set_pc(CODE);
    assert_eq!(
        jit.step(&mut thread).unwrap(),
        ExitReason::Dispatch(Addr(CODE.0 + 4))
    );
    assert_eq!(state(&thread).x[0], u64::MAX - 1);
    assert_eq!(jit.cache_stats().misses, 2);
}
