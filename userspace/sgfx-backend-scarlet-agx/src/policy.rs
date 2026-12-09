//! Syscall-free admission and transfer preflight used by the native transport.
//! These are scalar views, never alternate native wire records or GPU commands.
use crate::PixelRect;
use agx_submit_wire::native as wire;

pub const BACKEND_ID: &[u8] = wire::KERNEL_ID;
pub use wire::DIALECT_TOKEN;
/// AGX resource/linear-transfer dialect v1, without GPU rendering commands.
pub const TRANSFER_DIALECT_INFO: [u8; 16] = wire::descriptor(wire::LINEAR_BGRA_TRANSFER);
pub const MAX_IMAGE_TRANSFER_BYTES: u32 = 64 * 1024 * 1024;
pub const MAX_BUFFER_TRANSFER_BYTES: u32 = 64 * 1024 * 1024;
pub const BGRA8_FORMAT: u32 = 1;
pub const LINEAR_MODIFIER: u64 = 0;
/// Same real backing serves transfer, render target and native display import.
/// Usage authorizes operations; it does not advertise an execution capability.
pub const BGRA_IMAGE_USAGE: u32 = (1 << 0) | (1 << 1) | (1 << 3) | (1 << 5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyError {
    InvalidSize,
    InvalidMetadata(&'static str),
}

/// Scalar fields of an async admission response, not an alternate wire record.
#[derive(Clone, Copy, Debug)]
pub struct AsyncReplyView {
    pub result: u32,
    pub flags: u32,
    pub reserved: u32,
    pub reserved2: u32,
    pub command_ptr: u64,
    pub command_size: u32,
    pub completion_handle: u32,
    pub accepted: u32,
}

/// Acceptance, not a handle sentinel or result code, transfers the completion.
pub fn validate_async_reply(
    reply: AsyncReplyView,
    source: u64,
    size: u32,
) -> Result<bool, PolicyError> {
    if reply.flags != 0
        || reply.reserved != 0
        || reply.reserved2 != 0
        || reply.command_ptr != source
        || reply.command_size != size
    {
        return Err(PolicyError::InvalidMetadata("AGX async submission echo"));
    }
    match reply.accepted {
        0 if reply.completion_handle == 0 && reply.result != 0 => Ok(false),
        1 => Ok(true),
        _ => Err(PolicyError::InvalidMetadata(
            "AGX async submission acceptance",
        )),
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CompletionObservation {
    Pending,
    Complete,
    Failed(u32),
}

pub fn validate_completion(
    state: u32,
    failure: u32,
    reserved: u32,
    reserved2: u32,
) -> Result<CompletionObservation, PolicyError> {
    if reserved != 0 || reserved2 != 0 {
        return Err(PolicyError::InvalidMetadata(
            "AGX completion reserved fields",
        ));
    }
    match (state, failure) {
        (0, 0) => Ok(CompletionObservation::Pending),
        (1, 0) => Ok(CompletionObservation::Complete),
        (2, 1..=3) => Ok(CompletionObservation::Failed(failure)),
        _ => Err(PolicyError::InvalidMetadata("AGX completion state/failure")),
    }
}

pub fn dialect_features(bytes: &[u8]) -> Result<u64, PolicyError> {
    let features = wire::parse_descriptor(bytes)
        .map_err(|_| PolicyError::InvalidMetadata("AGX dialect descriptor"))?;
    if features & wire::LINEAR_BGRA_TRANSFER == 0 {
        return Err(PolicyError::InvalidMetadata(
            "AGX dialect descriptor features",
        ));
    }
    Ok(features)
}

/// Admit clear only with the negotiated feature and exact native queue bound.
/// A Draw-capable queue also accepts the smaller clear packet. No SGFX cap is set.
pub fn admit_gpu_clear(
    features: u64,
    support: u32,
    command_limit: u32,
) -> Result<bool, PolicyError> {
    if features & wire::GPU_CLEAR_JOB == 0 {
        return Ok(false);
    }
    let required = if features & wire::GPU_DRAW_JOB != 0 {
        wire::DRAW_PACKET_SIZE
    } else {
        wire::CLEAR_PACKET_SIZE
    };
    if support & crate::validation::QUEUE == 0 || command_limit != required as u32 {
        return Err(PolicyError::InvalidMetadata(
            "AGX clear feature without matching native queue",
        ));
    }
    Ok(true)
}

/// A larger transport limit alone never enables programmable Draw.
pub fn admit_gpu_draw(
    features: u64,
    support: u32,
    command_limit: u32,
) -> Result<bool, PolicyError> {
    if features & wire::GPU_DRAW_JOB == 0 {
        return Ok(false);
    }
    if support & crate::validation::QUEUE == 0 || command_limit != wire::DRAW_PACKET_SIZE as u32 {
        return Err(PolicyError::InvalidMetadata(
            "AGX Draw feature without matching native queue",
        ));
    }
    Ok(true)
}

/// Relevant immutable scalar fields of the native image and first plane.
/// Generic ABI/result/array bounds validation precedes this layout policy.
#[derive(Clone, Copy, Debug)]
pub struct LinearBgraView {
    pub width: u32,
    pub height: u32,
    pub format: u32,
    pub modifier: u64,
    pub alignment: u64,
    pub plane_count: u32,
    pub offset: u64,
    pub size: u64,
    pub row_pitch: u32,
    pub array_pitch: u32,
    pub block_width: u16,
    pub block_height: u16,
    pub bytes_per_block: u16,
}

pub fn validate_linear_bgra(view: LinearBgraView) -> Result<(), PolicyError> {
    let pitch = u64::from(view.width)
        .checked_mul(4)
        .and_then(|value| value.checked_add(63))
        .map(|value| value & !63)
        .ok_or(PolicyError::InvalidSize)?;
    let size = pitch
        .checked_mul(u64::from(view.height))
        .ok_or(PolicyError::InvalidSize)?;
    if view.width == 0
        || view.height == 0
        || view.format != BGRA8_FORMAT
        || view.modifier != LINEAR_MODIFIER
        || view.alignment != 16384
        || view.plane_count != 1
        || view.offset != 0
        || u64::from(view.row_pitch) != pitch
        || u64::from(view.array_pitch) < size
        || view.size < u64::from(view.array_pitch)
        || view.block_width != 1
        || view.block_height != 1
        || view.bytes_per_block != 4
    {
        return Err(PolicyError::InvalidMetadata("AGX linear BGRA layout"));
    }
    Ok(())
}

pub fn validate_image_rect(width: u32, height: u32, rect: PixelRect) -> Result<(), PolicyError> {
    if rect
        .x()
        .checked_add(rect.width())
        .is_none_or(|end| end > width)
        || rect
            .y()
            .checked_add(rect.height())
            .is_none_or(|end| end > height)
    {
        return Err(PolicyError::InvalidSize);
    }
    Ok(())
}

/// Readback preserves image x/y in the destination; upload starts at source zero.
/// Both use exact final-row spans, without requiring trailing stride padding.
pub fn transfer_span(
    rect: PixelRect,
    stride: u32,
    at_coordinates: bool,
) -> Result<usize, PolicyError> {
    let row_bytes = rect
        .width()
        .checked_mul(4)
        .ok_or(PolicyError::InvalidSize)?;
    if u64::from(row_bytes) * u64::from(rect.height()) > u64::from(MAX_IMAGE_TRANSFER_BYTES) {
        return Err(PolicyError::InvalidSize);
    }
    let (x, y) = if at_coordinates {
        (rect.x(), rect.y())
    } else {
        (0, 0)
    };
    let end = x
        .checked_mul(4)
        .and_then(|value| value.checked_add(row_bytes))
        .ok_or(PolicyError::InvalidSize)?;
    if stride < end {
        return Err(PolicyError::InvalidSize);
    }
    u64::from(y)
        .checked_add(u64::from(rect.height()) - 1)
        .and_then(|rows| rows.checked_mul(u64::from(stride)))
        .and_then(|offset| offset.checked_add(u64::from(end)))
        .and_then(|value| usize::try_from(value).ok())
        .filter(|value| *value <= isize::MAX as usize)
        .ok_or(PolicyError::InvalidSize)
}

/// Bound writes to the logical resource rather than page-rounded allocation.
pub fn validate_buffer_write(
    logical_size: u64,
    offset: u64,
    length: usize,
) -> Result<(), PolicyError> {
    if length == 0
        || length > MAX_BUFFER_TRANSFER_BYTES as usize
        || offset
            .checked_add(length as u64)
            .is_none_or(|end| end > logical_size)
    {
        return Err(PolicyError::InvalidSize);
    }
    Ok(())
}

/// Validate an immutable borrowed view against logical bytes, not padding.
/// Shader entry alignment and instruction/ABI metadata are separate contracts;
/// this check never makes byte storage an executable pipeline.
pub fn validate_code_range(logical_size: u64, offset: u64, length: u64) -> Result<(), PolicyError> {
    if length == 0
        || offset
            .checked_add(length)
            .is_none_or(|end| end > logical_size)
    {
        return Err(PolicyError::InvalidSize);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn native_bgra_usage_keeps_transfer_and_requests_real_render_present_authority() {
        assert_eq!(BGRA_IMAGE_USAGE, 0x2b);
    }

    #[test]
    fn cached_code_ranges_cannot_address_allocation_padding_or_wrap() {
        assert_eq!(validate_code_range(257, 128, 129), Ok(()));
        assert_eq!(validate_code_range(257, 0, 257), Ok(()));
        assert!(validate_code_range(257, 256, 2).is_err());
        assert!(validate_code_range(257, 257, 1).is_err());
        assert!(validate_code_range(257, 257, 0).is_err());
        assert!(validate_code_range(u64::MAX, u64::MAX - 1, 2).is_err());
        assert!(validate_code_range(0, 0, 1).is_err());
    }

    #[test]
    fn async_acceptance_owns_handle_zero_even_on_admission_failure() {
        let mut reply = AsyncReplyView {
            result: 0,
            flags: 0,
            reserved: 0,
            reserved2: 0,
            command_ptr: 0x1000,
            command_size: 64,
            completion_handle: 0,
            accepted: 1,
        };
        assert_eq!(validate_async_reply(reply, 0x1000, 64), Ok(true));
        reply.result = 6;
        assert_eq!(validate_async_reply(reply, 0x1000, 64), Ok(true));
        reply.accepted = 0;
        assert_eq!(validate_async_reply(reply, 0x1000, 64), Ok(false));
        reply.result = 0;
        assert!(validate_async_reply(reply, 0x1000, 64).is_err());
        reply.result = 6;
        reply.completion_handle = 7;
        assert!(validate_async_reply(reply, 0x1000, 64).is_err());
        reply.accepted = 2;
        assert!(validate_async_reply(reply, 0x1000, 64).is_err());
        reply.accepted = 1;
        reply.command_ptr += 1;
        assert!(validate_async_reply(reply, 0x1000, 64).is_err());
    }

    #[test]
    fn only_terminal_success_with_no_failure_certifies_retirement() {
        assert_eq!(
            validate_completion(0, 0, 0, 0),
            Ok(CompletionObservation::Pending)
        );
        assert_eq!(
            validate_completion(1, 0, 0, 0),
            Ok(CompletionObservation::Complete)
        );
        for failure in 1..=3 {
            assert_eq!(
                validate_completion(2, failure, 0, 0),
                Ok(CompletionObservation::Failed(failure))
            );
            assert!(validate_completion(0, failure, 0, 0).is_err());
            assert!(validate_completion(1, failure, 0, 0).is_err());
        }
        assert!(validate_completion(2, 0, 0, 0).is_err());
        assert!(validate_completion(2, 4, 0, 0).is_err());
        assert!(validate_completion(1, 0, 1, 0).is_err());
        assert!(validate_completion(9, 0, 0, 0).is_err());
    }

    #[test]
    fn clear_requires_actual_queue_admission_and_exact_bounded_packet_limit() {
        assert_eq!(admit_gpu_clear(1, 0, 0), Ok(false));
        assert!(admit_gpu_clear(3, 0, 0).is_err());
        assert!(admit_gpu_clear(3, crate::validation::QUEUE, 63).is_err());
        assert!(admit_gpu_clear(3, crate::validation::QUEUE, 65).is_err());
        assert_eq!(admit_gpu_clear(3, crate::validation::QUEUE, 64), Ok(true));
    }

    #[test]
    fn draw_requires_real_feature_and_exact_512_queue_without_breaking_clear() {
        let queue = crate::validation::QUEUE;
        assert_eq!(
            admit_gpu_draw(3, queue, wire::DRAW_PACKET_SIZE as u32),
            Ok(false)
        );
        let features = wire::LINEAR_BGRA_TRANSFER | wire::GPU_CLEAR_JOB | wire::GPU_DRAW_JOB;
        assert!(admit_gpu_draw(features, 0, wire::DRAW_PACKET_SIZE as u32).is_err());
        for limit in [0, 64, 511, 513] {
            assert!(admit_gpu_draw(features, queue, limit).is_err());
            assert!(admit_gpu_clear(features, queue, limit).is_err());
        }
        assert_eq!(
            admit_gpu_draw(features, queue, wire::DRAW_PACKET_SIZE as u32),
            Ok(true)
        );
        assert_eq!(
            admit_gpu_clear(features, queue, wire::DRAW_PACKET_SIZE as u32),
            Ok(true)
        );
        assert!(admit_gpu_clear(3, queue, wire::DRAW_PACKET_SIZE as u32).is_err());
    }

    #[test]
    fn dialect_descriptor_is_exact_and_rejects_unknown_version_or_features() {
        assert_eq!(dialect_features(&TRANSFER_DIALECT_INFO).unwrap(), 1);
        for len in 0..TRANSFER_DIALECT_INFO.len() {
            assert!(dialect_features(&TRANSFER_DIALECT_INFO[..len]).is_err());
        }
        let mut bad = TRANSFER_DIALECT_INFO;
        bad[4] = 2;
        assert!(dialect_features(&bad).is_err());
        bad = TRANSFER_DIALECT_INFO;
        bad[8] = 0;
        assert!(dialect_features(&bad).is_err());
        bad[8] = 9;
        assert!(dialect_features(&bad).is_err());
        bad[8] = 3;
        assert_eq!(dialect_features(&bad).unwrap(), 3);
        bad[8] = 7;
        assert_eq!(dialect_features(&bad).unwrap(), 7);
    }

    #[test]
    fn native_readback_preserves_coordinates_without_trailing_row_padding() {
        let rect = PixelRect::new(2, 3, 5, 2).unwrap();
        assert_eq!(transfer_span(rect, 32, false).unwrap(), 52);
        assert_eq!(transfer_span(rect, 32, true).unwrap(), 156);
        assert!(transfer_span(rect, 27, true).is_err());
        assert_eq!(transfer_span(rect, 20, false).unwrap(), 40);
        let single = PixelRect::new(0, 0, 1, 1).unwrap();
        assert_eq!(transfer_span(single, u32::MAX, true).unwrap(), 4);
    }

    #[test]
    fn native_transfer_size_limit_and_coordinate_overflow_are_preflighted() {
        let exact = PixelRect::new(0, 0, 4096, 4096).unwrap();
        assert_eq!(
            transfer_span(exact, 16384, false).unwrap(),
            64 * 1024 * 1024
        );
        assert!(transfer_span(PixelRect::new(0, 0, 4096, 4097).unwrap(), 16384, false).is_err());
        assert!(
            transfer_span(
                PixelRect::new(u32::MAX - 1, 0, 1, 1).unwrap(),
                u32::MAX,
                true
            )
            .is_err()
        );
        assert!(
            transfer_span(PixelRect::new(0, 0, u32::MAX, 1).unwrap(), u32::MAX, false).is_err()
        );
    }

    #[test]
    fn imported_linear_layout_cannot_silently_become_tiled_or_multiplane() {
        let mut layout = LinearBgraView {
            width: 17,
            height: 3,
            format: BGRA8_FORMAT,
            modifier: LINEAR_MODIFIER,
            alignment: 16384,
            plane_count: 1,
            offset: 0,
            size: 384,
            row_pitch: 128,
            array_pitch: 384,
            block_width: 1,
            block_height: 1,
            bytes_per_block: 4,
        };
        assert!(validate_linear_bgra(layout).is_ok());
        layout.modifier = 1;
        assert!(validate_linear_bgra(layout).is_err());
        layout.modifier = 0;
        layout.plane_count = 2;
        assert!(validate_linear_bgra(layout).is_err());
        layout.plane_count = 1;
        layout.row_pitch = 68;
        assert!(validate_linear_bgra(layout).is_err());
    }

    #[test]
    fn buffer_upload_is_bounded_by_logical_size_not_backing_padding() {
        assert_eq!(validate_buffer_write(17, 16, 1), Ok(()));
        assert!(validate_buffer_write(17, 17, 1).is_err());
        assert!(validate_buffer_write(17, 0, 18).is_err());
        assert!(validate_buffer_write(u64::MAX, u64::MAX, 1).is_err());
        assert!(validate_buffer_write(17, 17, 0).is_err());
        assert_eq!(
            validate_buffer_write(u64::MAX, 0, MAX_BUFFER_TRANSFER_BYTES as usize),
            Ok(())
        );
        assert!(
            validate_buffer_write(u64::MAX, 0, MAX_BUFFER_TRANSFER_BYTES as usize + 1).is_err()
        );
    }
}
