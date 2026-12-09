use super::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

type RecordedDraw = (usize, [f32; 4], u32, u32);

#[derive(Default)]
struct State {
    allocations: Cell<usize>,
    writes: Cell<usize>,
    imports_dropped: Cell<usize>,
    upload_address: Cell<usize>,
    buffer_address: Cell<usize>,
    fail_allocation: Cell<usize>,
    fail_write: Cell<bool>,
    clear_enabled: Cell<bool>,
    draw_enabled: Cell<bool>,
    compilations: Cell<usize>,
    fail_compile: Cell<bool>,
    programs_dropped: Cell<usize>,
    compiler_inputs: RefCell<Vec<(String, String, String, bool)>>,
    draws: RefCell<Vec<RecordedDraw>>,
    clears: RefCell<Vec<[f32; 4]>>,
    operations: RefCell<Vec<&'static str>>,
}
struct Fake(Rc<State>);
struct Image {
    extent: ir::Extent2D,
    bytes: RefCell<Vec<u8>>,
}
struct Import(Rc<State>);
struct Program {
    state: Rc<State>,
    number: usize,
}
impl Drop for Program {
    fn drop(&mut self) {
        self.state
            .programs_dropped
            .set(self.state.programs_dropped.get() + 1);
    }
}
impl Drop for Import {
    fn drop(&mut self) {
        self.0.imports_dropped.set(self.0.imports_dropped.get() + 1);
    }
}
impl Transport for Fake {
    type Image = Image;
    type Buffer = Vec<u8>;
    type Import = Import;
    type Program = Program;
    fn supports_draw(&self) -> bool {
        self.0.draw_enabled.get()
    }
    fn compile_pipeline(
        &self,
        vertex: &ir::ShaderModuleDesc,
        ve: &str,
        fragment: &ir::ShaderModuleDesc,
        fe: &str,
    ) -> Result<Program, i32> {
        let n = self.0.compilations.get() + 1;
        self.0.compilations.set(n);
        let ir::ShaderSource::Wgsl(source) = vertex.source() else {
            panic!("spy expects WGSL")
        };
        self.0.compiler_inputs.borrow_mut().push((
            source.clone(),
            ve.into(),
            fe.into(),
            core::ptr::eq(vertex, fragment),
        ));
        if self.0.fail_compile.get() {
            return Err(abi::UNSUPPORTED);
        }
        Ok(Program {
            state: self.0.clone(),
            number: n,
        })
    }
    fn draw(
        &self,
        _: &mut Image,
        program: &Program,
        clear: [f32; 4],
        draw: Draw,
    ) -> Result<(), i32> {
        // Native dispatch spy, not shader compilation or CPU rasterization.
        self.0.operations.borrow_mut().push("draw");
        self.0.draws.borrow_mut().push((
            program.number,
            clear,
            draw.vertex_count,
            draw.first_vertex,
        ));
        if self.0.fail_write.get() {
            Err(abi::DEVICE_LOST)
        } else {
            Ok(())
        }
    }
    fn supports_upload(&self) -> bool {
        true
    }
    fn supports_readback(&self) -> bool {
        true
    }
    fn supports_clear(&self) -> bool {
        self.0.clear_enabled.get()
    }
    fn allocate_image(&self, desc: ir::TextureDesc) -> Result<Image, i32> {
        let n = self.0.allocations.get() + 1;
        self.0.allocations.set(n);
        if self.0.fail_allocation.get() == n {
            return Err(abi::OUT_OF_MEMORY);
        }
        Ok(Image {
            extent: desc.extent(),
            bytes: RefCell::new(vec![
                0;
                (desc.extent().width() * desc.extent().height() * 4)
                    as usize
            ]),
        })
    }
    fn allocate_buffer(&self, desc: ir::BufferDesc) -> Result<Vec<u8>, i32> {
        let n = self.0.allocations.get() + 1;
        self.0.allocations.set(n);
        if self.0.fail_allocation.get() == n {
            return Err(abi::OUT_OF_MEMORY);
        }
        Ok(vec![0; desc.size() as usize])
    }
    fn upload(&self, image: &mut Image, write: ir::TextureWrite<'_>) -> Result<(), i32> {
        self.0.operations.borrow_mut().push("upload");
        self.0.writes.set(self.0.writes.get() + 1);
        self.0.upload_address.set(write.data().as_ptr() as usize);
        if self.0.fail_write.get() {
            return Err(abi::DEVICE_LOST);
        }
        let r = write.destination();
        let mut bytes = image.bytes.borrow_mut();
        for y in 0..r.height() as usize {
            let dst = ((r.y() as usize + y) * image.extent.width() as usize + r.x() as usize) * 4;
            let src = y * write.bytes_per_row() as usize;
            bytes[dst..dst + r.width() as usize * 4]
                .copy_from_slice(&write.data()[src..src + r.width() as usize * 4]);
        }
        Ok(())
    }
    fn write(&self, buffer: &mut Vec<u8>, offset: u64, bytes: &[u8]) -> Result<(), i32> {
        self.0.operations.borrow_mut().push("write");
        self.0.writes.set(self.0.writes.get() + 1);
        self.0.buffer_address.set(bytes.as_ptr() as usize);
        if self.0.fail_write.get() {
            return Err(abi::DEVICE_LOST);
        }
        buffer[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
        Ok(())
    }
    fn clear(&self, _: &mut Image, rgba: [f32; 4]) -> Result<(), i32> {
        // A spy for native dispatch only: do not emulate GPU rendering/fill.
        self.0.operations.borrow_mut().push("clear");
        self.0.clears.borrow_mut().push(rgba);
        if self.0.fail_write.get() {
            Err(abi::DEVICE_LOST)
        } else {
            Ok(())
        }
    }
    fn image_info(&self, image: &Image) -> Result<abi::ImageInfo, i32> {
        Ok(abi::ImageInfo {
            width: image.extent.width(),
            height: image.extent.height(),
            handle: 0,
            reserved: 0,
        })
    }
    fn readback(
        &self,
        image: &Image,
        bytes: &mut [u8],
        stride: u32,
        rect: ir::PixelRect,
    ) -> Result<(), i32> {
        let image_bytes = image.bytes.borrow();
        for y in 0..rect.height() as usize {
            let src =
                ((rect.y() as usize + y) * image.extent.width() as usize + rect.x() as usize) * 4;
            let dst = (rect.y() as usize + y) * stride as usize + rect.x() as usize * 4;
            bytes[dst..dst + rect.width() as usize * 4]
                .copy_from_slice(&image_bytes[src..src + rect.width() as usize * 4]);
        }
        Ok(())
    }
    fn adopt_import(_: i32) -> Result<Import, i32> {
        Err(abi::UNSUPPORTED)
    }
    fn import(&self, _: Import, desc: ir::TextureDesc) -> Result<Image, i32> {
        self.allocate_image(desc)
    }
}

fn texture(table: &ir::ResourceTable) -> ir::TextureRef<'_> {
    table
        .define_texture(
            ir::TextureDesc::new(
                ir::TextureFormat::Bgra8Unorm,
                ir::Extent2D::new(2, 2).unwrap(),
                ir::TextureUsage::COPY_SRC | ir::TextureUsage::COPY_DST,
            )
            .unwrap(),
        )
        .unwrap()
}
fn batch(commands: &ir::CommandBuffer<'_, '_>) -> abi::Batch {
    let b = commands.abi_batch().unwrap();
    abi::Batch {
        table: b.table,
        words: abi::Span {
            data: b.words.data,
            len: b.words.len,
        },
        count: b.count,
    }
}
fn engine(table: &ir::ResourceTable, state: Rc<State>) -> Engine<Fake> {
    Engine::new(Fake(state), &table.abi_snapshot().unwrap(), &[]).unwrap()
}

#[test]
fn real_ir_transfer_keeps_original_upload_addresses_and_reuses_resources() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let texture = texture(&table);
    let buffer = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let pixels = [
        1u8, 2, 3, 4, 5, 6, 7, 8, 0xee, 0xee, 0xee, 0xee, 9, 10, 11, 12, 13, 14, 15, 16,
    ];
    let payload = [20, 21, 22];
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder
        .write_texture(
            texture,
            ir::TextureWrite::new(ir::PixelRect::new(0, 0, 2, 2).unwrap(), 12, &pixels).unwrap(),
        )
        .unwrap();
    encoder.write_buffer(buffer, 3, &payload).unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    let mut e = engine(&table, state.clone());
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(state.upload_address.get(), pixels.as_ptr() as usize);
    assert_eq!(state.buffer_address.get(), payload.as_ptr() as usize);
    assert_eq!(state.allocations.get(), 2);
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(state.allocations.get(), 2);
    assert_eq!(&e.buffers[0].buffer[3..6], &payload);
    let mut out = [0xaa; 20];
    e.readback(0, &mut out, 12, ir::PixelRect::new(0, 0, 2, 2).unwrap())
        .unwrap();
    assert_eq!(&out[..8], &pixels[..8]);
    assert_eq!(&out[12..], &pixels[12..]);
    assert_eq!(&out[8..12], &[0xaa; 4]);
    assert_eq!(e.image(0).unwrap().handle, 0); // zero is a valid native handle
}

#[test]
fn unsupported_tail_prevents_all_native_allocations_and_transfers() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let buffer = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let payload = [1, 2, 3];
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &payload).unwrap();
    encoder.begin_compute_pass().unwrap().end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::UNSUPPORTED,
            changed: false
        })
    );
    assert_eq!((state.allocations.get(), state.writes.get()), (0, 0));
    assert!(!e.poisoned);
}

#[test]
fn malformed_tail_and_wrong_identity_do_not_apply_valid_prefix() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let buffer = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let payload = [1, 2, 3];
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &payload).unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    let mut e = engine(&table, state.clone());
    let mut b = batch(&commands);
    b.table += 1;
    assert!(!unsafe { e.execute(b) }.unwrap_err().changed);
    let original = batch(&commands);
    let mut words = unsafe { original.words.as_slice() }.to_vec();
    words.push(0);
    let bad = abi::Batch {
        words: abi::Span::from_slice(&words),
        count: original.count + 1,
        ..original
    };
    assert_eq!(
        unsafe { e.execute(bad) },
        Err(Failure {
            code: abi::INVALID,
            changed: false
        })
    );
    assert_eq!((state.allocations.get(), state.writes.get()), (0, 0));
}

#[test]
fn late_resource_oom_keeps_pixels_unchanged_and_allows_retry() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let t = texture(&table);
    let b = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let pixels = [5; 16];
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder
        .write_texture(
            t,
            ir::TextureWrite::new(ir::PixelRect::new(0, 0, 2, 2).unwrap(), 8, &pixels).unwrap(),
        )
        .unwrap();
    encoder.write_buffer(b, 0, &[1]).unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    state.fail_allocation.set(2);
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::OUT_OF_MEMORY,
            changed: false
        })
    );
    assert_eq!(state.writes.get(), 0);
    assert!(!e.poisoned);
    state.fail_allocation.set(0);
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(state.allocations.get(), 3); // first image was retained, not reallocated
}

#[test]
fn failed_native_mutation_is_partial_and_poisoned() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let b = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(b, 0, &[1]).unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    state.fail_write.set(true);
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::DEVICE_LOST,
            changed: true
        })
    );
    assert!(e.poisoned);
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::DEVICE_LOST,
            changed: false
        })
    );
    assert_eq!(state.writes.get(), 1);
}

#[test]
fn import_ownership_retires_and_generation_reuse_cannot_alias_old_storage() {
    let table = ir::ResourceTable::new();
    let texture_id = texture(&table).id();
    let state = Rc::new(State::default());
    let mut e = engine(&table, state.clone());
    e.import(99, Import(state.clone())).unwrap_err();
    assert_eq!(state.imports_dropped.get(), 1);
    e.import(0, Import(state.clone())).unwrap();
    assert_eq!(state.imports_dropped.get(), 2);
    e.release_import(0).unwrap();
    assert!(e.textures.is_empty());
    e.image(0).unwrap();
    assert_eq!(e.textures.len(), 1);
    table.release_texture(texture_id).unwrap();
    texture(&table);
    e.sync(&table.abi_snapshot().unwrap()).unwrap();
    assert!(e.textures.is_empty());
    e.image(0).unwrap();
    assert_eq!(state.allocations.get(), 3);
}

#[test]
fn invalid_source_stride_bounds_and_truncated_snapshots_reject() {
    let extent = ir::Extent2D::new(4, 4).unwrap();
    let rect = ir::PixelRect::new(0, 0, 2, 2).unwrap();
    assert_eq!(validate_pixels(extent, rect, 7, 16), Err(abi::INVALID));
    assert_eq!(validate_pixels(extent, rect, 12, 19), Err(abi::INVALID));
    assert_eq!(
        validate_pixels(extent, ir::PixelRect::new(3, 3, 2, 2).unwrap(), 8, 16),
        Err(abi::INVALID)
    );
    let table = ir::ResourceTable::new();
    let state = Rc::new(State::default());
    let mut e = engine(&table, state);
    assert_eq!(e.sync(&[0, e.source, e.revision]), Err(abi::INVALID));
}

#[test]
fn partial_readback_preserves_destination_coordinates_and_untouched_bytes() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let t = texture(&table);
    let pixels: Vec<u8> = (1..=16).collect();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder
        .write_texture(
            t,
            ir::TextureWrite::new(ir::PixelRect::new(0, 0, 2, 2).unwrap(), 8, &pixels).unwrap(),
        )
        .unwrap();
    let commands = encoder.finish().unwrap();
    let mut e = engine(&table, Rc::new(State::default()));
    unsafe { e.execute(batch(&commands)) }.unwrap();
    let rect = ir::PixelRect::new(1, 1, 1, 1).unwrap();
    let mut out = [0xaa; 20];
    e.readback(0, &mut out, 12, rect).unwrap();
    assert_eq!(&out[..16], &[0xaa; 16]);
    assert_eq!(&out[16..], &pixels[12..]);
    assert_eq!(e.readback(0, &mut out[..19], 12, rect), Err(abi::INVALID));
    assert_eq!(e.readback(0, &mut out, 4, rect), Err(abi::INVALID));
}

fn clear_target(table: &ir::ResourceTable) -> ir::TextureRef<'_> {
    table
        .define_texture(
            ir::TextureDesc::new(
                ir::TextureFormat::Bgra8Unorm,
                ir::Extent2D::new(2, 2).unwrap(),
                ir::TextureUsage::RENDER_ATTACHMENT | ir::TextureUsage::COPY_SRC,
            )
            .unwrap(),
        )
        .unwrap()
}

fn pass<'a>(
    table: &'a ir::ResourceTable,
    target: ir::TextureRef<'a>,
    color: ir::Color,
) -> ir::RenderPassDesc<'a> {
    ir::RenderPassDesc::new(
        table,
        target,
        ir::PixelRect::new(0, 0, 2, 2).unwrap(),
        ir::LoadOp::Clear(color),
        ir::StoreOp::Store,
    )
    .unwrap()
}

#[test]
fn clear_dispatches_original_rgba_scalars_after_prior_transfer_and_reuses_image() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let buffer = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    // Keep finite out-of-range values and signed zero intact for native UNORM
    // conversion; the SGFX boundary must not rasterize or build a pixel upload.
    let rgba = [-0.0f32, 1.5, -2.0, 0.25];
    let color = ir::Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3]).unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &[7]).unwrap();
    encoder
        .begin_render_pass(pass(&table, target, color))
        .unwrap()
        .end()
        .unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    state.clear_enabled.set(true);
    let mut e = engine(&table, state.clone());
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(&*state.operations.borrow(), &["write", "clear"]);
    assert_eq!(
        state.clears.borrow()[0].map(f32::to_bits),
        rgba.map(f32::to_bits)
    );
    assert_eq!(state.allocations.get(), 2);
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(state.allocations.get(), 2);
    assert_eq!(state.clears.borrow().len(), 2);
}

#[test]
fn clear_feature_is_required_before_any_allocation_or_prior_write() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let buffer = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &[7]).unwrap();
    encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(1.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap()
        .end()
        .unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::UNSUPPORTED,
            changed: false
        })
    );
    assert_eq!(state.allocations.get(), 0);
    assert!(state.operations.borrow().is_empty());
}

#[test]
fn unbalanced_pass_records_reject_before_native_clear() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(1.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap()
        .end()
        .unwrap();
    let commands = encoder.finish().unwrap();
    let b = batch(&commands);
    let words = unsafe { b.words.as_slice() };
    let begin_words = (words[0] >> 32) as usize;
    let state = Rc::new(State::default());
    state.clear_enabled.set(true);
    let mut e = engine(&table, state.clone());
    for words in [&words[..begin_words], &words[begin_words..]] {
        let incomplete = abi::Batch {
            words: abi::Span::from_slice(words),
            count: 1,
            ..b
        };
        assert_eq!(
            unsafe { e.execute(incomplete) },
            Err(Failure {
                code: abi::INVALID,
                changed: false
            })
        );
    }
    assert_eq!(state.allocations.get(), 0);
    assert!(state.clears.borrow().is_empty());
}

#[test]
fn partial_discard_load_depth_and_multiple_attachment_passes_are_not_clear_support() {
    for mode in 0..5 {
        let table = ir::ResourceTable::new();
        table.enable_abi_commands();
        let target = clear_target(&table);
        let color = ir::Color::rgba(1.0, 0.0, 0.0, 1.0).unwrap();
        let mut desc = match mode {
            0 => ir::RenderPassDesc::new(
                &table,
                target,
                ir::PixelRect::new(1, 0, 1, 2).unwrap(),
                ir::LoadOp::Clear(color),
                ir::StoreOp::Store,
            )
            .unwrap(),
            1 => ir::RenderPassDesc::new(
                &table,
                target,
                ir::PixelRect::new(0, 0, 2, 2).unwrap(),
                ir::LoadOp::Clear(color),
                ir::StoreOp::DontCare,
            )
            .unwrap(),
            2 => ir::RenderPassDesc::new(
                &table,
                target,
                ir::PixelRect::new(0, 0, 2, 2).unwrap(),
                ir::LoadOp::Load,
                ir::StoreOp::Store,
            )
            .unwrap(),
            _ => pass(&table, target, color),
        };
        if mode == 3 {
            let depth = table
                .define_texture(
                    ir::TextureDesc::new(
                        ir::TextureFormat::Depth32Float,
                        ir::Extent2D::new(2, 2).unwrap(),
                        ir::TextureUsage::RENDER_ATTACHMENT,
                    )
                    .unwrap(),
                )
                .unwrap();
            desc = desc
                .with_depth_attachment(&table, depth, ir::DepthLoadOp::Load, ir::StoreOp::Store)
                .unwrap();
        }
        if mode == 4 {
            desc = desc
                .with_color_attachment(
                    &table,
                    clear_target(&table),
                    ir::LoadOp::Clear(color),
                    ir::StoreOp::Store,
                )
                .unwrap();
        }
        let mut encoder = ir::CommandEncoder::new(&table);
        encoder.begin_render_pass(desc).unwrap().end().unwrap();
        let commands = encoder.finish().unwrap();
        let state = Rc::new(State::default());
        state.clear_enabled.set(true);
        let mut e = engine(&table, state.clone());
        assert_eq!(
            unsafe { e.execute(batch(&commands)) },
            Err(Failure {
                code: abi::UNSUPPORTED,
                changed: false
            })
        );
        assert_eq!(state.allocations.get(), 0);
        assert!(state.clears.borrow().is_empty());
    }
}

#[test]
fn draw_in_a_clear_pass_is_rejected_before_clear_or_transfer() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let vertex = table
        .define_buffer(ir::BufferDesc::new(24, ir::BufferUsage::VERTEX).unwrap())
        .unwrap();
    let pipeline = table
        .define_render_pipeline(
            ir::RenderPipelineDesc::new(
                ir::TextureFormat::Bgra8Unorm,
                ir::PrimitiveTopology::TriangleList,
                ir::VertexBufferLayout::new(
                    8,
                    vec![ir::VertexAttribute::new(0, ir::VertexFormat::Float32x2, 0)],
                )
                .unwrap(),
                ir::FragmentProgram::Solid,
                ir::BlendState::REPLACE,
                ir::RasterState::new(ir::CullMode::None, ir::FrontFace::CounterClockwise),
            )
            .unwrap(),
        )
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    let mut render = encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(1.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.set_pipeline(pipeline).unwrap();
    render.set_vertex_buffer(vertex, 0).unwrap();
    render
        .set_uniforms(ir::DrawUniforms::new(
            ir::Transform::identity(),
            ir::Color::rgba(1.0, 1.0, 1.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.draw(3, 0).unwrap();
    render.end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    state.clear_enabled.set(true);
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::UNSUPPORTED,
            changed: false
        })
    );
    assert_eq!(state.allocations.get(), 0);
    assert!(state.operations.borrow().is_empty());
}

#[test]
fn native_clear_failure_is_partial_and_blocks_further_calls() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(1.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap()
        .end()
        .unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    state.clear_enabled.set(true);
    state.fail_write.set(true);
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::DEVICE_LOST,
            changed: true
        })
    );
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::DEVICE_LOST,
            changed: false
        })
    );
    assert_eq!(state.clears.borrow().len(), 1);
}

#[test]
fn clear_wire_dimension_limit_rejects_before_prior_transfer() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let extent = ir::Extent2D::new(MAX_CLEAR_DIMENSION + 1, 1).unwrap();
    let target = table
        .define_texture(
            ir::TextureDesc::new(
                ir::TextureFormat::Bgra8Unorm,
                extent,
                ir::TextureUsage::RENDER_ATTACHMENT,
            )
            .unwrap(),
        )
        .unwrap();
    let buffer = table
        .define_buffer(ir::BufferDesc::new(16, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &[1]).unwrap();
    let pass = ir::RenderPassDesc::new(
        &table,
        target,
        ir::PixelRect::new(0, 0, extent.width(), extent.height()).unwrap(),
        ir::LoadOp::Clear(ir::Color::rgba(1.0, 0.0, 0.0, 1.0).unwrap()),
        ir::StoreOp::Store,
    )
    .unwrap();
    encoder.begin_render_pass(pass).unwrap().end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = Rc::new(State::default());
    state.clear_enabled.set(true);
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::UNSUPPORTED,
            changed: false
        })
    );
    assert_eq!(state.allocations.get(), 0);
    assert!(state.operations.borrow().is_empty());
}

// Actual application shader text is passed unchanged to the compiler contract.
// The host transport only records dispatch; hardware pixel evidence is separate.
const APPLICATION_SHADER: &str = r#"
struct Out { @builtin(position) position: vec4<f32>, @location(0) color: vec4<f32> }
@vertex fn app_vertex(@builtin(vertex_index) index: u32) -> Out {
    var positions = array<vec2<f32>, 3>(vec2(-0.8, -0.6), vec2(0.7, -0.5), vec2(0.0, 0.9));
    var out: Out;
    out.position = vec4(positions[index % 3u], 0.0, 1.0);
    out.color = vec4(0.2, 0.7, 0.4, 1.0);
    return out;
}
@fragment fn app_fragment(@location(0) color: vec4<f32>) -> @location(0) vec4<f32> {
    return color;
}
"#;

fn programmable_desc(table: &ir::ResourceTable) -> ir::ProgrammableRenderPipelineDesc {
    let module = table
        .define_shader_module(ir::ShaderModuleDesc::wgsl(APPLICATION_SHADER.into()).unwrap())
        .unwrap();
    ir::ProgrammableRenderPipelineDesc::new(
        ir::ShaderEntryPoint::new(module, ir::ShaderStage::Vertex, "app_vertex".into()).unwrap(),
        ir::ShaderEntryPoint::new(module, ir::ShaderStage::Fragment, "app_fragment".into())
            .unwrap(),
        ir::PipelineLayoutDesc::new(vec![]).unwrap(),
        ir::TextureFormat::Bgra8Unorm,
        None,
        ir::PrimitiveTopology::TriangleList,
        ir::BlendState::REPLACE,
        ir::RasterState::new(ir::CullMode::None, ir::FrontFace::CounterClockwise),
    )
    .unwrap()
}
fn draw_state() -> Rc<State> {
    let state = Rc::new(State::default());
    state.clear_enabled.set(true);
    state.draw_enabled.set(true);
    state
}

#[test]
fn application_draw_compiles_once_and_combines_clear_without_a_pixel_upload() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let pipeline = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let rgba = [0.15, 0.25, 0.35, 1.0];
    let mut encoder = ir::CommandEncoder::new(&table);
    for first in [0, 3] {
        let mut render = encoder
            .begin_render_pass(pass(
                &table,
                target,
                ir::Color::rgba(rgba[0], rgba[1], rgba[2], rgba[3]).unwrap(),
            ))
            .unwrap();
        render.set_programmable_pipeline(pipeline).unwrap();
        render
            .set_viewport(ir::Viewport::new(0.0, 0.0, 2.0, 2.0, 0.0, 1.0).unwrap())
            .unwrap();
        render
            .set_scissor(Some(ir::PixelRect::new(0, 0, 2, 2).unwrap()))
            .unwrap();
        render.draw(3, first).unwrap();
        render.end().unwrap();
    }
    let commands = encoder.finish().unwrap();
    let state = draw_state();
    let mut e = engine(&table, state.clone());
    for _ in 0..2 {
        unsafe { e.execute(batch(&commands)) }.unwrap();
    }
    assert_eq!(state.compilations.get(), 1);
    assert_eq!(
        &*state.compiler_inputs.borrow(),
        &[(
            APPLICATION_SHADER.into(),
            "app_vertex".into(),
            "app_fragment".into(),
            true
        )]
    );
    assert_eq!(
        &*state.draws.borrow(),
        &[
            (1, rgba, 3, 0),
            (1, rgba, 3, 3),
            (1, rgba, 3, 0),
            (1, rgba, 3, 3)
        ]
    );
    assert_eq!(&*state.operations.borrow(), &["draw"; 4]);
    assert!(state.clears.borrow().is_empty());
    assert_eq!(state.writes.get(), 0);
    assert_eq!(state.allocations.get(), 1);
    drop(e);
    assert_eq!(state.programs_dropped.get(), 1);
}

#[test]
fn second_draw_rejects_whole_batch_before_compile_allocation_or_prior_write() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let buffer = table
        .define_buffer(ir::BufferDesc::new(4, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let pipeline = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &[1, 2, 3, 4]).unwrap();
    let mut render = encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.set_programmable_pipeline(pipeline).unwrap();
    render.draw(3, 0).unwrap();
    render.draw(3, 3).unwrap();
    render.end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = draw_state();
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::UNSUPPORTED,
            changed: false
        })
    );
    assert_eq!(state.compilations.get(), 0);
    assert_eq!(state.allocations.get(), 0);
    assert!(state.operations.borrow().is_empty());
}

#[test]
fn compiler_rejection_keeps_prior_upload_untouched_and_allows_retry() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let buffer = table
        .define_buffer(ir::BufferDesc::new(4, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let pipeline = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &[1, 2, 3, 4]).unwrap();
    let mut render = encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.set_programmable_pipeline(pipeline).unwrap();
    render.draw(3, 0).unwrap();
    render.end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = draw_state();
    state.fail_compile.set(true);
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::UNSUPPORTED,
            changed: false
        })
    );
    assert!(state.operations.borrow().is_empty());
    assert!(!e.poisoned);
    state.fail_compile.set(false);
    unsafe { e.execute(batch(&commands)) }.unwrap();
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(state.compilations.get(), 2); // failed entry was not cached
    assert_eq!(
        &*state.operations.borrow(),
        &["write", "draw", "write", "draw"]
    );
}

#[test]
fn draw_failure_is_partial_and_keeps_program_owner_until_session_drop() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let pipeline = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    let mut render = encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.set_programmable_pipeline(pipeline).unwrap();
    render.draw(3, 0).unwrap();
    render.end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = draw_state();
    state.fail_write.set(true);
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::DEVICE_LOST,
            changed: true
        })
    );
    assert_eq!(state.programs_dropped.get(), 0);
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::DEVICE_LOST,
            changed: false
        })
    );
    assert_eq!(state.draws.borrow().len(), 1);
    drop(e);
    assert_eq!(state.programs_dropped.get(), 1);
}

#[test]
fn unsupported_viewport_or_instancing_cannot_apply_preceding_clear() {
    for kind in 0..3 {
        let table = ir::ResourceTable::new();
        table.enable_abi_commands();
        let target = clear_target(&table);
        let pipeline = table
            .define_programmable_render_pipeline(programmable_desc(&table))
            .unwrap();
        let mut encoder = ir::CommandEncoder::new(&table);
        encoder
            .begin_render_pass(pass(
                &table,
                target,
                ir::Color::rgba(1.0, 0.0, 0.0, 1.0).unwrap(),
            ))
            .unwrap()
            .end()
            .unwrap();
        let mut render = encoder
            .begin_render_pass(pass(
                &table,
                target,
                ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
            ))
            .unwrap();
        render.set_programmable_pipeline(pipeline).unwrap();
        match kind {
            0 => render
                .set_viewport(ir::Viewport::new(0.0, 0.0, 1.0, 2.0, 0.0, 1.0).unwrap())
                .unwrap(),
            1 => render
                .set_scissor(Some(ir::PixelRect::new(0, 0, 1, 2).unwrap()))
                .unwrap(),
            _ => {}
        }
        render
            .draw_instanced(3, 0, if kind == 2 { 2 } else { 1 }, 0)
            .unwrap();
        render.end().unwrap();
        let commands = encoder.finish().unwrap();
        let state = draw_state();
        let mut e = engine(&table, state.clone());
        assert_eq!(
            unsafe { e.execute(batch(&commands)) },
            Err(Failure {
                code: abi::UNSUPPORTED,
                changed: false
            })
        );
        assert!(state.operations.borrow().is_empty());
        assert_eq!(state.compilations.get(), 0);
        assert_eq!(state.allocations.get(), 0);
    }
}

#[test]
fn recorded_draw_keeps_its_pipeline_when_later_state_selects_an_unused_one() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let first = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let unused = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    let mut render = encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.set_programmable_pipeline(first).unwrap();
    render.draw(3, 0).unwrap();
    render.set_programmable_pipeline(unused).unwrap();
    render.end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = draw_state();
    let mut e = engine(&table, state.clone());
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(state.compilations.get(), 1);
    assert_eq!(state.draws.borrow()[0].0, 1);
}

#[test]
fn native_vertex_bound_rejects_before_a_preceding_upload_or_compiler_call() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let buffer = table
        .define_buffer(ir::BufferDesc::new(4, ir::BufferUsage::COPY_DST).unwrap())
        .unwrap();
    let pipeline = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    encoder.write_buffer(buffer, 0, &[1, 2, 3, 4]).unwrap();
    let mut render = encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.set_programmable_pipeline(pipeline).unwrap();
    let excessive = agx_submit_wire::native::MAX_DRAW_VERTICES + 2; // next multiple of three
    render.draw(excessive, 0).unwrap();
    render.end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = draw_state();
    let mut e = engine(&table, state.clone());
    assert_eq!(
        unsafe { e.execute(batch(&commands)) },
        Err(Failure {
            code: abi::INVALID,
            changed: false
        })
    );
    assert!(state.operations.borrow().is_empty());
    assert_eq!(state.compilations.get(), 0);
    assert_eq!(state.allocations.get(), 0);
}

#[test]
fn identical_pipeline_slots_from_other_tables_cannot_hit_a_cached_program() {
    let table = ir::ResourceTable::new();
    let first = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let foreign = ir::ResourceTable::new();
    let other = foreign
        .define_programmable_render_pipeline(programmable_desc(&foreign))
        .unwrap();
    assert_eq!(first.slot(), other.slot());
    let mut cache = PipelineCache::new();
    cache
        .prepare(&table, first.id(), |_, _, _, _| Ok(42u32))
        .unwrap();
    assert_eq!(
        cache.prepare(&table, other.id(), |_, _, _, _| panic!(
            "foreign identity reached compiler"
        )),
        Err(abi::INVALID)
    );
    assert_eq!(cache.get(other.id()), Err(abi::INVALID));
    assert_eq!(cache.get(first.id()), Ok(&42));
}

#[test]
fn appending_a_pipeline_snapshot_preserves_the_existing_compiled_owner() {
    let table = ir::ResourceTable::new();
    table.enable_abi_commands();
    let target = clear_target(&table);
    let first = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    let mut render = encoder
        .begin_render_pass(pass(
            &table,
            target,
            ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
        ))
        .unwrap();
    render.set_programmable_pipeline(first).unwrap();
    render.draw(3, 0).unwrap();
    render.end().unwrap();
    let commands = encoder.finish().unwrap();
    let state = draw_state();
    let mut e = engine(&table, state.clone());
    unsafe { e.execute(batch(&commands)) }.unwrap();
    let second = table
        .define_programmable_render_pipeline(programmable_desc(&table))
        .unwrap();
    e.sync(&table.abi_snapshot().unwrap()).unwrap();
    let mut encoder = ir::CommandEncoder::new(&table);
    for pipeline in [second, first] {
        let mut render = encoder
            .begin_render_pass(pass(
                &table,
                target,
                ir::Color::rgba(0.0, 0.0, 0.0, 1.0).unwrap(),
            ))
            .unwrap();
        render.set_programmable_pipeline(pipeline).unwrap();
        render.draw(3, 0).unwrap();
        render.end().unwrap();
    }
    let commands = encoder.finish().unwrap();
    unsafe { e.execute(batch(&commands)) }.unwrap();
    assert_eq!(state.compilations.get(), 2);
    let draws = state.draws.borrow();
    assert_eq!(draws.iter().map(|v| v.0).collect::<Vec<_>>(), vec![1, 2, 1]);
    assert_eq!(state.programs_dropped.get(), 0);
    drop(draws);
    drop(e);
    assert_eq!(state.programs_dropped.get(), 2);
}
