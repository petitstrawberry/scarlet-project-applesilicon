# SGFX G13 runtime compiler

`compile_graphics(ShaderSource::Wgsl(&str) | ShaderSource::SpirV(&[u32]), entry,
...)` validates caller programs with Naga 24, emits canonical SPIR-V, translates
it through Mesa VTN/NIR and compiles it with the real Asahi AGX backend. The
result owns VS/FS machine code and the actual Mesa coefficient table. Keep both
in the pipeline cache and upload code once; Draw does not recompile or copy code.

Mesa is pinned to `335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb`.
`native/mesa-inputs.json` guards the source files used by the standalone port.
LLVM compiler-rt `emutls.c` is source-built from the SDK LLVM source and guarded
by SHA256. Notices are retained in `NOTICE`, `LICENSE-MESA`, and `LICENSE-LLVM`.

The initial ABI supports vertex/instance index, position and f32 scalar/vector
varyings, and one BGRA8 replace output. Bindings, vertex buffers, push constants,
MRT, depth/sample outputs, discard, scratch, preambles and rodata are rejected.
FS `ignore_tib_dependencies` is **false**. Naga's Vulkan Y flip is disabled;
SGFX clip coordinates are transformed once by the native viewport.

The default feature set returns `CompileError::Unavailable`. The `mesa` feature
requires the real archive and never substitutes canned programs. Errors are
`InvalidSource`, `Unsupported`, `OutOfMemory`, or `CompilerFailed`.

## Build

Run from the repository root in its Nix development environment. The standalone
shader-pack shell supplies host LLVM/Clang, SPIRV-Tools, Mesa CLC dependencies,
Meson, Ninja and Python Mako/YAML. `MESA_SOURCE` is the immutable pinned Git
source; `AGX_COMPILER_WORK` is a task-owned output directory. The native phase
also needs the SDK's `SCARLET_NATIVE_CC`, `SCARLET_NATIVE_CXX`,
`SCARLET_NATIVE_RUNTIME`, `SCARLET_RUST_TOOLCHAIN` and
`SCARLET_LLVM_LIBC_SOURCE_DIR` exports.

```sh
export MESA_SOURCE=/nix/store/2arz346yisav24yldqpx5a7lv9dpwcgw-source
export AGX_COMPILER_WORK=/tmp/scarlet-agx-compiler
nix develop ./shared/agx-shader-pack --command python3 \
  userspace/sgfx-shader-agx/native/build.py \
  --source "$MESA_SOURCE" --work "$AGX_COMPILER_WORK/host"
python3 userspace/sgfx-shader-agx/native/scarlet-cross.py \
  --output "$AGX_COMPILER_WORK/scarlet.ini" --verify
python3 userspace/sgfx-shader-agx/native/build.py \
  --source "$MESA_SOURCE" --work "$AGX_COMPILER_WORK/native" \
  --cross "$AGX_COMPILER_WORK/scarlet.ini" \
  --generated-libagx "$AGX_COMPILER_WORK/host/build/src/asahi/libagx"
export AGX_MESA_LIB_DIR="$AGX_COMPILER_WORK/native/lib"
cargo build --manifest-path userspace/sgfx-shader-agx/Cargo.toml \
  --features mesa --bin sgfx-agx-compiler-check \
  --target aarch64-unknown-scarlet --release --locked
```

The last Python invocation needs Mako/YAML too (use the root producer shell).
Host generation uses LLVM/CLC once to build actual `libagx.cpp/.h`; neither LLVM
nor libclc is linked into the native compiler. The packaged archive is
`WORK/native/lib/libscarlet_agx.a`. The similarly named file under Meson's build
directory can be a thin archive and must not be copied as a standalone artifact.

The native port selects the compiler's actual utility dependency closure,
documented in `native/util-closure.json` and `native/live-util-symbols.json`.
It omits unused disk databases, DRM ioctl declarations, OS setters/system-memory
queries, and unused C11 `thrd_exit`/`mtx_timedlock` definitions. No replacement
symbols claim those facilities. Missing logging/memstream support uses the real
SDK stdio/tmpfile path. The port adds actual stack/string/math declarations,
AArch64 FPCR/FPSR save/restore, a real `stpcpy`, and LLVM emulated TLS backed by
pthread keys/destructors. It never identifies Scarlet as Linux or Apple.

## Validation

For host tests, point `AGX_MESA_LIB_DIR` to `WORK/host/lib`. If building the full
host helper graph, set `AGX_MESA_SPIRV_LIB_DIR` to SPIRV-Tools' actual library
directory (the Nix producer shell's `pkg-config --variable=libdir SPIRV-Tools`).
Then run `cargo test --features mesa` with this manifest. Tests compile arbitrary
WGSL and caller SPIR-V, check caller arithmetic changes GPU ISA, deterministic
output, constant FS with zero coefficients, and rejection behavior.

`sgfx-agx-compiler-check` is a standalone diagnostic, not a plugin export. It
checks nondefault rounding/status save/restore, two simultaneous thread-local
values and pthread key destructors, then compiles WGSL through real Mesa. With
three arguments it reads `WGSL_FILE VERTEX_ENTRY FRAGMENT_ENTRY`; with no
arguments it compiles the source fixture in `tests/color.wgsl`. Target execution
must be reported separately from host execution/link validation.

Native link validation must reject unexpected unresolved symbols and ELF TLS.
The SDK's **weak `environ`** is an official Scarlet loader data binding: pinned
SDK a071222 `scarlet-libc/src/lib.rs` 84–129 and Scarlet 1278d52
`user/lib/scarlet-dl/src/runtime.rs` 107/117 publish the persistent initial envp.
It must not be replaced by empty environment storage or a fake `getenv`.

A reproducible native archive/closure audit is available without executing the
program:

```sh
python3 userspace/sgfx-shader-agx/native/check_link.py \
  --archive "$AGX_COMPILER_WORK/native/lib/libscarlet_agx.a" \
  --cross "$AGX_COMPILER_WORK/scarlet.ini" \
  --output "$AGX_COMPILER_WORK/compiler-root.elf"
```

This checks every archive member is AArch64, rejects thin archives/ELF TLS and
unsupported thread-exit references, and links actual compiler and diagnostic
roots against the SDK with `--no-undefined`. The resulting ELF is not executed.
