// SPDX-License-Identifier: GPL-2.0-only OR MIT
use agx_submit_wire::{
    Firmware, GpuRange, Stamp,
    compute::{self, Resources, Submission},
    graphics::{self, Bgra8Pass, Program, Scene, Tiling},
    microsequence::Event,
};
#[repr(align(64))]
struct Aligned([u8; 4096]);
fn submission() -> Submission {
    Submission {
        job: 0xffffffa000006000,
        microsequence: 0xffffffa000010000,
        notifier: 0xffffffa800004000,
        event: Event {
            queue: 0xffffffa000001000,
            stats: 0xffffffa000002000,
            vm_slot: 1,
            generation: 17,
            sequence: 1,
            uuid: 33,
            counter: 99,
            fw_stamp: 0xffffffa800003000,
            value: Stamp::new(0x100).unwrap(),
            notifier_buffer: 0xffffffa8000040a8,
        },
        stamp: 0xffffffa800003100,
        event_slot: 7,
        client_sequence: 17,
        flush_stamps: true,
    }
}
fn range(address: u64, length: usize) -> GpuRange {
    GpuRange { address, length }
}
fn pass() -> Bgra8Pass {
    Bgra8Pass {
        width: 1920,
        height: 1080,
        usc_base: 0x1100000000,
        background: Program {
            rsrc_spec: 0xffff8002,
            usc: 0x1004,
        },
        eot: Program {
            rsrc_spec: 0x12,
            usc: 0x2004,
        },
        partial_background: Program {
            rsrc_spec: 0xffff8212,
            usc: 0x3004,
        },
        partial_eot: Program {
            rsrc_spec: 0x12,
            usc: 0x2004,
        },
        scissor_array: 0x1500080000,
        depth_bias_array: 0x1500090000,
        merge_upper_x_bits: (1.732051f32 / 1920.).to_bits(),
        merge_upper_y_bits: (1.732051f32 / 1080.).to_bits(),
        process_empty_tiles: true,
        samplers: 0,
        sampler_count: 0,
    }
}
fn scene() -> Scene {
    Scene {
        buffer: 0xffffffa000040000,
        scene: 0xffffffa000030000,
        slot: 3,
        kernel_buffer: range(0xffffffa800050000, 0x40),
        tilemap: range(0x1500010000, 0x8000),
        heapmeta: range(0x1500020000, 0x240),
        preemption: range(0x1500030000, 0x7e0),
        tpc: range(0x1500040000, 0x8000),
        aux_fb: range(0x1500050000, 0x8000),
        timestamps: range(0xffffffa800060000, 32),
        core_mask: 0x7f,
    }
}
#[test]
fn full_compute_packet_retains_real_preempt_and_stamp_pointers() {
    for f in [Firmware::V12_3, Firmware::V13_5] {
        let mut job = Aligned([0xcc; 4096]);
        let mut micro = [0xcc; 1024];
        let s = submission();
        compute::encode(
            &mut job.0,
            &mut micro,
            f,
            s,
            Resources {
                preemption: range(0x1500010000, 0x8000),
                control_stream: range(0x1500020000, 8),
                usc_base: 0x1100000000,
                timestamps: 0xffffffa800007000,
                samplers: 0,
                sampler_count: 0,
            },
            &[],
        )
        .unwrap();
        macro_rules! inspect {
            ($raw:ident) => {{
                let j = unsafe { &*job.0.as_ptr().cast::<agx_submit_wire::$raw::RunCompute>() };
                assert_eq!(j.tag, 3);
                assert_eq!(j.meta.stamp_value, 0x100);
                assert_eq!(j.meta.stamp_slot, 7);
                assert_eq!(j.meta.stamp.get(), s.stamp);
                assert_eq!(j.meta.fw_stamp.get(), s.event.fw_stamp);
                assert_eq!(j.job_params1.preempt_buf2.get(), 0x1500017f80);
                assert_eq!(j.job_params1.preempt_buf5.get(), 0x1500017f98);
                assert_eq!(j.job_params2.cdm_ctrl_stream_end.get(), 0x1500020008);
                assert_eq!(j.job_params1.helper_program, 0);
                assert_eq!(j.microsequence.get(), s.microsequence);
            }};
        }
        match f {
            Firmware::V12_3 => inspect!(raw123),
            Firmware::V13_5 => inspect!(raw135),
        }
        assert!(job.0[compute::job_size(f)..].iter().all(|b| *b == 0xcc));
    }
}
#[test]
fn single_bgra8_render_packets_use_eight_byte_tilebuffer_samples() {
    for f in [Firmware::V12_3, Firmware::V13_5] {
        let mut job = Aligned([0xcc; 4096]);
        let mut micro = [0xcc; 1024];
        graphics::encode_fragment(
            &mut job.0,
            &mut micro,
            f,
            submission(),
            pass(),
            scene(),
            &[],
        )
        .unwrap();
        macro_rules! inspect {
            ($raw:ident) => {{
                let j = unsafe { &*job.0.as_ptr().cast::<agx_submit_wire::$raw::RunFragment>() };
                assert_eq!(j.tag, 1);
                assert_eq!(j.job_params2.tib_blocks, 4);
                assert_eq!(j.job_params3.sample_size, 8);
                assert_eq!(j.job_params3.tib_blocks, 4);
                assert_eq!(j.job_params1.bg.address.get(), 0x1004);
                assert_eq!(j.job_params2.eot_usc, 0x2004);
                assert_eq!(j.job_params3.partial_bg.address.get(), 0x3004);
                assert_eq!(j.process_empty_tiles, 1);
                // A load record with only bit 0x400 omits the color clear.
                // Mesa's BGOBJVALS=0x300, plus G13 main-load bit 0x400.
                assert_eq!(j.job_params2.isp_bgobjvals, 0x700);
                assert_eq!(j.job_params3.isp_bgobjvals, 0x300);
                assert_eq!(j.meta.stamp_value, 0x100);
                assert_eq!(j.tile_count.get(), 60 * 34);
            }};
        }
        match f {
            Firmware::V12_3 => inspect!(raw123),
            Firmware::V13_5 => inspect!(raw135),
        }
        job.0.fill(0xcc);
        graphics::encode_vertex(
            &mut job.0,
            &mut micro,
            f,
            submission(),
            pass(),
            scene(),
            range(0x1500008000, 32),
            8,
            Stamp::new(0x200).unwrap(),
            &[],
        )
        .unwrap();
        macro_rules! inspect {
            ($raw:ident) => {{
                let j = unsafe { &*job.0.as_ptr().cast::<agx_submit_wire::$raw::RunVertex>() };
                assert_eq!(j.tag, 0);
                assert_eq!(j.job_params1.core_mask, [0x7f, 0]);
                assert_eq!(j.job_params1.tiling_control, 0xa041);
                assert_eq!(j.fragment_stamp_slot, 8);
                assert_eq!(j.fragment_stamp_value, 0x200);
                assert_eq!(j.tiling_params.rgn_size, 240);
                assert_eq!(j.tpc_size.get(), 24576);
                assert_eq!(j.meta.stamp_value, 0x100);
            }};
        }
        match f {
            Firmware::V12_3 => inspect!(raw123),
            Firmware::V13_5 => inspect!(raw135),
        }
    }
}
#[test]
fn dimensions_and_buffer_bounds_fail_before_mutation() {
    assert_eq!(Tiling::new(1920, 1080).unwrap().min_tvb_blocks, 16);
    assert!(Tiling::new(0, 1080).is_err());
    assert!(Tiling::new(16385, 1).is_err());
    let mut out = Aligned([0xcc; 4096]);
    let mut micro = [0xcc; 1024];
    let mut r = scene();
    r.preemption.length = 16;
    assert!(
        graphics::encode_fragment(
            &mut out.0,
            &mut micro,
            Firmware::V13_5,
            submission(),
            pass(),
            r,
            &[]
        )
        .is_err()
    );
    assert!(out.0.iter().chain(micro.iter()).all(|b| *b == 0xcc));
    assert!(range((1 << 39) - 4, 8).validate(4).is_err());
    assert!(range(0x1000, usize::MAX).validate(4).is_err());
}
