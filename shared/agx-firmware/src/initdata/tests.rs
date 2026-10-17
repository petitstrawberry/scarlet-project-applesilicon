// SPDX-License-Identifier: GPL-2.0-only
extern crate std;
use super::*;
use crate::wire::*;
use core::mem::{align_of, offset_of, size_of};
use std::{vec, vec::Vec};

fn bytes(words: &[u64]) -> &[u8] {
    // SAFETY: u64 has no padding; every byte is initialized.
    unsafe { core::slice::from_raw_parts(words.as_ptr().cast(), words.len() * 8) }
}
fn bytes_mut(words: &mut [u64]) -> &mut [u8] {
    // SAFETY: exclusive initialized storage; every resulting u64 bit pattern is valid.
    unsafe { core::slice::from_raw_parts_mut(words.as_mut_ptr().cast(), words.len() * 8) }
}
fn read64(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}

struct Fixture {
    buffers: [Vec<u64>; 6],
    va: [u64; 6],
    addresses: Addresses,
    cal_a: Vec<u8>,
    cal_b: Vec<u8>,
    cal_globals: Vec<u8>,
    io: Vec<IoMapping>,
}

impl Fixture {
    fn new(compat: FirmwareCompat) -> Self {
        let layout = compat.calibration_layout();
        let sizes = [
            compat.initdata_size(),
            RUNTIME_SIZE,
            FW_STATUS_SIZE,
            layout.hw_a_size,
            layout.hw_b_size,
            layout.globals_size,
        ];
        let buffers = sizes.map(|size| vec![0xeeee_eeee_eeee_eeee; size.div_ceil(8) + 1]);
        let mut cursor = 0xffff_ffa0_0000_0000u64;
        let mut next = || {
            let result = cursor;
            cursor += 0x20_0000;
            result
        };
        let va = core::array::from_fn(|_| next());
        let channels = core::array::from_fn(|_| ChannelInfo {
            state: Le64::new(next()),
            ring: Le64::new(next()),
        });
        let fwctl = ChannelInfo {
            state: Le64::new(next()),
            ring: Le64::new(next()),
        };
        let addresses = Addresses {
            channels,
            fwctl,
            region_a: next(),
            stats_vertex: next(),
            stats_fragment: next(),
            stats_compute: next(),
            fault_info: next(),
            timestamp_scratch: next(),
            scratch_1b8: next(),
            scratch_1c0: next(),
            scratch_1c8: next(),
            buffer_mgr_gpu: BUFFER_MGR_GPU,
            buffer_mgr_fw: next(),
            fwlog_payload: next(),
            timestamp_area: TIMESTAMP_AREA,
            ttbs_physical: 0x8_1000_0000,
        };
        let io = M1_MMIO[..layout.io_count]
            .iter()
            .map(|spec| match spec {
                Some((physical, size, writable)) => IoMapping {
                    physical: Le64::new(*physical),
                    virtual_address: Le64::new(next() + (physical & 0x3fff)),
                    total_size: *size,
                    element_size: *size,
                    readwrite: Le64::new(u64::from(*writable)),
                },
                None => IoMapping::default(),
            })
            .collect();
        // Synthetic host fixtures test encoding only, not usable calibration.
        let cal_a = vec![0x6a; layout.hw_a_size];
        let mut cal_b = vec![0x2b; layout.hw_b_size];
        put32(&mut cal_b, layout.chip_id_offset, 0x8103);
        let cal_globals = vec![0x3c; layout.globals_size];
        Self {
            buffers,
            va,
            addresses,
            cal_a,
            cal_b,
            cal_globals,
            io,
        }
    }
    fn initialize(&mut self, compat: FirmwareCompat) -> Result<PreparedInitData, Error> {
        self.initialize_using(compat, false)
    }

    fn initialize_using(
        &mut self,
        compat: FirmwareCompat,
        zeroed: bool,
    ) -> Result<PreparedInitData, Error> {
        let [init, runtime, fw_status, hw_a, hw_b, globals] = &mut self.buffers;
        let mut memory = ResidentInitData {
            init: Region {
                gpu_va: self.va[0],
                bytes: bytes_mut(init),
            },
            runtime: Region {
                gpu_va: self.va[1],
                bytes: bytes_mut(runtime),
            },
            fw_status: Region {
                gpu_va: self.va[2],
                bytes: bytes_mut(fw_status),
            },
            hw_a: Region {
                gpu_va: self.va[3],
                bytes: bytes_mut(hw_a),
            },
            hw_b: Region {
                gpu_va: self.va[4],
                bytes: bytes_mut(hw_b),
            },
            globals: Region {
                gpu_va: self.va[5],
                bytes: bytes_mut(globals),
            },
        };
        let calibration = CalibrationBlobs {
            hw_a: &self.cal_a,
            hw_b: &self.cal_b,
            globals: &self.cal_globals,
        };
        if zeroed {
            // SAFETY: zeroed-mode tests explicitly zero the complete destination
            // storage before this call; none of it is published to any peer.
            unsafe {
                initialize_zeroed(compat, &mut memory, &self.addresses, calibration, &self.io)
            }
        } else {
            initialize(compat, &mut memory, &self.addresses, calibration, &self.io)
        }
    }
    fn untouched(&self) -> bool {
        self.buffers
            .iter()
            .all(|words| words.iter().all(|word| *word == 0xeeee_eeee_eeee_eeee))
    }
}

#[test]
fn resident_wire_offsets_match_both_pinned_sources() {
    assert_eq!(size_of::<InitData135>(), 0xbc);
    assert_eq!(size_of::<InitData123>(), 0xb4);
    assert_eq!(align_of::<InitData135>(), 4);
    assert_eq!(offset_of!(InitData135, common), 8);
    assert_eq!(offset_of!(InitData123, runtime), 0x10);
    assert_eq!(offset_of!(InitData123, globals), 0x18);
    assert_eq!(offset_of!(InitData123, fw_status), 0x20);
    assert_eq!(offset_of!(InitData123, levels), 0x2c);
    assert_eq!(offset_of!(InitData123, host_mapped_fw_allocations), 0xa0);
    assert_eq!(offset_of!(UatLevelInfo, physical_mask), 0x10);
    assert_eq!(size_of::<RuntimePointers>(), 0x6bc0);
    assert_eq!(offset_of!(RuntimePointers, device_control), 0xc0);
    assert_eq!(offset_of!(RuntimePointers, event), 0xd0);
    assert_eq!(offset_of!(RuntimePointers, fw_log), 0xe0);
    assert_eq!(offset_of!(RuntimePointers, ktrace), 0xf0);
    assert_eq!(offset_of!(RuntimePointers, stats), 0x100);
    assert_eq!(offset_of!(RuntimePointers, stats_vertex), 0x170);
    assert_eq!(offset_of!(RuntimePointers, hw_a), 0x188);
    assert_eq!(offset_of!(RuntimePointers, hw_b), 0x1a0);
    assert_eq!(offset_of!(RuntimePointers, fwlog_payload), 0x1b0);
    assert_eq!(offset_of!(RuntimePointers, buffer_mgr_gpu), 0x214);
    assert_eq!(offset_of!(RuntimePointers, buffer_mgr_fw), 0x21c);
    assert_eq!(
        offset_of!(RuntimePointers, scratch) + offset_of!(RuntimeScratch, unknown_6b38),
        0x6b38
    );
    assert_eq!(size_of::<FwStatus>(), 0x80);
    assert_eq!(offset_of!(FwStatus, halt_count), 0x10);
    assert_eq!(offset_of!(FwStatus, halted), 0x20);
    assert_eq!(offset_of!(FwStatus, resume), 0x30);
    assert_eq!(offset_of!(ChannelState, write_ptr), 0x20);
    assert_eq!(offset_of!(FwCtlChannelState, write_ptr), 0x10);
    assert_eq!(size_of::<FwLogChannelState>(), 0x120);
    assert_eq!(offset_of!(RunWorkQueueMessage, work_queue), 4);
    assert_eq!(size_of::<EventMessage>(), 0x38);
    assert_eq!(size_of::<StatsMessage135>(), 0x40);
    assert_eq!(size_of::<StatsMessage123>(), 0x30);
}

#[test]
fn initializes_each_abi_in_place_and_preserves_allocation_tails() {
    for compat in [FirmwareCompat::V13_5, FirmwareCompat::V12_3] {
        let mut f = Fixture::new(compat);
        let layout = compat.calibration_layout();
        let result = f.initialize(compat).unwrap();
        let init = bytes(&f.buffers[0]);
        let base = if compat == FirmwareCompat::V13_5 {
            assert_eq!(&init[..8], &[0xa0, 0x6b, 0x28, 0x1f, 1, 6, 0xb0, 0]);
            8
        } else {
            0
        };
        assert_eq!(read64(init, base), f.addresses.region_a);
        assert_eq!(read64(init, base + 0x10), f.va[1]);
        assert_eq!(read64(init, base + 0x18), f.va[5]);
        assert_eq!(read64(init, base + 0x20), f.va[2]);
        assert_eq!(&init[base + 0x28..base + 0x2c], &[0, 0x40, 14, 3]);
        for (i, (shift, count)) in [(36, 8), (25, 2048), (14, 2048)].iter().enumerate() {
            let offset = base + 0x2c + i * 0x20;
            assert_eq!(&init[offset..offset + 4], &[8, 14, 14, *shift]);
            assert_eq!(read64(init, offset + 0x10), 0xff_ffff_c000);
            assert_eq!(read64(init, offset + 0x18), (count - 1) << shift);
        }
        assert_eq!(read32(init, base + 0xa0), 1);
        let runtime = bytes(&f.buffers[1]);
        assert_eq!(read64(runtime, 0xc0), f.addresses.channels[12].state.get());
        assert_eq!(read64(runtime, 0x188), f.va[3]);
        assert_eq!(read64(runtime, 0x1a0), f.va[4]);
        assert_eq!(read64(runtime, 0x1a8), f.va[4]);
        assert_eq!(read64(runtime, 0x1b0), f.addresses.fwlog_payload);
        assert_eq!(read64(runtime, 0x214), BUFFER_MGR_GPU);
        assert_eq!(read64(runtime, 0x21c), f.addresses.buffer_mgr_fw);
        assert_eq!(read32(runtime, 0x6b38), 0xff);
        assert!(runtime[0x280..0x6b38].iter().all(|b| *b == 0));
        let status = bytes(&f.buffers[2]);
        assert_eq!(read64(status, 0), f.addresses.fwctl.state.get());
        assert!(status[0x10..0x80].iter().all(|b| *b == 0));
        assert_eq!(&bytes(&f.buffers[3])[..layout.hw_a_size], f.cal_a);
        let hwb = bytes(&f.buffers[4]);
        assert_eq!(read64(hwb, layout.ttbs_offset), f.addresses.ttbs_physical);
        assert_eq!(read64(hwb, layout.timestamp_offset), TIMESTAMP_AREA);
        assert_eq!(
            read64(hwb, layout.io_offset + 7 * 0x20 + 8),
            f.io[7].virtual_address.get()
        );
        assert_eq!(read32(bytes(&f.buffers[5]), layout.do_init_offset), 1);
        assert_eq!(read32(bytes(&f.buffers[5]), 0), 0);
        assert_eq!(result.message, Message::init_data_kernel(f.va[0]).unwrap());
        assert_eq!(
            result.device_control_opcode,
            compat.device_control_initialize_opcode()
        );
        let sizes = [
            compat.initdata_size(),
            RUNTIME_SIZE,
            FW_STATUS_SIZE,
            layout.hw_a_size,
            layout.hw_b_size,
            layout.globals_size,
        ];
        for (storage, size) in f.buffers.iter().zip(sizes) {
            assert!(bytes(storage)[size..].iter().all(|b| *b == 0xee));
        }
    }
}

#[test]
fn rejects_bad_calibration_and_io_without_partial_writes() {
    let compat = FirmwareCompat::V13_5;
    let mut f = Fixture::new(compat);
    f.cal_a.pop();
    assert_eq!(f.initialize(compat), Err(Error::InvalidCalibration));
    assert!(f.untouched());
    let mut f = Fixture::new(compat);
    put32(
        &mut f.cal_b,
        compat.calibration_layout().chip_id_offset,
        0x8112,
    );
    assert_eq!(f.initialize(compat), Err(Error::InvalidCalibration));
    assert!(f.untouched());
    let mut f = Fixture::new(compat);
    f.io[7].virtual_address = Le64::new(f.io[7].virtual_address.get() + 4);
    assert_eq!(f.initialize(compat), Err(Error::InvalidIoMapping));
    assert!(f.untouched());
    let mut f = Fixture::new(compat);
    f.io[4] = f.io[0]; // Firmware expects an empty slot here.
    assert_eq!(f.initialize(compat), Err(Error::InvalidIoMapping));
    assert!(f.untouched());
}

#[test]
fn validates_all_pointer_spans_and_m1_physical_limit_before_writes() {
    let compat = FirmwareCompat::V13_5;
    let mut f = Fixture::new(compat);
    f.va[1] = f.va[0] & ((1 << 44) - 1); // Alias through another pointer representation.
    assert_eq!(f.initialize(compat), Err(Error::AddressOverlap));
    assert!(f.untouched());
    let mut f = Fixture::new(compat);
    f.addresses.ttbs_physical = 1 << 40;
    assert_eq!(f.initialize(compat), Err(Error::InvalidRange));
    assert!(f.untouched());
    let mut f = Fixture::new(compat);
    f.va[1] = 0xffff_ffff_ffff_c000; // Runtime extends past the 40-bit boundary.
    assert_eq!(f.initialize(compat), Err(Error::InvalidGpuAddress));
    assert!(f.untouched());
    let mut f = Fixture::new(compat);
    f.buffers[2].truncate(1);
    assert_eq!(f.initialize(compat), Err(Error::RegionTooSmall));
    assert!(f.untouched());
    let mut f = Fixture::new(compat);
    f.addresses.channels[14].state = f.addresses.channels[13].state;
    assert_eq!(f.initialize(compat), Err(Error::AddressOverlap));
    assert!(f.untouched());
}

#[test]
fn version_word_is_not_the_runtime_allocation_size() {
    let mut f = Fixture::new(FirmwareCompat::V13_5);
    f.buffers[1].truncate(0x6ba0 / 8);
    assert_eq!(
        f.initialize(FirmwareCompat::V13_5),
        Err(Error::RegionTooSmall)
    );
    assert!(f.untouched());
    assert_eq!(
        offset_of!(RuntimePointers, scratch) + offset_of!(RuntimeScratch, unknown_6b38) + 4 + 0x84,
        0x6bc0
    );
}

#[test]
fn channel_and_auxiliary_initialization_respects_wire_extents_and_abi() {
    for compat in [FirmwareCompat::V12_3, FirmwareCompat::V13_5] {
        for kind in [
            ChannelKind::Pipe,
            ChannelKind::DeviceControl,
            ChannelKind::Event,
            ChannelKind::FwLog,
            ChannelKind::KTrace,
            ChannelKind::Stats,
            ChannelKind::FwCtl,
        ] {
            let layout = kind.layout(compat);
            let mut state = vec![u64::MAX; layout.state_size.div_ceil(8) + 1];
            let mut ring = vec![u64::MAX; layout.ring_size.div_ceil(8) + 1];
            initialize_channel(kind, compat, bytes_mut(&mut state), bytes_mut(&mut ring)).unwrap();
            assert!(bytes(&state)[..layout.state_size].iter().all(|b| *b == 0));
            assert!(
                bytes(&state)[layout.state_size..]
                    .iter()
                    .all(|b| *b == 0xff)
            );
            assert!(bytes(&ring)[..layout.ring_size].iter().all(|b| *b == 0));
            assert!(bytes(&ring)[layout.ring_size..].iter().all(|b| *b == 0xff));
            if kind == ChannelKind::DeviceControl {
                initialize_device_control(compat, bytes_mut(&mut ring)).unwrap();
                assert_eq!(
                    read32(bytes(&ring), 0),
                    compat.device_control_initialize_opcode()
                );
            }
        }
    }
    assert_eq!(
        ChannelKind::FwLog.layout(FirmwareCompat::V13_5).ring_size,
        0x15000
    );
    assert_eq!(Auxiliary::FwLogPayload.size(), 0x51000);
    let mut frag = vec![u64::MAX; Auxiliary::StatsFragment.size().div_ceil(8) + 1];
    initialize_auxiliary(Auxiliary::StatsFragment, bytes_mut(&mut frag)).unwrap();
    assert_eq!(read32(bytes(&frag), 0x108), u32::MAX);
    assert_eq!(read32(bytes(&frag), 0x120), u32::MAX);
    assert_eq!(read32(bytes(&frag), 0x104), 0);
    assert!(
        bytes(&frag)[Auxiliary::StatsFragment.size()..]
            .iter()
            .all(|b| *b == 0xff)
    );
    let mut state = [u64::MAX; 6];
    let mut short_ring = [u64::MAX; 1];
    assert_eq!(
        initialize_channel(
            ChannelKind::DeviceControl,
            FirmwareCompat::V13_5,
            bytes_mut(&mut state),
            bytes_mut(&mut short_ring)
        ),
        Err(Error::RegionTooSmall)
    );
    assert!(state.iter().all(|word| *word == u64::MAX));
}

#[test]
fn untouched_zeroed_graph_matches_safe_initializer_for_both_abis() {
    for compat in [FirmwareCompat::V13_5, FirmwareCompat::V12_3] {
        let mut clearing = Fixture::new(compat);
        let mut zeroed = Fixture::new(compat);
        for buffer in &mut clearing.buffers {
            buffer.fill(0);
        }
        for buffer in &mut zeroed.buffers {
            buffer.fill(0);
        }
        assert_eq!(
            clearing.initialize(compat).unwrap(),
            zeroed.initialize_using(compat, true).unwrap()
        );
        assert_eq!(clearing.buffers, zeroed.buffers);
    }
}

#[test]
fn zeroed_helpers_apply_only_nonzero_defaults_and_validate_storage() {
    for kind in [
        Auxiliary::RegionA,
        Auxiliary::StatsVertex,
        Auxiliary::StatsFragment,
        Auxiliary::StatsCompute,
        Auxiliary::FaultInfo,
        Auxiliary::TimestampScratch,
        Auxiliary::Scratch1b8,
        Auxiliary::Scratch1c0,
        Auxiliary::Scratch1c8,
        Auxiliary::BufferManager,
        Auxiliary::FwLogPayload,
    ] {
        let mut clearing = vec![0u64; kind.size().div_ceil(8) + 1];
        let mut zeroed = clearing.clone();
        initialize_auxiliary(kind, bytes_mut(&mut clearing)).unwrap();
        // SAFETY: logical storage is freshly zeroed and has no firmware reader.
        unsafe { initialize_auxiliary_zeroed(kind, bytes_mut(&mut zeroed)) }.unwrap();
        assert_eq!(clearing, zeroed);
    }
    for compat in [FirmwareCompat::V13_5, FirmwareCompat::V12_3] {
        for kind in [
            ChannelKind::Pipe,
            ChannelKind::DeviceControl,
            ChannelKind::Event,
            ChannelKind::FwLog,
            ChannelKind::KTrace,
            ChannelKind::Stats,
            ChannelKind::FwCtl,
        ] {
            let layout = kind.layout(compat);
            let mut state = vec![0u64; layout.state_size.div_ceil(8)];
            let mut ring = vec![0u64; layout.ring_size.div_ceil(8)];
            // SAFETY: new, zeroed, unpublished allocations.
            assert_eq!(
                unsafe {
                    initialize_channel_zeroed(
                        kind,
                        compat,
                        bytes_mut(&mut state),
                        bytes_mut(&mut ring),
                    )
                },
                Ok(layout)
            );
            assert!(state.iter().chain(&ring).all(|word| *word == 0));
            assert_eq!(
                validate_channel_storage(
                    kind,
                    compat,
                    bytes(&state),
                    &bytes(&ring)[..layout.ring_size - 1]
                ),
                Err(Error::RegionTooSmall)
            );
        }
    }
}
