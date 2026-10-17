// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Resident M1 BGRA8 clear: InitBuffer/vertex and barrier/fragment queues.
//! Derived from AsahiLinux/linux 94fb23346d522edf53722357c426a3e58030beea,
//! queue/render.rs, buffer.rs and workqueue.rs. No CPU image writes, shader
//! substitution, allocation, resource-payload copy or firmware channel access.
use crate::workqueue::{QueueProgress, RetiredBatch, WorkQueue};
use agx_submit_wire::{
    Error, Firmware, GpuRange, Le64, Stamp, address, buffer,
    compute::Submission,
    graphics::{self, Bgra8Pass, Program, Scene, Tiling},
    microsequence::{self, Attachment, Event},
    queue::{self, Pipe, RingState, RunQueue},
};
use core::{
    marker::PhantomData,
    sync::atomic::{AtomicU32, AtomicU64, Ordering},
};

pub const REGION_COUNT: usize = 38;
pub const RING_ENTRIES: usize = 4;
pub const VDM_SIZE: usize = 32;
/// Actual VDM packet plus Mesa's 0x800-byte stream-overread allowance, rounded
/// to a UAT page. Allocate from an existing slab, not a new owner per packet.
pub const VDM_RESIDENT_SIZE: usize = 0x4000;

/// Exact ordering of ClearMemory::regions and Requirements::regions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(usize)]
pub enum RegionId {
    VertexInfo,
    VertexScratch,
    VertexState,
    VertexRing,
    VertexStamp,
    VertexFwStamp,
    VertexJob,
    VertexMicrosequence,
    FragmentInfo,
    FragmentScratch,
    FragmentState,
    FragmentRing,
    FragmentStamp,
    FragmentFwStamp,
    FragmentJob,
    FragmentMicrosequence,
    Context,
    NotifierList,
    Notifier,
    Threshold,
    Timestamps,
    BufferInfo,
    PageList,
    BlockList,
    BlockControl,
    BufferCounter,
    BufferStats,
    BufferScene,
    SceneUser,
    KernelBuffer,
    InitBuffer,
    Tilemap,
    Heapmeta,
    Preemption,
    Tpc,
    AuxFramebuffer,
    FragmentBarrier,
    Vdm,
}

/// UAT permission intent, matching the pinned Asahi allocators. Upper-half
/// firmware addresses are visible from both queues in the same VM slot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MemoryUse {
    FirmwarePrivate,
    FirmwareShared,
    FirmwareWriteGpuReadPrivate,
    GpuShared,
    FirmwareGpuPrivate,
}
#[derive(Clone, Copy, Debug)]
pub struct Requirement {
    pub size: usize,
    pub alignment: usize,
    pub usage: MemoryUse,
}
#[derive(Clone, Copy, Debug)]
pub struct Requirements {
    pub regions: [Requirement; REGION_COUNT],
    pub tiling: Tiling,
    /// Each block is 128KiB, with a 32KiB-aligned lower-half GPU VA. All blocks
    /// must be resident before prepare_clear; physical contiguity is not needed.
    pub tvb_blocks: usize,
}
/// Size every arena slice before allocating/mapping. All slices start zeroed;
/// PMM/slab initialization supplies the zeros, not this per-job builder.
pub fn requirements(f: Firmware, width: u32, height: u32) -> Result<Requirements, Error> {
    use MemoryUse::*;
    let t = Tiling::new(width, height)?;
    let blocks = t.min_tvb_blocks;
    let r = |size, usage| Requirement {
        size,
        alignment: 64,
        usage,
    };
    Ok(Requirements {
        tiling: t,
        tvb_blocks: blocks,
        regions: [
            r(queue::info_size(f), FirmwarePrivate),
            r(queue::GPU_SCRATCH_SIZE, FirmwarePrivate),
            r(queue::STATE_SIZE, FirmwareShared),
            r(RING_ENTRIES * 8, FirmwareShared),
            r(4, FirmwareShared),
            r(4, FirmwarePrivate),
            r(graphics::vertex_job_size(f), FirmwareWriteGpuReadPrivate),
            r(microsequence::vertex_size(f), FirmwarePrivate),
            r(queue::info_size(f), FirmwarePrivate),
            r(queue::GPU_SCRATCH_SIZE, FirmwarePrivate),
            r(queue::STATE_SIZE, FirmwareShared),
            r(RING_ENTRIES * 8, FirmwareShared),
            r(4, FirmwareShared),
            r(4, FirmwarePrivate),
            r(graphics::fragment_job_size(f), FirmwareWriteGpuReadPrivate),
            r(microsequence::fragment_size(f), FirmwarePrivate),
            r(queue::CONTEXT_SIZE, FirmwarePrivate),
            r(queue::NOTIFIER_LIST_SIZE, FirmwareShared),
            r(queue::notifier_size(f), FirmwareShared),
            r(8, FirmwareShared),
            r(32, FirmwareShared),
            r(buffer::info_size(f), FirmwarePrivate),
            r(blocks * 16, FirmwareGpuPrivate),
            r(blocks * 8, FirmwareGpuPrivate),
            r(buffer::CONTROL_SIZE, FirmwareShared),
            r(buffer::COUNTER_SIZE, FirmwareShared),
            r(buffer::STATS_SIZE, FirmwareShared),
            // Scene must be shared: firmware does not reliably DC CIVAC it before
            // speculative reads (Asahi buffer.rs:640-646).
            r(buffer::scene_size(f), FirmwareShared),
            r(0x80, GpuShared),
            r(0x40, FirmwarePrivate),
            r(buffer::INIT_COMMAND_SIZE, FirmwarePrivate),
            r(t.tilemap_size, GpuShared),
            r(0x200, GpuShared),
            r(graphics::VERTEX_PREEMPT_SIZE, GpuShared),
            // Asahi Buffer::new_scene rounds TPC storage to a UAT page, even
            // though RunVertex.tpc_size reports the unrounded used length.
            r(t.tpc_size.div_ceil(0x4000) * 0x4000, FirmwareGpuPrivate),
            r(graphics::AUX_FB_SIZE, GpuShared),
            r(0x40, FirmwarePrivate),
            r(VDM_RESIDENT_SIZE, GpuShared),
        ],
    })
}

pub struct Region<'a> {
    pub gpu: u64,
    pub bytes: &'a mut [u8],
}
pub struct ClearMemory<'a> {
    pub regions: [Region<'a>; REGION_COUNT],
    /// Lower-half GPU virtual block addresses in ascending, nonoverlapping
    /// order. Ordering permits linear validation without temporary allocations.
    pub tvb_blocks: &'a [u64],
}
/// Immutable resident USC packet, compiled code or descriptor storage. The
/// slice keeps its real owner borrowed through retirement; never clone payloads.
#[derive(Clone, Copy)]
pub struct ResidentRead<'a> {
    pub gpu: u64,
    pub bytes: &'a [u8],
}
impl ResidentRead<'_> {
    fn range(self) -> GpuRange {
        GpuRange {
            address: self.gpu,
            length: self.bytes.len(),
        }
    }
}
pub struct ClearTarget<'a> {
    pub gpu: u64,
    pub bytes: &'a mut [u8],
    pub row_pitch: u32,
}
mod target_sealed {
    pub trait Sealed {}
}
/// Target metadata; GPU-only backing never manufactures a CPU span.
pub trait ClearBacking: target_sealed::Sealed {
    fn range(&self) -> GpuRange;
    fn row_pitch(&self) -> u32;
    fn cpu_range(&self) -> Option<(usize, usize)>;
}
impl target_sealed::Sealed for ClearTarget<'_> {}
impl ClearBacking for ClearTarget<'_> {
    fn range(&self) -> GpuRange {
        GpuRange {
            address: self.gpu,
            length: self.bytes.len(),
        }
    }
    fn row_pitch(&self) -> u32 {
        self.row_pitch
    }
    fn cpu_range(&self) -> Option<(usize, usize)> {
        Some((self.bytes.as_ptr() as usize, self.bytes.len()))
    }
}
pub struct GpuOnlyTarget {
    range: GpuRange,
    row_pitch: u32,
}
impl GpuOnlyTarget {
    /// # Safety
    /// Parent retains the actual image capability/backing owners and every
    /// mapped physical segment in GpuSubmission through BOTH stamps, fault
    /// recovery and mapping retirement. This GPU range really maps that image
    /// in this VM; hold the shared backend gate throughout its use.
    pub unsafe fn new(range: GpuRange, row_pitch: u32) -> Result<Self, Error> {
        range.validate(256)?;
        if range.address >= 1 << 39 || row_pitch == 0 || row_pitch & 15 != 0 {
            return Err(Error::InvalidValue);
        }
        Ok(Self { range, row_pitch })
    }
}
impl target_sealed::Sealed for GpuOnlyTarget {}
impl ClearBacking for GpuOnlyTarget {
    fn range(&self) -> GpuRange {
        self.range
    }
    fn row_pitch(&self) -> u32 {
        self.row_pitch
    }
    fn cpu_range(&self) -> Option<(usize, usize)> {
        None
    }
}
/// Actual compiler-produced pipelines, code and descriptors in final resident
/// storage. Pipeline order is clear-background, EOT/store, partial-reload.
/// pass.partial_eot must reuse EOT. One linear BGRA8 target, no depth/stencil,
/// multisampling or array layers. An optional actual compiler-backed vertex
/// stream adds primitives to the same render pass after its background clear.
pub struct CompiledClear<'a, T = ClearTarget<'a>> {
    pub pass: Bgra8Pass,
    pub pipelines: [ResidentRead<'a>; 3],
    /// Own only metadata records; referenced resident bytes are never copied.
    pub code: [ResidentRead<'a>; 3],
    /// One preallocated descriptor slab includes uniform/PBE/texture/sampler
    /// and scissor/depth-bias records. Its owner remains borrowed with the job.
    pub descriptors: [ResidentRead<'a>; 1],
    pub target: T,
    pub vertex: Option<CompiledVertex<'a>>,
}
/// Kernel-encoded primitive stream and its actual resident compiler resources.
/// The parent owns all underlying mappings through retirement, including the
/// stream-overread allowance. This is never an unvalidated userspace VDM blob.
pub struct CompiledVertex<'a> {
    pub stream: ResidentRead<'a>,
    pub resources: &'a [ResidentRead<'a>],
}
impl<T> CompiledClear<'_, T> {
    fn inputs(&self) -> impl Iterator<Item = &ResidentRead<'_>> {
        self.pipelines
            .iter()
            .chain(self.code.iter())
            .chain(self.descriptors.iter())
            .chain(
                self.vertex
                    .iter()
                    .flat_map(|v| core::iter::once(&v.stream).chain(v.resources.iter())),
            )
    }
}
#[derive(Clone, Copy, Debug)]
pub struct ClearConfig {
    pub firmware: Firmware,
    pub vm_slot: u32,
    pub vertex_event_slot: u32,
    pub fragment_event_slot: u32,
    pub buffer_slot: u32,
    pub generation: u32,
    pub stats_vertex: u64,
    pub stats_fragment: u64,
    /// Real M1 GPU identification, including any fused-off cores.
    pub core_mask: u32,
}
pub struct ClearSubmission {
    /// Send fragment first, then vertex, matching m1n1 agx/render.py::run.
    /// Both pipe slots must be reserved before either queue is published.
    pub fragment: RunQueue,
    pub vertex: RunQueue,
}
#[derive(Debug)]
pub struct RetiredClear {
    pub vertex: RetiredBatch,
    pub fragment: RetiredBatch,
}
#[derive(Clone, Copy)]
struct Binding {
    gpu: u64,
    cpu: usize,
    size: usize,
}
struct ClearLayout {
    config: ClearConfig,
    bindings: [Binding; REGION_COUNT],
    target: u64,
    blocks_cpu: usize,
    blocks_len: usize,
    sequence: u64,
    counter: u64,
    threshold: u64,
    buffer_count: u32,
}
/// Unique, non-cloneable producer history. Contains no resident references.
/// Its external arena, TVB, queue/event leases and mapping owners must remain
/// allocated while this exists, including after errors. This is not completion.
pub struct ClearProgress {
    vertex: QueueProgress,
    fragment: QueueProgress,
    layout: ClearLayout,
}
impl ClearProgress {
    pub fn next_stamps(&self) -> [Stamp; 2] {
        [self.vertex.next_stamp(), self.fragment.next_stamp()]
    }
}
/// Re-encoded records, in this exact order. Other regions are never borrowed
/// mutably or initialized again. GPU scratch/scene contents are reset after positive retirement, matching Asahi new_scene. No image
/// backing is read, copied or filled by this builder.
pub const REARM_REGIONS: [RegionId; 12] = [
    RegionId::VertexJob,
    RegionId::VertexMicrosequence,
    RegionId::FragmentJob,
    RegionId::FragmentMicrosequence,
    RegionId::FragmentBarrier,
    RegionId::BufferScene,
    RegionId::SceneUser,
    RegionId::Tilemap,
    RegionId::Heapmeta,
    RegionId::Preemption,
    RegionId::AuxFramebuffer,
    RegionId::Timestamps,
];
pub struct QueueRearm<'a> {
    pub state: &'a RingState,
    pub ring: &'a mut [Le64],
    pub stamp: &'a AtomicU32,
}
pub struct ClearRearmMemory<'a> {
    pub vertex: QueueRearm<'a>,
    pub fragment: QueueRearm<'a>,
    pub threshold: &'a AtomicU64,
    pub buffer_counter: &'a AtomicU32,
    pub regions: [Region<'a>; REARM_REGIONS.len()],
    pub tvb_blocks: &'a [u64],
}
pub struct ResidentClear<'a, T = ClearTarget<'a>> {
    vertex: WorkQueue<'a>,
    fragment: WorkQueue<'a>,
    commands: [u64; 4],
    dirty: [(usize, usize); REGION_COUNT],
    dirty_count: usize,
    layout: ClearLayout,
    values: [Stamp; 2],
    vertex_start: usize,
    submitted: bool,
    vertex_retired: Option<RetiredBatch>,
    fragment_retired: Option<RetiredBatch>,
    completed: bool,
    // Retain actual immutable shader/descriptor CPU borrows and mutable output
    // ownership, not just copies of raw GPU addresses.
    _compiled: CompiledClear<'a, T>,
    _blocks: &'a [u64],
    _arena: PhantomData<&'a mut [u8]>,
}
impl<T> ResidentClear<'_, T> {
    pub fn dirty_ranges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.dirty[..self.dirty_count].iter().copied()
    }
    pub const fn expected_stamp(&self) -> Stamp {
        self.values[0]
    }
    pub const fn expected_stamps(&self) -> [Stamp; 2] {
        self.values
    }
    /// This is stricter than pixel retirement: wait for both complete stamps
    /// and both FW ring cursors to reach their submitted ends. It neither
    /// authenticates RX delivery nor asserts that the whole firmware is idle;
    /// rearm_clear additionally requires fresh notifications for BOTH slots.
    pub fn can_checkpoint(&self) -> bool {
        self.completed && self.vertex.can_checkpoint() && self.fragment.can_checkpoint()
    }
    /// End resident borrows after real retirement. A rejected checkpoint keeps
    /// the entire original job and its ownership history, without allocation.
    #[allow(clippy::result_large_err)]
    pub fn into_progress(self) -> Result<ClearProgress, Self> {
        if !self.can_checkpoint() {
            return Err(self);
        }
        let vertex = match self.vertex.into_progress() {
            Ok(v) => v,
            Err(_) => unreachable!("exclusive retired producer"),
        };
        let fragment = match self.fragment.into_progress() {
            Ok(v) => v,
            Err(_) => unreachable!("exclusive retired producer"),
        };
        Ok(ClearProgress {
            vertex,
            fragment,
            layout: self.layout,
        })
    }
    /// # Safety
    /// Both firmware Pipe slots are reserved, all dirty ranges and preexisting
    /// shader/descriptor/TVB mappings are published, and the backend's global
    /// backing gate is held through BOTH real CPU stamps. Retain every owner on
    /// failure too. Returned records still require real Pipe publication and
    /// doorbells; this function neither sends them nor reports GPU completion.
    pub unsafe fn publish(&mut self) -> Result<ClearSubmission, Error> {
        if self.submitted {
            return Err(Error::InvalidValue);
        }
        self.submitted = true;
        let fragment = match self.fragment.publish(&self.commands[2..]) {
            Ok(run) => run,
            Err(error) => {
                self.fail();
                return Err(error);
            }
        };
        let vertex = match self.vertex.publish(&self.commands[self.vertex_start..2]) {
            Ok(run) => run,
            Err(error) => {
                self.fail();
                return Err(error);
            }
        };
        Ok(ClearSubmission { fragment, vertex })
    }
    /// A notification bit, firmware command dequeue or one pipe's stamp is
    /// insufficient. Only BOTH shared CPU stamps retire this clear's resources.
    pub fn poll(&mut self) -> Result<Option<RetiredClear>, Error> {
        if !self.submitted || self.completed {
            return Ok(None);
        }
        if self.vertex_retired.is_none() {
            match self.vertex.poll_retired() {
                Ok(v) => self.vertex_retired = v,
                Err(e) => {
                    self.fail();
                    return Err(e);
                }
            }
        }
        if self.fragment_retired.is_none() {
            match self.fragment.poll_retired() {
                Ok(v) => self.fragment_retired = v,
                Err(e) => {
                    self.fail();
                    return Err(e);
                }
            }
        }
        if self.vertex_retired.is_some() && self.fragment_retired.is_some() {
            self.completed = true;
            Ok(Some(RetiredClear {
                vertex: self.vertex_retired.take().unwrap(),
                fragment: self.fragment_retired.take().unwrap(),
            }))
        } else {
            Ok(None)
        }
    }
    /// Timeouts, send errors and GrowTVB/recovery paths retain the entire owner;
    /// never treat a partially submitted clear as cancelled or free its arena.
    pub fn fail(&mut self) {
        self.vertex.mark_faulted();
        self.fragment.mark_faulted();
    }
}

fn normal(address: u64) -> u64 {
    address & ((1 << 40) - 1)
}
fn overlaps(a: u64, alen: usize, b: u64, blen: usize) -> bool {
    let a = normal(a);
    let b = normal(b);
    a < b + blen as u64 && b < a + alen as u64
}
fn program(p: Program, region: ResidentRead<'_>, base: u64) -> Result<(), Error> {
    region.range().validate(64)?;
    let offset = region.gpu.checked_sub(base).ok_or(Error::InvalidAddress)?;
    if offset > u32::MAX as u64
        || offset
            .checked_add(region.bytes.len() as u64)
            .is_none_or(|end| end > 1 << 32)
        || p.usc != (offset as u32 | 4)
    {
        return Err(Error::InvalidValue);
    }
    Ok(())
}

fn validate<T: ClearBacking>(
    bindings: &[Binding; REGION_COUNT],
    blocks: &[u64],
    c: ClearConfig,
    compiled: &CompiledClear<'_, T>,
) -> Result<Requirements, Error> {
    let pass = compiled.pass;
    let mut req = requirements(c.firmware, pass.width, pass.height)?;
    pass.tiling()?;
    if c.vm_slot >= 64
        || c.vertex_event_slot >= 128
        || c.fragment_event_slot >= 128
        || c.vertex_event_slot == c.fragment_event_slot
        || c.buffer_slot >= 127
        || c.core_mask == 0
        || c.core_mask & !0xff != 0
        || !pass.process_empty_tiles
        || pass.partial_eot.usc != pass.eot.usc
        || pass.partial_eot.rsrc_spec != pass.eot.rsrc_spec
        || blocks.len() < req.tvb_blocks
        || blocks.len() > 0x10000
    {
        return Err(Error::InvalidValue);
    }
    // BufferInfo describes the resident TVB pool, not this pass's minimum.
    req.tvb_blocks = blocks.len();
    req.regions[RegionId::PageList as usize].size = blocks.len() * 16;
    req.regions[RegionId::BlockList as usize].size = blocks.len() * 8;
    for p in [c.stats_vertex, c.stats_fragment] {
        address(p, 4)?;
    }
    for (binding, region) in [pass.background, pass.eot, pass.partial_background]
        .into_iter()
        .zip(compiled.pipelines)
    {
        program(binding, region, pass.usc_base)?;
    }
    let target = compiled.target.range();
    target.validate(256)?;
    let target_size = u64::from(compiled.target.row_pitch())
        .checked_mul(u64::from(pass.height))
        .ok_or(Error::InvalidValue)?;
    if target.address >= 1 << 39
        || compiled.target.row_pitch() & 15 != 0
        || u64::from(compiled.target.row_pitch()) < u64::from(pass.width) * 4
        || target_size > target.length as u64
        || target.length.div_ceil(128) > u32::MAX as usize
    {
        return Err(Error::InvalidValue);
    }
    for r in compiled.code.iter().chain(compiled.descriptors.iter()) {
        r.range().validate(4)?;
        if r.gpu >= 1 << 39 || overlaps(r.gpu, r.bytes.len(), target.address, target.length) {
            return Err(Error::InvalidAddress);
        }
    }
    for r in compiled.pipelines {
        if overlaps(r.gpu, r.bytes.len(), target.address, target.length) {
            return Err(Error::InvalidValue);
        }
    }
    for r in compiled.code {
        r.range().validate(128)?;
        if r.gpu < pass.usc_base
            || r.gpu
                .checked_add(r.bytes.len() as u64)
                .is_none_or(|end| end > pass.usc_base + (1 << 32))
        {
            return Err(Error::InvalidAddress);
        }
    }
    if let Some(vertex) = &compiled.vertex {
        if vertex.resources.is_empty()
            || vertex.resources.len() > 16
            || vertex.stream.bytes.len() < VDM_SIZE
            || vertex.stream.bytes.len() > VDM_RESIDENT_SIZE
        {
            return Err(Error::InvalidValue);
        }
        for input in core::iter::once(&vertex.stream).chain(vertex.resources.iter()) {
            input.range().validate(4)?;
            if input.gpu >= 1 << 39
                || overlaps(input.gpu, input.bytes.len(), target.address, target.length)
            {
                return Err(Error::InvalidAddress);
            }
        }
    }
    // Every borrowed pipeline/descriptor must remain outside the output and
    // mutable arena. Same-address aliases in canonical/44-bit form are rejected.
    for (i, (region, r)) in bindings.iter().zip(req.regions).enumerate() {
        if region.size < r.size {
            return Err(Error::BufferTooSmall);
        }
        if region.cpu & (r.alignment - 1) != 0 {
            return Err(Error::InvalidAddress);
        }
        GpuRange {
            address: region.gpu,
            length: region.size,
        }
        .validate(r.alignment as u64)?;
        if matches!(
            r.usage,
            MemoryUse::GpuShared | MemoryUse::FirmwareGpuPrivate
        ) && region.gpu >= 1 << 39
        {
            return Err(Error::InvalidAddress);
        }
        if overlaps(region.gpu, region.size, target.address, target.length) {
            return Err(Error::InvalidValue);
        }
        let cpu = region.cpu;
        if let Some((output, length)) = compiled.target.cpu_range()
            && cpu < output + length
            && output < cpu + region.size
        {
            return Err(Error::InvalidValue);
        }
        for other in bindings.iter().take(i) {
            let osize = other.size;
            if overlaps(region.gpu, region.size, other.gpu, osize) {
                return Err(Error::InvalidValue);
            }
            let other = other.cpu;
            if cpu < other + osize && other < cpu + region.size {
                return Err(Error::InvalidValue);
            }
        }
        for input in compiled.inputs() {
            let other = input.bytes.as_ptr() as usize;
            if overlaps(region.gpu, region.size, input.gpu, input.bytes.len())
                || cpu < other + input.bytes.len() && other < cpu + region.size
            {
                return Err(Error::InvalidValue);
            }
        }
    }
    let descriptor_contains = |gpu: u64, bytes: usize| {
        compiled.descriptors.iter().any(|r| {
            gpu >= r.gpu
                && gpu
                    .checked_add(bytes as u64)
                    .is_some_and(|end| end <= r.gpu + r.bytes.len() as u64)
        })
    };
    if !descriptor_contains(pass.scissor_array, 16)
        || !descriptor_contains(pass.depth_bias_array, 12)
        || (pass.samplers != 0 && !descriptor_contains(pass.samplers, 8))
    {
        return Err(Error::InvalidValue);
    }
    let mut previous_end = 0;
    for block in blocks {
        GpuRange {
            address: *block,
            length: buffer::TVB_BLOCK_SIZE,
        }
        .validate(buffer::TVB_PAGE_SIZE as u64)?;
        if *block >= 1 << 39 || *block < previous_end {
            return Err(Error::InvalidAddress);
        }
        previous_end = *block + buffer::TVB_BLOCK_SIZE as u64;
        if overlaps(
            *block,
            buffer::TVB_BLOCK_SIZE,
            target.address,
            target.length,
        ) {
            return Err(Error::InvalidValue);
        }
        for region in bindings {
            if overlaps(*block, buffer::TVB_BLOCK_SIZE, region.gpu, region.size) {
                return Err(Error::InvalidValue);
            }
        }
        for input in compiled.inputs() {
            if overlaps(*block, buffer::TVB_BLOCK_SIZE, input.gpu, input.bytes.len()) {
                return Err(Error::InvalidValue);
            }
        }
    }
    Ok(req)
}

/// Build one fresh clear directly in the caller's preallocated arena. Repeated
/// submissions use rearm_clear after positive retirement; queue/scene memory
/// must not be reset or reused under a running firmware instance merely because
/// a timer expired. No allocation or copying of shader/image payloads occurs.
///
/// # Safety
/// All slices really map the stated GPU addresses with requirements()'s access
/// intent in config.vm_slot, are initially zero, and are disjoint. Shader and
/// descriptor storage is immutable and was produced/validated by the native
/// compiler for this exact target layout and clear color. Code ranges describe
/// actual executable AGX code, never placeholders. USC spans a dedicated 4GiB
/// lower-half window. Slot leases, PMM/UAT owners, compiled inputs and output
/// remain resident through both stamps and any required FW cache/TLB retirement;
/// failures after publication must retain them until hardware quiescence.
pub unsafe fn prepare_clear<'a, T: ClearBacking>(
    m: ClearMemory<'a>,
    c: ClearConfig,
    compiled: CompiledClear<'a, T>,
) -> Result<ResidentClear<'a, T>, Error> {
    use RegionId::*;
    let bindings = core::array::from_fn(|i| Binding {
        gpu: m.regions[i].gpu,
        cpu: m.regions[i].bytes.as_ptr() as usize,
        size: m.regions[i].bytes.len(),
    });
    let req = validate(&bindings, m.tvb_blocks, c, &compiled)?;
    let f = c.firmware;
    let pass = compiled.pass;
    let target = compiled.target.range();
    let layout = ClearLayout {
        config: c,
        bindings,
        target: target.address,
        blocks_cpu: m.tvb_blocks.as_ptr() as usize,
        blocks_len: m.tvb_blocks.len(),
        sequence: 0,
        counter: 0,
        threshold: 2,
        buffer_count: 1,
    };
    let dirty =
        core::array::from_fn(|i| (m.regions[i].bytes.as_ptr() as usize, req.regions[i].size));
    let a = |id: RegionId| m.regions[id as usize].gpu;
    let value = Stamp::new(0x100)?;
    let event = |info, fw_stamp, stats| Event {
        queue: info,
        stats,
        vm_slot: c.vm_slot,
        generation: c.generation,
        sequence: 0,
        uuid: 0,
        counter: 0,
        fw_stamp,
        value,
        notifier_buffer: a(Notifier) + 0xa8,
    };
    let vertex = Submission {
        job: a(VertexJob),
        microsequence: a(VertexMicrosequence),
        notifier: a(Notifier),
        event: event(a(VertexInfo), a(VertexFwStamp), c.stats_vertex),
        stamp: a(VertexStamp),
        event_slot: c.vertex_event_slot,
        client_sequence: c.generation as u8,
        flush_stamps: true,
    };
    let fragment = Submission {
        job: a(FragmentJob),
        microsequence: a(FragmentMicrosequence),
        notifier: a(Notifier),
        event: event(a(FragmentInfo), a(FragmentFwStamp), c.stats_fragment),
        stamp: a(FragmentStamp),
        event_slot: c.fragment_event_slot,
        client_sequence: c.generation as u8,
        flush_stamps: true,
    };
    let range = |id: RegionId| GpuRange {
        address: a(id),
        length: req.regions[id as usize].size,
    };
    let scene = Scene {
        buffer: a(BufferInfo),
        scene: a(BufferScene),
        slot: c.buffer_slot,
        kernel_buffer: range(KernelBuffer),
        tilemap: range(Tilemap),
        heapmeta: range(Heapmeta),
        preemption: range(Preemption),
        tpc: range(Tpc),
        aux_fb: range(AuxFramebuffer),
        timestamps: range(Timestamps),
        core_mask: c.core_mask,
    };
    let buffer_addresses = buffer::Addresses {
        info: a(BufferInfo),
        pages: a(PageList),
        blocks: a(BlockList),
        control: a(BlockControl),
        counter: a(BufferCounter),
        stats: a(BufferStats),
    };
    let queue_addresses = |info_state, ring, scratch| queue::QueueAddresses {
        state: info_state,
        ring,
        notifier_list: a(NotifierList),
        gpu_scratch: scratch,
        context: a(Context),
    };
    let vqueue = queue_addresses(a(VertexState), a(VertexRing), a(VertexScratch));
    let fqueue = queue_addresses(a(FragmentState), a(FragmentRing), a(FragmentScratch));
    let commands = [
        a(InitBuffer),
        a(VertexJob),
        a(FragmentBarrier),
        a(FragmentJob),
    ];
    let vdm = compiled
        .vertex
        .as_ref()
        .map_or(range(Vdm), |v| v.stream.range());
    let scene_user = a(SceneUser);
    let stats = a(BufferStats);
    let threshold = a(Threshold);
    // All shader, mapping, extent and overlap checks precede the first write.
    let [
        v_info,
        _v_scratch,
        v_state,
        v_ring,
        v_stamp,
        _v_fw_stamp,
        v_job,
        v_micro,
        f_info,
        _f_scratch,
        f_state,
        f_ring,
        f_stamp,
        _f_fw_stamp,
        f_job,
        f_micro,
        context,
        notifier_list,
        notifier,
        threshold_memory,
        _timestamps,
        buffer_info,
        page_list,
        block_list,
        block_control,
        buffer_counter,
        buffer_stats,
        buffer_scene,
        _scene_user,
        _kernel_buffer,
        init_buffer,
        _tilemap,
        _heapmeta,
        _preemption,
        _tpc,
        _aux_fb,
        barrier,
        vdm_memory,
    ] = m.regions;
    let attachment = [Attachment { range: target }];
    graphics::encode_vertex(
        v_job.bytes,
        v_micro.bytes,
        f,
        vertex,
        pass,
        scene,
        GpuRange {
            address: vdm.address,
            length: vdm.length,
        },
        c.fragment_event_slot,
        value,
        &[],
    )?;
    graphics::encode_fragment(
        f_job.bytes,
        f_micro.bytes,
        f,
        fragment,
        pass,
        scene,
        &attachment,
    )?;
    microsequence::encode_barrier(
        barrier.bytes,
        vertex.event.fw_stamp,
        value,
        c.vertex_event_slot,
        value,
        0,
    )?;
    buffer::initialize(
        buffer::Storage {
            info: buffer_info.bytes,
            pages: page_list.bytes,
            blocks: block_list.bytes,
            control: block_control.bytes,
            counter: buffer_counter.bytes,
            stats: buffer_stats.bytes,
        },
        f,
        buffer_addresses,
        req.tvb_blocks as u32,
        req.tvb_blocks as u32,
        m.tvb_blocks,
    )?;
    buffer::initialize_scene(buffer_scene.bytes, f, scene_user, stats)?;
    buffer::encode_init(
        init_buffer.bytes,
        c.vm_slot,
        c.buffer_slot,
        req.tvb_blocks as u32,
        scene.buffer,
        value,
    )?;
    // One scene use, one vertex event and one fragment event. Neither the
    // InitBuffer nor the inter-pipe barrier contributes another stamp event.
    buffer_counter.bytes[..4].copy_from_slice(&1u32.to_le_bytes());
    queue::encode_info(v_info.bytes, f, vqueue, c.generation, 0)?;
    queue::encode_info(f_info.bytes, f, fqueue, c.generation, 0)?;
    queue::initialize_state(v_state.bytes, RING_ENTRIES as u32)?;
    queue::initialize_state(f_state.bytes, RING_ENTRIES as u32)?;
    queue::initialize_context(context.bytes)?;
    // Empty-list last_head is the list's own GPU VA, not a null pointer.
    // Both queues share this list (m1n1 agx/render.py Job group setup).
    queue::initialize_notifier_list(notifier_list.bytes, notifier_list.gpu)?;
    queue::initialize_notifier(notifier.bytes, f, threshold, c.generation)?;
    threshold_memory.bytes[..8].copy_from_slice(&2u64.to_le_bytes());
    // Mesa cmdbuf.xml at 335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb:
    // VDM Stream Terminate is 32 bytes; enum value 6 occupies bits 29..31.
    vdm_memory.bytes[..VDM_SIZE].fill(0);
    vdm_memory.bytes[..4].copy_from_slice(&0xc000_0000u32.to_le_bytes());
    // SAFETY: caller supplies actual coherent resident mappings; preflight
    // validated bounds/alignment/disjointness, initial rings and stamps are zero.
    let make_queue = |state: Region<'a>, ring: Region<'a>, stamp: Region<'a>, info, pipe, slot| unsafe {
        WorkQueue::new(
            &*state.bytes.as_ptr().cast::<RingState>(),
            core::slice::from_raw_parts_mut(ring.bytes.as_mut_ptr().cast::<Le64>(), RING_ENTRIES),
            &*stamp.bytes.as_ptr().cast::<AtomicU32>(),
            info,
            pipe,
            slot,
        )
    };
    let vertex_queue = make_queue(
        v_state,
        v_ring,
        v_stamp,
        vertex.event.queue,
        Pipe::Vertex,
        c.vertex_event_slot,
    )?;
    let fragment_queue = make_queue(
        f_state,
        f_ring,
        f_stamp,
        fragment.event.queue,
        Pipe::Fragment,
        c.fragment_event_slot,
    )?;
    Ok(ResidentClear {
        vertex: vertex_queue,
        fragment: fragment_queue,
        commands,
        dirty,
        dirty_count: REGION_COUNT,
        layout,
        values: [value; 2],
        vertex_start: 0,
        submitted: false,
        vertex_retired: None,
        fragment_retired: None,
        completed: false,
        _compiled: compiled,
        _blocks: m.tvb_blocks,
        _arena: PhantomData,
    })
}

/// Re-encode a completion-retired arena at the SAME target VA. Dimensions,
/// pitch and mapped target length may change within the resident metadata/TVB
/// capacities; oversized requests fail before writes. Physical image pages may
/// differ behind that fixed VA; the caller owns
/// their mappings and the real segmented backing through both stamps + TLBI.
/// No queue/notifier/BufferInfo/TPC or completion stamp is reinitialized. Only
/// the next jobs, microsequences, barrier and per-pass scene/scratch are written.
/// Buffer usage and notifier threshold monotonically advance under the gate.
///
/// # Safety
/// All original allocations, slot leases and TVB block contents/addresses are
/// retained, unchanged and exclusively owned by this producer. Before creating
/// these mutable borrows, the caller has observed fresh actual firmware RX
/// event-slot notifications for BOTH preceding queue submissions and Acquire
/// public CPU stamps matching their expected values. The parent tracks per-slot
/// RX counters from before publication; an ASC IRQ, waker, synthetic event bit,
/// stamp-only observation or elapsed delay cannot supply this evidence.
/// This matches pinned Asahi EventManager::signal -> WorkQueue::signal, which
/// retires commands at the notified public-stamp boundary (workqueue.rs:849-932).
/// Both queue cursors must also reach their submitted ends as a conservative
/// local check; they are not a whole-firmware idle/epilogue fence. No FW idle
/// wait is required for reusing these coherently mapped retired records.
/// No competing submissions, GrowTVB/recovery or cache maintenance may race
/// rearm; hold the backend gate. Acquire ownership of reused noncoherent GPU
/// scratch before writing and publish all dirty ranges before the next
/// RunQueue. QueueRearm uses the original coherent shared mappings.
/// Re-encoded vertex/fragment jobs must use GPU+FW coherent shared mappings;
/// microsequence/barrier records must use FW coherent shared mappings. Cleaning
/// AP cache lines into a FW-cached private mapping alone is not sufficient.
/// The compiled-input and backing ownership contract of prepare_clear applies.
/// On ANY error quarantine the arena/queue history and retain all owners until
/// positive hardware quiescence; this consumes progress, it does not cancel GPU
/// work or authorize freeing mappings. A timeout never permits rearm.
pub unsafe fn rearm_clear<'a, T: ClearBacking>(
    m: ClearRearmMemory<'a>,
    progress: ClearProgress,
    compiled: CompiledClear<'a, T>,
) -> Result<ResidentClear<'a, T>, Error> {
    use RegionId::*;
    let ClearProgress {
        vertex,
        fragment,
        mut layout,
    } = progress;
    let c = layout.config;
    let f = c.firmware;
    let pass = compiled.pass;
    let target = compiled.target.range();
    if target.address != layout.target
        || m.tvb_blocks.as_ptr() as usize != layout.blocks_cpu
        || m.tvb_blocks.len() != layout.blocks_len
    {
        return Err(Error::InvalidValue);
    }
    let req = validate(&layout.bindings, m.tvb_blocks, c, &compiled)?;
    for (r, id) in m.regions.iter().zip(REARM_REGIONS) {
        let b = layout.bindings[id as usize];
        if r.gpu != b.gpu || r.bytes.as_ptr() as usize != b.cpu || r.bytes.len() < b.size {
            return Err(Error::InvalidAddress);
        }
    }
    if m.threshold as *const AtomicU64 as usize != layout.bindings[Threshold as usize].cpu
        || m.buffer_counter as *const AtomicU32 as usize
            != layout.bindings[BufferCounter as usize].cpu
        || m.threshold.load(Ordering::Acquire) != layout.threshold
        || m.buffer_counter.load(Ordering::Acquire) != layout.buffer_count
    {
        return Err(Error::CorruptRing);
    }
    let values = [vertex.next_stamp(), fragment.next_stamp()];
    let next_sequence = layout.sequence.checked_add(1).ok_or(Error::InvalidValue)?;
    let next_counter = layout.counter.checked_add(2).ok_or(Error::InvalidValue)?;
    let next_threshold = layout.threshold.checked_add(2).ok_or(Error::InvalidValue)?;
    let next_buffer_count = layout
        .buffer_count
        .checked_add(1)
        .ok_or(Error::InvalidValue)?;
    // Rebind atomics/ring without writing any resident firmware-owned records.
    // All identity/cursor checks occur before the first job/scratch write.
    let vertex_queue =
        unsafe { WorkQueue::resume(m.vertex.state, m.vertex.ring, m.vertex.stamp, vertex) }?;
    let fragment_queue = unsafe {
        WorkQueue::resume(
            m.fragment.state,
            m.fragment.ring,
            m.fragment.stamp,
            fragment,
        )
    }?;
    let a = |id: RegionId| layout.bindings[id as usize].gpu;
    let range = |id: RegionId| GpuRange {
        address: a(id),
        length: req.regions[id as usize].size,
    };
    let event = |info, fw_stamp, stats, value, counter| Event {
        queue: info,
        stats,
        vm_slot: c.vm_slot,
        generation: c.generation,
        sequence: next_sequence,
        uuid: 0,
        counter,
        fw_stamp,
        value,
        notifier_buffer: a(Notifier) + 0xa8,
    };
    let vertex = Submission {
        job: a(VertexJob),
        microsequence: a(VertexMicrosequence),
        notifier: a(Notifier),
        event: event(
            a(VertexInfo),
            a(VertexFwStamp),
            c.stats_vertex,
            values[0],
            next_counter + 1,
        ),
        stamp: a(VertexStamp),
        event_slot: c.vertex_event_slot,
        client_sequence: c.generation as u8,
        flush_stamps: true,
    };
    let fragment = Submission {
        job: a(FragmentJob),
        microsequence: a(FragmentMicrosequence),
        notifier: a(Notifier),
        event: event(
            a(FragmentInfo),
            a(FragmentFwStamp),
            c.stats_fragment,
            values[1],
            next_counter,
        ),
        stamp: a(FragmentStamp),
        event_slot: c.fragment_event_slot,
        client_sequence: c.generation as u8,
        flush_stamps: true,
    };
    let scene = Scene {
        buffer: a(BufferInfo),
        scene: a(BufferScene),
        slot: c.buffer_slot,
        kernel_buffer: range(KernelBuffer),
        tilemap: range(Tilemap),
        heapmeta: range(Heapmeta),
        preemption: range(Preemption),
        tpc: range(Tpc),
        aux_fb: range(AuxFramebuffer),
        timestamps: range(Timestamps),
        core_mask: c.core_mask,
    };
    let commands = [
        a(InitBuffer),
        a(VertexJob),
        a(FragmentBarrier),
        a(FragmentJob),
    ];
    let vdm = compiled.vertex.as_ref().map_or(
        GpuRange {
            address: a(Vdm),
            length: VDM_SIZE,
        },
        |v| v.stream.range(),
    );
    let scene_user = a(SceneUser);
    let stats = a(BufferStats);
    let mut dirty = [(0, 0); REGION_COUNT];
    for (i, (r, id)) in m.regions.iter().zip(REARM_REGIONS).enumerate() {
        dirty[i] = (r.bytes.as_ptr() as usize, req.regions[id as usize].size);
    }
    let [
        v_job,
        v_micro,
        f_job,
        f_micro,
        barrier,
        buffer_scene,
        scene_user_memory,
        tilemap,
        heapmeta,
        preemption,
        aux_fb,
        timestamps,
    ] = m.regions;
    graphics::encode_vertex(
        v_job.bytes,
        v_micro.bytes,
        f,
        vertex,
        pass,
        scene,
        vdm,
        c.fragment_event_slot,
        values[1],
        &[],
    )?;
    graphics::encode_fragment(
        f_job.bytes,
        f_micro.bytes,
        f,
        fragment,
        pass,
        scene,
        &[Attachment { range: target }],
    )?;
    microsequence::encode_barrier(
        barrier.bytes,
        vertex.event.fw_stamp,
        values[0],
        c.vertex_event_slot,
        values[1],
        0,
    )?;
    // Asahi Buffer::new_scene creates a fresh Scene and these per-pass arrays;
    // its TPC and BufferInfo are retained. Reset only completion-retired scene
    // scratch, never pixels or queue/notifier state. This is bounded by the
    // arena's cold requirements; it makes no allocation or payload copy.
    for (r, id) in [
        (scene_user_memory, SceneUser),
        (tilemap, Tilemap),
        (heapmeta, Heapmeta),
        (preemption, Preemption),
        (aux_fb, AuxFramebuffer),
        (timestamps, Timestamps),
    ] {
        r.bytes[..req.regions[id as usize].size].fill(0);
    }
    buffer::initialize_scene(buffer_scene.bytes, f, scene_user, stats)?;
    // These are CPU-owned atomic values in live coherent shared storage, not
    // dirty private records. Their cache lines may contain FW-owned neighbors:
    // never include them in explicit clean ranges. WorkQueue::publish orders
    // these Release stores with io_wmb before the producer cursor/doorbell.
    m.threshold.store(next_threshold, Ordering::Release);
    m.buffer_counter.store(next_buffer_count, Ordering::Release);
    layout.sequence = next_sequence;
    layout.counter = next_counter;
    layout.threshold = next_threshold;
    layout.buffer_count = next_buffer_count;
    Ok(ResidentClear {
        vertex: vertex_queue,
        fragment: fragment_queue,
        commands,
        dirty,
        dirty_count: REARM_REGIONS.len(),
        layout,
        values,
        vertex_start: 1,
        submitted: false,
        vertex_retired: None,
        fragment_retired: None,
        completed: false,
        _compiled: compiled,
        _blocks: m.tvb_blocks,
        _arena: PhantomData,
    })
}

#[cfg(all(test, not(target_os = "none")))]
mod tests {
    extern crate std;
    use super::*;
    use core::sync::atomic::Ordering;
    use std::{
        alloc::{GlobalAlloc, Layout, System},
        boxed::Box,
        cell::Cell,
        vec::Vec,
    };
    std::thread_local! { static ALLOCATIONS:Cell<Option<usize>>=const { Cell::new(None) }; }
    struct CountingAllocator;
    // Test-only host adapter: counts the actual production builder's allocations
    // on this test thread, without counting other tests or fixture setup.
    unsafe impl GlobalAlloc for CountingAllocator {
        unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|v| {
                if let Some(n) = v.get() {
                    v.set(Some(n + 1));
                }
            });
            unsafe { System.alloc(layout) }
        }
        unsafe fn dealloc(&self, p: *mut u8, layout: Layout) {
            unsafe { System.dealloc(p, layout) }
        }
        unsafe fn realloc(&self, p: *mut u8, layout: Layout, size: usize) -> *mut u8 {
            let _ = ALLOCATIONS.try_with(|v| {
                if let Some(n) = v.get() {
                    v.set(Some(n + 1));
                }
            });
            unsafe { System.realloc(p, layout, size) }
        }
    }
    #[global_allocator]
    static ALLOCATOR: CountingAllocator = CountingAllocator;
    #[repr(align(64))]
    struct Aligned([u8; 0x8000]);
    #[derive(Clone, Copy)]
    struct Pointers {
        vertex: *const AtomicU32,
        fragment: *const AtomicU32,
    }
    /// Synthetic inert program bytes are used only to test wire construction.
    /// This fixture performs no GPU execution or assertion of rendered pixels.
    fn fixture(
        f: Firmware,
        action: impl for<'a> FnOnce(ClearMemory<'a>, ClearConfig, CompiledClear<'a>, Pointers),
    ) {
        fixture_capacity(f, 67, 35, action);
    }
    fn fixture_capacity(
        f: Firmware,
        capacity_width: u32,
        capacity_height: u32,
        action: impl for<'a> FnOnce(ClearMemory<'a>, ClearConfig, CompiledClear<'a>, Pointers),
    ) {
        let req = requirements(f, capacity_width, capacity_height).unwrap();
        let mut bank: [Box<Aligned>; REGION_COUNT] =
            core::array::from_fn(|_| Box::new(Aligned([0; 0x8000])));
        let output = Box::new(Aligned([0x5a; 0x8000]));
        let mut output = output;
        let pipelines: [Box<Aligned>; 3] =
            core::array::from_fn(|_| Box::new(Aligned([0xa1; 0x8000])));
        let code = Box::new(Aligned([0xa2; 0x8000]));
        let descriptors = Box::new(Aligned([0xa3; 0x8000]));
        let blocks: [u64; 8] =
            core::array::from_fn(|i| 0x1540000000 + i as u64 * buffer::TVB_BLOCK_SIZE as u64);
        let pointers = Pointers {
            vertex: bank[RegionId::VertexStamp as usize].0.as_ptr().cast(),
            fragment: bank[RegionId::FragmentStamp as usize].0.as_ptr().cast(),
        };
        let regions: Vec<_> = bank
            .iter_mut()
            .enumerate()
            .map(|(i, b)| Region {
                gpu: if matches!(
                    req.regions[i].usage,
                    MemoryUse::GpuShared | MemoryUse::FirmwareGpuPrivate
                ) {
                    0x1501000000 + i as u64 * 0x10000
                } else {
                    0xffffffa600000000 + i as u64 * 0x10000
                },
                bytes: &mut b.0[..req.regions[i].size],
            })
            .collect();
        let regions: [Region; REGION_COUNT] = regions
            .try_into()
            .unwrap_or_else(|_| panic!("region count"));
        let code_regions = [ResidentRead {
            gpu: 0x1100040000,
            bytes: &code.0[..128],
        }; 3];
        let descriptor_regions = [ResidentRead {
            gpu: 0x1500010000,
            bytes: &descriptors.0[..512],
        }];
        let compiled = CompiledClear {
            vertex: None,
            pass: Bgra8Pass {
                width: 67,
                height: 35,
                usc_base: 0x1100000000,
                background: Program {
                    rsrc_spec: 1,
                    usc: 0x10004,
                },
                eot: Program {
                    rsrc_spec: 2,
                    usc: 0x20004,
                },
                partial_background: Program {
                    rsrc_spec: 3,
                    usc: 0x30004,
                },
                partial_eot: Program {
                    rsrc_spec: 2,
                    usc: 0x20004,
                },
                scissor_array: 0x1500010000,
                depth_bias_array: 0x1500010040,
                merge_upper_x_bits: 0x3f000000,
                merge_upper_y_bits: 0x3f000000,
                process_empty_tiles: true,
                samplers: 0,
                sampler_count: 0,
            },
            pipelines: core::array::from_fn(|i| ResidentRead {
                gpu: 0x1100010000 + i as u64 * 0x10000,
                bytes: &pipelines[i].0[..64],
            }),
            code: code_regions,
            descriptors: descriptor_regions,
            target: ClearTarget {
                gpu: 0x1500100000,
                bytes: &mut output.0[..320 * 35],
                row_pitch: 320,
            },
        };
        let config = ClearConfig {
            firmware: f,
            vm_slot: 1,
            vertex_event_slot: 7,
            fragment_event_slot: 8,
            buffer_slot: 1,
            generation: 11,
            stats_vertex: 0xffffffa000002000,
            stats_fragment: 0xffffffa000004000,
            core_mask: 0x7f,
        };
        action(
            ClearMemory {
                regions,
                tvb_blocks: &blocks,
            },
            config,
            compiled,
            pointers,
        );
        // Neither encoding, publication nor retirement ever CPU-fills pixels.
        assert!(output.0.iter().all(|v| *v == 0x5a));
    }
    /// Host-only adapter reconstructs precise nonoverlapping borrows after
    /// into_progress ended the previous producer. There is no live firmware.
    unsafe fn rearm_memory<'a>(
        b: &[Binding; REGION_COUNT],
        blocks: &'a [u64],
    ) -> ClearRearmMemory<'a> {
        let queue = |state: RegionId, ring: RegionId, stamp: RegionId| QueueRearm {
            state: unsafe { &*(b[state as usize].cpu as *const RingState) },
            ring: unsafe {
                core::slice::from_raw_parts_mut(b[ring as usize].cpu as *mut Le64, RING_ENTRIES)
            },
            stamp: unsafe { &*(b[stamp as usize].cpu as *const AtomicU32) },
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
            threshold: unsafe { &*(b[RegionId::Threshold as usize].cpu as *const AtomicU64) },
            buffer_counter: unsafe {
                &*(b[RegionId::BufferCounter as usize].cpu as *const AtomicU32)
            },
            regions: core::array::from_fn(|i| {
                let b = b[REARM_REGIONS[i] as usize];
                Region {
                    gpu: b.gpu,
                    bytes: unsafe { core::slice::from_raw_parts_mut(b.cpu as *mut u8, b.size) },
                }
            }),
            tvb_blocks: blocks,
        }
    }
    fn record_word(b: Binding, offset: usize) -> u32 {
        assert!(offset + 4 <= b.size);
        unsafe { core::ptr::read_unaligned((b.cpu + offset) as *const u32) }
    }
    fn set_cursors(b: &[Binding; REGION_COUNT], run: &ClearSubmission) {
        for (id, end) in [
            (RegionId::VertexState, run.vertex.write_ptr),
            (RegionId::FragmentState, run.fragment.write_ptr),
        ] {
            let state = unsafe { &*(b[id as usize].cpu as *const RingState) };
            state.gpu_doneptr.store(end, Ordering::Release);
            state.gpu_rptr.store(end, Ordering::Release);
        }
    }
    #[test]
    fn repeated_gpu_only_jobs_keep_fw_records_and_stamps_across_ring_wrap() {
        for f in [Firmware::V12_3, Firmware::V13_5] {
            fixture(f, |m, c, compiled, p| {
                let b = core::array::from_fn(|i| Binding {
                    gpu: m.regions[i].gpu,
                    cpu: m.regions[i].bytes.as_ptr() as usize,
                    size: m.regions[i].bytes.len(),
                });
                let blocks = m.tvb_blocks;
                let pass = compiled.pass;
                let pipelines = compiled.pipelines;
                let code = compiled.code;
                let descriptors = compiled.descriptors;
                let range = compiled.target.range();
                let pitch = compiled.target.row_pitch;
                let inputs = || CompiledClear {
                    vertex: None,
                    pass,
                    pipelines,
                    code,
                    descriptors,
                    target: unsafe { GpuOnlyTarget::new(range, pitch) }.unwrap(),
                };
                let mut job = unsafe { prepare_clear(m, c, inputs()) }.unwrap();
                // Emulate firmware-written persistent state. New encoding must
                // preserve every byte, not only the chosen sentinel fields.
                let preserved = [
                    RegionId::VertexInfo,
                    RegionId::FragmentInfo,
                    RegionId::VertexScratch,
                    RegionId::FragmentScratch,
                    RegionId::Context,
                    RegionId::NotifierList,
                    RegionId::Notifier,
                    RegionId::VertexFwStamp,
                    RegionId::FragmentFwStamp,
                    RegionId::BufferInfo,
                    RegionId::PageList,
                    RegionId::BlockList,
                    RegionId::BlockControl,
                    RegionId::BufferStats,
                    RegionId::Tpc,
                    RegionId::KernelBuffer,
                    RegionId::InitBuffer,
                    RegionId::Vdm,
                ];
                let fingerprint = || -> u64 {
                    preserved.iter().fold(0u64, |mut hash, id| {
                        let r = b[*id as usize];
                        for value in
                            unsafe { core::slice::from_raw_parts(r.cpu as *const u8, r.size) }
                        {
                            hash = hash.rotate_left(7) ^ u64::from(*value);
                        }
                        hash
                    })
                };
                for id in [
                    RegionId::VertexInfo,
                    RegionId::FragmentInfo,
                    RegionId::Notifier,
                    RegionId::Tpc,
                ] {
                    unsafe { (b[id as usize].cpu as *mut u8).add(0x20).write(0x7d) };
                }
                let before = fingerprint();
                ALLOCATIONS.with(|v| v.set(Some(0)));
                for frame in 1..=9 {
                    let value = frame * 0x100;
                    assert_eq!(job.expected_stamps().map(|s| s.value()), [value; 2]);
                    let run = unsafe { job.publish() }.unwrap();
                    assert_eq!(run.vertex.is_new, frame == 1);
                    assert_eq!(run.fragment.is_new, frame == 1);
                    assert_eq!(run.vertex.write_ptr, (frame + 1) % 4);
                    assert_eq!(run.fragment.write_ptr, (frame * 2) % 4);
                    assert!(!job.can_checkpoint());
                    // Old stamps can never retire this frame, even if cursors
                    // have already reached the end of the command batch.
                    set_cursors(&b, &run);
                    assert!(job.poll().unwrap().is_none());
                    unsafe { &*p.vertex }.store(value, Ordering::Release);
                    assert!(job.poll().unwrap().is_none());
                    unsafe { &*p.fragment }.store(value, Ordering::Release);
                    let retired = job.poll().unwrap().unwrap();
                    assert_eq!(retired.vertex.value.value(), value);
                    assert_eq!(retired.fragment.value.value(), value);
                    assert!(job.can_checkpoint());
                    let progress = job.into_progress().unwrap_or_else(|_| panic!("retired"));
                    assert_eq!(
                        progress.next_stamps().map(|s| s.value()),
                        [value + 0x100; 2]
                    );
                    assert_eq!(fingerprint(), before);
                    if frame == 9 {
                        break;
                    }
                    job = unsafe { rearm_clear(rearm_memory(&b, blocks), progress, inputs()) }
                        .unwrap();
                    assert_eq!(job.dirty_ranges().count(), REARM_REGIONS.len());
                    for id in [RegionId::Threshold, RegionId::BufferCounter] {
                        let atomic = b[id as usize];
                        assert!(
                            job.dirty_ranges()
                                .all(|(cpu, size)| cpu + size <= atomic.cpu
                                    || atomic.cpu + atomic.size <= cpu)
                        );
                    }
                    assert_eq!(
                        unsafe { &*(b[RegionId::Threshold as usize].cpu as *const AtomicU64) }
                            .load(Ordering::Acquire),
                        u64::from((frame + 1) * 2)
                    );
                    assert_eq!(
                        unsafe { &*(b[RegionId::BufferCounter as usize].cpu as *const AtomicU32) }
                            .load(Ordering::Acquire),
                        frame + 1
                    );
                    assert_eq!(
                        record_word(b[RegionId::FragmentBarrier as usize], 12),
                        value + 0x100
                    );
                    assert_eq!(
                        record_word(b[RegionId::FragmentBarrier as usize], 20),
                        value + 0x100
                    );
                    assert_eq!(unsafe { &*p.vertex }.load(Ordering::Acquire), value);
                    assert_eq!(unsafe { &*p.fragment }.load(Ordering::Acquire), value);
                }
                let allocations = ALLOCATIONS.with(|v| v.replace(None).unwrap());
                assert_eq!(allocations, 0);
            });
        }
    }
    #[test]
    fn stamps_retire_pixels_but_checkpoint_waits_for_both_fw_cursors() {
        fixture(Firmware::V13_5, |m, c, compiled, p| {
            let b = core::array::from_fn(|i| Binding {
                gpu: m.regions[i].gpu,
                cpu: m.regions[i].bytes.as_ptr() as usize,
                size: m.regions[i].bytes.len(),
            });
            let mut job = unsafe { prepare_clear(m, c, compiled) }.unwrap();
            let run = unsafe { job.publish() }.unwrap();
            job = job
                .into_progress()
                .err()
                .unwrap_or_else(|| panic!("pending checkpoint"));
            unsafe { &*p.vertex }.store(0x100, Ordering::Release);
            unsafe { &*p.fragment }.store(0x100, Ordering::Release);
            assert!(job.poll().unwrap().is_some());
            job = job
                .into_progress()
                .err()
                .unwrap_or_else(|| panic!("cursors still behind"));
            set_cursors(&b, &run);
            let state = unsafe { &*(b[RegionId::FragmentState as usize].cpu as *const RingState) };
            state.gpu_rptr.store(1, Ordering::Release);
            assert!(!job.can_checkpoint());
            state
                .gpu_rptr
                .store(run.fragment.write_ptr, Ordering::Release);
            assert!(job.can_checkpoint());
            job.fail();
            assert!(job.into_progress().is_err());
        });
    }
    #[test]
    fn changing_extent_uses_preallocated_capacities_and_rejects_growth_before_writes() {
        for case in 0..5 {
            fixture_capacity(Firmware::V13_5, 1024, 1024, |m, c, compiled, p| {
                let b = core::array::from_fn(|i| Binding {
                    gpu: m.regions[i].gpu,
                    cpu: m.regions[i].bytes.as_ptr() as usize,
                    size: m.regions[i].bytes.len(),
                });
                let blocks = m.tvb_blocks;
                assert_eq!(blocks.len(), 8);
                let mut pass = compiled.pass;
                let pipelines = compiled.pipelines;
                let code = compiled.code;
                let descriptors = compiled.descriptors;
                let gpu = compiled.target.gpu;
                let mut job = unsafe { prepare_clear(m, c, compiled) }.unwrap();
                let run = unsafe { job.publish() }.unwrap();
                unsafe { &*p.vertex }.store(0x100, Ordering::Release);
                unsafe { &*p.fragment }.store(0x100, Ordering::Release);
                assert!(job.poll().unwrap().is_some());
                set_cursors(&b, &run);
                let progress = job.into_progress().unwrap_or_else(|_| panic!("retired"));
                let mut memory = unsafe { rearm_memory(&b, blocks) };
                pass.width = 1024;
                pass.height = 1024;
                let mut target_gpu = gpu;
                if case == 1 {
                    pass.width = 2048;
                }
                if case == 2 {
                    target_gpu += 0x1000000;
                }
                if case == 3 {
                    memory.threshold.store(99, Ordering::Release);
                }
                if case == 4 {
                    memory.vertex.ring = &mut memory.vertex.ring[..3];
                }
                let pitch = pass.width * 4;
                let target = unsafe {
                    GpuOnlyTarget::new(
                        GpuRange {
                            address: target_gpu,
                            length: pitch as usize * 1024,
                        },
                        pitch,
                    )
                }
                .unwrap();
                let inputs = CompiledClear {
                    vertex: None,
                    pass,
                    pipelines,
                    code,
                    descriptors,
                    target,
                };
                let checksum = |id: RegionId| -> u64 {
                    let r = b[id as usize];
                    unsafe { core::slice::from_raw_parts(r.cpu as *const u8, r.size) }
                        .iter()
                        .fold(0u64, |hash, v| hash.rotate_left(9) ^ u64::from(*v))
                };
                let before = (
                    checksum(RegionId::VertexJob),
                    checksum(RegionId::FragmentJob),
                    checksum(RegionId::BufferScene),
                );
                ALLOCATIONS.with(|v| v.set(Some(0)));
                let result = unsafe { rearm_clear(memory, progress, inputs) };
                let count = ALLOCATIONS.with(|v| v.replace(None).unwrap());
                assert_eq!(count, 0);
                if case == 0 {
                    let mut next = result.unwrap();
                    assert_eq!(next.expected_stamp().value(), 0x200);
                    let run = unsafe { next.publish() }.unwrap();
                    assert_eq!((run.vertex.write_ptr, run.fragment.write_ptr), (3, 0));
                    assert!(!run.vertex.is_new && !run.fragment.is_new);
                    // Stale shared stamps remain 0x100 and do not complete 0x200.
                    assert!(next.poll().unwrap().is_none());
                    next.fail(); // host-only test retains arena until scope end.
                } else {
                    assert!(result.is_err());
                    assert_eq!(
                        before,
                        (
                            checksum(RegionId::VertexJob),
                            checksum(RegionId::FragmentJob),
                            checksum(RegionId::BufferScene)
                        )
                    );
                    assert_eq!(unsafe { &*p.vertex }.load(Ordering::Acquire), 0x100);
                    assert_eq!(unsafe { &*p.fragment }.load(Ordering::Acquire), 0x100);
                }
            });
        }
    }
    #[test]
    fn gpu_only_range_rejects_half_boundary_and_bad_layout() {
        assert!(
            unsafe {
                GpuOnlyTarget::new(
                    GpuRange {
                        address: (1 << 39) - 256,
                        length: 512,
                    },
                    256,
                )
            }
            .is_err()
        );
        assert!(
            unsafe {
                GpuOnlyTarget::new(
                    GpuRange {
                        address: 0x1600000000,
                        length: 512,
                    },
                    3,
                )
            }
            .is_err()
        );
        fixture(Firmware::V13_5, |m, c, compiled, _| {
            let CompiledClear {
                pass,
                pipelines,
                code,
                descriptors,
                ..
            } = compiled;
            let target = unsafe {
                GpuOnlyTarget::new(
                    GpuRange {
                        address: 0x1600000000,
                        length: 320 * 34,
                    },
                    320,
                )
            }
            .unwrap();
            assert!(matches!(
                unsafe {
                    prepare_clear(
                        m,
                        c,
                        CompiledClear {
                            vertex: None,
                            pass,
                            pipelines,
                            code,
                            descriptors,
                            target,
                        },
                    )
                },
                Err(Error::InvalidValue)
            ));
        });
    }
    #[test]
    fn first_clear_links_two_real_queues_and_waits_for_both_stamps() {
        for firmware in [Firmware::V12_3, Firmware::V13_5] {
            fixture(firmware, |m, c, compiled, p| {
                let v_info = m.regions[RegionId::VertexInfo as usize].gpu;
                let f_info = m.regions[RegionId::FragmentInfo as usize].gpu;
                let mut job = unsafe { prepare_clear(m, c, compiled) }.unwrap();
                assert_eq!(job.dirty_ranges().count(), REGION_COUNT);
                assert!(job.poll().unwrap().is_none());
                let run = unsafe { job.publish() }.unwrap();
                assert_eq!(run.fragment.pipe, Pipe::Fragment);
                assert_eq!(run.vertex.pipe, Pipe::Vertex);
                assert_eq!(run.fragment.queue, f_info);
                assert_eq!(run.vertex.queue, v_info);
                assert_eq!((run.vertex.event_slot, run.fragment.event_slot), (7, 8));
                assert_eq!((run.vertex.write_ptr, run.fragment.write_ptr), (2, 2));
                assert!(run.vertex.is_new && run.fragment.is_new);
                assert!(unsafe { job.publish() }.is_err());
                // Simulation of hardware-owned coherent atomic fields only.
                unsafe { &*p.fragment }.store(0x100, Ordering::Release);
                assert!(job.poll().unwrap().is_none());
                unsafe { &*p.vertex }.store(0x100, Ordering::Release);
                let retired = job.poll().unwrap().unwrap();
                assert_eq!(retired.vertex.value.value(), 0x100);
                assert_eq!(retired.fragment.value.value(), 0x100);
                assert_eq!((retired.vertex.end, retired.fragment.end), (2, 2));
                assert!(job.poll().unwrap().is_none());
            });
        }
    }
    #[test]
    fn primitive_stream_is_borrowed_without_copy_and_aliases_fail_before_writes() {
        for firmware in [Firmware::V12_3, Firmware::V13_5] {
            fixture(firmware, |m, c, compiled, _| {
                let stream = Aligned([0xb1; 0x8000]);
                let shader = Aligned([0xb2; 0x8000]);
                let resources = [ResidentRead {
                    gpu: 0x1140000000,
                    bytes: &shader.0[..128],
                }];
                let stream_va = 0x1800000000;
                let compiled = CompiledClear {
                    vertex: Some(CompiledVertex {
                        stream: ResidentRead {
                            gpu: stream_va,
                            bytes: &stream.0[..VDM_RESIDENT_SIZE],
                        },
                        resources: &resources,
                    }),
                    ..compiled
                };
                let pointer = m.regions[RegionId::VertexJob as usize].bytes.as_ptr();
                ALLOCATIONS.with(|n| n.set(Some(0)));
                let job = unsafe { prepare_clear(m, c, compiled) }.unwrap();
                let count = ALLOCATIONS.with(|n| n.replace(None).unwrap());
                assert_eq!(count, 0);
                drop(job); // Unpublished builder: no device has acquired it.
                let offset = match firmware {
                    Firmware::V12_3 => {
                        core::mem::offset_of!(agx_submit_wire::raw123::RunVertex, job_params1)
                    }
                    Firmware::V13_5 => {
                        core::mem::offset_of!(agx_submit_wire::raw135::RunVertex, job_params1)
                    }
                } + core::mem::offset_of!(
                    agx_submit_wire::raw123::VertexJobParameters1,
                    vdm_ctrl_stream_base
                );
                let encoded =
                    unsafe { core::ptr::read_unaligned(pointer.add(offset).cast::<Le64>()) };
                assert_eq!(encoded.get(), stream_va);
                assert!(stream.0.iter().all(|v| *v == 0xb1));
                assert!(shader.0.iter().all(|v| *v == 0xb2));
            });
            fixture(firmware, |m, c, compiled, _| {
                let stream = Aligned([0xb1; 0x8000]);
                let resources = [compiled.code[0]];
                let pointer = m.regions[RegionId::VertexJob as usize].bytes.as_ptr();
                let compiled = CompiledClear {
                    vertex: Some(CompiledVertex {
                        stream: ResidentRead {
                            gpu: compiled.target.gpu,
                            bytes: &stream.0[..VDM_RESIDENT_SIZE],
                        },
                        resources: &resources,
                    }),
                    ..compiled
                };
                assert!(matches!(
                    unsafe { prepare_clear(m, c, compiled) },
                    Err(Error::InvalidAddress)
                ));
                // Preflight must not partially initialize even the first job.
                assert!(
                    unsafe {
                        core::slice::from_raw_parts(pointer, graphics::vertex_job_size(firmware))
                    }
                    .iter()
                    .all(|v| *v == 0)
                );
            });
        }
    }

    #[test]
    fn records_use_source_order_notifier_threshold_and_vdm_packet() {
        for firmware in [Firmware::V12_3, Firmware::V13_5] {
            fixture(firmware, |m, c, compiled, _| {
                let mut addresses = [0u64; REGION_COUNT];
                for (out, r) in addresses.iter_mut().zip(&m.regions) {
                    *out = r.gpu;
                }
                let pointers = m
                    .regions
                    .iter()
                    .map(|r| r.bytes.as_ptr())
                    .collect::<Vec<_>>();
                {
                    // End CPU borrows before inspecting descriptor bytes. No
                    // publish occurred, so no hardware owner needs retirement.
                    let _job = unsafe { prepare_clear(m, c, compiled) }.unwrap();
                }
                let word = |id: RegionId, o: usize| unsafe {
                    u32::from_le_bytes(
                        core::slice::from_raw_parts(pointers[id as usize].add(o), 4)
                            .try_into()
                            .unwrap(),
                    )
                };
                let double = |id: RegionId, o: usize| unsafe {
                    u64::from_le_bytes(
                        core::slice::from_raw_parts(pointers[id as usize].add(o), 8)
                            .try_into()
                            .unwrap(),
                    )
                };
                assert_eq!(word(RegionId::InitBuffer, 0), 6);
                assert_eq!(word(RegionId::VertexJob, 0), 0);
                assert_eq!(word(RegionId::FragmentBarrier, 0), 4);
                assert_eq!(word(RegionId::FragmentJob, 0), 1);
                assert_eq!(
                    double(RegionId::FragmentBarrier, 4),
                    addresses[RegionId::VertexFwStamp as usize]
                );
                assert_eq!(word(RegionId::FragmentBarrier, 12), 0x100);
                assert_eq!(word(RegionId::FragmentBarrier, 16), 7);
                assert_eq!(word(RegionId::FragmentBarrier, 20), 0x100);
                assert_eq!(double(RegionId::Threshold, 0), 2);
                assert_eq!(word(RegionId::BufferCounter, 0), 1);
                assert_eq!(double(RegionId::NotifierList, 0), 0);
                assert_eq!(
                    double(RegionId::NotifierList, 8),
                    addresses[RegionId::NotifierList as usize]
                );
                assert_eq!(double(RegionId::NotifierList, 16), 0);
                assert_eq!(
                    double(RegionId::VertexInfo, 0x10),
                    addresses[RegionId::NotifierList as usize]
                );
                assert_eq!(
                    double(RegionId::FragmentInfo, 0x10),
                    addresses[RegionId::NotifierList as usize]
                );
                assert_eq!(word(RegionId::Vdm, 0), 0xc0000000);
                for offset in (4..VDM_SIZE).step_by(4) {
                    assert_eq!(word(RegionId::Vdm, offset), 0);
                }
            });
        }
    }
    #[test]
    fn duplicate_event_slots_and_mutable_address_aliases_fail_preflight() {
        fixture(Firmware::V13_5, |m, mut c, compiled, _| {
            c.fragment_event_slot = c.vertex_event_slot;
            assert!(matches!(
                unsafe { prepare_clear(m, c, compiled) },
                Err(Error::InvalidValue)
            ));
        });
        fixture(Firmware::V13_5, |mut m, c, compiled, _| {
            m.regions[RegionId::FragmentJob as usize].gpu =
                m.regions[RegionId::VertexJob as usize].gpu;
            assert!(matches!(
                unsafe { prepare_clear(m, c, compiled) },
                Err(Error::InvalidValue)
            ));
        });
    }
    #[test]
    fn pipeline_offsets_layout_and_descriptor_residency_are_checked() {
        fixture(Firmware::V13_5, |m, c, mut compiled, _| {
            compiled.pass.background.usc = 0x10008;
            assert!(matches!(
                unsafe { prepare_clear(m, c, compiled) },
                Err(Error::InvalidValue)
            ));
        });
        fixture(Firmware::V13_5, |m, c, mut compiled, _| {
            compiled.target.row_pitch = 268;
            assert!(matches!(
                unsafe { prepare_clear(m, c, compiled) },
                Err(Error::InvalidValue)
            ));
        });
        fixture(Firmware::V13_5, |m, c, mut compiled, _| {
            compiled.pass.depth_bias_array = 0x15000101fc;
            assert!(matches!(
                unsafe { prepare_clear(m, c, compiled) },
                Err(Error::InvalidValue)
            ));
        });
    }
    #[test]
    fn failed_jobs_never_retire_even_if_stamps_later_advance() {
        fixture(Firmware::V13_5, |m, c, compiled, p| {
            let mut job = unsafe { prepare_clear(m, c, compiled) }.unwrap();
            unsafe { job.publish() }.unwrap();
            job.fail();
            unsafe { &*p.vertex }.store(0x100, Ordering::Release);
            unsafe { &*p.fragment }.store(0x100, Ordering::Release);
            assert!(job.poll().is_err());
        });
    }
    #[test]
    fn prepare_publish_poll_allocate_nothing_after_arena_setup() {
        fixture(Firmware::V13_5, |m, c, compiled, p| {
            ALLOCATIONS.with(|v| v.set(Some(0)));
            let mut job = unsafe { prepare_clear(m, c, compiled) }.unwrap();
            unsafe { job.publish() }.unwrap();
            let waiting = job.poll().unwrap().is_none();
            unsafe { &*p.vertex }.store(0x100, Ordering::Release);
            unsafe { &*p.fragment }.store(0x100, Ordering::Release);
            let retired = job.poll().unwrap().is_some();
            let count = ALLOCATIONS.with(|v| v.replace(None).unwrap());
            assert!(waiting && retired);
            assert_eq!(count, 0);
        });
    }
}
