// SPDX-License-Identifier: GPL-2.0-only
//! G13 secure cache-invalidate ABI, identical for firmware 12.3 and 13.5.
//!
//! Exact source: Asahi Linux 94fb23346d522edf53722357c426a3e58030beea:
//! `mmu.rs:645-836`, `fw/channels.rs:234-243`, `channel.rs:146-203`,
//! `gpu.rs:1577-1590`, `pgtable.rs:232-238`. FwCtl has no opcode field:
//! the final u16 is the observed value 2. It is not a DeviceControl command.
use crate::{FirmwareCompat, FlushSlot, FlushSnapshot};
use core::sync::atomic::{Ordering, fence};

pub const UAT_PAGE_SIZE: u64 = 0x4000;
pub const INVALIDATE_SIZE: usize = 0x14;
pub const RING_ENTRIES: u32 = 0x100;
pub const MAX_FLUSH_BYTES: u64 = u16::MAX as u64 * UAT_PAGE_SIZE;
const ATTR_MASK: u64 = 7 << 2;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    InvalidLeaf,
    InvalidRange,
    InvalidSlot,
    CorruptCursor,
    RecordMismatch,
    InvalidFlushState,
}

/// Upstream's `Prot::is_cached_noncoherent`, including its AP_GPU exception.
pub const fn requires_firmware_flush(pte: u64) -> Result<bool, Error> {
    if pte & 3 != 3 {
        return Err(Error::InvalidLeaf);
    }
    Ok((pte >> 6) & 3 != 2 && pte & ATTR_MASK == 0)
}

/// Reprotect a live leaf without removing its PA or changing access permissions.
/// The caller must publish the changed PTE and outer-shareable TLB invalidation
/// before beginning the handoff flush. This function does neither operation.
pub const fn uncached_leaf(pte: u64) -> Result<u64, Error> {
    if pte & 3 != 3 {
        return Err(Error::InvalidLeaf);
    }
    Ok((pte & !ATTR_MASK) | (2 << 2))
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Invalidate {
    address: u64,
    size: u64,
    slot: FlushSlot,
}

impl Invalidate {
    pub fn new(
        compat: FirmwareCompat,
        slot: FlushSlot,
        address: u64,
        size: u64,
    ) -> Result<Self, Error> {
        // No version-specific variant in upstream FwCtlMsg or mmu's encoder.
        match compat {
            FirmwareCompat::V12_3 | FirmwareCompat::V13_5 => {}
        }
        if slot.index() == 0 || slot.index() > 64 {
            return Err(Error::InvalidSlot);
        }
        if size == 0
            || size > MAX_FLUSH_BYTES
            || (address | size) & (UAT_PAGE_SIZE - 1) != 0
            || address.checked_add(size).is_none()
        {
            return Err(Error::InvalidRange);
        }
        Ok(Self {
            address,
            size,
            slot,
        })
    }

    pub const fn address(self) -> u64 {
        self.address
    }
    pub const fn size(self) -> u64 {
        self.size
    }
    pub const fn slot(self) -> FlushSlot {
        self.slot
    }

    /// Exact twenty-byte TX record. Publish on the dedicated uncached FwCtl
    /// ring, then ring `Message::firmware_control()` (0x84 << 48 on EP 0x21).
    /// Its cursor uses offset 0x10, unlike normal channels' offset 0x20.
    pub fn encode(self) -> [u8; INVALIDATE_SIZE] {
        let mut bytes = [0; INVALIDATE_SIZE];
        bytes[..8].copy_from_slice(&self.address.to_le_bytes());
        bytes[12..16].copy_from_slice(&self.slot.index().to_le_bytes());
        bytes[16..18].copy_from_slice(&((self.size / UAT_PAGE_SIZE) as u16).to_le_bytes());
        bytes[18..20].copy_from_slice(&2u16.to_le_bytes());
        bytes
    }

    /// The channel must have only this request outstanding until completion.
    /// `before` is the actual reserved producer cursor, not a software sequence.
    pub fn acknowledgement(self, before: u32) -> Result<Acknowledgement, Error> {
        if before >= RING_ENTRIES {
            return Err(Error::CorruptCursor);
        }
        Ok(Acknowledgement {
            request: self,
            before,
            after: (before + 1) % RING_ENTRIES,
        })
    }
}

/// Both FwCtl consumption and the matching handoff record are required.
/// This object never changes a handoff state or implies DMA owner retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Acknowledgement {
    request: Invalidate,
    before: u32,
    after: u32,
}
impl Acknowledgement {
    pub const fn producer(self) -> u32 {
        self.after
    }
    pub const fn request(self) -> Invalidate {
        self.request
    }

    /// Load cursors from coherent resident atomics (Acquire) and provide the
    /// corresponding exclusively leased handoff slot snapshot. A wrapped cursor
    /// is valid, but a second AP producer or unrelated record is an error.
    pub fn poll(self, read: u32, write: u32, record: FlushSnapshot) -> Result<bool, Error> {
        if write != self.after || (read != self.before && read != self.after) {
            return Err(Error::CorruptCursor);
        }
        if record.address != self.request.address || record.size != self.request.size {
            return Err(Error::RecordMismatch);
        }
        match record.state {
            1 | 2 => {}
            _ => return Err(Error::InvalidFlushState),
        }
        let complete = read == self.after && record.state == 2;
        if complete {
            fence(Ordering::Acquire);
        }
        Ok(complete)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::mem::{offset_of, size_of};

    #[test]
    fn literal_wire_matches_both_source_versions_and_resident_layout() {
        assert_eq!(size_of::<crate::wire::FwCtlMessage>(), 0x14);
        assert_eq!(offset_of!(crate::wire::FwCtlMessage, slot), 12);
        assert_eq!(offset_of!(crate::wire::FwCtlChannelState, write_ptr), 0x10);
        for compat in [FirmwareCompat::V12_3, FirmwareCompat::V13_5] {
            let record =
                Invalidate::new(compat, FlushSlot::KERNEL, 0xffff_ffa0_0000_4000, 0x8000).unwrap();
            assert_eq!(
                record.encode(),
                [
                    0, 0x40, 0, 0, 0xa0, 0xff, 0xff, 0xff, 0, 0, 0, 0, 64, 0, 0, 0, 2, 0, 2, 0
                ]
            );
        }
    }

    #[test]
    fn actual_protection_fixtures_distinguish_gpu_only_from_fw_cached() {
        // AP2, Attr2: GpuReadWrite; stamp+quiescence+unmap/TLBI suffices.
        let image = 3 | (2 << 6) | (2 << 2) | (1 << 54) | (1 << 55);
        assert_eq!(requires_firmware_flush(image), Ok(false));
        let private = 3 | (1 << 6) | (1 << 54) | (1 << 55);
        assert_eq!(requires_firmware_flush(private), Ok(true));
        let shared = uncached_leaf(private).unwrap();
        assert_eq!(requires_firmware_flush(shared), Ok(false));
        assert_eq!(shared ^ private, 2 << 2);
        assert_eq!(requires_firmware_flush(3 | (2 << 6)), Ok(false));
        assert_eq!(uncached_leaf(0), Err(Error::InvalidLeaf));
    }

    #[test]
    fn no_truncated_page_count_or_context_zero_and_wrap_is_valid() {
        let make = |address, size| {
            Invalidate::new(FirmwareCompat::V13_5, FlushSlot::KERNEL, address, size)
        };
        for (address, size) in [
            (0x4001, 0x4000),
            (0x4000, 0),
            (0x4000, 0x4001),
            (u64::MAX & !0x3fff, 0x4000),
            (0x4000, MAX_FLUSH_BYTES + 0x4000),
        ] {
            assert!(make(address, size).is_err());
        }
        let record = make(0x4000, MAX_FLUSH_BYTES).unwrap();
        assert_eq!(&record.encode()[16..18], &[255, 255]);
        assert!(
            Invalidate::new(
                FirmwareCompat::V12_3,
                FlushSlot::context(0).unwrap(),
                0x4000,
                0x4000
            )
            .is_err()
        );
        for slot in [1, 63] {
            assert!(
                Invalidate::new(
                    FirmwareCompat::V12_3,
                    FlushSlot::context(slot).unwrap(),
                    0x4000,
                    0x4000
                )
                .is_ok()
            );
        }
        let ack = record.acknowledgement(255).unwrap();
        assert_eq!(ack.producer(), 0);
        let mut snapshot = FlushSnapshot {
            state: 1,
            address: record.address(),
            size: record.size(),
        };
        assert_eq!(ack.poll(255, 0, snapshot), Ok(false));
        assert_eq!(ack.poll(0, 0, snapshot), Ok(false));
        snapshot.state = 2;
        assert_eq!(ack.poll(255, 0, snapshot), Ok(false));
        assert_eq!(ack.poll(0, 0, snapshot), Ok(true));
        assert!(ack.poll(0, 1, snapshot).is_err());
        assert!(ack.poll(3, 0, snapshot).is_err());
        snapshot.address += 0x4000;
        assert!(ack.poll(0, 0, snapshot).is_err());
    }
}
