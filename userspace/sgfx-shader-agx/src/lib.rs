// SPDX-License-Identifier: MIT
//! Pipeline-creation-only compilation of caller programs to G13 machine code.
//! Keep the returned allocation in the pipeline cache. No per-Draw compilation.
pub use agx_shader_pack::draw::{GraphicsMetadata, ShaderCode};

#[derive(Clone, Copy, Debug)]
pub enum ShaderSource<'a> {
    Wgsl(&'a str),
    SpirV(&'a [u32]),
}

#[derive(Debug)]
pub enum CompileError {
    /// Build did not link the actual Mesa compiler (maps to UNSUPPORTED).
    Unavailable,
    InvalidSource(String),
    Unsupported(String),
    OutOfMemory,
    CompilerFailed(String),
}

#[derive(Debug)]
pub struct CompiledPipeline {
    pub code: Vec<u8>,
    pub metadata: GraphicsMetadata,
    pub coefficients: Vec<u8>,
}

pub fn compile_graphics(
    vertex: ShaderSource<'_>,
    vertex_entry: &str,
    fragment: ShaderSource<'_>,
    fragment_entry: &str,
) -> Result<CompiledPipeline, CompileError> {
    compile_impl(vertex, vertex_entry, fragment, fragment_entry)
}

#[cfg(not(feature = "mesa"))]
fn compile_impl(
    _: ShaderSource<'_>,
    _: &str,
    _: ShaderSource<'_>,
    _: &str,
) -> Result<CompiledPipeline, CompileError> {
    Err(CompileError::Unavailable)
}

#[cfg(feature = "mesa")]
mod mesa;
#[cfg(feature = "mesa")]
use mesa::compile_impl;

/// Explicit cold diagnostic: checks nondefault FP state restoration, separate
/// per-thread TLS values and actual pthread key cleanup. Not called by Draw.
pub fn verify_runtime() -> Result<(), CompileError> {
    #[cfg(feature = "mesa")]
    {
        mesa::verify_runtime()
    }
    #[cfg(not(feature = "mesa"))]
    {
        Err(CompileError::Unavailable)
    }
}
