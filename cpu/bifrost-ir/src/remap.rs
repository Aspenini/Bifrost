use crate::{Edge, Exit, Op, ValueId};

impl Op {
    /// Returns the operation with every value definition and use passed through `map`.
    pub fn map_values(self, mut map: impl FnMut(ValueId) -> ValueId) -> Self {
        let mut m = |id| map(id);
        match self {
            Self::RequireFeature(_) | Self::Fence | Self::Helper { .. } => self,
            Self::ExitIf { condition, target } => Self::ExitIf {
                condition: m(condition),
                target: m(target),
            },
            Self::Deadline { out } => Self::Deadline { out: m(out) },
            Self::Const { out, ty, bits } => Self::Const {
                out: m(out),
                ty,
                bits,
            },
            Self::Int { out, op, lhs, rhs } => Self::Int {
                out: m(out),
                op,
                lhs: m(lhs),
                rhs: m(rhs),
            },
            Self::Compare {
                out,
                predicate,
                lhs,
                rhs,
            } => Self::Compare {
                out: m(out),
                predicate,
                lhs: m(lhs),
                rhs: m(rhs),
            },
            Self::Shift {
                out,
                op,
                value,
                count,
                rule,
            } => Self::Shift {
                out: m(out),
                op,
                value: m(value),
                count: m(count),
                rule,
            },
            Self::ReverseBits { out, value } => Self::ReverseBits {
                out: m(out),
                value: m(value),
            },
            Self::CountLeadingBits { out, value, sign } => Self::CountLeadingBits {
                out: m(out),
                value: m(value),
                sign,
            },
            Self::Select {
                out,
                condition,
                yes,
                no,
            } => Self::Select {
                out: m(out),
                condition: m(condition),
                yes: m(yes),
                no: m(no),
            },
            Self::IntToAddress { out, value } => Self::IntToAddress {
                out: m(out),
                value: m(value),
            },
            Self::AddressToInt { out, value } => Self::AddressToInt {
                out: m(out),
                value: m(value),
            },
            Self::IntCast { out, value, ty } => Self::IntCast {
                out: m(out),
                value: m(value),
                ty,
            },
            Self::VectorLow { out, value, ty } => Self::VectorLow {
                out: m(out),
                value: m(value),
                ty,
            },
            Self::VectorFromLow { out, value } => Self::VectorFromLow {
                out: m(out),
                value: m(value),
            },
            Self::VectorCountOnes { out, value } => Self::VectorCountOnes {
                out: m(out),
                value: m(value),
            },
            Self::VectorExtract {
                out,
                vector,
                lane,
                ty,
            } => Self::VectorExtract {
                out: m(out),
                vector: m(vector),
                lane,
                ty,
            },
            Self::VectorInsert {
                out,
                vector,
                lane,
                value,
            } => Self::VectorInsert {
                out: m(out),
                vector: m(vector),
                lane,
                value: m(value),
            },
            Self::CheckTarget {
                address,
                when,
                constraint,
            } => Self::CheckTarget {
                address: m(address),
                when: when.map(&mut m),
                constraint,
            },
            Self::CheckMemoryAlignment {
                address,
                alignment,
                access,
            } => Self::CheckMemoryAlignment {
                address: m(address),
                alignment,
                access,
            },
            Self::ReadRegister { out, register } => Self::ReadRegister {
                out: m(out),
                register,
            },
            Self::WriteRegister { register, value } => Self::WriteRegister {
                register,
                value: m(value),
            },
            Self::Guard {
                out,
                address,
                access,
                layout,
            } => Self::Guard {
                out: m(out),
                address: m(address),
                access,
                layout,
            },
            Self::Load { out, guard, layout } => Self::Load {
                out: m(out),
                guard: m(guard),
                layout,
            },
            Self::Store {
                guard,
                value,
                layout,
            } => Self::Store {
                guard: m(guard),
                value: m(value),
                layout,
            },
            Self::CompareExchange {
                out,
                guard,
                expected,
                replacement,
                layout,
            } => Self::CompareExchange {
                out: m(out),
                guard: m(guard),
                expected: m(expected),
                replacement: m(replacement),
                layout,
            },
            Self::AtomicSwap {
                out,
                guard,
                replacement,
                layout,
            } => Self::AtomicSwap {
                out: m(out),
                guard: m(guard),
                replacement: m(replacement),
                layout,
            },
            Self::AtomicAdd {
                out,
                guard,
                addend,
                layout,
            } => Self::AtomicAdd {
                out: m(out),
                guard: m(guard),
                addend: m(addend),
                layout,
            },
            Self::AtomicBitUpdate {
                out,
                guard,
                mask,
                set,
                layout,
            } => Self::AtomicBitUpdate {
                out: m(out),
                guard: m(guard),
                mask: m(mask),
                set,
                layout,
            },
            Self::LoadPair64 {
                first,
                second,
                guard,
            } => Self::LoadPair64 {
                first: m(first),
                second: m(second),
                guard: m(guard),
            },
            Self::StorePair64 {
                first,
                second,
                guard,
            } => Self::StorePair64 {
                first: m(first),
                second: m(second),
                guard: m(guard),
            },
            Self::LoadPair128 {
                first,
                second,
                guard,
            } => Self::LoadPair128 {
                first: m(first),
                second: m(second),
                guard: m(guard),
            },
            Self::StorePair128 {
                first,
                second,
                guard,
            } => Self::StorePair128 {
                first: m(first),
                second: m(second),
                guard: m(guard),
            },
        }
    }
}

impl Exit {
    /// Returns the exit with every value use passed through `map`.
    pub fn map_values(self, mut map: impl FnMut(ValueId) -> ValueId) -> Self {
        let mut edge = |edge: Edge| Edge {
            target: edge.target,
            args: edge.args.into_iter().map(&mut map).collect(),
        };
        match self {
            Self::Jump(target) => Self::Jump(edge(target)),
            Self::Branch { condition, yes, no } => {
                let yes = edge(yes);
                let no = edge(no);
                Self::Branch {
                    condition: map(condition),
                    yes,
                    no,
                }
            }
            Self::NextPc(pc) => Self::NextPc(map(pc)),
            Self::Trap { .. } | Self::Fault(_) | Self::Service { .. } => self,
        }
    }
}
