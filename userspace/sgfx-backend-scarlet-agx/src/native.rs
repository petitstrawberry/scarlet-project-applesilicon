//! Native resource/transfer and bounded clear/Draw transport. No CPU renderer.
use crate::attachments::{self, Kind, ResourceKey};
use agx_submit_wire::native as wire;
use core::cell::{RefCell, RefMut};
use gpu_raw::{
    Gpu, GpuBufferInfo, GpuCreateBuffer, GpuCreateImage, GpuImageInfo, GpuImageLayout,
    GpuImagePlaneLayout, GpuQueryInfo, commands,
};
use scarlet_os::handle::{Handle, HandleError};

#[path = "code_buffer.rs"]
mod code_buffer;
pub use code_buffer::{CodeBuffer, CodeBufferRange};

use crate::{
    Admission, DeviceInfoView, Extent2D, PixelRect, ValidationError, validate_device_info,
    validate_response,
};

use crate::policy::{
    self, BACKEND_ID, DIALECT_TOKEN, PolicyError, dialect_features, transfer_span,
};

// Keep the host-testable policy tied to the pinned native constants.
const _: () = {
    assert!(crate::validation::ABI_VERSION == gpu_raw::GPU_ABI_VERSION);
    assert!(crate::validation::MEMORY == gpu_raw::GPU_EXECUTION_SUPPORT_MEMORY);
    assert!(crate::validation::QUEUE == gpu_raw::GPU_EXECUTION_SUPPORT_QUEUE);
    assert!(crate::validation::MAX_COMMAND_BYTES == gpu_raw::GPU_MAX_OPAQUE_COMMAND_SIZE);
    assert!(policy::BGRA8_FORMAT == gpu_raw::GPU_IMAGE_FORMAT_BGRA8_UNORM);
    assert!(policy::LINEAR_MODIFIER == gpu_raw::GPU_IMAGE_MODIFIER_LINEAR);
    assert!(
        policy::BGRA_IMAGE_USAGE
            == gpu_raw::GPU_IMAGE_USAGE_RENDER_TARGET
                | gpu_raw::GPU_IMAGE_USAGE_PRESENTABLE
                | gpu_raw::GPU_IMAGE_USAGE_TRANSFER_DST
                | gpu_raw::GPU_IMAGE_USAGE_TRANSFER_SRC
    );
    assert!(policy::MAX_IMAGE_TRANSFER_BYTES == gpu_raw::GPU_MAX_IMAGE_UPLOAD_SIZE);
    assert!(policy::MAX_BUFFER_TRANSFER_BYTES == gpu_raw::GPU_MAX_BUFFER_UPLOAD_SIZE);
    assert!(core::mem::size_of::<gpu_raw::GpuContextUploadBuffer>() == 48);
    assert!(gpu_raw::GPU_BACKEND_ID_BYTES == 32);
    assert!(gpu_raw::GPU_BACKEND_INFO_BYTES == 64);
    assert!(gpu_raw::GPU_DEVICE_STATE_UNAVAILABLE == 0);
    assert!(gpu_raw::GPU_DEVICE_STATE_READY == 1);
    assert!(gpu_raw::GPU_DEVICE_STATE_LOST == 2);
    assert!(gpu_raw::GPU_RESULT_SUCCESS == 0);
    assert!(gpu_raw::GPU_COMPLETION_PENDING == 0);
    assert!(gpu_raw::GPU_COMPLETION_COMPLETE == 1);
    assert!(gpu_raw::GPU_COMPLETION_FAILED == 2);
    assert!(gpu_raw::GPU_COMPLETION_FAILURE_NONE == 0);
    assert!(gpu_raw::GPU_COMPLETION_FAILURE_DEVICE_LOST == 1);
    assert!(gpu_raw::GPU_COMPLETION_FAILURE_ABANDONED == 2);
    assert!(gpu_raw::GPU_COMPLETION_FAILURE_EXECUTION == 3);
    assert!(gpu_raw::GPU_RESULT_INVALID_ABI == 1);
    assert!(gpu_raw::GPU_RESULT_INVALID_ARGUMENT == 2);
    assert!(gpu_raw::GPU_RESULT_OUT_OF_RESOURCES == 3);
    assert!(gpu_raw::GPU_RESULT_INVALID_STATE == 4);
    assert!(gpu_raw::GPU_RESULT_UNSUPPORTED == 5);
    assert!(gpu_raw::GPU_RESULT_BUSY == 6);
    assert!(gpu_raw::GPU_RESULT_DEVICE_LOST == 7);
    assert!(
        crate::validation::EXECUTION_SUPPORT_VALID
            == gpu_raw::GPU_EXECUTION_SUPPORT_ADDRESS_SPACE
                | gpu_raw::GPU_EXECUTION_SUPPORT_MEMORY
                | gpu_raw::GPU_EXECUTION_SUPPORT_QUEUE
                | gpu_raw::GPU_EXECUTION_SUPPORT_TIMELINE
                | gpu_raw::GPU_EXECUTION_SUPPORT_PRESENTATION
                | gpu_raw::GPU_EXECUTION_SUPPORT_IMAGE_UPLOAD
                | gpu_raw::GPU_EXECUTION_SUPPORT_DEPTH
                | gpu_raw::GPU_EXECUTION_SUPPORT_IMAGE_READBACK
                | gpu_raw::GPU_EXECUTION_SUPPORT_IMAGE_MIPS
                | gpu_raw::GPU_EXECUTION_SUPPORT_TEXTURE_ARRAYS
                | gpu_raw::GPU_EXECUTION_SUPPORT_DEPTH_SAMPLING
                | gpu_raw::GPU_EXECUTION_SUPPORT_NATIVE_NARROW_COLOR
    );
};

#[derive(Debug)]
pub enum Error {
    Native(HandleError),
    Validation(ValidationError),
    InvalidSize,
    InvalidMetadata(&'static str),
    Unsupported,
    UnobservableSubmission(HandleError),
    AcceptedSubmissionFailed(ValidationError),
    CompletionFailed(u32),
}
impl From<HandleError> for Error {
    fn from(value: HandleError) -> Self {
        Self::Native(value)
    }
}
impl From<ValidationError> for Error {
    fn from(value: ValidationError) -> Self {
        Self::Validation(value)
    }
}
impl From<attachments::Error> for Error {
    fn from(value: attachments::Error) -> Self {
        match value {
            attachments::Error::Allocation | attachments::Error::Overflow => {
                Self::Native(HandleError::OutOfResources)
            }
            attachments::Error::Unbound => Self::Validation(ValidationError::NativeResult(
                crate::NativeResult::InvalidState,
            )),
            _ => Self::InvalidMetadata("AGX context attachment registry"),
        }
    }
}
impl From<PolicyError> for Error {
    fn from(value: PolicyError) -> Self {
        match value {
            PolicyError::InvalidSize => Self::InvalidSize,
            PolicyError::InvalidMetadata(field) => Self::InvalidMetadata(field),
        }
    }
}
impl core::fmt::Display for Error {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "native AGX transport: {self:?}")
    }
}
impl core::error::Error for Error {}

/// Validated fixed-size snapshot, including opaque backend data without parsing.
#[derive(Debug)]
pub struct Info {
    raw: GpuQueryInfo,
    admission: Admission,
}
impl Info {
    fn validate(raw: GpuQueryInfo, expected: &[u8]) -> Result<Self, Error> {
        let admission = validate_device_info(
            DeviceInfoView {
                abi_version: raw.abi_version,
                result: raw.result,
                device_state: raw.device_state,
                execution_support: raw.execution_support,
                max_opaque_command_size: raw.max_opaque_command_size,
                reserved: raw.reserved,
                backend_id_len: raw.backend_id_len,
                backend_info_len: raw.backend_info_len,
                backend_id: &raw.backend_id,
                backend_info: &raw.backend_info,
            },
            expected,
        )?;
        Ok(Self { raw, admission })
    }

    pub const fn admission(&self) -> Admission {
        self.admission
    }

    pub fn backend_id(&self) -> &[u8] {
        &self.raw.backend_id[..self.raw.backend_id_len as usize]
    }

    pub fn backend_info(&self) -> &[u8] {
        &self.raw.backend_info[..self.raw.backend_info_len as usize]
    }

    /// Opaque kernel bits, not SGFX capabilities.
    pub const fn backend_feature_bits(&self) -> u64 {
        self.raw.backend_feature_bits
    }
}

/// Owns one real GPU connection. Opening requires a validated ready device;
/// probing may observe a valid unavailable/lost response without admitting use.
pub struct Device {
    gpu: Gpu,
    initial: Info,
}
impl Device {
    pub fn probe(path: &str, expected_backend_id: &[u8]) -> Result<Info, Error> {
        let gpu = Gpu::open(path)?;
        Info::validate(gpu.query_info()?, expected_backend_id)
    }

    pub fn open(path: &str, expected_backend_id: &[u8]) -> Result<Self, Error> {
        let gpu = Gpu::open(path)?;
        let initial = Info::validate(gpu.query_info()?, expected_backend_id)?;
        initial.admission.require_ready()?;
        Ok(Self { gpu, initial })
    }

    /// Re-query the same connection, validating against the admitted identity.
    pub fn query_info(&self) -> Result<Info, Error> {
        Info::validate(self.gpu.query_info()?, self.initial.backend_id())
    }

    /// Negotiate the exact implemented kernel dialect before creating a context.
    /// Resource-only contexts are valid without a queue capability.
    pub fn create_context(&self, expected_dialect_info: &[u8]) -> Result<Context, Error> {
        dialect_features(expected_dialect_info)?;
        self.create_context_inner(Some(expected_dialect_info))
    }

    /// Negotiate the kernel's exact supported resource/clear/Draw descriptor.
    /// All unknown bytes, versions and feature bits fail closed.
    pub fn create_supported_context(&self) -> Result<Context, Error> {
        self.create_context_inner(None)
    }

    pub fn create_native_context(&self) -> Result<Context, Error> {
        self.create_supported_context()
    }

    fn create_context_inner(&self, expected: Option<&[u8]>) -> Result<Context, Error> {
        let current = self.query_info()?;
        current.admission.require_memory()?;
        if current.backend_id() != BACKEND_ID {
            return Err(Error::InvalidMetadata("context backend identity"));
        }
        let mut dialect = gpu_raw::GpuQueryDialect::new(0);
        // SAFETY: Exact initialized query record, exclusively borrowed until return.
        unsafe {
            self.gpu
                .as_handle()
                .control(commands::GPU_QUERY_DIALECT, &mut dialect as *mut _ as usize)
        }?;
        validate_response(dialect.abi_version, dialect.result)?;
        if dialect.flags != 0
            || dialect.reserved != 0
            || dialect.reserved2 != 0
            || dialect.reserved3 != 0
            || dialect.dialect_index != 0
            || dialect.dialect_token != DIALECT_TOKEN
            || dialect.dialect_info_len as usize > dialect.dialect_info.len()
        {
            return Err(Error::InvalidMetadata("AGX dialect query"));
        }
        let descriptor = &dialect.dialect_info[..dialect.dialect_info_len as usize];
        let features = dialect_features(descriptor)?;
        if expected.is_some_and(|expected| expected != descriptor) {
            return Err(Error::InvalidMetadata("unexpected AGX dialect descriptor"));
        }
        let clear = policy::admit_gpu_clear(
            features,
            current.admission.reported_execution_support(),
            current.admission.reported_command_limit(),
        )?;
        let draw = policy::admit_gpu_draw(
            features,
            current.admission.reported_execution_support(),
            current.admission.reported_command_limit(),
        )?;
        let mut request = gpu_raw::GpuCreateContext::new(0, DIALECT_TOKEN);
        // SAFETY: Exact initialized create record, exclusively borrowed until return.
        unsafe {
            self.gpu.as_handle().control(
                commands::GPU_CREATE_CONTEXT,
                &mut request as *mut _ as usize,
            )
        }?;
        let handle = adopt_success(request.result, request.context_handle)?;
        validate_response(request.abi_version, request.result)?;
        if request.flags != 0
            || request.reserved != 0
            || request.reserved2 != 0
            || request.dialect_index != 0
            || request.requested_dialect_token != DIALECT_TOKEN
            || request.effective_dialect_index != 0
            || request.effective_dialect_token != DIALECT_TOKEN
        {
            return Err(Error::InvalidMetadata("AGX context creation"));
        }
        let mut info = gpu_raw::GpuContextInfo::new();
        // SAFETY: Query targets the owned context with its exact ABI record.
        unsafe { handle.control(commands::GPU_CONTEXT_QUERY, &mut info as *mut _ as usize) }?;
        validate_response(info.abi_version, info.result)?;
        if info.reserved != 0
            || info.reserved2 != 0
            || info.effective_dialect_index != 0
            || info.effective_dialect_token != DIALECT_TOKEN
        {
            return Err(Error::InvalidMetadata("AGX context query"));
        }
        let queue = if clear || draw {
            Some(NativeQueue::create(
                &handle,
                current.admission.reported_command_limit(),
            )?)
        } else {
            None
        };
        Ok(Context {
            attachments: RefCell::new(attachments::Registry::default()),
            queue,
            handle,
            support: current.admission.reported_execution_support(),
            features,
        })
    }

    /// Consume one transferred image handle, including on every validation error.
    /// Context attachment subsequently verifies backend/device authority.
    pub fn import_bgra_image(&self, handle: Handle, extent: Extent2D) -> Result<Image, Error> {
        let current = self.query_info()?;
        current.admission.require_memory()?;
        if current.backend_id() != BACKEND_ID {
            return Err(Error::InvalidMetadata("image import backend identity"));
        }
        let mut info = GpuImageInfo::new();
        // SAFETY: Query record is initialized and the transferred handle is owned.
        unsafe { handle.control(commands::GPU_IMAGE_QUERY_INFO, &mut info as *mut _ as usize) }?;
        validate_response(info.abi_version, info.result)?;
        let usage = gpu_raw::GPU_IMAGE_USAGE_TRANSFER_DST | gpu_raw::GPU_IMAGE_USAGE_TRANSFER_SRC;
        if info.format != gpu_raw::GPU_IMAGE_FORMAT_BGRA8_UNORM
            || info.width != extent.width()
            || info.height != extent.height()
            || info.usage & usage != usage
            || info.usage & !gpu_raw::GPU_IMAGE_USAGE_VALID != 0
            || info.command_resource_token == 0
            || info.allocation_size == 0
        {
            return Err(Error::InvalidMetadata("imported BGRA image"));
        }
        let mut texture = gpu_raw::GpuTextureInfo {
            abi_version: gpu_raw::GPU_ABI_VERSION,
            result: gpu_raw::GPU_RESULT_SUCCESS,
            mip_levels: 0,
            array_layers: 0,
            flags: 0,
            reserved: 0,
        };
        // SAFETY: Exact initialized immutable texture query for the owned handle.
        unsafe {
            handle.control(
                commands::GPU_IMAGE_QUERY_TEXTURE,
                &mut texture as *mut _ as usize,
            )
        }?;
        validate_response(texture.abi_version, texture.result)?;
        if texture.mip_levels != 1
            || texture.array_layers != 1
            || texture.flags != 0
            || texture.reserved != 0
        {
            return Err(Error::InvalidMetadata("imported image subresources"));
        }
        let mut layout = GpuImageLayout::new();
        // SAFETY: Exact initialized layout record for this owned handle.
        unsafe {
            handle.control(
                commands::GPU_IMAGE_QUERY_LAYOUT,
                &mut layout as *mut _ as usize,
            )
        }?;
        validate_response(layout.abi_version, layout.result)?;
        validate_layout(&layout, info.allocation_size)?;
        validate_linear_bgra(&info, &layout)?;
        Ok(Image {
            attachment_key: ResourceKey::new()?,
            handle,
            info,
            layout,
        })
    }

    /// Allocate backing only. CPU visibility does not imply coherency or GPU VA.
    /// Query metadata is checked before the owning resource escapes this call.
    pub fn allocate_buffer(&self, byte_len: u64, cpu_visible: bool) -> Result<Buffer, Error> {
        if byte_len == 0 || byte_len > isize::MAX as u64 {
            return Err(Error::InvalidSize);
        }
        self.query_info()?.admission.require_memory()?;
        let flags = if cpu_visible {
            gpu_raw::GPU_BUFFER_FLAG_CPU_VISIBLE
        } else {
            0
        };
        let mut request = GpuCreateBuffer::new(byte_len, flags);
        // SAFETY: exact initialized request record for GPU_CREATE_BUFFER.
        unsafe {
            self.gpu
                .as_handle()
                .control(commands::GPU_CREATE_BUFFER, &mut request as *mut _ as usize)
        }?;
        let handle = adopt_success(request.result, request.buffer_handle)?;
        // On a malformed success, `handle` is already owned and is closed here.
        validate_response(request.abi_version, request.result)?;
        if request.reserved != 0
            || request.flags != flags
            || request.size_bytes != byte_len
            || request.cpu_visible != u32::from(cpu_visible)
            || request.command_resource_token == 0
            || request.allocation_size < byte_len
        {
            return Err(Error::InvalidMetadata("buffer creation response"));
        }
        let mut info = GpuBufferInfo::new();
        // SAFETY: exact initialized query record for this owned buffer handle.
        unsafe {
            handle.control(
                commands::GPU_BUFFER_QUERY_INFO,
                &mut info as *mut _ as usize,
            )
        }?;
        validate_response(info.abi_version, info.result)?;
        if info.flags != flags
            || info.cpu_visible != u32::from(cpu_visible)
            || info.size_bytes != request.allocation_size
            || info.allocation_size != request.allocation_size
            || info.command_resource_token != request.command_resource_token
        {
            return Err(Error::InvalidMetadata(
                "buffer query disagrees with creation",
            ));
        }
        Ok(Buffer {
            attachment_key: ResourceKey::new()?,
            handle,
            info,
            byte_len,
        })
    }

    /// Allocate one BGRA8 backing with transfer/render-target/presentable usage.
    /// Usage alone establishes no connected execution/display capability.
    /// Layout and modifier are owned exactly as reported, never synthesized.
    pub fn allocate_bgra_image(&self, extent: Extent2D) -> Result<Image, Error> {
        let logical_bytes = u64::from(extent.width())
            .checked_mul(u64::from(extent.height()))
            .and_then(|value| value.checked_mul(4))
            .ok_or(Error::InvalidSize)?;
        if logical_bytes > isize::MAX as u64 {
            return Err(Error::InvalidSize);
        }
        self.query_info()?.admission.require_memory()?;
        let usage = policy::BGRA_IMAGE_USAGE;
        let mut request = GpuCreateImage::new_with_usage(extent.width(), extent.height(), usage);
        // SAFETY: exact initialized request record for GPU_CREATE_IMAGE.
        unsafe {
            self.gpu
                .as_handle()
                .control(commands::GPU_CREATE_IMAGE, &mut request as *mut _ as usize)
        }?;
        let handle = adopt_success(request.result, request.image_handle)?;
        validate_response(request.abi_version, request.result)?;
        if request.reserved != 0
            || request.format != gpu_raw::GPU_IMAGE_FORMAT_BGRA8_UNORM
            || request.usage != usage
            || request.width != extent.width()
            || request.height != extent.height()
            || request.command_resource_token == 0
            || request.allocation_size == 0
        {
            return Err(Error::InvalidMetadata("image creation response"));
        }
        let mut info = GpuImageInfo::new();
        // SAFETY: exact initialized query record for this owned image handle.
        unsafe { handle.control(commands::GPU_IMAGE_QUERY_INFO, &mut info as *mut _ as usize) }?;
        validate_response(info.abi_version, info.result)?;
        if info.format != request.format
            || info.usage != usage
            || info.width != extent.width()
            || info.height != extent.height()
            || info.command_resource_token != request.command_resource_token
            || info.allocation_size != request.allocation_size
        {
            return Err(Error::InvalidMetadata(
                "image query disagrees with creation",
            ));
        }
        let mut layout = GpuImageLayout::new();
        // SAFETY: exact initialized layout query for this owned image handle.
        unsafe {
            handle.control(
                commands::GPU_IMAGE_QUERY_LAYOUT,
                &mut layout as *mut _ as usize,
            )
        }?;
        validate_response(layout.abi_version, layout.result)?;
        validate_layout(&layout, info.allocation_size)?;
        validate_linear_bgra(&info, &layout)?;
        Ok(Image {
            attachment_key: ResourceKey::new()?,
            handle,
            info,
            layout,
        })
    }
}

/// One real, context-owned bounded queue. Creation/query occur once on context
/// admission. Its exact size follows actual negotiated feature support.
struct NativeQueue {
    handle: Handle,
    max_command_size: u32,
}
impl NativeQueue {
    fn create(context: &Handle, max_command_size: u32) -> Result<Self, Error> {
        let mut request = gpu_raw::GpuCreateQueue::new();
        // SAFETY: Initialized exact queue creation record for this owned context.
        unsafe { context.control(commands::GPU_CREATE_QUEUE, &mut request as *mut _ as usize) }?;
        let handle = adopt_success(request.result, request.queue_handle)?;
        validate_response(request.abi_version, request.result)?;
        if request.flags != 0
            || request.reserved != 0
            || request.reserved2 != 0
            || request.max_opaque_command_size != max_command_size
        {
            return Err(Error::InvalidMetadata("AGX clear queue creation"));
        }
        let mut info = gpu_raw::GpuQueueInfo::new();
        // SAFETY: Initialized exact query record for the newly owned queue.
        unsafe { handle.control(commands::GPU_QUEUE_QUERY, &mut info as *mut _ as usize) }?;
        validate_response(info.abi_version, info.result)?;
        if info.reserved != 0
            || info.reserved2 != 0
            || info.max_opaque_command_size != request.max_opaque_command_size
        {
            return Err(Error::InvalidMetadata("AGX clear queue query"));
        }
        let mut asynchronous = gpu_raw::GpuQueueAsyncInfo::new();
        // SAFETY: Exact official async capability query, not inferred from QUEUE.
        unsafe {
            handle.control(
                commands::GPU_QUEUE_QUERY_ASYNC,
                &mut asynchronous as *mut _ as usize,
            )
        }?;
        validate_response(asynchronous.abi_version, asynchronous.result)?;
        if asynchronous.reserved != 0
            || asynchronous.reserved2 != 0
            || asynchronous.max_pending_submissions != 1
            || asynchronous.max_opaque_command_size != max_command_size
        {
            return Err(Error::InvalidMetadata(
                "AGX independently owned async queue admission",
            ));
        }
        Ok(Self {
            handle,
            max_command_size,
        })
    }

    fn submit(&self, bytes: &[u8]) -> Result<(), Error> {
        if bytes.is_empty() || bytes.len() > self.max_command_size as usize {
            return Err(Error::InvalidSize);
        }
        let mut request = gpu_raw::GpuQueueSubmitAsync::new(bytes)?;
        // SAFETY: The stack packet remains borrowed until the kernel has copied
        // it into an owned GpuSubmission. The independently driven kernel worker
        // retains physical backing even if response copy or observation fails.
        unsafe {
            self.handle.control(
                commands::GPU_QUEUE_SUBMIT_ASYNC,
                &mut request as *mut _ as usize,
            )
        }
        .map_err(Error::UnobservableSubmission)?;
        // Adopt accepted authority before validating any other response fields.
        // accepted==1 transfers ownership even on failure and with handle zero.
        let completion = if request.accepted == 1 {
            Some(Completion {
                handle: adopt_transferred(request.completion_handle).map_err(
                    |error| match error {
                        Error::Native(error) => Error::UnobservableSubmission(error),
                        error => error,
                    },
                )?,
            })
        } else {
            None
        };
        let response = policy::validate_async_reply(
            policy::AsyncReplyView {
                result: request.result,
                flags: request.flags,
                reserved: request.reserved,
                reserved2: request.reserved2,
                command_ptr: request.command_ptr,
                command_size: request.command_size,
                completion_handle: request.completion_handle,
                accepted: request.accepted,
            },
            bytes.as_ptr() as usize as u64,
            bytes.len() as u32,
        );
        let admission = validate_response(request.abi_version, request.result);
        if let Some(completion) = completion {
            // An accepted failing or malformed response is still observed until
            // terminal status when possible; closing the observer never cancels
            // or releases the kernel worker's retained submission/backing.
            let terminal = completion.wait_terminal();
            response?;
            terminal?;
            admission.map_err(Error::AcceptedSubmissionFailed)?;
            Ok(())
        } else {
            response?;
            admission?;
            Err(Error::InvalidMetadata(
                "unaccepted async submission reported success",
            ))
        }
    }
}

/// Read-only observation authority. Drop closes only this handle; the kernel
/// worker independently retains every accepted physical resource owner.
struct Completion {
    handle: Handle,
}
impl Completion {
    fn wait_terminal(&self) -> Result<(), Error> {
        loop {
            let mut info = gpu_raw::GpuCompletionInfo::new();
            // SAFETY: Exact official completion query for this owned capability.
            unsafe {
                self.handle
                    .control(commands::GPU_COMPLETION_QUERY, &mut info as *mut _ as usize)
            }
            .map_err(Error::UnobservableSubmission)?;
            validate_response(info.abi_version, info.result)
                .map_err(Error::AcceptedSubmissionFailed)?;
            match policy::validate_completion(
                info.state,
                info.failure,
                info.reserved,
                info.reserved2,
            )? {
                policy::CompletionObservation::Complete => return Ok(()),
                policy::CompletionObservation::Failed(failure) => {
                    return Err(Error::CompletionFailed(failure));
                }
                policy::CompletionObservation::Pending => {}
            }
            // No spin, allocation or queue driving by the caller. Readability
            // signals both success and failure; every wake is followed by query.
            // Periodic re-query also tolerates a missed readiness notification.
            use scarlet_os::poll::{self, POLLIN, POLLNVAL, PollHandle};
            let mut handles = [PollHandle::new(self.handle.as_raw() as u32, POLLIN)];
            poll::poll(&mut handles, 1_000_000_000)
                .map_err(|code| Error::UnobservableSubmission(HandleError::SystemError(code)))?;
            if handles[0].revents & POLLNVAL != 0 {
                return Err(Error::UnobservableSubmission(HandleError::InvalidHandle));
            }
        }
    }
}

/// A successful native create transfers ownership even when handle zero is
/// returned. Never treat zero as a sentinel or adopt a failure's handle field.
fn adopt_success(result: u32, raw: u32) -> Result<Handle, Error> {
    validate_response(gpu_raw::GPU_ABI_VERSION, result)?;
    adopt_transferred(raw)
}

fn adopt_transferred(raw: u32) -> Result<Handle, Error> {
    let raw =
        i32::try_from(raw).map_err(|_| Error::InvalidMetadata("child handle is out of range"))?;
    // SAFETY: A successful create or accepted async response transferred this
    // child exactly once. Handle::from_raw consumes it on every return path.
    Ok(unsafe { Handle::from_raw(raw) }?)
}

fn validate_layout(layout: &GpuImageLayout, allocation_size: u64) -> Result<(), Error> {
    let planes =
        usize::try_from(layout.plane_count).map_err(|_| Error::InvalidMetadata("plane count"))?;
    if layout.reserved != 0
        || layout.total_size == 0
        || layout.total_size > allocation_size
        || !layout.alignment.is_power_of_two()
        || planes == 0
        || planes > layout.planes.len()
    {
        return Err(Error::InvalidMetadata("image layout bounds"));
    }
    if layout.planes[..planes].iter().any(|plane| {
        plane.reserved != 0
            || plane.size == 0
            || plane.row_pitch == 0
            || plane.array_pitch == 0
            || plane.block_width == 0
            || plane.block_height == 0
            || plane.bytes_per_block == 0
            || plane
                .offset
                .checked_add(plane.size)
                .is_none_or(|end| end > layout.total_size)
    }) || layout.planes[planes..]
        .iter()
        .any(|plane| *plane != GpuImagePlaneLayout::EMPTY)
    {
        return Err(Error::InvalidMetadata("image plane bounds"));
    }
    Ok(())
}

/// Owns a dialect-negotiated native context. The kernel context owns attachment
/// references until explicit detachment or context destruction.
pub struct Context {
    attachments: RefCell<attachments::Registry>,
    // Queue child drops before its context handle. Both native owners are
    // resident across every synchronous call; no queue creation occurs on clear.
    queue: Option<NativeQueue>,
    handle: Handle,
    support: u32,
    features: u64,
}

impl Context {
    fn attachment_registry(&self) -> Result<RefMut<'_, attachments::Registry>, Error> {
        self.attachments.try_borrow_mut().map_err(|_| {
            Error::Validation(ValidationError::NativeResult(crate::NativeResult::Busy))
        })
    }
    fn attachment_token(&self, kind: Kind, identity: ResourceKey) -> Result<u64, Error> {
        let registry = self.attachments.try_borrow().map_err(|_| {
            Error::Validation(ValidationError::NativeResult(crate::NativeResult::Busy))
        })?;
        Ok(registry.token(kind, identity)?)
    }
    pub const fn supports_image_upload(&self) -> bool {
        self.features & 1 != 0 && self.support & gpu_raw::GPU_EXECUTION_SUPPORT_IMAGE_UPLOAD != 0
    }

    pub const fn supports_image_readback(&self) -> bool {
        self.features & 1 != 0 && self.support & gpu_raw::GPU_EXECUTION_SUPPORT_IMAGE_READBACK != 0
    }

    pub const fn supports_gpu_clear(&self) -> bool {
        self.features & wire::GPU_CLEAR_JOB != 0
            && self.support & gpu_raw::GPU_EXECUTION_SUPPORT_QUEUE != 0
            && self.queue.is_some()
    }

    pub const fn supports_clear(&self) -> bool {
        self.supports_gpu_clear()
    }

    pub const fn supports_draw(&self) -> bool {
        self.features & wire::GPU_DRAW_JOB != 0
            && self.support & gpu_raw::GPU_EXECUTION_SUPPORT_QUEUE != 0
            && self.queue.is_some()
    }

    /// Actual native device advertisement, not inferred from image usage.
    /// Callers must additionally open/query the connected real display before
    /// exposing presentation and wait for GPU completion before a native flip.
    pub const fn supports_presentation(&self) -> bool {
        self.support & gpu_raw::GPU_EXECUTION_SUPPORT_PRESENTATION != 0
    }

    /// Enqueue one full-image clear as an independently owned kernel submission,
    /// then wait on its read-only completion. Only observed retirement succeeds;
    /// failure does not certify quiescence or release kernel-retained backing.
    pub fn clear_bgra(&self, image: &Image, rect: PixelRect, rgba: [f32; 4]) -> Result<(), Error> {
        if !self.supports_gpu_clear() {
            return Err(Error::Unsupported);
        }
        if image.info.usage & gpu_raw::GPU_IMAGE_USAGE_TRANSFER_DST == 0 {
            return Err(Error::Unsupported);
        }
        let command = wire::ClearCommand {
            image_token: self.attachment_token(Kind::Image, image.attachment_key)?,
            rect: wire::ClearRect {
                x: rect.x(),
                y: rect.y(),
                width: rect.width(),
                height: rect.height(),
            },
            rgba,
        };
        command
            .validate_extent(image.width(), image.height())
            .map_err(|_| Error::InvalidMetadata("AGX clear bounds/color"))?;
        let mut bytes = [0u8; wire::CLEAR_PACKET_SIZE];
        wire::encode_clear(&mut bytes, command)
            .map_err(|_| Error::InvalidMetadata("AGX clear packet"))?;
        self.queue
            .as_ref()
            .ok_or(Error::Unsupported)?
            .submit(&bytes)
    }

    /// Submit one actual combined clear + programmable Draw. Shader code stays
    /// in the borrowed cache owner's non-mappable native backing. Only bounded
    /// command metadata/coefficient bytes are copied into the kernel request.
    /// Acceptance transfers independently retained physical owners; success
    /// requires terminal COMPLETE observation just as for clear_bgra.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_bgra(
        &self,
        image: &Image,
        rect: PixelRect,
        clear_rgba: [f32; 4],
        code: &CodeBufferRange<'_>,
        metadata: &agx_shader_pack::draw::GraphicsMetadata,
        coefficients: &[u8],
        first_vertex: u32,
        vertex_count: u32,
    ) -> Result<(), Error> {
        if !self.supports_draw() {
            return Err(Error::Unsupported);
        }
        if !code.belongs_to(self) {
            return Err(Error::InvalidMetadata(
                "Draw code belongs to another context",
            ));
        }
        if image.info.usage & gpu_raw::GPU_IMAGE_USAGE_TRANSFER_DST == 0 {
            return Err(Error::Unsupported);
        }
        if coefficients.len() > wire::MAX_COEFFICIENT_BYTES {
            return Err(Error::InvalidSize);
        }
        let clear = wire::ClearCommand {
            image_token: self.attachment_token(Kind::Image, image.attachment_key)?,
            rect: wire::ClearRect {
                x: rect.x(),
                y: rect.y(),
                width: rect.width(),
                height: rect.height(),
            },
            rgba: clear_rgba,
        };
        clear
            .validate_extent(image.width(), image.height())
            .map_err(|_| Error::InvalidMetadata("AGX Draw image bounds/clear color"))?;
        let mut command = wire::DrawCommand {
            clear,
            code_token: code.attachment_token()?,
            code_offset: code.offset(),
            code_length: code.byte_len(),
            first_vertex,
            vertex_count,
            metadata: *metadata,
            coefficients: [0; wire::MAX_COEFFICIENT_BYTES],
            coefficient_length: coefficients.len() as u32,
        };
        command.coefficients[..coefficients.len()].copy_from_slice(coefficients);
        let mut bytes = [0; wire::DRAW_PACKET_SIZE];
        // The parent-owned encoder validates the complete metadata/CF contract
        // before the first native submission or any device mutation.
        wire::encode_draw(&mut bytes, &command)
            .map_err(|_| Error::InvalidMetadata("AGX Draw command metadata"))?;
        self.queue
            .as_ref()
            .ok_or(Error::Unsupported)?
            .submit(&bytes)
    }

    pub fn as_handle(&self) -> &Handle {
        &self.handle
    }

    /// Attach once for an owning resource table. The owner must detach before
    /// releasing its image; the kernel also retires attachments on context drop.
    pub fn bind_image(&self, image: &Image) -> Result<u64, Error> {
        let raw = image.handle.as_raw() as u32;
        let identity = image.attachment_key; // Private owning-wrapper identity, never command authority.
        let mut registry = self.attachment_registry()?;
        registry.prepare_bind(Kind::Image, identity)?;
        let mut request = gpu_raw::GpuContextAttachImage::new(raw);
        // SAFETY: Exact initialized context request and live child capability.
        // Registry capacity is reserved before this possibly mutating control.
        if let Err(error) = unsafe {
            self.handle.control(
                commands::GPU_CONTEXT_ATTACH_IMAGE,
                &mut request as *mut _ as usize,
            )
        } {
            registry.poison(); // Response transport cannot prove reference counts.
            return Err(error.into());
        }
        if let Err(error) = validate_response(request.abi_version, request.result) {
            if request.abi_version != gpu_raw::GPU_ABI_VERSION
                || request.result == gpu_raw::GPU_RESULT_SUCCESS
                || request.result > gpu_raw::GPU_RESULT_DEVICE_LOST
            {
                registry.poison();
            }
            if request.result == gpu_raw::GPU_RESULT_SUCCESS {
                let _ = self.detach_image_control(image);
            }
            return Err(error.into());
        }
        if request.flags != 0 || request.reserved != 0 || request.image_handle != raw {
            registry.poison();
            let _ = self.detach_image_control(image);
            return Err(Error::InvalidMetadata("image attachment response"));
        }
        // The nonzero context token may differ from resource identity. Repeated
        // attachments must return the same token until the final detach.
        match registry.commit_bind(Kind::Image, identity, request.command_resource_token) {
            Ok(token) => Ok(token),
            Err(error) => {
                let _ = self.detach_image_control(image);
                Err(error.into())
            }
        }
    }

    pub fn unbind_image(&self, image: &Image) -> Result<(), Error> {
        let mut registry = self.attachment_registry()?;
        registry.token(Kind::Image, image.attachment_key)?;
        if let Err(error) = self.detach_image_control(image) {
            registry.poison();
            return Err(error);
        }
        registry.commit_unbind(Kind::Image, image.attachment_key)?;
        Ok(())
    }

    fn detach_image_control(&self, image: &Image) -> Result<(), Error> {
        let raw = image.handle.as_raw() as u32;
        let mut request = gpu_raw::GpuContextDetachImage::new(raw);
        // SAFETY: Exact initialized context request and live child capability.
        unsafe {
            self.handle.control(
                commands::GPU_CONTEXT_DETACH_IMAGE,
                &mut request as *mut _ as usize,
            )
        }?;
        validate_response(request.abi_version, request.result)?;
        if request.image_handle != raw || request.flags != 0 || request.reserved != 0 {
            return Err(Error::InvalidMetadata("image detachment"));
        }
        Ok(())
    }

    /// Stack-only attachment guard for callers without a persistent resource table.
    pub fn attach_image<'a>(&'a self, image: &'a Image) -> Result<AttachedImage<'a>, Error> {
        let token = self.bind_image(image)?;
        Ok(AttachedImage {
            context: self,
            image,
            token,
            attached: true,
        })
    }

    pub fn bind_buffer(&self, buffer: &Buffer) -> Result<u64, Error> {
        let raw = buffer.handle.as_raw() as u32;
        let identity = buffer.attachment_key; // Private owning-wrapper identity, never command authority.
        let mut registry = self.attachment_registry()?;
        registry.prepare_bind(Kind::Buffer, identity)?;
        let mut request = gpu_raw::GpuContextAttachBuffer::new(raw);
        // SAFETY: Exact initialized context request and live child capability.
        // Registry capacity is reserved before this possibly mutating control.
        if let Err(error) = unsafe {
            self.handle.control(
                commands::GPU_CONTEXT_ATTACH_BUFFER,
                &mut request as *mut _ as usize,
            )
        } {
            registry.poison(); // Response transport cannot prove reference counts.
            return Err(error.into());
        }
        if let Err(error) = validate_response(request.abi_version, request.result) {
            if request.abi_version != gpu_raw::GPU_ABI_VERSION
                || request.result == gpu_raw::GPU_RESULT_SUCCESS
                || request.result > gpu_raw::GPU_RESULT_DEVICE_LOST
            {
                registry.poison();
            }
            if request.result == gpu_raw::GPU_RESULT_SUCCESS {
                let _ = self.detach_buffer_control(buffer);
            }
            return Err(error.into());
        }
        if request.flags != 0 || request.reserved != 0 || request.buffer_handle != raw {
            registry.poison();
            let _ = self.detach_buffer_control(buffer);
            return Err(Error::InvalidMetadata("buffer attachment response"));
        }
        // The nonzero context token may differ from resource identity. Repeated
        // attachments must return the same token until the final detach.
        match registry.commit_bind(Kind::Buffer, identity, request.command_resource_token) {
            Ok(token) => Ok(token),
            Err(error) => {
                let _ = self.detach_buffer_control(buffer);
                Err(error.into())
            }
        }
    }

    pub fn unbind_buffer(&self, buffer: &Buffer) -> Result<(), Error> {
        let mut registry = self.attachment_registry()?;
        registry.token(Kind::Buffer, buffer.attachment_key)?;
        if let Err(error) = self.detach_buffer_control(buffer) {
            registry.poison();
            return Err(error);
        }
        registry.commit_unbind(Kind::Buffer, buffer.attachment_key)?;
        Ok(())
    }

    fn detach_buffer_control(&self, buffer: &Buffer) -> Result<(), Error> {
        let raw = buffer.handle.as_raw() as u32;
        let mut request = gpu_raw::GpuContextDetachBuffer::new(raw);
        // SAFETY: Exact initialized context request and live child capability.
        unsafe {
            self.handle.control(
                commands::GPU_CONTEXT_DETACH_BUFFER,
                &mut request as *mut _ as usize,
            )
        }?;
        validate_response(request.abi_version, request.result)?;
        if request.buffer_handle != raw || request.flags != 0 || request.reserved != 0 {
            return Err(Error::InvalidMetadata("buffer detachment"));
        }
        Ok(())
    }

    pub fn attach_buffer<'a>(&'a self, buffer: &'a Buffer) -> Result<AttachedBuffer<'a>, Error> {
        let token = self.bind_buffer(buffer)?;
        Ok(AttachedBuffer {
            context: self,
            buffer,
            token,
            attached: true,
        })
    }

    /// Upload to an already attached image, borrowing the original SGFX payload.
    /// Native backend begin/end access owns coherency; no userspace staging exists.
    pub fn upload_bgra(
        &self,
        image: &Image,
        pixels: &[u8],
        stride: u32,
        rect: PixelRect,
    ) -> Result<(), Error> {
        if !self.supports_image_upload() {
            return Err(Error::Unsupported);
        }
        self.attachment_token(Kind::Image, image.attachment_key)?;
        policy::validate_image_rect(image.width(), image.height(), rect)?;
        let required = transfer_span(rect, stride, false)?;
        if pixels.len() < required {
            return Err(Error::InvalidSize);
        }
        let mut request = gpu_raw::GpuContextUploadImageBgra::new(
            image.handle.as_raw() as u32,
            &pixels[..required],
            stride,
            native_rect(rect),
        )?;
        let expected = request;
        // SAFETY: Request borrows this live immutable source through a synchronous
        // native call. No kernel pointer is retained on completion.
        unsafe {
            self.handle.control(
                commands::GPU_CONTEXT_UPLOAD_IMAGE_BGRA,
                &mut request as *mut _ as usize,
            )
        }?;
        validate_response(request.abi_version, request.result)?;
        if request.image_handle != expected.image_handle
            || request.reserved != 0
            || request.reserved2 != 0
            || request.source_ptr != expected.source_ptr
            || request.source_length != expected.source_length
            || request.source_stride != stride
            || request.dst_x != rect.x()
            || request.dst_y != rect.y()
            || request.width != rect.width()
            || request.height != rect.height()
        {
            return Err(Error::InvalidMetadata("image upload response"));
        }
        Ok(())
    }

    /// Readback uses native ABI coordinates: rectangle (x,y) is written at (x,y)
    /// in the destination, preserving every byte outside that rectangle.
    pub fn readback_bgra(
        &self,
        image: &Image,
        pixels: &mut [u8],
        stride: u32,
        rect: PixelRect,
    ) -> Result<(), Error> {
        if !self.supports_image_readback() {
            return Err(Error::Unsupported);
        }
        self.attachment_token(Kind::Image, image.attachment_key)?;
        policy::validate_image_rect(image.width(), image.height(), rect)?;
        let required = transfer_span(rect, stride, true)?;
        if pixels.len() < required {
            return Err(Error::InvalidSize);
        }
        let mut request = gpu_raw::GpuContextReadbackImageBgra::new(
            image.handle.as_raw() as u32,
            &mut pixels[..required],
            stride,
            native_rect(rect),
        )?;
        let expected = request;
        // SAFETY: The destination stays exclusively borrowed for this synchronous
        // control. Its exact final-row span has been checked before any syscall.
        unsafe {
            self.handle.control(
                commands::GPU_CONTEXT_READBACK_IMAGE_BGRA,
                &mut request as *mut _ as usize,
            )
        }?;
        validate_response(request.abi_version, request.result)?;
        if request.image_handle != expected.image_handle
            || request.reserved != 0
            || request.reserved2 != 0
            || request.reserved3 != 0
            || request.destination_ptr != expected.destination_ptr
            || request.destination_length != expected.destination_length
            || request.destination_stride != stride
            || request.src_x != rect.x()
            || request.src_y != rect.y()
            || request.width != rect.width()
            || request.height != rect.height()
        {
            return Err(Error::InvalidMetadata("image readback response"));
        }
        Ok(())
    }

    /// Write an attached native buffer under the kernel's CPU-access guard.
    /// The kernel validates authority, copies directly to owned backing and
    /// cleans it to PoC before returning; userspace never creates a mapping.
    /// An error can leave a copied prefix and does not guarantee rollback.
    pub fn write_buffer(&self, buffer: &Buffer, offset: u64, bytes: &[u8]) -> Result<(), Error> {
        if self.support & gpu_raw::GPU_EXECUTION_SUPPORT_MEMORY == 0 {
            return Err(Error::Unsupported);
        }
        self.attachment_token(Kind::Buffer, buffer.attachment_key)?;
        policy::validate_buffer_write(buffer.byte_len(), offset, bytes.len())?;
        let mut request =
            gpu_raw::GpuContextUploadBuffer::new(buffer.handle.as_raw() as u32, offset, bytes)?;
        // SAFETY: The official initialized wire record borrows the original
        // source slice until this synchronous context control returns.
        unsafe {
            self.handle.control(
                commands::GPU_CONTEXT_UPLOAD_BUFFER,
                &mut request as *mut _ as usize,
            )
        }?;
        let result = validate_response(request.abi_version, request.result);
        let uploaded = if request.result == gpu_raw::GPU_RESULT_SUCCESS {
            bytes.len() as u64
        } else {
            0
        };
        if request.reserved != 0
            || request.buffer_handle != buffer.handle.as_raw() as u32
            || request.buffer_offset != offset
            || request.source_ptr != bytes.as_ptr() as usize as u64
            || request.size_bytes != bytes.len() as u64
            || request.uploaded_bytes != uploaded
        {
            return Err(Error::InvalidMetadata("buffer upload response"));
        }
        result?;
        Ok(())
    }
}

/// An attachment borrows both native owners and performs no allocation.
pub struct AttachedImage<'a> {
    context: &'a Context,
    image: &'a Image,
    token: u64,
    attached: bool,
}
impl AttachedImage<'_> {
    pub const fn token(&self) -> u64 {
        self.token
    }
    pub fn upload_bgra(&self, pixels: &[u8], stride: u32, rect: PixelRect) -> Result<(), Error> {
        self.context.upload_bgra(self.image, pixels, stride, rect)
    }
    pub fn readback_bgra(
        &self,
        pixels: &mut [u8],
        stride: u32,
        rect: PixelRect,
    ) -> Result<(), Error> {
        self.context.readback_bgra(self.image, pixels, stride, rect)
    }
    /// Explicit detachment exposes errors which Drop cannot return. On error,
    /// Drop makes one further retirement attempt; the kernel retains ownership.
    pub fn detach(mut self) -> Result<(), Error> {
        self.context.unbind_image(self.image)?;
        self.attached = false;
        Ok(())
    }
}
impl Drop for AttachedImage<'_> {
    fn drop(&mut self) {
        if self.attached {
            let _ = self.context.unbind_image(self.image);
        }
    }
}

pub struct AttachedBuffer<'a> {
    context: &'a Context,
    buffer: &'a Buffer,
    token: u64,
    attached: bool,
}
impl AttachedBuffer<'_> {
    pub const fn token(&self) -> u64 {
        self.token
    }
    pub fn write(&self, offset: u64, bytes: &[u8]) -> Result<(), Error> {
        self.context.write_buffer(self.buffer, offset, bytes)
    }
    pub fn detach(mut self) -> Result<(), Error> {
        self.context.unbind_buffer(self.buffer)?;
        self.attached = false;
        Ok(())
    }
}
impl Drop for AttachedBuffer<'_> {
    fn drop(&mut self) {
        if self.attached {
            let _ = self.context.unbind_buffer(self.buffer);
        }
    }
}

/// Independent owning native buffer; dropping it closes the child capability.
pub struct Buffer {
    attachment_key: ResourceKey,
    handle: Handle,
    info: GpuBufferInfo,
    byte_len: u64,
}
impl Buffer {
    pub const fn byte_len(&self) -> u64 {
        self.byte_len
    }
    pub const fn allocation_size(&self) -> u64 {
        self.info.allocation_size
    }
    pub const fn cpu_visible(&self) -> bool {
        self.info.cpu_visible == 1
    }
    /// Resource identity only; not an attachment token or GPU virtual address.
    pub const fn token(&self) -> u64 {
        self.info.command_resource_token
    }
    pub fn as_handle(&self) -> &Handle {
        &self.handle
    }
}

/// Independent owning image and its immutable backend-selected layout.
/// No pixels are copied, mapped, cleared, rendered or reinterpreted here.
pub struct Image {
    attachment_key: ResourceKey,
    handle: Handle,
    info: GpuImageInfo,
    layout: GpuImageLayout,
}
impl Image {
    pub const fn width(&self) -> u32 {
        self.info.width
    }
    pub const fn height(&self) -> u32 {
        self.info.height
    }
    pub const fn allocation_size(&self) -> u64 {
        self.info.allocation_size
    }
    /// Resource identity only; not an attachment token or GPU virtual address.
    pub const fn token(&self) -> u64 {
        self.info.command_resource_token
    }
    pub const fn layout(&self) -> &GpuImageLayout {
        &self.layout
    }
    pub fn as_handle(&self) -> &Handle {
        &self.handle
    }
    pub fn duplicate_handle(&self) -> Result<Handle, Error> {
        Ok(self.handle.duplicate()?)
    }
}

fn native_rect(rect: PixelRect) -> gpu_raw::GpuImageBgraRect {
    gpu_raw::GpuImageBgraRect::new(rect.x(), rect.y(), rect.width(), rect.height())
}

fn validate_linear_bgra(info: &GpuImageInfo, layout: &GpuImageLayout) -> Result<(), Error> {
    let plane = &layout.planes[0];
    policy::validate_linear_bgra(policy::LinearBgraView {
        width: info.width,
        height: info.height,
        format: info.format,
        modifier: layout.modifier,
        alignment: layout.alignment,
        plane_count: layout.plane_count,
        offset: plane.offset,
        size: plane.size,
        row_pitch: plane.row_pitch,
        array_pitch: plane.array_pitch,
        block_width: plane.block_width,
        block_height: plane.block_height,
        bytes_per_block: plane.bytes_per_block,
    })?;
    Ok(())
}
