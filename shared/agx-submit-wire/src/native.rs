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
pub const KNOWN_FEATURES: u64 = LINEAR_BGRA_TRANSFER | GPU_CLEAR_JOB;
pub const DESCRIPTOR_SIZE: usize = 16;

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
        assert!(parse_descriptor(&descriptor(4)).is_err());
        assert!(parse_descriptor(&[]).is_err());
    }
}
