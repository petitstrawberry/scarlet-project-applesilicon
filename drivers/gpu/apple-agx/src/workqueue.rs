// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Resident, single-producer G13 firmware work queue. Descriptor/job/BO owners
//! belong to the caller; this type borrows resident state and never allocates.
//! A single in-flight batch simplifies initial bringup and makes slot/stamp
//! lifetime explicit. No queue command or attachment may be freed on a timeout.
use agx_submit_wire::{
    Error, Le64, Stamp, address,
    queue::{Pipe, RingState, RunQueue, free_slots},
};
use core::sync::atomic::{AtomicU32, Ordering};

#[derive(Debug)]
pub struct RetiredBatch {
    pub end: u32,
    pub value: Stamp,
}

pub struct WorkQueue<'a> {
    state: &'a RingState,
    ring: &'a mut [Le64],
    stamp: &'a AtomicU32,
    queue: u64,
    pipe: Pipe,
    event_slot: u32,
    write: u32,
    free: u32,
    last: Stamp,
    pending: Option<RetiredBatch>,
    new: bool,
    faulted: bool,
}
impl<'a> WorkQueue<'a> {
    /// # Safety
    /// State, ring and stamp must be resident coherent/uncached host mappings
    /// of the buffers referenced by the firmware QueueInfo; their CPU aliases
    /// must not conflict with another producer or with a cached mapping. The
    /// caller owns the firmware event slot for this queue until it is stopped.
    /// Firmware may mutate only RingState atomics and the stamp, never the ring
    /// entries. Retain all mappings/owners through quiescence even on failure.
    pub unsafe fn new(
        state: &'a RingState,
        ring: &'a mut [Le64],
        stamp: &'a AtomicU32,
        queue: u64,
        pipe: Pipe,
        event_slot: u32,
    ) -> Result<Self, Error> {
        address(queue, 4)?;
        if ring.len() < 2
            || ring.len() > 0x10000
            || state.ring_size != ring.len() as u32
            || event_slot >= 128
        {
            return Err(Error::InvalidValue);
        }
        if state.cpu_wptr.load(Ordering::Acquire) != 0
            || state.gpu_doneptr.load(Ordering::Acquire) != 0
            || state.gpu_rptr.load(Ordering::Acquire) != 0
        {
            return Err(Error::CorruptRing);
        }
        let last = Stamp::new(stamp.load(Ordering::Acquire))?;
        Ok(Self {
            state,
            ring,
            stamp,
            queue,
            pipe,
            event_slot,
            write: 0,
            free: 0,
            last,
            pending: None,
            new: true,
            faulted: false,
        })
    }

    pub fn next_stamp(&self) -> Stamp {
        self.last.next()
    }
    pub fn pending(&self) -> bool {
        self.pending.is_some()
    }
    pub fn is_faulted(&self) -> bool {
        self.faulted
    }

    /// Publish previously encoded, validated jobs. The caller must reserve the
    /// destination Pipe-channel slot and retain every job/BO before calling.
    /// Before this call, clean dirty private job/microsequence cache lines and
    /// complete UAT publication. The ring itself must be coherently mapped.
    /// Return RunQueue must be sent to that pipe channel, followed by its RTKit
    /// doorbell. A send failure requires fault/quiescence, never rollback/free.
    pub fn publish(&mut self, commands: &[u64]) -> Result<RunQueue, Error> {
        if self.faulted {
            return Err(Error::CorruptRing);
        }
        if self.pending.is_some() {
            return Err(Error::RingFull);
        }
        if commands.is_empty() {
            return Err(Error::InvalidValue);
        }
        if commands.len() > free_slots(self.write, self.free, self.ring.len() as u32)? as usize {
            return Err(Error::RingFull);
        }
        for a in commands {
            address(*a, 4)?;
        }
        let value = self.last.next();
        let size = self.ring.len() as u32;
        for a in commands {
            self.ring[self.write as usize] = Le64::new(*a);
            self.write = (self.write + 1) % size;
        }
        // Retention state precedes the first firmware-visible producer update.
        self.pending = Some(RetiredBatch {
            end: self.write,
            value,
        });
        self.last = value;
        publication_barrier();
        self.state.cpu_wptr.store(self.write, Ordering::Release);
        let message = RunQueue {
            pipe: self.pipe,
            queue: self.queue,
            write_ptr: self.write,
            event_slot: self.event_slot,
            is_new: self.new,
        };
        self.new = false;
        Ok(message)
    }

    /// A firmware event message alone is insufficient. Read the actual shared
    /// CPU completion stamp with Acquire; a timeout leaves the batch retained.
    pub fn poll_retired(&mut self) -> Result<Option<RetiredBatch>, Error> {
        if self.faulted {
            return Err(Error::CorruptRing);
        }
        let Some(p) = self.pending.as_ref() else {
            return Ok(None);
        };
        if !p.value.reached_by(self.stamp.load(Ordering::Acquire)) {
            return Ok(None);
        }
        let done = self.state.gpu_doneptr.load(Ordering::Acquire);
        if done >= self.ring.len() as u32 {
            self.faulted = true;
            return Err(Error::CorruptRing);
        }
        // Stamp retirement permits releasing this batch. CPU free position is
        // the submitted end, as in Asahi WorkQueue::signal, not GPU readptr.
        self.free = p.end;
        Ok(self.pending.take())
    }

    /// Crash, timeout recovery or channel-send failure. Keep the queue and its
    /// caller-owned jobs pinned until the GPU has been positively quiesced.
    pub fn mark_faulted(&mut self) {
        self.faulted = true;
    }
}

fn publication_barrier() {
    #[cfg(target_os = "none")]
    scarlet::arch::io_wmb();
    #[cfg(not(target_os = "none"))]
    core::sync::atomic::fence(Ordering::SeqCst);
}
