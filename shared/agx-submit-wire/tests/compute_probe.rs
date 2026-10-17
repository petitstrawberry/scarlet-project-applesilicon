// SPDX-License-Identifier: GPL-2.0-only OR MIT
#[path = "../../../drivers/gpu/apple-agx/src/job_compute.rs"]
mod job_compute;
#[path = "../../../drivers/gpu/apple-agx/src/workqueue.rs"]
#[allow(dead_code)]
mod workqueue;
use agx_submit_wire::Firmware;
use core::sync::atomic::{AtomicU32, Ordering};
use job_compute::{ProbeConfig, ProbeMemory, Region, prepare_terminating_probe};
#[repr(align(64))]
struct Aligned([u8; 0x8000]);
#[test]
fn complete_descriptor_chain_publishes_and_waits_on_real_stamp() {
    let mut backing: [Box<Aligned>; 15] = core::array::from_fn(|_| Box::new(Aligned([0; 0x8000])));
    let stamp = backing[8].0.as_mut_ptr().cast::<AtomicU32>();
    let control = backing[13].0.as_ptr();
    let state = backing[4].0.as_ptr();
    let regions: Vec<_> = backing
        .iter_mut()
        .enumerate()
        .map(|(i, b)| Region {
            gpu: if i >= 13 {
                0x1500000000 + (i as u64) * 0x10000
            } else {
                0xffffffa800000000 + (i as u64) * 0x10000
            },
            bytes: &mut b.0,
        })
        .collect();
    let a: [Region; 15] = regions
        .try_into()
        .unwrap_or_else(|_| panic!("region count"));
    let [
        queue_info,
        queue_scratch,
        context,
        notifier_list,
        state_region,
        ring,
        notifier,
        threshold,
        stamp_region,
        fw_stamp,
        timestamps,
        job,
        microsequence,
        control_region,
        preemption,
    ] = a;
    let mut probe = unsafe {
        prepare_terminating_probe(
            ProbeMemory {
                queue_info,
                queue_scratch,
                context,
                notifier_list,
                state: state_region,
                ring,
                notifier,
                threshold,
                stamp: stamp_region,
                fw_stamp,
                timestamps,
                job,
                microsequence,
                control: control_region,
                preemption,
            },
            ProbeConfig {
                firmware: Firmware::V13_5,
                vm_slot: 1,
                event_slot: 7,
                generation: 17,
                stats_compute: 0xffffffa000002000,
                usc_base: 0x1100000000,
            },
        )
    }
    .unwrap();
    assert_eq!(probe.dirty_ranges().count(), 15);
    assert_eq!(probe.expected_stamp().value(), 0x100);
    // SAFETY: retained host buffer; GPU owns no mutable stream writes here.
    assert_eq!(
        unsafe { core::slice::from_raw_parts(control, 8) },
        &[0, 0, 0, 0x40, 0, 0, 0, 0]
    );
    let run = unsafe { probe.publish() }.unwrap();
    assert_eq!(run.pipe, agx_submit_wire::queue::Pipe::Compute);
    assert!(run.is_new);
    assert_eq!(run.event_slot, 7);
    assert_eq!(run.write_ptr, 1);
    assert_eq!(
        unsafe { &*state.add(0x40).cast::<AtomicU32>() }.load(Ordering::Acquire),
        1
    );
    assert!(probe.poll().unwrap().is_none());
    // Model only the actual shared FW completion write; no host synthesis in
    // the implementation. Hardware integration must observe this exact field.
    unsafe { &*stamp }.store(0x100, Ordering::Release);
    let retired = probe.poll().unwrap().unwrap();
    assert_eq!(retired.value.value(), 0x100);
    assert_eq!(retired.end, 1);
    assert_eq!(probe.expected_stamp().value(), 0x100);
    assert!(unsafe { probe.publish() }.is_err());
    probe.fail();
    assert!(probe.poll().is_err());
}
