//! Admission and cold pipeline ownership for the first native programmable path.
//! SGFX 040dbb5 program identities are table-qualified, append-only (256 slots).
//! Shader descriptors are copied only on a cold miss: its public source getter
//! returns an owned copy. Hot draws borrow the cached native program directly.
use crate::boundary::ir_error;
use agx_submit_wire::native::MAX_DRAW_VERTICES;
use sgfx_backend_abi as abi;
use sgfx_core::ir;

const MAX_PIPELINES: usize = 256;

pub(crate) fn validate_pipeline(desc: &ir::ProgrammableRenderPipelineDesc) -> Result<(), i32> {
    let mut targets = desc.color_targets();
    let target = targets.next().ok_or(abi::INVALID)?;
    if target.format() != ir::TextureFormat::Bgra8Unorm
        || target.blend() != ir::BlendState::REPLACE
        || target.write_mask() != ir::ColorWriteMask::ALL
        || targets.next().is_some()
        || desc.topology() != ir::PrimitiveTopology::TriangleList
        || !desc.vertex_buffers().is_empty()
        || !desc.layout().bind_groups().is_empty()
        || !desc.layout().push_constant_ranges().is_empty()
        || desc.depth_state().is_some()
        || desc.raster().cull_mode() != ir::CullMode::None
    {
        return Err(abi::UNSUPPORTED);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Draw {
    pub(crate) pipeline: ir::ProgrammableRenderPipelineId,
    pub(crate) first_vertex: u32,
    pub(crate) vertex_count: u32,
}

/// Stack-only pass state. The first native contract submits one combined
/// clear/draw job at EndRenderPass; a second draw is rejected in preflight.
pub(crate) struct Pass {
    pub(crate) target: ir::TextureId,
    pub(crate) clear: [f32; 4],
    pub(crate) draw: Option<Draw>,
    extent: ir::Extent2D,
    pipeline: Option<ir::ProgrammableRenderPipelineId>,
}
impl Pass {
    pub(crate) fn new(target: ir::TextureId, extent: ir::Extent2D, clear: [f32; 4]) -> Self {
        Self {
            target,
            clear,
            draw: None,
            extent,
            pipeline: None,
        }
    }

    pub(crate) fn select(&mut self, pipeline: ir::ProgrammableRenderPipelineId) {
        self.pipeline = Some(pipeline);
    }

    pub(crate) fn draw(&mut self, vertex_count: u32, first_vertex: u32) -> Result<(), i32> {
        if vertex_count == 0
            || vertex_count > MAX_DRAW_VERTICES
            || !vertex_count.is_multiple_of(3)
            || first_vertex.checked_add(vertex_count).is_none()
        {
            return Err(abi::INVALID);
        }
        if self.draw.is_some() {
            return Err(abi::UNSUPPORTED);
        }
        self.draw = Some(Draw {
            pipeline: self.pipeline.ok_or(abi::INVALID)?,
            first_vertex,
            vertex_count,
        });
        Ok(())
    }

    pub(crate) fn viewport(&self, viewport: ir::Viewport) -> Result<(), i32> {
        if viewport.components()
            == [
                0.0,
                0.0,
                self.extent.width() as f32,
                self.extent.height() as f32,
                0.0,
                1.0,
            ]
        {
            Ok(())
        } else {
            Err(abi::UNSUPPORTED)
        }
    }

    pub(crate) fn scissor(&self, rect: Option<ir::PixelRect>) -> Result<(), i32> {
        if rect.is_none_or(|r| {
            r.x() == 0
                && r.y() == 0
                && r.width() == self.extent.width()
                && r.height() == self.extent.height()
        }) {
            Ok(())
        } else {
            Err(abi::UNSUPPORTED)
        }
    }
}

struct Cached<P> {
    id: ir::ProgrammableRenderPipelineId,
    program: P,
}
pub(crate) struct PipelineCache<P> {
    entries: Vec<Cached<P>>,
}
impl<P> PipelineCache<P> {
    pub(crate) fn new() -> Self {
        Self {
            entries: Vec::new(),
        }
    }
    pub(crate) fn get(&self, id: ir::ProgrammableRenderPipelineId) -> Result<&P, i32> {
        self.entries
            .iter()
            .find(|entry| entry.id == id)
            .map(|entry| &entry.program)
            .ok_or(abi::INVALID)
    }

    pub(crate) fn prepare(
        &mut self,
        table: &ir::ResourceTable,
        id: ir::ProgrammableRenderPipelineId,
        compile: impl FnOnce(&ir::ShaderModuleDesc, &str, &ir::ShaderModuleDesc, &str) -> Result<P, i32>,
    ) -> Result<(), i32> {
        // Validate authority even on a cache hit.
        let reference = table
            .programmable_render_pipeline_ref(id)
            .map_err(ir_error)?;
        if self.entries.iter().any(|entry| entry.id == id) {
            return Ok(());
        }
        if self.entries.len() >= MAX_PIPELINES {
            return Err(abi::OUT_OF_MEMORY);
        }
        let desc = table
            .programmable_render_pipeline_shared(reference)
            .map_err(ir_error)?;
        validate_pipeline(&desc)?;
        self.entries
            .try_reserve(1)
            .map_err(|_| abi::OUT_OF_MEMORY)?;
        let vertex = table
            .shader_module(
                table
                    .shader_module_ref(desc.vertex().module())
                    .map_err(ir_error)?,
            )
            .map_err(ir_error)?;
        // A combined WGSL module is common. Do not copy it twice for two stages.
        let fragment = if desc.vertex().module() == desc.fragment().module() {
            None
        } else {
            Some(
                table
                    .shader_module(
                        table
                            .shader_module_ref(desc.fragment().module())
                            .map_err(ir_error)?,
                    )
                    .map_err(ir_error)?,
            )
        };
        let program = compile(
            &vertex,
            desc.vertex().entry_point(),
            fragment.as_ref().unwrap_or(&vertex),
            desc.fragment().entry_point(),
        )?;
        self.entries.push(Cached { id, program });
        Ok(())
    }
}
