use crate::boundary::ir_error;
use crate::programmable::{self, Draw, Pass, PipelineCache};
use agx_submit_wire::native::MAX_CLEAR_DIMENSION;
use sgfx_backend_abi as abi;
use sgfx_core::ir;

const MAX_TRANSFER_BYTES: u64 = 64 * 1024 * 1024;

/// The native adapter owns every capability. Host tests substitute syscall-free
/// storage to exercise preflight and ownership, never to provide rendering.
pub(crate) trait Transport {
    type Image;
    type Buffer;
    type Import;
    type Program;
    fn supports_draw(&self) -> bool {
        false
    }
    fn compile_pipeline(
        &self,
        _: &ir::ShaderModuleDesc,
        _: &str,
        _: &ir::ShaderModuleDesc,
        _: &str,
    ) -> Result<Self::Program, i32> {
        Err(abi::UNSUPPORTED)
    }
    fn draw(
        &self,
        _: &mut Self::Image,
        _: &Self::Program,
        _: [f32; 4],
        _: Draw,
    ) -> Result<(), i32> {
        Err(abi::UNSUPPORTED)
    }
    fn supports_upload(&self) -> bool;
    fn supports_readback(&self) -> bool;
    fn supports_clear(&self) -> bool;
    fn allocate_image(&self, desc: ir::TextureDesc) -> Result<Self::Image, i32>;
    fn allocate_buffer(&self, desc: ir::BufferDesc) -> Result<Self::Buffer, i32>;
    fn upload(&self, image: &mut Self::Image, write: ir::TextureWrite<'_>) -> Result<(), i32>;
    fn write(&self, buffer: &mut Self::Buffer, offset: u64, bytes: &[u8]) -> Result<(), i32>;
    fn clear(&self, image: &mut Self::Image, rgba: [f32; 4]) -> Result<(), i32>;
    fn image_info(&self, image: &Self::Image) -> Result<abi::ImageInfo, i32>;
    fn readback(
        &self,
        image: &Self::Image,
        bytes: &mut [u8],
        stride: u32,
        rect: ir::PixelRect,
    ) -> Result<(), i32>;
    /// Ownership is consumed even if the session or slot subsequently fails.
    fn adopt_import(raw: i32) -> Result<Self::Import, i32>;
    fn import(&self, handle: Self::Import, desc: ir::TextureDesc) -> Result<Self::Image, i32>;
}

struct Texture<I> {
    id: ir::TextureId,
    image: I,
    imported: bool,
}
struct Buffer<B> {
    id: ir::BufferId,
    buffer: B,
}

pub(crate) struct Engine<T: Transport> {
    pub(crate) table: ir::ResourceTable,
    pub(crate) source: u64,
    revision: u64,
    textures: Vec<Texture<T::Image>>,
    buffers: Vec<Buffer<T::Buffer>>,
    programs: PipelineCache<T::Program>,
    pub(crate) transport: T,
    pub(crate) poisoned: bool,
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Failure {
    pub(crate) code: i32,
    pub(crate) changed: bool,
}

fn texture_supported(desc: ir::TextureDesc) -> Result<(), i32> {
    if desc.format() != ir::TextureFormat::Bgra8Unorm
        || desc.mip_level_count() != 1
        || desc.array_layer_count() != 1
    {
        return Err(abi::UNSUPPORTED);
    }
    Ok(())
}

fn clear_pass(table: &ir::ResourceTable, pass: ir::RenderPassDesc<'_>) -> Result<[f32; 4], i32> {
    if pass.depth_attachment().is_some() || pass.color_attachments().count() != 1 {
        return Err(abi::UNSUPPORTED);
    }
    let desc = table.texture(pass.target()).map_err(ir_error)?;
    texture_supported(desc)?;
    if !desc.usage().contains(ir::TextureUsage::RENDER_ATTACHMENT) {
        return Err(abi::INVALID);
    }
    let area = pass.area();
    if area.x() != 0
        || area.y() != 0
        || area.width() != desc.extent().width()
        || area.height() != desc.extent().height()
        || area.width() > MAX_CLEAR_DIMENSION
        || area.height() > MAX_CLEAR_DIMENSION
        || pass.store() != ir::StoreOp::Store
    {
        return Err(abi::UNSUPPORTED);
    }
    match pass.load() {
        ir::LoadOp::Clear(color) if color.components().iter().all(|value| value.is_finite()) => {
            Ok(color.components())
        }
        ir::LoadOp::Clear(_) => Err(abi::INVALID),
        _ => Err(abi::UNSUPPORTED),
    }
}

pub(crate) fn validate_pixels(
    extent: ir::Extent2D,
    rect: ir::PixelRect,
    stride: u32,
    len: usize,
) -> Result<(), i32> {
    let tight = rect.width().checked_mul(4).ok_or(abi::INVALID)?;
    let required = u64::from(stride)
        .checked_mul(u64::from(rect.height() - 1))
        .and_then(|n| n.checked_add(u64::from(tight)))
        .ok_or(abi::INVALID)?;
    if !rect.is_within(extent)
        || stride < tight
        || required > len as u64
        || u64::from(tight) * u64::from(rect.height()) > MAX_TRANSFER_BYTES
    {
        Err(abi::INVALID)
    } else {
        Ok(())
    }
}

fn validate_readback(
    extent: ir::Extent2D,
    rect: ir::PixelRect,
    stride: u32,
    len: usize,
) -> Result<(), i32> {
    validate_pixels(extent, rect, stride, len)?;
    let row_end = u64::from(rect.x() + rect.width()) * 4;
    let end = u64::from(rect.y() + rect.height() - 1)
        .checked_mul(u64::from(stride))
        .and_then(|n| n.checked_add(row_end))
        .ok_or(abi::INVALID)?;
    if row_end > u64::from(stride) || end > len as u64 {
        Err(abi::INVALID)
    } else {
        Ok(())
    }
}

impl<T: Transport> Engine<T> {
    pub(crate) fn new(transport: T, metadata: &[u64], targets: &[u32]) -> Result<Self, i32> {
        let table = ir::ResourceTable::new();
        let (source, revision) = table.sync_abi_snapshot(metadata).map_err(ir_error)?;
        // Validate all requested targets before allocating the first native image.
        for &slot in targets {
            texture_supported(
                table
                    .texture(table.abi_texture(slot).map_err(ir_error)?)
                    .map_err(ir_error)?,
            )?;
        }
        let mut value = Self {
            table,
            source,
            revision,
            textures: Vec::new(),
            buffers: Vec::new(),
            programs: PipelineCache::new(),
            transport,
            poisoned: false,
        };
        for &slot in targets {
            let r = value.table.abi_texture(slot).map_err(ir_error)?;
            let id = r.id();
            let desc = value.table.texture(r).map_err(ir_error)?;
            value.ensure_texture(id, desc)?;
        }
        Ok(value)
    }

    pub(crate) fn sync(&mut self, words: &[u64]) -> Result<(), i32> {
        if self.poisoned {
            return Err(abi::DEVICE_LOST);
        }
        if words.len() < 3 || words[1] != self.source || words[2] < self.revision {
            return Err(abi::INVALID);
        }
        // Parse even an equal-revision snapshot: malformed input is not accepted
        // merely because the untrusted header claims no changes.
        let (textures, buffers) = self.table.abi_retired_resources(words).map_err(ir_error)?;
        match self.table.sync_abi_snapshot(words) {
            Ok((_, revision)) => {
                self.revision = revision;
                self.textures.retain(|r| !textures.contains(&r.id));
                self.buffers.retain(|r| !buffers.contains(&r.id));
                Ok(())
            }
            Err(e) => {
                self.poisoned = true;
                Err(ir_error(e))
            }
        }
    }

    fn ensure_texture(&mut self, id: ir::TextureId, desc: ir::TextureDesc) -> Result<(), i32> {
        if self.textures.iter().any(|r| r.id == id) {
            return Ok(());
        }
        texture_supported(desc)?;
        self.textures
            .try_reserve(1)
            .map_err(|_| abi::OUT_OF_MEMORY)?;
        let image = self.transport.allocate_image(desc)?;
        self.textures.push(Texture {
            id,
            image,
            imported: false,
        });
        Ok(())
    }

    pub(crate) fn image(&mut self, slot: u32) -> Result<abi::ImageInfo, i32> {
        let r = self.table.abi_texture(slot).map_err(ir_error)?;
        let id = r.id();
        let desc = self.table.texture(r).map_err(ir_error)?;
        self.ensure_texture(id, desc)?;
        self.transport.image_info(
            &self
                .textures
                .iter()
                .find(|r| r.id == id)
                .ok_or(abi::INVALID)?
                .image,
        )
    }

    pub(crate) fn readback(
        &mut self,
        slot: u32,
        bytes: &mut [u8],
        stride: u32,
        rect: ir::PixelRect,
    ) -> Result<(), i32> {
        if !self.transport.supports_readback() {
            return Err(abi::UNSUPPORTED);
        }
        let r = self.table.abi_texture(slot).map_err(ir_error)?;
        let id = r.id();
        let desc = self.table.texture(r).map_err(ir_error)?;
        if !desc.usage().contains(ir::TextureUsage::COPY_SRC) {
            return Err(abi::INVALID);
        }
        validate_readback(desc.extent(), rect, stride, bytes.len())?;
        self.ensure_texture(id, desc)?;
        self.transport.readback(
            &self
                .textures
                .iter()
                .find(|r| r.id == id)
                .ok_or(abi::INVALID)?
                .image,
            bytes,
            stride,
            rect,
        )
    }

    pub(crate) fn import(&mut self, slot: u32, owned: T::Import) -> Result<(), i32> {
        let r = self.table.abi_texture(slot).map_err(ir_error)?;
        let id = r.id();
        let desc = self.table.texture(r).map_err(ir_error)?;
        texture_supported(desc)?;
        if self.textures.iter().any(|r| r.id == id) {
            return Err(abi::INVALID);
        }
        self.textures
            .try_reserve(1)
            .map_err(|_| abi::OUT_OF_MEMORY)?;
        let image = self.transport.import(owned, desc)?;
        self.textures.push(Texture {
            id,
            image,
            imported: true,
        });
        Ok(())
    }

    pub(crate) fn release_import(&mut self, slot: u32) -> Result<(), i32> {
        let id = self.table.abi_texture(slot).map_err(ir_error)?.id();
        let index = self
            .textures
            .iter()
            .position(|r| r.id == id && r.imported)
            .ok_or(abi::INVALID)?;
        self.textures.swap_remove(index);
        Ok(())
    }

    /// Three borrowed passes: validation, cold resource preparation, mutation.
    /// No command Vec, upload staging, or payload copy is constructed here.
    pub(crate) unsafe fn execute(&mut self, batch: abi::Batch) -> Result<(), Failure> {
        let mut changed = false;
        let result = (|| {
            if self.poisoned {
                return Err(abi::DEVICE_LOST);
            }
            let batch = ir::abi::Batch {
                table: batch.table,
                words: ir::abi::Span {
                    data: batch.words.data,
                    len: batch.words.len,
                },
                count: batch.count,
            };
            let commands = unsafe { ir::CommandBuffer::from_abi(&self.table, self.source, batch) }
                .map_err(ir_error)?;
            let mut reader = commands.command_reader();
            let mut pass: Option<Pass> = None;
            while let Some(command) = reader.next_command().map_err(ir_error)? {
                match command {
                    ir::Command::BeginRenderPass(desc) => {
                        if pass.is_some() {
                            return Err(abi::INVALID);
                        }
                        if !self.transport.supports_clear() {
                            return Err(abi::UNSUPPORTED);
                        }
                        let rgba = clear_pass(&self.table, *desc)?;
                        let texture = self.table.texture(desc.target()).map_err(ir_error)?;
                        pass = Some(Pass::new(desc.target().id(), texture.extent(), rgba));
                    }
                    ir::Command::EndRenderPass => {
                        if pass.take().is_none() {
                            return Err(abi::INVALID);
                        }
                    }
                    ir::Command::WriteTexture { texture, write } => {
                        if pass.is_some() {
                            return Err(abi::INVALID);
                        }
                        if !self.transport.supports_upload() {
                            return Err(abi::UNSUPPORTED);
                        }
                        let desc = self.table.texture(*texture).map_err(ir_error)?;
                        texture_supported(desc)?;
                        if write.mip_level() != 0 || write.array_layer() != 0 {
                            return Err(abi::UNSUPPORTED);
                        }
                        if !desc.usage().contains(ir::TextureUsage::COPY_DST) {
                            return Err(abi::INVALID);
                        }
                        validate_pixels(
                            desc.extent(),
                            write.destination(),
                            write.bytes_per_row(),
                            write.data().len(),
                        )?;
                    }
                    ir::Command::WriteBuffer {
                        buffer,
                        offset,
                        data,
                    } => {
                        if pass.is_some() {
                            return Err(abi::INVALID);
                        }
                        let desc = self.table.buffer(*buffer).map_err(ir_error)?;
                        if !desc.usage().contains(ir::BufferUsage::COPY_DST)
                            || data.is_empty()
                            || data.len() as u64 > MAX_TRANSFER_BYTES
                            || offset
                                .checked_add(data.len() as u64)
                                .is_none_or(|end| end > desc.size())
                        {
                            return Err(abi::INVALID);
                        }
                    }
                    ir::Command::SetProgrammablePipeline(pipeline) => {
                        if !self.transport.supports_draw() {
                            return Err(abi::UNSUPPORTED);
                        }
                        let active = pass.as_mut().ok_or(abi::INVALID)?;
                        let desc = self
                            .table
                            .programmable_render_pipeline_shared(*pipeline)
                            .map_err(ir_error)?;
                        programmable::validate_pipeline(&desc)?;
                        active.select(pipeline.id());
                    }
                    ir::Command::Draw {
                        vertex_count,
                        first_vertex,
                    } => {
                        pass.as_mut()
                            .ok_or(abi::INVALID)?
                            .draw(*vertex_count, *first_vertex)?;
                    }
                    ir::Command::DrawInstanced {
                        vertex_count,
                        first_vertex,
                        instance_count: 1,
                        first_instance: 0,
                    } => {
                        pass.as_mut()
                            .ok_or(abi::INVALID)?
                            .draw(*vertex_count, *first_vertex)?;
                    }
                    ir::Command::SetViewport(viewport) => {
                        pass.as_ref().ok_or(abi::INVALID)?.viewport(*viewport)?;
                    }
                    ir::Command::SetScissor(scissor) => {
                        pass.as_ref().ok_or(abi::INVALID)?.scissor(*scissor)?;
                    }
                    _ => return Err(abi::UNSUPPORTED),
                }
            }
            if pass.is_some() {
                return Err(abi::INVALID);
            }
            // Prepare the complete resource set before any upload. This pass
            // borrows just the table field, leaving the independent caches mutable.
            let mut reader = commands.command_reader();
            let mut pipeline = None;
            while let Some(command) = reader.next_command().map_err(ir_error)? {
                match command {
                    ir::Command::WriteTexture { .. } | ir::Command::BeginRenderPass(_) => {
                        if matches!(command, ir::Command::BeginRenderPass(_)) {
                            pipeline = None;
                        }
                        let texture = match command {
                            ir::Command::WriteTexture { texture, .. } => *texture,
                            ir::Command::BeginRenderPass(pass) => pass.target(),
                            _ => return Err(abi::INVALID),
                        };
                        let id = texture.id();
                        let desc = self.table.texture(texture).map_err(ir_error)?;
                        if !self.textures.iter().any(|r| r.id == id) {
                            self.textures
                                .try_reserve(1)
                                .map_err(|_| abi::OUT_OF_MEMORY)?;
                            let image = self.transport.allocate_image(desc)?;
                            self.textures.push(Texture {
                                id,
                                image,
                                imported: false,
                            });
                        }
                    }
                    ir::Command::EndRenderPass
                    | ir::Command::SetScissor(_)
                    | ir::Command::SetViewport(_) => {}
                    ir::Command::SetProgrammablePipeline(value) => {
                        pipeline = Some(value.id());
                    }
                    ir::Command::Draw { .. } | ir::Command::DrawInstanced { .. } => {
                        let id = pipeline.ok_or(abi::INVALID)?;
                        self.programs.prepare(&self.table, id, |vs, ve, fs, fe| {
                            self.transport.compile_pipeline(vs, ve, fs, fe)
                        })?;
                    }
                    ir::Command::WriteBuffer { buffer, .. } => {
                        let id = buffer.id();
                        let desc = self.table.buffer(*buffer).map_err(ir_error)?;
                        if !self.buffers.iter().any(|r| r.id == id) {
                            self.buffers
                                .try_reserve(1)
                                .map_err(|_| abi::OUT_OF_MEMORY)?;
                            let buffer = self.transport.allocate_buffer(desc)?;
                            self.buffers.push(Buffer { id, buffer });
                        }
                    }
                    _ => return Err(abi::UNSUPPORTED),
                }
            }
            let mut reader = commands.command_reader();
            while let Some(command) = reader.next_command().map_err(ir_error)? {
                match command {
                    ir::Command::BeginRenderPass(desc) => {
                        let rgba = clear_pass(&self.table, *desc)?;
                        let texture = self.table.texture(desc.target()).map_err(ir_error)?;
                        pass = Some(Pass::new(desc.target().id(), texture.extent(), rgba));
                    }
                    ir::Command::SetProgrammablePipeline(pipeline) => {
                        pass.as_mut().ok_or(abi::INVALID)?.select(pipeline.id());
                    }
                    ir::Command::Draw {
                        vertex_count,
                        first_vertex,
                    }
                    | ir::Command::DrawInstanced {
                        vertex_count,
                        first_vertex,
                        ..
                    } => {
                        pass.as_mut()
                            .ok_or(abi::INVALID)?
                            .draw(*vertex_count, *first_vertex)?;
                    }
                    ir::Command::SetScissor(_) | ir::Command::SetViewport(_) => {}
                    ir::Command::EndRenderPass => {
                        let active = pass.take().ok_or(abi::INVALID)?;
                        let image = &mut self
                            .textures
                            .iter_mut()
                            .find(|r| r.id == active.target)
                            .ok_or(abi::INVALID)?
                            .image;
                        if let Some(draw) = active.draw {
                            let program = self.programs.get(draw.pipeline)?;
                            changed = true;
                            self.transport.draw(image, program, active.clear, draw)?;
                        } else {
                            changed = true;
                            self.transport.clear(image, active.clear)?;
                        }
                    }
                    ir::Command::WriteTexture { texture, write } => {
                        let image = &mut self
                            .textures
                            .iter_mut()
                            .find(|r| r.id == texture.id())
                            .ok_or(abi::INVALID)?
                            .image;
                        // A native call can modify a prefix before reporting
                        // failure, including on its first invocation.
                        changed = true;
                        self.transport.upload(image, *write)?;
                    }
                    ir::Command::WriteBuffer {
                        buffer,
                        offset,
                        data,
                    } => {
                        let buffer = &mut self
                            .buffers
                            .iter_mut()
                            .find(|r| r.id == buffer.id())
                            .ok_or(abi::INVALID)?
                            .buffer;
                        changed = true;
                        self.transport.write(buffer, *offset, data)?;
                    }
                    _ => return Err(abi::UNSUPPORTED),
                }
            }
            Ok(())
        })();
        result.map_err(|code| {
            if changed {
                self.poisoned = true;
            }
            Failure { code, changed }
        })
    }
}

#[cfg(test)]
mod tests;
