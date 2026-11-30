//! Integer data processing, branches and target validation.

use super::*;

#[test]
fn interprets_memory_flags_link_and_barrier() {
    let (mut memory, mut thread) = memory_and_thread(&MOVE_ADD_AND_CALL, Protection::ReadWrite);
    let mut trace = Trace::default();
    let reason = RawInterpreter::new(&target(), &mut memory, &mut trace)
        .unwrap()
        .run(
            &mut thread,
            ExecutionBudget {
                instructions: MOVE_ADD_AND_CALL_STEPS,
            },
        )
        .unwrap();
    assert_eq!(reason, ExitReason::BudgetExhausted);
    assert_eq!(state(&thread).x[0], 43);
    assert_eq!(state(&thread).x[2], 41);
    assert_eq!(state(&thread).x[30], CODE.0 + 32);
    assert_eq!(state(&thread).nzcv, 0x6000_0000);
    assert_eq!(thread.cpu.pc(), Addr(CODE.0 + 52));
    assert_eq!(trace.0.len(), MOVE_ADD_AND_CALL_STEPS as usize);
    let mut data = [0; 8];
    memory.read(Addr(DATA.0 + 8), &mut data).unwrap();
    assert_eq!(u64::from_le_bytes(data), 41);
}

#[test]
fn word_moves_zero_extend_without_setting_flags() {
    let code = [
        0x2a01_03e0, // mov w0,w1
        0x2a1f_03e2, // mov w2,wzr
        0x2a01_03ff, // mov wzr,w1
        0x52a2_4683, // movz w3,#0x1234,lsl #16
        0x1280_0004, // movn w4,#0
        0x72b7_dde5, // movk w5,#0xbeef,lsl #16
    ];
    let (mut memory, mut thread) = memory_and_thread(&code, Protection::ReadWrite);
    let CpuState::AArch64(cpu) = &mut thread.cpu else {
        unreachable!()
    };
    cpu.x[0] = u64::MAX;
    cpu.x[1] = 0x1234_5678_fedc_ba98;
    cpu.x[2] = u64::MAX;
    cpu.x[5] = 0x1234_abcd_5678_9876;
    cpu.nzcv = 0xa000_0000;
    let original = thread.clone();
    let budget = ExecutionBudget {
        instructions: code.len() as u64,
    };
    let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
        .unwrap()
        .run(&mut thread, budget)
        .unwrap();
    assert_eq!(exit, ExitReason::BudgetExhausted);
    let result = state(&thread);
    assert_eq!(
        result.x[..6],
        [
            0xfedc_ba98,
            0x1234_5678_fedc_ba98,
            0,
            0x1234_0000,
            0xffff_ffff,
            0xbeef_9876
        ]
    );
    assert_eq!(result.nzcv, 0xa000_0000);
    assert_eq!(result.sp, state(&original).sp);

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

#[test]
fn scalar_arithmetic_and_logic_use_the_correct_width_and_flags() {
    const NZCV: u32 = 0xa000_0000;
    // The inputs carry nonzero high halves to catch accidental 64-bit arithmetic.
    for (word, lhs, rhs, expected, flags) in [
        (0x0b02_0020, 0xffff_ffff, 1, 0, NZCV), // add w0,w1,w2
        (0x8b02_0820, 1, 2, 0xf49f_c168_0000_0009, NZCV), // add x0,x1,x2,lsl #2
        (0x6b82_7c20, 1, 0x8000_0000, 2, 0),    // subs w0,w1,w2,asr #31
        (0x0b42_1020, 1, 0x80, 9, NZCV),        // add w0,w1,w2,lsr #4
        (0x4b02_0020, 0, 1, 0xffff_ffff, NZCV), // sub w0,w1,w2
        (0x4b22_0020, 300, 0x1ff, 45, NZCV),    // sub w0,w1,w2,uxtb
        (0xab22_8820, 1, 0xff, 0xabcd_1233_ffff_fffd, NZCV), // adds x0,x1,w2,sxtb #2
        (0x8b22_4fff, 0, 2, u64::MAX, NZCV),    // add sp,sp,w2,uxtw #3
        (0x2b02_0020, 0xffff_ffff, 1, 0, 0x6000_0000), // adds, zero and carry
        (0x2b02_0020, 0x7fff_ffff, 1, 0x8000_0000, 0x9000_0000), // adds, overflow
        (0x6b02_0020, 0, 1, 0xffff_ffff, 0x8000_0000), // subs, borrow
        (0x6b02_0020, 0x8000_0000, 1, 0x7fff_ffff, 0x3000_0000), // subs, overflow and no borrow
        (0x1140_0420, 0xab, 0, 0x10ab, NZCV),   // add w0,w1,#1,lsl #12
        (0x7100_043f, 1, 0, u64::MAX, 0x6000_0000), // cmp w1,#1
        (0x1100_043f, 0xffff_ffff, 0, u64::MAX, NZCV), // add wsp,w1,#1
        (0x3200_f3e0, 0, 0, 0x5555_5555, NZCV), // orr w0,wzr,#0x55555555
        (0x1208_9c20, 0x1234_56ab, 0, 0x1200_5600, NZCV), // and w0,w1,#0xff00ff00
        (0xd241_0420, 1, 0, 0x2bcd_1234_0000_0000, NZCV), // eor x0,x1,#0x8000000000000001
        (0x7201_0020, 0x8000_0000, 0, 0x8000_0000, 0x8000_0000), // ands w0,w1,#0x80000000, negative
        (0x7201_0020, 0x7fff_ffff, 0, 0, 0x4000_0000), // ands w0,w1,#0x80000000, zero
        (0xf241_043f, 0, 0, u64::MAX, 0x8000_0000), // tst x1,#0x8000000000000001
        (0x3200_e03f, 2, 0, u64::MAX, NZCV),    // orr wsp,w1,#0x11111111
        (0x1b02_7c20, 0xffff_ffff, 2, 0xffff_fffe, NZCV), // mul w0,w1,w2
        (0x1b02_0c20, 2, 3, 13, NZCV),          // madd w0,w1,w2,w3
        (0x1b02_8c20, 2, 4, 0xffff_ffff, NZCV), // msub w0,w1,w2,w3
        (0x1b02_fc20, 2, 3, 0xffff_fffa, NZCV), // mneg w0,w1,w2
        (0x9b02_0c20, 2, 3, 0x27d0_8e36_0000_000d, NZCV), // madd x0,x1,x2,x3
        (0x9b02_8c20, 2, 3, 0xd82f_71ca_0000_0001, NZCV), // msub x0,x1,x2,x3
        (0x9bc2_7c20, u64::MAX, 2, 0x1234_abcd_0000_0001, NZCV), // umulh x0,x1,x2
        (0x9b42_7c20, u64::MAX, 2, u64::MAX, NZCV), // smulh x0,x1,x2
        (0x9ba2_0c20, u32::MAX.into(), 2, 0x2_0000_0005, NZCV), // umaddl x0,w1,w2,x3
        (0x9b22_8c20, u32::MAX.into(), 2, 9, NZCV), // smsubl x0,w1,w2,x3
        (0xaa02_8020, 3, 1, 0xabcd_1235_0000_0003, NZCV), // orr x0,x1,x2,lsl #32
        (0x2a82_07e0, 0, 0x8000_0000, 0xc000_0000, NZCV), // orr w0,wzr,w2,asr #1
        (0x4ac2_0420, 2, 1, 0x8000_0002, NZCV), // eor w0,w1,w2,ror #1
        (0x0a42_1020, 0xff, 0xdeb0, 0xeb, NZCV), // and w0,w1,w2,lsr #4
        (0x6a22_0420, 2, 1, 0, 0x4000_0000),    // bics w0,w1,w2,lsl #1
        (0xd343_fc20, 8, 0, 0x1579_a246_8000_0001, NZCV), // lsr x0,x1,#3
        (0xdac0_0020, 1, 0, 0x8000_0000_2c48_b3d5, NZCV), // rbit x0,x1
        (0x5ac0_0020, 0x8000_000f, 0, 0xf000_0001, NZCV), // rbit w0,w1
        (0x5ac0_0820, 0x1020_3040, 0, 0x4030_2010, NZCV), // rev w0,w1
        (0x5ac0_0420, 0x1020_3040, 0, 0x2010_4030, NZCV), // rev16 w0,w1
        (0xdac0_0420, 0x1020_3040, 0, 0xcdab_3412_2010_4030, NZCV), // rev16 x0,x1
        (0xdac0_0820, 0x1020_3040, 0, 0x3412_cdab_4030_2010, NZCV), // rev32 x0,x1
        (0xdac0_0c20, 0x1020_3040, 0, 0x4030_2010_3412_cdab, NZCV), // rev x0,x1
        (0xdac0_1020, 0, 0, 0, NZCV),           // clz x0,x1
        (0x5ac0_1020, 0, 0, 32, NZCV),          // clz w0,w1 with zero low word
        (0x5ac0_1420, 0xff00_0000, 0, 7, NZCV), // cls w0,w1 with negative low word
        (0x5ac0_1420, 0x0400_0000, 0, 4, NZCV), // cls w0,w1 with positive low word
        (0x9ac2_2020, 1, 65, 0x579a_2468_0000_0002, NZCV), // lsl x0,x1,x2 (count wraps to 1)
        (0x1ac2_2420, 0x8000_0000, 33, 0x4000_0000, NZCV), // lsr w0,w1,w2
        (0x1ac2_2820, 0x8000_0000, 33, 0xc000_0000, NZCV), // asr w0,w1,w2
        (0x1ac2_2c20, 1, 33, 0x8000_0000, NZCV), // ror w0,w1,w2
        (0x1a82_0020, 5, 7, 7, NZCV),           // csel w0,w1,w2,eq
        (0x1a82_1020, 5, 7, 5, NZCV),           // csel w0,w1,w2,ne
        (0x1a82_0420, 5, 0xffff_ffff, 0, NZCV), // csinc w0,w1,w2,eq
        (0xda82_0020, 5, 7, 0xedcb_5432_ffff_fff8, NZCV), // csinv x0,x1,x2,eq
        (0x5a82_0420, 5, 2, 0xffff_fffe, NZCV), // csneg w0,w1,w2,eq
        (0xfa51_1824, 1, 0, u64::MAX, NZCV),    // ccmp x1,#17,#4,ne
        (0x7a42_0023, 1, 1, u64::MAX, 0x3000_0000), // ccmp w1,w2,#3,eq (fallback)
        (0x3a41_1825, 0xffff_ffff, 0, u64::MAX, 0x6000_0000), // ccmn w1,#1,#5,ne
        (0xba42_0028, 0, 0, u64::MAX, 0x8000_0000), // ccmn x1,x2,#8,eq (fallback)
        (0x5318_5c20, 0x1234_5678, 0, 0x3456_7800, NZCV), // lsl w0,w1,#8
        (0x1304_7c20, 0x8123_4567, 0, 0xf812_3456, NZCV), // asr w0,w1,#4
        (0x9340_1c20, 0x80, 0, u64::MAX - 127, NZCV), // sxtb x0,w1
        (0x1318_1c20, 0x80, 0, 0xffff_8000, NZCV), // sbfiz w0,w1,#8,#8
        (0x5308_3c20, 0x1234, 0, 0x12, NZCV),   // ubfx w0,w1,#8,#8
        (0x3318_1c20, 0x1234, 0, 0xffff_34ff, NZCV), // bfi w0,w1,#8,#8
        (0x3308_3c20, 0x1234, 0, 0xffff_ff12, NZCV), // bfxil w0,w1,#8,#8
    ] {
        let (mut memory, mut thread) = memory_and_thread(&[word], Protection::ReadWrite);
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.x[0] = u64::MAX;
        cpu.x[1] = 0xabcd_1234_0000_0000 | lhs;
        cpu.x[2] = 0x1234_abcd_0000_0000 | rhs;
        cpu.x[3] = 7;
        cpu.nzcv = NZCV;
        let original = thread.clone();
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .step(&mut thread)
            .unwrap();
        assert_eq!(exit, ExitReason::Dispatch(Addr(CODE.0 + 4)));
        assert_eq!(state(&thread).x[0], expected, "instruction {word:#x}");
        assert_eq!(state(&thread).nzcv, flags, "instruction {word:#x}");
        let sp = match word {
            0x8b22_4fff => Addr(state(&original).sp.0 + 16),
            0x1100_043f => Addr(0),
            0x3200_e03f => Addr(0x1111_1113),
            _ => state(&original).sp,
        };
        assert_eq!(state(&thread).sp, sp);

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
fn integer_division_handles_zero_and_signed_overflow_without_trapping() {
    for (word, lhs, rhs, expected) in [
        (0x1ac2_0820, 0xabcd_1234_0000_000f, 4, 3),
        (0x1ac2_0c20, u64::MAX - 14, 4, u64::from(u32::MAX - 2)),
        (0x1ac2_0c20, 0x8000_0000, u64::MAX, 0x8000_0000),
        (0x9ac2_0820, u64::MAX, 0, 0),
        (0x9ac2_0c20, u64::MAX, 0, 0),
        (0x9ac2_0c20, 1 << 63, u64::MAX, 1 << 63),
    ] {
        let (mut memory, mut thread) = memory_and_thread(&[word], Protection::ReadWrite);
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.x[1] = lhs;
        cpu.x[2] = rhs;
        cpu.nzcv = 0xa000_0000;
        let original = thread.clone();
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .step(&mut thread)
            .unwrap();
        assert_eq!(exit, ExitReason::Dispatch(Addr(CODE.0 + 4)));
        assert_eq!(state(&thread).x[0], expected);
        assert_eq!(state(&thread).nzcv, 0xa000_0000);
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
fn validates_arm64_feature_requirements_at_construction() {
    let (mut memory, _) = memory_and_thread(&[0xd503_201f], Protection::ReadWrite);
    for feature in [CpuFeature::Neon, CpuFeature::Lse] {
        let target = GuestTarget::new(
            GuestIsa::AArch64,
            GuestOs::None,
            AbiId::Bare,
            [feature].into_iter().collect(),
        )
        .unwrap();
        assert!(matches!(
            RawInterpreter::new(&target, &mut memory, &mut ()),
            Err(ExecutionError::UnsupportedTarget(_))
        ));
    }
}

#[test]
fn test_branches_use_the_selected_register_width_and_bit() {
    for (word, value, displacement) in [
        (0x3400_0041, 1 << 32, 8), // cbz w1, #8
        (0x3500_0041, 1 << 32, 4), // cbnz w1, #8 (fall through)
        (0x3500_0041, (1 << 32) | 1, 8),
        (0xb6ff_ffe1, 1 << 62, -4), // tbz x1, #63, #-4
        (0xb7f8_0041, 1 << 63, 8),  // tbnz x1, #63, #8
        (0x3600_0041, 1, 4),        // tbz w1, #0, #8 (fall through)
    ] {
        let (mut memory, mut thread) = memory_and_thread(&[word], Protection::ReadWrite);
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.x[1] = value;
        cpu.nzcv = 0xf000_0000;
        let mut expected = thread.clone();
        let pc = Addr(CODE.0.wrapping_add_signed(displacement));
        expected.cpu.set_pc(pc);
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .step(&mut thread)
            .unwrap();
        assert_eq!(exit, ExitReason::Dispatch(pc));
        assert_eq!(thread, expected);
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            let mut jitted = expected.clone();
            jitted.cpu.set_pc(CODE);
            let actual = RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .step(&mut jitted)
                .unwrap();
            assert_eq!(actual, exit);
            assert_eq!(jitted, expected);
        }
    }
}

#[test]
fn indirect_branch_with_link_uses_the_original_destination() {
    for (word, destination, link) in [
        (0xd61f_0120, DATA, false),            // br x9
        (0xd63f_03c0, Addr(DATA.0 + 4), true), // blr x30
        (0xd61f_03e0, Addr(0), false),         // br xzr
    ] {
        let (mut memory, mut thread) = memory_and_thread(&[word], Protection::ReadWrite);
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.x[9] = DATA.0;
        cpu.x[30] = DATA.0 + 4;
        let original = thread.clone();
        let exit = RawInterpreter::new(&target(), &mut memory, &mut ())
            .unwrap()
            .step(&mut thread)
            .unwrap();
        assert_eq!(exit, ExitReason::Dispatch(destination));
        assert_eq!(
            state(&thread).x[30],
            if link {
                CODE.0 + 4
            } else {
                state(&original).x[30]
            }
        );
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
