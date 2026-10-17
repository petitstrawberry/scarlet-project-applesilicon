// SPDX-License-Identifier: GPL-2.0-only
//! Resident-memory primitives for M1 G13 firmware 12.3 and 13.5.
//!
//! Reference: Asahi Linux 94fb23346d522edf53722357c426a3e58030beea,
//! drivers/gpu/drm/asahi/{mmu,gpu,driver}.rs; m1n1 e132477af421247dbdad654e527ff230c0abfb71,
//! proxyclient/m1n1/fw/agx/{handoff,__init__}.py.
//!
//! This crate does not boot firmware, allocate, own backing pages, edit page
//! tables, submit FWCtl requests, or perform platform cache/TLB maintenance.
//! Handoff success proves only the firmware magic handshake. See README.md for
//! ordering and the remaining InitData dependencies.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

#[cfg(not(target_endian = "little"))]
compile_error!("The resident AGX atomic wire layout requires a little-endian target");

mod handoff;
pub mod cache;
pub mod initdata;
mod message;
pub mod wire;

pub use handoff::{
    FLUSH_RECORD_COUNT, FlushRecord, FlushSlot, FlushSnapshot, Handoff, HandoffGuard,
    HandoffMemory, PPL_MAGIC, Wait, WaitLimit, WaitPhase,
};
pub use message::{
    DOORBELL_DEVICE_CONTROL, DOORBELL_KICK_FIRMWARE, ENDPOINT_DOORBELL, ENDPOINT_FIRMWARE,
    FirmwareCompat, INIT_DATA_MASK, Message, Pipe, RX_NOTIFICATION,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NullPointer,
    Alignment,
    RegionTooSmall,
    InvalidWaitLimit,
    Timeout(WaitPhase),
    AlreadyInitialized,
    NotInitialized,
    InvalidContext,
    InvalidFlushSlot,
    InvalidRange,
    FlushState { expected: u64, actual: u64 },
    UnsupportedFirmware,
    InvalidCompatLength,
    InvalidInitDataAddress,
    InvalidDoorbell,
    InvalidPriority,
    InvalidGpuAddress,
    AddressOverlap,
    InvalidCalibration,
    InvalidIoMapping,
}
