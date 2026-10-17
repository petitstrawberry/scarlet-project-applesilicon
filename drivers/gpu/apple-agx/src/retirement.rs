// SPDX-License-Identifier: GPL-2.0-only
//! Allocation-free UAT mapping retirement, including the GPU-only image path.
//!
//! Asahi Linux 94fb23346d522edf53722357c426a3e58030beea:
//! * `pgtable.rs:232-238`: FW-cache maintenance iff AP != 2 and AttrIndex == 0.
//! * `mmu.rs:645-836`: cached -> uncached -> outer TLBI -> FwCtl + handoff
//!   acknowledgement -> unmap -> outer TLBI; uncached skips the FW steps.
//! * `mem.rs:19-143`: GPU TLBs listen to outer-shareable CPU TLBI, with dsb sy.
//!
//! Native lower images use GpuReadWrite (AP2, Attr2). After exclusion and all
//! referencing GPU work has retired, they need only unmap + outer TLBI + dsb.
//! A completion stamp does NOT replace either exclusion or the final TLBI.
//! This module never owns/frees PMM pages, allocates, copies image data, or uses
//! a delay as evidence of completion. The parent must integrate Operations.
use agx_firmware::cache::{self, Acknowledgement, Invalidate, MAX_FLUSH_BYTES};
use agx_firmware::{FirmwareCompat, FlushSlot, FlushSnapshot, Wait};
use agx_uat::{PAGE_SIZE, PhysicalSpan, Protection};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Context {
    Kernel,
    User(u8),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidMapping,
    UnsupportedMemory,
    InvalidLimit,
    Timeout,
    Faulted,
    AlreadyComplete,
    Operation(&'static str),
    Cache(cache::Error),
}
impl From<cache::Error> for Error {
    fn from(error: cache::Error) -> Self {
        Self::Cache(error)
    }
}

/// Immutable borrowed mapping metadata; every physical owner is kept by parent.
#[derive(Clone, Copy, Debug)]
pub struct Mapping<'a> {
    address: u64,
    length: u64,
    context: Context,
    spans: &'a [PhysicalSpan],
    protection: Protection,
    cached: bool,
}
impl<'a> Mapping<'a> {
    /// Validate all metadata before taking a gate or touching a PTE. Spans must
    /// describe the complete live range, including whole 16KiB backing granules.
    pub fn new(
        address: u64,
        length: u64,
        context: Context,
        spans: &'a [PhysicalSpan],
        protection: Protection,
    ) -> Result<Self, Error> {
        if length == 0 || (address | length) & (PAGE_SIZE - 1) != 0 || spans.is_empty() {
            return Err(Error::InvalidMapping);
        }
        let offset = match context {
            Context::User(slot) if (1..64).contains(&slot) && address < 1 << 39 => address,
            Context::Kernel => {
                let low = address & ((1u64 << 40) - 1);
                if low < 1 << 39 || !matches!(address >> 40, 0 | 0xf | 0xff_ffff) {
                    return Err(Error::InvalidMapping);
                }
                low - (1 << 39)
            }
            _ => return Err(Error::InvalidMapping),
        };
        if offset.checked_add(length).is_none_or(|end| end > 1 << 39)
            || address.checked_add(length).is_none()
        {
            return Err(Error::InvalidMapping);
        }
        let mut total = 0u64;
        for span in spans {
            if span.length == 0
                || (span.address | span.length) & (PAGE_SIZE - 1) != 0
                || span
                    .address
                    .checked_add(span.length)
                    .is_none_or(|end| end > 1 << 40)
            {
                return Err(Error::InvalidMapping);
            }
            total = total
                .checked_add(span.length)
                .ok_or(Error::InvalidMapping)?;
        }
        if total != length {
            return Err(Error::InvalidMapping);
        }
        let pte = protection
            .pte(spans[0].address)
            .map_err(|_| Error::InvalidMapping)?;
        // Bounded to normal GPU/FW memory. MMIO mappings are not image backing.
        if !matches!((pte >> 2) & 7, 0 | 2) {
            return Err(Error::UnsupportedMemory);
        }
        let cached = cache::requires_firmware_flush(pte)?;
        Ok(Self {
            address,
            length,
            context,
            spans,
            protection,
            cached,
        })
    }
    pub const fn address(&self) -> u64 {
        self.address
    }
    pub const fn length(&self) -> u64 {
        self.length
    }
    pub const fn context(&self) -> Context {
        self.context
    }
    pub const fn spans(&self) -> &'a [PhysicalSpan] {
        self.spans
    }
    pub const fn protection(&self) -> Protection {
        self.protection
    }
    pub const fn requires_firmware_flush(&self) -> bool {
        self.cached
    }
}

/// Actual coherent FwCtl cursor loads and the matching handoff slot snapshot.
#[derive(Clone, Copy, Debug)]
pub struct FlushObservation {
    pub read: u32,
    pub write: u32,
    pub record: FlushSnapshot,
}

/// Platform effects are explicit; GPU-only image retirement calls only the
/// four required methods. Cached FW hooks are optional and fail closed.
///
/// # Safety
/// `exclude` must acquire/retain a gate excluding NEW references from ALL GPU
/// contexts/queues and CPU users of this mapping; hold it through final TLBI.
/// `poll_accesses_retired` proves ALL previously admitted GPU and FW accesses
/// stopped (both vertex/fragment stamps for a render; all applicable engines).
/// A submitted/written ring or a normal stamp on just one engine is insufficient.
/// `unmap` verifies original PA spans and removes the complete range. For a
/// cached path its effective protection is now the uncached form; preserve AP
/// and every PA while verifying that change. GPU-only protection is unchanged.
/// `tlb_sync` publishes dirty PTEs, outer-shareable GPU TLBI and final dsb sy.
/// No operation may release owners or forget them on failure. A cached user
/// slot remains exclusively bound to the same TTBR for the entire operation.
///
/// On ANY error the parent retains owners and gate, or performs a proved full
/// GPU+ASC quiescence/reset and TLB invalidation before returning from an image
/// destructor. Returning an error and letting generic backing drop is invalid.
/// A reset is an error recovery path, never required for normal image retirement.
pub unsafe trait Operations {
    fn exclude(&mut self, mapping: &Mapping<'_>) -> Result<(), &'static str>;
    fn poll_accesses_retired(&mut self, mapping: &Mapping<'_>) -> Result<bool, &'static str>;
    fn unmap(&mut self, mapping: &Mapping<'_>) -> Result<(), &'static str>;
    fn tlb_sync(&mut self, mapping: &Mapping<'_>) -> Result<(), &'static str>;

    /// Same PA/VA/AP/PXN/UXN, change only AttrIndex0 -> 2 in place; no gap.
    fn remap_uncached(&mut self, _mapping: &Mapping<'_>) -> Result<(), &'static str> {
        Err("cached retirement is not implemented")
    }
    /// Under UAT AP mutex + handoff Dekker, verify both active FW context and
    /// actual TTBR identity, with stable binding. False is valid ONLY if context
    /// switch already retired ASC cache/TLB entries, as in mmu.rs:686-708.
    fn cached_user_context_active(&mut self, _mapping: &Mapping<'_>) -> Result<bool, &'static str> {
        Err("cached user context is not implemented")
    }
    /// Exclusively lease the selected of 65 slots, write range then state=1.
    fn begin_flush(&mut self, _request: Invalidate) -> Result<(), &'static str> {
        Err("FW flush is not implemented")
    }
    /// Publish handoff writes + exact request.encode() bytes to the dedicated
    /// uncached FwCtl ring, dsb sy BEFORE Release producer, then send the existing
    /// Message::firmware_control() doorbell. Hold AP producer/slot exclusivity
    /// through acknowledgement. An ambiguous send error is NOT cancellation.
    fn publish_flush(&mut self, _request: Invalidate) -> Result<Acknowledgement, &'static str> {
        Err("FW flush is not implemented")
    }
    fn observe_flush(&mut self, _request: Invalidate) -> Result<FlushObservation, &'static str> {
        Err("FW flush is not implemented")
    }
    /// Called only after BOTH matching ring cursor and handoff state2. Apply
    /// platform ordering, then existing FlushRecord::finish() changes 2 -> 0.
    fn finish_flush(&mut self, _request: Invalidate) -> Result<(), &'static str> {
        Err("FW flush is not implemented")
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Exclude,
    Drain,
    Remap,
    RemapTlb,
    SelectFlush,
    BeginFlush,
    PublishFlush,
    WaitFlush,
    FinishFlush,
    Unmap,
    FinalTlb,
    Complete,
    Faulted,
}

/// Proof of successful protocol execution; it is not a PMM allocation owner.
#[derive(Debug)]
pub struct Reclaimed<'a> {
    mapping: Mapping<'a>,
}
impl Reclaimed<'_> {
    pub fn mapping(&self) -> &Mapping<'_> {
        &self.mapping
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Limit {
    ticks: u64,
    polls: u32,
}
impl Limit {
    pub fn new(ticks: u64, polls: u32) -> Result<Self, Error> {
        if ticks == 0 || ticks > i64::MAX as u64 || polls == 0 {
            return Err(Error::InvalidLimit);
        }
        Ok(Self { ticks, polls })
    }
}

/// Resumable bounded state, with no destructor that releases a gate or owner.
/// A timeout leaves the live state/record intact; a platform/protocol error
/// poisons it, because partially published operations must not be replayed.
pub struct Retirement<'a> {
    mapping: Mapping<'a>,
    compat: FirmwareCompat,
    phase: Phase,
    flushed: u64,
    request: Option<Invalidate>,
    ack: Option<Acknowledgement>,
}
impl<'a> Retirement<'a> {
    pub const fn new(mapping: Mapping<'a>, compat: FirmwareCompat) -> Self {
        Self {
            mapping,
            compat,
            phase: Phase::Exclude,
            flushed: 0,
            request: None,
            ack: None,
        }
    }
    pub const fn phase(&self) -> Phase {
        self.phase
    }

    /// One bounded step. Keep the SAME Operations instance, gate, mapping and
    /// physical owners until success or proved fault recovery. No busy wait.
    pub fn poll(&mut self, ops: &mut impl Operations) -> Result<Option<Reclaimed<'a>>, Error> {
        let phase = self.phase;
        // An error in a hardware-effect hook may have had partial effects.
        self.phase = Phase::Faulted;
        let op = Error::Operation;
        self.phase = match phase {
            Phase::Exclude => {
                ops.exclude(&self.mapping).map_err(op)?;
                Phase::Drain
            }
            Phase::Drain => {
                if !ops.poll_accesses_retired(&self.mapping).map_err(op)? {
                    Phase::Drain
                } else if self.mapping.cached {
                    Phase::Remap
                } else {
                    Phase::Unmap
                }
            }
            Phase::Remap => {
                ops.remap_uncached(&self.mapping).map_err(op)?;
                Phase::RemapTlb
            }
            Phase::RemapTlb => {
                ops.tlb_sync(&self.mapping).map_err(op)?;
                Phase::SelectFlush
            }
            Phase::SelectFlush => {
                if matches!(self.mapping.context, Context::User(_))
                    && !ops.cached_user_context_active(&self.mapping).map_err(op)?
                {
                    Phase::Unmap
                } else {
                    Phase::BeginFlush
                }
            }
            Phase::BeginFlush => {
                let slot = match self.mapping.context {
                    Context::Kernel => FlushSlot::KERNEL,
                    Context::User(slot) => {
                        FlushSlot::context(u32::from(slot)).map_err(|_| Error::InvalidMapping)?
                    }
                };
                let size = (self.mapping.length - self.flushed).min(MAX_FLUSH_BYTES);
                let request =
                    Invalidate::new(self.compat, slot, self.mapping.address + self.flushed, size)?;
                self.request = Some(request);
                ops.begin_flush(request).map_err(op)?;
                Phase::PublishFlush
            }
            Phase::PublishFlush => {
                let request = self.request.ok_or(Error::Faulted)?;
                let ack = ops.publish_flush(request).map_err(op)?;
                if ack.request() != request {
                    return Err(Error::Cache(cache::Error::RecordMismatch));
                }
                self.ack = Some(ack);
                Phase::WaitFlush
            }
            Phase::WaitFlush => {
                let request = self.request.ok_or(Error::Faulted)?;
                let observation = ops.observe_flush(request).map_err(op)?;
                if self.ack.ok_or(Error::Faulted)?.poll(
                    observation.read,
                    observation.write,
                    observation.record,
                )? {
                    Phase::FinishFlush
                } else {
                    Phase::WaitFlush
                }
            }
            Phase::FinishFlush => {
                let request = self.request.ok_or(Error::Faulted)?;
                ops.finish_flush(request).map_err(op)?;
                self.flushed += request.size();
                self.request = None;
                self.ack = None;
                if self.flushed < self.mapping.length {
                    Phase::BeginFlush
                } else {
                    Phase::Unmap
                }
            }
            Phase::Unmap => {
                ops.unmap(&self.mapping).map_err(op)?;
                Phase::FinalTlb
            }
            Phase::FinalTlb => {
                ops.tlb_sync(&self.mapping).map_err(op)?;
                self.phase = Phase::Complete;
                return Ok(Some(Reclaimed {
                    mapping: self.mapping,
                }));
            }
            Phase::Complete => {
                self.phase = Phase::Complete;
                return Err(Error::AlreadyComplete);
            }
            Phase::Faulted => return Err(Error::Faulted),
        };
        Ok(None)
    }

    pub fn run(
        &mut self,
        ops: &mut impl Operations,
        wait: &mut impl Wait,
        limit: Limit,
    ) -> Result<Reclaimed<'a>, Error> {
        let start = wait.now();
        for _ in 0..limit.polls {
            if wait.now().wrapping_sub(start) >= limit.ticks {
                return Err(Error::Timeout);
            }
            if let Some(reclaimed) = self.poll(ops)? {
                return Ok(reclaimed);
            }
            wait.spin();
        }
        Err(Error::Timeout)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use agx_firmware::{Handoff, PPL_MAGIC, WaitLimit, wire::FwCtlChannelState};
    use agx_uat::{Half, Root, Table, TableStore};
    use alloc::{boxed::Box, vec::Vec};
    use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

    #[derive(Default)]
    struct Clock(u64);
    impl Wait for Clock {
        fn now(&mut self) -> u64 {
            self.0
        }
        fn spin(&mut self) {
            self.0 += 1;
        }
    }
    #[derive(Default)]
    struct Tables(Vec<Box<Table>>);
    // SAFETY: each Box is a stable unique resident table; synthetic physical
    // addresses identify only those boxes. This test has one CPU table writer.
    unsafe impl TableStore for Tables {
        fn allocate_zeroed(&mut self) -> Result<u64, agx_uat::Error> {
            self.0.push(Box::new(Table::zeroed()));
            Ok(self.0.len() as u64 * PAGE_SIZE)
        }
        fn table(&self, physical: u64) -> Option<&Table> {
            if physical == 0 || physical % PAGE_SIZE != 0 {
                return None;
            }
            self.0
                .get((physical / PAGE_SIZE - 1) as usize)
                .map(|table| &**table)
        }
        fn mark_dirty(&mut self, _: u64) {}
    }
    #[repr(align(8))]
    struct Resident([u8; Handoff::SIZE]);
    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Event {
        Gate,
        Remap,
        Tlb,
        Begin(u64, u64),
        Publish,
        Finish,
        Unmap,
    }
    struct Ops {
        root: Root,
        tables: Tables,
        handoff: Handoff,
        memory: Box<Resident>,
        ring: FwCtlChannelState,
        events: Vec<Event>,
        gate: bool,
        vertex: AtomicU32,
        fragment: AtomicU32,
        auto_ack: bool,
        send_error: bool,
        final_tlb_error: bool,
        active_user: bool,
        unmapped: bool,
    }
    impl Ops {
        fn new(mapping: Mapping<'_>) -> Self {
            let mut tables = Tables::default();
            let half = if matches!(mapping.context, Context::Kernel) {
                Half::Kernel
            } else {
                Half::User
            };
            let mut root = Root::new(&mut tables, half).unwrap();
            root.prepare(&mut tables, mapping.address, mapping.length)
                .unwrap();
            root.map(
                &mut tables,
                mapping.address,
                mapping.spans,
                mapping.protection,
            )
            .unwrap();
            let mut memory = Box::new(Resident([0; Handoff::SIZE]));
            // SAFETY: naturally aligned resident wire atomics; emulate only
            // firmware-owned magic before AP handoff initialization.
            unsafe {
                (&*(memory.0.as_ptr().add(8) as *const AtomicU64))
                    .store(PPL_MAGIC, Ordering::Relaxed);
            }
            let mut handoff =
                unsafe { Handoff::from_raw(memory.0.as_mut_ptr(), Handoff::SIZE) }.unwrap();
            handoff
                .initialize(&mut Clock::default(), WaitLimit::new(100, 100).unwrap())
                .unwrap();
            Self {
                root,
                tables,
                handoff,
                memory,
                ring: FwCtlChannelState {
                    read_ptr: AtomicU32::new(0),
                    pad_04: [0; 12],
                    write_ptr: AtomicU32::new(0),
                    pad_14: [0; 12],
                },
                events: Vec::with_capacity(32),
                gate: false,
                vertex: AtomicU32::new(0),
                fragment: AtomicU32::new(0),
                auto_ack: true,
                send_error: false,
                final_tlb_error: false,
                active_user: true,
                unmapped: false,
            }
        }
        fn complete_jobs(&self) {
            self.vertex.store(0x100, Ordering::Release);
            self.fragment.store(0x100, Ordering::Release);
        }
        fn complete_flush(&mut self, slot: FlushSlot) {
            // SAFETY: only the simulated firmware side changes state=1 to 2.
            // AP reads through existing Handoff atomics; backing stays pinned.
            unsafe {
                (&*(self
                    .memory
                    .0
                    .as_ptr()
                    .add(0x20 + slot.index() as usize * 0x18)
                    as *const AtomicU64))
                    .store(2, Ordering::Release);
            }
            self.ring.read_ptr.store(
                self.ring.write_ptr.load(Ordering::Acquire),
                Ordering::Release,
            );
        }
    }
    // SAFETY: no actual device; every hook below operates on the resident real
    // UAT/handoff records. Separate stamps model the two external GPU engines.
    unsafe impl Operations for Ops {
        fn exclude(&mut self, _: &Mapping<'_>) -> Result<(), &'static str> {
            assert!(!self.gate);
            self.gate = true;
            self.events.push(Event::Gate);
            Ok(())
        }
        fn poll_accesses_retired(&mut self, _: &Mapping<'_>) -> Result<bool, &'static str> {
            assert!(self.gate);
            Ok(self.vertex.load(Ordering::Acquire) == 0x100
                && self.fragment.load(Ordering::Acquire) == 0x100)
        }
        fn unmap(&mut self, mapping: &Mapping<'_>) -> Result<(), &'static str> {
            assert!(self.gate);
            let mut offset = 0u64;
            for span in mapping.spans {
                for page in (0..span.length).step_by(PAGE_SIZE as usize) {
                    assert_eq!(
                        self.root
                            .translate(&self.tables, mapping.address + offset + page)
                            .unwrap(),
                        span.address + page
                    );
                }
                offset += span.length;
            }
            self.root
                .unmap(&mut self.tables, mapping.address, mapping.length)
                .unwrap();
            self.events.push(Event::Unmap);
            self.unmapped = true;
            Ok(())
        }
        fn tlb_sync(&mut self, _: &Mapping<'_>) -> Result<(), &'static str> {
            self.events.push(Event::Tlb);
            if self.unmapped && self.final_tlb_error {
                Err("final TLBI failed")
            } else {
                Ok(())
            }
        }
        fn remap_uncached(&mut self, mapping: &Mapping<'_>) -> Result<(), &'static str> {
            assert!(self.gate);
            assert_eq!(mapping.protection, Protection::FirmwarePrivateReadWrite);
            self.root
                .reprotect(
                    &mut self.tables,
                    mapping.address,
                    mapping.length,
                    mapping.protection,
                    Protection::FirmwareSharedReadWrite,
                )
                .unwrap();
            for span in mapping.spans {
                assert!(span.address < 1 << 40);
            }
            self.events.push(Event::Remap);
            Ok(())
        }
        fn cached_user_context_active(&mut self, _: &Mapping<'_>) -> Result<bool, &'static str> {
            Ok(self.active_user)
        }
        fn begin_flush(&mut self, request: Invalidate) -> Result<(), &'static str> {
            self.handoff
                .flush(request.slot())
                .unwrap()
                .begin(request.address(), request.size())
                .unwrap();
            self.events
                .push(Event::Begin(request.address(), request.size()));
            Ok(())
        }
        fn publish_flush(&mut self, request: Invalidate) -> Result<Acknowledgement, &'static str> {
            let before = self.ring.write_ptr.load(Ordering::Acquire);
            let ack = request.acknowledgement(before).unwrap();
            assert_eq!(request.encode().len(), 0x14);
            self.ring.write_ptr.store(ack.producer(), Ordering::Release);
            self.events.push(Event::Publish);
            if self.send_error {
                return Err("ambiguous mailbox failure");
            }
            if self.auto_ack {
                self.complete_flush(request.slot());
            }
            Ok(ack)
        }
        fn observe_flush(&mut self, request: Invalidate) -> Result<FlushObservation, &'static str> {
            Ok(FlushObservation {
                read: self.ring.read_ptr.load(Ordering::Acquire),
                write: self.ring.write_ptr.load(Ordering::Acquire),
                record: self.handoff.flush(request.slot()).unwrap().snapshot(),
            })
        }
        fn finish_flush(&mut self, request: Invalidate) -> Result<(), &'static str> {
            self.handoff
                .flush(request.slot())
                .unwrap()
                .finish()
                .unwrap();
            self.events.push(Event::Finish);
            Ok(())
        }
    }
    fn limit() -> Limit {
        Limit::new(1000, 1000).unwrap()
    }
    const VA: u64 = 0xffff_ffa0_0000_0000;

    #[test]
    fn gpu_only_images_wait_for_both_stamps_and_unmap_without_any_fw_flush() {
        let spans = [
            PhysicalSpan {
                address: 0x10_0000,
                length: PAGE_SIZE,
            },
            PhysicalSpan {
                address: 0x80_0000,
                length: PAGE_SIZE,
            },
        ];
        let mapping = Mapping::new(
            0x4000,
            0x8000,
            Context::User(1),
            &spans,
            Protection::GpuReadWrite,
        )
        .unwrap();
        assert!(!mapping.requires_firmware_flush());
        let mut ops = Ops::new(mapping);
        let mut retirement = Retirement::new(mapping, FirmwareCompat::V13_5);
        assert!(retirement.poll(&mut ops).unwrap().is_none());
        assert!(ops.gate);
        ops.vertex.store(0x100, Ordering::Release);
        assert!(retirement.poll(&mut ops).unwrap().is_none());
        assert_eq!(retirement.phase(), Phase::Drain);
        assert_eq!(ops.root.translate(&ops.tables, 0x4000).unwrap(), 0x10_0000);
        ops.fragment.store(0x100, Ordering::Release);
        let proof = retirement
            .run(&mut ops, &mut Clock::default(), limit())
            .unwrap();
        assert_eq!(proof.mapping().length(), 0x8000);
        assert_eq!(ops.events, [Event::Gate, Event::Unmap, Event::Tlb]);
        assert!(ops.root.translate(&ops.tables, 0x4000).is_err());
    }

    #[test]
    fn fw_cached_mapping_reprotects_then_acknowledges_before_unmapping() {
        for compat in [FirmwareCompat::V12_3, FirmwareCompat::V13_5] {
            let spans = [PhysicalSpan {
                address: 0x10_0000,
                length: 0x8000,
            }];
            let mapping = Mapping::new(
                VA,
                0x8000,
                Context::Kernel,
                &spans,
                Protection::FirmwarePrivateReadWrite,
            )
            .unwrap();
            let mut ops = Ops::new(mapping);
            ops.complete_jobs();
            Retirement::new(mapping, compat)
                .run(&mut ops, &mut Clock::default(), limit())
                .unwrap();
            assert_eq!(
                ops.events,
                [
                    Event::Gate,
                    Event::Remap,
                    Event::Tlb,
                    Event::Begin(VA, 0x8000),
                    Event::Publish,
                    Event::Finish,
                    Event::Unmap,
                    Event::Tlb
                ]
            );
            assert_eq!(
                ops.handoff
                    .flush(FlushSlot::KERNEL)
                    .unwrap()
                    .snapshot()
                    .state,
                0
            );
        }
    }

    #[test]
    fn timeout_retains_pending_record_and_resumes_without_republishing() {
        let spans = [PhysicalSpan {
            address: 0x10_0000,
            length: PAGE_SIZE,
        }];
        let mapping = Mapping::new(
            VA,
            PAGE_SIZE,
            Context::Kernel,
            &spans,
            Protection::FirmwarePrivateReadWrite,
        )
        .unwrap();
        let mut ops = Ops::new(mapping);
        ops.complete_jobs();
        ops.auto_ack = false;
        let mut state = Retirement::new(mapping, FirmwareCompat::V13_5);
        assert!(matches!(
            state.run(&mut ops, &mut Clock::default(), Limit::new(20, 20).unwrap()),
            Err(Error::Timeout)
        ));
        assert_eq!(state.phase(), Phase::WaitFlush);
        assert!(ops.gate && !ops.unmapped);
        assert_eq!(
            ops.handoff
                .flush(FlushSlot::KERNEL)
                .unwrap()
                .snapshot()
                .state,
            1
        );
        assert_eq!(
            ops.root.translate(&ops.tables, VA).unwrap(),
            spans[0].address
        );
        ops.complete_flush(FlushSlot::KERNEL);
        state.run(&mut ops, &mut Clock::default(), limit()).unwrap();
        assert_eq!(
            ops.events
                .iter()
                .filter(|event| **event == Event::Publish)
                .count(),
            1
        );
    }

    #[test]
    fn ambiguous_send_and_final_tlb_failure_cannot_produce_reclaim_proof() {
        let spans = [PhysicalSpan {
            address: 0x10_0000,
            length: PAGE_SIZE,
        }];
        let mapping = Mapping::new(
            VA,
            PAGE_SIZE,
            Context::Kernel,
            &spans,
            Protection::FirmwarePrivateReadWrite,
        )
        .unwrap();
        let mut ops = Ops::new(mapping);
        ops.complete_jobs();
        ops.send_error = true;
        let mut state = Retirement::new(mapping, FirmwareCompat::V13_5);
        assert!(matches!(
            state.run(&mut ops, &mut Clock::default(), limit()),
            Err(Error::Operation(_))
        ));
        assert_eq!(state.phase(), Phase::Faulted);
        assert!(ops.gate && !ops.unmapped);
        assert_eq!(
            ops.handoff
                .flush(FlushSlot::KERNEL)
                .unwrap()
                .snapshot()
                .state,
            1
        );
        assert!(matches!(state.poll(&mut ops), Err(Error::Faulted)));
        let mapping = Mapping::new(
            0x4000,
            PAGE_SIZE,
            Context::User(1),
            &spans,
            Protection::GpuReadWrite,
        )
        .unwrap();
        let mut ops = Ops::new(mapping);
        ops.complete_jobs();
        ops.final_tlb_error = true;
        assert!(matches!(
            Retirement::new(mapping, FirmwareCompat::V13_5).run(
                &mut ops,
                &mut Clock::default(),
                limit()
            ),
            Err(Error::Operation(_))
        ));
        assert!(ops.gate && ops.unmapped);
    }

    #[test]
    fn large_fw_flush_chunks_never_truncate_u16_page_count() {
        let length = MAX_FLUSH_BYTES + PAGE_SIZE;
        let spans = [PhysicalSpan {
            address: 0x1000_0000,
            length,
        }];
        let mapping = Mapping::new(
            VA,
            length,
            Context::Kernel,
            &spans,
            Protection::FirmwarePrivateReadWrite,
        )
        .unwrap();
        let mut ops = Ops::new(mapping);
        ops.complete_jobs();
        Retirement::new(mapping, FirmwareCompat::V13_5)
            .run(&mut ops, &mut Clock::default(), limit())
            .unwrap();
        let chunks: Vec<_> = ops
            .events
            .iter()
            .filter_map(|event| match event {
                Event::Begin(address, size) => Some((*address, *size)),
                _ => None,
            })
            .collect();
        assert_eq!(
            chunks,
            [(VA, MAX_FLUSH_BYTES), (VA + MAX_FLUSH_BYTES, PAGE_SIZE)]
        );
        assert_eq!(
            ops.events
                .iter()
                .filter(|event| **event == Event::Unmap)
                .count(),
            1
        );
    }

    #[test]
    fn invalid_span_context_and_device_memory_are_rejected_before_effects() {
        let spans = [PhysicalSpan {
            address: 0x10_0000,
            length: PAGE_SIZE,
        }];
        for context in [Context::User(0), Context::User(64)] {
            assert!(
                Mapping::new(0x4000, PAGE_SIZE, context, &spans, Protection::GpuReadWrite).is_err()
            );
        }
        assert!(
            Mapping::new(
                0x4000,
                PAGE_SIZE * 2,
                Context::User(1),
                &spans,
                Protection::GpuReadWrite
            )
            .is_err()
        );
        assert!(
            Mapping::new(
                VA,
                PAGE_SIZE,
                Context::Kernel,
                &spans,
                Protection::FirmwareMmioReadWrite
            )
            .is_err()
        );
        assert!(
            Mapping::new(
                0x4001,
                PAGE_SIZE,
                Context::User(1),
                &spans,
                Protection::GpuReadWrite
            )
            .is_err()
        );
        assert!(
            Mapping::new(
                0x4000,
                PAGE_SIZE,
                Context::User(1),
                &[PhysicalSpan {
                    address: 1 << 40,
                    length: PAGE_SIZE
                }],
                Protection::GpuReadWrite
            )
            .is_err()
        );
    }
}
