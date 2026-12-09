//! Floating-point and vector register behavior.

use super::*;

#[test]
fn floating_point_and_vector_lanes_match_on_both_backends() {
    let execute = |#[allow(unused_variables)] jit: bool| {
        let (mut memory, mut thread) = memory_and_thread(
            &[
                0x1f41_0800,
                0x1f04_0863,
                0x1e62_0261,
                0x1e61_2805,
                0x6f07_e5c6,
                0x4d00_8026,
                0x4ddf_9027,
                0x6ea0_f8e9,
                0x138c_4d8c, // ror w12,w12,#19 (EXTR alias)
                0x138c_000d, // extr w13,w0,w12,#0
                0x1e20_40e8, // fmov s8,s7
                0x1e60_40eb, // fmov d11,d7
                0x1e22_c10e, // fcvt d14,s8
                0x1e62_40af, // fcvt s15,d5
                0x1e21_c1f0, // fsqrt s16,s15 (negative input sets invalid)
                0x1e64_0420, // fccmp d1,d4,#0,eq
                0x1f41_8436, // fmsub d22,d1,d1,d1
                0x1f61_0437, // fnmadd d23,d1,d1,d1
                0x1f61_8438, // fnmsub d24,d1,d1,d1
                0xd53b_442a, // mrs x10,fpsr
                0xd51b_4414, // msr fpcr,x20
                0xd53b_440b, // mrs x11,fpcr
                0xd51b_443f, // msr fpsr,xzr
                0x1e61_0b39, // fmul d25,d25,d1 (default NaN enabled)
                0xd53b_442c, // mrs x12,fpsr
                0x4e21_db5b, // scvtf v27.4s,v26.4s
                0x4ea1_bb7c, // fcvtzs v28.4s,v27.4s
                0x7e21_db5d, // ucvtf s29,s26
                0x9e38_036e, // fcvtzs x14,s27
            ],
            Protection::ReadWrite,
        );
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        let epsilon = 2.0f64.powi(-27);
        cpu.v[0] = u128::from((1.0 + epsilon).to_bits()) | (u128::MAX << 64);
        cpu.v[1] = u128::from((1.0 - epsilon).to_bits());
        cpu.v[2] = u128::from((-1.0f64).to_bits()) | (u128::MAX << 64);
        cpu.v[3] = u128::from(f32::INFINITY.to_bits());
        cpu.v[7] = 0xdead_beef_0123_4567_89ab_cdef_cafe_babe;
        cpu.v[25] = 0x7ff0_0000_0000_0001;
        cpu.v[26] = 0xffff_fffc_0000_0003_ffff_fffe_0000_0001;
        cpu.v[29] = u128::MAX;
        cpu.x[19] = 0x1234_5678_ffff_fffd;
        cpu.x[20] = 0xffff_ffff_0200_0040;
        cpu.x[12] = 0x1234_5678_9988_7766;
        // The binary32 instruction multiplies infinity by the zero in V4.
        cpu.fpsr = 1 << 27;
        cpu.nzcv = 0x4000_0000;
        let budget = ExecutionBudget { instructions: 29 };
        let mut trace = Trace::default();
        let interpret = |memory: &mut AddressSpace, thread: &mut GuestThread, trace: &mut Trace| {
            RawInterpreter::new(&target(), memory, trace)
                .unwrap()
                .run(thread, budget)
                .unwrap()
        };
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        let stop = if jit {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            RawJit::new(&target(), &mut memory, &mut trace, SystemJitMemory)
                .unwrap()
                .run(&mut thread, budget)
                .unwrap()
        } else {
            interpret(&mut memory, &mut thread, &mut trace)
        };
        #[cfg(not(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        )))]
        let stop = interpret(&mut memory, &mut thread, &mut trace);
        assert_eq!(stop, ExitReason::BudgetExhausted);
        assert_eq!(trace.0.len(), 29);
        let cpu = state(&thread);
        assert_eq!(cpu.pc, Addr(CODE.0 + 116));
        assert_eq!(cpu.v[0], u128::from((-2.0f64.powi(-54)).to_bits()));
        assert_eq!(cpu.v[3], u128::from(f32::NAN.to_bits()));
        assert_eq!(cpu.v[1], u128::from((-3.0f64).to_bits()));
        assert_eq!(cpu.v[5], u128::from((-3.0f64).to_bits()));
        assert_eq!(cpu.v[6], 0xffff_ff00_ffff_ff00_ffff_ff00_ffff_ff00);
        assert_eq!(cpu.v[7], 0xffff_ff00_0123_4567_89ab_cdef_cafe_babe);
        assert_eq!(
            cpu.v[9],
            cpu.v[7] ^ 0x8000_0000_8000_0000_8000_0000_8000_0000
        );
        assert_eq!(cpu.x[1], DATA.0 + 4);
        assert_eq!(cpu.x[13], u64::from(0x9988_7766_u32.rotate_right(19)));
        assert_eq!(cpu.x[10], (1 << 27) | 0x11);
        assert_eq!(cpu.x[11], 1 << 25);
        assert_eq!(cpu.x[12], 1);
        assert_eq!(cpu.v[8], u128::from(cpu.v[7] as u32));
        assert_eq!(cpu.v[11], u128::from(cpu.v[7] as u64));
        assert_eq!(
            cpu.v[14],
            u128::from(f64::from(f32::from_bits(cpu.v[8] as u32)).to_bits())
        );
        assert_eq!(cpu.v[15], u128::from((-3.0f32).to_bits()));
        assert_eq!(cpu.v[16], u128::from(f32::NAN.to_bits()));
        assert_eq!(cpu.nzcv, 0x8000_0000);
        assert_eq!(cpu.v[22], u128::from((-12.0f64).to_bits()));
        assert_eq!(cpu.v[23], u128::from((-6.0f64).to_bits()));
        assert_eq!(cpu.v[24], u128::from(12.0f64.to_bits()));
        assert_eq!(cpu.v[25], u128::from(f64::NAN.to_bits()));
        assert_eq!(cpu.v[27], 0xc080_0000_4040_0000_c000_0000_3f80_0000);
        assert_eq!(cpu.v[28], cpu.v[26]);
        assert_eq!(cpu.v[29], u128::from(1.0f32.to_bits()));
        assert_eq!(cpu.x[14], 1);
        let mut lane = [0; 4];
        memory.read(DATA, &mut lane).unwrap();
        assert_eq!(u32::from_le_bytes(lane), 0xffff_ff00);
        assert_eq!(cpu.fpcr, 1 << 25);
        assert_eq!(cpu.fpsr, 1);
    };
    execute(false);
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    execute(true);
}

#[test]
fn scalar_and_vector_operations_preserve_bits_and_clear_unused_lanes() {
    let words = [
        0xfd40_0420, // ldr d0,[x1,#8]
        0xbd00_1420, // str s0,[x1,#20]
        0x3cc2_0022, // ldur q2,[x1,#32]
        0x6d42_1c26, // ldp d6,d7,[x1,#32]
        0x2d08_1c26, // stp s6,s7,[x1,#64]
        0x2d48_2c2a, // ldp s10,s11,[x1,#64]
        0x9e66_0008, // fmov x8,d0
        0x1e27_0104, // fmov s4,w8
        0x1e7f_1003, // fmov d3,#-1.5
        0x1e20_1005, // fmov s5,#2.0
        0x3c83_0c22, // str q2,[x1,#48]!
        0x4e20_584c, // cnt v12.16b,v2.16b
        0x0e20_5842, // cnt v2.8b,v2.8b
        0x0e31_b84d, // addv b13,v2.8b
        0x4e31_b9ce, // addv b14,v14.16b
        0x0e71_b9ef, // addv h15,v15.4h
        0x4e71_ba10, // addv h16,v16.8h
        0x4eb1_ba31, // addv s17,v17.4s
        0x6e18_0400, // ins v0.d[1],v0.d[0]
        0x6e1f_47e3, // ins v3.b[15],v31.b[8]
        0x6e16_0622, // ins v2.h[5],v17.h[0]
        0x6e14_6644, // ins v4.s[2],v18.s[3]
    ];
    let execute = |#[allow(unused_variables)] jit: bool| {
        let (mut memory, mut thread) = memory_and_thread(&words, Protection::ReadWrite);
        let value = 0x1234_5678_dead_beef_u64;
        let lanes = 0xdead_face_cafe_beef_8765_4321_0123_4567_u128;
        memory
            .write(Addr(DATA.0 + 8), &value.to_le_bytes())
            .unwrap();
        memory
            .write(Addr(DATA.0 + 32), &lanes.to_le_bytes())
            .unwrap();
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.v.fill(u128::MAX);
        cpu.v[18] = 0xface_1234_u128 << 96;
        let budget = ExecutionBudget {
            instructions: words.len() as u64,
        };
        let run_interpreter = |memory: &mut AddressSpace, thread: &mut GuestThread| {
            RawInterpreter::new(&target(), memory, &mut ())
                .unwrap()
                .run(thread, budget)
                .unwrap()
        };
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        let stop = if jit {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .run(&mut thread, budget)
                .unwrap()
        } else {
            run_interpreter(&mut memory, &mut thread)
        };
        #[cfg(not(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        )))]
        let stop = run_interpreter(&mut memory, &mut thread);

        assert_eq!(stop, ExitReason::BudgetExhausted);
        let cpu = state(&thread);
        assert_eq!(cpu.x[1], DATA.0 + 48);
        assert_eq!(cpu.x[8], value);
        assert_eq!(cpu.v[0], (u128::from(value) << 64) | u128::from(value));
        assert_eq!(cpu.v[2], 0xfffc_u128 << 80 | 0x0404_0302_0103_0305);
        assert_eq!(
            cpu.v[3],
            (0xffu128 << 120) | u128::from((-1.5f64).to_bits())
        );
        assert_eq!(cpu.v[4], 0xface_1234_u128 << 64 | u128::from(value as u32));
        assert_eq!(cpu.v[5], u128::from(2f32.to_bits()));
        assert_eq!(cpu.v[6], u128::from(lanes as u64));
        assert_eq!(cpu.v[7], lanes >> 64);
        assert_eq!(cpu.v[10], u128::from(lanes as u32));
        assert_eq!(cpu.v[11], u128::from((lanes >> 64) as u32));
        assert_eq!(cpu.v[12], 0x0605_0605_0407_0607_0404_0302_0103_0305);
        assert_eq!(cpu.v[13], 25);
        assert_eq!(cpu.v[14], 0xf0);
        assert_eq!(cpu.v[15], 0xfffc);
        assert_eq!(cpu.v[16], 0xfff8);
        assert_eq!(cpu.v[17], 0xffff_fffc);
        let mut scalar = [0; 4];
        memory.read(Addr(DATA.0 + 20), &mut scalar).unwrap();
        assert_eq!(scalar, (value as u32).to_le_bytes());
        let mut vector = [0; 16];
        memory.read(Addr(DATA.0 + 48), &mut vector).unwrap();
        assert_eq!(vector, lanes.to_le_bytes());
    };
    execute(false);
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    execute(true);
}

/// Runs the words from `CODE` on the interpreter and, where available, the JIT,
/// and checks the final state of each run.
fn run_on_both_backends(
    words: &[u32],
    setup: impl Fn(&mut Arm64State, &mut AddressSpace),
    check: impl Fn(&Arm64State, &AddressSpace),
) {
    let execute = |#[allow(unused_variables)] jit: bool| {
        let (mut memory, mut thread) = memory_and_thread(words, Protection::ReadWrite);
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        setup(cpu, &mut memory);
        let budget = ExecutionBudget {
            instructions: words.len() as u64,
        };
        let run_interpreter = |memory: &mut AddressSpace, thread: &mut GuestThread| {
            RawInterpreter::new(&target(), memory, &mut ())
                .unwrap()
                .run(thread, budget)
                .unwrap()
        };
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        let stop = if jit {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .run(&mut thread, budget)
                .unwrap()
        } else {
            run_interpreter(&mut memory, &mut thread)
        };
        #[cfg(not(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        )))]
        let stop = run_interpreter(&mut memory, &mut thread);

        assert_eq!(stop, ExitReason::BudgetExhausted);
        let cpu = state(&thread);
        assert_eq!(cpu.pc, Addr(CODE.0 + 4 * words.len() as u64));
        check(cpu, &memory);
    };
    execute(false);
    #[cfg(all(
        feature = "jit-cranelift",
        any(target_arch = "x86_64", target_arch = "aarch64"),
        any(target_os = "linux", target_os = "windows")
    ))]
    execute(true);
}

#[test]
fn scalar_float_minimum_and_maximum_match_on_both_backends() {
    let words = [
        0x1e21_6802, // fmaxnm s2,s0,s1 (quiet NaN in s0)
        0x1e64_7865, // fminnm d5,d3,d4
        0x1e21_4806, // fmax s6,s0,s1 (propagates the quiet NaN)
        0x1e64_5867, // fmin d7,d3,d4
        0x1e29_5908, // fmin s8,s8,s9 (zeros of opposite sign)
        0x1e6b_694a, // fmaxnm d10,d10,d11 (signaling NaN in d11)
    ];
    run_on_both_backends(
        &words,
        |cpu, _| {
            cpu.v.fill(u128::MAX);
            cpu.v[0] = u128::from(f32::NAN.to_bits()) | (u128::MAX << 32);
            cpu.v[1] = u128::from((-3.5f32).to_bits());
            cpu.v[3] = u128::from((-0.0f64).to_bits());
            cpu.v[4] = u128::from(0.0f64.to_bits()) | (u128::MAX << 64);
            cpu.v[8] = u128::from(0.0f32.to_bits());
            cpu.v[9] = u128::from((-0.0f32).to_bits());
            cpu.v[10] = u128::from(1.0f64.to_bits());
            cpu.v[11] = 0x7ff0_0000_0000_0007;
        },
        |cpu, _| {
            assert_eq!(cpu.v[2], u128::from((-3.5f32).to_bits()));
            assert_eq!(cpu.v[5], u128::from((-0.0f64).to_bits()));
            assert_eq!(cpu.v[6], u128::from(f32::NAN.to_bits()));
            assert_eq!(cpu.v[7], u128::from((-0.0f64).to_bits()));
            assert_eq!(cpu.v[8], u128::from((-0.0f32).to_bits()));
            assert_eq!(cpu.v[10], 0x7ff8_0000_0000_0007);
            // Only the signaling NaN raises an exception.
            assert_eq!(cpu.fpsr, 1);
        },
    );
}

#[test]
fn fixed_point_conversions_match_on_both_backends() {
    let words = [
        0x1e19_e049, // fcvtzu w9,s2,#8
        0x1e58_e00b, // fcvtzs w11,d0,#8
        0x9e59_002c, // fcvtzu x12,d1,#64
        0x1e02_c10d, // scvtf s13,w8,#16
        0x9e43_f14e, // ucvtf d14,x10,#4
    ];
    run_on_both_backends(
        &words,
        |cpu, _| {
            cpu.v[0] = u128::from((-1.75f64).to_bits());
            cpu.v[1] = u128::from(0.75f64.to_bits());
            cpu.v[2] = u128::from(15.0f32.to_bits()) | (u128::MAX << 32);
            cpu.x[8] = 0xffff_ffff_fffe_8000; // W8 is -1.5 in 16.16 fixed point.
            cpu.x[10] = 0x29;
            cpu.x[9] = u64::MAX;
            cpu.x[11] = u64::MAX;
            cpu.fpcr = 1 << 22; // Conversions to integer ignore the rounding mode.
        },
        |cpu, _| {
            assert_eq!(cpu.x[9], 0xf00);
            assert_eq!(cpu.x[11], u64::from((-448i32) as u32));
            assert_eq!(cpu.x[12], 0xc000_0000_0000_0000);
            assert_eq!(cpu.v[13], u128::from((-1.5f32).to_bits()));
            assert_eq!(cpu.v[14], u128::from(2.5625f64.to_bits()));
            assert_eq!(cpu.fpsr, 0);
        },
    );
}

#[test]
fn float_conditional_select_copies_one_source_and_clears_upper_bits() {
    let words = [
        0x1e21_cc61, // fcsel s1,s3,s1,gt (false while Z is set)
        0x1e20_5c20, // fcsel s0,s1,s0,pl
        0x1e64_0c62, // fcsel d2,d3,d4,eq
        0x1e67_fcc5, // fcsel d5,d6,d7,nv (NV selects the first source like AL)
    ];
    run_on_both_backends(
        &words,
        |cpu, _| {
            cpu.v.fill(u128::MAX);
            cpu.v[1] = u128::from(1.0f32.to_bits()) | (u128::MAX << 32);
            cpu.v[3] = u128::from(2.0f64.to_bits()) | (u128::MAX << 64);
            cpu.v[6] = u128::from(6.0f64.to_bits());
            cpu.nzcv = 0x4000_0000;
        },
        |cpu, _| {
            assert_eq!(cpu.v[1], u128::from(1.0f32.to_bits()));
            assert_eq!(cpu.v[0], u128::from(1.0f32.to_bits()));
            assert_eq!(cpu.v[2], u128::from(2.0f64.to_bits()));
            assert_eq!(cpu.v[5], u128::from(6.0f64.to_bits()));
            assert_eq!(cpu.nzcv, 0x4000_0000);
        },
    );
}

#[test]
fn vector_register_offset_transfers_extend_and_scale_the_index() {
    let words = [
        0xbc6a_5962, // ldr s2,[x11,w10,uxtw #2]
        0x3ce3_6820, // ldr q0,[x1,x3]
        0x3ca4_7820, // str q0,[x1,x4,lsl #4]
        0xfc66_d825, // ldr d5,[x1,w6,sxtw #3]
        0x7c28_6827, // str h7,[x1,x8]
        0x3c6c_6829, // ldr b9,[x1,x12]
    ];
    let pattern: Vec<u8> = (0..32).collect();
    run_on_both_backends(
        &words,
        |cpu, memory| {
            memory.write(DATA, &pattern).unwrap();
            cpu.v.fill(u128::MAX);
            cpu.v[7] = 0xbeef;
            cpu.x[3] = 16;
            cpu.x[4] = 2;
            // SXTW uses only the low word of the index.
            cpu.x[6] = 0xdead_beef_0000_0005;
            cpu.x[8] = 64;
            // UXTW also ignores the upper word, while LSL uses all 64 bits.
            cpu.x[10] = 0xffff_ffff_0000_0003;
            cpu.x[11] = DATA.0;
            cpu.x[12] = 3;
        },
        |cpu, memory| {
            let mut bytes = [0; 66];
            memory.read(DATA, &mut bytes).unwrap();
            let quad = u128::from_le_bytes(pattern[16..32].try_into().unwrap());
            assert_eq!(cpu.v[2], 0x0f0e_0d0c);
            assert_eq!(cpu.v[0], quad);
            assert_eq!(&bytes[32..48], &pattern[16..32]);
            assert_eq!(cpu.v[5], 0x1f1e_1d1c_1b1a_1918);
            assert_eq!(&bytes[64..66], &[0xef, 0xbe]);
            assert_eq!(cpu.v[9], 3);
        },
    );
}

#[test]
fn vector_element_reversal_permutes_lanes_and_clears_the_upper_half() {
    let words = [
        0x0ea0_0800, // rev64 v0.2s,v0.2s
        0x4e20_0841, // rev64 v1.16b,v2.16b
        0x6e60_0883, // rev32 v3.8h,v4.8h
        0x0e20_18a5, // rev16 v5.8b,v5.8b
    ];
    let lanes = 0x0f0e_0d0c_0b0a_0908_0706_0504_0302_0100_u128;
    run_on_both_backends(
        &words,
        |cpu, _| {
            cpu.v[0] = (u128::MAX << 64) | 0x1111_1111_2222_2222;
            cpu.v[2] = lanes;
            cpu.v[4] = lanes;
            cpu.v[5] = lanes;
        },
        |cpu, _| {
            assert_eq!(cpu.v[0], 0x2222_2222_1111_1111);
            assert_eq!(cpu.v[1], 0x0809_0a0b_0c0d_0e0f_0001_0203_0405_0607);
            assert_eq!(cpu.v[3], 0x0d0c_0f0e_0908_0b0a_0504_0706_0100_0302);
            assert_eq!(cpu.v[5], 0x0607_0405_0203_0001);
        },
    );
}

/// Packs lanes of `bits` width, lane 0 first.
fn pack(lanes: &[u64], bits: u32) -> u128 {
    lanes.iter().enumerate().fold(0, |vector, (lane, &value)| {
        let mask = u128::MAX >> (128 - bits);
        vector | ((u128::from(value) & mask) << (lane as u32 * bits))
    })
}

#[test]
fn vector_integer_arithmetic_comparisons_and_logic_match_on_both_backends() {
    let words = [
        0x4ea2_3400, // cmgt v0.4s,v0.4s,v2.4s
        0x4e66_84a4, // add v4.8h,v5.8h,v6.8h
        0x6ee9_8507, // sub v7.2d,v8.2d,v9.2d
        0x2e2c_356a, // cmhi v10.8b,v11.8b,v12.8b
        0x6eaf_6dcd, // umin v13.4s,v14.4s,v15.4s
        0x4e32_8e30, // cmtst v16.16b,v17.16b,v18.16b
        0x6ea0_1c61, // bit v1.16b,v3.16b,v0.16b
        0x0e75_1e93, // bic v19.8b,v20.8b,v21.8b
        0x6e78_1ef6, // bsl v22.16b,v23.16b,v24.16b
        0x4eba_9f39, // mul v25.4s,v25.4s,v26.4s
        0x4e7c_677b, // smax v27.8h,v27.8h,v28.8h
    ];
    run_on_both_backends(
        &words,
        |cpu, _| {
            cpu.v[0] = pack(&[1, (-5i32) as u64, 7, 0], 32);
            cpu.v[2] = pack(&[0, (-5i32) as u64, 8, u64::MAX], 32);
            cpu.v[1] = 0x1111_1111_1111_1111_1111_1111_1111_1111;
            cpu.v[3] = 0x2222_2222_2222_2222_2222_2222_2222_2222;
            cpu.v[5] = pack(&[0xffff, 1, 2, 3, 4, 5, 6, 0x8000], 16);
            cpu.v[6] = pack(&[1; 8], 16);
            cpu.v[8] = pack(&[5, 0], 64);
            cpu.v[9] = pack(&[7, 1], 64);
            cpu.v[11] = (u128::MAX << 64) | pack(&[0, 1, 2, 3, 0xff, 5, 6, 7], 8);
            cpu.v[12] = pack(&[1; 8], 8);
            cpu.v[14] = pack(&[1, 0xffff_ffff, 5, 9], 32);
            cpu.v[15] = pack(&[2, 3, 5, 0], 32);
            cpu.v[17] = pack(&[1; 16], 8);
            cpu.v[18] = pack(&[1, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1, 2, 1, 2], 8);
            cpu.v[19] = u128::MAX;
            cpu.v[20] = 0xff00_ff00_ff00_ff00;
            cpu.v[21] = 0x0ff0_0ff0_0ff0_0ff0;
            cpu.v[22] = 0xffff_0000_ffff_0000_ffff_0000_ffff_0000;
            cpu.v[23] = 0xaaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa_aaaa;
            cpu.v[24] = 0x5555_5555_5555_5555_5555_5555_5555_5555;
            cpu.v[25] = pack(&[3, 0x1_0000, 0xffff_ffff, 7], 32);
            cpu.v[26] = pack(&[5, 0x1_0000, 2, 0], 32);
            cpu.v[27] = pack(&[0xffff, 5, 0x8000, 0x7fff], 16);
            cpu.v[28] = pack(&[1, (-5i16) as u64, 0x7fff, 0x8000], 16);
        },
        |cpu, _| {
            assert_eq!(cpu.v[0], pack(&[u64::MAX, 0, 0, u64::MAX], 32));
            assert_eq!(cpu.v[4], pack(&[0, 2, 3, 4, 5, 6, 7, 0x8001], 16));
            assert_eq!(cpu.v[7], pack(&[(-2i64) as u64, u64::MAX], 64));
            assert_eq!(cpu.v[10], 0xffff_ffff_ffff_0000);
            assert_eq!(cpu.v[13], pack(&[1, 3, 5, 0], 32));
            assert_eq!(
                cpu.v[16],
                pack(
                    &[
                        0xff, 0, 0xff, 0, 0xff, 0, 0xff, 0, 0xff, 0, 0xff, 0, 0xff, 0, 0xff, 0
                    ],
                    8
                )
            );
            assert_eq!(
                cpu.v[1],
                pack(&[0x2222_2222, 0x1111_1111, 0x1111_1111, 0x2222_2222], 32)
            );
            assert_eq!(cpu.v[19], 0xf000_f000_f000_f000);
            assert_eq!(cpu.v[22], 0xaaaa_5555_aaaa_5555_aaaa_5555_aaaa_5555);
            assert_eq!(cpu.v[25], pack(&[15, 0, 0xffff_fffe, 0], 32));
            assert_eq!(cpu.v[27], pack(&[1, 5, 0x7fff, 0x7fff], 16));
        },
    );
}

#[test]
fn vector_element_moves_duplicate_insert_and_extract_lanes() {
    let words = [
        0x4e04_0400, // dup v0.4s,v0.s[0]
        0x0e04_0d01, // dup v1.2s,w8
        0x4e08_0d22, // dup v2.2d,x9
        0x4e0c_1fe3, // mov v3.s[1],wzr
        0x0e0e_3c8a, // umov w10,v4.h[3]
        0x4e03_2c8b, // smov x11,v4.b[1]
        0x5e14_04c5, // mov s5,v6.s[2]
        0x4e18_3ccc, // mov x12,v6.d[1]
        0x0e0e_2c8d, // smov w13,v4.h[3]
    ];
    run_on_both_backends(
        &words,
        |cpu, _| {
            cpu.v.fill(u128::MAX);
            cpu.v[0] = pack(&[0x1111_1111, 2, 3, 4], 32);
            cpu.v[4] = 0x8001_0000_0000_8000;
            cpu.v[6] = pack(&[1, 2, 0x0303_0303, 4], 32);
            cpu.x[8] = 0xdead_beef_1234_5678;
            cpu.x[9] = 0xaaaa_bbbb_cccc_dddd;
            cpu.x[10..14].fill(u64::MAX);
        },
        |cpu, _| {
            assert_eq!(cpu.v[0], pack(&[0x1111_1111; 4], 32));
            assert_eq!(cpu.v[1], pack(&[0x1234_5678; 2], 32));
            assert_eq!(cpu.v[2], pack(&[0xaaaa_bbbb_cccc_dddd; 2], 64));
            assert_eq!(
                cpu.v[3],
                pack(&[0xffff_ffff, 0, 0xffff_ffff, 0xffff_ffff], 32)
            );
            assert_eq!(cpu.x[10], 0x8001);
            assert_eq!(cpu.x[11], 0xffff_ffff_ffff_ff80);
            assert_eq!(cpu.v[5], 0x0303_0303);
            assert_eq!(cpu.x[12], 0x0000_0004_0303_0303);
            assert_eq!(cpu.x[13], 0xffff_8001);
        },
    );
}

#[test]
fn vector_pair_transfers_preserve_all_bits_and_fault_before_writeback() {
    let execute = |#[allow(unused_variables)] jit: bool, crossing_page: bool| {
        let words = if crossing_page {
            [0xac81_1c26, 0xd503_201f] // stp q6,q7,[x1],#32; nop
        } else {
            [0xadbf_1fe6, 0xacc1_7fe8] // stp q6,q7,[sp,#-32]!; ldp q8,q31,[sp],#32
        };
        let (mut memory, mut thread) = memory_and_thread(&words, Protection::ReadWrite);
        let end = DATA.0 + 4096;
        let first = 0x0123_4567_89ab_cdef_fedc_ba98_7654_3210_u128;
        let second = 0xabba_aaba_0000_0012_ffee_0042_6677_8899_u128;
        let CpuState::AArch64(cpu) = &mut thread.cpu else {
            unreachable!()
        };
        cpu.v[6] = first;
        cpu.v[7] = second;
        cpu.x[1] = end - 16;
        memory.write(Addr(end - 32), &[0x55; 32]).unwrap();
        let budget = ExecutionBudget { instructions: 2 };
        let run_interpreter = |memory: &mut AddressSpace, thread: &mut GuestThread| {
            RawInterpreter::new(&target(), memory, &mut ())
                .unwrap()
                .run(thread, budget)
                .unwrap()
        };
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        let stop = if jit {
            use bifrost_runtime::raw::{RawJit, SystemJitMemory};
            RawJit::new(&target(), &mut memory, &mut (), SystemJitMemory)
                .unwrap()
                .run(&mut thread, budget)
                .unwrap()
        } else {
            run_interpreter(&mut memory, &mut thread)
        };
        #[cfg(not(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        )))]
        let stop = run_interpreter(&mut memory, &mut thread);

        let mut data = [0; 32];
        memory.read(Addr(end - 32), &mut data).unwrap();
        let cpu = state(&thread);
        if crossing_page {
            let ExitReason::Fault(fault) = stop else {
                panic!("expected guest memory fault")
            };
            assert_eq!(fault.memory_access, Some((Addr(end), AccessKind::Write)));
            assert_eq!(cpu.pc, CODE);
            assert_eq!(cpu.x[1], end - 16);
            assert_eq!(data, [0x55; 32]);
        } else {
            assert_eq!(stop, ExitReason::BudgetExhausted);
            assert_eq!(cpu.sp, Addr(end));
            assert_eq!(cpu.v[8], first);
            assert_eq!(cpu.v[31], second);
            assert_eq!(&data[..16], &first.to_le_bytes());
            assert_eq!(&data[16..], &second.to_le_bytes());
        }
    };
    for crossing_page in [false, true] {
        execute(false, crossing_page);
        #[cfg(all(
            feature = "jit-cranelift",
            any(target_arch = "x86_64", target_arch = "aarch64"),
            any(target_os = "linux", target_os = "windows")
        ))]
        execute(true, crossing_page);
    }
}
