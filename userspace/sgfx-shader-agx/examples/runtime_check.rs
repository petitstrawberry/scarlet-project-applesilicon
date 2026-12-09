// SPDX-License-Identifier: MIT
fn main() {
    sgfx_shader_agx::verify_runtime().expect("actual FP-state/TLS/destructor checks");
    println!(
        "AGX compiler runtime FP/TLS/destructors PASS ({})",
        std::env::consts::OS
    );
}
