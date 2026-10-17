// SPDX-License-Identifier: GPL-2.0-only OR MIT
#[path = "../../../drivers/gpu/apple-agx/src/workqueue.rs"]
mod resident;
use agx_submit_wire::{
    Error, Le64,
    queue::{Pipe, RingState},
};
use core::sync::atomic::{AtomicU32, Ordering};
fn state() -> RingState {
    RingState {
        gpu_doneptr: AtomicU32::new(0),
        pad_04: [0; 12],
        unknown_10: AtomicU32::new(0),
        pad_14: [0; 12],
        unknown_20: AtomicU32::new(0),
        pad_24: [0; 12],
        gpu_rptr: AtomicU32::new(0),
        pad_34: [0; 12],
        cpu_wptr: AtomicU32::new(0),
        pad_44: [0; 12],
        ring_size: 2,
        pad_54: [0; 12],
    }
}
#[test]
fn publish_requires_actual_completion_stamp_and_handles_wrap() {
    let state = state();
    let stamp = AtomicU32::new(0xffff_ff00);
    let mut ring = [Le64::new(0); 2];
    // SAFETY: host-only model, atomics emulate coherent firmware-owned state;
    // neither reference is shared with a device and buffers outlive the queue.
    let mut q = unsafe {
        resident::WorkQueue::new(
            &state,
            &mut ring,
            &stamp,
            0xffffffa000001000,
            Pipe::Fragment,
            7,
        )
    }
    .unwrap();
    assert_eq!(q.next_stamp().value(), 0);
    assert!(!q.pending());
    assert!(!q.is_faulted());
    let msg = q.publish(&[0xffffffa000006000]).unwrap();
    assert!(msg.is_new);
    assert_eq!(msg.write_ptr, 1);
    assert_eq!(state.cpu_wptr.load(Ordering::Acquire), 1);
    assert!(q.pending());
    assert_eq!(
        q.publish(&[0xffffffa000006100]).unwrap_err(),
        Error::RingFull
    );
    assert!(q.poll_retired().unwrap().is_none()); // doorbell/event is not completion
    stamp.store(0, Ordering::Release);
    let retired = q.poll_retired().unwrap().unwrap();
    assert_eq!(retired.end, 1);
    assert_eq!(retired.value.value(), 0);
    assert!(q.poll_retired().unwrap().is_none());
    let msg = q.publish(&[0xffffffa000006100]).unwrap();
    assert!(!msg.is_new);
    assert_eq!(msg.write_ptr, 0);
    assert!(q.poll_retired().unwrap().is_none());
    stamp.store(0x100, Ordering::Release);
    assert_eq!(q.poll_retired().unwrap().unwrap().end, 0);
    drop(q);
    assert_eq!(ring[0].get(), 0xffffffa000006000);
    assert_eq!(ring[1].get(), 0xffffffa000006100);
}
#[test]
fn invalid_or_full_batch_never_advances_producer() {
    let state = state();
    let stamp = AtomicU32::new(0);
    let mut ring = [Le64::new(0); 2];
    let mut q = unsafe {
        resident::WorkQueue::new(
            &state,
            &mut ring,
            &stamp,
            0xffffffa000001000,
            Pipe::Compute,
            7,
        )
    }
    .unwrap();
    assert_eq!(
        q.publish(&[0xffffffa000006000, 0xffffffa000006100])
            .unwrap_err(),
        Error::RingFull
    );
    assert_eq!(q.publish(&[3]).unwrap_err(), Error::InvalidAddress);
    assert_eq!(state.cpu_wptr.load(Ordering::Acquire), 0);
    assert!(!q.pending());
    drop(q);
    assert_eq!(ring, [Le64::new(0); 2]);
}
#[test]
fn fault_never_releases_pending_ownership() {
    let state = state();
    let stamp = AtomicU32::new(0);
    let mut ring = [Le64::new(0); 2];
    let mut q = unsafe {
        resident::WorkQueue::new(
            &state,
            &mut ring,
            &stamp,
            0xffffffa000001000,
            Pipe::Compute,
            7,
        )
    }
    .unwrap();
    q.publish(&[0xffffffa000006000]).unwrap();
    q.mark_faulted();
    stamp.store(0x100, Ordering::Release);
    assert!(q.is_faulted());
    assert_eq!(q.poll_retired().unwrap_err(), Error::CorruptRing);
    assert!(q.pending());
}
