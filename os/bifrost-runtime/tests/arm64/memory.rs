//! Scalar, indexed, atomic and paired memory accesses and their faults.

use super::*;

#[test]
fn reports_precise_fetch_and_data_faults_and_rejects_unsupported_instructions() {
    let (mut memory, mut thread) = memory_and_thread(&[0xf940_0420], Protection::Guard);
    let previous = thread.cpu.clone();
    let ExitReason::Fault(fault) = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .step(&mut thread)
        .unwrap()
    else {
        panic!("expected guarded read");
    };
    assert_eq!(fault.pc, CODE);
    assert_eq!(fault.class, FaultClass::Guard);
    assert_eq!(
        fault.memory_access,
        Some((Addr(DATA.0 + 8), AccessKind::Read))
    );
    assert_eq!(thread.cpu, previous);

    let (mut memory, mut thread) = memory_and_thread(&[0xd400_0002], Protection::ReadWrite);
    let error = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .step(&mut thread)
        .unwrap_err();
    assert!(matches!(
        error,
        ExecutionError::Arm64Lift(bifrost_lifter_arm64::LiftError::UnsupportedInstruction {
            pc: Addr(0x1000),
            word: 0xd400_0002,
            ..
        })
    ));
    assert!(thread.pending_fault.is_none());
    thread.cpu.set_pc(Addr(CODE.0 + 1));
    let ExitReason::Fault(fault) = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .step(&mut thread)
        .unwrap()
    else {
        panic!("expected unaligned fetch");
    };
    assert_eq!(fault.class, FaultClass::Alignment);
    assert_eq!(fault.pc, Addr(CODE.0 + 1));
    assert_eq!(fault.memory_access, Some((fault.pc, AccessKind::Execute)));
}

#[test]
fn signed_immediate_loads_extend_to_the_destination_width() {
    let words = [
        0x3980_0020, // ldrsb x0,[x1]
        0x79c0_0422, // ldrsh w2,[x1,#2]
        0xb980_0423, // ldrsw x3,[x1,#4]
        0x78c0_3024, // ldursh w4,[x1,#3]
    ];
    let execute = |#[allow(unused_variables)] jit: bool| {
        let (mut memory, mut thread) = memory_and_thread(&words, Protection::ReadWrite);
        memory
            .write(DATA, &[0xfd, 0, 0xfd, 0xff, 0xfc, 0xff, 0xff, 0xff])
            .unwrap();
        let budget = ExecutionBudget {
            instructions: words.len() as u64,
        };
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        if jit {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            let stop = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .run(&mut thread, budget)
                .unwrap();
            assert_eq!(stop, ExitReason::BudgetExhausted);
            return thread;
        }
        let stop = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .run(&mut thread, budget)
            .unwrap();
        assert_eq!(stop, ExitReason::BudgetExhausted);
        thread
    };
    let thread = execute(false);
    assert_eq!(
        state(&thread).x[..5],
        [u64::MAX - 2, DATA.0, 0xffff_fffd, u64::MAX - 3, 0xffff_fcff]
    );
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    assert_eq!(execute(true).cpu, thread.cpu);
}

#[test]
fn scalar_memory_access_preserves_adjacent_bytes_and_zero_extends_loads() {
    check_memory_access([0x3900_0420, 0x3940_0422], DATA.0, 1, &[0xab]); // strb/ldrb [x1,#1]
    check_memory_access([0x381f_f020, 0x385f_f022], DATA.0 + 2, 1, &[0xab]); // sturb/ldurb [x1,#-1]
    check_memory_access([0x7900_0420, 0x7940_0422], DATA.0, 2, &[0xab, 0xef]); // strh/ldrh [x1,#2]
    check_memory_access([0x781f_f020, 0x785f_f022], DATA.0 + 2, 1, &[0xab, 0xef]); // sturh/ldurh [x1,#-1]
    check_memory_access([0x089f_fc20, 0x38bf_c022], DATA.0, 0, &[0xab]); // stlrb/ldaprb
    check_memory_access([0x489f_fc20, 0x78bf_c022], DATA.0, 0, &[0xab, 0xef]); // stlrh/ldaprh
    check_memory_access(
        [0xb900_0420, 0xb940_0422],
        DATA.0,
        4,
        &[0xab, 0xef, 0xcd, 0x89],
    ); // str/ldr [x1,#4]
    check_memory_access(
        [0xb81f_f020, 0xb85f_f022],
        DATA.0 + 2,
        1,
        &[0xab, 0xef, 0xcd, 0x89],
    ); // stur/ldur [x1,#-1]
    check_memory_access(
        [0xf81f_f020, 0xf85f_f022],
        DATA.0 + 1,
        0,
        &[0xab, 0xef, 0xcd, 0x89, 0x78, 0x56, 0x34, 0x12],
    ); // stur/ldur X registers [x1,#-1]
    check_memory_access(
        [0xb800_4c20, 0xb85f_c422],
        DATA.0,
        4,
        &[0xab, 0xef, 0xcd, 0x89],
    ); // str [x1,#4]!; ldr [x1],#-4
    check_memory_access(
        [0xf800_8c20, 0xf85f_8422],
        DATA.0 - 7,
        1,
        &[0xab, 0xef, 0xcd, 0x89, 0x78, 0x56, 0x34, 0x12],
    ); // str [x1,#8]!; ldr [x1],#-8
}

#[test]
fn register_offsets_extend_and_scale_before_the_memory_access() {
    check_memory_access(
        [0xb823_5820, 0xb863_5822],
        DATA.0,
        4,
        &[0xab, 0xef, 0xcd, 0x89],
    );
    check_memory_access([0x3824_c820, 0x3864_c822], DATA.0 + 2, 1, &[0xab]);
    check_memory_access(
        [0xf825_6820, 0xf865_6822],
        DATA.0,
        1,
        &[0xab, 0xef, 0xcd, 0x89, 0x78, 0x56, 0x34, 0x12],
    );
    check_memory_access([0x7825_7820, 0x7865_7822], DATA.0, 2, &[0xab, 0xef]);
    check_memory_access_result(
        [0x7825_7820, 0x78e5_7822],
        DATA.0,
        2,
        &[0xab, 0xef],
        0xffff_efab,
    );
    check_memory_access_result(
        [0x3824_c820, 0x38a4_c822],
        DATA.0 + 2,
        1,
        &[0xab],
        0xffff_ffff_ffff_ffab,
    );
    check_memory_access_result(
        [0xb823_5820, 0xb8a3_5822],
        DATA.0,
        4,
        &[0xab, 0xef, 0xcd, 0x89],
        0xffff_ffff_89cd_efab,
    );
}

fn check_memory_access(code: [u32; 2], base: u64, offset: usize, expected_bytes: &[u8]) {
    let mut loaded = [0; 8];
    loaded[..expected_bytes.len()].copy_from_slice(expected_bytes);
    check_memory_access_result(
        code,
        base,
        offset,
        expected_bytes,
        u64::from_le_bytes(loaded),
    );
}

fn check_memory_access_result(
    code: [u32; 2],
    base: u64,
    offset: usize,
    expected_bytes: &[u8],
    loaded: u64,
) {
    let (mut memory, mut thread) = memory_and_thread(&code, Protection::ReadWrite);
    let initial = [1, 2, 3, 4, 5, 6, 7, 8, 9];
    let mut expected = initial;
    expected[offset..offset + expected_bytes.len()].copy_from_slice(expected_bytes);
    memory.write(DATA, &initial).unwrap();
    let CpuState::AArch64(cpu) = &mut thread.cpu else {
        unreachable!()
    };
    cpu.x[0] = 0x1234_5678_89cd_efab;
    cpu.x[1] = base;
    cpu.x[2] = u64::MAX;
    cpu.x[3] = 0xfedc_ba98_0000_0001;
    cpu.x[4] = 0x1234_abcd_ffff_ffff;
    cpu.x[5] = 1;
    let original = thread.clone();
    let budget = ExecutionBudget { instructions: 2 };
    let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .run(&mut thread, budget)
        .unwrap();
    assert_eq!(exit, ExitReason::BudgetExhausted);
    let mut bytes = [0; 9];
    memory.read(DATA, &mut bytes).unwrap();
    assert_eq!(bytes, expected);
    assert_eq!(state(&thread).x[2], loaded);
    assert_eq!(state(&thread).x[1], base);
    assert_eq!(state(&thread).x[0], state(&original).x[0]);

    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        memory.write(DATA, &initial).unwrap();
        let mut jitted = original;
        let actual = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
            .unwrap()
            .run(&mut jitted, budget)
            .unwrap();
        assert_eq!(actual, exit);
        assert_eq!(jitted, thread);
        memory.read(DATA, &mut bytes).unwrap();
        assert_eq!(bytes, expected);
    }
}

#[test]
fn indexed_memory_faults_leave_the_base_and_destination_intact() {
    for (word, base) in [
        (0xf800_8c20, DATA.0 + 4096 - 8),
        (0xf85f_8422, DATA.0 + 4096),
        (0x3840_1422, DATA.0 + 4096), // ldrb w2, [x1], #1
        (0x7800_2c20, DATA.0 + 4094), // strh w0, [x1, #2]!
    ] {
        let (mut memory, mut thread) = memory_and_thread(&[word], Protection::ReadWrite);
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.x[1] = base;
        cpu.x[2] = u64::MAX;
        let original = thread.clone();
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .step(&mut thread)
            .unwrap();
        assert!(
            matches!(exit, ExitReason::Fault(fault) if fault.class == FaultClass::Unmapped && fault.pc == CODE)
        );
        assert_eq!(thread.cpu, original.cpu);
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
                .step(&mut jitted)
                .unwrap();
            assert_eq!(actual, exit);
            assert_eq!(jitted, thread);
        }
    }
}

#[test]
fn compare_exchange_returns_the_old_value_and_faults_before_writeback() {
    for (expected, alignment, protection, changed) in [
        (7, 0, Protection::ReadWrite, true),
        (9, 0, Protection::ReadWrite, false),
        (7, 0, Protection::Read, false),
        (7, 1, Protection::ReadWrite, false),
    ] {
        let (mut memory, mut thread) = memory_and_thread(&[0x88e1_7c02], Protection::ReadWrite);
        memory.write(DATA, &7u32.to_le_bytes()).unwrap();
        memory.protect(DATA, 4096, protection).unwrap();
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.x[0] = DATA.0 + alignment;
        cpu.x[1] = (1 << 40) | expected;
        cpu.x[2] = 42;
        let original = thread.clone();
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .step(&mut thread)
            .unwrap();
        let check = |exit, actual: &GuestThread, memory: &AddressSpace| {
            let mut bytes = [0; 4];
            memory.read(DATA, &mut bytes).unwrap();
            assert_eq!(u32::from_le_bytes(bytes), if changed { 42 } else { 7 });
            let fault = match (alignment, protection) {
                (1, _) => Some(FaultClass::Alignment),
                (_, Protection::Read) => Some(FaultClass::Protection),
                _ => None,
            };
            if let Some(class) = fault {
                assert!(
                    matches!(exit, ExitReason::Fault(fault) if fault.class == class && fault.pc == CODE)
                );
                assert_eq!(actual.cpu, original.cpu);
            } else {
                assert_eq!(exit, ExitReason::Dispatch(Addr(CODE.0 + 4)));
                assert_eq!(state(actual).x[1], 7);
            }
        };
        check(exit, &thread, &memory);
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            if changed {
                memory.write(DATA, &7u32.to_le_bytes()).unwrap();
            }
            let mut jitted = original.clone();
            let actual = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .step(&mut jitted)
                .unwrap();
            check(actual, &jitted, &memory);
            assert_eq!(actual, exit);
            assert_eq!(jitted, thread);
        }
    }
}

#[test]
fn atomic_add_returns_the_old_value_and_wraps_at_the_access_width() {
    check_atomic_update(0xb8e1_0002, u64::from(u32::MAX), 1);
}

#[test]
fn atomic_clear_returns_the_old_value_and_only_clears_selected_bits() {
    check_atomic_update(0xb8e1_1002, u64::from(u32::MAX), u64::from(u32::MAX - 2));
}

#[test]
fn atomic_set_returns_the_old_value_and_only_sets_selected_bits() {
    check_atomic_update(0xb8e1_3002, 0x81, 0x83);
}

#[test]
fn atomic_swap_returns_the_old_value_and_preserves_adjacent_bytes() {
    check_atomic_update(0x38a1_8002, 0xab, 2); // swpab w1, w2, [x0]
    check_atomic_update(0xf8e1_8002, 0x1234_5678_9abc_def0, 2); // swpal x1, x2, [x0]
}

fn check_atomic_update(word: u32, initial_word: u64, expected_word: u64) {
    let (mut memory, mut thread) = memory_and_thread(&[word], Protection::ReadWrite);
    let width = 1 << (word >> 30);
    let mut initial = [0x66; 9];
    initial[..width].copy_from_slice(&initial_word.to_le_bytes()[..width]);
    memory.write(DATA, &initial).unwrap();
    let CpuState::AArch64(cpu) = &mut thread.cpu else {
        unreachable!()
    };
    cpu.x[0] = DATA.0;
    cpu.x[1] = 2;
    cpu.x[2] = u64::MAX;
    let original = thread.clone();
    let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .step(&mut thread)
        .unwrap();
    let check = |thread: &GuestThread, memory: &AddressSpace| {
        assert_eq!(state(thread).x[1..3], [2, initial_word]);
        let mut bytes = [0; 9];
        memory.read(DATA, &mut bytes).unwrap();
        assert_eq!(bytes[..width], expected_word.to_le_bytes()[..width]);
        assert_eq!(bytes[width..], initial[width..]);
    };
    assert_eq!(exit, ExitReason::Dispatch(Addr(CODE.0 + 4)));
    check(&thread, &memory);
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    {
        use bifrost_runtime::raw::{RawJit, SystemJitMemory};
        memory.write(DATA, &initial).unwrap();
        let mut jitted = original;
        let actual = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
            .unwrap()
            .step(&mut jitted)
            .unwrap();
        assert_eq!(actual, exit);
        assert_eq!(jitted, thread);
        check(&jitted, &memory);
    }
}

#[test]
fn register_pairs_transfer_contiguous_values_and_guard_the_whole_span() {
    check_register_pair([0x293f_8820, 0x297f_9023], 4, false);
    check_register_pair([0xa93f_8820, 0xa97f_9023], 8, false);
    check_register_pair([0x29bf_8820, 0x28c0_9023], 4, true);
    check_register_pair([0xa9bf_8820, 0xa8c0_9023], 8, true);
}

#[test]
fn stack_relative_memory_checks_sp_alignment_before_access() {
    for (code, sp, expected_access) in [
        (&[0xa901_0be0, 0xa941_13e3][..], DATA, None), // stp/ldp [sp,#16]
        (
            &[0xa901_0be0][..],
            Addr(DATA.0 + 8),
            Some(AccessKind::Write),
        ),
        (&[0xf940_07e3][..], Addr(DATA.0 + 8), Some(AccessKind::Read)), // ldr [sp,#8]
    ] {
        let (mut memory, mut thread) = memory_and_thread(code, Protection::ReadWrite);
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.sp = sp;
        cpu.x[0] = 42;
        cpu.x[2] = 43;
        let original = thread.clone();
        let budget = ExecutionBudget {
            instructions: code.len() as u64,
        };
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .run(&mut thread, budget)
            .unwrap();
        if let Some(access) = expected_access {
            let ExitReason::Fault(fault) = exit else {
                panic!("expected stack-pointer alignment fault")
            };
            assert_eq!(fault.class, FaultClass::Alignment);
            assert_eq!(fault.memory_access, Some((sp, access)));
            assert_eq!(thread.cpu, original.cpu);
        } else {
            assert_eq!(exit, ExitReason::BudgetExhausted);
            assert_eq!(state(&thread).x[3..5], [42, 43]);
        }
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            memory.write(Addr(DATA.0 + 16), &[0; 16]).unwrap();
            let mut jitted = original;
            let actual = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .run(&mut jitted, budget)
                .unwrap();
            assert_eq!(actual, exit);
            assert_eq!(jitted, thread);
        }
    }
}

fn check_register_pair(code: [u32; 2], width: usize, writeback: bool) {
    let first: u64 = 0xdead_beef_1122_3344;
    let second: u64 = 0xdead_beef_aabb_ccdd;
    for fault in [None, Some(AccessKind::Write), Some(AccessKind::Read)] {
        let code = if fault == Some(AccessKind::Read) {
            &code[1..]
        } else {
            &code[..]
        };
        let (mut memory, mut thread) = memory_and_thread(code, Protection::ReadWrite);
        let address = if fault.is_some() {
            Addr(DATA.0 + 4096 - width as u64)
        } else {
            DATA
        };
        let size = if fault.is_some() { width } else { width * 2 };
        let before = &[0x77; 16][..size];
        memory.write(address, before).unwrap();
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.x[0] = first;
        cpu.x[1] = if writeback && fault == Some(AccessKind::Read) {
            address.0
        } else {
            address.0 + width as u64
        };
        cpu.x[2] = second;
        cpu.x[3] = u64::MAX;
        cpu.x[4] = u64::MAX;
        let original = thread.clone();
        let budget = ExecutionBudget { instructions: 2 };
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .run(&mut thread, budget)
            .unwrap();
        let mut bytes = [0; 16];
        memory.read(address, &mut bytes[..size]).unwrap();
        if let Some(access) = fault {
            let ExitReason::Fault(fault) = exit else {
                panic!("pair must fault at the page boundary")
            };
            assert_eq!(fault.pc, CODE);
            assert_eq!(fault.class, FaultClass::Unmapped);
            assert_eq!(fault.memory_access.map(|(_, kind)| kind), Some(access));
            assert_eq!(&bytes[..size], before);
            assert_eq!(thread.cpu, original.cpu);
        } else {
            assert_eq!(exit, ExitReason::BudgetExhausted);
            let mask = if width == 4 {
                u64::from(u32::MAX)
            } else {
                u64::MAX
            };
            assert_eq!(state(&thread).x[3..5], [first & mask, second & mask]);
            assert_eq!(state(&thread).x[1], address.0 + width as u64);
            assert_eq!(bytes[..width], first.to_le_bytes()[..width]);
            assert_eq!(bytes[width..size], second.to_le_bytes()[..width]);
        }

        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            memory.write(address, before).unwrap();
            let mut jitted = original;
            let actual = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .run(&mut jitted, budget)
                .unwrap();
            assert_eq!(actual, exit);
            assert_eq!(jitted, thread);
            let mut jitted_bytes = [0; 16];
            memory.read(address, &mut jitted_bytes[..size]).unwrap();
            assert_eq!(jitted_bytes, bytes);
        }
    }
}
