// SPDX-License-Identifier: MIT
use super::*;
use naga::{Binding, BuiltIn, ShaderStage, TypeInner};
use std::{collections::BTreeMap, ffi::CString, sync::Mutex};

static COMPILER: Mutex<()> = Mutex::new(());
#[repr(C)]
struct ResultC {
    metadata: GraphicsMetadata,
    code: *mut u8,
    code_size: usize,
    coefficients: *mut u8,
    coefficient_size: usize,
}
unsafe extern "C" {
    fn scarlet_agx_runtime_check() -> i32;
    fn scarlet_agx_compile(
        v: *const u32,
        vn: usize,
        ve: *const std::ffi::c_char,
        f: *const u32,
        fn_: usize,
        fe: *const std::ffi::c_char,
        out: *mut ResultC,
    ) -> i32;
    fn scarlet_agx_result_free(out: *mut ResultC);
}
impl Drop for ResultC {
    fn drop(&mut self) {
        unsafe { scarlet_agx_result_free(self) }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Io {
    components: u8,
    interpolation: Option<naga::Interpolation>,
}
struct Prepared {
    words: Vec<u32>,
    entry: CString,
    inputs: BTreeMap<u32, Io>,
    outputs: BTreeMap<u32, Io>,
}
fn unsupported(message: &str) -> CompileError {
    CompileError::Unsupported(message.into())
}
fn io(
    module: &naga::Module,
    ty: naga::Handle<naga::Type>,
    binding: Option<&Binding>,
    stage: ShaderStage,
    output: bool,
    locations: &mut BTreeMap<u32, Io>,
) -> Result<(), CompileError> {
    let inner = &module.types[ty].inner;
    if let Some(binding) = binding {
        match binding {
            Binding::BuiltIn(builtin) => {
                let valid = matches!(
                    (stage, output, builtin),
                    (
                        ShaderStage::Vertex,
                        false,
                        BuiltIn::VertexIndex | BuiltIn::InstanceIndex
                    ) | (ShaderStage::Vertex, true, BuiltIn::Position { .. })
                );
                if !valid {
                    return Err(unsupported("builtin outside vertex-index/position subset"));
                }
            }
            Binding::Location {
                location,
                interpolation,
                sampling,
                ..
            } => {
                if *location >= 16
                    || (stage == ShaderStage::Vertex && !output)
                    || (stage == ShaderStage::Fragment && output && *location != 0)
                    || sampling.is_some_and(|s| s != naga::Sampling::Center)
                {
                    return Err(unsupported(
                        "vertex buffers, MRT, sample/centroid interpolation unsupported",
                    ));
                }
                let components = match inner {
                    TypeInner::Scalar(naga::Scalar {
                        kind: naga::ScalarKind::Float,
                        width: 4,
                    }) => 1,
                    TypeInner::Vector {
                        size,
                        scalar:
                            naga::Scalar {
                                kind: naga::ScalarKind::Float,
                                width: 4,
                            },
                    } => *size as u8,
                    _ => {
                        return Err(unsupported(
                            "only f32 scalar/vector interface locations supported",
                        ));
                    }
                };
                if stage == ShaderStage::Fragment && output && components != 4 {
                    return Err(unsupported("RT0 output must be vec4<f32>"));
                }
                if locations
                    .insert(
                        *location,
                        Io {
                            components,
                            interpolation: *interpolation,
                        },
                    )
                    .is_some()
                {
                    return Err(CompileError::InvalidSource(
                        "duplicate interface location".into(),
                    ));
                }
            }
        }
    } else if let TypeInner::Struct { members, .. } = inner {
        for member in members {
            io(
                module,
                member.ty,
                member.binding.as_ref(),
                stage,
                output,
                locations,
            )?;
        }
    } else {
        return Err(unsupported("unbound entrypoint interface"));
    }
    Ok(())
}
fn prepare(
    source: ShaderSource<'_>,
    entry: &str,
    stage: ShaderStage,
) -> Result<Prepared, CompileError> {
    if entry.is_empty() || entry.len() > 256 {
        return Err(CompileError::InvalidSource("entrypoint length".into()));
    }
    let entry_c =
        CString::new(entry).map_err(|_| CompileError::InvalidSource("NUL in entrypoint".into()))?;
    let module = match source {
        ShaderSource::Wgsl(source) => {
            if source.len() > 1024 * 1024 {
                return Err(unsupported("shader source size limit"));
            }
            naga::front::wgsl::parse_str(source)
                .map_err(|e| CompileError::InvalidSource(e.emit_to_string(source)))?
        }
        ShaderSource::SpirV(words) => {
            if words.len() > 256 * 1024 {
                return Err(unsupported("SPIR-V size limit"));
            }
            naga::front::spv::Frontend::new(
                words.iter().copied(),
                &naga::front::spv::Options {
                    adjust_coordinate_space: false,
                    strict_capabilities: true,
                    block_ctx_dump_prefix: None,
                },
            )
            .parse()
            .map_err(|e| CompileError::InvalidSource(e.to_string()))?
        }
    };
    let info = naga::valid::Validator::new(
        naga::valid::ValidationFlags::all(),
        naga::valid::Capabilities::empty(),
    )
    .validate(&module)
    .map_err(|e| CompileError::InvalidSource(e.to_string()))?;
    if module
        .global_variables
        .iter()
        .any(|(_, v)| v.binding.is_some() || v.space != naga::AddressSpace::Private)
    {
        return Err(unsupported(
            "bindings/push constants/workgroup memory unsupported",
        ));
    }
    let ep = module
        .entry_points
        .iter()
        .find(|ep| ep.name == entry && ep.stage == stage)
        .ok_or_else(|| CompileError::InvalidSource("entrypoint/stage not found".into()))?;
    if ep.early_depth_test.is_some() {
        return Err(unsupported("early depth annotations unsupported"));
    }
    let mut inputs = BTreeMap::new();
    let mut outputs = BTreeMap::new();
    for a in &ep.function.arguments {
        io(&module, a.ty, a.binding.as_ref(), stage, false, &mut inputs)?;
    }
    if let Some(r) = &ep.function.result {
        io(&module, r.ty, r.binding.as_ref(), stage, true, &mut outputs)?;
    }
    if stage == ShaderStage::Fragment && !outputs.contains_key(&0) {
        return Err(unsupported("fragment RT0 output required"));
    }
    let options = naga::back::spv::Options {
        // SGFX retains Y-up clip space and 0<=Z<=W. The native viewport applies
        // its transform once; do not apply Naga's Vulkan Y flip here.
        flags: naga::back::spv::WriterFlags::empty(),
        ..Default::default()
    };
    let words = naga::back::spv::write_vec(
        &module,
        &info,
        &options,
        Some(&naga::back::spv::PipelineOptions {
            shader_stage: stage,
            entry_point: entry.into(),
        }),
    )
    .map_err(|e| CompileError::Unsupported(e.to_string()))?;
    Ok(Prepared {
        words,
        entry: entry_c,
        inputs,
        outputs,
    })
}
fn copy_output(ptr: *const u8, len: usize) -> Result<Vec<u8>, CompileError> {
    if len == 0 {
        return Ok(Vec::new());
    }
    if ptr.is_null() {
        return Err(CompileError::CompilerFailed("null Mesa output".into()));
    }
    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(len)
        .map_err(|_| CompileError::OutOfMemory)?;
    // Ownership remains with the C result until Drop; copy into Rust allocator
    // exactly once on pipeline creation, never during Draw submission.
    bytes.extend_from_slice(unsafe { std::slice::from_raw_parts(ptr, len) });
    Ok(bytes)
}
pub(super) fn compile_impl(
    vertex: ShaderSource<'_>,
    ve: &str,
    fragment: ShaderSource<'_>,
    fe: &str,
) -> Result<CompiledPipeline, CompileError> {
    let v = prepare(vertex, ve, ShaderStage::Vertex)?;
    let f = prepare(fragment, fe, ShaderStage::Fragment)?;
    for (location, input) in &f.inputs {
        if v.outputs
            .get(location)
            .is_none_or(|o| o.components != input.components)
        {
            return Err(CompileError::InvalidSource(format!(
                "unmatched varying location {location}"
            )));
        }
    }
    let _guard = COMPILER
        .lock()
        .map_err(|_| CompileError::CompilerFailed("Mesa compiler lock poisoned".into()))?;
    let mut out = ResultC {
        metadata: GraphicsMetadata::default(),
        code: std::ptr::null_mut(),
        code_size: 0,
        coefficients: std::ptr::null_mut(),
        coefficient_size: 0,
    };
    let status = unsafe {
        scarlet_agx_compile(
            v.words.as_ptr(),
            v.words.len(),
            v.entry.as_ptr(),
            f.words.as_ptr(),
            f.words.len(),
            f.entry.as_ptr(),
            &mut out,
        )
    };
    match status {
        0 => {}
        1 => {
            return Err(CompileError::InvalidSource(
                "Mesa SPIR-V translation rejected source".into(),
            ));
        }
        2 => {
            return Err(unsupported(
                "Mesa output requires unsupported preamble/rodata/scratch or shader semantics",
            ));
        }
        3 => return Err(CompileError::OutOfMemory),
        _ => {
            return Err(CompileError::CompilerFailed(format!(
                "Mesa compiler error {status}"
            )));
        }
    }
    if out.code_size > 2 * 1024 * 1024 || out.coefficient_size > 256 {
        return Err(CompileError::CompilerFailed(
            "Mesa output size limit".into(),
        ));
    }
    let coefficients = copy_output(out.coefficients, out.coefficient_size)?;
    out.metadata
        .validate(out.code_size, &coefficients)
        .map_err(|e| CompileError::CompilerFailed(format!("Mesa metadata invalid: {e:?}")))?;
    let code = copy_output(out.code, out.code_size)?;
    Ok(CompiledPipeline {
        code,
        metadata: out.metadata,
        coefficients,
    })
}

pub(super) fn verify_runtime() -> Result<(), CompileError> {
    let _guard = COMPILER
        .lock()
        .map_err(|_| CompileError::CompilerFailed("Mesa compiler lock poisoned".into()))?;
    let status = unsafe { scarlet_agx_runtime_check() };
    if status == 0 {
        Ok(())
    } else {
        Err(CompileError::CompilerFailed(format!(
            "native FP/TLS diagnostic failed: {status}"
        )))
    }
}
