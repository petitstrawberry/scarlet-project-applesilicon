use super::*;
use std::{
    cell::{Cell, RefCell},
    rc::Rc,
};

#[derive(Default)]
struct State {
    allocations: Cell<usize>,
    writes: Cell<usize>,
    imports_dropped: Cell<usize>,
    upload_address: Cell<usize>,
    buffer_address: Cell<usize>,
    fail_allocation: Cell<usize>,
    fail_write: Cell<bool>,
}
struct Fake(Rc<State>);
struct Image {
    extent: ir::Extent2D,
    bytes: RefCell<Vec<u8>>,
}
struct Import(Rc<State>);
impl Drop for Import {
    fn drop(&mut self) {
        self.0.imports_dropped.set(self.0.imports_dropped.get() + 1);
    }
}
impl Transport for Fake {
    type Image = Image;
    type Buffer = Vec<u8>;
    type Import = Import;
    fn supports_upload(&self) -> bool {
        true
    }
    fn supports_readback(&self) -> bool {
        true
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
        self.0.writes.set(self.0.writes.get() + 1);
        self.0.buffer_address.set(bytes.as_ptr() as usize);
        if self.0.fail_write.get() {
            return Err(abi::DEVICE_LOST);
        }
        buffer[offset as usize..offset as usize + bytes.len()].copy_from_slice(bytes);
        Ok(())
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
