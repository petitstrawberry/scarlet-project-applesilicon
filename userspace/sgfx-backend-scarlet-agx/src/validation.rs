//! Scalar views of gpu-raw ABI v1; these are not replacement wire records.
//! Native code borrows the actual query arrays without truncation or copying.

pub(crate) const ABI_VERSION: u32 = 1;
pub(crate) const MEMORY: u32 = 1 << 1;
pub(crate) const QUEUE: u32 = 1 << 2;
pub(crate) const EXECUTION_SUPPORT_VALID: u32 = (1 << 12) - 1;
pub(crate) const MAX_COMMAND_BYTES: u32 = 2 * 1024 * 1024;

/// Borrowed fields of the pinned native `GpuQueryInfo`, before validation.
/// Length fields are deliberately kept separate: the gpu-raw convenience
/// accessors clamp malformed lengths and cannot be used for identity admission.
#[derive(Clone, Copy, Debug)]
pub struct DeviceInfoView<'a> {
    pub abi_version: u32,
    pub result: u32,
    pub device_state: u32,
    pub execution_support: u32,
    pub max_opaque_command_size: u32,
    pub reserved: u32,
    pub backend_id_len: u32,
    pub backend_info_len: u32,
    pub backend_id: &'a [u8; 32],
    pub backend_info: &'a [u8; 64],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DeviceState {
    Unavailable,
    Ready,
    Lost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeResult {
    InvalidAbi,
    InvalidArgument,
    OutOfResources,
    InvalidState,
    Unsupported,
    Busy,
    DeviceLost,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ValidationError {
    AbiMismatch(u32),
    NativeResult(NativeResult),
    UnknownResult(u32),
    Reserved,
    InvalidExpectedIdentity,
    InvalidBackendIdLength(u32),
    InvalidBackendInfoLength(u32),
    WrongBackend,
    UnknownDeviceState(u32),
    UnknownExecutionSupport(u32),
    InvalidCommandLimit(u32),
    InconsistentQueueLimit,
    Unavailable,
    DeviceLost,
    MemoryUnsupported,
}

impl core::fmt::Display for ValidationError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "invalid or unavailable native GPU response: {self:?}")
    }
}
impl core::error::Error for ValidationError {}

/// Check echoed ABI and explicit result, even after a successful control call.
pub fn validate_response(abi_version: u32, result: u32) -> Result<(), ValidationError> {
    if abi_version != ABI_VERSION {
        return Err(ValidationError::AbiMismatch(abi_version));
    }
    let error = match result {
        0 => return Ok(()),
        1 => NativeResult::InvalidAbi,
        2 => NativeResult::InvalidArgument,
        3 => NativeResult::OutOfResources,
        4 => NativeResult::InvalidState,
        5 => NativeResult::Unsupported,
        6 => NativeResult::Busy,
        7 => NativeResult::DeviceLost,
        other => return Err(ValidationError::UnknownResult(other)),
    };
    Err(ValidationError::NativeResult(error))
}

/// Validated *native* state and limits, never SGFX rendering capabilities.
/// Fields are private so callers cannot manufacture successful admission.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Admission {
    state: DeviceState,
    execution_support: u32,
    command_limit: u32,
}

impl Admission {
    pub const fn state(self) -> DeviceState {
        self.state
    }

    /// Kernel-advertised native bits; no SGFX feature is inferred from them.
    pub const fn reported_execution_support(self) -> u32 {
        self.execution_support
    }

    /// A transport bound, not approval of any command dialect or rendering.
    pub const fn reported_command_limit(self) -> u32 {
        self.command_limit
    }

    pub fn require_ready(self) -> Result<(), ValidationError> {
        match self.state {
            DeviceState::Ready => Ok(()),
            DeviceState::Unavailable => Err(ValidationError::Unavailable),
            DeviceState::Lost => Err(ValidationError::DeviceLost),
        }
    }

    /// Admit allocation only when the device is ready and advertises memory.
    pub fn require_memory(self) -> Result<(), ValidationError> {
        self.require_ready()?;
        if self.execution_support & MEMORY == 0 {
            return Err(ValidationError::MemoryUnsupported);
        }
        Ok(())
    }
}

/// Validate identity byte-for-byte against the parent's kernel contract.
/// No AGX identity or opaque hardware-info schema is invented here. Known
/// unavailable/lost states remain observable; they never admit allocation.
pub fn validate_device_info(
    info: DeviceInfoView<'_>,
    expected_backend_id: &[u8],
) -> Result<Admission, ValidationError> {
    validate_response(info.abi_version, info.result)?;
    if info.reserved != 0 {
        return Err(ValidationError::Reserved);
    }
    if expected_backend_id.is_empty() || expected_backend_id.len() > info.backend_id.len() {
        return Err(ValidationError::InvalidExpectedIdentity);
    }
    if info.backend_id_len == 0 || info.backend_id_len as usize > info.backend_id.len() {
        return Err(ValidationError::InvalidBackendIdLength(info.backend_id_len));
    }
    if info.backend_info_len as usize > info.backend_info.len() {
        return Err(ValidationError::InvalidBackendInfoLength(
            info.backend_info_len,
        ));
    }
    if &info.backend_id[..info.backend_id_len as usize] != expected_backend_id {
        return Err(ValidationError::WrongBackend);
    }
    let state = match info.device_state {
        0 => DeviceState::Unavailable,
        1 => DeviceState::Ready,
        2 => DeviceState::Lost,
        value => return Err(ValidationError::UnknownDeviceState(value)),
    };
    let unknown = info.execution_support & !EXECUTION_SUPPORT_VALID;
    if unknown != 0 {
        return Err(ValidationError::UnknownExecutionSupport(unknown));
    }
    if info.max_opaque_command_size > MAX_COMMAND_BYTES {
        return Err(ValidationError::InvalidCommandLimit(
            info.max_opaque_command_size,
        ));
    }
    if (info.execution_support & QUEUE != 0) != (info.max_opaque_command_size != 0) {
        return Err(ValidationError::InconsistentQueueLimit);
    }
    Ok(Admission {
        state,
        execution_support: info.execution_support,
        command_limit: info.max_opaque_command_size,
    })
}
