use crate::{BlockId, CodeSpan, Exit, Instruction, IrBlock, IrFunction, Op, Type, ValueId};
use bifrost_core::{GuestAddress, GuestTarget};

/// Joins single-instruction functions into one straight-line block.
///
/// Each appended function must be a single block without parameters that starts where the
/// previous instruction ended. An instruction whose exit returns the constant address of the
/// next instruction falls through, and its exit constant stays in the block so every guest
/// instruction keeps at least one operation at its PC. Any other exit ends the block.
#[derive(Debug, Default)]
pub struct BlockBuilder {
    target: Option<GuestTarget>,
    span: Option<CodeSpan>,
    instructions: Vec<Instruction>,
    next_value: u32,
    count: u32,
    end: Option<(GuestAddress, Exit)>,
    fallthrough: Option<(GuestAddress, ValueId)>,
}

/// The reason [`BlockBuilder::push`] rejected a function.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BlockBuildError {
    /// The block already ends with a non-fall-through exit.
    Finished,
    /// The function is not a single block without parameters.
    NotSingleBlock,
    /// The function does not start at the end of the current block or targets another guest.
    Discontiguous,
}

impl BlockBuilder {
    pub fn new() -> Self {
        Self::default()
    }

    /// The number of guest instructions appended so far.
    pub const fn instruction_count(&self) -> u32 {
        self.count
    }

    /// Whether the last appended instruction ended the block.
    pub const fn is_finished(&self) -> bool {
        self.end.is_some()
    }

    /// The guest address after the last appended instruction.
    pub fn next_pc(&self) -> Option<GuestAddress> {
        let span = self.span?;
        span.start.checked_add(u64::from(span.len))
    }

    /// Appends one lifted guest instruction and returns whether the block can continue.
    pub fn push(&mut self, function: IrFunction) -> Result<bool, BlockBuildError> {
        if self.is_finished() {
            return Err(BlockBuildError::Finished);
        }
        let IrFunction {
            target,
            entry,
            mut blocks,
        } = function;
        let block = match blocks.pop() {
            Some(block)
                if blocks.is_empty() && block.id == entry && block.parameters.is_empty() =>
            {
                block
            }
            _ => return Err(BlockBuildError::NotSingleBlock),
        };
        if self.target.as_ref().is_some_and(|known| *known != target)
            || self.next_pc().is_some_and(|next| next != block.span.start)
        {
            return Err(BlockBuildError::Discontiguous);
        }
        let len = match self.span {
            Some(span) => span
                .len
                .checked_add(block.span.len)
                .ok_or(BlockBuildError::Discontiguous)?,
            None => block.span.len,
        };
        let span = CodeSpan {
            start: self.span.map_or(block.span.start, |span| span.start),
            len,
        };
        let end = span
            .start
            .checked_add(u64::from(len))
            .ok_or(BlockBuildError::Discontiguous)?;

        let base = self.next_value;
        let mut highest = base;
        let mut map = |id: ValueId| {
            let mapped = ValueId(base.saturating_add(id.0));
            highest = highest.max(mapped.0.saturating_add(1));
            mapped
        };
        let start = self.instructions.len();
        self.instructions.extend(
            block
                .instructions
                .into_iter()
                .map(|instruction| Instruction {
                    pc: instruction.pc,
                    op: instruction.op.map_values(&mut map),
                }),
        );
        let exit = block.exit.map_values(&mut map);
        self.next_value = highest;
        self.target = Some(target);
        self.span = Some(span);
        self.count += 1;
        self.fallthrough = None;

        if let Exit::NextPc(value) = exit
            && self.instructions[start..].iter().any(|instruction| {
                instruction.op
                    == Op::Const {
                        out: value,
                        ty: Type::GuestAddress,
                        bits: u128::from(end.0),
                    }
            })
        {
            self.fallthrough = Some((block.exit_pc, value));
            return Ok(true);
        }
        self.end = Some((block.exit_pc, exit));
        Ok(false)
    }

    /// Returns the assembled single-block function, or `None` if nothing was appended.
    pub fn finish(self) -> Option<IrFunction> {
        let (exit_pc, exit) = match (self.end, self.fallthrough) {
            (Some(end), _) => end,
            (None, Some((pc, value))) => (pc, Exit::NextPc(value)),
            (None, None) => return None,
        };
        Some(IrFunction {
            target: self.target?,
            entry: BlockId(0),
            blocks: vec![IrBlock {
                id: BlockId(0),
                span: self.span?,
                parameters: Vec::new(),
                instructions: self.instructions,
                exit_pc,
                exit,
            }],
        })
    }
}
