// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Allocation-free G13 firmware submission encoders. These are firmware wire
//! records, not a userspace command validation boundary. Callers must validate
//! all GPU mappings and retain every referenced allocation until retirement.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(target_endian = "big")]
compile_error!("AGX firmware work records require a little-endian host");

pub mod buffer;
pub mod compute;
pub mod draw;
pub mod graphics;
pub mod microsequence;
pub mod native;
pub mod queue;
pub mod raw123;
pub mod raw135;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Firmware {
    V12_3,
    V13_5,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BufferTooSmall,
    InvalidAddress,
    InvalidValue,
    RingFull,
    CorruptRing,
}

/// Alignment-one little endian word, as used by Asahi U64/GpuPointer.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Le64(pub [u8; 8]);
impl Le64 {
    pub const fn new(value: u64) -> Self {
        Self(value.to_le_bytes())
    }
    pub const fn get(self) -> u64 {
        u64::from_le_bytes(self.0)
    }
}

#[repr(transparent)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Le32(pub [u8; 4]);
impl Le32 {
    pub const fn new(value: u32) -> Self {
        Self(value.to_le_bytes())
    }
    pub const fn get(self) -> u32 {
        u32::from_le_bytes(self.0)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct GpuRange {
    pub address: u64,
    pub length: usize,
}
impl GpuRange {
    pub fn validate(self, alignment: u64) -> Result<(), Error> {
        address(self.address, alignment)?;
        if self.length == 0
            || (self.address & ((1 << 40) - 1))
                .checked_add(self.length as u64)
                .is_none_or(|end| {
                    end > 1 << 40 || (self.address & ((1 << 39) - 1)) + self.length as u64 > 1 << 39
                })
        {
            return Err(Error::InvalidAddress);
        }
        Ok(())
    }
}

/// Checks both lower-half GPU addresses and the canonical/44-bit aliases of
/// upper-half firmware addresses. Rejects truncation instead of masking it.
pub fn address(value: u64, alignment: u64) -> Result<(), Error> {
    let upper = value >> 40;
    let kernel = value & (1 << 39) != 0;
    if value == 0
        || !alignment.is_power_of_two()
        || value & (alignment - 1) != 0
        || !(upper == 0 || kernel && (upper == 0xf || upper == 0xff_ffff))
    {
        return Err(Error::InvalidAddress);
    }
    Ok(())
}

pub(crate) struct Writer<'a> {
    bytes: &'a mut [u8],
}
impl<'a> Writer<'a> {
    pub(crate) fn zeroed(bytes: &'a mut [u8], size: usize) -> Result<Self, Error> {
        let bytes = bytes.get_mut(..size).ok_or(Error::BufferTooSmall)?;
        bytes.fill(0);
        Ok(Self { bytes })
    }
    pub(crate) fn u8(&mut self, offset: usize, value: u8) {
        self.bytes[offset] = value;
    }
    pub(crate) fn u16(&mut self, offset: usize, value: u16) {
        self.bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
    }
    pub(crate) fn u32(&mut self, offset: usize, value: u32) {
        self.bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }
    pub(crate) fn u64(&mut self, offset: usize, value: u64) {
        self.bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
    }
}

/// Firmware event stamps advance by 0x100, not by one. Ordering is valid only
/// while fewer than 2^23 events are outstanding for a slot (Asahi EventValue).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stamp(u32);
impl Stamp {
    pub const fn new(value: u32) -> Result<Self, Error> {
        if value & 0xff != 0 {
            Err(Error::InvalidValue)
        } else {
            Ok(Self(value))
        }
    }
    pub const fn value(self) -> u32 {
        self.0
    }
    pub const fn next(self) -> Self {
        Self(self.0.wrapping_add(0x100))
    }
    pub const fn reached_by(self, observed: u32) -> bool {
        (observed.wrapping_sub(self.0) as i32) >= 0
    }
}
