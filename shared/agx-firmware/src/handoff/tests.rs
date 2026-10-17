// SPDX-License-Identifier: GPL-2.0-only
use super::*;
use core::mem::offset_of;

// An in-process protocol participant for host tests, never hardware evidence.
fn memory() -> HandoffMemory {
    HandoffMemory {
        magic_ap: AtomicU64::new(0),
        magic_fw: AtomicU64::new(0),
        lock_ap: AtomicU8::new(0),
        lock_fw: AtomicU8::new(0),
        pad_12: [0x91; 2],
        turn: AtomicU32::new(0),
        current_context: AtomicU32::new(u32::MAX),
        pad_1c: [0x92; 4],
        flush: [const {
            FlushInfo {
                state: AtomicU64::new(7),
                address: AtomicU64::new(0x1234),
                size: AtomicU64::new(0x5678),
            }
        }; FLUSH_RECORD_COUNT],
        unknown_fw: AtomicU8::new(0xa5),
        pad_639: [0x93; 7],
        unknown_ap: AtomicU64::new(u64::MAX),
    }
}

fn attach(memory: &HandoffMemory) -> Handoff {
    // SAFETY: Test fixture is resident for this borrow; the test has one AP
    // handle. Other accesses explicitly inspect state or model the FW peer.
    unsafe { Handoff::from_raw(core::ptr::from_ref(memory).cast_mut().cast(), Handoff::SIZE) }
        .unwrap()
}

struct Clock<F> {
    ticks: u64,
    spins: u32,
    advance: bool,
    on_spin: F,
}
impl<F: FnMut()> Wait for Clock<F> {
    fn now(&mut self) -> u64 {
        self.ticks
    }
    fn spin(&mut self) {
        self.spins += 1;
        if self.advance {
            self.ticks = self.ticks.wrapping_add(1);
        }
        (self.on_spin)();
    }
}

fn clock() -> Clock<impl FnMut()> {
    Clock {
        ticks: 0,
        spins: 0,
        advance: true,
        on_spin: || {},
    }
}

fn limit() -> WaitLimit {
    WaitLimit::new(10, 20).unwrap()
}

#[test]
fn exact_wire_offsets_and_sixty_five_records() {
    assert_eq!(size_of::<HandoffMemory>(), 0x648);
    assert_eq!(align_of::<HandoffMemory>(), 8);
    assert_eq!(size_of::<FlushInfo>(), 0x18);
    assert_eq!(offset_of!(FlushInfo, state), 0);
    assert_eq!(offset_of!(FlushInfo, address), 8);
    assert_eq!(offset_of!(FlushInfo, size), 16);
    assert_eq!(offset_of!(HandoffMemory, magic_ap), 0x00);
    assert_eq!(offset_of!(HandoffMemory, magic_fw), 0x08);
    assert_eq!(offset_of!(HandoffMemory, lock_ap), 0x10);
    assert_eq!(offset_of!(HandoffMemory, lock_fw), 0x11);
    assert_eq!(offset_of!(HandoffMemory, turn), 0x14);
    assert_eq!(offset_of!(HandoffMemory, current_context), 0x18);
    assert_eq!(offset_of!(HandoffMemory, flush), 0x20);
    assert_eq!(offset_of!(HandoffMemory, unknown_fw), 0x638);
    assert_eq!(offset_of!(HandoffMemory, unknown_ap), 0x640);
    assert_eq!(
        offset_of!(HandoffMemory, flush) + 64 * size_of::<FlushInfo>(),
        0x620
    );
    assert_eq!(FlushSlot::KERNEL.index(), 64);
    assert_eq!(FlushSlot::context(63).unwrap().index(), 63);
    assert_eq!(FlushSlot::context(64), Err(Error::InvalidFlushSlot));
    assert_eq!(FlushSlot::context(u32::MAX), Err(Error::InvalidFlushSlot));
}

#[test]
fn rejects_invalid_mappings_without_accessing_them() {
    let memory = memory();
    let base = core::ptr::from_ref(&memory).cast_mut().cast::<u8>();
    // SAFETY: Rejected pointers are never dereferenced; base is a valid fixture.
    unsafe {
        assert!(matches!(
            Handoff::from_raw(core::ptr::null_mut(), Handoff::SIZE),
            Err(Error::NullPointer)
        ));
        assert!(matches!(
            Handoff::from_raw(base.wrapping_add(1), Handoff::SIZE),
            Err(Error::Alignment)
        ));
        assert!(matches!(
            Handoff::from_raw(base, Handoff::SIZE - 1),
            Err(Error::RegionTooSmall)
        ));
    }
    assert_eq!(memory.magic_ap.load(Ordering::Relaxed), 0);
}

#[test]
fn handshake_requires_real_peer_magic_and_preserves_records_on_timeout() {
    let memory = memory();
    let mut handoff = attach(&memory);
    assert!(matches!(
        handoff.lock(&mut clock(), limit()),
        Err(Error::NotInitialized)
    ));
    assert!(matches!(
        handoff.flush(FlushSlot::KERNEL),
        Err(Error::NotInitialized)
    ));
    let mut wait = Clock {
        ticks: 0,
        spins: 0,
        advance: true,
        on_spin: || {
            assert_eq!(
                memory.lock_ap.load(Ordering::Relaxed),
                0,
                "magic wait must release Dekker"
            );
        },
    };
    assert_eq!(
        handoff.initialize(&mut wait, WaitLimit::new(3, 20).unwrap()),
        Err(Error::Timeout(WaitPhase::FirmwareMagic))
    );
    assert_eq!(wait.spins, 3);
    assert_eq!(memory.lock_ap.load(Ordering::Acquire), 0);
    assert_eq!(memory.magic_fw.load(Ordering::Relaxed), 0);
    assert_eq!(memory.unknown_fw.load(Ordering::Relaxed), 0xa5);
    for record in &memory.flush {
        assert_eq!(record.state.load(Ordering::Relaxed), 7);
        assert_eq!(record.address.load(Ordering::Relaxed), 0x1234);
        assert_eq!(record.size.load(Ordering::Relaxed), 0x5678);
    }
    // A failed initial attempt may retry when firmware becomes responsive.
    memory.magic_fw.store(PPL_MAGIC, Ordering::Relaxed);
    handoff.initialize(&mut clock(), limit()).unwrap();
}

#[test]
fn handshake_observes_peer_and_initializes_all_records_once() {
    let memory = memory();
    let mut handoff = attach(&memory);
    let mut wait = Clock {
        ticks: 0,
        spins: 0,
        advance: true,
        on_spin: || {
            assert_eq!(memory.lock_ap.load(Ordering::Relaxed), 0);
            assert_eq!(memory.magic_ap.load(Ordering::Relaxed), PPL_MAGIC);
            memory.magic_fw.store(PPL_MAGIC, Ordering::Relaxed);
        },
    };
    handoff.initialize(&mut wait, limit()).unwrap();
    assert_eq!(wait.spins, 1);
    for record in &memory.flush {
        assert_eq!(record.state.load(Ordering::Relaxed), 0);
        assert_eq!(record.address.load(Ordering::Relaxed), 0);
        assert_eq!(record.size.load(Ordering::Relaxed), 0);
    }
    assert_eq!(memory.unknown_ap.load(Ordering::Relaxed), 0);
    assert_eq!(memory.current_context.load(Ordering::Relaxed), 0);
    assert_eq!(memory.unknown_fw.load(Ordering::Relaxed), 0xa5);
    assert_eq!(memory.pad_12, [0x91; 2]);
    assert_eq!(memory.pad_1c, [0x92; 4]);
    assert_eq!(memory.pad_639, [0x93; 7]);
    memory.flush[64].state.store(1, Ordering::Relaxed);
    assert_eq!(
        handoff.initialize(&mut clock(), limit()),
        Err(Error::AlreadyInitialized)
    );
    assert_eq!(memory.flush[64].state.load(Ordering::Relaxed), 1);
}

#[test]
fn dekker_withdraws_while_firmware_has_turn_and_times_out_without_stealing_it() {
    let memory = memory();
    memory.lock_fw.store(1, Ordering::Relaxed);
    memory.turn.store(1, Ordering::Relaxed);
    let mut handoff = attach(&memory);
    let mut wait = Clock {
        ticks: 0,
        spins: 0,
        advance: true,
        on_spin: || {
            assert_eq!(memory.lock_ap.load(Ordering::Relaxed), 0);
        },
    };
    assert_eq!(
        handoff.initialize(&mut wait, WaitLimit::new(2, 20).unwrap()),
        Err(Error::Timeout(WaitPhase::Dekker))
    );
    assert_eq!(memory.lock_ap.load(Ordering::Acquire), 0);
    assert_eq!(memory.lock_fw.load(Ordering::Relaxed), 1);
    assert_eq!(memory.turn.load(Ordering::Relaxed), 1);
}

#[test]
fn dekker_timeout_also_withdraws_when_ap_has_turn_and_clock_stalls() {
    let memory = memory();
    memory.lock_fw.store(1, Ordering::Relaxed);
    let mut handoff = attach(&memory);
    let mut wait = Clock {
        ticks: 0,
        spins: 0,
        advance: false,
        on_spin: || {
            assert_eq!(memory.lock_ap.load(Ordering::Relaxed), 1);
        },
    };
    assert_eq!(
        handoff.initialize(&mut wait, WaitLimit::new(100, 4).unwrap()),
        Err(Error::Timeout(WaitPhase::Dekker))
    );
    assert_eq!(wait.spins, 4);
    assert_eq!(memory.lock_ap.load(Ordering::Acquire), 0);
    assert_eq!(memory.lock_fw.load(Ordering::Relaxed), 1);
    assert_eq!(memory.turn.load(Ordering::Relaxed), 0);
}

#[test]
fn dekker_reasserts_after_yield_then_guard_releases_with_firmware_turn() {
    let memory = memory();
    memory.magic_fw.store(PPL_MAGIC, Ordering::Relaxed);
    let mut handoff = attach(&memory);
    handoff.initialize(&mut clock(), limit()).unwrap();
    memory.lock_fw.store(1, Ordering::Relaxed);
    memory.turn.store(1, Ordering::Relaxed);
    let mut wait = Clock {
        ticks: 0,
        spins: 0,
        advance: true,
        on_spin: || {
            if memory.lock_ap.load(Ordering::Relaxed) == 0 {
                memory.turn.store(0, Ordering::Relaxed);
            } else {
                memory.lock_fw.store(0, Ordering::Relaxed);
            }
        },
    };
    let guard = handoff.lock(&mut wait, limit()).unwrap();
    assert_eq!(memory.lock_ap.load(Ordering::Relaxed), 1);
    memory.current_context.store(63, Ordering::Relaxed);
    assert_eq!(guard.current_context(), Ok(Some(63)));
    memory.current_context.store(64, Ordering::Relaxed);
    assert_eq!(guard.current_context(), Err(Error::InvalidContext));
    memory.current_context.store(u32::MAX, Ordering::Relaxed);
    assert_eq!(guard.current_context(), Ok(None));
    drop(guard);
    assert_eq!(memory.turn.load(Ordering::Relaxed), 1);
    assert_eq!(memory.lock_ap.load(Ordering::Acquire), 0);
    assert_eq!(wait.spins, 2);
}

#[test]
fn flush_rejects_overwrite_and_timeout_keeps_pending_range() {
    let memory = memory();
    memory.magic_fw.store(PPL_MAGIC, Ordering::Relaxed);
    let mut handoff = attach(&memory);
    handoff.initialize(&mut clock(), limit()).unwrap();
    let mut flush = handoff.flush(FlushSlot::KERNEL).unwrap();
    assert_eq!(flush.begin(0, 0), Err(Error::InvalidRange));
    assert_eq!(flush.begin(u64::MAX - 1, 2), Err(Error::InvalidRange));
    flush.begin(0xffff_ffa0_0000_0000, 0x4000).unwrap();
    let pending = flush.snapshot();
    assert_eq!(
        pending,
        FlushSnapshot {
            state: 1,
            address: 0xffff_ffa0_0000_0000,
            size: 0x4000
        }
    );
    assert_eq!(
        flush.begin(0, 0x8000),
        Err(Error::FlushState {
            expected: 0,
            actual: 1
        })
    );
    assert_eq!(
        flush.finish(),
        Err(Error::FlushState {
            expected: 2,
            actual: 1
        })
    );
    assert_eq!(
        flush.wait_completed(&mut clock(), WaitLimit::new(2, 10).unwrap()),
        Err(Error::Timeout(WaitPhase::FlushCompletion))
    );
    assert_eq!(flush.snapshot(), pending);
    assert_eq!(
        handoff.flush(FlushSlot::KERNEL).unwrap().snapshot(),
        pending
    );
    assert_eq!(memory.flush[63].state.load(Ordering::Relaxed), 0);
}

#[test]
fn flush_requires_peer_completion_before_reset_and_keeps_range() {
    let memory = memory();
    memory.magic_fw.store(PPL_MAGIC, Ordering::Relaxed);
    let mut handoff = attach(&memory);
    handoff.initialize(&mut clock(), limit()).unwrap();
    let mut flush = handoff.flush(FlushSlot::context(63).unwrap()).unwrap();
    assert_eq!(
        flush.wait_completed(&mut clock(), limit()),
        Err(Error::FlushState {
            expected: 2,
            actual: 0
        })
    );
    flush.begin(0x4000, 0x8000).unwrap();
    let mut wait = Clock {
        ticks: u64::MAX - 1,
        spins: 0,
        advance: true,
        on_spin: || {
            memory.flush[63].state.store(2, Ordering::Relaxed);
        },
    };
    flush.wait_completed(&mut wait, limit()).unwrap();
    assert_eq!(flush.snapshot().state, 2);
    flush.finish().unwrap();
    assert_eq!(
        flush.snapshot(),
        FlushSnapshot {
            state: 0,
            address: 0x4000,
            size: 0x8000
        }
    );
    memory.flush[63].state.store(99, Ordering::Relaxed);
    assert_eq!(
        flush.finish(),
        Err(Error::FlushState {
            expected: 2,
            actual: 99
        })
    );
    assert_eq!(
        flush.wait_completed(&mut clock(), limit()),
        Err(Error::FlushState {
            expected: 2,
            actual: 99
        })
    );
    assert_eq!(flush.snapshot().state, 99);
}

#[test]
fn budgets_reject_ambiguous_deadlines_and_handle_clock_wrap() {
    assert_eq!(WaitLimit::new(0, 1), Err(Error::InvalidWaitLimit));
    assert_eq!(WaitLimit::new(1, 0), Err(Error::InvalidWaitLimit));
    assert_eq!(WaitLimit::new(1 << 63, 1), Err(Error::InvalidWaitLimit));
    let memory = memory();
    let mut handoff = attach(&memory);
    let mut wait = Clock {
        ticks: u64::MAX - 1,
        spins: 0,
        advance: true,
        on_spin: || {},
    };
    assert_eq!(
        handoff.initialize(&mut wait, WaitLimit::new(3, 20).unwrap()),
        Err(Error::Timeout(WaitPhase::FirmwareMagic))
    );
    assert_eq!(wait.spins, 3);
    assert_eq!(wait.ticks, 1);
    assert_eq!(memory.lock_ap.load(Ordering::Acquire), 0);
}
