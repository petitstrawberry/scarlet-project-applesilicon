//! M1 native UAT ownership and context-zero publication.
//!
//! This is the MMU bootstrap, not a firmware InitData or rendering handshake.
//! A started owner must be retained on failure as well as success, until the
//! coprocessor AND GPU have been quiesced. ASC CPU-stop alone is insufficient.
use crate::{
    reservation::{BootRegions, Region},
    tables::PmmTables,
};
use agx_firmware::{Handoff, Wait, WaitLimit};
use agx_uat::{Half, PhysicalSpan, Protection, Root};
use core::{
    arch::asm,
    mem::size_of,
    sync::atomic::{AtomicU64, Ordering},
};
use scarlet::{time, vm};
use scarlet_driver_apple_asc::AppleAsc;

#[repr(C)]
struct ContextEntry {
    lower: AtomicU64,
    upper: AtomicU64,
}
const _: () = assert!(size_of::<ContextEntry>() == 16);
const CONTEXTS: usize = 64;

struct Mapping {
    address: usize,
}
impl Mapping {
    fn new(region: Region) -> Result<Self, &'static str> {
        Ok(Self {
            address: vm::memremap_normal(region.address, region.length)
                .map_err(|_| "apple-agx: cannot map reserved Normal memory")?,
        })
    }
}
impl Drop for Mapping {
    fn drop(&mut self) {
        vm::iounmap(self.address);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Prepared,
    Starting,
    Published,
    Failed,
}

/// Caller serializes this owner with a host mutex, before taking firmware's
/// Dekker lock. The page-table pool never frees individual live tables.
pub struct Uat {
    // Drop the raw handoff lease before its owning mapping.
    handoff: Handoff,
    tables: PmmTables,
    kernel: Root,
    lower: Root,
    work: Option<Root>,
    work_published: bool,
    ttbs: Mapping,
    _handoff_mapping: Mapping,
    state: State,
}

// SAFETY: all pointers name stable resident mappings; mutable AP access is
// serialized by &mut Uat / the owner's host mutex. Firmware uses atomic fields.
// Deliberately not Sync: this object must not bypass that host mutex.
unsafe impl Send for Uat {}

struct Clock;
impl Wait for Clock {
    fn now(&mut self) -> u64 {
        time::current_time()
    }
    fn spin(&mut self) {
        core::hint::spin_loop();
    }
}
fn limit() -> WaitLimit {
    WaitLimit::new(1_000_000, 100_000_000).expect("constant UAT timeout")
}

impl Uat {
    /// Prepare mappings and a new TTBR0 without clearing inherited TTBR1.
    ///
    /// # Safety
    /// All boot regions and the complete inherited firmware tree must remain
    /// excluded from PMM for this owner's lifetime. All CPU aliases must use
    /// Normal WB memory. No other AP UAT owner may exist. No active GPU work may
    /// race this initial handoff. Preserve the owner after startup is attempted,
    /// including its failure paths, until full hardware quiescence is proved.
    pub unsafe fn new(regions: BootRegions) -> Result<Self, &'static str> {
        let handoff_mapping = Mapping::new(regions.handoff())?;
        let ttbs = Mapping::new(regions.ttbs())?;
        // SAFETY: caller guarantees reserved residency, compatible aliases and
        // AP exclusivity; field order retains this mapping beyond the lease.
        let handoff = unsafe {
            Handoff::from_raw(handoff_mapping.address as *mut u8, regions.handoff().length)
        }
        .map_err(|_| "apple-agx: invalid handoff mapping")?;
        let mut tables = PmmTables::new();
        // SAFETY: inherited pages are borrowed, never zeroed or PMM-freed.
        unsafe {
            tables.borrow_reserved(regions.pagetables().address, regions.pagetables().length)
        }
        .map_err(|_| "apple-agx: cannot borrow firmware page tables")?;
        // Unknown inherited child addresses are rejected by TableStore rather
        // than guessed or mapped as arbitrary physical memory.
        let kernel = unsafe { Root::adopt_kernel(&tables, regions.pagetables().address) }
            .map_err(|_| "apple-agx: cannot adopt firmware TTBR1")?;
        let lower = Root::new(&mut tables, Half::User)
            .map_err(|_| "apple-agx: cannot allocate context-zero TTBR0")?;
        Ok(Self {
            handoff,
            tables,
            kernel,
            lower,
            work: None,
            work_published: false,
            ttbs,
            _handoff_mapping: handoff_mapping,
            state: State::Prepared,
        })
    }

    pub const fn state(&self) -> State {
        self.state
    }

    /// Prepare the one resident execution VM. Slot zero remains firmware-only.
    /// The runtime serializes every job through this slot until per-client VMs
    /// are implemented; no user-provided GPU address enters this interface.
    pub fn prepare_work_context(&mut self) -> Result<(), &'static str> {
        if self.state != State::Published || self.work.is_some() {
            return Err("apple-agx: execution VM preparation in invalid state");
        }
        self.work = Some(
            Root::new(&mut self.tables, Half::User)
                .map_err(|_| "apple-agx: cannot allocate execution TTBR0")?,
        );
        Ok(())
    }

    /// # Safety
    /// Retain the backing and this UAT through completion/cache retirement.
    /// The caller excludes new GPU work and has retired every previous use of
    /// execution slot 1. Existing mappings must remain unchanged. Retain all
    /// backing on an error after page-table publication too.
    pub unsafe fn map_work_lower(
        &mut self,
        address: u64,
        spans: &[PhysicalSpan],
        protection: Protection,
    ) -> Result<u64, &'static str> {
        if self.state != State::Published {
            return Err("apple-agx: UAT not published");
        }
        let root = self
            .work
            .as_mut()
            .ok_or("apple-agx: execution VM not prepared")?;
        let length = spans
            .iter()
            .try_fold(0u64, |sum, span| sum.checked_add(span.length))
            .ok_or("apple-agx: execution mapping size overflow")?;
        root.prepare(&mut self.tables, address, length)
            .map_err(|_| "apple-agx: cannot prepare execution page tables")?;
        let result = root
            .map(&mut self.tables, address, spans, protection)
            .map_err(|_| "apple-agx: invalid or occupied execution mapping");
        self.tables.clean_dirty_pages();
        if self.work_published {
            invalidate_all();
        }
        result
    }

    /// Remove GPU-only, uncached lower mappings after all uses have retired.
    ///
    /// # Safety
    /// Hold the global backing gate through return and exclude new GPU work.
    /// Every vertex/fragment/compute reference must have retired, and this range
    /// must have used GpuReadOnly/GpuReadWrite (AP_GPU, uncached). Cached firmware
    /// mappings require a separate cache flush protocol. On error retain the
    /// physical owner until hardware quiescence is proved.
    pub unsafe fn unmap_retired_work(
        &mut self,
        address: u64,
        spans: &[PhysicalSpan],
        protection: Protection,
    ) -> Result<(), &'static str> {
        if self.state != State::Published || !self.work_published {
            return Err("apple-agx: execution VM not published");
        }
        if !matches!(protection, Protection::GpuReadOnly | Protection::GpuReadWrite) {
            return Err("apple-agx: execution retirement requires GPU-only memory");
        }
        let root = self.work
            .as_mut()
            .ok_or("apple-agx: execution VM not prepared")?;
        let length = root
            .validate_mapping(&self.tables, address, spans, protection)
            .map_err(|_| "apple-agx: retired mapping identity mismatch")?;
        root
            .unmap(&mut self.tables, address, length)
            .map_err(|_| "apple-agx: invalid retired execution mapping")?;
        self.tables.clean_dirty_pages();
        invalidate_all();
        Ok(())
    }

    /// # Safety
    /// This is the first publication of slot 1 and no job may reference it
    /// before return. Retain all mapped owners even if later submission fails.
    pub unsafe fn publish_work_context(&mut self) -> Result<(), &'static str> {
        if self.state != State::Published || self.work_published {
            return Err("apple-agx: execution VM publication in invalid state");
        }
        let root = self
            .work
            .as_ref()
            .ok_or("apple-agx: execution VM not prepared")?;
        self.tables.clean_dirty_pages();
        let guard = self
            .handoff
            .lock(&mut Clock, limit())
            .map_err(|_| "apple-agx: execution VM handoff timed out")?;
        // SAFETY: the boot-reserved array has 64 entries; this driver owns
        // slot 1 exclusively. Both roots remain owned for the boot lifetime.
        let entries = unsafe { &*(self.ttbs.address as *const [ContextEntry; CONTEXTS]) };
        entries[1].lower.store(root.ttbr(1), Ordering::SeqCst);
        entries[1]
            .upper
            .store(self.kernel.ttbr(1), Ordering::SeqCst);
        drop(guard);
        invalidate_all();
        self.work_published = true;
        Ok(())
    }

    /// Start gfx-ASC before waiting for firmware's PPL magic. Publish both
    /// context-zero roots under Dekker, then invalidate stale GPU TLB entries.
    ///
    /// # Safety
    /// Power and ASC MMIO must belong to the target M1 GPU. Retain this owner
    /// after this call starts even on error. Success establishes only MMU
    /// handoff; never advertise GPU readiness until InitData/events initialize.
    pub unsafe fn start_and_publish(&mut self, asc: &AppleAsc) -> Result<(), &'static str> {
        if self.state != State::Prepared {
            return Err("apple-agx: UAT startup already attempted");
        }
        self.state = State::Starting;
        self.tables.clean_dirty_pages();
        asc.cpu_start();
        if self.handoff.initialize(&mut Clock, limit()).is_err() {
            self.state = State::Failed;
            return Err("apple-agx: firmware UAT handoff failed or timed out");
        }
        let guard = match self.handoff.lock(&mut Clock, limit()) {
            Ok(guard) => guard,
            Err(_) => {
                self.state = State::Failed;
                return Err("apple-agx: firmware UAT lock timed out");
            }
        };
        // SAFETY: BootRegions checks alignment and at least 64 * 16 bytes;
        // Mapping retains this coherent atomic array under the Dekker lease.
        let entries = unsafe { &*(self.ttbs.address as *const [ContextEntry; CONTEXTS]) };
        entries[0].lower.store(self.lower.ttbr(0), Ordering::SeqCst);
        entries[0]
            .upper
            .store(self.kernel.ttbr(0), Ordering::SeqCst);
        for entry in &entries[1..] {
            entry.lower.store(0, Ordering::Relaxed);
            entry.upper.store(0, Ordering::Relaxed);
        }
        drop(guard);
        invalidate_all();
        self.state = State::Published;
        Ok(())
    }

    /// Map caller-owned extents into the shared firmware half. Table allocation
    /// occurs during prepare; leaf publication borrows extents and copies no
    /// buffer/image payload. This cold bootstrap path invalidates all ASIDs.
    ///
    /// # Safety
    /// Retain and cache-publish every backing owner before firmware can use it,
    /// through cache flush, completion, TLB retirement and fault recovery. Do
    /// not mutate inherited firmware mappings or race another UAT writer.
    pub unsafe fn map_firmware(
        &mut self,
        address: u64,
        spans: &[PhysicalSpan],
        protection: Protection,
    ) -> Result<u64, &'static str> {
        if self.state != State::Published {
            return Err("apple-agx: UAT not published");
        }
        let length = spans
            .iter()
            .try_fold(0u64, |sum, span| sum.checked_add(span.length))
            .ok_or("apple-agx: mapping size overflow")?;
        self.kernel
            .prepare(&mut self.tables, address, length)
            .map_err(|_| "apple-agx: cannot prepare firmware page tables")?;
        let result = self
            .kernel
            .map(&mut self.tables, address, spans, protection)
            .map_err(|_| "apple-agx: invalid or occupied firmware mapping");
        // Even a rejected map may have prepared intermediate table pages.
        self.tables.clean_dirty_pages();
        invalidate_all();
        result
    }

    pub fn translate_firmware(&self, address: u64) -> Option<u64> {
        self.kernel.translate(&self.tables, address).ok()
    }

    /// Install a context-zero lower alias (for the buffer-manager page).
    ///
    /// # Safety
    /// Retain/cache-publish backing through completion and TLB retirement,
    /// exactly as required by map_firmware. No concurrent AP UAT writer.
    pub unsafe fn map_kernel_lower(
        &mut self,
        address: u64,
        spans: &[PhysicalSpan],
        protection: Protection,
    ) -> Result<u64, &'static str> {
        if self.state != State::Published {
            return Err("apple-agx: UAT not published");
        }
        let length = spans
            .iter()
            .try_fold(0u64, |sum, span| sum.checked_add(span.length))
            .ok_or("apple-agx: lower mapping size overflow")?;
        self.lower
            .prepare(&mut self.tables, address, length)
            .map_err(|_| "apple-agx: cannot prepare lower page tables")?;
        let result = self
            .lower
            .map(&mut self.tables, address, spans, protection)
            .map_err(|_| "apple-agx: invalid or occupied lower mapping");
        self.tables.clean_dirty_pages();
        invalidate_all();
        result
    }

    /// # Safety
    /// Caller has completed all GPU/firmware references and the required
    /// cached->uncached remap + FWCtl cache flush, or quiesced the whole GPU.
    /// This operation itself proves neither completion nor cache retirement.
    pub unsafe fn unmap_retired_firmware(
        &mut self,
        address: u64,
        length: u64,
    ) -> Result<(), &'static str> {
        if self.state != State::Published {
            return Err("apple-agx: UAT not published");
        }
        self.kernel
            .unmap(&mut self.tables, address, length)
            .map_err(|_| "apple-agx: invalid retired firmware mapping")?;
        self.tables.clean_dirty_pages();
        invalidate_all();
        Ok(())
    }
}

fn invalidate_all() {
    // M1 AGX listens to outer-shareable CPU TLBI broadcasts. The CPU's ordinary
    // inner-shareable invalidate helper does not retire the GPU's UAT entries.
    // Reference: Asahi mem.rs tlbi_all/sync at the pinned attribution revision.
    unsafe {
        asm!(
            ".arch armv8.4-a",
            "dsb sy",
            "tlbi vmalle1os",
            "dsb sy",
            options(nostack)
        );
    }
}
