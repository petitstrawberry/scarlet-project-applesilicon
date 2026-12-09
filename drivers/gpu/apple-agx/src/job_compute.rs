// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Source-defined, shader-free compute queue probe. This submits a real CDM
//! STREAM_TERMINATE work item and waits for its CPU stamp; it clears no pixels
//! and must never enable the SGFX GPU-clear/QUEUE capability by itself.
use crate::workqueue::{RetiredBatch, WorkQueue};
use agx_submit_wire::{
    Error, Firmware, GpuRange, Le64, Stamp, address,
    compute::{self, Resources, Submission},
    microsequence::{self, Event},
    queue::{self, Pipe, RingState, RunQueue},
};
use core::{marker::PhantomData, sync::atomic::AtomicU32};

pub const CONTROL_SIZE: usize = 8;
/// Mesa's encoder reserves 0x800 trailing bytes for stream overreads. Keeping
/// an entire UAT page here is cheap and avoids an extra small physical owner.
pub const CONTROL_RESIDENT_SIZE: usize = 0x4000;
pub const RING_ENTRIES: usize = 4;

pub struct Region<'a> {
    pub gpu: u64,
    pub bytes: &'a mut [u8],
}
/// All buffers must be disjoint, resident and already zeroed. The caller's PMM
/// normally provides that zeroing. Firmware/GPU must not see any address yet.
/// State/stamps/notifier/threshold/ring are coherent firmware shared memory;
/// private descriptors/streams need explicit cache publication before submit.
pub struct ProbeMemory<'a> {
    pub queue_info: Region<'a>,
    pub queue_scratch: Region<'a>,
    pub context: Region<'a>,
    pub notifier_list: Region<'a>,
    pub state: Region<'a>,
    pub ring: Region<'a>,
    pub notifier: Region<'a>,
    pub threshold: Region<'a>,
    pub stamp: Region<'a>,
    pub fw_stamp: Region<'a>,
    pub timestamps: Region<'a>,
    pub job: Region<'a>,
    pub microsequence: Region<'a>,
    pub control: Region<'a>,
    pub preemption: Region<'a>,
}
#[derive(Clone, Copy, Debug)]
pub struct ProbeConfig {
    pub firmware: Firmware,
    /// A real, published UAT context whose lower mappings include control and
    /// preemption and whose upper mappings include all firmware descriptors.
    pub vm_slot: u32,
    pub event_slot: u32,
    pub generation: u32,
    pub stats_compute: u64,
    pub usc_base: u64,
}

pub struct TerminatingComputeProbe<'a> {
    queue: WorkQueue<'a>,
    job: u64,
    dirty: [(usize, usize); 15],
    submitted: bool,
    // Preserve the borrow of every supplied resident buffer, including those
    // referred to only by GPU addresses rather than by WorkQueue references.
    _memory: PhantomData<&'a mut [u8]>,
}
impl TerminatingComputeProbe<'_> {
    /// Clean these CPU ranges to PoC, then issue the architecture write barrier
    /// before publish. Initialization uses final resident storage, no staging.
    pub fn dirty_ranges(&self) -> impl Iterator<Item = (usize, usize)> + '_ {
        self.dirty.iter().copied()
    }
    pub fn expected_stamp(&self) -> Stamp {
        Stamp::new(0x100).unwrap()
    }
    /// # Safety
    /// All dirty ranges/UAT writes have been published, the Pipe channel has a
    /// reserved slot, and every supplied buffer/event lease will stay resident
    /// through completion and cache/TLB retirement, including any send failure.
    pub unsafe fn publish(&mut self) -> Result<RunQueue, Error> {
        if self.submitted {
            return Err(Error::InvalidValue);
        }
        let message = self.queue.publish(&[self.job])?;
        self.submitted = true;
        Ok(message)
    }
    pub fn poll(&mut self) -> Result<Option<RetiredBatch>, Error> {
        self.queue.poll_retired()
    }
    pub fn fail(&mut self) {
        self.queue.mark_faulted();
    }
}

fn check(r: &Region<'_>, size: usize, align: usize) -> Result<(), Error> {
    if r.bytes.len() < size {
        return Err(Error::BufferTooSmall);
    }
    if r.bytes.as_ptr() as usize & (align - 1) != 0 {
        return Err(Error::InvalidAddress);
    }
    GpuRange {
        address: r.gpu,
        length: size,
    }
    .validate(align as u64)
}

/// Build the complete resident descriptor chain for one real compute work item.
/// No allocations, copies of BO payloads, firmware channel mutations or RTKit
/// calls. The parent reserves/maps the buffers and owns channel/IRQ handling.
///
/// # Safety
/// Every region must actually map the stated GPU address into config.vm_slot,
/// including its firmware-visible upper half. All regions are initially zero,
/// disjoint CPU/GPU memory with the coherence attributes documented above.
/// The event slot is exclusively leased. Do not drop this probe or reuse any
/// buffer after publish until hardware is quiescent/cache-TLB retirement done.
/// This constructor validates wire bounds, not the actual hardware mappings.
pub unsafe fn prepare_terminating_probe<'a>(
    m: ProbeMemory<'a>,
    c: ProbeConfig,
) -> Result<TerminatingComputeProbe<'a>, Error> {
    let f = c.firmware;
    let regions = [
        (&m.queue_info, queue::info_size(f), 4),
        (&m.queue_scratch, queue::GPU_SCRATCH_SIZE, 4),
        (&m.context, queue::CONTEXT_SIZE, 4),
        (&m.notifier_list, queue::NOTIFIER_LIST_SIZE, 4),
        (&m.state, queue::STATE_SIZE, 4),
        (&m.ring, RING_ENTRIES * 8, 8),
        (&m.notifier, queue::notifier_size(f), 4),
        (&m.threshold, 8, 8),
        (&m.stamp, 4, 4),
        (&m.fw_stamp, 4, 4),
        (&m.timestamps, 16, 8),
        (&m.job, compute::job_size(f), 4),
        (&m.microsequence, microsequence::compute_size(f), 4),
        (&m.control, CONTROL_RESIDENT_SIZE, 4),
        (&m.preemption, compute::PREEMPT_SIZE, 64),
    ];
    for (r, size, align) in regions {
        check(r, size, align)?;
    }
    // Reject aliases before the first write, even if represented through the
    // canonical and 44-bit spellings of the same firmware virtual address.
    for i in 0..regions.len() {
        for j in 0..i {
            let (a, asz, _) = regions[i];
            let (b, bsz, _) = regions[j];
            let av = a.gpu & ((1 << 40) - 1);
            let bv = b.gpu & ((1 << 40) - 1);
            if av < bv + bsz as u64 && bv < av + asz as u64 {
                return Err(Error::InvalidValue);
            }
            let av = a.bytes.as_ptr() as usize;
            let bv = b.bytes.as_ptr() as usize;
            if av < bv + bsz && bv < av + asz {
                return Err(Error::InvalidValue);
            }
        }
    }
    address(c.stats_compute, 4)?;
    address(c.usc_base, 1 << 32)?;
    if c.vm_slot >= 64 || c.event_slot >= 128 {
        return Err(Error::InvalidValue);
    }
    let dirty = regions.map(|(r, size, _)| (r.bytes.as_ptr() as usize, size));
    let value = Stamp::new(0).unwrap().next();
    let e = Event {
        queue: m.queue_info.gpu,
        stats: c.stats_compute,
        vm_slot: c.vm_slot,
        generation: c.generation,
        sequence: 1,
        uuid: c.generation,
        counter: 0,
        fw_stamp: m.fw_stamp.gpu,
        value,
        notifier_buffer: m.notifier.gpu + 0xa8,
    };
    // This preflight includes USC/control/preempt lower-half and arithmetic
    // bounds before exposing any descriptor. encode writes only resident data.
    compute::encode(
        m.job.bytes,
        m.microsequence.bytes,
        f,
        Submission {
            job: m.job.gpu,
            microsequence: m.microsequence.gpu,
            notifier: m.notifier.gpu,
            event: e,
            stamp: m.stamp.gpu,
            event_slot: c.event_slot,
            client_sequence: c.generation as u8,
            flush_stamps: true,
        },
        Resources {
            preemption: GpuRange {
                address: m.preemption.gpu,
                length: compute::PREEMPT_SIZE,
            },
            control_stream: GpuRange {
                address: m.control.gpu,
                length: CONTROL_SIZE,
            },
            usc_base: c.usc_base,
            timestamps: m.timestamps.gpu,
            samplers: 0,
            sampler_count: 0,
        },
        &[],
    )?;
    // Mesa genxml/cmdbuf.xml: CDM Block Type Stream Terminate=2, bits 29..31,
    // packet size=8. No opcode, shader or success signal is invented here.
    m.control.bytes[..CONTROL_SIZE].copy_from_slice(&[0, 0, 0, 0x40, 0, 0, 0, 0]);
    queue::encode_info(
        m.queue_info.bytes,
        f,
        queue::QueueAddresses {
            state: m.state.gpu,
            ring: m.ring.gpu,
            notifier_list: m.notifier_list.gpu,
            gpu_scratch: m.queue_scratch.gpu,
            context: m.context.gpu,
        },
        c.generation,
        0,
    )?;
    queue::initialize_state(m.state.bytes, RING_ENTRIES as u32)?;
    queue::initialize_context(m.context.bytes)?;
    queue::initialize_notifier_list(m.notifier_list.bytes, m.notifier_list.gpu)?;
    queue::initialize_notifier(m.notifier.bytes, f, m.threshold.gpu, c.generation)?;
    m.threshold.bytes[..8].copy_from_slice(&1u64.to_le_bytes());
    // All large scratch/preemption buffers and unused ring entries remain the
    // original PMM zeros. Do not clear a second time on this boot-only path.
    let state_ptr = m.state.bytes.as_ptr().cast::<RingState>();
    let stamp_ptr = m.stamp.bytes.as_ptr().cast::<AtomicU32>();
    let ring_ptr = m.ring.bytes.as_mut_ptr().cast::<Le64>();
    // SAFETY: ABI alignments/bounds and disjointness checked; caller grants
    // resident coherent access for all buffers through the returned lifetime.
    let queue = unsafe {
        WorkQueue::new(
            &*state_ptr,
            core::slice::from_raw_parts_mut(ring_ptr, RING_ENTRIES),
            &*stamp_ptr,
            m.queue_info.gpu,
            Pipe::Compute,
            c.event_slot,
        )
    }?;
    Ok(TerminatingComputeProbe {
        queue,
        job: m.job.gpu,
        dirty,
        submitted: false,
        _memory: PhantomData,
    })
}
