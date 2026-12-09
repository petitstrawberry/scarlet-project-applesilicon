// SPDX-License-Identifier: MIT
use sgfx_shader_agx::{ShaderSource, compile_graphics};
fn main() {
    let a: Vec<String> = std::env::args().collect();
    assert_eq!(
        a.len(),
        4,
        "compile VS_FS_WGSL VS_ENTRY FS_ENTRY (outputs AGX_OUT_PREFIX or /tmp/agx-program)"
    );
    let source = std::fs::read_to_string(&a[1]).expect("WGSL file");
    let compiled = compile_graphics(
        ShaderSource::Wgsl(&source),
        &a[2],
        ShaderSource::Wgsl(&source),
        &a[3],
    )
    .expect("real Mesa shader compilation");
    let out = std::env::var("AGX_OUT_PREFIX").unwrap_or("/tmp/agx-program".into());
    std::fs::write(format!("{out}.code"), &compiled.code).unwrap();
    std::fs::write(format!("{out}.cf"), &compiled.coefficients).unwrap();
    std::fs::write(
        format!("{out}.metadata"),
        format!("{:#?}\n", compiled.metadata),
    )
    .unwrap();
    println!(
        "{:#?}\nCF={:02x?}",
        compiled.metadata, compiled.coefficients
    );
}
