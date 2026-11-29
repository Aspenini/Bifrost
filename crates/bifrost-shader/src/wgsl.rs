//! WGSL fragment shader output.

use crate::{
    BinaryOp, CompareOp, Op, Scalar, ShaderBackend, Type, UnaryOp, ValidatedModule, ValueId,
};
use alloc::{format, string::String};
use core::fmt::{self, Write};

/// Writes a module as a WGSL fragment shader.
///
/// Inputs become `@location` parameters, uniforms become one uniform buffer at
/// `@group(0) @binding(0)` with a member per uniform, and outputs become `@location` members of
/// the returned structure. WGSL has no boolean inputs, uniforms or outputs, so modules that
/// declare them are rejected, as are modules without outputs.
#[derive(Clone, Copy, Debug, Default)]
pub struct WgslBackend;

#[derive(Clone, Debug, Eq, PartialEq)]
pub enum WgslError {
    /// A boolean where WGSL's shader interface forbids one.
    Interface(&'static str),
    NoOutputs,
}

impl fmt::Display for WgslError {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Interface(what) => write!(formatter, "WGSL cannot pass {what}"),
            Self::NoOutputs => formatter.write_str("a fragment shader needs an output"),
        }
    }
}

impl core::error::Error for WgslError {}

fn type_name(ty: Type) -> String {
    let scalar = match ty.scalar {
        Scalar::F32 => "f32",
        Scalar::I32 => "i32",
        Scalar::Bool => "bool",
    };
    if ty.lanes == 1 {
        scalar.into()
    } else {
        format!("vec{}<{scalar}>", ty.lanes)
    }
}

fn literal(ty: Type, bits: &[u32; 4]) -> String {
    let lane = |bits: u32| match ty.scalar {
        // Bit-exact, including NaN payloads and signed zero.
        Scalar::F32 => format!("bitcast<f32>({bits}u)"),
        Scalar::I32 => format!("i32({})", bits as i32),
        Scalar::Bool => String::from(if bits != 0 { "true" } else { "false" }),
    };
    if ty.lanes == 1 {
        return lane(bits[0]);
    }
    let lanes: alloc::vec::Vec<_> = bits[..usize::from(ty.lanes)]
        .iter()
        .map(|&b| lane(b))
        .collect();
    format!("{}({})", type_name(ty), lanes.join(", "))
}

fn v(id: ValueId) -> String {
    format!("v{}", id.0)
}

impl ShaderBackend for WgslBackend {
    type Output = String;
    type Error = WgslError;

    fn emit(&self, module: &ValidatedModule) -> Result<String, WgslError> {
        let m = module.module();
        if m.outputs.is_empty() {
            return Err(WgslError::NoOutputs);
        }
        if m.inputs.iter().any(|ty| ty.scalar == Scalar::Bool) {
            return Err(WgslError::Interface("boolean inputs"));
        }
        if m.uniforms.iter().any(|ty| ty.scalar == Scalar::Bool) {
            return Err(WgslError::Interface("boolean uniforms"));
        }
        if module
            .output_types()
            .iter()
            .any(|ty| ty.scalar == Scalar::Bool)
        {
            return Err(WgslError::Interface("boolean outputs"));
        }
        let mut out = String::new();
        // Writing to a String cannot fail.
        let w = &mut out;
        if !m.uniforms.is_empty() {
            let _ = writeln!(w, "struct Uniforms {{");
            for (index, ty) in m.uniforms.iter().enumerate() {
                let _ = writeln!(w, "    u{index}: {},", type_name(*ty));
            }
            let _ = writeln!(
                w,
                "}}\n\n@group(0) @binding(0) var<uniform> uniforms: Uniforms;\n"
            );
        }
        let _ = writeln!(w, "struct Output {{");
        for (index, ty) in module.output_types().into_iter().enumerate() {
            let _ = writeln!(w, "    @location({index}) o{index}: {},", type_name(ty));
        }
        let _ = writeln!(w, "}}\n\n@fragment\nfn main(");
        for (index, ty) in m.inputs.iter().enumerate() {
            let interpolate = if ty.scalar == Scalar::I32 {
                " @interpolate(flat)"
            } else {
                ""
            };
            let _ = writeln!(
                w,
                "    @location({index}){interpolate} i{index}: {},",
                type_name(*ty)
            );
        }
        let _ = writeln!(w, ") -> Output {{");
        for (at, op) in m.body.iter().enumerate() {
            let ty = module.ty(ValueId(at as u32));
            let expression = expression(module, op, ty);
            let _ = writeln!(w, "    let v{at}: {} = {expression};", type_name(ty));
        }
        let outputs: alloc::vec::Vec<_> = m.outputs.iter().map(|&id| v(id)).collect();
        let _ = writeln!(w, "    return Output({});\n}}", outputs.join(", "));
        Ok(out)
    }
}

fn expression(module: &ValidatedModule, op: &Op, ty: Type) -> String {
    // Widens a scalar operand to the result's lanes, since WGSL mixes scalars and vectors only
    // in arithmetic.
    let widen = |id: ValueId| {
        let operand = module.ty(id);
        if operand.lanes == 1 && ty.lanes > 1 {
            format!(
                "{}({})",
                type_name(Type::new(operand.scalar, ty.lanes)),
                v(id)
            )
        } else {
            v(id)
        }
    };
    match op {
        Op::Const { ty, bits } => literal(*ty, bits),
        Op::Input(index) => format!("i{index}"),
        Op::Uniform(index) => format!("uniforms.u{index}"),
        Op::Unary(op, a) => match op {
            UnaryOp::Neg => format!("-{}", v(*a)),
            UnaryOp::Abs => format!("abs({})", v(*a)),
            UnaryOp::Floor => format!("floor({})", v(*a)),
            UnaryOp::Fract => format!("({0} - floor({0}))", v(*a)),
            UnaryOp::Sqrt => format!("sqrt({})", v(*a)),
            UnaryOp::Not => format!("!{}", v(*a)),
        },
        Op::Binary(op, a, b) => {
            let (a, b) = (widen(*a), widen(*b));
            match op {
                BinaryOp::Add => format!("{a} + {b}"),
                BinaryOp::Sub => format!("{a} - {b}"),
                BinaryOp::Mul => format!("{a} * {b}"),
                BinaryOp::Div => format!("{a} / {b}"),
                BinaryOp::Min => format!("min({a}, {b})"),
                BinaryOp::Max => format!("max({a}, {b})"),
                BinaryOp::And => format!("{a} & {b}"),
                BinaryOp::Or => format!("{a} | {b}"),
            }
        }
        Op::Compare(op, a, b) => {
            let symbol = match op {
                CompareOp::Eq => "==",
                CompareOp::Ne => "!=",
                CompareOp::Lt => "<",
                CompareOp::Le => "<=",
                CompareOp::Gt => ">",
                CompareOp::Ge => ">=",
            };
            format!("{} {symbol} {}", widen(*a), widen(*b))
        }
        // WGSL's select takes the false value first and accepts a scalar condition.
        Op::Select {
            condition,
            then,
            otherwise,
        } => format!("select({}, {}, {})", v(*otherwise), v(*then), v(*condition)),
        Op::Dot(a, b) => format!("dot({}, {})", v(*a), v(*b)),
        Op::Construct(parts) => {
            let parts: alloc::vec::Vec<_> = parts.iter().map(|&id| v(id)).collect();
            format!("{}({})", type_name(ty), parts.join(", "))
        }
        Op::Extract { vector, lane } => format!("{}[{lane}]", v(*vector)),
        Op::Splat { scalar, .. } => format!("{}({})", type_name(ty), v(*scalar)),
        Op::Convert { value, .. } => format!("{}({})", type_name(ty), v(*value)),
        Op::Mix { a, b, t } => format!("mix({}, {}, {})", v(*a), v(*b), widen(*t)),
        Op::Clamp { value, low, high } => {
            format!("clamp({}, {}, {})", v(*value), widen(*low), widen(*high))
        }
    }
}
