// SPDX-License-Identifier: GPL-2.0-only
//! G13 wire records from pinned Asahi fw/{initdata,channels}.rs. Large opaque
//! arrays describe resident layouts; never construct these on the kernel stack.
use core::sync::atomic::{AtomicU32, AtomicU64};

/// Asahi's packed U64/GpuPointer representation: eight bytes, alignment one.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(transparent)]
pub struct Le64(pub [u8; 8]);
impl Le64 {
    pub const fn new(value: u64) -> Self {
        Self(value.to_le_bytes())
    }
    pub const fn get(self) -> u64 {
        u64::from_le_bytes(self.0)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct ChannelInfo {
    pub state: Le64,
    pub ring: Le64,
}

#[repr(C)]
pub struct PipeChannels {
    pub vertex: ChannelInfo,
    pub fragment: ChannelInfo,
    pub compute: ChannelInfo,
}

#[repr(C)]
pub struct ChannelState {
    pub read_ptr: AtomicU32,
    pub pad_04: [u8; 0x1c],
    pub write_ptr: AtomicU32,
    pub pad_24: [u8; 0xc],
}

#[repr(C)]
pub struct FwCtlChannelState {
    pub read_ptr: AtomicU32,
    pub pad_04: [u8; 0xc],
    pub write_ptr: AtomicU32,
    pub pad_14: [u8; 0xc],
}

#[repr(C)]
pub struct FwLogChannelState {
    pub channels: [ChannelState; 6],
}

#[repr(C)]
pub struct FwStatus {
    pub fwctl: ChannelInfo,
    pub halt_count: AtomicU64,
    pub pad_18: [u8; 8],
    pub halted: AtomicU32,
    pub pad_24: [u8; 0xc],
    pub resume: AtomicU32,
    pub pad_34: [u8; 0xc],
    pub unknown_40: u32,
    pub pad_44: [u8; 0xc],
    pub unknown_counter: u32,
    pub pad_54: [u8; 0xc],
    pub unknown_60: u32,
    pub pad_64: [u8; 0xc],
    pub unknown_70: u32,
    pub pad_74: [u8; 0xc],
}

#[repr(C, packed)]
pub struct UatLevelInfo {
    pub unknown_3: u8,
    pub unknown_1: u8,
    pub unknown_2: u8,
    pub index_shift: u8,
    pub num_entries: u16,
    pub table_size: u16,
    pub unknown_8: Le64,
    pub physical_mask: Le64,
    pub index_mask: Le64,
}

/// Shared suffix. 12.3 starts here; 13.5 prepends eight version bytes.
#[repr(C)]
pub struct InitData123 {
    pub region_a: Le64,
    pub unknown_8: u32,
    pub unknown_c: u32,
    pub runtime: Le64,
    pub globals: Le64,
    pub fw_status: Le64,
    pub page_size: u16,
    pub page_bits: u8,
    pub num_levels: u8,
    pub levels: [UatLevelInfo; 3],
    pub pad_8c: [u8; 0x14],
    pub host_mapped_fw_allocations: u32,
    pub unknown_ac: u32,
    pub unknown_b0: u32,
    pub unknown_b4: u32,
    pub unknown_b8: u32,
}

#[repr(C)]
pub struct InitData135 {
    pub version_info: [u16; 4],
    pub common: InitData123,
}

#[repr(C)]
pub struct RuntimeScratch {
    pub opaque_280: [u8; 0x6800],
    /// Counters and padding, intentionally opaque; offsets remain exact.
    pub opaque_6a80: [u32; 0x2e],
    pub unknown_6b38: u32,
    pub pad_6b3c: [u8; 0x84],
}

/// Identical G13 layout for 12.3 and 13.5. Buffer-manager pointers deliberately
/// have alignment one: their offsets are 0x214 and 0x21c, not 0x218/0x220.
#[repr(C)]
pub struct RuntimePointers {
    pub pipes: [PipeChannels; 4],
    pub device_control: ChannelInfo,
    pub event: ChannelInfo,
    pub fw_log: ChannelInfo,
    pub ktrace: ChannelInfo,
    pub stats: ChannelInfo,
    pub pad_110: [u8; 0x50],
    pub unknown_160: Le64,
    pub unknown_168: Le64,
    pub stats_vertex: Le64,
    pub stats_fragment: Le64,
    pub stats_compute: Le64,
    pub hw_a: Le64,
    pub fault_info: Le64,
    pub timestamp_scratch: Le64,
    pub hw_b: Le64,
    pub hw_b_again: Le64,
    pub fwlog_payload: Le64,
    pub scratch_1b8: Le64,
    pub scratch_1c0: Le64,
    pub scratch_1c8: Le64,
    pub unknown_1d0: u32,
    pub unknown_1d4: u32,
    pub unknown_1d8: [u8; 0x3c],
    pub buffer_mgr_gpu: Le64,
    pub buffer_mgr_fw: Le64,
    pub pad_224: [u8; 0x5c],
    pub scratch: RuntimeScratch,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[repr(C)]
pub struct IoMapping {
    pub physical: Le64,
    pub virtual_address: Le64,
    pub total_size: u32,
    pub element_size: u32,
    pub readwrite: Le64,
}

#[repr(C)]
pub struct DeviceControlMessage {
    pub opcode: u32,
    pub data: [u8; 0x2c],
}

#[repr(C)]
pub struct RunWorkQueueMessage {
    pub pipe: u32,
    pub work_queue: Le64,
    pub write_ptr: u32,
    pub event_slot: u32,
    pub is_new: u8,
    pub pad: [u8; 0x1b],
}

#[repr(C)]
pub struct FwCtlMessage {
    pub address: Le64,
    pub unknown_8: u32,
    pub slot: u32,
    pub page_count: u16,
    pub unknown_12: u16,
}

#[repr(C)]
pub struct FwLogMessage {
    pub message_type: u32,
    pub pad_4: u32,
    pub message_index: Le64,
    pub pad_10: [u8; 0x28],
}

#[repr(C)]
pub struct FwLogPayload {
    pub message_type: u32,
    pub sequence: u32,
    pub timestamp: Le64,
    pub message: [u8; 0xc8],
}

#[repr(C)]
pub struct KTraceMessage {
    pub message_type: u32,
    pub timestamp: Le64,
    pub args: [Le64; 4],
    pub code: u8,
    pub channel: u8,
    pub pad: u8,
    pub thread: u8,
    pub unknown_flag: Le64,
}

// Opaque firmware-mutated statistics/events, sized from Linux's raw records.
#[repr(C)]
pub struct EventMessage {
    pub kind: u32,
    pub data: [u8; 0x34],
}
#[repr(C)]
pub struct StatsMessage135 {
    pub kind: u32,
    pub data: [u8; 0x3c],
}
#[repr(C)]
pub struct StatsMessage123 {
    pub kind: u32,
    pub data: [u8; 0x2c],
}

const _: () = {
    use core::mem::{offset_of, size_of};
    assert!(size_of::<Le64>() == 8);
    assert!(core::mem::align_of::<Le64>() == 1);
    assert!(size_of::<ChannelInfo>() == 0x10);
    assert!(size_of::<ChannelState>() == 0x30);
    assert!(size_of::<FwCtlChannelState>() == 0x20);
    assert!(size_of::<FwStatus>() == 0x80);
    assert!(size_of::<UatLevelInfo>() == 0x20);
    assert!(size_of::<InitData123>() == 0xb4);
    assert!(size_of::<InitData135>() == 0xbc);
    assert!(size_of::<RuntimePointers>() == 0x6bc0);
    assert!(offset_of!(RuntimePointers, buffer_mgr_gpu) == 0x214);
    assert!(offset_of!(RuntimePointers, scratch) == 0x280);
    assert!(size_of::<IoMapping>() == 0x20);
    assert!(size_of::<RunWorkQueueMessage>() == 0x30);
    assert!(size_of::<FwCtlMessage>() == 0x14);
    assert!(size_of::<FwLogMessage>() == 0x38);
    assert!(size_of::<FwLogPayload>() == 0xd8);
    assert!(size_of::<KTraceMessage>() == 0x38);
};
