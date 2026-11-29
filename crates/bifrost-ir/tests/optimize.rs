use bifrost_core::{AbiId, GuestAddress as Addr, GuestIsa, GuestOs, GuestTarget};
use bifrost_ir::*;

const RAX: Register = Register::X86(X86Reg::Gpr(0));
const RBX: Register = Register::X86(X86Reg::Gpr(3));

fn target() -> GuestTarget {
    GuestTarget::new(
        GuestIsa::X86_64,
        GuestOs::None,
        AbiId::Bare,
        Default::default(),
    )
    .unwrap()
}

/// A block of `(pc, op)` operations that dispatches to the value `next`.
fn block(ops: Vec<(u64, Op)>, next: ValueId) -> IrFunction {
    let exit_pc = ops.last().map_or(0x10, |(pc, _)| *pc);
    IrFunction {
        target: target(),
        entry: BlockId(0),
        blocks: vec![IrBlock {
            id: BlockId(0),
            span: CodeSpan {
                start: Addr(0x10),
                len: (exit_pc - 0x10 + 1) as u32,
            },
            parameters: vec![],
            instructions: ops
                .into_iter()
                .map(|(pc, op)| Instruction { pc: Addr(pc), op })
                .collect(),
            exit_pc: Addr(exit_pc),
            exit: Exit::NextPc(next),
        }],
    }
}

fn konst(out: u32, ty: Type, bits: u128) -> Op {
    Op::Const {
        out: ValueId(out),
        ty,
        bits,
    }
}

fn int(out: u32, op: IntOp, lhs: u32, rhs: u32) -> Op {
    Op::Int {
        out: ValueId(out),
        op,
        lhs: ValueId(lhs),
        rhs: ValueId(rhs),
    }
}

fn write(register: Register, value: u32) -> Op {
    Op::WriteRegister {
        register,
        value: ValueId(value),
    }
}

fn read(out: u32, register: Register) -> Op {
    Op::ReadRegister {
        out: ValueId(out),
        register,
    }
}

fn next(out: u32) -> Op {
    konst(out, Type::GuestAddress, 0x20)
}

fn written(function: &IrFunction, register: Register) -> Vec<Op> {
    let block = &function.blocks[0];
    block
        .instructions
        .iter()
        .filter_map(|instruction| match instruction.op {
            Op::WriteRegister { register: r, value } if r == register => {
                block.instructions.iter().find_map(|definition| {
                    let op = definition.op;
                    let mut defines = false;
                    let _ = op.map_values(|id| {
                        defines |= id == value;
                        id
                    });
                    (defines && !matches!(op, Op::WriteRegister { .. })).then_some(op)
                })
            }
            _ => None,
        })
        .collect()
}

#[test]
fn folds_constant_arithmetic_with_interpreter_semantics() {
    let mut function = block(
        vec![
            (0x10, konst(0, Type::I8, 0xf0)),
            (0x10, konst(1, Type::I8, 0x20)),
            (0x10, int(2, IntOp::Add, 0, 1)),
            (
                0x10,
                Op::IntCast {
                    out: ValueId(3),
                    value: ValueId(2),
                    ty: Type::I64,
                },
            ),
            (0x10, write(RAX, 3)),
            (0x10, next(4)),
        ],
        ValueId(4),
    );
    let removed = optimize(&mut function);
    assert_eq!(removed, 3);
    // 0xf0 + 0x20 wraps to 0x10 in eight bits.
    assert_eq!(written(&function, RAX), vec![konst(3, Type::I64, 0x10)]);
    function.verify().unwrap();
}

#[test]
fn simplifies_identities_and_forwards_selects() {
    let mut function = block(
        vec![
            (0x10, read(0, RBX)),
            (0x10, konst(1, Type::I64, 0)),
            (0x10, int(2, IntOp::Add, 0, 1)),
            (0x10, int(3, IntOp::And, 1, 2)),
            (0x10, konst(4, Type::I1, 1)),
            (
                0x10,
                Op::Select {
                    out: ValueId(5),
                    condition: ValueId(4),
                    yes: ValueId(2),
                    no: ValueId(3),
                },
            ),
            (0x10, write(RAX, 5)),
            (0x10, write(RBX, 3)),
            (0x10, next(6)),
        ],
        ValueId(6),
    );
    optimize(&mut function);
    // RBX + 0 is RBX, and 0 & x is 0.
    assert_eq!(written(&function, RAX), vec![read(0, RBX)]);
    assert_eq!(written(&function, RBX), vec![konst(3, Type::I64, 0)]);
    function.verify().unwrap();
}

#[test]
fn removes_side_exits_that_never_leave() {
    let mut function = block(
        vec![
            (0x10, konst(0, Type::I64, 3)),
            (0x10, konst(1, Type::I64, 4)),
            (
                0x10,
                Op::Compare {
                    out: ValueId(2),
                    predicate: IntPredicate::UnsignedLt,
                    lhs: ValueId(1),
                    rhs: ValueId(0),
                },
            ),
            (0x10, next(3)),
            (
                0x10,
                Op::ExitIf {
                    condition: ValueId(2),
                    target: ValueId(3),
                },
            ),
            (0x10, write(RAX, 0)),
            (0x10, next(4)),
        ],
        ValueId(4),
    );
    optimize(&mut function);
    let ops: Vec<Op> = function.blocks[0]
        .instructions
        .iter()
        .map(|instruction| instruction.op)
        .collect();
    assert!(!ops.iter().any(|op| matches!(op, Op::ExitIf { .. })));
    function.verify().unwrap();
}

#[test]
fn every_guest_instruction_keeps_an_operation() {
    // The instruction at 0x11 computes a value nobody uses.
    let mut function = block(
        vec![
            (0x10, read(0, RBX)),
            (0x10, write(RAX, 0)),
            (0x11, read(1, RAX)),
            (0x11, konst(2, Type::I64, 1)),
            (0x11, int(3, IntOp::Add, 1, 2)),
            (0x12, next(4)),
        ],
        ValueId(4),
    );
    let count = function.blocks[0].instruction_count();
    optimize(&mut function);
    assert_eq!(function.blocks[0].instruction_count(), count);
    let at_11: Vec<Op> = function.blocks[0]
        .instructions
        .iter()
        .filter(|instruction| instruction.pc == Addr(0x11))
        .map(|instruction| instruction.op)
        .collect();
    assert_eq!(at_11, vec![read(1, RAX)]);
    function.verify().unwrap();
}

#[test]
fn keeps_effects_and_register_reads_in_order() {
    let mut function = block(
        vec![
            (0x10, read(0, RAX)),
            (0x10, konst(1, Type::I64, 1)),
            (0x10, int(2, IntOp::Add, 0, 1)),
            (0x10, write(RAX, 2)),
            (0x11, read(3, RAX)),
            (0x11, write(RBX, 3)),
            (0x11, next(4)),
        ],
        ValueId(4),
    );
    assert_eq!(optimize(&mut function), 0);
    function.verify().unwrap();
}
