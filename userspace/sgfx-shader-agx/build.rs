// SPDX-License-Identifier: MIT
fn main() {
    println!("cargo:rerun-if-env-changed=AGX_MESA_LIB_DIR");
    println!("cargo:rerun-if-env-changed=AGX_MESA_SPIRV_LIB_DIR");
    println!("cargo:rerun-if-env-changed=SCARLET_NATIVE_RUNTIME");
    if std::env::var_os("CARGO_FEATURE_MESA").is_none() {
        return;
    }
    let dir = std::env::var("AGX_MESA_LIB_DIR")
        .expect("mesa feature needs source-built AGX_MESA_LIB_DIR (native/build.py)");
    assert!(
        std::path::Path::new(&dir)
            .join("libscarlet_agx.a")
            .is_file(),
        "missing genuine Mesa compiler archive"
    );
    println!("cargo:rerun-if-changed={dir}/libscarlet_agx.a");
    println!("cargo:rustc-link-search=native={dir}");
    println!("cargo:rustc-link-lib=static=scarlet_agx");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("scarlet") {
        let runtime = std::env::var("SCARLET_NATIVE_RUNTIME").expect("Scarlet C runtime required");
        println!("cargo:rustc-link-search=native={runtime}/lib");
        for lib in ["c++", "c++abi", "scarlet_cxx_support", "scarlet_c"] {
            println!("cargo:rustc-link-lib=static={lib}");
        }
    } else {
        if let Ok(dir) = std::env::var("AGX_MESA_SPIRV_LIB_DIR") {
            println!("cargo:rustc-link-search=native={dir}");
            println!("cargo:rustc-link-lib=static=SPIRV-Tools");
        }
        println!("cargo:rustc-link-lib=c++");
    }
}
