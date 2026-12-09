//! The reference interpreter, which defines the IR's semantics.

use crate::{BinaryOp, CompareOp, Op, Scalar, Type, UnaryOp, ValidatedModule};
use alloc::vec::Vec;
use core::fmt;

/// A typed value; each lane is an `f32` bit pattern, an `i32`, or 0 or 1.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Value {
    pub ty: Type,
    pub bits: [u32; 4],
}

impl Value {
    pub fn f32(values: &[f32]) -> Self {
        let mut bits = [0; 4];
        for (lane, value) in bits.iter_mut().zip(values) {
            *lane = value.to_bits();
        }
        Self {
            ty: Type::new(Scalar::F32, values.len() as u8),
            bits,
        }
    }

    pub fn i32(values: &[i32]) -> Self {
        Self {
            ty: Type::new(Scalar::I32, values.len() as u8),
            bits: crate::bits_i32(values),
        }
    }

    pub fn bool(values: &[bool]) -> Self {
        let mut bits = [0; 4];
        for (lane, &value) in bits.iter_mut().zip(values) {
            *lane = u32::from(value);
        }
        Self {
            ty: Type::new(Scalar::Bool, values.len() as u8),
            bits,
        }
    }

    pub fn as_f32(&self) -> Vec<f32> {
        self.lanes().map(f32::from_bits).collect()
    }

    pub fn as_i32(&self) -> Vec<i32> {
        self.lanes().map(|bits| bits as i32).collect()
    }

    pub fn as_bool(&self) -> Vec<bool> {
        self.lanes().map(|bits| bits != 0).collect()
    }

    fn lanes(&self) -> impl Iterator<Item = u32> + '_ {
        self.bits[..usize::from(self.ty.lanes)].iter().copied()
    }

    fn lane(&self, index: usize) -> u32 {
        // A scalar stands for every lane.
        if self.ty.lanes == 1 {
            self.bits[0]
        } else {
            self.bits[index]
        }
    }

    fn map(ty: Type, f: impl Fn(usize) -> u32) -> Self {
        let mut bits = [0; 4];
        for (index, lane) in bits.iter_mut().enumerate().take(usize::from(ty.lanes)) {
            *lane = f(index);
        }
        Self { ty, bits }
    }
}

/// Arguments that do not match the module's interface.
#[derive(Clone, Debug, PartialEq)]
pub enum EvalError {
    InputCount {
        expected: usize,
        found: usize,
    },
    UniformCount {
        expected: usize,
        found: usize,
    },
    InputType {
        index: usize,
        expected: Type,
        found: Type,
    },
    UniformType {
        index: usize,
        expected: Type,
        found: Type,
    },
}

impl fmt::Display for EvalError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            formatter,
            "shader arguments do not match the module: {self:?}"
        )
    }
}

impl core::error::Error for EvalError {}

fn check(
    declared: &[Type],
    given: &[Value],
    count: impl Fn(usize, usize) -> EvalError,
    ty: impl Fn(usize, Type, Type) -> EvalError,
) -> Result<(), EvalError> {
    if declared.len() != given.len() {
        return Err(count(declared.len(), given.len()));
    }
    for (index, (expected, value)) in declared.iter().zip(given).enumerate() {
        if *expected != value.ty {
            return Err(ty(index, *expected, value.ty));
        }
    }
    Ok(())
}

/// Runs one invocation and returns its outputs.
pub fn evaluate(
    module: &ValidatedModule,
    inputs: &[Value],
    uniforms: &[Value],
) -> Result<Vec<Value>, EvalError> {
    let m = module.module();
    check(
        &m.inputs,
        inputs,
        |expected, found| EvalError::InputCount { expected, found },
        |index, expected, found| EvalError::InputType {
            index,
            expected,
            found,
        },
    )?;
    check(
        &m.uniforms,
        uniforms,
        |expected, found| EvalError::UniformCount { expected, found },
        |index, expected, found| EvalError::UniformType {
            index,
            expected,
            found,
        },
    )?;
    let mut values: Vec<Value> = Vec::with_capacity(m.body.len());
    for (at, op) in m.body.iter().enumerate() {
        let ty = module.types[at];
        let get = |id: crate::ValueId| values[id.0 as usize];
        let value = match op {
            Op::Const { ty, bits } => Value {
                ty: *ty,
                bits: *bits,
            },
            Op::Input(index) => inputs[usize::from(*index)],
            Op::Uniform(index) => uniforms[usize::from(*index)],
            Op::Unary(op, a) => {
                let a = get(*a);
                Value::map(ty, |lane| unary(*op, ty.scalar, a.lane(lane)))
            }
            Op::Binary(op, a, b) => {
                let (a, b) = (get(*a), get(*b));
                Value::map(ty, |lane| {
                    binary(*op, ty.scalar, a.lane(lane), b.lane(lane))
                })
            }
            Op::Compare(op, a, b) => {
                let (a, b) = (get(*a), get(*b));
                let scalar = a.ty.scalar;
                Value::map(ty, |lane| {
                    u32::from(compare(*op, scalar, a.lane(lane), b.lane(lane)))
                })
            }
            Op::Select {
                condition,
                then,
                otherwise,
            } => {
                let (condition, then, otherwise) = (get(*condition), get(*then), get(*otherwise));
                Value::map(ty, |lane| {
                    if condition.lane(lane) != 0 {
                        then.lane(lane)
                    } else {
                        otherwise.lane(lane)
                    }
                })
            }
            Op::Dot(a, b) => {
                let (a, b) = (get(*a), get(*b));
                let sum = (0..usize::from(a.ty.lanes))
                    .map(|lane| f32::from_bits(a.bits[lane]) * f32::from_bits(b.bits[lane]))
                    .sum::<f32>();
                Value::f32(&[sum])
            }
            Op::Construct(parts) => Value::map(ty, |lane| get(parts[lane]).bits[0]),
            Op::Extract { vector, lane } => {
                Value::map(ty, |_| get(*vector).bits[usize::from(*lane)])
            }
            Op::Splat { scalar, .. } => Value::map(ty, |_| get(*scalar).bits[0]),
            Op::Convert { value, to } => {
                let value = get(*value);
                Value::map(ty, |lane| convert(value.ty.scalar, *to, value.bits[lane]))
            }
            Op::Mix { a, b, t } => {
                let (a, b, t) = (get(*a), get(*b), get(*t));
                Value::map(ty, |lane| {
                    let (a, b, t) = (
                        f32::from_bits(a.lane(lane)),
                        f32::from_bits(b.lane(lane)),
                        f32::from_bits(t.lane(lane)),
                    );
                    (a + (b - a) * t).to_bits()
                })
            }
            Op::Clamp { value, low, high } => {
                let (value, low, high) = (get(*value), get(*low), get(*high));
                Value::map(ty, |lane| {
                    let raised = binary(BinaryOp::Max, ty.scalar, value.lane(lane), low.lane(lane));
                    binary(BinaryOp::Min, ty.scalar, raised, high.lane(lane))
                })
            }
        };
        values.push(value);
    }
    Ok(m.outputs.iter().map(|id| values[id.0 as usize]).collect())
}

fn unary(op: UnaryOp, scalar: Scalar, a: u32) -> u32 {
    let f = f32::from_bits(a);
    let i = a as i32;
    match (op, scalar) {
        (UnaryOp::Neg, Scalar::F32) => (-f).to_bits(),
        (UnaryOp::Neg, _) => i.wrapping_neg() as u32,
        (UnaryOp::Abs, Scalar::F32) => f.abs().to_bits(),
        (UnaryOp::Abs, _) => i.wrapping_abs() as u32,
        (UnaryOp::Floor, _) => floor(f).to_bits(),
        (UnaryOp::Fract, _) => (f - floor(f)).to_bits(),
        (UnaryOp::Sqrt, _) => sqrt(f).to_bits(),
        (UnaryOp::Not, _) => u32::from(a == 0),
    }
}

fn binary(op: BinaryOp, scalar: Scalar, a: u32, b: u32) -> u32 {
    if scalar == Scalar::F32 {
        let (a, b) = (f32::from_bits(a), f32::from_bits(b));
        return match op {
            BinaryOp::Add => a + b,
            BinaryOp::Sub => a - b,
            BinaryOp::Mul => a * b,
            BinaryOp::Div => a / b,
            BinaryOp::Min => a.min(b),
            BinaryOp::Max => a.max(b),
            BinaryOp::And | BinaryOp::Or => unreachable!("validated"),
        }
        .to_bits();
    }
    let (x, y) = (a as i32, b as i32);
    (match op {
        BinaryOp::Add => x.wrapping_add(y),
        BinaryOp::Sub => x.wrapping_sub(y),
        BinaryOp::Mul => x.wrapping_mul(y),
        BinaryOp::Div if y == 0 => x,
        BinaryOp::Div => x.wrapping_div(y),
        BinaryOp::Min => x.min(y),
        BinaryOp::Max => x.max(y),
        BinaryOp::And => i32::from(a != 0 && b != 0),
        BinaryOp::Or => i32::from(a != 0 || b != 0),
    }) as u32
}

fn compare(op: CompareOp, scalar: Scalar, a: u32, b: u32) -> bool {
    let ordering = match scalar {
        Scalar::F32 => f32::from_bits(a).partial_cmp(&f32::from_bits(b)),
        Scalar::I32 => Some((a as i32).cmp(&(b as i32))),
        Scalar::Bool => Some(a.cmp(&b)),
    };
    use core::cmp::Ordering::{Equal, Greater, Less};
    // Every comparison with NaN is false except "not equal".
    match (op, ordering) {
        (CompareOp::Ne, None) => true,
        (_, None) => false,
        (CompareOp::Eq, Some(o)) => o == Equal,
        (CompareOp::Ne, Some(o)) => o != Equal,
        (CompareOp::Lt, Some(o)) => o == Less,
        (CompareOp::Le, Some(o)) => o != Greater,
        (CompareOp::Gt, Some(o)) => o == Greater,
        (CompareOp::Ge, Some(o)) => o != Less,
    }
}

fn convert(from: Scalar, to: Scalar, bits: u32) -> u32 {
    match (from, to) {
        (a, b) if a == b => bits,
        (Scalar::F32, Scalar::I32) => (f32::from_bits(bits) as i32) as u32,
        (Scalar::I32, Scalar::F32) => (bits as i32 as f32).to_bits(),
        (Scalar::Bool, Scalar::F32) => if bits != 0 { 1.0f32 } else { 0.0 }.to_bits(),
        (Scalar::Bool, Scalar::I32) => u32::from(bits != 0),
        (Scalar::F32, Scalar::Bool) => u32::from(f32::from_bits(bits) != 0.0),
        (Scalar::I32, Scalar::Bool) => u32::from(bits != 0),
        _ => unreachable!("every pair is listed"),
    }
}

/// `floor` without the standard library: values of magnitude 2^23 or more are integral.
fn floor(value: f32) -> f32 {
    if value.is_nan() || value.abs() >= 8_388_608.0 {
        return value;
    }
    let truncated = value as i32 as f32;
    if truncated > value {
        truncated - 1.0
    } else {
        truncated
    }
}

/// Square root without the standard library: Newton's method from a bit-level estimate,
/// then the neighbour whose square is nearest the operand in double precision.
fn sqrt(value: f32) -> f32 {
    if value.is_nan() || value < 0.0 {
        return f32::NAN;
    }
    if value == 0.0 || value.is_infinite() {
        return value;
    }
    let mut estimate = f32::from_bits((value.to_bits() >> 1) + 0x1fbd_1df5);
    for _ in 0..4 {
        estimate = 0.5 * (estimate + value / estimate);
    }
    // Snap to the neighbour whose square is closest, in double precision.
    let target = f64::from(value);
    let candidates = [
        f32::from_bits(estimate.to_bits() - 1),
        estimate,
        f32::from_bits(estimate.to_bits() + 1),
    ];
    candidates
        .into_iter()
        .min_by(|a, b| {
            let error = |x: f32| (f64::from(x) * f64::from(x) - target).abs();
            error(*a).total_cmp(&error(*b))
        })
        .unwrap_or(estimate)
}
