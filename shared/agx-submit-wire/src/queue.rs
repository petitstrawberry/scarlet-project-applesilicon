// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Derived from Asahi fw/workqueue.rs at 94fb23346d522edf53722357c426a3e58030beea.
use crate::{Error, Firmware, Writer, address};
use core::sync::atomic::AtomicU32;

pub const GPU_SCRATCH_SIZE: usize = 0x2c18;
pub const STATE_SIZE: usize = 0x60;
pub const CONTEXT_SIZE: usize = 0x40;
pub const NOTIFIER_LIST_SIZE: usize = 0x18;
pub const RUN_MESSAGE_SIZE: usize = 0x30;
pub const MAX_EVENTS: u32 = 128;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u32)]
pub enum Pipe {
    Vertex = 0,
    Fragment = 1,
    Compute = 2,
}

#[repr(C)]
pub struct RingState {
    pub gpu_doneptr: AtomicU32,
    pub pad_04: [u8; 12],
    pub unknown_10: AtomicU32,
    pub pad_14: [u8; 12],
    pub unknown_20: AtomicU32,
    pub pad_24: [u8; 12],
    pub gpu_rptr: AtomicU32,
    pub pad_34: [u8; 12],
    pub cpu_wptr: AtomicU32,
    pub pad_44: [u8; 12],
    pub ring_size: u32,
    pub pad_54: [u8; 12],
}

pub const fn info_size(firmware: Firmware) -> usize {
    match firmware {
        Firmware::V12_3 => 0xb0,
        Firmware::V13_5 => 0xb8,
    }
}
pub const fn notifier_size(firmware: Firmware) -> usize {
    match firmware {
        Firmware::V12_3 => 0xa8,
        Firmware::V13_5 => 0xb0,
    }
}

#[derive(Clone, Copy, Debug)]
pub struct QueueAddresses {
    pub state: u64,
    pub ring: u64,
    pub notifier_list: u64,
    pub gpu_scratch: u64,
    pub context: u64,
}

/// Initialize only while no firmware reader exists. The caller must also own
/// zeroed GPU_SCRATCH_SIZE scratch bytes, ring_size u64 entries, a context and
/// notifier list. This writes directly to the provided resident descriptor.
pub fn encode_info(
    out: &mut [u8],
    firmware: Firmware,
    a: QueueAddresses,
    uuid: u32,
    priority: u32,
) -> Result<usize, Error> {
    for p in [a.state, a.ring, a.notifier_list, a.gpu_scratch, a.context] {
        address(p, 4)?;
    }
    if priority > 3 {
        return Err(Error::InvalidValue);
    }
    let mut w = Writer::zeroed(out, info_size(firmware))?;
    w.u64(0, a.state);
    w.u64(8, a.ring);
    w.u64(0x10, a.notifier_list);
    w.u64(0x18, a.gpu_scratch);
    w.u32(0x2c, u32::MAX);
    w.u32(0x30, priority);
    w.u32(0x34, priority);
    w.u64(
        0x38,
        [
            0xffff_ffff_ffff_0000,
            0xffff_ffff_0000_0000,
            0xffff_0000_0000_0000,
            0,
        ][priority as usize],
    );
    w.u32(0x40, u32::from(priority == 0));
    w.u32(0x48, [1, 0, 2, 3][priority as usize]);
    w.u32(0x4c, u32::MAX);
    w.u32(0x50, uuid);
    w.u32(0x54, u32::MAX);
    w.u64(
        if firmware == Firmware::V13_5 {
            0xa4
        } else {
            0xa0
        },
        a.context,
    );
    Ok(info_size(firmware))
}

/// Initialize an EMPTY notifier list before firmware can access it.
///
/// m1n1 e132477af421247dbdad654e527ff230c0abfb71 `agx/render.py:142-146`
/// and `fw/agx/cmdqueue.py:435-441`: first_job=0, last_head=self GPU VA,
/// unkptr_10=0. Only +8 is a self pointer; this is not two self-linked pointers.
/// A zero last_head faults when firmware walks `[list+8] -> [+8] -> [head]`.
/// GPU VA, mapping and backing lifetime belong to the caller. Publish these
/// resident bytes before the first RunQueue; never reset a live list.
pub fn initialize_notifier_list(out: &mut [u8], gpu_address: u64) -> Result<(), Error> {
    crate::GpuRange {
        address: gpu_address,
        length: NOTIFIER_LIST_SIZE,
    }
    .validate(4)?;
    let mut w = Writer::zeroed(out, NOTIFIER_LIST_SIZE)?;
    w.u64(8, gpu_address);
    Ok(())
}

pub fn initialize_state(out: &mut [u8], ring_size: u32) -> Result<(), Error> {
    if !(2..=0x10000).contains(&ring_size) {
        return Err(Error::InvalidValue);
    }
    let mut w = Writer::zeroed(out, STATE_SIZE)?;
    w.u32(0x50, ring_size);
    Ok(())
}

pub fn initialize_context(out: &mut [u8]) -> Result<(), Error> {
    let mut w = Writer::zeroed(out, CONTEXT_SIZE)?;
    w.u8(0, 0xff);
    w.u8(1, 0xff);
    w.u8(5, 1);
    w.u8(0x1e, 0xff);
    w.u8(0x23, 2);
    Ok(())
}

/// Notifier's threshold points to a caller-owned, coherent AtomicU64. The
/// threshold is incremented by the number of new events before publication.
pub fn initialize_notifier(
    out: &mut [u8],
    firmware: Firmware,
    threshold: u64,
    generation: u32,
) -> Result<(), Error> {
    address(threshold, 8)?;
    let mut w = Writer::zeroed(out, notifier_size(firmware))?;
    w.u64(0, threshold);
    w.u32(8, generation);
    // Asahi queue/mod.rs Notifier initialization (94fb2334): firmware's
    // notifier timeout/control field is 0x50, including on firmware 13.5.
    w.u32(0x10, 0x50);
    if firmware == Firmware::V13_5 {
        w.u64(0xa8, u64::MAX);
    }
    Ok(())
}

#[derive(Clone, Copy, Debug)]
pub struct RunQueue {
    pub pipe: Pipe,
    pub queue: u64,
    pub write_ptr: u32,
    pub event_slot: u32,
    pub is_new: bool,
}
impl RunQueue {
    pub fn encode(self, out: &mut [u8]) -> Result<(), Error> {
        address(self.queue, 4)?;
        if self.event_slot >= MAX_EVENTS {
            return Err(Error::InvalidValue);
        }
        let mut w = Writer::zeroed(out, RUN_MESSAGE_SIZE)?;
        w.u32(0, self.pipe as u32);
        w.u64(4, self.queue);
        w.u32(12, self.write_ptr);
        w.u32(16, self.event_slot);
        w.u8(20, u8::from(self.is_new));
        Ok(())
    }
}

/// One slot remains vacant, as required by the producer/consumer ring protocol.
pub fn free_slots(write: u32, free: u32, size: u32) -> Result<u32, Error> {
    if size < 2 || write >= size || free >= size {
        return Err(Error::CorruptRing);
    }
    Ok((free + size - write - 1) % size)
}

const _: () = {
    assert!(core::mem::size_of::<RingState>() == STATE_SIZE);
    assert!(core::mem::offset_of!(RingState, gpu_rptr) == 0x30);
    assert!(core::mem::offset_of!(RingState, cpu_wptr) == 0x40);
};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn queue_versions_preserve_unaligned_context() {
        for (firmware, size, offset) in
            [(Firmware::V12_3, 0xb0, 0xa0), (Firmware::V13_5, 0xb8, 0xa4)]
        {
            let mut b = [0xcc; 0xc0];
            encode_info(
                &mut b,
                firmware,
                QueueAddresses {
                    state: 0xffff_ffa8_0000_0100,
                    ring: 0xffff_ffa8_0000_0200,
                    notifier_list: 0xffff_ffa0_0000_0300,
                    gpu_scratch: 0xffff_ffa0_0000_0400,
                    context: 0xffff_ffa0_0000_0500,
                },
                7,
                2,
            )
            .unwrap();
            assert_eq!(
                &b[offset..offset + 8],
                &0xffff_ffa0_0000_0500u64.to_le_bytes()
            );
            assert_eq!(&b[0x38..0x40], &0xffff_0000_0000_0000u64.to_le_bytes());
            assert_eq!(&b[0x2c..0x30], &u32::MAX.to_le_bytes());
            assert!(b[size..].iter().all(|v| *v == 0xcc));
        }
    }
    #[test]
    fn run_message_literal() {
        let mut b = [0xff; 0x30];
        RunQueue {
            pipe: Pipe::Fragment,
            queue: 0xffff_ffa0_1234_5000,
            write_ptr: 7,
            event_slot: 42,
            is_new: true,
        }
        .encode(&mut b)
        .unwrap();
        assert_eq!(
            &b[..24],
            &[
                1, 0, 0, 0, 0, 0x50, 0x34, 0x12, 0xa0, 0xff, 0xff, 0xff, 7, 0, 0, 0, 42, 0, 0, 0,
                1, 0, 0, 0
            ]
        );
        assert!(b[24..].iter().all(|v| *v == 0));
    }
    #[test]
    fn ring_reserves_empty_slot() {
        assert_eq!(free_slots(0, 0, 4), Ok(3));
        assert_eq!(free_slots(3, 0, 4), Ok(0));
        assert_eq!(free_slots(1, 3, 4), Ok(1));
        assert_eq!(free_slots(4, 0, 4), Err(Error::CorruptRing));
    }
}
