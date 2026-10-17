//! Dynamic-size fixture. Resource changes are cold paths; pixels are never
//! rendered or staged here. Expected clear output is four scalar bytes.
use crate::scene::{CANARY, CLEAR_COLORS, GUARD_BYTES, pixel};
use sgfx_core::ir;

pub const EXTENTS: [(u32, u32); 3] = [(129, 97), (2049, 33), (31, 19)];

struct Target {
    image: ir::TextureId,
    width: u32,
    height: u32,
}
impl Target {
    fn define(table: &ir::ResourceTable, width: u32, height: u32) -> Result<Self, ir::Error> {
        let image = table
            .define_texture(ir::TextureDesc::new(
                ir::TextureFormat::Bgra8Unorm,
                ir::Extent2D::new(width, height)?,
                ir::TextureUsage::RENDER_ATTACHMENT
                    | ir::TextureUsage::COPY_SRC
                    | ir::TextureUsage::COPY_DST,
            )?)?
            .id();
        Ok(Self {
            image,
            width,
            height,
        })
    }
    fn input_stride(&self) -> u32 {
        self.width * 4 + 11
    }
    fn output_stride(&self) -> u32 {
        self.width * 4 + 17
    }
    fn output_span(&self) -> usize {
        (self.output_stride() * self.height) as usize
    }
    fn output_len(&self) -> usize {
        self.output_span() + 2 * GUARD_BYTES
    }
    fn input(&self) -> Vec<u8> {
        let mut bytes =
            vec![CANARY; ((self.height - 1) * self.input_stride() + self.width * 4) as usize];
        for y in 0..self.height {
            for x in 0..self.width {
                let offset = (y * self.input_stride() + x * 4) as usize;
                bytes[offset..offset + 4].copy_from_slice(&pixel(x, y, false));
            }
        }
        bytes
    }
    fn upload<'r, 'd>(
        &self,
        table: &'r ir::ResourceTable,
        bytes: &'d [u8],
    ) -> Result<ir::CommandBuffer<'r, 'd>, ir::Error> {
        let mut encoder = ir::CommandEncoder::new(table);
        encoder.write_texture(
            table.texture_ref(self.image)?,
            ir::TextureWrite::new(
                ir::PixelRect::new(0, 0, self.width, self.height)?,
                self.input_stride(),
                bytes,
            )?,
        )?;
        encoder.finish()
    }
    fn clear<'r>(
        &self,
        table: &'r ir::ResourceTable,
        bgra: [u8; 4],
    ) -> Result<ir::CommandBuffer<'r, 'r>, ir::Error> {
        let [b, g, r, a] = bgra;
        let color = ir::Color::rgba(
            f32::from(r) / 255.0,
            f32::from(g) / 255.0,
            f32::from(b) / 255.0,
            f32::from(a) / 255.0,
        )?;
        let pass = ir::RenderPassDesc::new(
            table,
            table.texture_ref(self.image)?,
            ir::PixelRect::new(0, 0, self.width, self.height)?,
            ir::LoadOp::Clear(color),
            ir::StoreOp::Store,
        )?;
        let mut encoder = ir::CommandEncoder::new(table);
        encoder.begin_render_pass(pass)?.end()?;
        encoder.finish()
    }
    fn check(&self, bytes: &[u8], clear: Option<[u8; 4]>) -> Result<(), String> {
        if bytes.len() != self.output_len() {
            return Err("sweep output length mismatch".into());
        }
        for (offset, actual) in bytes.iter().copied().enumerate() {
            let expected = if offset >= GUARD_BYTES && offset < GUARD_BYTES + self.output_span() {
                let relative = offset - GUARD_BYTES;
                let y = relative / self.output_stride() as usize;
                let column = relative % self.output_stride() as usize;
                if column < self.width as usize * 4 {
                    clear.unwrap_or_else(|| pixel((column / 4) as u32, y as u32, false))[column % 4]
                } else {
                    CANARY
                }
            } else {
                CANARY
            };
            if actual != expected {
                return Err(format!(
                    "sweep {}x{} byte {offset}: got {actual:#04x}, expected {expected:#04x}",
                    self.width, self.height
                ));
            }
        }
        Ok(())
    }
}

#[cfg(target_os = "scarlet")]
fn sync(session: &crate::native::Owned<'_>, table: &ir::ResourceTable) -> Result<(), String> {
    let snapshot = table
        .abi_snapshot()
        .map_err(|e| format!("sweep snapshot: {e:?}"))?;
    // SAFETY: The complete official snapshot remains borrowed during sync.
    crate::native::status(
        unsafe {
            (session.api.sync_resources)(session.raw, sgfx_backend_abi::Span::from_slice(&snapshot))
        },
        "sweep resource sync",
    )
}

#[cfg(target_os = "scarlet")]
fn readback(
    session: &crate::native::Owned<'_>,
    target: &Target,
    slot: u32,
    output: &mut [u8],
    clear: Option<[u8; 4]>,
) -> Result<(), String> {
    output.fill(CANARY);
    // SAFETY: Exclusive output span excludes BOTH allocation guards. The full
    // image destination and its row padding remain valid until this returns.
    crate::native::status(
        unsafe {
            (session.api.readback)(
                session.raw,
                slot,
                output.as_mut_ptr().add(GUARD_BYTES),
                target.output_span(),
                target.output_stride(),
                sgfx_backend_abi::Rect {
                    x: 0,
                    y: 0,
                    width: target.width,
                    height: target.height,
                },
            )
        },
        "sweep readback",
    )?;
    target.check(output, clear)
}

#[cfg(target_os = "scarlet")]
pub(crate) fn run<'a>(
    session: &crate::native::Owned<'a>,
    table: &ir::ResourceTable,
) -> Result<crate::native::Owned<'a>, String> {
    use crate::{
        log,
        native::{inspect_extent_image, submit},
    };
    let mut previous: Option<(ir::TextureId, u64)> = None;
    let mut last_receipt = None;
    for (index, (width, height)) in EXTENTS.into_iter().enumerate() {
        let target =
            Target::define(table, width, height).map_err(|e| format!("sweep define: {e:?}"))?;
        sync(session, table)?;
        let slot = table
            .texture_ref(target.image)
            .map_err(|e| format!("sweep slot: {e:?}"))?
            .slot() as u32;
        // Native export lazily allocates this SGFX target while the previous
        // target remains live. Only queries use gpu_raw; no native clear path.
        let token = inspect_extent_image(session, slot, width, height)?;
        if let Some((old, old_token)) = previous.take() {
            if token == old_token {
                return Err("sweep new live target reused old resource identity".into());
            }
            table
                .release_texture(old)
                .map_err(|e| format!("sweep retire old: {e:?}"))?;
            sync(session, table)?;
        }
        log(format_args!(
            "SGFX_AGX_SMOKE_SWEEP_TARGET stage={} {}x{} native_pitch={} token={token:#x}\n",
            index + 1,
            width,
            height,
            (width * 4 + 63) & !63
        ));
        let input = target.input();
        let mut output = vec![CANARY; target.output_len()];
        for (job, color) in CLEAR_COLORS.into_iter().enumerate() {
            let upload = target
                .upload(table, &input)
                .map_err(|e| format!("sweep upload IR: {e:?}"))?;
            let receipt = submit(session, &upload)?;
            readback(session, &target, slot, &mut output, None)?;
            drop(receipt);
            let clear = target
                .clear(table, color)
                .map_err(|e| format!("sweep clear IR: {e:?}"))?;
            last_receipt = Some(submit(session, &clear)?);
            // submit waits for COMPLETE before readback or next target mutation.
            readback(session, &target, slot, &mut output, Some(color))?;
            log(format_args!(
                "SGFX_AGX_SMOKE_SWEEP_JOB_OK stage={} job={} {}x{} bgra={color:?} stride={}\n",
                index + 1,
                job + 1,
                width,
                height,
                target.output_stride()
            ));
        }
        previous = Some((target.image, token));
    }
    if let Some((old, _)) = previous {
        table
            .release_texture(old)
            .map_err(|e| format!("sweep final retirement: {e:?}"))?;
        sync(session, table)?;
    }
    log(format_args!(
        "SGFX_AGX_SMOKE_SWEEP_PASS targets={} jobs={}\n",
        EXTENTS.len(),
        EXTENTS.len() * CLEAR_COLORS.len()
    ));
    last_receipt.ok_or_else(|| "sweep executed no jobs".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn sweep_sizes_rebind_slots_and_record_only_canonical_full_clear_store() {
        let table = ir::ResourceTable::new();
        table.enable_abi_commands();
        let mut previous = None;
        let mut previous_slot = None;
        for (index, (width, height)) in EXTENTS.into_iter().enumerate() {
            let target = Target::define(&table, width, height).unwrap();
            let slot = table.texture_ref(target.image).unwrap().slot();
            if let Some(old) = previous.take() {
                table.release_texture(old).unwrap();
            }
            // Third allocation reuses the first slot at a new generation.
            if index == 2 {
                assert_eq!(Some(slot), previous_slot);
            }
            if index == 0 {
                previous_slot = Some(slot);
            }
            assert_eq!((width * 4 + 63) & !63, [576, 8256, 128][index]);
            let input = target.input();
            let upload = target.upload(&table, &input).unwrap();
            let mut reader = upload.command_reader();
            match reader.next_command().unwrap().unwrap() {
                ir::Command::WriteTexture { write, .. } => {
                    assert_eq!(write.data().as_ptr(), input.as_ptr());
                    assert_eq!(write.bytes_per_row(), width * 4 + 11);
                }
                _ => panic!("missing upload"),
            }
            assert!(reader.next_command().unwrap().is_none());
            for color in CLEAR_COLORS {
                let commands = target.clear(&table, color).unwrap();
                assert_eq!(commands.abi_batch().unwrap().count, 2);
                let mut reader = commands.command_reader();
                let ir::Command::BeginRenderPass(pass) = reader.next_command().unwrap().unwrap()
                else {
                    panic!("missing clear pass")
                };
                assert_eq!(
                    pass.area(),
                    ir::PixelRect::new(0, 0, width, height).unwrap()
                );
                assert_eq!(pass.target().slot(), slot);
                assert_eq!(pass.store(), ir::StoreOp::Store);
                assert_eq!(pass.color_attachments().count(), 1);
                assert!(pass.depth_attachment().is_none());
                let ir::LoadOp::Clear(actual) = pass.load() else {
                    panic!("not clear")
                };
                let [b, g, r, a] = color;
                assert_eq!(
                    actual.components(),
                    [r, g, b, a].map(|v| f32::from(v) / 255.0)
                );
                assert!(matches!(
                    reader.next_command().unwrap(),
                    Some(ir::Command::EndRenderPass)
                ));
                assert!(reader.next_command().unwrap().is_none());
                assert!(
                    target
                        .check(&vec![CANARY; target.output_len()], Some(color))
                        .is_err()
                );
            }
            assert_eq!(target.output_stride(), width * 4 + 17);
            assert_eq!(target.output_len(), target.output_span() + 2 * GUARD_BYTES);
            previous = Some(target.image);
        }
        table.release_texture(previous.unwrap()).unwrap();
    }
}
