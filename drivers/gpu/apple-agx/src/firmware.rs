//! Native ownership of G13 firmware InitData, channels, and calibration copies.
//! Construct unpublished records in their final mapped storage. Keep this owner
//! on failed boot as well: published GPU mappings never justify freeing pages.
use crate::{
    heap::{Allocation, FirmwareHeap},
    uat::Uat,
};
use agx_firmware::{
    FirmwareCompat,
    initdata::{
        self, Addresses, Auxiliary, CalibrationBlobs, ChannelKind, PreparedInitData, Region,
        ResidentInitData,
    },
    wire::{ChannelInfo, IoMapping, Le64},
};
use agx_uat::{PAGE_SIZE, PhysicalSpan, Protection};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, Ordering};
use scarlet::{arch, mem::page::ContiguousPages};

struct Channel {
    state: Allocation,
    ring: Allocation,
}

pub(crate) struct PipeSlot {
    channel: usize,
    write: u32,
    next: u32,
}
impl Channel {
    fn binding(&self) -> ChannelInfo {
        ChannelInfo {
            state: Le64::new(self.state.gpu_address()),
            ring: Le64::new(self.ring.gpu_address()),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildState {
    Empty,
    Preparing,
    Prepared,
    Failed,
}

pub struct FirmwareMemory {
    compat: FirmwareCompat,
    private: FirmwareHeap,
    shared: FirmwareHeap,
    shared_ro: FirmwareHeap,
    channels: Vec<Channel>,
    buffer_control: Option<ContiguousPages>,
    fw_status: Option<Allocation>,
    log_payload: Option<Allocation>,
    prepared: Option<PreparedInitData>,
    state: BuildState,
    stats: [u64; 3],
}

impl FirmwareMemory {
    pub fn new(compat: FirmwareCompat) -> Result<Self, &'static str> {
        let mut channels = Vec::new();
        channels
            .try_reserve_exact(18)
            .map_err(|_| "apple-agx: channel metadata allocation failed")?;
        Ok(Self {
            compat,
            private: FirmwareHeap::new(
                0xffff_ffa0_0000_0000,
                0xffff_ffa6_0000_0000,
                Protection::FirmwarePrivateReadWrite,
            )?,
            shared: FirmwareHeap::new(
                0xffff_ffa8_0000_0000,
                0xffff_ffaa_0000_0000,
                Protection::FirmwareSharedReadWrite,
            )?,
            shared_ro: FirmwareHeap::new(
                0xffff_ffaa_0000_0000,
                0xffff_ffac_0000_0000,
                Protection::FirmwareSharedReadOnly,
            )?,
            channels,
            buffer_control: None,
            fw_status: None,
            log_payload: None,
            prepared: None,
            state: BuildState::Empty,
            stats: [0; 3],
        })
    }

    pub const fn state(&self) -> BuildState {
        self.state
    }
    pub const fn prepared(&self) -> Option<&PreparedInitData> {
        self.prepared.as_ref()
    }

    pub fn validate_calibration(
        &self,
        calibration: &CalibrationBlobs<'_>,
    ) -> Result<(), &'static str> {
        let layout = self.compat.calibration_layout();
        if calibration.hw_a.len() != layout.hw_a_size
            || calibration.hw_b.len() != layout.hw_b_size
            || calibration.globals.len() != layout.globals_size
        {
            return Err("apple-agx: calibration does not match firmware ABI");
        }
        let chip = calibration
            .hw_b
            .get(layout.chip_id_offset..layout.chip_id_offset + 4)
            .ok_or("apple-agx: calibration chip identifier missing")?;
        if u32::from_le_bytes(
            chip.try_into()
                .map_err(|_| "apple-agx: malformed calibration chip identifier")?,
        ) != 0x8103
        {
            return Err("apple-agx: calibration belongs to a different GPU");
        }
        Ok(())
    }

    /// # Safety
    /// Firmware must still be waiting for InitData: none of these ranges may be
    /// consumed concurrently. Retain self/UAT on error too, through full GPU
    /// quiescence, since intermediate mappings can have been published. The
    /// calibration blobs must originate from this GPU's paired m1n1 handoff.
    pub unsafe fn prepare(
        &mut self,
        uat: &mut Uat,
        ttbs_physical: u64,
        calibration: CalibrationBlobs<'_>,
    ) -> Result<(), &'static str> {
        if self.state != BuildState::Empty {
            return Err("apple-agx: firmware preparation already attempted");
        }
        self.state = BuildState::Preparing;
        // SAFETY: forwarded initial bringup/retention contract; no InitData
        // pointer or application doorbell is published by prepare_inner.
        match unsafe { self.prepare_inner(uat, ttbs_physical, calibration) } {
            Ok(prepared) => {
                self.prepared = Some(prepared);
                self.state = BuildState::Prepared;
                Ok(())
            }
            Err(error) => {
                self.state = BuildState::Failed;
                Err(error)
            }
        }
    }

    unsafe fn prepare_inner(
        &mut self,
        uat: &mut Uat,
        ttbs_physical: u64,
        calibration: CalibrationBlobs<'_>,
    ) -> Result<PreparedInitData, &'static str> {
        self.validate_calibration(&calibration)?;
        let layout = self.compat.calibration_layout();
        // SAFETY: no firmware has received these pointers; each heap retains
        // its PMM slabs even when a subsequent allocation or validation fails.
        let init = unsafe { self.private.allocate(uat, self.compat.initdata_size(), 64) }?;
        let runtime = unsafe { self.private.allocate(uat, initdata::RUNTIME_SIZE, 64) }?;
        let hw_a = unsafe { self.private.allocate(uat, layout.hw_a_size, 64) }?;
        let hw_b = unsafe { self.private.allocate(uat, layout.hw_b_size, 64) }?;
        let globals = unsafe { self.private.allocate(uat, layout.globals_size, 64) }?;
        let fw_status = unsafe { self.shared.allocate(uat, initdata::FW_STATUS_SIZE, 64) }?;

        let mut aux = [0u64; 11];
        for (index, kind) in [
            Auxiliary::RegionA,
            Auxiliary::StatsVertex,
            Auxiliary::StatsFragment,
            Auxiliary::StatsCompute,
            Auxiliary::FaultInfo,
            Auxiliary::TimestampScratch,
            Auxiliary::Scratch1b8,
            Auxiliary::Scratch1c0,
            Auxiliary::Scratch1c8,
            Auxiliary::BufferManager,
            Auxiliary::FwLogPayload,
        ]
        .into_iter()
        .enumerate()
        {
            if kind == Auxiliary::BufferManager {
                aux[index] = initdata::BUFFER_MGR_FW;
                continue;
            }
            let heap = match kind {
                Auxiliary::RegionA => &mut self.shared_ro,
                Auxiliary::FwLogPayload => &mut self.shared,
                _ => &mut self.private,
            };
            let allocation = unsafe { heap.allocate(uat, kind.size(), 64) }?;
            aux[index] = allocation.gpu_address();
            unsafe { initdata::initialize_auxiliary_zeroed(kind, heap.bytes_mut(&allocation)?) }
                .map_err(|_| "apple-agx: invalid auxiliary firmware buffer")?;
            if kind == Auxiliary::FwLogPayload {
                self.log_payload = Some(allocation);
            }
        }
        let page = ContiguousPages::new_aligned(
            PAGE_SIZE as usize / scarlet::environment::PAGE_SIZE,
            PAGE_SIZE as usize,
        )
        .ok_or("apple-agx: buffer-manager page allocation failed")?;
        let span = [PhysicalSpan {
            address: page.as_paddr(),
            length: PAGE_SIZE,
        }];
        // Retain BEFORE either mapping can succeed; failure of the second
        // alias must never free a page still present in the first alias.
        self.buffer_control = Some(page);
        unsafe {
            uat.map_firmware(
                initdata::BUFFER_MGR_FW,
                &span,
                Protection::FirmwareSharedReadWrite,
            )
        }?;
        unsafe { uat.map_kernel_lower(initdata::BUFFER_MGR_GPU, &span, Protection::GpuReadWrite) }?;

        for index in 0..18 {
            let kind = match index {
                0..=11 => ChannelKind::Pipe,
                12 => ChannelKind::DeviceControl,
                13 => ChannelKind::Event,
                14 => ChannelKind::FwLog,
                15 => ChannelKind::KTrace,
                16 => ChannelKind::Stats,
                _ => ChannelKind::FwCtl,
            };
            let channel_layout = kind.layout(self.compat);
            let state = unsafe { self.shared.allocate(uat, channel_layout.state_size, 64) }?;
            let private_ring = matches!(kind, ChannelKind::Pipe | ChannelKind::DeviceControl);
            let ring_heap = if private_ring {
                &mut self.private
            } else {
                &mut self.shared
            };
            let ring = unsafe { ring_heap.allocate(uat, channel_layout.ring_size, 64) }?;
            if private_ring {
                unsafe {
                    initdata::initialize_channel_zeroed(
                        kind,
                        self.compat,
                        self.shared.bytes_mut(&state)?,
                        self.private.bytes_mut(&ring)?,
                    )
                }
                .map_err(|_| "apple-agx: invalid private firmware channel")?;
            } else {
                let [state_bytes, ring_bytes] =
                    unsafe { self.shared.bytes_mut_many([&state, &ring]) }?;
                unsafe {
                    initdata::initialize_channel_zeroed(kind, self.compat, state_bytes, ring_bytes)
                }
                .map_err(|_| "apple-agx: invalid shared firmware channel")?;
            }
            self.channels.push(Channel { state, ring });
        }
        let mut bindings = [ChannelInfo::default(); 17];
        for (out, channel) in bindings.iter_mut().zip(self.channels.iter()) {
            *out = channel.binding();
        }
        let addresses = Addresses {
            channels: bindings,
            fwctl: self.channels[17].binding(),
            region_a: aux[0],
            stats_vertex: aux[1],
            stats_fragment: aux[2],
            stats_compute: aux[3],
            fault_info: aux[4],
            timestamp_scratch: aux[5],
            scratch_1b8: aux[6],
            scratch_1c0: aux[7],
            scratch_1c8: aux[8],
            buffer_mgr_gpu: initdata::BUFFER_MGR_GPU,
            buffer_mgr_fw: aux[9],
            fwlog_payload: aux[10],
            timestamp_area: initdata::TIMESTAMP_AREA,
            ttbs_physical,
        };
        self.stats = [aux[1], aux[2], aux[3]];
        let io = unsafe { map_mmio(uat) }?;
        let [init_bytes, runtime_bytes, a_bytes, b_bytes, globals_bytes] = unsafe {
            self.private
                .bytes_mut_many([&init, &runtime, &hw_a, &hw_b, &globals])
        }?;
        let status_bytes = unsafe { self.shared.bytes_mut(&fw_status) }?;
        let prepared = unsafe {
            initdata::initialize_zeroed(
                self.compat,
                &mut ResidentInitData {
                    init: Region {
                        gpu_va: init.gpu_address(),
                        bytes: init_bytes,
                    },
                    runtime: Region {
                        gpu_va: runtime.gpu_address(),
                        bytes: runtime_bytes,
                    },
                    hw_a: Region {
                        gpu_va: hw_a.gpu_address(),
                        bytes: a_bytes,
                    },
                    hw_b: Region {
                        gpu_va: hw_b.gpu_address(),
                        bytes: b_bytes,
                    },
                    globals: Region {
                        gpu_va: globals.gpu_address(),
                        bytes: globals_bytes,
                    },
                    fw_status: Region {
                        gpu_va: fw_status.gpu_address(),
                        bytes: status_bytes,
                    },
                },
                &addresses,
                calibration,
                &io[..layout.io_count],
            )
        }
        .map_err(|_| "apple-agx: InitData validation failed")?;
        // The first DC_Init entry precedes RTKit application boot, matching
        // upstream init(). Do not call this again on a live ring.
        let channel = &self.channels[12];
        let state = unsafe { self.shared.bytes_mut(&channel.state) }?;
        let ring = unsafe { self.private.bytes_mut(&channel.ring) }?;
        initdata::initialize_device_control(self.compat, &mut ring[..0x30])
            .map_err(|_| "apple-agx: cannot encode DeviceControl.Initialize")?;
        // SAFETY: state is an aligned, unpublished ChannelState allocation.
        let write = unsafe { &*(state.as_ptr().add(0x20) as *const AtomicU32) };
        write.store(1, Ordering::Release);
        self.private.publish_writes();
        self.shared_ro.publish_writes();
        self.shared.publish_writes();
        if let Some(page) = &self.buffer_control {
            arch::clean_dcache_to_poc_range(page.as_vaddr(), PAGE_SIZE as usize);
        }
        arch::io_wmb();
        self.fw_status = Some(fw_status);
        Ok(prepared)
    }

    /// The firmware consuming DC_Init establishes its InitData bootstrap only,
    /// not rendering, queue completion, presentation or SGFX readiness.
    pub fn initialization_consumed(&self) -> Result<bool, &'static str> {
        if self.state != BuildState::Prepared {
            return Err("apple-agx: firmware buffers not prepared");
        }
        let status = self
            .fw_status
            .as_ref()
            .ok_or("apple-agx: firmware status not retained")?;
        // SAFETY: FwStatus.halted and ChannelState.read_ptr are live atomic ABI
        // fields; no &mut byte lease exists after successful prepare().
        if unsafe { self.shared.load_u32(status, 0x20) }? != 0 {
            return Err("apple-agx: GPU firmware halted during initialization");
        }
        match unsafe { self.shared.load_u32(&self.channels[12].state, 0) }? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err("apple-agx: corrupted DeviceControl read pointer"),
        }
    }

    pub fn check_running(&self) -> Result<(), &'static str> {
        if self.state != BuildState::Prepared {
            return Err("apple-agx: firmware buffers not prepared");
        }
        let status = self
            .fw_status
            .as_ref()
            .ok_or("apple-agx: missing firmware status")?;
        // SAFETY: FwStatus.halted is an atomic ABI field; no mutable host lease
        // to its live bytes is constructed during RX service.
        if unsafe { self.shared.load_u32(status, 0x20) }? != 0 {
            return Err("apple-agx: firmware halted");
        }
        Ok(())
    }

    pub(crate) fn stats(&self) -> [u64; 3] {
        self.stats
    }

    /// Reserve before publishing a workqueue producer. The Bootstrap mutex
    /// excludes other AP producers through the corresponding publish call.
    pub(crate) fn reserve_pipe(
        &self,
        priority: u8,
        pipe: agx_submit_wire::queue::Pipe,
    ) -> Result<PipeSlot, &'static str> {
        if priority >= 4 {
            return Err("apple-agx: invalid pipe priority");
        }
        let index = priority as usize * 3 + pipe as usize;
        self.reserve_channel(index)
    }

    fn reserve_channel(&self, index: usize) -> Result<PipeSlot, &'static str> {
        self.check_running()?;
        if index > 12 {
            return Err("apple-agx: invalid TX channel");
        }
        let channel = &self.channels[index];
        let read = unsafe { self.shared.load_u32(&channel.state, 0) }?;
        let write = unsafe { self.shared.load_u32(&channel.state, 0x20) }?;
        if read >= 0x100 || write >= 0x100 {
            return Err("apple-agx: corrupted pipe cursors");
        }
        let next = (write + 1) % 0x100;
        if next == read {
            return Err("apple-agx: pipe ring is full");
        }
        Ok(PipeSlot {
            channel: index,
            write,
            next,
        })
    }

    /// m1n1 e132477 fw/agx/channels.py DC_UpdateIdleTS: opcode 0x23,
    /// followed by 0x2c zero bytes for both supported G13 firmware versions.
    pub(crate) fn update_idle_timestamp(&mut self) -> Result<(), &'static str> {
        let slot = self.reserve_channel(12)?;
        let channel = &self.channels[12];
        let offset = slot.write as usize * 0x30;
        let bytes = unsafe { self.private.bytes_mut_range(&channel.ring, offset, 0x30) }?;
        bytes.fill(0);
        bytes[..4].copy_from_slice(&0x23u32.to_le_bytes());
        unsafe { self.private.clean_range(&channel.ring, offset, 0x30) }?;
        arch::io_wmb();
        unsafe { self.shared.store_u32(&channel.state, 0x20, slot.next) }
    }

    pub(crate) fn publish_pipe(
        &mut self,
        slot: PipeSlot,
        message: agx_submit_wire::queue::RunQueue,
    ) -> Result<(), &'static str> {
        self.check_running()?;
        if message.pipe as usize != slot.channel % 3 {
            return Err("apple-agx: pipe message mismatch");
        }
        let channel = &self.channels[slot.channel];
        if unsafe { self.shared.load_u32(&channel.state, 0x20) }? != slot.write {
            return Err("apple-agx: pipe reservation no longer owned");
        }
        let offset = slot.write as usize * agx_submit_wire::queue::RUN_MESSAGE_SIZE;
        // This reserved TX slot is AP-owned until the producer update. The
        // firmware may read other slots, but never writes TX payload storage.
        let bytes = unsafe { self.private.bytes_mut_range(&channel.ring, offset, 0x30) }?;
        message
            .encode(bytes)
            .map_err(|_| "apple-agx: invalid RunQueue message")?;
        unsafe { self.private.clean_range(&channel.ring, offset, 0x30) }?;
        arch::io_wmb();
        // Coherent shared cursor: do not clean a cache line containing a
        // firmware-owned read pointer after this Release store.
        unsafe { self.shared.store_u32(&channel.state, 0x20, slot.next) }
    }
}

impl crate::service::RxMemory for FirmwareMemory {
    fn channel(
        &self,
        channel: crate::service::RxChannel,
    ) -> Result<crate::service::ChannelMemory<'_>, crate::service::Error> {
        if self.state != BuildState::Prepared {
            return Err(crate::service::Error::MissingMemory);
        }
        let channel = self
            .channels
            .get(channel.firmware_index())
            .ok_or(crate::service::Error::MissingMemory)?;
        // SAFETY: these RX allocations use coherent shared memory and remain
        // owned by FirmwareMemory; Bootstrap's mutex serializes host consumers.
        Ok(crate::service::ChannelMemory {
            state: unsafe { self.shared.service_region(&channel.state) }?,
            ring: unsafe { self.shared.service_region(&channel.ring) }?,
        })
    }
    fn log_payload(&self) -> Result<crate::service::Region<'_>, crate::service::Error> {
        let allocation = self
            .log_payload
            .as_ref()
            .ok_or(crate::service::Error::MissingMemory)?;
        // SAFETY: payload is coherent shared FW-log backing; the RX cursor
        // retains each log record while RxService consumes its payload.
        unsafe { self.shared.service_region(allocation) }
    }
}

unsafe fn map_mmio(uat: &mut Uat) -> Result<[IoMapping; 25], &'static str> {
    let mut out = [IoMapping::default(); 25];
    let mut next = 0xffff_ffaf_0000_0000u64;
    for (index, spec) in initdata::M1_MMIO.iter().enumerate() {
        let Some((physical, size, writable)) = *spec else {
            continue;
        };
        let offset = physical & (PAGE_SIZE - 1);
        let bytes = (u64::from(size) + offset + PAGE_SIZE - 1) & !(PAGE_SIZE - 1);
        let span = [PhysicalSpan {
            address: physical - offset,
            length: bytes,
        }];
        let protection = if writable {
            Protection::FirmwareMmioReadWrite
        } else {
            Protection::FirmwareMmioReadOnly
        };
        // SAFETY: fixed M1 register map from the pinned hardware config, not
        // PMM memory; no CPU alias or resource-payload copy is introduced.
        unsafe { uat.map_firmware(next, &span, protection) }?;
        out[index] = IoMapping {
            physical: Le64::new(physical),
            virtual_address: Le64::new(next + offset),
            total_size: size,
            element_size: size,
            readwrite: Le64::new(u64::from(writable)),
        };
        next = next
            .checked_add(bytes)
            .filter(|next| *next <= 0xffff_ffb0_0000_0000)
            .ok_or("apple-agx: firmware MMIO VA exhausted")?;
    }
    Ok(out)
}
