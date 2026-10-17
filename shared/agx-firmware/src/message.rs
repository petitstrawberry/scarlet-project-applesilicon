// SPDX-License-Identifier: GPL-2.0-only
use crate::Error;

pub const ENDPOINT_FIRMWARE: u8 = 0x20;
pub const ENDPOINT_DOORBELL: u8 = 0x21;
pub const INIT_DATA_MASK: u64 = (1 << 44) - 1;
pub const DOORBELL_KICK_FIRMWARE: u32 = 0x10;
pub const DOORBELL_DEVICE_CONTROL: u32 = 0x11;
pub const RX_NOTIFICATION: u64 = 0x42 << 48;

/// Supported G13 ABI compatibility tuples, not the raw OS firmware version.
/// m1n1 normalizes e.g. 12.3.1 -> 12.3 and 13.6.1 -> 13.5 before this boundary.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FirmwareCompat {
    V12_3,
    V13_5,
}

impl FirmwareCompat {
    pub fn parse_cells(cells: &[u32]) -> Result<Self, Error> {
        if cells.len() != 3 {
            return Err(Error::InvalidCompatLength);
        }
        match cells {
            [12, 3, 0] => Ok(Self::V12_3),
            [13, 5, 0] => Ok(Self::V13_5),
            _ => Err(Error::UnsupportedFirmware),
        }
    }

    /// Decode exactly three big-endian FDT cells without allocating.
    pub fn parse_fdt(bytes: &[u8]) -> Result<Self, Error> {
        if bytes.len() != 12 {
            return Err(Error::InvalidCompatLength);
        }
        let cell = |i| u32::from_be_bytes([bytes[i], bytes[i + 1], bytes[i + 2], bytes[i + 3]]);
        Self::parse_cells(&[cell(0), cell(4), cell(8)])
    }

    pub const fn device_control_initialize_opcode(self) -> u32 {
        match self {
            Self::V12_3 => 0x19,
            Self::V13_5 => 0x1a,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Pipe {
    Vertex = 0,
    Fragment = 1,
    Compute = 2,
}

/// A checked AGX application message, excluding the ASC transport envelope.
/// Encoding or sending this message does not acknowledge firmware startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Message {
    endpoint: u8,
    payload: u64,
}

impl Message {
    /// Accept an explicitly normalized 44-bit firmware pointer. No silent mask
    /// or truncation; caller must ensure InitData alignment, mapping and lifetime.
    pub const fn init_data(wire_address: u64) -> Result<Self, Error> {
        if wire_address == 0 || wire_address > INIT_DATA_MASK {
            return Err(Error::InvalidInitDataAddress);
        }
        Ok(Self {
            endpoint: ENDPOINT_FIRMWARE,
            payload: (0x81 << 48) | wire_address,
        })
    }

    /// Convert a canonical upper 39-bit-half kernel VA to the mailbox's 44-bit
    /// pointer form. Reject unrelated high bits instead of blindly masking them.
    pub const fn init_data_kernel(kernel_va: u64) -> Result<Self, Error> {
        if kernel_va >> 40 != 0xff_ffff || kernel_va & (1 << 39) == 0 {
            return Err(Error::InvalidInitDataAddress);
        }
        Self::init_data(kernel_va & INIT_DATA_MASK)
    }

    pub const fn doorbell(channel: u32) -> Result<Self, Error> {
        if channel > u16::MAX as u32 {
            return Err(Error::InvalidDoorbell);
        }
        Ok(Self {
            endpoint: ENDPOINT_DOORBELL,
            payload: (0x83 << 48) | channel as u64,
        })
    }

    pub const fn pipe(priority: u8, pipe: Pipe) -> Result<Self, Error> {
        if priority >= 4 {
            return Err(Error::InvalidPriority);
        }
        Self::doorbell(((priority as u32) << 2) | pipe as u32)
    }

    pub const fn firmware_control() -> Self {
        Self {
            endpoint: ENDPOINT_DOORBELL,
            payload: 0x84 << 48,
        }
    }

    pub const fn endpoint(self) -> u8 {
        self.endpoint
    }
    pub const fn payload(self) -> u64 {
        self.payload
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatibility_requires_exact_normalized_tuple_and_big_endian_cells() {
        assert_eq!(
            FirmwareCompat::parse_cells(&[13, 5, 0]),
            Ok(FirmwareCompat::V13_5)
        );
        assert_eq!(
            FirmwareCompat::parse_cells(&[12, 3, 0]),
            Ok(FirmwareCompat::V12_3)
        );
        assert_eq!(
            FirmwareCompat::parse_fdt(&[0, 0, 0, 13, 0, 0, 0, 5, 0, 0, 0, 0]),
            Ok(FirmwareCompat::V13_5)
        );
        assert_eq!(
            FirmwareCompat::parse_cells(&[13, 6, 1]),
            Err(Error::UnsupportedFirmware)
        );
        assert_eq!(
            FirmwareCompat::parse_cells(&[12, 3, 1]),
            Err(Error::UnsupportedFirmware)
        );
        assert_eq!(
            FirmwareCompat::parse_cells(&[13, 5]),
            Err(Error::InvalidCompatLength)
        );
        assert_eq!(
            FirmwareCompat::parse_fdt(&[0; 11]),
            Err(Error::InvalidCompatLength)
        );
        assert_eq!(
            FirmwareCompat::parse_fdt(&[0; 13]),
            Err(Error::InvalidCompatLength)
        );
        assert_eq!(
            FirmwareCompat::V13_5.device_control_initialize_opcode(),
            0x1a
        );
        assert_eq!(
            FirmwareCompat::V12_3.device_control_initialize_opcode(),
            0x19
        );
    }

    #[test]
    fn init_pointer_bounds_do_not_silently_truncate() {
        let m = Message::init_data(INIT_DATA_MASK).unwrap();
        assert_eq!(m.endpoint(), 0x20);
        assert_eq!(m.payload(), 0x0081_0fff_ffff_ffff);
        assert_eq!(Message::init_data(0), Err(Error::InvalidInitDataAddress));
        assert_eq!(
            Message::init_data(1 << 44),
            Err(Error::InvalidInitDataAddress)
        );
        assert_eq!(
            Message::init_data(u64::MAX),
            Err(Error::InvalidInitDataAddress)
        );
        let canonical = 0xffff_ffa0_0000_4000;
        assert_eq!(
            Message::init_data_kernel(canonical),
            Message::init_data(0xfa0_0000_4000)
        );
        for invalid in [0x4000, 0x0000_00a0_0000_4000, 0xffff_ff00_0000_4000] {
            assert_eq!(
                Message::init_data_kernel(invalid),
                Err(Error::InvalidInitDataAddress)
            );
        }
    }

    #[test]
    fn doorbells_and_pipe_ids_preserve_reserved_bits() {
        let m = Message::doorbell(0xffff).unwrap();
        assert_eq!(m.endpoint(), 0x21);
        assert_eq!(m.payload(), 0x0083_0000_0000_ffff);
        assert_eq!(Message::doorbell(0x1_0000), Err(Error::InvalidDoorbell));
        assert_eq!(Message::doorbell(u32::MAX), Err(Error::InvalidDoorbell));
        assert_eq!(
            Message::pipe(3, Pipe::Compute).unwrap().payload(),
            (0x83 << 48) | 14
        );
        assert_eq!(Message::pipe(4, Pipe::Vertex), Err(Error::InvalidPriority));
        assert_eq!(Message::firmware_control().payload(), 0x84 << 48);
        assert_eq!(Message::firmware_control().endpoint(), 0x21);
    }
}
