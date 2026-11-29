use super::*;
use crate::wgsl::{WgslBackend, WgslError};
use alloc::vec;

/// A texture-combiner-style stage: blends two colours by a clamped factor, then replaces the
/// result with a key colour when the factor's integer part is odd.
fn combiner() -> Module {
    let mut m = Module {
        inputs: vec![Type::VEC4, Type::F32],
        uniforms: vec![Type::VEC4, Type::I32],
        ..Module::default()
    };
    let color = m.push(Op::Input(0));
    let t = m.push(Op::Input(1));
    let tint = m.push(Op::Uniform(0));
    let zero = m.constant_f32(&[0.0]);
    let one = m.constant_f32(&[1.0]);
    let factor = m.push(Op::Clamp {
        value: t,
        low: zero,
        high: one,
    });
    let blended = m.push(Op::Mix {
        a: color,
        b: tint,
        t: factor,
    });
    let whole = m.push(Op::Convert {
        value: t,
        to: Scalar::I32,
    });
    let two = m.push(Op::Const {
        ty: Type::I32,
        bits: bits_i32(&[2]),
    });
    let quotient = m.push(Op::Binary(BinaryOp::Div, whole, two));
    let doubled = m.push(Op::Binary(BinaryOp::Mul, quotient, two));
    let odd = m.push(Op::Compare(CompareOp::Ne, doubled, whole));
    let key = m.constant_f32(&[1.0, 0.0, 1.0, 1.0]);
    let result = m.push(Op::Select {
        condition: odd,
        then: key,
        otherwise: blended,
    });
    let alpha = m.push(Op::Extract {
        vector: result,
        lane: 3,
    });
    let bias = m.push(Op::Uniform(1));
    let bias = m.push(Op::Convert {
        value: bias,
        to: Scalar::F32,
    });
    let alpha = m.push(Op::Binary(BinaryOp::Add, alpha, bias));
    m.outputs = vec![result, alpha];
    m
}

fn run(t: f32) -> (Vec<f32>, Vec<f32>) {
    let module = combiner().validate().unwrap();
    let outputs = evaluate(
        &module,
        &[Value::f32(&[0.0, 0.0, 0.0, 1.0]), Value::f32(&[t])],
        &[Value::f32(&[1.0, 1.0, 1.0, 0.0]), Value::i32(&[2])],
    )
    .unwrap();
    (outputs[0].as_f32(), outputs[1].as_f32())
}

#[test]
fn the_reference_evaluator_defines_results() {
    assert_eq!(run(0.25), (vec![0.25, 0.25, 0.25, 0.75], vec![2.75]));
    // Factors clamp to 1, and the odd integer part selects the key colour.
    assert_eq!(run(3.5).0, [1.0, 0.0, 1.0, 1.0]);
    assert_eq!(run(2.5).0, [1.0, 1.0, 1.0, 0.0]);
    let module = combiner().validate().unwrap();
    assert!(matches!(
        evaluate(&module, &[Value::f32(&[0.0])], &[]),
        Err(EvalError::InputCount { .. })
    ));
}

#[test]
fn scalar_semantics_match_wgsl() {
    let unary = |op, value: Value| {
        let mut m = Module {
            inputs: vec![value.ty],
            ..Module::default()
        };
        let input = m.push(Op::Input(0));
        let out = m.push(Op::Unary(op, input));
        m.outputs = vec![out];
        evaluate(&m.validate().unwrap(), &[value], &[]).unwrap()[0]
    };
    assert_eq!(
        unary(UnaryOp::Floor, Value::f32(&[-1.5, 2.0, -0.0, 1e10])).as_f32(),
        [-2.0, 2.0, 0.0, 1e10]
    );
    assert_eq!(unary(UnaryOp::Fract, Value::f32(&[-1.25])).as_f32(), [0.75]);
    assert_eq!(
        unary(UnaryOp::Sqrt, Value::f32(&[4.0, 2.0, 0.0, 9.0])).as_f32(),
        [2.0, core::f32::consts::SQRT_2, 0.0, 3.0]
    );
    assert!(unary(UnaryOp::Sqrt, Value::f32(&[-1.0])).as_f32()[0].is_nan());
    assert_eq!(
        unary(UnaryOp::Neg, Value::i32(&[i32::MIN])).as_i32(),
        [i32::MIN]
    );
    let binary = |op, a: Value, b: Value| {
        let mut m = Module {
            inputs: vec![a.ty, b.ty],
            ..Module::default()
        };
        let (x, y) = (m.push(Op::Input(0)), m.push(Op::Input(1)));
        let out = m.push(Op::Binary(op, x, y));
        m.outputs = vec![out];
        evaluate(&m.validate().unwrap(), &[a, b], &[]).unwrap()[0]
    };
    assert_eq!(
        binary(
            BinaryOp::Div,
            Value::i32(&[7, i32::MIN]),
            Value::i32(&[0, -1])
        )
        .as_i32(),
        [7, i32::MIN]
    );
    assert_eq!(
        binary(BinaryOp::Add, Value::i32(&[i32::MAX]), Value::i32(&[1])).as_i32(),
        [i32::MIN]
    );
    // A scalar operand stands for every lane.
    assert_eq!(
        binary(BinaryOp::Mul, Value::f32(&[1.0, 2.0]), Value::f32(&[3.0])).as_f32(),
        [3.0, 6.0]
    );
}

#[test]
fn invalid_modules_are_rejected() {
    let reject = |module: Module| module.validate().unwrap_err();
    let mut m = Module::default();
    m.push(Op::Unary(UnaryOp::Neg, ValueId(0)));
    assert_eq!(
        reject(m),
        ShaderError::Undefined {
            at: 0,
            value: ValueId(0)
        }
    );
    let mut m = Module::default();
    m.push(Op::Input(0));
    assert_eq!(reject(m), ShaderError::Interface { at: 0 });
    let mut m = Module::default();
    let a = m.constant_f32(&[1.0, 2.0]);
    let b = m.constant_f32(&[1.0, 2.0, 3.0]);
    m.push(Op::Binary(BinaryOp::Add, a, b));
    assert!(matches!(reject(m), ShaderError::Type { at: 2, .. }));
    let mut m = Module::default();
    let a = m.constant_f32(&[1.0]);
    m.push(Op::Unary(UnaryOp::Not, a));
    assert!(matches!(reject(m), ShaderError::Type { .. }));
    let mut m = Module::default();
    let a = m.constant_f32(&[1.0, 2.0]);
    m.push(Op::Extract { vector: a, lane: 2 });
    assert!(matches!(reject(m), ShaderError::Type { .. }));
    let mut m = Module::default();
    m.push(Op::Const {
        ty: Type::BOOL,
        bits: [2, 0, 0, 0],
    });
    assert!(matches!(reject(m), ShaderError::Type { .. }));
    let mut m = Module {
        inputs: vec![Type::new(Scalar::F32, 5)],
        ..Module::default()
    };
    m.outputs = vec![];
    assert_eq!(reject(m), ShaderError::Shape);
    let mut m = Module::default();
    m.constant_f32(&[1.0]);
    m.outputs = vec![ValueId(1)];
    assert_eq!(reject(m), ShaderError::Output(ValueId(1)));
}

#[test]
fn wgsl_output_declares_the_interface_and_every_value() {
    let source = WgslBackend.emit(&combiner().validate().unwrap()).unwrap();
    for line in [
        "struct Uniforms {\n    u0: vec4<f32>,\n    u1: i32,\n}",
        "@group(0) @binding(0) var<uniform> uniforms: Uniforms;",
        "    @location(0) o0: vec4<f32>,\n    @location(1) o1: f32,",
        "@fragment\nfn main(\n    @location(0) i0: vec4<f32>,\n    @location(1) i1: f32,\n) -> Output {",
        "    let v4: f32 = bitcast<f32>(1065353216u);",
        "    let v5: f32 = clamp(v1, v3, v4);",
        "    let v6: vec4<f32> = mix(v0, v2, vec4<f32>(v5));",
        "    let v7: i32 = i32(v1);",
        "    let v11: bool = v10 != v7;",
        "    let v13: vec4<f32> = select(v6, v12, v11);",
        "    let v14: f32 = v13[3];",
        "    return Output(v13, v17);",
    ] {
        assert!(source.contains(line), "missing {line:?} in\n{source}");
    }
    let mut flagged = Module {
        inputs: vec![Type::BOOL],
        ..Module::default()
    };
    let input = flagged.push(Op::Input(0));
    let as_float = flagged.push(Op::Convert {
        value: input,
        to: Scalar::F32,
    });
    flagged.outputs = vec![as_float];
    assert_eq!(
        WgslBackend.emit(&flagged.validate().unwrap()),
        Err(WgslError::Interface("boolean inputs"))
    );
    assert_eq!(
        WgslBackend.emit(&Module::default().validate().unwrap()),
        Err(WgslError::NoOutputs)
    );
}
