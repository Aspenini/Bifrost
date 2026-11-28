use bifrost_core::GuestAddress as Addr;
use bifrost_decoder_arm64::{DecodeError, Operand, Operation, Reg, decode};

fn op(word: u32) -> Operation {
    let decoded = decode(word.to_le_bytes(), Addr(0x1000)).unwrap();
    assert_eq!(decoded.bytes(), word.to_le_bytes());
    assert_eq!(decoded.next_pc(), Addr(0x1004));
    decoded.operation()
}

#[test]
fn distinguishes_sp_and_zero_and_sign_extends_branch_targets() {
    assert_eq!(
        op(0x9140_07ff),
        Operation::Arithmetic {
            dst: Reg::Sp,
            lhs: Reg::Sp,
            rhs: Operand::Immediate(4096),
            sub: false,
            flags: false
        }
    );
    assert_eq!(
        op(0xeb01_001f),
        Operation::Arithmetic {
            dst: Reg::Zero,
            lhs: Reg::X(0),
            rhs: Operand::Register(Reg::X(1)),
            sub: true,
            flags: true
        }
    );
    assert_eq!(
        op(0x17ff_ffff),
        Operation::Branch {
            target: Addr(0xffc),
            link: false
        }
    );
    assert_eq!(
        op(0x54ff_ffe1),
        Operation::BranchFlags {
            target: Addr(0xffc),
            condition: 1
        }
    );
    assert_eq!(
        op(0xf940_0420),
        Operation::Memory {
            reg: Reg::X(0),
            base: Reg::X(1),
            offset: 8,
            load: true
        }
    );
}

#[test]
fn rejects_other_forms_and_unaligned_fetches() {
    assert_eq!(op(0x8bc1_0400), Operation::Undefined); // reserved ROR form of add
    assert_eq!(
        op(0xf940_03e0),
        Operation::Memory {
            reg: Reg::X(0),
            base: Reg::Sp,
            offset: 0,
            load: true
        }
    ); // ldr x0,[sp]
    assert_eq!(op(0xd400_0002), Operation::Unsupported); // hvc #0
    assert_eq!(op(0x0000_1234), Operation::Undefined);
    assert_eq!(op(0xd503_3bbf), Operation::Fence);
    assert_eq!(op(0xd503_3b9f), Operation::Fence);
    assert_eq!(op(0xd503_3f9f), Operation::Fence);
    assert_eq!(op(0xd503_3fdf), Operation::InstructionSyncBarrier);
    assert_eq!(
        decode([0; 4], Addr(1)),
        Err(DecodeError::Alignment(Addr(1)))
    );
}

#[test]
fn identifies_pointer_strip_registers_and_address_classes() {
    use bifrost_core::{
        Arm64PointerAction, Arm64PointerAuth, Arm64PointerKey, Arm64PointerModifier,
    };
    for (word, key, pointer_register) in [
        (0xd503_20ff, Arm64PointerKey::InstructionA, 30),
        (0xdac1_43e0, Arm64PointerKey::InstructionA, 0),
        (0xdac1_47e1, Arm64PointerKey::DataA, 1),
    ] {
        assert_eq!(
            op(word),
            Operation::PointerAuth(Arm64PointerAuth {
                action: Arm64PointerAction::Strip,
                key,
                pointer_register,
                modifier: Arm64PointerModifier::Zero,
            })
        );
    }
}

#[test]
fn decodes_the_full_supervisor_call_immediate() {
    assert_eq!(
        op(0xd41f_ffe1),
        Operation::SupervisorCall { immediate: 0xffff }
    );
}

#[test]
fn forms_pc_relative_addresses_for_adr_and_adrp() {
    for (word, expected) in [
        (0x1000_0040u32, 0x245c),
        (0x10ff_ffe0, 0x2450),
        (0xb000_0000, 0x3000),
        (0xf0ff_ffe0, 0x1000),
    ] {
        let decoded = decode(word.to_le_bytes(), Addr(0x2454)).unwrap();
        assert_eq!(
            decoded.operation(),
            Operation::Move {
                dst: Reg::X(0),
                src: Operand::Immediate(expected),
            }
        );
    }
}

#[test]
fn rejects_reserved_logical_immediate_masks() {
    assert_eq!(op(0x3240_0000), Operation::Undefined); // 32-bit form with N=1
    assert_eq!(op(0xb240_fc00), Operation::Undefined); // all-one element
    assert_eq!(op(0xb200_fc00), Operation::Undefined); // no element size
}

#[test]
fn decodes_scalar_float_minimum_and_maximum_but_not_half_precision() {
    use bifrost_decoder_arm64::{FloatBinary, FloatBinaryKind};

    for (word, double, kind) in [
        (0x1e21_4806, false, FloatBinaryKind::Maximum), // fmax s6,s0,s1
        (0x1e64_5867, true, FloatBinaryKind::Minimum),  // fmin d7,d3,d4
        (0x1e21_6802, false, FloatBinaryKind::MaximumNumber), // fmaxnm s2,s0,s1
        (0x1e64_7865, true, FloatBinaryKind::MinimumNumber), // fminnm d5,d3,d4
    ] {
        assert_eq!(
            op(word),
            Operation::FloatBinary(FloatBinary {
                dst: (word & 31) as u8,
                lhs: ((word >> 5) & 31) as u8,
                rhs: ((word >> 16) & 31) as u8,
                double,
                kind,
            })
        );
    }
    assert_eq!(op(0x1ee1_6802), Operation::Unsupported); // fmaxnm h2,h0,h1
}

#[test]
fn decodes_fixed_point_conversions_with_their_fraction_bits() {
    use bifrost_decoder_arm64::{FloatToInteger, IntegerToFloat};

    assert_eq!(
        op(0x1e19_e049), // fcvtzu w9,s2,#8
        Operation::FloatToInteger(FloatToInteger {
            dst: 9,
            src: 2,
            word: true,
            double: false,
            signed: false,
            lanes: 0,
            fraction_bits: 8,
        })
    );
    assert_eq!(
        op(0x9e42_0020), // scvtf d0,x1,#64
        Operation::IntegerToFloat(IntegerToFloat {
            dst: 0,
            src: 1,
            word: false,
            double: true,
            signed: true,
            lanes: 0,
            fraction_bits: 64,
        })
    );
    // W-register forms allow at most 32 fractional bits.
    assert_eq!(op(0x1e18_7c00), Operation::Undefined); // fcvtzs w0,s0,#33
    assert_eq!(op(0x1ed8_e049), Operation::Unsupported); // fcvtzs w9,h2,#8
}

#[test]
fn decodes_float_conditional_select_but_not_half_precision() {
    assert_eq!(
        op(0x1e21_cc61), // fcsel s1,s3,s1,gt
        Operation::FloatConditionalSelect {
            dst: 1,
            lhs: 3,
            rhs: 1,
            condition: 12,
            double: false,
        }
    );
    assert_eq!(op(0x1ee1_cc61), Operation::Unsupported); // fcsel h1,h3,h1,gt
}

#[test]
fn decodes_vector_register_offset_transfers() {
    use bifrost_decoder_arm64::AddressExtend;

    assert_eq!(
        op(0x3ca4_7820), // str q0,[x1,x4,lsl #4]
        Operation::VectorRegisterOffsetMemory {
            reg: 0,
            base: Reg::X(1),
            index: Reg::X(4),
            extend: AddressExtend::Doubleword,
            scale: true,
            size_log2: 4,
            load: false,
        }
    );
    assert_eq!(
        op(0xbc6a_5962), // ldr s2,[x11,w10,uxtw #2]
        Operation::VectorRegisterOffsetMemory {
            reg: 2,
            base: Reg::X(11),
            index: Reg::X(10),
            extend: AddressExtend::UnsignedWord,
            scale: true,
            size_log2: 2,
            load: true,
        }
    );
    assert_eq!(op(0x3c63_0820), Operation::Undefined); // reserved extend option
    assert_eq!(op(0x7ce3_6820), Operation::Undefined); // 128-bit access with size 01
}

#[test]
fn decodes_vector_element_reversal_within_its_container() {
    assert_eq!(
        op(0x0ea0_0800), // rev64 v0.2s,v0.2s
        Operation::VectorReverse {
            dst: 0,
            src: 0,
            size_log2: 2,
            container_log2: 3,
            full_width: false,
        }
    );
    assert_eq!(
        op(0x6e20_0841), // rev32 v1.16b,v2.16b
        Operation::VectorReverse {
            dst: 1,
            src: 2,
            size_log2: 0,
            container_log2: 2,
            full_width: true,
        }
    );
    assert_eq!(op(0x0ee0_0800), Operation::Undefined); // rev64 with 64-bit elements
    assert_eq!(op(0x6ea0_0841), Operation::Undefined); // rev32 with 32-bit elements
    assert_eq!(op(0x4e60_1841), Operation::Undefined); // rev16 with 16-bit elements
}

#[test]
fn rejects_reserved_vector_integer_and_element_move_forms() {
    use bifrost_decoder_arm64::{VectorIntegerKind, VectorLogicalKind};

    assert_eq!(
        op(0x4ea2_3400), // cmgt v0.4s,v0.4s,v2.4s
        Operation::VectorInteger {
            dst: 0,
            lhs: 0,
            rhs: 2,
            size_log2: 2,
            full_width: true,
            kind: VectorIntegerKind::CompareSignedGreater,
        }
    );
    assert_eq!(
        op(0x6ea0_1c61), // bit v1.16b,v3.16b,v0.16b
        Operation::VectorLogical {
            dst: 1,
            lhs: 3,
            rhs: 0,
            full_width: true,
            kind: VectorLogicalKind::InsertIfTrue,
        }
    );
    assert_eq!(op(0x0ee0_8400), Operation::Undefined); // add with one 64-bit lane
    assert_eq!(op(0x4ee0_9c00), Operation::Undefined); // mul v0.2d
    assert_eq!(op(0x0e08_3c00), Operation::Undefined); // umov w0,v0.d[0]
    assert_eq!(op(0x0e08_0c00), Operation::Undefined); // dup with one 64-bit lane
    assert_eq!(op(0x4e20_d400), Operation::Unsupported); // fadd v0.4s stays with the FP group
}
