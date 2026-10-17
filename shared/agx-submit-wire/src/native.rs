// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Scarlet AGX native dialect negotiation. None of these constants are Apple
//! firmware opcodes. Feature bits describe actually connected kernel paths.
use crate::Error;

pub const KERNEL_ID: &[u8; 16] = b"scarlet-agx-g13g";
pub const DIALECT_INDEX: u32 = 0;
pub const DIALECT_TOKEN: u64 = 0x4147_5800_0000_0001;
pub const MAGIC: [u8; 4] = *b"AGX1";
pub const VERSION: u32 = 1;
pub const LINEAR_BGRA_TRANSFER: u64 = 1 << 0;
pub const GPU_CLEAR_JOB: u64 = 1 << 1;
pub const GPU_DRAW_JOB: u64 = 1 << 2;
pub const KNOWN_FEATURES: u64 = LINEAR_BGRA_TRANSFER | GPU_CLEAR_JOB | GPU_DRAW_JOB;

#[path = "native_draw.rs"]
mod draw;
pub use draw::*;
pub const DESCRIPTOR_SIZE: usize = 16;

/// One bounded userspace command. This is not an Apple firmware record.
pub const CLEAR_PACKET_SIZE: usize = 64;
pub const CLEAR_PACKET_VERSION: u16 = 1;
pub const CLEAR_OPCODE: u16 = 1;
pub const MAX_CLEAR_DIMENSION: u32 = 16384;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClearRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// Capability identity, bounded image rectangle and finite RGBA components.
/// No GPU VA, firmware pointer, shader or indirect payload is accepted.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ClearCommand {
    pub image_token: u64,
    pub rect: ClearRect,
    pub rgba: [f32; 4],
}
impl ClearCommand {
    pub fn validate(self) -> Result<(), Error> {
        // This initial command supports only a complete image. Partial clears
        // require a distinct implemented contract rather than clipping here.
        if self.image_token == 0
            || self.rect.x != 0
            || self.rect.y != 0
            || self.rect.width == 0
            || self.rect.height == 0
            || self.rect.width > MAX_CLEAR_DIMENSION
            || self.rect.height > MAX_CLEAR_DIMENSION
            || self.rgba.iter().any(|value| !value.is_finite())
        {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }

    /// Called after resolving the token in this queue's attached-image table.
    /// The kernel must also validate BGRA8/TRANSFER_DST, backing and GPU access.
    pub fn validate_extent(self, width: u32, height: u32) -> Result<(), Error> {
        self.validate()?;
        if self.rect.width != width || self.rect.height != height {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }
}

/// Exact layout: magic[0..4], version:u16@4, opcode:u16@6, size:u32@8,
/// flags:u32@12, image token:u64@16, xywh:u32x4@24, RGBA:f32x4@40,
/// reserved:u64@56. Every integer and float bit pattern is little endian.
/// All validation precedes the first write; encoding allocates no memory.
pub fn encode_clear(output: &mut [u8], command: ClearCommand) -> Result<(), Error> {
    if output.len() < CLEAR_PACKET_SIZE {
        return Err(Error::BufferTooSmall);
    }
    if output.len() != CLEAR_PACKET_SIZE {
        return Err(Error::InvalidValue);
    }
    command.validate()?;
    output[..4].copy_from_slice(&MAGIC);
    output[4..6].copy_from_slice(&CLEAR_PACKET_VERSION.to_le_bytes());
    output[6..8].copy_from_slice(&CLEAR_OPCODE.to_le_bytes());
    output[8..12].copy_from_slice(&(CLEAR_PACKET_SIZE as u32).to_le_bytes());
    output[12..16].fill(0);
    output[16..24].copy_from_slice(&command.image_token.to_le_bytes());
    for (index, value) in [
        command.rect.x,
        command.rect.y,
        command.rect.width,
        command.rect.height,
    ]
    .into_iter()
    .enumerate()
    {
        output[24 + index * 4..28 + index * 4].copy_from_slice(&value.to_le_bytes());
    }
    for (index, value) in command.rgba.into_iter().enumerate() {
        output[40 + index * 4..44 + index * 4].copy_from_slice(&value.to_bits().to_le_bytes());
    }
    output[56..64].fill(0);
    Ok(())
}

pub fn decode_clear(bytes: &[u8]) -> Result<ClearCommand, Error> {
    if bytes.len() != CLEAR_PACKET_SIZE
        || bytes[..4] != MAGIC
        || bytes[4..6] != CLEAR_PACKET_VERSION.to_le_bytes()
        || bytes[6..8] != CLEAR_OPCODE.to_le_bytes()
        || bytes[8..12] != (CLEAR_PACKET_SIZE as u32).to_le_bytes()
        || bytes[12..16] != [0; 4]
        || bytes[56..64] != [0; 8]
    {
        return Err(Error::InvalidValue);
    }
    let word = |offset| u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap());
    let command = ClearCommand {
        image_token: u64::from_le_bytes(bytes[16..24].try_into().unwrap()),
        rect: ClearRect {
            x: word(24),
            y: word(28),
            width: word(32),
            height: word(36),
        },
        rgba: core::array::from_fn(|index| f32::from_bits(word(40 + index * 4))),
    };
    command.validate()?;
    Ok(command)
}

pub const fn descriptor(features: u64) -> [u8; DESCRIPTOR_SIZE] {
    let v = VERSION.to_le_bytes();
    let f = features.to_le_bytes();
    [
        MAGIC[0], MAGIC[1], MAGIC[2], MAGIC[3], v[0], v[1], v[2], v[3], f[0], f[1], f[2], f[3],
        f[4], f[5], f[6], f[7],
    ]
}
pub fn parse_descriptor(bytes: &[u8]) -> Result<u64, Error> {
    if bytes.len() != DESCRIPTOR_SIZE || bytes[..4] != MAGIC || bytes[4..8] != VERSION.to_le_bytes()
    {
        return Err(Error::InvalidValue);
    }
    let features = u64::from_le_bytes(bytes[8..16].try_into().unwrap());
    if features & !KNOWN_FEATURES != 0 {
        return Err(Error::InvalidValue);
    }
    Ok(features)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn descriptor_fixture() {
        assert_eq!(
            descriptor(LINEAR_BGRA_TRANSFER),
            *b"AGX1\x01\0\0\0\x01\0\0\0\0\0\0\0"
        );
        assert_eq!(parse_descriptor(&descriptor(3)), Ok(3));
        assert_eq!(parse_descriptor(&descriptor(7)), Ok(7));
        assert!(parse_descriptor(&descriptor(8)).is_err());
        assert!(parse_descriptor(&[]).is_err());
    }

    fn clear() -> ClearCommand {
        ClearCommand {
            image_token: 0x0807_0605_0403_0201,
            rect: ClearRect {
                x: 0,
                y: 0,
                width: 73,
                height: 67,
            },
            rgba: [1.0, 0.25, 0.0, -0.0],
        }
    }
    #[test]
    fn clear_literal_fixture_preserves_float_bits_and_has_no_addresses() {
        let expected: [u8; 64] = [
            65, 71, 88, 49, 1, 0, 1, 0, 64, 0, 0, 0, 0, 0, 0, 0, 1, 2, 3, 4, 5, 6, 7, 8, 0, 0, 0,
            0, 0, 0, 0, 0, 73, 0, 0, 0, 67, 0, 0, 0, 0, 0, 128, 63, 0, 0, 128, 62, 0, 0, 0, 0, 0,
            0, 0, 128, 0, 0, 0, 0, 0, 0, 0, 0,
        ];
        let mut bytes = [0xa5; CLEAR_PACKET_SIZE];
        encode_clear(&mut bytes, clear()).unwrap();
        assert_eq!(bytes, expected);
        let parsed = decode_clear(&expected).unwrap();
        assert_eq!(parsed, clear());
        assert_eq!(parsed.rgba[3].to_bits(), (-0.0f32).to_bits());
    }
    #[test]
    fn clear_rejects_every_unknown_header_and_reserved_byte() {
        let mut valid = [0; CLEAR_PACKET_SIZE];
        encode_clear(&mut valid, clear()).unwrap();
        for index in (0..16).chain(56..64) {
            let mut bytes = valid;
            bytes[index] ^= 1;
            assert!(decode_clear(&bytes).is_err(), "byte {index}");
        }
        assert!(decode_clear(&valid[..63]).is_err());
        assert!(decode_clear(&[0; 65]).is_err());
    }
    #[test]
    fn clear_validates_before_mutation_and_checks_resolved_extent() {
        let mut invalid = clear();
        invalid.image_token = 0;
        let mut output = [0xa5; CLEAR_PACKET_SIZE];
        assert!(encode_clear(&mut output, invalid).is_err());
        assert_eq!(output, [0xa5; CLEAR_PACKET_SIZE]);
        invalid = clear();
        invalid.rect.x = 1;
        assert!(invalid.validate().is_err());
        invalid = clear();
        invalid.rect.height = MAX_CLEAR_DIMENSION + 1;
        assert!(invalid.validate().is_err());
        assert!(clear().validate_extent(72, 67).is_err());
        assert!(clear().validate_extent(73, 67).is_ok());
    }
    #[test]
    fn clear_rejects_nonfinite_colors_but_preserves_finite_hdr_components() {
        for value in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
            let mut invalid = clear();
            invalid.rgba[2] = value;
            assert!(invalid.validate().is_err());
        }
        let mut command = clear();
        command.rgba = [-2.0, 4.0, 0.003, -0.0];
        let mut bytes = [0; CLEAR_PACKET_SIZE];
        encode_clear(&mut bytes, command).unwrap();
        assert_eq!(
            decode_clear(&bytes).unwrap().rgba.map(f32::to_bits),
            command.rgba.map(f32::to_bits)
        );
    }
}
