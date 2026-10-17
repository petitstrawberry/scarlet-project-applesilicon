// SPDX-License-Identifier: GPL-2.0-only
use core::{
    marker::PhantomData,
    mem::{align_of, size_of},
    ptr::NonNull,
    sync::atomic::{AtomicU8, AtomicU32, AtomicU64, Ordering, fence},
};

use crate::Error;

pub const PPL_MAGIC: u64 = 0x4b1d_0000_0000_0002;
pub const FLUSH_RECORD_COUNT: usize = 65;

#[repr(C)]
struct FlushInfo {
    state: AtomicU64,
    address: AtomicU64,
    size: AtomicU64,
}

/// Firmware ABI, not an owned value to construct or copy over a live mapping.
/// All fields are private to prevent callers resetting firmware-owned state.
#[repr(C)]
pub struct HandoffMemory {
    magic_ap: AtomicU64, // 0x000
    magic_fw: AtomicU64, // 0x008, firmware-owned
    lock_ap: AtomicU8,   // 0x010
    lock_fw: AtomicU8,   // 0x011, firmware-owned
    pad_12: [u8; 2],
    turn: AtomicU32,            // 0x014, shared
    current_context: AtomicU32, // 0x018, shared
    pad_1c: [u8; 4],
    flush: [FlushInfo; FLUSH_RECORD_COUNT], // 0x020..0x638
    unknown_fw: AtomicU8,                   // 0x638, never written here
    pad_639: [u8; 7],
    unknown_ap: AtomicU64, // 0x640
}

const _: () = assert!(size_of::<FlushInfo>() == 0x18);
const _: () = assert!(size_of::<HandoffMemory>() == 0x648);
const _: () = assert!(align_of::<HandoffMemory>() == 8);

/// Clock units are caller-defined. `now` must advance monotonically modulo
/// u64 (with elapsed times below 2^63); `spin` must return and may service ASC.
/// Neither callback may reenter this handoff or acquire its host mutex.
pub trait Wait {
    fn now(&mut self) -> u64;
    fn spin(&mut self);
}

/// Both bounds apply to one entire operation, including all lock retries.
/// The spin bound also terminates a wait when the supplied clock stalls.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct WaitLimit {
    ticks: u64,
    spins: u32,
}

impl WaitLimit {
    pub const fn new(ticks: u64, spins: u32) -> Result<Self, Error> {
        if ticks == 0 || ticks > i64::MAX as u64 || spins == 0 {
            return Err(Error::InvalidWaitLimit);
        }
        Ok(Self { ticks, spins })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WaitPhase {
    Dekker,
    FirmwareMagic,
    FlushCompletion,
}

struct Budget {
    start: u64,
    limit: WaitLimit,
    spins_left: u32,
}

impl Budget {
    fn new(wait: &mut impl Wait, limit: WaitLimit) -> Self {
        Self {
            start: wait.now(),
            limit,
            spins_left: limit.spins,
        }
    }

    fn check(&self, wait: &mut impl Wait, phase: WaitPhase) -> Result<(), Error> {
        if wait.now().wrapping_sub(self.start) >= self.limit.ticks {
            Err(Error::Timeout(phase))
        } else {
            Ok(())
        }
    }

    fn spin(&mut self, wait: &mut impl Wait, phase: WaitPhase) -> Result<(), Error> {
        self.check(wait, phase)?;
        if self.spins_left == 0 {
            return Err(Error::Timeout(phase));
        }
        self.spins_left -= 1;
        wait.spin();
        self.check(wait, phase)
    }
}

/// One exclusive host access lease to caller-owned resident handoff memory.
/// Not Send/Sync: the parent must serialize AP access with its UAT mutex.
pub struct Handoff {
    memory: NonNull<HandoffMemory>,
    initialized: bool,
    _lease: PhantomData<*mut HandoffMemory>,
}

impl Handoff {
    pub const SIZE: usize = size_of::<HandoffMemory>();
    pub const ALIGN: usize = align_of::<HandoffMemory>();

    /// Borrow the existing reservation without initializing or copying it.
    ///
    /// # Safety
    /// `base` must name the live, resident, address-stable gfx-handoff mapping
    /// until this handle and all its guards have been dropped, and support
    /// coherent naturally aligned atomic CPU accesses (not Device MMIO), with
    /// at least `mapped_len` accessible bytes. The bytes
    /// must already contain a valid firmware handoff layout. Exclude every
    /// other AP writer for this lease's lifetime; firmware remains a concurrent
    /// participant. Store this handle before its mapping owner in an owning
    /// struct so that Rust drops the handle first. Construct only during initial
    /// host bringup, before InitData publication, with no outstanding host
    /// flushes. Never reconstruct this
    /// lease to reset a live session. The reservation remains caller-owned.
    pub unsafe fn from_raw(base: *mut u8, mapped_len: usize) -> Result<Self, Error> {
        let memory = NonNull::new(base.cast::<HandoffMemory>()).ok_or(Error::NullPointer)?;
        if base as usize & (Self::ALIGN - 1) != 0 {
            return Err(Error::Alignment);
        }
        if mapped_len < Self::SIZE {
            return Err(Error::RegionTooSmall);
        }
        Ok(Self {
            memory,
            initialized: false,
            _lease: PhantomData,
        })
    }

    fn memory(&self) -> &HandoffMemory {
        // SAFETY: from_raw's residency, layout and exclusive AP lease contract.
        unsafe { self.memory.as_ref() }
    }

    /// Initial AP/PPL handshake only. Never writes magic_fw, lock_fw, unknown_fw
    /// or padding. Flush records are cleared only after matching firmware magic
    /// has actually been observed under Dekker, as in upstream Handoff::init.
    /// A timeout never clears flush records. A failed initial attempt may retry.
    pub fn initialize(&mut self, wait: &mut impl Wait, limit: WaitLimit) -> Result<(), Error> {
        if self.initialized {
            return Err(Error::AlreadyInitialized);
        }
        let memory = self.memory();
        let mut budget = Budget::new(wait, limit);
        memory.magic_ap.store(PPL_MAGIC, Ordering::Relaxed);
        memory.current_context.store(0, Ordering::Relaxed);
        memory.unknown_ap.store(0, Ordering::Relaxed);
        fence(Ordering::SeqCst);

        loop {
            let guard = acquire(memory, wait, &mut budget)?;
            if memory.magic_fw.load(Ordering::Relaxed) == PPL_MAGIC {
                drop(guard);
                break;
            }
            drop(guard); // Firmware must run while AP waits for magic.
            budget.spin(wait, WaitPhase::FirmwareMagic)?;
        }
        for record in &memory.flush {
            record.state.store(0, Ordering::Relaxed);
            record.address.store(0, Ordering::Relaxed);
            record.size.store(0, Ordering::Relaxed);
        }
        fence(Ordering::SeqCst);
        self.initialized = true;
        Ok(())
    }

    /// Lock hierarchy: caller's host UAT mutex, then this firmware Dekker lock.
    /// No allocation, page-table clearing, or TTBR publication happens here.
    pub fn lock(
        &mut self,
        wait: &mut impl Wait,
        limit: WaitLimit,
    ) -> Result<HandoffGuard<'_>, Error> {
        if !self.initialized {
            return Err(Error::NotInitialized);
        }
        let mut budget = Budget::new(wait, limit);
        acquire(self.memory(), wait, &mut budget)
    }

    /// Exclusive AP access to one flush record; does not take Dekker.
    /// Dropping the record never cancels an outstanding firmware operation.
    pub fn flush(&mut self, slot: FlushSlot) -> Result<FlushRecord<'_>, Error> {
        if !self.initialized {
            return Err(Error::NotInitialized);
        }
        Ok(FlushRecord {
            record: &self.memory().flush[slot.0 as usize],
            _exclusive: PhantomData,
        })
    }
}

/// Owns the AP flag even during acquisition so every failure withdraws it.
pub struct HandoffGuard<'a> {
    memory: &'a HandoffMemory,
    acquired: bool,
    _exclusive: PhantomData<*mut ()>,
}

fn acquire<'a>(
    memory: &'a HandoffMemory,
    wait: &mut impl Wait,
    budget: &mut Budget,
) -> Result<HandoffGuard<'a>, Error> {
    budget.check(wait, WaitPhase::Dekker)?;
    let mut guard = HandoffGuard {
        memory,
        acquired: false,
        _exclusive: PhantomData,
    };
    memory.lock_ap.store(1, Ordering::Relaxed);
    fence(Ordering::SeqCst);

    while memory.lock_fw.load(Ordering::Relaxed) != 0 {
        if memory.turn.load(Ordering::Relaxed) != 0 {
            memory.lock_ap.store(0, Ordering::Relaxed);
            while memory.turn.load(Ordering::Relaxed) != 0 {
                budget.spin(wait, WaitPhase::Dekker)?;
            }
            memory.lock_ap.store(1, Ordering::Relaxed);
            fence(Ordering::SeqCst);
        }
        budget.spin(wait, WaitPhase::Dekker)?;
    }
    budget.check(wait, WaitPhase::Dekker)?;
    fence(Ordering::Acquire);
    guard.acquired = true;
    Ok(guard)
}

impl HandoffGuard<'_> {
    /// 0 and u32::MAX mean no active user context. Reject corrupt slot indices.
    pub fn current_context(&self) -> Result<Option<u8>, Error> {
        match self.memory.current_context.load(Ordering::Relaxed) {
            0 | u32::MAX => Ok(None),
            slot @ 1..=63 => Ok(Some(slot as u8)),
            _ => Err(Error::InvalidContext),
        }
    }
}

impl Drop for HandoffGuard<'_> {
    fn drop(&mut self) {
        if self.acquired {
            self.memory.turn.store(1, Ordering::Relaxed);
        }
        self.memory.lock_ap.store(0, Ordering::Release);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlushSlot(u8);

impl FlushSlot {
    pub const KERNEL: Self = Self(64);

    pub const fn context(slot: u32) -> Result<Self, Error> {
        if slot < 64 {
            Ok(Self(slot as u8))
        } else {
            Err(Error::InvalidFlushSlot)
        }
    }

    pub const fn index(self) -> u32 {
        self.0 as u32
    }
}

/// Diagnostic fields are individual atomic loads, not a transactional snapshot.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FlushSnapshot {
    pub state: u64,
    pub address: u64,
    pub size: u64,
}

pub struct FlushRecord<'a> {
    record: &'a FlushInfo,
    _exclusive: PhantomData<*mut ()>,
}

impl FlushRecord<'_> {
    pub fn snapshot(&self) -> FlushSnapshot {
        FlushSnapshot {
            state: self.record.state.load(Ordering::Relaxed),
            address: self.record.address.load(Ordering::Relaxed),
            size: self.record.size.load(Ordering::Relaxed),
        }
    }

    /// Write range then state=1 using upstream's Relaxed ordering. Caller must
    /// publish these writes with the platform barrier before FWCtl submission.
    /// This method does not send a command or perform the preceding uncached
    /// remap and TLB invalidation required for cached mappings.
    pub fn begin(&mut self, address: u64, size: u64) -> Result<(), Error> {
        if size == 0 || address.checked_add(size).is_none() {
            return Err(Error::InvalidRange);
        }
        expect_state(self.record, 0)?;
        self.record.address.store(address, Ordering::Relaxed);
        self.record.size.store(size, Ordering::Relaxed);
        self.record.state.store(1, Ordering::Relaxed);
        Ok(())
    }

    /// Observe state=2 without clearing it. Caller must also wait for FWCtl ring
    /// consumption. Timeout leaves all fields intact; do not free backing.
    pub fn wait_completed(&self, wait: &mut impl Wait, limit: WaitLimit) -> Result<(), Error> {
        let mut budget = Budget::new(wait, limit);
        loop {
            budget.check(wait, WaitPhase::FlushCompletion)?;
            match self.record.state.load(Ordering::Relaxed) {
                2 => {
                    fence(Ordering::Acquire);
                    return Ok(());
                }
                1 => budget.spin(wait, WaitPhase::FlushCompletion)?,
                actual => {
                    return Err(Error::FlushState {
                        expected: 2,
                        actual,
                    });
                }
            }
        }
    }

    /// After firmware completion and FWCtl acknowledgement, transition 2 -> 0.
    /// Retains address/size, matching upstream. Rejects pending/corrupt states.
    pub fn finish(&mut self) -> Result<(), Error> {
        expect_state(self.record, 2)?;
        self.record.state.store(0, Ordering::Relaxed);
        Ok(())
    }
}

fn expect_state(record: &FlushInfo, expected: u64) -> Result<(), Error> {
    let actual = record.state.load(Ordering::Relaxed);
    if actual == expected {
        Ok(())
    } else {
        Err(Error::FlushState { expected, actual })
    }
}

#[cfg(test)]
mod tests;
