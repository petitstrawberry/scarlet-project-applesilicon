// SPDX-License-Identifier: GPL-2.0-only OR MIT
use agx_submit_wire::{Firmware, GpuRange, Stamp, microsequence::*};

fn event() -> Event {
    Event {
        queue: 0xffffffa000001000,
        stats: 0xffffffa000002000,
        vm_slot: 3,
        generation: 17,
        sequence: 0x100000005,
        uuid: 0x4321,
        counter: 99,
        fw_stamp: 0xffffffa800003000,
        value: Stamp::new(0x123400).unwrap(),
        notifier_buffer: 0xffffffa8000040a8,
    }
}
fn attachments() -> [Attachment; 2] {
    [
        Attachment {
            range: GpuRange {
                address: 0x1500000000,
                length: 16385,
            },
        },
        Attachment {
            range: GpuRange {
                address: 0x1500008000,
                length: 256,
            },
        },
    ]
}
fn render() -> RenderPointers {
    RenderPointers {
        job: 0xffffffa000006000,
        params1: 0xffffffa000006080,
        params2: 0xffffffa0000063c0,
        buffer: 0xffffffa000007000,
        scene: 0xffffffa000008000,
        buffer_slot: 7,
        unknown: 0xffffffa000006900,
        job_buffer: 0xffffffa000006910,
        flag: 0xffffffa000006758,
        busy: 0xffffffa000006870,
        overflow: 0xffffffa000006874,
    }
}

#[test]
fn independent_m1n1_compute_fixtures() {
    for (f, golden) in [
        (
            Firmware::V12_3,
            include_bytes!("fixtures/V12_3_compute.bin").as_slice(),
        ),
        (
            Firmware::V13_5,
            include_bytes!("fixtures/V13_5_compute.bin").as_slice(),
        ),
    ] {
        let mut output = [0xcc; 0x200];
        let size = encode_compute(
            &mut output,
            f,
            event(),
            ComputePointers {
                unknown: 0xffffffa000006000,
                params1: 0xffffffa000006070,
                params2: 0xffffffa0000061fc,
                flag: 0xffffffa000006305,
            },
            &attachments(),
        )
        .unwrap();
        assert_eq!(&output[..size], golden);
        assert!(output[size..].iter().all(|b| *b == 0xcc));
    }
}
#[test]
fn independent_m1n1_fragment_fixtures() {
    for (f, golden) in [
        (
            Firmware::V12_3,
            include_bytes!("fixtures/V12_3_fragment.bin").as_slice(),
        ),
        (
            Firmware::V13_5,
            include_bytes!("fixtures/V13_5_fragment.bin").as_slice(),
        ),
    ] {
        let mut output = [0xcc; 0x270];
        let size = encode_fragment(&mut output, f, event(), render(), &attachments()).unwrap();
        assert_eq!(&output[..size], golden);
        assert!(output[size..].iter().all(|b| *b == 0xcc));
    }
}
#[test]
fn independent_m1n1_vertex_fixtures() {
    for (f, golden) in [
        (
            Firmware::V12_3,
            include_bytes!("fixtures/V12_3_vertex.bin").as_slice(),
        ),
        (
            Firmware::V13_5,
            include_bytes!("fixtures/V13_5_vertex.bin").as_slice(),
        ),
    ] {
        let mut output = [0xcc; 0x220];
        let size = encode_vertex(&mut output, f, event(), render(), &[], false).unwrap();
        assert_eq!(&output[..size], golden);
        assert!(output[size..].iter().all(|b| *b == 0xcc));
    }
}
#[test]
fn rejects_without_mutating_output() {
    let mut output = [0xcc; 0x270];
    let mut p = render();
    p.buffer_slot = 127;
    assert!(encode_fragment(&mut output, Firmware::V13_5, event(), p, &[]).is_err());
    assert!(output.iter().all(|b| *b == 0xcc));
    assert!(
        encode_compute(
            &mut output[..40],
            Firmware::V13_5,
            event(),
            ComputePointers {
                unknown: 1,
                params1: 2,
                params2: 3,
                flag: 4
            },
            &[]
        )
        .is_err()
    );
    assert!(output.iter().all(|b| *b == 0xcc));
}
