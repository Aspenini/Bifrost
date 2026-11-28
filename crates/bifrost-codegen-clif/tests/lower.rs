#![cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]

use bifrost_codegen::{CodegenBackend, CodegenOptions};
use bifrost_codegen_clif::{CompileError, Compiler};
use bifrost_core::{GuestAddress, HostTarget};
use bifrost_decoder_x86::decode;
use bifrost_lifter_x86::X86Lifter;
use bifrost_testkit::{scalar_ir, x86::ARITHMETIC};

#[test]
fn emits_machine_code_and_guest_pc_maps_for_scalar_fixtures() {
    let mut compiler = Compiler::new().unwrap();
    assert_eq!(compiler.target(), HostTarget::current().isa);
    let pc = GuestAddress(0x1000);
    for bytes in ARITHMETIC.iter().map(|case| case.bytes).chain([
        &[0x74, 2][..],
        &[0xeb, 0xfc],
        &[0x0f, 0x0b],
        &[0x90],
    ]) {
        let decoded = decode(bytes, pc).unwrap();
        let function = X86Lifter
            .lift(&decoded, &Default::default())
            .unwrap()
            .verify()
            .unwrap();
        let block = function.blocks().next().unwrap();
        let code = compiler
            .compile(&block, &CodegenOptions::default())
            .unwrap();
        assert_eq!(code.guest_span(), block.as_ref().span);
        assert!(!code.bytes().is_empty());
        assert_eq!(code.guest_pc_at(0), Some(pc));
        assert_eq!(code.guest_pc_at(code.bytes().len() - 1), Some(pc));
        assert_eq!(code.guest_pc_at(code.bytes().len()), None);
    }
}

struct Code(&'static [u8]);

impl bifrost_core::GuestMemoryRead for Code {
    fn read(
        &self,
        address: GuestAddress,
        output: &mut [u8],
    ) -> Result<(), bifrost_core::MemoryError> {
        self.fetch(address, output)
    }

    fn fetch(
        &self,
        address: GuestAddress,
        output: &mut [u8],
    ) -> Result<(), bifrost_core::MemoryError> {
        let start = (address.0 - 0x1000) as usize;
        let bytes = self
            .0
            .get(start..start + output.len())
            .ok_or(bifrost_core::MemoryError::Unmapped(address))?;
        output.copy_from_slice(bytes);
        Ok(())
    }
}

#[test]
fn maps_host_code_to_each_instruction_of_a_multi_instruction_block() {
    use bifrost_ir::InstructionLifter;

    // add rax, rbx; sub rax, rbx; add rax, -1; jmp -4
    let memory = Code(&[
        0x48, 0x01, 0xd8, 0x48, 0x29, 0xd8, 0x48, 0x83, 0xc0, 0xff, 0xeb, 0xfc,
    ]);
    let pc = GuestAddress(0x1000);
    let function = X86Lifter
        .lift_block(&memory, pc, &Default::default())
        .unwrap()
        .verify()
        .unwrap();
    let block = function.blocks().next().unwrap();
    let code = Compiler::new()
        .unwrap()
        .compile(&block, &CodegenOptions::default())
        .unwrap();
    let pcs = [0x1000, 0x1003, 0x1006, 0x100a].map(GuestAddress);
    assert_eq!(code.guest_pcs(), pcs);
    assert_eq!(code.guest_span().len, 12);
    let mapped: std::collections::BTreeSet<_> = (0..code.bytes().len())
        .filter_map(|offset| code.guest_pc_at(offset))
        .collect();
    assert!(mapped.iter().all(|pc| pcs.contains(pc)));
    assert!(mapped.len() >= 3, "host code maps to {mapped:?}");
}

#[test]
fn refuses_wide_integers_outside_the_scalar_subset() {
    let mut function = scalar_ir();
    function.blocks[0].instructions.insert(
        0,
        bifrost_ir::Instruction {
            pc: GuestAddress(0x1000),
            op: bifrost_ir::Op::Const {
                out: bifrost_ir::ValueId(1000),
                ty: bifrost_ir::Type::I128,
                bits: u128::MAX,
            },
        },
    );
    let function = function.verify().unwrap();
    let block = function.blocks().next().unwrap();
    assert!(matches!(
        Compiler::new()
            .unwrap()
            .compile(&block, &CodegenOptions::default()),
        Err(CompileError::UnsupportedOperation {
            pc: GuestAddress(0x1000),
            ..
        })
    ));
}
