//! Syscall-free admission and transfer preflight used by the native transport.
//! These are scalar views, never alternate native wire records or GPU commands.
use crate::PixelRect;

pub const BACKEND_ID: &[u8] = b"scarlet-agx-g13g";
pub const DIALECT_TOKEN: u64 = 0x4147_5800_0000_0001;
/// AGX resource/linear-transfer dialect v1, without GPU rendering commands.
pub const TRANSFER_DIALECT_INFO: [u8; 16] = *b"AGX1\x01\0\0\0\x01\0\0\0\0\0\0\0";
pub const MAX_IMAGE_TRANSFER_BYTES: u32 = 64 * 1024 * 1024;
pub const MAX_BUFFER_TRANSFER_BYTES: u32 = 64 * 1024 * 1024;
pub const BGRA8_FORMAT: u32 = 1;
pub const LINEAR_MODIFIER: u64 = 0;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PolicyError {
    InvalidSize,
    InvalidMetadata(&'static str),
}

pub fn dialect_features(bytes: &[u8]) -> Result<u64, PolicyError> {
    if bytes.len() != 16 || &bytes[..4] != b"AGX1" || bytes[4..8] != 1u32.to_le_bytes() {
        return Err(PolicyError::InvalidMetadata(
            "AGX dialect descriptor version",
        ));
    }
    let features = u64::from_le_bytes(
        bytes[8..16]
            .try_into()
            .map_err(|_| PolicyError::InvalidSize)?,
    );
    if features & 1 == 0 || features & !3 != 0 {
        return Err(PolicyError::InvalidMetadata(
            "AGX dialect descriptor features",
        ));
    }
    Ok(features)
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

#[cfg(test)]
mod tests {
    use super::*;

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
        bad[8] = 5;
        assert!(dialect_features(&bad).is_err());
        bad[8] = 3;
        assert_eq!(dialect_features(&bad).unwrap(), 3);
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
