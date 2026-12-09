//! A small typed shader IR for translating guest GPU programs.
//!
//! A [`Module`] is one straight-line function in SSA form: each operation defines one value
//! from values defined before it, and the module returns a list of output values. Branches are
//! expressed with [`Op::Select`], which covers the fixed-function and early programmable
//! stages that console GPUs expose. [`Module::validate`] checks operands and types once, and
//! backends accept only the resulting [`ValidatedModule`].
//!
//! Two backends ship with the crate: [`evaluate`], a reference interpreter that defines the
//! IR's semantics and checks translations in tests, and [`wgsl::WgslBackend`], which writes a
//! WGSL fragment shader. Guest shader decoders implement [`ShaderFrontend`]; host APIs
//! implement [`ShaderBackend`].
#![no_std]

extern crate alloc;

use alloc::vec::Vec;
use core::fmt;

mod eval;
pub mod wgsl;

pub use eval::{EvalError, Value, evaluate};

/// The element type of a value.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum Scalar {
    F32,
    I32,
    Bool,
}

/// A scalar or a vector of two to four lanes.
#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub struct Type {
    pub scalar: Scalar,
    pub lanes: u8,
}

impl Type {
    pub const F32: Self = Self::new(Scalar::F32, 1);
    pub const I32: Self = Self::new(Scalar::I32, 1);
    pub const BOOL: Self = Self::new(Scalar::Bool, 1);
    pub const VEC2: Self = Self::new(Scalar::F32, 2);
    pub const VEC3: Self = Self::new(Scalar::F32, 3);
    pub const VEC4: Self = Self::new(Scalar::F32, 4);

    pub const fn new(scalar: Scalar, lanes: u8) -> Self {
        Self { scalar, lanes }
    }

    const fn valid(self) -> bool {
        self.lanes >= 1 && self.lanes <= 4
    }

    #[must_use]
    pub const fn with_scalar(self, scalar: Scalar) -> Self {
        Self::new(scalar, self.lanes)
    }
}

/// A value defined by an operation, numbered by the operation's position.
#[derive(Clone, Copy, Debug, Eq, Hash, Ord, PartialEq, PartialOrd)]
pub struct ValueId(pub u32);

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum UnaryOp {
    Neg,
    Abs,
    /// Floats only.
    Floor,
    /// `x - floor(x)`. Floats only.
    Fract,
    /// Floats only.
    Sqrt,
    /// Booleans only.
    Not,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum BinaryOp {
    Add,
    Sub,
    Mul,
    /// Integer division truncates. Division by zero returns the dividend, and `i32::MIN / -1`
    /// returns `i32::MIN`, as in WGSL.
    Div,
    Min,
    Max,
    /// Booleans only.
    And,
    /// Booleans only.
    Or,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
pub enum CompareOp {
    Eq,
    Ne,
    Lt,
    Le,
    Gt,
    Ge,
}

/// An operation defining one value.
#[derive(Clone, Debug, PartialEq)]
pub enum Op {
    /// A constant; each lane is the bit pattern of an `f32`, an `i32`, or 0 or 1 for `bool`.
    Const {
        ty: Type,
        bits: [u32; 4],
    },
    /// A per-invocation input, such as an interpolated vertex attribute.
    Input(u16),
    /// A value uniform across invocations, such as a register or constant buffer entry.
    Uniform(u16),
    Unary(UnaryOp, ValueId),
    /// Operands have the same type, or one is a scalar of the other's element type.
    Binary(BinaryOp, ValueId, ValueId),
    /// Lane-wise comparison producing booleans.
    Compare(CompareOp, ValueId, ValueId),
    /// Lane-wise choice; the condition has one lane or as many as the operands.
    Select {
        condition: ValueId,
        then: ValueId,
        otherwise: ValueId,
    },
    /// The dot product of two float vectors.
    Dot(ValueId, ValueId),
    /// A vector from scalars of one element type.
    Construct(Vec<ValueId>),
    Extract {
        vector: ValueId,
        lane: u8,
    },
    Splat {
        scalar: ValueId,
        lanes: u8,
    },
    /// Lane-wise conversion. Floats convert to integers by truncating and saturating, with
    /// NaN as 0, and any value converts to `bool` as "not zero".
    Convert {
        value: ValueId,
        to: Scalar,
    },
    /// `a + (b - a) * t` on floats.
    Mix {
        a: ValueId,
        b: ValueId,
        t: ValueId,
    },
    /// `min(max(value, low), high)`.
    Clamp {
        value: ValueId,
        low: ValueId,
        high: ValueId,
    },
}

/// A straight-line shader function.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Module {
    pub inputs: Vec<Type>,
    pub uniforms: Vec<Type>,
    pub body: Vec<Op>,
    pub outputs: Vec<ValueId>,
}

impl Module {
    /// Appends an operation and returns the value it defines.
    pub fn push(&mut self, op: Op) -> ValueId {
        self.body.push(op);
        ValueId(self.body.len() as u32 - 1)
    }

    pub fn constant_f32(&mut self, values: &[f32]) -> ValueId {
        let mut bits = [0; 4];
        for (lane, value) in bits.iter_mut().zip(values) {
            *lane = value.to_bits();
        }
        self.push(Op::Const {
            ty: Type::new(Scalar::F32, values.len() as u8),
            bits,
        })
    }

    pub fn validate(self) -> Result<ValidatedModule, ShaderError> {
        let types = validate::types(&self)?;
        Ok(ValidatedModule {
            module: self,
            types,
        })
    }
}

/// A module whose operands and types have been checked.
#[derive(Clone, Debug, PartialEq)]
pub struct ValidatedModule {
    module: Module,
    types: Vec<Type>,
}

impl ValidatedModule {
    pub const fn module(&self) -> &Module {
        &self.module
    }

    pub fn ty(&self, value: ValueId) -> Type {
        self.types[value.0 as usize]
    }

    pub fn output_types(&self) -> Vec<Type> {
        self.module
            .outputs
            .iter()
            .map(|&value| self.ty(value))
            .collect()
    }
}

/// The first invalid operation of a module, or an invalid signature.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ShaderError {
    /// Operation `at` uses a value that is not defined before it.
    Undefined { at: usize, value: ValueId },
    /// Operation `at` has operands or a result of the wrong type.
    Type { at: usize, reason: &'static str },
    /// An input or uniform index past the declared list.
    Interface { at: usize },
    /// A declared type with no lanes or more than four.
    Shape,
    /// An output names an undefined value.
    Output(ValueId),
}

impl fmt::Display for ShaderError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Undefined { at, value } => {
                write!(formatter, "operation {at} uses undefined value {}", value.0)
            }
            Self::Type { at, reason } => write!(formatter, "operation {at}: {reason}"),
            Self::Interface { at } => {
                write!(
                    formatter,
                    "operation {at} names an undeclared input or uniform"
                )
            }
            Self::Shape => formatter.write_str("types have one to four lanes"),
            Self::Output(value) => write!(formatter, "output names undefined value {}", value.0),
        }
    }
}

impl core::error::Error for ShaderError {}

mod validate {
    use super::*;

    pub(super) fn types(module: &Module) -> Result<Vec<Type>, ShaderError> {
        if !module
            .inputs
            .iter()
            .chain(&module.uniforms)
            .all(|ty| ty.valid())
        {
            return Err(ShaderError::Shape);
        }
        let mut types: Vec<Type> = Vec::with_capacity(module.body.len());
        for (at, op) in module.body.iter().enumerate() {
            let get = |value: ValueId| {
                types
                    .get(value.0 as usize)
                    .copied()
                    .ok_or(ShaderError::Undefined { at, value })
            };
            let fail = |reason| Err(ShaderError::Type { at, reason });
            let ty = match op {
                Op::Const { ty, bits } => {
                    if !ty.valid() {
                        return Err(ShaderError::Shape);
                    }
                    if ty.scalar == Scalar::Bool
                        && bits[..usize::from(ty.lanes)].iter().any(|&bit| bit > 1)
                    {
                        return fail("boolean constants are 0 or 1");
                    }
                    *ty
                }
                Op::Input(index) => *module
                    .inputs
                    .get(usize::from(*index))
                    .ok_or(ShaderError::Interface { at })?,
                Op::Uniform(index) => *module
                    .uniforms
                    .get(usize::from(*index))
                    .ok_or(ShaderError::Interface { at })?,
                Op::Unary(op, value) => {
                    let ty = get(*value)?;
                    let allowed = match op {
                        UnaryOp::Neg | UnaryOp::Abs => ty.scalar != Scalar::Bool,
                        UnaryOp::Floor | UnaryOp::Fract | UnaryOp::Sqrt => ty.scalar == Scalar::F32,
                        UnaryOp::Not => ty.scalar == Scalar::Bool,
                    };
                    if !allowed {
                        return fail("unary operand has the wrong element type");
                    }
                    ty
                }
                Op::Binary(op, a, b) => {
                    let ty = broadcast(get(*a)?, get(*b)?).ok_or(ShaderError::Type {
                        at,
                        reason: "binary operands differ in type",
                    })?;
                    let logical = matches!(op, BinaryOp::And | BinaryOp::Or);
                    if logical != (ty.scalar == Scalar::Bool) {
                        return fail("logical operators take booleans and arithmetic does not");
                    }
                    ty
                }
                Op::Compare(op, a, b) => {
                    let ty = broadcast(get(*a)?, get(*b)?).ok_or(ShaderError::Type {
                        at,
                        reason: "compared operands differ in type",
                    })?;
                    if ty.scalar == Scalar::Bool && !matches!(op, CompareOp::Eq | CompareOp::Ne) {
                        return fail("booleans are only compared for equality");
                    }
                    ty.with_scalar(Scalar::Bool)
                }
                Op::Select {
                    condition,
                    then,
                    otherwise,
                } => {
                    let (condition, then, otherwise) =
                        (get(*condition)?, get(*then)?, get(*otherwise)?);
                    if then != otherwise {
                        return fail("selected values differ in type");
                    }
                    if condition.scalar != Scalar::Bool
                        || (condition.lanes != 1 && condition.lanes != then.lanes)
                    {
                        return fail("the condition is one boolean or one per lane");
                    }
                    then
                }
                Op::Dot(a, b) => {
                    let (a, b) = (get(*a)?, get(*b)?);
                    if a != b || a.scalar != Scalar::F32 || a.lanes < 2 {
                        return fail("dot products take two float vectors of one size");
                    }
                    Type::F32
                }
                Op::Construct(parts) => {
                    if !(2..=4).contains(&parts.len()) {
                        return fail("vectors have two to four lanes");
                    }
                    let first = get(parts[0])?;
                    for &part in parts {
                        if get(part)? != Type::new(first.scalar, 1) {
                            return fail("vector parts are scalars of one type");
                        }
                    }
                    Type::new(first.scalar, parts.len() as u8)
                }
                Op::Extract { vector, lane } => {
                    let ty = get(*vector)?;
                    if *lane >= ty.lanes {
                        return fail("lane is past the end of the vector");
                    }
                    Type::new(ty.scalar, 1)
                }
                Op::Splat { scalar, lanes } => {
                    let ty = get(*scalar)?;
                    if ty.lanes != 1 || !(2..=4).contains(lanes) {
                        return fail("splats widen a scalar to two to four lanes");
                    }
                    Type::new(ty.scalar, *lanes)
                }
                Op::Convert { value, to } => get(*value)?.with_scalar(*to),
                Op::Mix { a, b, t } => {
                    let ty = get(*a)?;
                    if ty.scalar != Scalar::F32
                        || get(*b)? != ty
                        || broadcast(ty, get(*t)?) != Some(ty)
                    {
                        return fail(
                            "mix takes floats of one type and a matching or scalar factor",
                        );
                    }
                    ty
                }
                Op::Clamp { value, low, high } => {
                    let ty = get(*value)?;
                    if ty.scalar == Scalar::Bool
                        || broadcast(ty, get(*low)?) != Some(ty)
                        || broadcast(ty, get(*high)?) != Some(ty)
                    {
                        return fail("clamp bounds match the value or are scalars of its type");
                    }
                    ty
                }
            };
            types.push(ty);
        }
        for &output in &module.outputs {
            if output.0 as usize >= types.len() {
                return Err(ShaderError::Output(output));
            }
        }
        Ok(types)
    }

    /// The result type of a lane-wise operation, allowing a scalar to stand for every lane.
    pub(super) fn broadcast(a: Type, b: Type) -> Option<Type> {
        if a.scalar != b.scalar {
            return None;
        }
        match (a.lanes, b.lanes) {
            (x, y) if x == y => Some(a),
            (1, _) => Some(b),
            (_, 1) => Some(a),
            _ => None,
        }
    }
}

/// Translates a guest shader program into the IR.
pub trait ShaderFrontend {
    type Source: ?Sized;
    type Error;

    fn translate(&self, source: &Self::Source) -> Result<Module, Self::Error>;
}

/// Produces host shader code from a validated module.
pub trait ShaderBackend {
    type Output;
    type Error;

    fn emit(&self, module: &ValidatedModule) -> Result<Self::Output, Self::Error>;
}

/// Lane values for constants built by hand.
pub fn bits_i32(values: &[i32]) -> [u32; 4] {
    let mut bits = [0; 4];
    for (lane, &value) in bits.iter_mut().zip(values) {
        *lane = value as u32;
    }
    bits
}

#[cfg(test)]
mod tests;
