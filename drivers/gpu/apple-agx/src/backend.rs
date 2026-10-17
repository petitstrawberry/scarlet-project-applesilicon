//! Capability-backed native AGX memory and synchronous transfers.
//! The queue/render feature is admitted separately by the hardware executor.
use crate::bootstrap::Bootstrap;
use alloc::{
    sync::{Arc, Weak},
    vec::Vec,
};
use core::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use scarlet::{
    arch,
    device::gpu::*,
    sync::{Mutex, Waker},
    task, vm,
};

pub const BACKEND_ID: &[u8] = b"scarlet-agx-g13g";
pub const DIALECT_TOKEN: u64 = 0x4147_5800_0000_0001;
const FEATURE_LINEAR_TRANSFERS: u64 = 1;
const STATE_UNAVAILABLE: u8 = 0;
const STATE_READY: u8 = 1;
const STATE_LOST: u8 = 2;
const ALLOWED_USAGE: u32 = GPU_IMAGE_USAGE_TRANSFER_DST | GPU_IMAGE_USAGE_TRANSFER_SRC;
static NEXT_ID: AtomicU64 = AtomicU64::new(1);
const BACKING_GRANULE: u64 = 0x4000;
const PHYSICAL_LIMIT: u64 = 1 << 40;

fn identity() -> Result<u64, &'static str> {
    NEXT_ID
        .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
        .map_err(|_| "apple-agx: resource identity exhausted")
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum AccessKind {
    Image,
    Buffer,
    Gpu,
}
#[derive(Clone, Copy)]
struct Lease {
    token: u64,
    context: u64,
    resource: u64,
    kind: AccessKind,
    task: usize,
}
/// Atomics cover the ready predicate; the task mutex protects only the small
/// lease record, never a transfer or a hardware wait. No guard is heap-owned.
struct AccessGate {
    owner: AtomicU64,
    lease: Mutex<Option<Lease>>,
    changed: Waker,
}
impl AccessGate {
    const fn new() -> Self {
        Self {
            owner: AtomicU64::new(0),
            lease: Mutex::new(None),
            changed: Waker::new_uninterruptible("agx-backing-access"),
        }
    }
}

pub struct Backend {
    pub(crate) boot: Arc<Mutex<Bootstrap>>,
    cookie: u64,
    state: AtomicU8,
    // Every CPU transfer and (future) hardware admission shares this gate.
    gate: AccessGate,
    images: Mutex<Vec<Weak<ImageData>>>,
    buffers: Mutex<Vec<Weak<BufferData>>>,
}

impl Backend {
    pub fn new(boot: Arc<Mutex<Bootstrap>>) -> Result<Arc<Self>, &'static str> {
        Ok(Arc::new(Self {
            boot,
            cookie: identity()?,
            state: AtomicU8::new(STATE_UNAVAILABLE),
            gate: AccessGate::new(),
            images: Mutex::new(Vec::new()),
            buffers: Mutex::new(Vec::new()),
        }))
    }
    pub(crate) fn initialized(&self) {
        // A delayed startup notification cannot resurrect an already lost GPU.
        let _ = self.state.compare_exchange(
            STATE_UNAVAILABLE,
            STATE_READY,
            Ordering::Release,
            Ordering::Relaxed,
        );
    }
    pub(crate) fn lost(&self) {
        if self.state.swap(STATE_LOST, Ordering::AcqRel) != STATE_LOST {
            // Do not clear an in-flight lease: firmware might still own DMA.
            // Waiters observe loss and return without touching the backing.
            self.gate.changed.wake_all();
        }
    }
    fn available(&self) -> Result<(), &'static str> {
        match self.state.load(Ordering::Acquire) {
            STATE_READY => Ok(()),
            STATE_LOST => Err("apple-agx: device lost"),
            _ => Err("apple-agx: firmware is not initialized"),
        }
    }
    fn image(&self, image: &dyn GpuBackendImage) -> Result<Arc<ImageData>, &'static str> {
        if image.backend_cookie() != self.cookie {
            return Err("apple-agx: foreign image");
        }
        let info = image.query_info();
        self.images
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|entry| entry.info == info)
            .ok_or("apple-agx: unknown image identity")
    }
    fn buffer(&self, buffer: &dyn GpuBackendBuffer) -> Result<Arc<BufferData>, &'static str> {
        if buffer.backend_cookie() != self.cookie {
            return Err("apple-agx: foreign buffer");
        }
        let info = buffer.query_info();
        self.buffers
            .lock()
            .iter()
            .filter_map(Weak::upgrade)
            .find(|entry| entry.info == info)
            .ok_or("apple-agx: unknown buffer identity")
    }
    fn acquire_access(
        &self,
        context: u64,
        resource: u64,
        kind: AccessKind,
    ) -> Result<u64, &'static str> {
        self.available()?;
        let current = task::mytask().ok_or("apple-agx: backing access requires task context")?;
        let token = identity()?;
        let lease = Lease {
            token,
            context,
            resource,
            kind,
            task: current.get_id(),
        };
        loop {
            self.available()?;
            if self
                .gate
                .owner
                .compare_exchange(0, token, Ordering::Acquire, Ordering::Relaxed)
                .is_ok()
            {
                {
                    let mut active = self.gate.lease.lock();
                    if active.is_some() {
                        drop(active);
                        self.lost();
                        return Err("apple-agx: backing access ownership corrupted");
                    }
                    *active = Some(lease);
                }
                // Loss can race the uncontended claim. Undo our reservation,
                // not anyone else's, before reporting the loss to generic GPU.
                if let Err(error) = self.available() {
                    self.release_access(context, resource, kind, token);
                    return Err(error);
                }
                return Ok(token);
            }
            // Register-then-recheck closes both release-before-sleep and
            // broadcast-before-registration races. The predicate never locks a
            // task mutex and no lock is held while entering the scheduler.
            self.gate.changed.wait_with_condition(
                current.get_id(),
                current.get_trapframe(),
                None,
                0,
                || {
                    self.gate.owner.load(Ordering::Acquire) == 0
                        || self.state.load(Ordering::Acquire) != STATE_READY
                },
            );
        }
    }
    fn validate_access(
        &self,
        context: u64,
        resource: u64,
        kind: AccessKind,
    ) -> Result<(), &'static str> {
        self.available()?;
        let task = task::mytask()
            .ok_or("apple-agx: transfer callback outside task context")?
            .get_id();
        let active = self.gate.lease.lock();
        match *active {
            Some(lease)
                if lease.context == context
                    && lease.resource == resource
                    && lease.kind == kind
                    && lease.task == task
                    && self.gate.owner.load(Ordering::Acquire) == lease.token =>
            {
                Ok(())
            }
            _ => Err("apple-agx: transfer callback has no matching backing lease"),
        }
    }
    fn release_access(&self, context: u64, resource: u64, kind: AccessKind, token: u64) {
        let current = task::mytask().map(|task| task.get_id());
        let mut active = self.gate.lease.lock();
        let matches = active.as_ref().is_some_and(|lease| {
            token != 0
                && lease.token == token
                && lease.context == context
                && lease.resource == resource
                && lease.kind == kind
                && current == Some(lease.task)
                && self.gate.owner.load(Ordering::Acquire) == token
        });
        if !matches {
            drop(active);
            self.lost();
            return;
        }
        *active = None;
        self.gate.owner.store(0, Ordering::Release);
        drop(active);
        // No waiter/guard allocation on the uncontended begin/end path.
        self.gate.changed.wake_one();
    }
    /// Every future hardware admission must acquire this SAME gate before it
    /// reads/writes backing. Hold the lease through actual stamp completion or
    /// proven DMA quiescence, including faults; firmware ring consumption alone
    /// is not sufficient. No queue is advertised by this resource backend.
    pub fn begin_gpu_access(&self) -> Result<u64, &'static str> {
        self.acquire_access(self.cookie, self.cookie, AccessKind::Gpu)
    }
    /// # Safety
    /// All DMA covered by this lease must have retired or been quiesced. Call
    /// from the acquiring task; never release a lease merely upon doorbell ACK.
    pub unsafe fn end_gpu_access(&self, token: u64) {
        self.release_access(self.cookie, self.cookie, AccessKind::Gpu, token);
    }
}

/// Cloneable front door without cloning physical resource contents.
pub struct NativeBackend(pub Arc<Backend>);
impl GpuBackend for NativeBackend {
    fn query_info(&self) -> GpuBackendInfo {
        let state = match self.0.state.load(Ordering::Acquire) {
            STATE_READY => GpuDeviceState::Ready,
            STATE_LOST => GpuDeviceState::Lost,
            _ => GpuDeviceState::Unavailable,
        };
        let support = if state == GpuDeviceState::Ready {
            GPU_EXECUTION_SUPPORT_MEMORY
                | GPU_EXECUTION_SUPPORT_IMAGE_UPLOAD
                | GPU_EXECUTION_SUPPORT_IMAGE_READBACK
        } else {
            0
        };
        GpuBackendInfo::new(
            GpuDeviceInfo::new(state, support, 0),
            FEATURE_LINEAR_TRANSFERS,
            BACKEND_ID,
            &[],
        )
    }
    fn query_dialect(&self, index: u32) -> Result<GpuBackendDialectInfo, &'static str> {
        self.0.available()?;
        if index != 0 {
            return Err("apple-agx: unknown dialect index");
        }
        let mut descriptor = [0u8; 16];
        descriptor[..4].copy_from_slice(b"AGX1");
        descriptor[4..8].copy_from_slice(&1u32.to_le_bytes());
        descriptor[8..].copy_from_slice(&FEATURE_LINEAR_TRANSFERS.to_le_bytes());
        Ok(GpuBackendDialectInfo::new(0, DIALECT_TOKEN, &descriptor))
    }
    fn create_context(
        &self,
        dialect: GpuBackendDialectDescriptor,
    ) -> Result<Arc<dyn GpuBackendContext>, &'static str> {
        self.0.available()?;
        if dialect.index != 0 || dialect.token != DIALECT_TOKEN {
            return Err("apple-agx: invalid dialect selection");
        }
        Ok(Arc::new(Context {
            backend: Arc::clone(&self.0),
            id: identity()?,
            images: Mutex::new(Vec::new()),
            buffers: Mutex::new(Vec::new()),
        }))
    }
    fn supports_segmented_image_backing(&self) -> bool {
        true
    }
    fn plan_image(
        &self,
        create: GpuImageCreateInfo,
    ) -> Result<GpuBackendImageLayout, &'static str> {
        self.0.available()?;
        if create.format != GPU_IMAGE_FORMAT_BGRA8_UNORM
            || create.usage == 0
            || create.usage & !ALLOWED_USAGE != 0
            || create.width == 0
            || create.height == 0
            || create.width > 16384
            || create.height > 16384
            || create.mip_levels != 1
            || create.array_layers != 1
            || create.cube
        {
            return Err("apple-agx: unsupported image descriptor");
        }
        let pitch = create
            .width
            .checked_mul(4)
            .and_then(|bytes| bytes.checked_add(63))
            .map(|bytes| bytes & !63)
            .ok_or("apple-agx: image pitch overflow")?;
        GpuBackendImageLayout::linear_32bpp(create, pitch, 0x4000)
    }
    fn create_image_with_layout(
        &self,
        create: GpuImageCreateInfo,
        layout: GpuBackendImageLayout,
        backing: GpuImageBackingInfo,
    ) -> Result<Arc<dyn GpuBackendImage>, &'static str> {
        if self.plan_image(create)? != layout || backing.allocation_size < layout.total_size {
            return Err("apple-agx: image backing disagrees with planned layout");
        }
        let mut length = 0u64;
        for segment in backing.physical_segments() {
            let address = segment.physical_addr();
            let bytes = segment.length() as u64;
            if !valid_backing(address, bytes) {
                return Err("apple-agx: invalid image physical extent");
            }
            length = length
                .checked_add(bytes)
                .ok_or("apple-agx: image backing length overflow")?;
        }
        if length != backing.allocation_size {
            return Err("apple-agx: image allocation length mismatch");
        }
        let data = Arc::new(ImageData {
            info: GpuBackendImageInfo::new(create, identity()?, backing.allocation_size),
            layout,
            backing,
        });
        let mut registry = self.0.images.lock();
        registry.retain(|entry| entry.strong_count() != 0);
        registry
            .try_reserve(1)
            .map_err(|_| "apple-agx: image registry allocation failed")?;
        // PMM zeroing must become visible before any GPU/CPU readback observes
        // the new backing. Subsequent uploads clean only their changed rows.
        for segment in data.backing.physical_segments() {
            arch::clean_dcache_to_poc_range(
                vm::phys_to_virt(segment.physical_addr()),
                segment.length(),
            );
        }
        arch::io_wmb();
        registry.push(Arc::downgrade(&data));
        Ok(Arc::new(Image {
            data,
            backend: Arc::clone(&self.0),
        }))
    }
    fn buffer_backing_alignment(&self) -> usize {
        BACKING_GRANULE as usize
    }
    fn create_buffer(
        &self,
        create: GpuBufferCreateInfo,
    ) -> Result<Arc<dyn GpuBackendBuffer>, &'static str> {
        self.0.available()?;
        if !valid_backing(create.paddr, create.allocation_size) {
            return Err("apple-agx: invalid buffer physical extent");
        }
        let data = Arc::new(BufferData {
            info: GpuBackendBufferInfo::new(identity()?, create.allocation_size),
            physical: create.paddr,
        });
        let mut registry = self.0.buffers.lock();
        registry.retain(|entry| entry.strong_count() != 0);
        registry
            .try_reserve(1)
            .map_err(|_| "apple-agx: buffer registry allocation failed")?;
        arch::clean_dcache_to_poc_range(
            vm::phys_to_virt(create.paddr),
            usize::try_from(create.allocation_size)
                .map_err(|_| "apple-agx: buffer allocation too large")?,
        );
        arch::io_wmb();
        registry.push(Arc::downgrade(&data));
        Ok(Arc::new(Buffer {
            data,
            backend: Arc::clone(&self.0),
        }))
    }
}

struct ImageData {
    info: GpuBackendImageInfo,
    layout: GpuBackendImageLayout,
    backing: GpuImageBackingInfo,
}
struct BufferData {
    info: GpuBackendBufferInfo,
    physical: u64,
}
struct Image {
    data: Arc<ImageData>,
    backend: Arc<Backend>,
}
struct Buffer {
    data: Arc<BufferData>,
    backend: Arc<Backend>,
}
impl GpuBackendImage for Image {
    fn query_info(&self) -> GpuBackendImageInfo {
        self.data.info
    }
    fn backend_cookie(&self) -> u64 {
        self.backend.cookie
    }
    fn display_resource(&self) -> Option<GpuDisplayResource> {
        None
    }
}
impl GpuBackendBuffer for Buffer {
    fn query_info(&self) -> GpuBackendBufferInfo {
        self.data.info
    }
    fn backend_cookie(&self) -> u64 {
        self.backend.cookie
    }
}
struct Attached<T> {
    resource: Arc<T>,
    token: u64,
    references: usize,
}
struct Context {
    backend: Arc<Backend>,
    id: u64,
    images: Mutex<Vec<Attached<ImageData>>>,
    buffers: Mutex<Vec<Attached<BufferData>>>,
}
impl Context {
    fn attached_image(&self, image: &dyn GpuBackendImage) -> Result<Arc<ImageData>, &'static str> {
        self.backend.available()?;
        let data = self.backend.image(image)?;
        if !self
            .images
            .lock()
            .iter()
            .any(|entry| Arc::ptr_eq(&entry.resource, &data))
        {
            return Err("apple-agx: image not attached to this context");
        }
        Ok(data)
    }
    fn attached_buffer(
        &self,
        buffer: &dyn GpuBackendBuffer,
    ) -> Result<Arc<BufferData>, &'static str> {
        self.backend.available()?;
        let data = self.backend.buffer(buffer)?;
        if !self
            .buffers
            .lock()
            .iter()
            .any(|entry| Arc::ptr_eq(&entry.resource, &data))
        {
            return Err("apple-agx: buffer not attached to this context");
        }
        Ok(data)
    }
    fn validate_transfer(
        &self,
        image: &dyn GpuBackendImage,
        transfer: GpuImageUploadInfo,
    ) -> Result<Arc<ImageData>, &'static str> {
        let data = self.attached_image(image)?;
        let info = data.info;
        let plane = data.layout.planes[0];
        let expected = u64::from(transfer.dst_y)
            .checked_mul(u64::from(plane.row_pitch))
            .and_then(|offset| offset.checked_add(u64::from(transfer.dst_x) * 4))
            .and_then(|offset| offset.checked_add(plane.offset));
        let end = transfer
            .height
            .checked_sub(1)
            .and_then(|rows| u64::from(rows).checked_mul(u64::from(plane.row_pitch)))
            .and_then(|offset| offset.checked_add(transfer.backing_offset))
            .and_then(|offset| offset.checked_add(u64::from(transfer.width) * 4));
        if transfer.width == 0
            || transfer.height == 0
            || transfer.backing_stride != plane.row_pitch
            || transfer.backing_layer_stride != plane.array_pitch
            || expected != Some(transfer.backing_offset)
            || transfer
                .dst_x
                .checked_add(transfer.width)
                .is_none_or(|end| end > info.width)
            || transfer
                .dst_y
                .checked_add(transfer.height)
                .is_none_or(|end| end > info.height)
            || end.is_none_or(|end| {
                end > data.layout.total_size || end > data.backing.allocation_size
            })
        {
            return Err("apple-agx: invalid linear image transfer");
        }
        self.backend
            .validate_access(self.id, info.command_resource_token, AccessKind::Image)?;
        Ok(data)
    }
}
fn valid_backing(physical: u64, length: u64) -> bool {
    length != 0
        && (physical | length) & (BACKING_GRANULE - 1) == 0
        && usize::try_from(length).is_ok()
        && physical
            .checked_add(length)
            .is_some_and(|end| end <= PHYSICAL_LIMIT)
}
impl GpuBackendContext for Context {
    fn query_info(&self) -> GpuBackendContextInfo {
        GpuBackendContextInfo::new(0, DIALECT_TOKEN)
    }
    fn create_queue(&self) -> Result<Arc<dyn GpuBackendQueue>, &'static str> {
        Err("apple-agx: hardware work queue is not initialized")
    }
    fn attach_image(&self, image: &dyn GpuBackendImage) -> Result<u64, &'static str> {
        self.backend.available()?;
        let data = self.backend.image(image)?;
        let mut images = self.images.lock();
        if let Some(existing) = images
            .iter_mut()
            .find(|entry| Arc::ptr_eq(&entry.resource, &data))
        {
            existing.references = existing
                .references
                .checked_add(1)
                .ok_or("apple-agx: image attachment count overflow")?;
            return Ok(existing.token);
        }
        images
            .try_reserve(1)
            .map_err(|_| "apple-agx: context image allocation failed")?;
        let token = identity()?;
        images.push(Attached {
            resource: data,
            token,
            references: 1,
        });
        Ok(token)
    }
    fn detach_image(&self, image: &dyn GpuBackendImage) -> Result<(), &'static str> {
        let data = self.backend.image(image)?;
        let mut images = self.images.lock();
        let index = images
            .iter()
            .position(|entry| Arc::ptr_eq(&entry.resource, &data))
            .ok_or("apple-agx: image not attached")?;
        if images[index].references > 1 {
            images[index].references -= 1;
        } else {
            images.swap_remove(index);
        }
        Ok(())
    }
    fn attach_buffer(&self, buffer: &dyn GpuBackendBuffer) -> Result<u64, &'static str> {
        self.backend.available()?;
        let data = self.backend.buffer(buffer)?;
        let mut buffers = self.buffers.lock();
        if let Some(existing) = buffers
            .iter_mut()
            .find(|entry| Arc::ptr_eq(&entry.resource, &data))
        {
            existing.references = existing
                .references
                .checked_add(1)
                .ok_or("apple-agx: buffer attachment count overflow")?;
            return Ok(existing.token);
        }
        buffers
            .try_reserve(1)
            .map_err(|_| "apple-agx: context buffer allocation failed")?;
        let token = identity()?;
        buffers.push(Attached {
            resource: data,
            token,
            references: 1,
        });
        Ok(token)
    }
    fn detach_buffer(&self, buffer: &dyn GpuBackendBuffer) -> Result<(), &'static str> {
        let data = self.backend.buffer(buffer)?;
        let mut buffers = self.buffers.lock();
        let index = buffers
            .iter()
            .position(|entry| Arc::ptr_eq(&entry.resource, &data))
            .ok_or("apple-agx: buffer not attached")?;
        if buffers[index].references > 1 {
            buffers[index].references -= 1;
        } else {
            buffers.swap_remove(index);
        }
        Ok(())
    }
    fn begin_image_cpu_access_inline(
        &self,
        image: &dyn GpuBackendImage,
    ) -> Result<Option<u64>, &'static str> {
        let data = self.attached_image(image)?;
        let token = self.backend.acquire_access(
            self.id,
            data.info.command_resource_token,
            AccessKind::Image,
        )?;
        // A detach can have raced a contended acquisition. Recheck attachment
        // before generic code is allowed to copy or perform cache maintenance.
        if let Err(error) = self.attached_image(image) {
            self.backend.release_access(
                self.id,
                data.info.command_resource_token,
                AccessKind::Image,
                token,
            );
            return Err(error);
        }
        Ok(Some(token))
    }
    fn end_image_cpu_access_inline(&self, image: &dyn GpuBackendImage, token: u64) {
        match self.backend.image(image) {
            Ok(data) => self.backend.release_access(
                self.id,
                data.info.command_resource_token,
                AccessKind::Image,
                token,
            ),
            Err(_) => self.backend.lost(),
        }
    }
    fn begin_buffer_cpu_access_inline(
        &self,
        buffer: &dyn GpuBackendBuffer,
    ) -> Result<Option<u64>, &'static str> {
        let data = self.attached_buffer(buffer)?;
        let token = self.backend.acquire_access(
            self.id,
            data.info.command_resource_token,
            AccessKind::Buffer,
        )?;
        if let Err(error) = self.attached_buffer(buffer) {
            self.backend.release_access(
                self.id,
                data.info.command_resource_token,
                AccessKind::Buffer,
                token,
            );
            return Err(error);
        }
        Ok(Some(token))
    }
    fn end_buffer_cpu_access_inline(&self, buffer: &dyn GpuBackendBuffer, token: u64) {
        match self.backend.buffer(buffer) {
            Ok(data) => self.backend.release_access(
                self.id,
                data.info.command_resource_token,
                AccessKind::Buffer,
                token,
            ),
            Err(_) => self.backend.lost(),
        }
    }
    fn upload_buffer(
        &self,
        buffer: &dyn GpuBackendBuffer,
        upload: GpuBufferUploadInfo,
    ) -> Result<(), &'static str> {
        let data = self.attached_buffer(buffer)?;
        if upload.size_bytes == 0
            || upload.size_bytes > u64::from(GPU_MAX_BUFFER_UPLOAD_SIZE)
            || upload
                .offset
                .checked_add(upload.size_bytes)
                .is_none_or(|end| end > data.info.allocation_size)
            || !valid_backing(data.physical, data.info.allocation_size)
        {
            return Err("apple-agx: buffer upload exceeds attached backing");
        }
        self.backend.validate_access(
            self.id,
            data.info.command_resource_token,
            AccessKind::Buffer,
        )?;
        // Generic code already copied into and cleaned this exact range while
        // our inline lease excluded every other context and hardware admission.
        // Neither a second copy nor another clean/invalidate is needed here.
        arch::io_wmb();
        Ok(())
    }
    fn upload_image_bgra(
        &self,
        image: &dyn GpuBackendImage,
        transfer: GpuImageUploadInfo,
    ) -> Result<(), &'static str> {
        let data = self.validate_transfer(image, transfer)?;
        if data.info.usage & GPU_IMAGE_USAGE_TRANSFER_DST == 0 {
            return Err("apple-agx: image not writable by transfer");
        }
        // Generic GPU control copied directly into this immutable linear
        // backing and cleaned changed rows. No staging or second image copy.
        arch::io_wmb();
        Ok(())
    }
    fn readback_image_bgra(
        &self,
        image: &dyn GpuBackendImage,
        transfer: GpuImageUploadInfo,
    ) -> Result<(), &'static str> {
        let data = self.validate_transfer(image, transfer)?;
        if data.info.usage & GPU_IMAGE_USAGE_TRANSFER_SRC == 0 {
            return Err("apple-agx: image not readable by transfer");
        }
        // The inline lease excludes hardware admission while generic GPU
        // code copies the SAME backing to userspace; no intermediate image.
        // Generic private-backing copy_to_user invalidates each copied range.
        // Do not repeat that maintenance or allocate a staging image here.
        arch::io_rmb();
        Ok(())
    }
}
