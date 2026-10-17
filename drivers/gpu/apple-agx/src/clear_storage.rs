//! Boot proof and cached native clear owner. Failure retains every DMA owner.
use crate::{
    heap::FirmwareHeap,
    job_graphics::{
        self, ClearBacking, ClearConfig, ClearMemory, ClearProgress, ClearRearmMemory, ClearTarget,
        CompiledClear, GpuOnlyTarget, MemoryUse, QueueRearm, Region, RegionId, ResidentClear,
        ResidentRead,
    },
    uat::Uat,
};
use agx_shader_pack::resident::{self, Config, LinearBgra8};
use agx_submit_wire::{
    Firmware, GpuRange, Le64, buffer,
    graphics::{Bgra8Pass, Program},
    queue::RingState,
};
use agx_uat::{PAGE_SIZE, PhysicalSpan, Protection};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU32, AtomicU64};
use scarlet::mem::page::ContiguousPages;

pub const WIDTH: u32 = 73;
pub const HEIGHT: u32 = 67;
pub const PITCH: u32 = 320;
pub const TARGET_VA: u64 = 0x0020_0000_0000;
const MAX_TARGET_SIZE: usize = 1 << 30;
const TARGET_SIZE: usize = 0x8000;
const SHADER_SIZE: usize = resident::RESIDENT_SIZE + 64;
const USC_BASE: u64 = crate::probe::USC_BASE;
const COLOR: [u32; 4] = [0x3f80_0000, 0, 0x3f80_0000, 0x3f80_0000];

#[derive(Clone, Copy, Debug)]
pub struct NativeTarget {
    pub width: u32,
    pub height: u32,
    pub pitch: u32,
    /// Exact mapping extent: sum of physical spans, not just visible pixels.
    pub length: usize,
    pub rgba_bits: [u32; 4],
}
impl NativeTarget {
    fn image(self) -> LinearBgra8 {
        LinearBgra8 {
            gpu_va: TARGET_VA,
            width: self.width,
            height: self.height,
            byte_pitch: self.pitch,
            byte_len: self.length as u64,
        }
    }
    fn validate(self) -> Result<(), &'static str> {
        if self.length == 0
            || self.length > MAX_TARGET_SIZE
            || self.length & (PAGE_SIZE as usize - 1) != 0
            || self
                .rgba_bits
                .iter()
                .any(|b| b & 0x7f80_0000 == 0x7f80_0000)
        {
            return Err("apple-agx: invalid native target extent/color");
        }
        self.image()
            .validate()
            .map_err(|_| "apple-agx: invalid native target layout")
    }
}

#[derive(Clone, Copy)]
struct Record {
    gpu: u64,
    cpu: usize,
    length: usize,
}
impl Record {
    unsafe fn read<'a>(self) -> ResidentRead<'a> {
        ResidentRead {
            gpu: self.gpu,
            bytes: unsafe { core::slice::from_raw_parts(self.cpu as *const u8, self.length) },
        }
    }
    unsafe fn region<'a>(self) -> Region<'a> {
        Region {
            gpu: self.gpu,
            bytes: unsafe { core::slice::from_raw_parts_mut(self.cpu as *mut u8, self.length) },
        }
    }
    fn part(self, offset: usize, length: usize) -> Self {
        assert!(
            offset
                .checked_add(length)
                .is_some_and(|end| end <= self.length)
        );
        Self {
            gpu: self.gpu + offset as u64,
            cpu: self.cpu + offset,
            length,
        }
    }
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Mapping {
    None,
    Boot,
    Native,
}

pub struct ClearStorage {
    // Old arenas remain mapped/owned here after geometric growth. Never recycle
    // cached FW records merely because public stamps/cursors have advanced.
    heaps: [FirmwareHeap; 7],
    draw: crate::draw_storage::DrawStorage,
    has_draw: bool,
    records: [Option<Record>; job_graphics::REGION_COUNT],
    blocks: Vec<u64>,
    progress: Option<ClearProgress>,
    arena_config: Option<ClearConfig>,
    shaders: Option<Record>,
    programs: Option<resident::Resident>,
    boot_owner: Option<ContiguousPages>,
    target: Option<Record>,
    mapping: Mapping,
    native: Option<NativeTarget>,
    native_config: Option<ClearConfig>,
    native_prepared: bool,
    native_retired: bool,
    attempted: bool,
    faulted: bool,
    pub completed: bool,
}
impl ClearStorage {
    pub fn new() -> Result<Self, &'static str> {
        Ok(Self {
            heaps: [
                FirmwareHeap::new(
                    0xffff_ffa7_0000_0000,
                    0xffff_ffa8_0000_0000,
                    Protection::FirmwarePrivateReadWrite,
                )?,
                FirmwareHeap::new(
                    0xffff_ffad_0000_0000,
                    0xffff_ffae_0000_0000,
                    Protection::FirmwareSharedReadWrite,
                )?,
                FirmwareHeap::new(
                    0xffff_ffb0_0000_0000,
                    0xffff_ffb1_0000_0000,
                    Protection::FirmwareWriteGpuReadPrivate,
                )?,
                FirmwareHeap::new_work(
                    0x0016_0000_0000,
                    0x0017_0000_0000,
                    Protection::GpuReadWrite,
                )?,
                FirmwareHeap::new_work(
                    0x0017_0000_0000,
                    0x0018_0000_0000,
                    Protection::FirmwareGpuPrivateReadWrite,
                )?,
                FirmwareHeap::new_work(USC_BASE, USC_BASE + (1 << 32), Protection::GpuReadOnly)?,
                // Keep jobs GPU-read-only while avoiding stale FW cache data:
                // Asahi PROT_GPU_RO_FW_PRIV_RW.as_uncached() (AP1/Attr2).
                FirmwareHeap::new(
                    0xffff_ffb1_0000_0000,
                    0xffff_ffb2_0000_0000,
                    Protection::FirmwareWriteGpuReadShared,
                )?,
            ],
            draw: crate::draw_storage::DrawStorage::new()?,
            has_draw: false,
            records: [None; job_graphics::REGION_COUNT],
            blocks: Vec::new(),
            progress: None,
            arena_config: None,
            shaders: None,
            programs: None,
            boot_owner: None,
            target: None,
            mapping: Mapping::None,
            native: None,
            native_config: None,
            native_prepared: false,
            native_retired: false,
            attempted: false,
            faulted: false,
            completed: false,
        })
    }

    unsafe fn allocate_record(
        &mut self,
        uat: &mut Uat,
        heap: usize,
        length: usize,
        alignment: usize,
    ) -> Result<Record, &'static str> {
        let owner = &mut self.heaps[heap];
        let allocation = unsafe { owner.allocate(uat, length, alignment) }?;
        Ok(Record {
            gpu: allocation.gpu_address(),
            cpu: owner.cpu_address(&allocation)?,
            length,
        })
    }

    /// Allocate only on actual record/pool capacity growth. Each independently
    /// rounded capacity never shrinks; total abandoned capacity is geometric.
    unsafe fn ensure_arena(
        &mut self,
        uat: &mut Uat,
        f: Firmware,
        width: u32,
        height: u32,
    ) -> Result<(), &'static str> {
        let req = job_graphics::requirements(f, width, height)
            .map_err(|_| "apple-agx: invalid clear requirements")?;
        let grow = self
            .records
            .iter()
            .zip(req.regions)
            .any(|(old, r)| old.is_none_or(|old| old.length < r.size))
            || self.blocks.len() < req.tvb_blocks;
        if !grow {
            return Ok(());
        }
        let count = req
            .tvb_blocks
            .checked_next_power_of_two()
            .ok_or("apple-agx: TVB capacity overflow")?
            .max(self.blocks.len());
        let mut blocks = Vec::new();
        blocks
            .try_reserve_exact(count)
            .map_err(|_| "apple-agx: TVB metadata allocation failed")?;
        let mut records = [None; job_graphics::REGION_COUNT];
        for (index, r) in req.regions.into_iter().enumerate() {
            let required = if index == RegionId::PageList as usize {
                count * 16
            } else if index == RegionId::BlockList as usize {
                count * 8
            } else {
                r.size
            };
            let capacity = required
                .checked_next_power_of_two()
                .ok_or("apple-agx: arena capacity overflow")?
                .max(self.records[index].map_or(0, |old| old.length));
            let heap = match index {
                i if i == RegionId::VertexJob as usize || i == RegionId::FragmentJob as usize => 6,
                i if i == RegionId::VertexMicrosequence as usize
                    || i == RegionId::FragmentMicrosequence as usize
                    || i == RegionId::FragmentBarrier as usize
                    || i == RegionId::BufferScene as usize =>
                {
                    1
                }
                _ => match r.usage {
                    MemoryUse::FirmwarePrivate => 0,
                    MemoryUse::FirmwareShared => 1,
                    MemoryUse::FirmwareWriteGpuReadPrivate => 2,
                    MemoryUse::GpuShared => 3,
                    MemoryUse::FirmwareGpuPrivate => 4,
                },
            };
            // Isolate AP cache lines from live records in an older heap slab.
            records[index] =
                Some(unsafe { self.allocate_record(uat, heap, capacity, r.alignment.max(128)) }?);
        }
        for _ in 0..count {
            blocks.push(
                unsafe {
                    self.allocate_record(uat, 3, buffer::TVB_BLOCK_SIZE, buffer::TVB_PAGE_SIZE)
                }?
                .gpu,
            );
        }
        // Previous progress was obtained only after positive queue retirement.
        // Payload owners remain in heaps; old CPU-only block metadata may end.
        self.progress = None;
        self.records = records;
        self.blocks = blocks;
        Ok(())
    }

    /// # Safety
    /// Store the owner globally before calling; exclusively own execution VM1.
    pub unsafe fn allocate(
        &mut self,
        uat: &mut Uat,
        firmware: Firmware,
    ) -> Result<(), &'static str> {
        if self.attempted {
            return Err("apple-agx: clear storage already attempted");
        }
        self.attempted = true;
        self.faulted = true; // All partial initialization failures quarantine.
        unsafe { self.ensure_arena(uat, firmware, WIDTH, HEIGHT) }?;
        let pages = ContiguousPages::new_aligned(
            TARGET_SIZE / scarlet::environment::PAGE_SIZE,
            PAGE_SIZE as usize,
        )
        .ok_or("apple-agx: boot clear target allocation failed")?;
        let target = Record {
            gpu: TARGET_VA,
            cpu: pages.as_vaddr(),
            length: TARGET_SIZE,
        };
        let span = PhysicalSpan {
            address: pages.as_paddr(),
            length: TARGET_SIZE as u64,
        };
        // Own before page-table publication, including every map error path.
        self.boot_owner = Some(pages);
        self.target = Some(target);
        let mapped = unsafe { uat.map_work_lower(TARGET_VA, &[span], Protection::GpuReadWrite) }?;
        if mapped != TARGET_SIZE as u64 {
            return Err("apple-agx: boot target map size mismatch");
        }
        self.mapping = Mapping::Boot;
        let shaders = unsafe {
            self.allocate_record(uat, 5, SHADER_SIZE, resident::RESIDENT_ALIGNMENT as usize)
        }?;
        self.shaders = Some(shaders);
        let bytes = unsafe { core::slice::from_raw_parts_mut(shaders.cpu as *mut u8, SHADER_SIZE) };
        self.programs = Some(
            resident::initialize(
                bytes,
                Config {
                    usc_base: USC_BASE,
                    resident_gpu: shaders.gpu,
                    image: LinearBgra8 {
                        gpu_va: TARGET_VA,
                        width: WIDTH,
                        height: HEIGHT,
                        byte_pitch: PITCH,
                        byte_len: TARGET_SIZE as u64,
                    },
                    clear_rgba_bits: COLOR,
                },
            )
            .map_err(|_| "apple-agx: real shader initialization failed")?,
        );
        // Read-only source: Mesa 335d5698 cmdbuf.xml:380-386. Max X/Y
        // occupy LOW 16 bits; min X/Y are zero, viewport Z is [0, 1].
        bytes[resident::RESIDENT_SIZE..resident::RESIDENT_SIZE + 4]
            .copy_from_slice(&WIDTH.to_le_bytes());
        bytes[resident::RESIDENT_SIZE + 4..resident::RESIDENT_SIZE + 8]
            .copy_from_slice(&HEIGHT.to_le_bytes());
        bytes[resident::RESIDENT_SIZE + 8..resident::RESIDENT_SIZE + 12].fill(0);
        bytes[resident::RESIDENT_SIZE + 12..resident::RESIDENT_SIZE + 16]
            .copy_from_slice(&0x3f80_0000u32.to_le_bytes());
        for heap in &mut self.heaps {
            heap.publish_writes();
        }
        scarlet::arch::clean_dcache_to_poc_range(target.cpu, target.length);
        scarlet::arch::io_wmb();
        self.faulted = false;
        Ok(())
    }

    unsafe fn compiled<'a, T: ClearBacking>(
        &self,
        target: T,
        width: u32,
        height: u32,
    ) -> Result<CompiledClear<'a, T>, &'static str> {
        let shaders = self.shaders.ok_or("apple-agx: missing real shaders")?;
        let programs = self
            .programs
            .ok_or("apple-agx: missing compiled pipelines")?;
        let code = core::array::from_fn(|i| unsafe {
            shaders
                .part(
                    resident::CODE_OFFSETS[i],
                    agx_shader_pack::PROGRAMS[i].code.len(),
                )
                .read()
        });
        let pipelines = [
            (0, agx_shader_pack::Kind::BackgroundClear),
            (2, agx_shader_pack::Kind::EndOfTileStore),
            (1, agx_shader_pack::Kind::BackgroundLoad),
        ]
        .map(|(index, kind)| unsafe {
            shaders
                .part(
                    resident::PIPELINE_OFFSETS[index],
                    resident::pipeline_size(kind),
                )
                .read()
        });
        let descriptors = [unsafe {
            shaders
                .part(
                    resident::TEXTURE_OFFSET,
                    SHADER_SIZE - resident::TEXTURE_OFFSET,
                )
                .read()
        }];
        let program = |p: resident::Pipeline| Program {
            usc: p.usc,
            rsrc_spec: p.rsrc_spec,
        };
        Ok(CompiledClear {
            vertex: None,
            pass: Bgra8Pass {
                width,
                height,
                usc_base: USC_BASE,
                background: program(programs.clear),
                eot: program(programs.eot),
                partial_background: program(programs.load),
                partial_eot: program(programs.eot),
                scissor_array: shaders.gpu + resident::RESIDENT_SIZE as u64,
                depth_bias_array: shaders.gpu + resident::RESIDENT_SIZE as u64 + 16,
                merge_upper_x_bits: agx_shader_pack::merge_upper_bits(width)
                    .map_err(|_| "apple-agx: invalid clear width")?,
                merge_upper_y_bits: agx_shader_pack::merge_upper_bits(height)
                    .map_err(|_| "apple-agx: invalid clear height")?,
                process_empty_tiles: true,
                samplers: programs.sampler_gpu,
                sampler_count: 1,
            },
            pipelines,
            code,
            descriptors,
            target,
        })
    }

    unsafe fn cold_memory<'a>(&'a self) -> ClearMemory<'a> {
        ClearMemory {
            regions: core::array::from_fn(|i| unsafe {
                self.records[i].expect("validated arena").region()
            }),
            tvb_blocks: &self.blocks,
        }
    }
    unsafe fn warm_memory<'a>(&'a self) -> ClearRearmMemory<'a> {
        let record = |id: RegionId| self.records[id as usize].expect("validated arena");
        let queue = |state, ring, stamp| QueueRearm {
            state: unsafe { &*(record(state).cpu as *const RingState) },
            ring: unsafe {
                core::slice::from_raw_parts_mut(
                    record(ring).cpu as *mut Le64,
                    job_graphics::RING_ENTRIES,
                )
            },
            stamp: unsafe { &*(record(stamp).cpu as *const AtomicU32) },
        };
        ClearRearmMemory {
            vertex: queue(
                RegionId::VertexState,
                RegionId::VertexRing,
                RegionId::VertexStamp,
            ),
            fragment: queue(
                RegionId::FragmentState,
                RegionId::FragmentRing,
                RegionId::FragmentStamp,
            ),
            threshold: unsafe { &*(record(RegionId::Threshold).cpu as *const AtomicU64) },
            buffer_counter: unsafe { &*(record(RegionId::BufferCounter).cpu as *const AtomicU32) },
            regions: core::array::from_fn(|i| unsafe {
                record(job_graphics::REARM_REGIONS[i]).region()
            }),
            tvb_blocks: &self.blocks,
        }
    }

    /// # Safety
    /// Drive must observe fresh actual RX flags for BOTH slots, both stamps and
    /// can_checkpoint, and retain/exclude all owners and competing producers.
    pub unsafe fn with_clear<R>(
        &mut self,
        config: ClearConfig,
        action: impl FnOnce(&mut ResidentClear<'_>) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        if self.completed
            || self.faulted
            || self.progress.is_some()
            || self.mapping != Mapping::Boot
            || self.records.iter().any(Option::is_none)
        {
            return Err("apple-agx: incomplete clear storage");
        }
        let target = self.target.ok_or("apple-agx: missing clear target")?;
        let compiled = unsafe {
            self.compiled(
                ClearTarget {
                    gpu: TARGET_VA,
                    bytes: core::slice::from_raw_parts_mut(target.cpu as *mut u8, target.length),
                    row_pitch: PITCH,
                },
                WIDTH,
                HEIGHT,
            )
        }?;
        let mut clear =
            unsafe { job_graphics::prepare_clear(self.cold_memory(), config, compiled) }
                .map_err(|_| "apple-agx: graphics job encoding failed")?;
        let result = match action(&mut clear) {
            Ok(v) if clear.can_checkpoint() => v,
            Ok(_) => {
                clear.fail();
                self.faulted = true;
                return Err("apple-agx: boot clear lacks checkpoint");
            }
            Err(e) => {
                clear.fail();
                self.faulted = true;
                return Err(e);
            }
        };
        let progress = match clear.into_progress() {
            Ok(p) => p,
            Err(mut job) => {
                job.fail();
                self.faulted = true;
                return Err("apple-agx: boot checkpoint changed");
            }
        };
        self.progress = Some(progress);
        self.arena_config = Some(config);
        Ok(result)
    }

    fn same_config(a: ClearConfig, b: ClearConfig) -> bool {
        a.firmware == b.firmware
            && a.vm_slot == b.vm_slot
            && a.vertex_event_slot == b.vertex_event_slot
            && a.fragment_event_slot == b.fragment_event_slot
            && a.buffer_slot == b.buffer_slot
            && a.generation == b.generation
            && a.stats_vertex == b.stats_vertex
            && a.stats_fragment == b.stats_fragment
            && a.core_mask == b.core_mask
    }
    fn validate_spans(target: NativeTarget, spans: &[PhysicalSpan]) -> Result<(), &'static str> {
        let mut length = 0u64;
        for span in spans {
            if span.length == 0
                || (span.address | span.length) & (PAGE_SIZE - 1) != 0
                || span
                    .address
                    .checked_add(span.length)
                    .is_none_or(|end| end > 1 << 40)
            {
                return Err("apple-agx: invalid native physical span");
            }
            length = length
                .checked_add(span.length)
                .ok_or("apple-agx: native span length overflow")?;
        }
        if length != target.length as u64 {
            return Err("apple-agx: native target/spans length mismatch");
        }
        Ok(())
    }

    /// # Safety
    /// Hold the generic backend backing gate and exclusive VM/event leases.
    /// The GpuSubmission owns every physical span through drive AND unmap/TLBI,
    /// including every error. Never release a partially prepared mapping.
    pub unsafe fn prepare_native(
        &mut self,
        uat: &mut Uat,
        target: NativeTarget,
        spans: &[PhysicalSpan],
        config: ClearConfig,
    ) -> Result<(), &'static str> {
        if !self.completed
            || self.faulted
            || self.native.is_some()
            || self.mapping == Mapping::Native
        {
            return Err("apple-agx: native clear storage is not retired/ready");
        }
        target.validate()?;
        Self::validate_spans(target, spans)?;
        if !self
            .arena_config
            .is_some_and(|old| Self::same_config(old, config))
        {
            return Err("apple-agx: cached clear VM/event/config identity changed");
        }
        self.faulted = true; // From here even partial UAT/arena errors quarantine.
        if self.mapping == Mapping::Boot {
            let owner = self
                .boot_owner
                .as_ref()
                .ok_or("apple-agx: missing boot target owner")?;
            unsafe {
                uat.unmap_retired_work(
                    TARGET_VA,
                    &[PhysicalSpan {
                        address: owner.as_paddr(),
                        length: TARGET_SIZE as u64,
                    }],
                    Protection::GpuReadWrite,
                )
            }?;
            self.mapping = Mapping::None;
        }
        unsafe { self.ensure_arena(uat, config.firmware, target.width, target.height) }?;
        // No native pixel BO: this maps the generic submission's actual spans.
        self.native = Some(target);
        self.native_config = Some(config);
        self.native_retired = false;
        let length = unsafe { uat.map_work_lower(TARGET_VA, spans, Protection::GpuReadWrite) }?;
        self.mapping = Mapping::Native;
        if length != target.length as u64 {
            return Err("apple-agx: native map extent mismatch");
        }
        let shaders = self.shaders.ok_or("apple-agx: missing shader slab")?;
        let bytes = unsafe { core::slice::from_raw_parts_mut(shaders.cpu as *mut u8, SHADER_SIZE) };
        resident::rebind_target(
            bytes,
            Config {
                usc_base: USC_BASE,
                resident_gpu: shaders.gpu,
                image: target.image(),
                clear_rgba_bits: target.rgba_bits,
            },
        )
        .map_err(|_| "apple-agx: native shader rebinding failed")?;
        // New scissor values only; depth bias remains the proven zero record.
        bytes[resident::RESIDENT_SIZE..resident::RESIDENT_SIZE + 4]
            .copy_from_slice(&target.width.to_le_bytes());
        bytes[resident::RESIDENT_SIZE + 4..resident::RESIDENT_SIZE + 8]
            .copy_from_slice(&target.height.to_le_bytes());
        bytes[resident::RESIDENT_SIZE + 8..resident::RESIDENT_SIZE + 12].fill(0);
        bytes[resident::RESIDENT_SIZE + 12..resident::RESIDENT_SIZE + 16]
            .copy_from_slice(&0x3f80_0000u32.to_le_bytes());
        for (offset, length) in resident::REBIND_RANGES {
            scarlet::arch::clean_dcache_to_poc_range(shaders.cpu + offset, length);
        }
        scarlet::arch::clean_dcache_to_poc_range(shaders.cpu + resident::RESIDENT_SIZE, 16);
        // Only newly allocated, unpublished slabs are dirty in these heaps.
        for heap in &mut self.heaps {
            heap.publish_writes();
        }
        scarlet::arch::io_wmb();
        self.native_prepared = true;
        self.faulted = false;
        Ok(())
    }

    /// # Safety
    /// Native target preparation and the non-mappable code's generic ownership
    /// have been established under the same exclusive backing gate.
    pub unsafe fn prepare_draw(
        &mut self,
        uat: &mut Uat,
        command: &agx_submit_wire::native::DrawCommand,
        physical: u64,
        allocation: u64,
    ) -> Result<(), &'static str> {
        if self.faulted || !self.native_prepared || self.has_draw {
            return Err("apple-agx: Draw target is not prepared");
        }
        let shaders = self.shaders.ok_or("apple-agx: missing scissor storage")?;
        unsafe {
            self.draw.prepare(
                uat,
                command,
                physical,
                allocation,
                shaders.cpu + resident::RESIDENT_SIZE,
            )
        }?;
        self.has_draw = true;
        Ok(())
    }

    /// # Safety
    /// No UAT lock is held here. Drive observes fresh RX flags for both event
    /// slots, both actual public stamps and can_checkpoint. It publishes/cleans
    /// dirty ranges before RunQueue, excludes competing producers and holds the
    /// generic backing gate. Any error retains the generic image owner.
    pub unsafe fn with_native<R>(
        &mut self,
        action: impl FnOnce(&mut ResidentClear<'_, GpuOnlyTarget>) -> Result<R, &'static str>,
    ) -> Result<R, &'static str> {
        if self.faulted || !self.native_prepared || self.mapping != Mapping::Native {
            return Err("apple-agx: native clear not prepared");
        }
        let target = self.native.ok_or("apple-agx: missing native target")?;
        let config = self
            .native_config
            .ok_or("apple-agx: missing native config")?;
        let progress = self.progress.take();
        self.native_prepared = false;
        self.faulted = true;
        let backing = unsafe {
            GpuOnlyTarget::new(
                GpuRange {
                    address: TARGET_VA,
                    length: target.length,
                },
                target.pitch,
            )
        }
        .map_err(|_| "apple-agx: invalid mapped native target")?;
        let compiled = unsafe { self.compiled(backing, target.width, target.height) }?;
        let draw_reads = if self.has_draw {
            Some(unsafe { self.draw.reads() }?)
        } else {
            None
        };
        let compiled = CompiledClear {
            vertex: draw_reads
                .as_ref()
                .map(|(stream, resources)| job_graphics::CompiledVertex {
                    stream: *stream,
                    resources,
                }),
            ..compiled
        };
        let mut clear = if let Some(progress) = progress {
            unsafe { job_graphics::rearm_clear(self.warm_memory(), progress, compiled) }
        } else {
            unsafe { job_graphics::prepare_clear(self.cold_memory(), config, compiled) }
        }
        .map_err(|_| "apple-agx: native graphics encoding/rearm failed")?;
        let result = match action(&mut clear) {
            Ok(v) if clear.can_checkpoint() => v,
            Ok(_) => {
                clear.fail();
                return Err("apple-agx: native clear lacks checkpoint");
            }
            Err(e) => {
                clear.fail();
                return Err(e);
            }
        };
        let progress = match clear.into_progress() {
            Ok(p) => p,
            Err(mut job) => {
                job.fail();
                return Err("apple-agx: native checkpoint changed");
            }
        };
        self.progress = Some(progress);
        self.native_retired = true;
        self.faulted = false;
        Ok(result)
    }

    /// # Safety
    /// Hold the same backing gate through return. The native driver/closure
    /// already observed fresh RX + both stamps + queue checkpoints. Spans are
    /// the same pinned generic image. Only after successful unmap AND outer-
    /// shareable TLBI completion may the caller complete/drop its submission.
    pub unsafe fn retire_native(
        &mut self,
        uat: &mut Uat,
        spans: &[PhysicalSpan],
    ) -> Result<(), &'static str> {
        if self.faulted
            || !self.native_retired
            || self.progress.is_none()
            || self.mapping != Mapping::Native
        {
            return Err("apple-agx: native image still owned by GPU/firmware");
        }
        let target = self.native.ok_or("apple-agx: missing native mapping")?;
        Self::validate_spans(target, spans)?;
        self.faulted = true;
        unsafe { self.draw.retire_mapping(uat) }?;
        self.has_draw = false;
        unsafe { uat.unmap_retired_work(TARGET_VA, spans, Protection::GpuReadWrite) }?;
        self.mapping = Mapping::None;
        self.native = None;
        self.native_config = None;
        self.native_retired = false;
        self.faulted = false;
        Ok(())
    }

    /// Reject the current native image only with proof that neither workqueue
    /// was published. This is NOT cancellation of submitted work.
    ///
    /// # Safety
    /// Caller holds the backing gate and positively knows no vertex/fragment
    /// RunQueue for this native request was published, including partial pairs.
    /// Prior arena accesses already retired before prepare_native. Keep the
    /// generic backing alive through successful identity-checked unmap/TLBI;
    /// retain it on every error. Never invoke this after any queue publication.
    pub unsafe fn abort_native_unstarted(
        &mut self,
        uat: &mut Uat,
        spans: &[PhysicalSpan],
    ) -> Result<(), &'static str> {
        let history_poisoned = self.faulted;
        unsafe { self.draw.retire_mapping(uat) }?;
        self.has_draw = false;
        if self.mapping == Mapping::Native {
            let target = self
                .native
                .ok_or("apple-agx: missing unstarted native mapping")?;
            Self::validate_spans(target, spans)?;
            self.faulted = true;
            unsafe { uat.unmap_retired_work(TARGET_VA, spans, Protection::GpuReadWrite) }?;
            self.mapping = Mapping::None;
        }
        // Boot mapping belongs to the retained boot-test owner; None has no
        // native DMA PTEs. Neither case authorizes removing that boot mapping.
        self.native = None;
        self.native_config = None;
        self.native_prepared = false;
        self.native_retired = false;
        self.faulted = history_poisoned;
        Ok(())
    }

    /// # Safety
    /// Both real jobs/checkpoints have retired. No CPU/GPU writer races readback.
    pub unsafe fn verify(&mut self) -> Result<(), &'static str> {
        if self.faulted || self.progress.is_none() || self.mapping != Mapping::Boot {
            return Err("apple-agx: boot target is not retired");
        }
        let target = self
            .target
            .ok_or("apple-agx: missing completed clear target")?;
        scarlet::arch::invalidate_dcache_to_poc_range(target.cpu, target.length);
        let bytes = unsafe { core::slice::from_raw_parts(target.cpu as *const u8, target.length) };
        for y in 0..HEIGHT as usize {
            for x in 0..WIDTH as usize {
                let offset = y * PITCH as usize + x * 4;
                if bytes[offset..offset + 4] != [255, 0, 255, 255] {
                    scarlet::println!(
                        "[apple-agx] clear mismatch ({},{}): actual={:02x?} expected=ff00ffff target-gpu={:#x} target-cpu={:#x}",
                        x,
                        y,
                        &bytes[offset..offset + 4],
                        target.gpu,
                        target.cpu
                    );
                    return Err("apple-agx: GPU clear pixel mismatch");
                }
            }
            if bytes[y * PITCH as usize + WIDTH as usize * 4..(y + 1) * PITCH as usize]
                .iter()
                .any(|b| *b != 0)
            {
                return Err("apple-agx: GPU clear modified row padding");
            }
        }
        if bytes[HEIGHT as usize * PITCH as usize..]
            .iter()
            .any(|b| *b != 0)
        {
            return Err("apple-agx: GPU clear modified allocation tail");
        }
        self.completed = true;
        Ok(())
    }
}
