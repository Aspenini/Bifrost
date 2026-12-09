use bifrost_core::{AbiId, GuestAddress as Addr, GuestIsa, GuestOs, GuestTarget};
use bifrost_ir::*;

const X0: Register = Register::X86(X86Reg::Gpr(0));

fn target() -> GuestTarget {
    GuestTarget::new(
        GuestIsa::X86_64,
        GuestOs::None,
        AbiId::Bare,
        Default::default(),
    )
    .unwrap()
}

/// One instruction at `pc` that writes `value` to RAX and continues at `next`.
fn write_then_continue(pc: u64, len: u32, value: u64, next: u64) -> IrFunction {
    let at = |op| Instruction { pc: Addr(pc), op };
    IrFunction {
        target: target(),
        entry: BlockId(0),
        blocks: vec![IrBlock {
            id: BlockId(0),
            span: CodeSpan {
                start: Addr(pc),
                len,
            },
            parameters: vec![],
            instructions: vec![
                at(Op::Const {
                    out: ValueId(0),
                    ty: Type::I64,
                    bits: value.into(),
                }),
                at(Op::WriteRegister {
                    register: X0,
                    value: ValueId(0),
                }),
                at(Op::Const {
                    out: ValueId(1),
                    ty: Type::GuestAddress,
                    bits: next.into(),
                }),
            ],
            exit_pc: Addr(pc),
            exit: Exit::NextPc(ValueId(1)),
        }],
    }
}

#[test]
fn joins_fall_through_instructions_and_ends_at_a_control_transfer() {
    let mut block = BlockBuilder::new();
    assert_eq!(block.push(write_then_continue(0x10, 4, 1, 0x14)), Ok(true));
    assert_eq!(block.next_pc(), Some(Addr(0x14)));
    // A jump back to the start does not fall through.
    assert_eq!(block.push(write_then_continue(0x14, 2, 2, 0x10)), Ok(false));
    assert!(block.is_finished());
    assert_eq!(
        block.push(write_then_continue(0x16, 2, 3, 0x18)),
        Err(BlockBuildError::Finished)
    );
    assert_eq!(block.instruction_count(), 2);

    let function = block.finish().unwrap().verify().unwrap();
    let block = function.blocks().next().unwrap();
    let block = block.as_ref();
    assert_eq!(
        block.span,
        CodeSpan {
            start: Addr(0x10),
            len: 6
        }
    );
    assert_eq!(block.exit_pc, Addr(0x14));
    assert_eq!(
        block.instruction_pcs().collect::<Vec<_>>(),
        [Addr(0x10), Addr(0x14)]
    );
    assert_eq!(block.instruction_count(), 2);
    // The second instruction's values are renumbered after the first one's.
    assert_eq!(block.exit, Exit::NextPc(ValueId(3)));
}

#[test]
fn a_limit_ends_the_block_with_the_last_fall_through_exit() {
    let mut block = BlockBuilder::new();
    assert_eq!(block.push(write_then_continue(0x10, 4, 1, 0x14)), Ok(true));
    let function = block.finish().unwrap();
    assert_eq!(function.blocks[0].exit, Exit::NextPc(ValueId(1)));
    assert!(function.verify().is_ok());
    assert!(BlockBuilder::new().finish().is_none());
}

#[test]
fn rejects_discontiguous_and_multi_block_functions() {
    let mut block = BlockBuilder::new();
    block.push(write_then_continue(0x10, 4, 1, 0x14)).unwrap();
    assert_eq!(
        block.push(write_then_continue(0x20, 4, 1, 0x24)),
        Err(BlockBuildError::Discontiguous)
    );
    let mut two = write_then_continue(0x14, 4, 1, 0x18);
    let mut second = two.blocks[0].clone();
    second.id = BlockId(1);
    two.blocks.push(second);
    assert_eq!(block.push(two), Err(BlockBuildError::NotSingleBlock));
}

#[test]
fn service_exits_cannot_share_a_pc_with_operations() {
    let mut function = write_then_continue(0x10, 4, 1, 0x14);
    function.blocks[0].exit = Exit::Service { code: 1, data: 0 };
    assert_eq!(
        function.clone().verify().unwrap_err().kind,
        VerifyErrorKind::ServiceEffects
    );
    function.blocks[0].instructions.clear();
    assert!(function.verify().is_ok());
}

#[test]
fn helper_operations_verify_and_report_missing_implementations() {
    let mut function = write_then_continue(0x10, 4, 1, 0x14);
    function.blocks[0].instructions.insert(
        0,
        Instruction {
            pc: Addr(0x10),
            op: Op::Helper {
                helper: HelperId(9),
                data: 3,
            },
        },
    );
    assert!(function.verify().is_ok());
    let mut cpu = bifrost_core::CpuState::X86_64(Box::default());
    let failure = NoHelpers
        .call(HelperId(9), 3, Addr(0x10), &mut cpu)
        .unwrap_err();
    assert_eq!(failure.code, HelperFailure::UNAVAILABLE);
    assert_eq!(failure.to_string(), "IR helper 9 is unavailable");
}
