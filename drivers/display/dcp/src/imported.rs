//! Two DART windows for direct GPU scanout; no image staging or pixel copies.

use crate::import_layout::{SLOT_BYTES, mapped_bytes, overlaps, segment_valid};
use alloc::sync::Arc;
use core::mem;
use scarlet::device::graphics::GpuLinearDisplayBacking;
use scarlet::sync::IrqSpinLock;
use scarlet_driver_apple_dart::{DartInstance, DartPageTable};

// Separate from firmware handoff (0x1000_0000), RTKit dynamic (0x3000_0000)
// and native scanouts (0x4000_0000). Refuse an occupied window at cold init.
const IMPORT_IOVA: usize = 0x6000_0000;
// apple-dart/src/lib.rs DART_PTE_VALID and DART_PTE_NO_WRITE: surfaces are RO.
const READ_ONLY: u64 = 1 | (1 << 7);

struct Slot {
    backing: GpuLinearDisplayBacking,
    bytes: usize,
}

pub struct ImportedScanouts {
    slots: [Option<Slot>; 2],
    front: Option<usize>,
    disjoint: bool,
    dcp_table: Arc<IrqSpinLock<DartPageTable>>,
    display_table: Arc<IrqSpinLock<DartPageTable>>,
    dcp: Arc<DartInstance>,
    display: Arc<DartInstance>,
    dva_base: u64,
    page: usize,
    pub faulted: bool,
}

impl ImportedScanouts {
    pub fn new(
        dcp_table: Arc<IrqSpinLock<DartPageTable>>,
        display_table: Arc<IrqSpinLock<DartPageTable>>,
        dcp: Arc<DartInstance>,
        display: Arc<DartInstance>,
        dva_base: u64,
    ) -> Result<Self, &'static str> {
        let page = 1usize << dcp.page_shift();
        if page != 16384 || dcp.page_shift() != display.page_shift() || dva_base & 0xffff_ffff != 0
        {
            return Err("apple-dcp: unsupported import DART configuration");
        }
        for table in [&dcp_table, &display_table] {
            let table = table.lock();
            for iova in (IMPORT_IOVA..IMPORT_IOVA + 2 * SLOT_BYTES).step_by(page) {
                if table.translate_iova(iova).is_some() {
                    return Err("apple-dcp: imported scanout IOVA window occupied");
                }
            }
        }
        Ok(Self {
            slots: [None, None],
            front: None,
            disjoint: false,
            dcp_table,
            display_table,
            dcp,
            display,
            dva_base,
            page,
            faulted: false,
        })
    }

    pub fn has_front(&self) -> bool {
        self.front.is_some()
    }

    pub fn native_replaced(&mut self) {
        self.front = None;
    }

    fn iova(index: usize) -> usize {
        IMPORT_IOVA + index * SLOT_BYTES
    }

    fn sync(&self) -> Result<(), &'static str> {
        // Attempt both invalidations even when the first controller fails.
        let a = self.dcp.sync_page_tables();
        let b = self.display.sync_page_tables();
        a.map_err(|_| "apple-dcp: imported DCP DART sync failed")?;
        b.map_err(|_| "apple-dcp: imported display DART sync failed")
    }

    fn unmap(&self, index: usize, bytes: usize) -> Result<(), &'static str> {
        // Both domains must lose their PTEs and cached translations before any
        // old physical owner is dropped or the fixed IOVA is reused.
        for table in [&self.dcp_table, &self.display_table] {
            let mut table = table.lock();
            for offset in (0..bytes).step_by(self.page) {
                table.unmap_page(Self::iova(index) + offset)?;
            }
        }
        self.sync()
    }

    fn map(&self, index: usize) -> Result<(), &'static str> {
        let slot = self.slots[index]
            .as_ref()
            .expect("retained import before mapping");
        let mut offset = 0;
        for segment in slot.backing.physical_segments() {
            let bytes = segment.length().min(slot.bytes - offset);
            for table in [&self.dcp_table, &self.display_table] {
                table.lock().map_contiguous(
                    Self::iova(index) + offset,
                    segment.physical_addr() as usize,
                    bytes,
                    READ_ONLY,
                )?;
            }
            offset += bytes;
            if offset == slot.bytes {
                break;
            }
        }
        self.sync()
    }

    /// Cold attachment/mapping only on a cache miss. `retired` moves physical
    /// owners out so their destructors run AFTER the caller drops DcpState lock.
    pub fn prepare(
        &mut self,
        backing: GpuLinearDisplayBacking,
        width: u32,
        height: u32,
        retired: &mut [Option<GpuLinearDisplayBacking>; 2],
    ) -> Result<(usize, u64), &'static str> {
        if self.faulted {
            return Err("apple-dcp: imported scanout fault retained");
        }
        let bytes = mapped_bytes(
            width,
            height,
            backing.stride(),
            backing.allocation_size(),
            self.page,
        )?;
        let index = self.front.map_or(0, |index| index ^ 1);
        if self.slots[index]
            .as_ref()
            .is_some_and(|slot| slot.backing == backing && slot.bytes == bytes)
        {
            if self.front.is_some() && !self.disjoint {
                return Err("apple-dcp: imported surface aliases active scanout");
            }
            return Ok((index, self.dva_base | Self::iova(index) as u64));
        }
        let mut total = 0usize;
        for segment in backing.physical_segments() {
            if !segment_valid(segment.physical_addr(), segment.length(), self.page) {
                return Err("apple-dcp: invalid imported physical extent");
            }
            total = total
                .checked_add(segment.length())
                .ok_or("apple-dcp: imported extent length overflow")?;
        }
        if total < bytes {
            return Err("apple-dcp: imported backing is incomplete");
        }
        let mut disjoint = true;
        if let Some(other) = &self.slots[index ^ 1] {
            for a in other.backing.physical_segments() {
                for b in backing.physical_segments() {
                    if overlaps(a.physical_addr(), a.length(), b.physical_addr(), b.length()) {
                        disjoint = false;
                    }
                }
            }
        }
        if self.front.is_some() && !disjoint {
            return Err("apple-dcp: imported surface aliases active scanout");
        }
        if let Some(slot) = &self.slots[index]
            && let Err(error) = self.unmap(index, slot.bytes)
        {
            self.faulted = true;
            return Err(error);
        }
        retired[0] = self.slots[index].take().map(|slot| slot.backing);
        self.disjoint = disjoint;
        // Retain the real generic physical owner BEFORE installing any PTE.
        self.slots[index] = Some(Slot { backing, bytes });
        if let Err(error) = self.map(index) {
            // No surface command references this new mapping. Roll back both
            // domains; quarantine only if removal/TLBI itself cannot be proven.
            if self.unmap(index, bytes).is_ok() {
                retired[1] = self.slots[index].take().map(|slot| slot.backing);
            } else {
                self.faulted = true;
            }
            return Err(error);
        }
        Ok((index, self.dva_base | Self::iova(index) as u64))
    }

    /// Call only after the matching D589 hardware swap completion.
    pub fn completed(&mut self, index: usize) {
        self.front = Some(index);
    }
}

impl Drop for ImportedScanouts {
    fn drop(&mut self) {
        // There is no controller-off/reset proof on driver destruction. Keep
        // the bounded owners AND page tables, rather than free live DMA memory.
        if self.slots.iter().any(Option::is_some) {
            for slot in &mut self.slots {
                if let Some(slot) = slot.take() {
                    mem::forget(slot);
                }
            }
            mem::forget(Arc::clone(&self.dcp_table));
            mem::forget(Arc::clone(&self.display_table));
        }
    }
}
