// SPDX-License-Identifier: MIT
#![cfg(feature = "mesa")]
use sgfx_shader_agx::{CompileError, ShaderSource, compile_graphics};
const SOURCE: &str = include_str!("color.wgsl");
fn compile(s: &str) -> sgfx_shader_agx::CompiledPipeline {
    compile_graphics(
        ShaderSource::Wgsl(s),
        "vs_main",
        ShaderSource::Wgsl(s),
        "fs_main",
    )
    .unwrap()
}
#[test]
fn actual_caller_code_changes_machine_program() {
    let a = compile(SOURCE);
    let b = compile(&SOURCE.replace("0.8,0.6,0.9", "0.3,0.7,0.2"));
    a.metadata.validate(a.code.len(), &a.coefficients).unwrap();
    assert_ne!(
        a.code, b.code,
        "caller FS arithmetic must change real GPU ISA"
    );
    assert_eq!(a.metadata.uvs_size, 8);
    // Perspective interpolation requires RHW plus the actual color binding.
    assert_eq!(a.metadata.cf_binding_count, 2);
    assert_eq!(a.metadata.cf_register_count, 5);
    assert_eq!(a.coefficients.len(), 12);
    assert_eq!(&a.coefficients[4..8], &[0x0c, 0, 0, 0]);
}
#[test]
fn deterministic_compilation_and_no_runtime_preamble() {
    let a = compile(SOURCE);
    let b = compile(SOURCE);
    assert_eq!(a.code, b.code);
    assert_eq!(a.metadata, b.metadata);
    assert_eq!(a.coefficients, b.coefficients);
    assert_eq!(a.metadata.vertex.push_count, 0);
    assert_eq!(a.metadata.fragment.nr_preamble_gprs, 0);
}
#[test]
fn invalid_and_unsupported_are_not_success() {
    assert!(matches!(
        compile_graphics(
            ShaderSource::Wgsl("invalid"),
            "vs_main",
            ShaderSource::Wgsl(SOURCE),
            "fs_main"
        ),
        Err(CompileError::InvalidSource(_))
    ));
    assert!(matches!(
        compile_graphics(
            ShaderSource::Wgsl(SOURCE),
            "absent",
            ShaderSource::Wgsl(SOURCE),
            "fs_main"
        ),
        Err(CompileError::InvalidSource(_))
    ));
    let bound = SOURCE.to_owned() + "\n@group(0) @binding(0) var<uniform> unsupported: vec4<f32>;";
    assert!(matches!(
        compile_graphics(
            ShaderSource::Wgsl(&bound),
            "vs_main",
            ShaderSource::Wgsl(&bound),
            "fs_main"
        ),
        Err(CompileError::Unsupported(_))
    ));
}
#[test]
fn constant_fragment_needs_no_fabricated_varyings() {
    let source = SOURCE.replace(
        "return vec4(color.rgb * vec3(0.8,0.6,0.9),color.a);",
        "return vec4(0.2,0.4,0.7,1.0);",
    );
    let p = compile(&source);
    assert_eq!(p.metadata.cf_binding_count, 0);
    assert!(p.coefficients.is_empty());
}

#[test]
fn caller_spirv_is_validated_and_compiled_by_mesa() {
    let module = naga::front::wgsl::parse_str(SOURCE).unwrap();
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .unwrap();
    let options = naga::back::spv::Options {
        flags: naga::back::spv::WriterFlags::empty(),
        ..Default::default()
    };
    let vertex = naga::back::spv::write_vec(
        &module,
        &info,
        &options,
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Vertex,
            entry_point: "vs_main".into(),
        }),
    )
    .unwrap();
    let fragment = naga::back::spv::write_vec(
        &module,
        &info,
        &options,
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: naga::ShaderStage::Fragment,
            entry_point: "fs_main".into(),
        }),
    )
    .unwrap();
    let compiled = compile_graphics(
        ShaderSource::SpirV(&vertex),
        "vs_main",
        ShaderSource::SpirV(&fragment),
        "fs_main",
    )
    .unwrap();
    compiled
        .metadata
        .validate(compiled.code.len(), &compiled.coefficients)
        .unwrap();
    assert_eq!(compiled.metadata.cf_binding_count, 2);
}
