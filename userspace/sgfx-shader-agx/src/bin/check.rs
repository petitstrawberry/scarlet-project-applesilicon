// SPDX-License-Identifier: MIT
//! Standalone target diagnostic; no diagnostic symbol is added to the plugin ABI.
use sgfx_shader_agx::{ShaderSource, compile_graphics, verify_runtime};
fn main() {
    verify_runtime().expect("FP-state restoration, per-thread TLS and destructors");
    println!("agx-compiler-check: FP/TLS/destructors PASS");
    let args: Vec<String> = std::env::args().collect();
    let (source, vertex, fragment) = if args.len() == 1 {
        (
            include_str!("../../tests/color.wgsl").to_owned(),
            "vs_main".to_owned(),
            "fs_main".to_owned(),
        )
    } else {
        assert_eq!(
            args.len(),
            4,
            "usage: sgfx-agx-compiler-check [WGSL_FILE VERTEX_ENTRY FRAGMENT_ENTRY]"
        );
        (
            std::fs::read_to_string(&args[1]).expect("caller WGSL file"),
            args[2].clone(),
            args[3].clone(),
        )
    };
    let p = compile_graphics(
        ShaderSource::Wgsl(&source),
        &vertex,
        ShaderSource::Wgsl(&source),
        &fragment,
    )
    .expect("actual Mesa compilation");
    p.metadata
        .validate(p.code.len(), &p.coefficients)
        .expect("source-generated metadata");
    println!(
        "agx-compiler-check: Mesa WGSL compilation PASS code={} VS={}/{}gpr FS={}/{}gpr CF={}/{}regs",
        p.code.len(),
        p.metadata.vertex.size,
        p.metadata.vertex.nr_gprs,
        p.metadata.fragment.size,
        p.metadata.fragment.nr_gprs,
        p.metadata.cf_binding_count,
        p.metadata.cf_register_count
    );
}
