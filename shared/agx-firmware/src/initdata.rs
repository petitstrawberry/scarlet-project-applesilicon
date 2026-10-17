// SPDX-License-Identifier: GPL-2.0-only
//! Checked, in-place initialization before publication to firmware.
//! CPU slices must be exclusive unpublished storage; their declared GPU VAs
//! must actually map that backing. Mapping/retention and cache/TLB publication
//! are the caller's responsibility. No live firmware memory may be borrowed as
//! these mutable slices. Calibration copies go directly to resident buffers.
use crate::{
    Error, FirmwareCompat, Message,
    wire::{ChannelInfo, IoMapping},
};

pub const RUNTIME_SIZE: usize = 0x6bc0;
pub const FW_STATUS_SIZE: usize = 0x80;
pub const BUFFER_MGR_GPU: u64 = 0x20_0000_0000;
pub const BUFFER_MGR_FW: u64 = 0xffff_ffae_ffff_0000;
pub const TIMESTAMP_AREA: u64 = 0xffff_ffae_1000_0000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CalibrationLayout {
    pub hw_a_size: usize,
    pub hw_b_size: usize,
    pub globals_size: usize,
    pub io_count: usize,
    pub io_offset: usize,
    pub timestamp_offset: usize,
    pub ttbs_offset: usize,
    pub chip_id_offset: usize,
    pub do_init_offset: usize,
}

impl FirmwareCompat {
    pub const fn calibration_layout(self) -> CalibrationLayout {
        match self {
            Self::V13_5 => CalibrationLayout {
                hw_a_size: 0x421c,
                hw_b_size: 0x1884,
                globals_size: 0x12394,
                io_count: 25,
                io_offset: 0x640,
                timestamp_offset: 0x28,
                ttbs_offset: 0xa78,
                chip_id_offset: 0x968,
                do_init_offset: 0x10fdc,
            },
            // Rust raw.rs, not Python AGXHWDataA (which differs by four bytes).
            Self::V12_3 => CalibrationLayout {
                hw_a_size: 0x3d6c,
                hw_b_size: 0xb6c,
                globals_size: 0x11d40,
                io_count: 20,
                io_offset: 0x1d0,
                timestamp_offset: 0x38,
                ttbs_offset: 0x558,
                chip_id_offset: 0x450,
                do_init_offset: 0x10e84,
            },
        }
    }
    pub const fn initdata_size(self) -> usize {
        match self {
            Self::V12_3 => 0xb4,
            Self::V13_5 => 0xbc,
        }
    }
}

/// Exact logical blob lengths, obtained from m1n1's debug,*-size properties,
/// never the rounded reserved-memory reg length. Must match this M1 and ABI.
pub struct CalibrationBlobs<'a> {
    pub hw_a: &'a [u8],
    pub hw_b: &'a [u8],
    pub globals: &'a [u8],
}

pub struct Region<'a> {
    pub gpu_va: u64,
    pub bytes: &'a mut [u8],
}

pub struct ResidentInitData<'a> {
    pub init: Region<'a>,
    pub runtime: Region<'a>,
    pub fw_status: Region<'a>,
    pub hw_a: Region<'a>,
    pub hw_b: Region<'a>,
    pub globals: Region<'a>,
}

/// All auxiliary buffers and channels must already be mapped, initialized, and
/// retained by the caller. Use initialize_auxiliary/initialize_channel below.
pub struct Addresses {
    /// Four consecutive Vertex/Fragment/Compute triplets, then DevCtrl, Event,
    /// FWLog, KTrace, Stats. Exactly 17 descriptors in RuntimePointers.
    pub channels: [ChannelInfo; 17],
    pub fwctl: ChannelInfo,
    pub region_a: u64,
    pub stats_vertex: u64,
    pub stats_fragment: u64,
    pub stats_compute: u64,
    pub fault_info: u64,
    pub timestamp_scratch: u64,
    pub scratch_1b8: u64,
    pub scratch_1c0: u64,
    pub scratch_1c8: u64,
    /// These two mappings must alias the same zeroed 16 KiB backing page.
    pub buffer_mgr_gpu: u64,
    pub buffer_mgr_fw: u64,
    pub fwlog_payload: u64,
    /// Base reserved for later timestamp allocations; not a boot buffer itself.
    pub timestamp_area: u64,
    /// Physical base of reserved uat-ttbs, NOT the TTBR1 root or a GPU VA.
    pub ttbs_physical: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PreparedInitData {
    pub message: Message,
    pub device_control_opcode: u32,
}

/// Validate every input before the first write. This does not publish InitData,
/// set ring pointers, send a doorbell, or report firmware success. Firmware may
/// not access any destination during this call. Calibrations are trusted for
/// the remaining power fields; this is not a replacement calibration builder.
pub fn initialize(
    compat: FirmwareCompat,
    memory: &mut ResidentInitData<'_>,
    addresses: &Addresses,
    calibration: CalibrationBlobs<'_>,
    io: &[IoMapping],
) -> Result<PreparedInitData, Error> {
    initialize_inner(compat, memory, addresses, calibration, io, true)
}

/// Same validation and field patches as initialize, without clearing the root,
/// runtime, or FwStatus. Calibration copies are still required and direct.
///
/// # Safety
/// The entire logical InitData, RuntimePointers and FwStatus destinations must
/// contain untouched zero bytes from their initial allocation. They must never
/// have been published to firmware. Do not use this to reset a previous graph.
/// The ordinary initialize mapping/lifetime requirements also apply.
pub unsafe fn initialize_zeroed(
    compat: FirmwareCompat,
    memory: &mut ResidentInitData<'_>,
    addresses: &Addresses,
    calibration: CalibrationBlobs<'_>,
    io: &[IoMapping],
) -> Result<PreparedInitData, Error> {
    initialize_inner(compat, memory, addresses, calibration, io, false)
}

fn initialize_inner(
    compat: FirmwareCompat,
    memory: &mut ResidentInitData<'_>,
    addresses: &Addresses,
    calibration: CalibrationBlobs<'_>,
    io: &[IoMapping],
    clear: bool,
) -> Result<PreparedInitData, Error> {
    let layout = compat.calibration_layout();
    if calibration.hw_a.len() != layout.hw_a_size
        || calibration.hw_b.len() != layout.hw_b_size
        || calibration.globals.len() != layout.globals_size
    {
        return Err(Error::InvalidCalibration);
    }
    if read32(calibration.hw_b, layout.chip_id_offset) != 0x8103 {
        return Err(Error::InvalidCalibration);
    }
    let mut ranges = Ranges::new();
    for (region, size, alignment) in [
        (&memory.init, compat.initdata_size(), 4),
        (&memory.runtime, RUNTIME_SIZE, 4),
        (&memory.fw_status, FW_STATUS_SIZE, 8),
        (&memory.hw_a, layout.hw_a_size, 4),
        (&memory.hw_b, layout.hw_b_size, 4),
        (&memory.globals, layout.globals_size, 4),
    ] {
        check_buffer(region.bytes, size, alignment)?;
        ranges.add(region.gpu_va, size, alignment)?;
    }
    let aux = [
        (addresses.region_a, Auxiliary::RegionA),
        (addresses.stats_vertex, Auxiliary::StatsVertex),
        (addresses.stats_fragment, Auxiliary::StatsFragment),
        (addresses.stats_compute, Auxiliary::StatsCompute),
        (addresses.fault_info, Auxiliary::FaultInfo),
        (addresses.timestamp_scratch, Auxiliary::TimestampScratch),
        (addresses.scratch_1b8, Auxiliary::Scratch1b8),
        (addresses.scratch_1c0, Auxiliary::Scratch1c0),
        (addresses.scratch_1c8, Auxiliary::Scratch1c8),
        (addresses.buffer_mgr_fw, Auxiliary::BufferManager),
        (addresses.fwlog_payload, Auxiliary::FwLogPayload),
    ];
    for (address, kind) in aux {
        ranges.add(address, kind.size(), 4)?;
    }
    if addresses.buffer_mgr_gpu == 0
        || addresses.buffer_mgr_gpu >= 1 << 39
        || addresses.buffer_mgr_gpu & 0x3fff != 0
        || addresses.buffer_mgr_fw & 0x3fff != 0
    {
        return Err(Error::InvalidGpuAddress);
    }
    // The low alias must cover an entire page inside the lower half.
    if addresses
        .buffer_mgr_gpu
        .checked_add(0x4000)
        .is_none_or(|end| end > 1 << 39)
    {
        return Err(Error::InvalidGpuAddress);
    }
    kernel_range(addresses.timestamp_area, 0x4000, 0x4000)?;
    if addresses.ttbs_physical == 0
        || addresses.ttbs_physical & 7 != 0
        || addresses
            .ttbs_physical
            .checked_add(0x400)
            .is_none_or(|end| end > 1 << 40)
    {
        return Err(Error::InvalidRange);
    }
    for (index, binding) in addresses.channels.iter().enumerate() {
        let kind = match index {
            0..=11 => ChannelKind::Pipe,
            12 => ChannelKind::DeviceControl,
            13 => ChannelKind::Event,
            14 => ChannelKind::FwLog,
            15 => ChannelKind::KTrace,
            _ => ChannelKind::Stats,
        };
        validate_channel(&mut ranges, *binding, kind, compat)?;
    }
    validate_channel(&mut ranges, addresses.fwctl, ChannelKind::FwCtl, compat)?;
    validate_io(io, layout, &mut ranges)?;
    let message = if memory.init.gpu_va >> 44 == 0 {
        Message::init_data(memory.init.gpu_va)?
    } else {
        Message::init_data_kernel(memory.init.gpu_va)?
    };

    // Direct resident copies, no by-value large firmware structs or temporaries.
    memory.hw_a.bytes[..layout.hw_a_size].copy_from_slice(calibration.hw_a);
    memory.hw_b.bytes[..layout.hw_b_size].copy_from_slice(calibration.hw_b);
    memory.globals.bytes[..layout.globals_size].copy_from_slice(calibration.globals);
    let hwb = &mut memory.hw_b.bytes[..layout.hw_b_size];
    put64(hwb, layout.timestamp_offset, addresses.timestamp_area);
    put64(hwb, layout.ttbs_offset, addresses.ttbs_physical);
    for (index, map) in io.iter().enumerate() {
        let offset = layout.io_offset + index * 0x20;
        put64(hwb, offset, map.physical.get());
        put64(hwb, offset + 8, map.virtual_address.get());
        put32(hwb, offset + 0x10, map.total_size);
        put32(hwb, offset + 0x14, map.element_size);
        put64(hwb, offset + 0x18, map.readwrite.get());
    }
    if compat == FirmwareCompat::V13_5 {
        put64(hwb, 0x960, 0);
    } // M1 has no SRAM mapping.
    put32(memory.globals.bytes, 0, 0); // KTrace disabled, matching Linux.
    put32(memory.globals.bytes, layout.do_init_offset, 1);
    let runtime = &mut memory.runtime.bytes[..RUNTIME_SIZE];
    if clear {
        runtime.fill(0);
    }
    for (index, channel) in addresses.channels.iter().enumerate() {
        put_channel(runtime, index * 0x10, *channel);
    }
    for (offset, address) in [
        (0x170, addresses.stats_vertex),
        (0x178, addresses.stats_fragment),
        (0x180, addresses.stats_compute),
        (0x188, memory.hw_a.gpu_va),
        (0x190, addresses.fault_info),
        (0x198, addresses.timestamp_scratch),
        (0x1a0, memory.hw_b.gpu_va),
        (0x1a8, memory.hw_b.gpu_va),
        (0x1b0, addresses.fwlog_payload),
        (0x1b8, addresses.scratch_1b8),
        (0x1c0, addresses.scratch_1c0),
        (0x1c8, addresses.scratch_1c8),
        (0x214, addresses.buffer_mgr_gpu),
        (0x21c, addresses.buffer_mgr_fw),
    ] {
        put64(runtime, offset, address);
    }
    put32(runtime, 0x6b38, 0xff);
    if clear {
        memory.fw_status.bytes[..FW_STATUS_SIZE].fill(0);
    }
    put_channel(memory.fw_status.bytes, 0, addresses.fwctl);
    let init = &mut memory.init.bytes[..compat.initdata_size()];
    if clear {
        init.fill(0);
    }
    let base = if compat == FirmwareCompat::V13_5 {
        for (i, value) in [0x6ba0u16, 0x1f28, 0x601, 0xb0].iter().enumerate() {
            put16(init, i * 2, *value);
        }
        8
    } else {
        0
    };
    put64(init, base, addresses.region_a);
    put64(init, base + 0x10, memory.runtime.gpu_va);
    put64(init, base + 0x18, memory.globals.gpu_va);
    put64(init, base + 0x20, memory.fw_status.gpu_va);
    put16(init, base + 0x28, 0x4000);
    init[base + 0x2a] = 14;
    init[base + 0x2b] = 3;
    for (index, (shift, count)) in [(36u8, 8u16), (25, 2048), (14, 2048)].iter().enumerate() {
        let offset = base + 0x2c + index * 0x20;
        init[offset..offset + 4].copy_from_slice(&[8, 14, 14, *shift]);
        put16(init, offset + 4, *count);
        put16(init, offset + 6, 0x4000);
        put64(init, offset + 8, 1);
        put64(init, offset + 0x10, 0xff_ffff_c000);
        put64(init, offset + 0x18, (u64::from(*count) - 1) << shift);
    }
    put32(init, base + 0xa0, 1);
    Ok(PreparedInitData {
        message,
        device_control_opcode: compat.device_control_initialize_opcode(),
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Auxiliary {
    RegionA,
    StatsVertex,
    StatsFragment,
    StatsCompute,
    FaultInfo,
    TimestampScratch,
    Scratch1b8,
    Scratch1c0,
    Scratch1c8,
    BufferManager,
    FwLogPayload,
}
impl Auxiliary {
    pub const fn size(self) -> usize {
        match self {
            Self::RegionA | Self::BufferManager => 0x4000,
            Self::StatsVertex => 0x3004,
            Self::StatsFragment => 0x1124,
            Self::StatsCompute => 0x3000,
            Self::FaultInfo => 0x80,
            Self::TimestampScratch => 0xc0,
            Self::Scratch1b8 | Self::Scratch1c8 => 0x1000,
            Self::Scratch1c0 => 0x300,
            Self::FwLogPayload => 6 * 0x100 * 0xd8,
        }
    }
}

pub fn initialize_auxiliary(kind: Auxiliary, bytes: &mut [u8]) -> Result<(), Error> {
    check_buffer(bytes, kind.size(), 4)?;
    bytes[..kind.size()].fill(0);
    auxiliary_defaults(kind, bytes);
    Ok(())
}

/// Skip clearing caller-provided freshly zeroed auxiliary storage.
///
/// # Safety
/// All logical bytes must be untouched zeros and unpublished. Only the two
/// StatsFragment -1 defaults are written; other auxiliary kinds are untouched.
pub unsafe fn initialize_auxiliary_zeroed(kind: Auxiliary, bytes: &mut [u8]) -> Result<(), Error> {
    check_buffer(bytes, kind.size(), 4)?;
    auxiliary_defaults(kind, bytes);
    Ok(())
}

fn auxiliary_defaults(kind: Auxiliary, bytes: &mut [u8]) {
    if kind == Auxiliary::StatsFragment {
        put32(bytes, 0x108, u32::MAX); // outer stats[8] + cur_stamp_id[0x100]
        put32(bytes, 0x120, u32::MAX); // outer stats[8] + unk_id[0x118]
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChannelKind {
    Pipe,
    DeviceControl,
    Event,
    FwLog,
    KTrace,
    Stats,
    FwCtl,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ChannelLayout {
    pub state_size: usize,
    pub ring_size: usize,
    pub item_size: usize,
    pub items: usize,
    pub subchannels: usize,
    pub write_ptr_offset: usize,
}
impl ChannelKind {
    pub const fn layout(self, compat: FirmwareCompat) -> ChannelLayout {
        let item_size = match self {
            Self::Pipe | Self::DeviceControl => 0x30,
            Self::Event | Self::FwLog | Self::KTrace => 0x38,
            Self::Stats => match compat {
                FirmwareCompat::V12_3 => 0x30,
                FirmwareCompat::V13_5 => 0x40,
            },
            Self::FwCtl => 0x14,
        };
        let subchannels = if matches!(self, Self::FwLog) { 6 } else { 1 };
        let items = if matches!(self, Self::KTrace) {
            0x200
        } else {
            0x100
        };
        ChannelLayout {
            state_size: if matches!(self, Self::FwCtl) {
                0x20
            } else {
                0x30 * subchannels
            },
            ring_size: item_size * items * subchannels,
            item_size,
            items,
            subchannels,
            write_ptr_offset: if matches!(self, Self::FwCtl) {
                0x10
            } else {
                0x20
            },
        }
    }
}

pub fn initialize_channel(
    kind: ChannelKind,
    compat: FirmwareCompat,
    state: &mut [u8],
    ring: &mut [u8],
) -> Result<ChannelLayout, Error> {
    let layout = validate_channel_storage(kind, compat, state, ring)?;
    state[..layout.state_size].fill(0);
    ring[..layout.ring_size].fill(0);
    Ok(layout)
}

/// Validate a channel's lengths/alignment without writing zero bytes again.
///
/// # Safety
/// Both logical state and ring extents must be untouched zeros in unpublished
/// resident allocations. This function performs no writes or publication.
pub unsafe fn initialize_channel_zeroed(
    kind: ChannelKind,
    compat: FirmwareCompat,
    state: &mut [u8],
    ring: &mut [u8],
) -> Result<ChannelLayout, Error> {
    validate_channel_storage(kind, compat, state, ring)
}

pub fn validate_channel_storage(
    kind: ChannelKind,
    compat: FirmwareCompat,
    state: &[u8],
    ring: &[u8],
) -> Result<ChannelLayout, Error> {
    let layout = kind.layout(compat);
    check_buffer(state, layout.state_size, 4)?;
    check_buffer(ring, layout.ring_size, 4)?;
    Ok(layout)
}

/// Initialize one 0x30-byte DC_Init entry. Caller publishes the ring write index
/// and rings DevCtrl only after appropriate platform memory barriers.
pub fn initialize_device_control(compat: FirmwareCompat, entry: &mut [u8]) -> Result<(), Error> {
    check_buffer(entry, 0x30, 4)?;
    entry[..0x30].fill(0);
    put32(entry, 0, compat.device_control_initialize_opcode());
    Ok(())
}

fn validate_channel(
    ranges: &mut Ranges,
    channel: ChannelInfo,
    kind: ChannelKind,
    compat: FirmwareCompat,
) -> Result<(), Error> {
    let layout = kind.layout(compat);
    ranges.add(channel.state.get(), layout.state_size, 4)?;
    ranges.add(channel.ring.get(), layout.ring_size, 4)
}

// M1 nonempty slots from hw/t8103.rs:68..89. tuple = PA, size, writable.
pub const M1_MMIO: [Option<(u64, u32, bool)>; 25] = [
    Some((0x204d00000, 0x1c000, true)),
    Some((0x20e100000, 0x4000, false)),
    Some((0x23b104000, 0x4000, true)),
    Some((0x204000000, 0x20000, true)),
    None,
    None,
    None,
    Some((0x23b2e8000, 0x1000, false)),
    Some((0x23bc00000, 0x1000, true)),
    Some((0x204d80000, 0x5000, true)),
    Some((0x204d61000, 0x1000, true)),
    Some((0x200000000, 0xd6400, true)),
    None,
    Some((0x23b738000, 0x1000, true)),
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
    None,
];

fn validate_io(
    io: &[IoMapping],
    layout: CalibrationLayout,
    ranges: &mut Ranges,
) -> Result<(), Error> {
    if io.len() != layout.io_count {
        return Err(Error::InvalidIoMapping);
    }
    for (mapping, spec) in io.iter().zip(M1_MMIO.iter()) {
        match spec {
            None if *mapping == IoMapping::default() => {}
            Some((physical, size, writable))
                if mapping.physical.get() == *physical
                    && mapping.total_size == *size
                    && mapping.element_size == *size
                    && mapping.readwrite.get() == u64::from(*writable) =>
            {
                let va = mapping.virtual_address.get();
                let offset = physical & 0x3fff;
                if va & 0x3fff != offset {
                    return Err(Error::InvalidIoMapping);
                }
                let length = (*size as usize + offset as usize + 0x3fff) & !0x3fff;
                ranges.add(va - offset, length, 0x4000)?;
            }
            _ => return Err(Error::InvalidIoMapping),
        }
    }
    Ok(())
}

fn check_buffer(bytes: &[u8], required: usize, alignment: usize) -> Result<(), Error> {
    if bytes.len() < required {
        return Err(Error::RegionTooSmall);
    }
    if bytes.as_ptr() as usize & (alignment - 1) != 0 {
        return Err(Error::Alignment);
    }
    Ok(())
}

fn kernel_range(address: u64, size: usize, alignment: usize) -> Result<(u64, u64), Error> {
    let upper = address >> 40;
    if (upper != 0xf && upper != 0xff_ffff) || address & (1 << 39) == 0 {
        return Err(Error::InvalidGpuAddress);
    }
    if address & (alignment as u64 - 1) != 0 {
        return Err(Error::Alignment);
    }
    let start = address & ((1 << 40) - 1);
    let end = start
        .checked_add(size as u64)
        .ok_or(Error::InvalidGpuAddress)?;
    if end > 1 << 40 {
        return Err(Error::InvalidGpuAddress);
    }
    Ok((start, end))
}

struct Ranges {
    entries: [(u64, u64); 64],
    count: usize,
}
impl Ranges {
    fn new() -> Self {
        Self {
            entries: [(0, 0); 64],
            count: 0,
        }
    }
    fn add(&mut self, address: u64, size: usize, alignment: usize) -> Result<(), Error> {
        let range = kernel_range(address, size, alignment)?;
        for &(start, end) in &self.entries[..self.count] {
            if range.0 < end && start < range.1 {
                return Err(Error::AddressOverlap);
            }
        }
        // The complete graph uses 63 entries (including the 10 M1 MMIO maps).
        if self.count == self.entries.len() {
            return Err(Error::InvalidRange);
        }
        self.entries[self.count] = range;
        self.count += 1;
        Ok(())
    }
}

fn put_channel(bytes: &mut [u8], offset: usize, channel: ChannelInfo) {
    put64(bytes, offset, channel.state.get());
    put64(bytes, offset + 8, channel.ring.get());
}
fn put16(bytes: &mut [u8], offset: usize, value: u16) {
    bytes[offset..offset + 2].copy_from_slice(&value.to_le_bytes());
}
fn put32(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
fn read32(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}

#[cfg(test)]
mod tests;
