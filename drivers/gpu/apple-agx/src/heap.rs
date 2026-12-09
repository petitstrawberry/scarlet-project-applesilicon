//! Resident boot-lifetime firmware records. Small records share mapped slabs.
//! No per-record PMM allocation, staging buffer or record-payload copy.
use crate::{
    arena::{placement, slab_pages},
    uat::Uat,
};
use agx_uat::{PAGE_SIZE, PhysicalSpan, Protection};
use alloc::vec::Vec;
use core::sync::atomic::{AtomicU64, Ordering};
use scarlet::{arch, mem::page::ContiguousPages};

static NEXT_HEAP: AtomicU64 = AtomicU64::new(1);
const CPU_PAGES: usize = PAGE_SIZE as usize / scarlet::environment::PAGE_SIZE;

struct Slab {
    pages: ContiguousPages,
    gpu: u64,
    cursor: usize,
    dirty: bool,
}
impl Slab {
    fn capacity(&self) -> usize {
        self.pages.len() * scarlet::environment::PAGE_SIZE
    }
}

/// A descriptor into one heap, not an independently owning allocation.
/// The heap and UAT must survive every firmware reference to its address.
#[derive(Debug)]
pub struct Allocation {
    heap: u64,
    slab: usize,
    offset: usize,
    length: usize,
    gpu: u64,
}
impl Allocation {
    pub const fn gpu_address(&self) -> u64 {
        self.gpu
    }
    pub const fn len(&self) -> usize {
        self.length
    }
    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }
}

pub struct FirmwareHeap {
    id: u64,
    slabs: Vec<Slab>,
    next_gpu: u64,
    end_gpu: u64,
    protection: Protection,
    work_vm: bool,
}

impl FirmwareHeap {
    /// # Safety
    /// Use only for a firmware ABI region with the coherent mapping and
    /// single-consumer ownership contract documented by service::Region.
    pub(crate) unsafe fn service_region(
        &self,
        allocation: &Allocation,
    ) -> Result<crate::service::Region<'_>, crate::service::Error> {
        if allocation.heap != self.id {
            return Err(crate::service::Error::InvalidRegion);
        }
        let slab = self
            .slabs
            .get(allocation.slab)
            .ok_or(crate::service::Error::InvalidRegion)?;
        let end = allocation
            .offset
            .checked_add(allocation.length)
            .filter(|end| *end <= slab.cursor)
            .ok_or(crate::service::Error::InvalidRegion)?;
        let pointer = slab
            .pages
            .as_vaddr()
            .checked_add(allocation.offset)
            .ok_or(crate::service::Error::InvalidRegion)?;
        // SAFETY: parent retains the validated heap allocation; returned lease
        // is bounded by &self and caller establishes coherent FW protocol use.
        unsafe {
            crate::service::Region::from_raw_parts(pointer as *mut u8, end - allocation.offset)
        }
    }
    /// Ranges must be disjoint between heaps and inherited firmware mappings.
    /// Collisions are still checked by UAT before any data PTE is published.
    pub fn new(start: u64, end: u64, protection: Protection) -> Result<Self, &'static str> {
        if start >= end
            || (start | end) & (PAGE_SIZE - 1) != 0
            || start >> 40 != 0xff_ffff
            || end >> 40 != 0xff_ffff
            || start & (1 << 39) == 0
            || end & (1 << 39) == 0
        {
            return Err("apple-agx: invalid firmware heap address range");
        }
        let id = NEXT_HEAP
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| "apple-agx: firmware heap identity exhausted")?;
        Ok(Self {
            id,
            slabs: Vec::new(),
            next_gpu: start,
            end_gpu: end,
            protection,
            work_vm: false,
        })
    }

    /// GPU-only lower mappings in the unpublished, resident execution VM.
    pub fn new_work(start: u64, end: u64, protection: Protection) -> Result<Self, &'static str> {
        if start == 0 || start >= end || end > (1 << 39) || (start | end) & (PAGE_SIZE - 1) != 0 {
            return Err("apple-agx: invalid execution heap range");
        }
        let id = NEXT_HEAP
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |v| v.checked_add(1))
            .map_err(|_| "apple-agx: heap identity exhausted")?;
        Ok(Self {
            id,
            slabs: Vec::new(),
            next_gpu: start,
            end_gpu: end,
            protection,
            work_vm: true,
        })
    }

    pub(crate) fn cpu_address(&self, allocation: &Allocation) -> Result<usize, &'static str> {
        if allocation.heap != self.id {
            return Err("apple-agx: foreign allocation");
        }
        let slab = self
            .slabs
            .get(allocation.slab)
            .ok_or("apple-agx: invalid allocation slab")?;
        if allocation
            .offset
            .checked_add(allocation.length)
            .is_none_or(|end| end > slab.cursor)
            || allocation.gpu != slab.gpu + allocation.offset as u64
        {
            return Err("apple-agx: invalid resident allocation bounds");
        }
        slab.pages
            .as_vaddr()
            .checked_add(allocation.offset)
            .ok_or("apple-agx: allocation pointer overflow")
    }

    /// # Safety
    /// The range is exclusively CPU-owned (for a TX ring, its reserved slot).
    /// Other records in this allocation may be live and are never borrowed.
    pub(crate) unsafe fn bytes_mut_range(
        &mut self,
        allocation: &Allocation,
        offset: usize,
        length: usize,
    ) -> Result<&mut [u8], &'static str> {
        if offset
            .checked_add(length)
            .is_none_or(|end| end > allocation.length)
        {
            return Err("apple-agx: resident write range outside allocation");
        }
        let start = self
            .cpu_address(allocation)?
            .checked_add(offset)
            .ok_or("apple-agx: resident write pointer overflow")?;
        Ok(unsafe { core::slice::from_raw_parts_mut(start as *mut u8, length) })
    }

    /// Publish only an exclusively CPU-written range, never a live FW cursor.
    /// # Safety
    /// Firmware/GPU must not write any cache line intersecting this range.
    pub(crate) unsafe fn clean_range(
        &self,
        allocation: &Allocation,
        offset: usize,
        length: usize,
    ) -> Result<(), &'static str> {
        if offset
            .checked_add(length)
            .is_none_or(|end| end > allocation.length)
        {
            return Err("apple-agx: cache range outside allocation");
        }
        let start = self
            .cpu_address(allocation)?
            .checked_add(offset)
            .ok_or("apple-agx: cache pointer overflow")?;
        arch::clean_dcache_to_poc_range(start, length);
        Ok(())
    }

    /// # Safety
    /// The selected field is an initialized, naturally aligned shared U32
    /// atomic owned by this CPU producer, with no conflicting non-atomic lease.
    pub(crate) unsafe fn store_u32(
        &self,
        allocation: &Allocation,
        offset: usize,
        value: u32,
    ) -> Result<(), &'static str> {
        if offset
            .checked_add(4)
            .is_none_or(|end| end > allocation.length)
        {
            return Err("apple-agx: atomic store outside allocation");
        }
        let start = self
            .cpu_address(allocation)?
            .checked_add(offset)
            .filter(|pointer| pointer.is_multiple_of(4))
            .ok_or("apple-agx: invalid atomic store address")?;
        unsafe { &*(start as *const core::sync::atomic::AtomicU32) }
            .store(value, Ordering::Release);
        Ok(())
    }

    /// # Safety
    /// Retain this heap and UAT through all firmware references, cache flushes,
    /// completion and fault recovery, including failed initialization. Do not
    /// publish a returned address before finishing writes and publish_writes().
    /// CPU mutation also requires exclusion of firmware readers/writers.
    pub unsafe fn allocate(
        &mut self,
        uat: &mut Uat,
        length: usize,
        alignment: usize,
    ) -> Result<Allocation, &'static str> {
        let pages =
            slab_pages(length, alignment).ok_or("apple-agx: invalid firmware allocation")?;
        let last_index = self.slabs.len().saturating_sub(1);
        if let Some(slab) = self.slabs.last_mut()
            && (slab.gpu | slab.pages.as_vaddr() as u64) & (alignment as u64 - 1) == 0
            && let Some((offset, end)) = placement(slab.cursor, length, alignment, slab.capacity())
        {
            slab.cursor = end;
            return Ok(Allocation {
                heap: self.id,
                slab: last_index,
                offset,
                length,
                gpu: slab.gpu + offset as u64,
            });
        }
        let bytes = pages
            .checked_mul(PAGE_SIZE as usize)
            .ok_or("apple-agx: slab size overflow")?;
        let gpu_alignment = alignment.max(PAGE_SIZE as usize) as u64;
        let gpu = self
            .next_gpu
            .checked_add(gpu_alignment - 1)
            .map(|address| address & !(gpu_alignment - 1))
            .ok_or("apple-agx: slab alignment overflow")?;
        let end = gpu
            .checked_add(bytes as u64)
            .filter(|end| *end <= self.end_gpu)
            .ok_or("apple-agx: firmware heap VA exhausted")?;
        self.slabs
            .try_reserve(1)
            .map_err(|_| "apple-agx: slab metadata allocation failed")?;
        // PMM already zeroes the entire owned payload. Do not zero it twice.
        let backing = ContiguousPages::new_aligned(pages * CPU_PAGES, gpu_alignment as usize)
            .ok_or("apple-agx: resident firmware slab allocation failed")?;
        let span = [PhysicalSpan {
            address: backing.as_paddr(),
            length: bytes as u64,
        }];
        // SAFETY: owner is retained below without further fallible allocation;
        // map_firmware preflights the whole range before writing any leaf PTE.
        if self.work_vm {
            unsafe { uat.map_work_lower(gpu, &span, self.protection) }?;
        } else {
            unsafe { uat.map_firmware(gpu, &span, self.protection) }?;
        }
        self.slabs.push(Slab {
            pages: backing,
            gpu,
            cursor: length,
            dirty: true,
        });
        self.next_gpu = end;
        Ok(Allocation {
            heap: self.id,
            slab: self.slabs.len() - 1,
            offset: 0,
            length,
            gpu,
        })
    }

    /// Initialize directly in resident storage; no temporary record copy.
    ///
    /// # Safety
    /// Exclude firmware/GPU readers and writers to this allocation for the
    /// entire returned slice's lifetime. This method does not acquire a
    /// hardware access lease or establish that exclusion itself.
    pub unsafe fn bytes_mut(&mut self, allocation: &Allocation) -> Result<&mut [u8], &'static str> {
        if allocation.heap != self.id {
            return Err("apple-agx: allocation belongs to another heap");
        }
        let slab = self
            .slabs
            .get_mut(allocation.slab)
            .ok_or("apple-agx: invalid allocation slab")?;
        let end = allocation
            .offset
            .checked_add(allocation.length)
            .filter(|end| *end <= slab.cursor)
            .ok_or("apple-agx: allocation exceeds resident storage")?;
        if allocation.gpu != slab.gpu + allocation.offset as u64 {
            return Err("apple-agx: allocation address mismatch");
        }
        slab.dirty = true;
        // SAFETY: &mut heap excludes all other host slices into its retained
        // allocations; the checked allocation is entirely within owned bytes.
        Ok(unsafe {
            core::slice::from_raw_parts_mut(
                (slab.pages.as_vaddr() + allocation.offset) as *mut u8,
                end - allocation.offset,
            )
        })
    }

    /// Borrow disjoint records directly from their final resident storage.
    ///
    /// # Safety
    /// Exclude firmware/GPU access to every returned range until slices end.
    pub unsafe fn bytes_mut_many<const N: usize>(
        &mut self,
        allocations: [&Allocation; N],
    ) -> Result<[&mut [u8]; N], &'static str> {
        let mut ranges = [(0usize, 0usize); N];
        for (i, allocation) in allocations.iter().enumerate() {
            if allocation.heap != self.id {
                return Err("apple-agx: foreign firmware allocation");
            }
            let slab = self
                .slabs
                .get(allocation.slab)
                .ok_or("apple-agx: invalid allocation slab")?;
            let end = allocation
                .offset
                .checked_add(allocation.length)
                .filter(|end| *end <= slab.cursor)
                .ok_or("apple-agx: invalid allocation extent")?;
            if allocation.gpu != slab.gpu + allocation.offset as u64 {
                return Err("apple-agx: invalid allocation GPU address");
            }
            let start = slab
                .pages
                .as_vaddr()
                .checked_add(allocation.offset)
                .ok_or("apple-agx: allocation pointer overflow")?;
            let limit = slab
                .pages
                .as_vaddr()
                .checked_add(end)
                .ok_or("apple-agx: allocation pointer overflow")?;
            for &(other_start, other_end) in &ranges[..i] {
                if start < other_end && other_start < limit {
                    return Err("apple-agx: overlapping mutable firmware records");
                }
            }
            ranges[i] = (start, limit);
        }
        for allocation in allocations {
            self.slabs[allocation.slab].dirty = true;
        }
        // SAFETY: checked bounds, identity, stable addresses and disjointness
        // before creating the first slice; caller excludes hardware access.
        Ok(core::array::from_fn(|i| unsafe {
            core::slice::from_raw_parts_mut(ranges[i].0 as *mut u8, ranges[i].1 - ranges[i].0)
        }))
    }

    /// Clean only changed slabs, then order writes before mailbox publication.
    pub fn publish_writes(&mut self) {
        for slab in &mut self.slabs {
            if slab.dirty {
                arch::clean_dcache_to_poc_range(slab.pages.as_vaddr(), slab.capacity());
                slab.dirty = false;
            }
        }
        arch::io_wmb();
    }

    /// Read a firmware-shared atomic field without creating a mutable byte
    /// slice over live memory.
    ///
    /// # Safety
    /// The selected field must be an initialized naturally aligned AtomicU32
    /// in the firmware ABI. No non-atomic host accesses may race this load.
    pub unsafe fn load_u32(
        &self,
        allocation: &Allocation,
        offset: usize,
    ) -> Result<u32, &'static str> {
        if allocation.heap != self.id
            || offset
                .checked_add(4)
                .is_none_or(|end| end > allocation.length)
        {
            return Err("apple-agx: atomic field outside allocation");
        }
        let slab = self
            .slabs
            .get(allocation.slab)
            .ok_or("apple-agx: invalid atomic allocation slab")?;
        let pointer = slab
            .pages
            .as_vaddr()
            .checked_add(allocation.offset)
            .and_then(|start| start.checked_add(offset))
            .ok_or("apple-agx: atomic pointer overflow")?;
        if pointer % core::mem::align_of::<core::sync::atomic::AtomicU32>() != 0 {
            return Err("apple-agx: unaligned atomic firmware field");
        }
        // SAFETY: checked resident allocation and field bounds/alignment;
        // caller supplies the atomic ABI contract rather than borrowing bytes.
        Ok(unsafe { &*(pointer as *const core::sync::atomic::AtomicU32) }.load(Ordering::Acquire))
    }
}
