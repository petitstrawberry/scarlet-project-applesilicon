//! M1 UAT page-table construction, independent of physical allocation policy.
//!
//! A context has separate 39-bit TTBR0/TTBR1 halves, three table levels and
//! 16 KiB pages. Physical backing need not be contiguous between those pages.
//! Preparation may allocate table pages; mapping prepared ranges only writes
//! PTEs and never allocates or copies resource data.
//!
//! Register/permission reference: Asahi Linux pgtable.rs at
//! 94fb23346d522edf53722357c426a3e58030beea and m1n1 hw/uat.py.
//! Firmware handoff, cache maintenance and TLB invalidation belong to the
//! kernel owner. A successful table edit alone does not retire any GPU work.
#![no_std]
#![deny(unsafe_op_in_unsafe_fn)]

use core::sync::atomic::{AtomicU64, Ordering};

pub const PAGE_SHIFT: u32 = 14;
pub const PAGE_SIZE: u64 = 1 << PAGE_SHIFT;
pub const TABLE_ENTRIES: usize = 2048;
pub const HALF_SIZE: u64 = 1 << 39;
// t8103 has a 40-bit output address space. A descriptor's address field being
// wider does not make a physical address above this hardware limit usable.
const PHYSICAL_MASK: u64 = ((1 << 40) - 1) & !(PAGE_SIZE - 1);
const TYPE_MASK: u64 = 3;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    Alignment,
    Address,
    Empty,
    Overflow,
    OutOfTables,
    CorruptTable,
    NotPrepared,
    AlreadyMapped,
    NotMapped,
    ProtectionMismatch,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Half {
    User,
    Kernel,
}

impl Half {
    /// Accept low hardware addresses, 44-bit firmware pointers, or the normal
    /// sign-extended kernel alias. Never silently wrap an unrelated address.
    fn offset(self, address: u64) -> Result<u64, Error> {
        match self {
            Self::User if address < HALF_SIZE => Ok(address),
            Self::Kernel => {
                let raw = address & ((1 << 40) - 1);
                if raw < HALF_SIZE {
                    return Err(Error::Address);
                }
                let upper = address >> 40;
                if upper == 0 || upper == 0xf || upper == 0xff_ffff {
                    Ok(raw - HALF_SIZE)
                } else {
                    Err(Error::Address)
                }
            }
            _ => Err(Error::Address),
        }
    }

    fn range(self, start: u64, length: u64) -> Result<u64, Error> {
        let offset = self.offset(start)?;
        if length == 0 {
            return Err(Error::Empty);
        }
        if (offset | length) & (PAGE_SIZE - 1) != 0 {
            return Err(Error::Alignment);
        }
        if offset.checked_add(length).ok_or(Error::Overflow)? > HALF_SIZE {
            return Err(Error::Address);
        }
        Ok(offset)
    }
}

/// A physical extent, borrowed during map. No ownership or pixel bytes cross
/// this interface. The kernel must retain each backing owner until retirement.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhysicalSpan {
    pub address: u64,
    pub length: u64,
}

impl PhysicalSpan {
    fn validate(self) -> Result<(), Error> {
        physical(self.address)?;
        if self.length == 0 {
            return Err(Error::Empty);
        }
        if self.length & (PAGE_SIZE - 1) != 0 {
            return Err(Error::Alignment);
        }
        if self
            .address
            .checked_add(self.length)
            .ok_or(Error::Overflow)?
            > 1 << 40
        {
            return Err(Error::Address);
        }
        Ok(())
    }
}

fn physical(address: u64) -> Result<u64, Error> {
    if address & (PAGE_SIZE - 1) != 0 {
        return Err(Error::Alignment);
    }
    if address & !PHYSICAL_MASK != 0 {
        return Err(Error::Address);
    }
    Ok(address)
}

/// UAT protection combinations from Asahi's `pgtable::prot`. These bits are
/// specific to Apple's GPU/firmware access matrix, not
/// interchangeable with the host CPU's ordinary ARM page permissions.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Protection {
    GpuReadOnly,
    GpuReadWrite,
    FirmwareSharedReadOnly,
    FirmwareSharedReadWrite,
    FirmwarePrivateReadWrite,
    FirmwareGpuSharedReadWrite,
    FirmwareGpuPrivateReadWrite,
    FirmwareWriteGpuReadPrivate,
    /// FW read/write, GPU read-only, with uncached/coherent FW attributes.
    FirmwareWriteGpuReadShared,
    FirmwareMmioReadWrite,
    FirmwareMmioReadOnly,
}

impl Protection {
    pub fn pte(self, address: u64) -> Result<u64, Error> {
        let (ap, uxn, pxn, attribute) = match self {
            Self::GpuReadOnly => (2, 0, 0, 2),
            Self::GpuReadWrite => (2, 1, 0, 2),
            Self::FirmwareSharedReadOnly => (1, 0, 0, 2),
            Self::FirmwareSharedReadWrite => (1, 1, 0, 2),
            Self::FirmwarePrivateReadWrite => (1, 1, 0, 0),
            Self::FirmwareGpuSharedReadWrite => (0, 1, 1, 2),
            Self::FirmwareGpuPrivateReadWrite => (0, 1, 1, 0),
            Self::FirmwareWriteGpuReadPrivate => (1, 1, 1, 0),
            Self::FirmwareWriteGpuReadShared => (1, 1, 1, 2),
            Self::FirmwareMmioReadWrite => (1, 1, 0, 1),
            Self::FirmwareMmioReadOnly => (1, 0, 0, 1),
        };
        Ok(physical(address)?
            | 3
            | (attribute << 2)
            | (1 << 10)
            | (pxn << 53)
            | (uxn << 54)
            | (1 << 55)
            | (ap << 6))
    }
}

// CPU virtual aliases need only atomic alignment. The hardware's separate
// physical 16 KiB requirement is checked on every table address.
#[repr(C)]
pub struct Table {
    entries: [AtomicU64; TABLE_ENTRIES],
}

impl Table {
    pub const fn zeroed() -> Self {
        Self {
            entries: [const { AtomicU64::new(0) }; TABLE_ENTRIES],
        }
    }

    pub fn entry(&self, index: usize) -> u64 {
        self.entries[index].load(Ordering::Acquire)
    }
}

/// Storage for resident, exclusively CPU-managed table pages.
///
/// # Safety
/// Every successful allocation must name a unique, zeroed, 16 KiB aligned
/// physical page whose `Table` remains resident and address-stable until all
/// roots using the store are quiesced. `table` must preserve physical identity,
/// and must keep returning previously allocated pages. No other CPU or firmware
/// writer may edit these pages during an operation on a Root. Implementations
/// must publish dirty writes and retain storage through hardware invalidation.
pub unsafe trait TableStore {
    fn allocate_zeroed(&mut self) -> Result<u64, Error>;
    fn table(&self, physical: u64) -> Option<&Table>;
    fn mark_dirty(&mut self, physical: u64);
}

/// One half of a context's page tables. The store, rather than this descriptor,
/// owns table memory. Dropping a Root never frees pages behind a running GPU.
pub struct Root {
    physical: u64,
    half: Half,
}

impl Root {
    pub fn new(store: &mut impl TableStore, half: Half) -> Result<Self, Error> {
        let root = physical(store.allocate_zeroed()?)?;
        if store.table(root).is_none() {
            return Err(Error::CorruptTable);
        }
        store.mark_dirty(root);
        Ok(Self {
            physical: root,
            half,
        })
    }

    pub fn physical_address(&self) -> u64 {
        self.physical
    }

    /// Adopt the firmware's existing TTBR1 without clearing any entry.
    ///
    /// # Safety
    /// The store must retain the complete inherited tree, and firmware handoff
    /// must have granted the host exclusive mutation of this shared root.
    pub unsafe fn adopt_kernel(store: &impl TableStore, address: u64) -> Result<Self, Error> {
        let address = physical(address)?;
        store.table(address).ok_or(Error::CorruptTable)?;
        Ok(Self {
            physical: address,
            half: Half::Kernel,
        })
    }

    /// TTBR ASID belongs in bits 63:48; this is not a leaf/table descriptor.
    pub fn ttbr(&self, asid: u16) -> u64 {
        self.physical | (u64::from(asid) << 48) | 1
    }

    /// Allocate missing table pages, leaving every leaf unmapped. If capacity
    /// runs out, existing empty tables remain available for a later retry;
    /// no data mapping or backing lease has been published on this path.
    pub fn prepare(
        &mut self,
        store: &mut impl TableStore,
        start: u64,
        length: u64,
    ) -> Result<(), Error> {
        let offset = self.half.range(start, length)?;
        let mut cursor = offset;
        while cursor < offset + length {
            let mut table = self.physical;
            for index in [
                ((cursor >> 36) & 7) as usize,
                ((cursor >> 25) & 2047) as usize,
            ] {
                let entry = store.table(table).ok_or(Error::CorruptTable)?.entry(index);
                let child = if entry == 0 {
                    let child = physical(store.allocate_zeroed()?)?;
                    if store.table(child).is_none() {
                        return Err(Error::CorruptTable);
                    }
                    store.mark_dirty(child);
                    store.table(table).ok_or(Error::CorruptTable)?.entries[index]
                        .store(child | 3, Ordering::Release);
                    store.mark_dirty(table);
                    child
                } else {
                    child_table(store, entry)?
                };
                table = child;
            }
            // One L3 table covers 32 MiB. Skip its remaining entries.
            let next = ((cursor >> 25) + 1) << 25;
            cursor = next.min(offset + length);
        }
        Ok(())
    }

    /// Map previously prepared leaves. Preflight covers all spans and leaves
    /// before the first write: rejected requests never publish partial mappings.
    /// The caller publishes cache lines and invalidates the affected UAT range
    /// before making the new GPU addresses available to commands.
    pub fn map(
        &mut self,
        store: &mut impl TableStore,
        start: u64,
        spans: &[PhysicalSpan],
        protection: Protection,
    ) -> Result<u64, Error> {
        let mut length = 0u64;
        for span in spans {
            span.validate()?;
            length = length.checked_add(span.length).ok_or(Error::Overflow)?;
        }
        let offset = self.half.range(start, length)?;
        let mut cursor = offset;
        while cursor < offset + length {
            let (table, index) = self.leaf(store, cursor)?;
            if store.table(table).ok_or(Error::CorruptTable)?.entry(index) != 0 {
                return Err(Error::AlreadyMapped);
            }
            cursor += PAGE_SIZE;
        }
        cursor = offset;
        for span in spans {
            let mut address = span.address;
            let end = address + span.length;
            while address < end {
                // Stable resident tables were checked above. No table allocation,
                // backing copy or fallible transport operation occurs here.
                let (table, index) = self
                    .leaf(store, cursor)
                    .expect("preflight table remains resident");
                let non_global = if self.half == Half::User { 1 << 11 } else { 0 };
                let pte = protection
                    .pte(address)
                    .expect("preflight physical span remains valid")
                    | non_global;
                store
                    .table(table)
                    .expect("preflight table remains resident")
                    .entries[index]
                    .store(pte, Ordering::Release);
                store.mark_dirty(table);
                cursor += PAGE_SIZE;
                address += PAGE_SIZE;
            }
        }
        Ok(length)
    }

    /// Validate the exact physical owner and protection of every live leaf.
    ///
    /// Includes the complete descriptor (PA, permissions, attributes, AF and
    /// user nG). A wrong physical tail or any unexpected descriptor bit returns
    /// `ProtectionMismatch`; no bits are silently masked to accept a match.
    /// This neither allocates nor writes tables/dirty metadata. Hold the same
    /// UAT writer exclusion through the subsequent unmap; success does not
    /// establish GPU completion, a cache/TLB barrier, or an ownership lease.
    pub fn validate_mapping(
        &self,
        store: &impl TableStore,
        start: u64,
        spans: &[PhysicalSpan],
        protection: Protection,
    ) -> Result<u64, Error> {
        let mut length = 0u64;
        for span in spans {
            span.validate()?;
            length = length.checked_add(span.length).ok_or(Error::Overflow)?;
        }
        let offset = self.half.range(start, length)?;
        let non_global = if self.half == Half::User { 1 << 11 } else { 0 };
        let mut cursor = offset;
        for span in spans {
            let mut address = span.address;
            let end = address + span.length;
            while address < end {
                let (table, index) = self.leaf(store, cursor)?;
                let entry = store.table(table).ok_or(Error::CorruptTable)?.entry(index);
                if entry & TYPE_MASK != 3 {
                    return Err(Error::NotMapped);
                }
                if entry != protection.pte(address)? | non_global {
                    return Err(Error::ProtectionMismatch);
                }
                cursor += PAGE_SIZE;
                address += PAGE_SIZE;
            }
        }
        Ok(length)
    }

    /// Replace permissions/cache attributes in place, preserving every PA and
    /// the complete mapping. Every old descriptor must match `expected` before
    /// any entry changes. No allocation, payload copy or temporary unmapped
    /// interval is introduced. Caller owns cache/TLB publication and excludes
    /// concurrent accesses throughout the hardware-required transition.
    pub fn reprotect(
        &mut self,
        store: &mut impl TableStore,
        start: u64,
        length: u64,
        expected: Protection,
        replacement: Protection,
    ) -> Result<(), Error> {
        let offset = self.half.range(start, length)?;
        let non_global = if self.half == Half::User { 1 << 11 } else { 0 };
        for cursor in (offset..offset + length).step_by(PAGE_SIZE as usize) {
            let (table, index) = self.leaf(store, cursor)?;
            let entry = store.table(table).ok_or(Error::CorruptTable)?.entry(index);
            if entry & TYPE_MASK != 3 {
                return Err(Error::NotMapped);
            }
            let physical = entry & PHYSICAL_MASK;
            if entry != expected.pte(physical)? | non_global {
                return Err(Error::ProtectionMismatch);
            }
        }
        for cursor in (offset..offset + length).step_by(PAGE_SIZE as usize) {
            let (table, index) = self
                .leaf(store, cursor)
                .expect("preflight table remains resident");
            let entry = store
                .table(table)
                .expect("preflight table remains resident")
                .entry(index);
            let updated = replacement
                .pte(entry & PHYSICAL_MASK)
                .expect("preflight physical address remains valid")
                | non_global;
            store
                .table(table)
                .expect("preflight table remains resident")
                .entries[index]
                .store(updated, Ordering::Release);
            store.mark_dirty(table);
        }
        Ok(())
    }

    /// Remove leaves without freeing or recycling any backing or table page.
    /// The kernel must retain the retired owners through the firmware cache/TLB
    /// invalidation sequence and confirmed completion, including fault recovery.
    pub fn unmap(
        &mut self,
        store: &mut impl TableStore,
        start: u64,
        length: u64,
    ) -> Result<(), Error> {
        let offset = self.half.range(start, length)?;
        for cursor in (offset..offset + length).step_by(PAGE_SIZE as usize) {
            let (table, index) = self.leaf(store, cursor)?;
            if store.table(table).ok_or(Error::CorruptTable)?.entry(index) & TYPE_MASK != 3 {
                return Err(Error::NotMapped);
            }
        }
        for cursor in (offset..offset + length).step_by(PAGE_SIZE as usize) {
            let (table, index) = self
                .leaf(store, cursor)
                .expect("preflight table remains resident");
            store
                .table(table)
                .expect("preflight table remains resident")
                .entries[index]
                .store(0, Ordering::Release);
            store.mark_dirty(table);
        }
        Ok(())
    }

    pub fn translate(&self, store: &impl TableStore, address: u64) -> Result<u64, Error> {
        let offset = self.half.offset(address)?;
        let (table, index) = self.leaf(store, offset)?;
        let entry = store.table(table).ok_or(Error::CorruptTable)?.entry(index);
        if entry & TYPE_MASK != 3 {
            return Err(Error::NotMapped);
        }
        // The wire address field extends to bit 47, but M1 implements only
        // 40 output bits. Never turn a corrupt inherited address into a valid
        // lower physical address by silently masking those extra bits away.
        let wire_address_mask = ((1u64 << 48) - 1) & !(PAGE_SIZE - 1);
        if entry & wire_address_mask & !PHYSICAL_MASK != 0 {
            return Err(Error::CorruptTable);
        }
        Ok((entry & PHYSICAL_MASK) | (offset & (PAGE_SIZE - 1)))
    }

    fn leaf(&self, store: &impl TableStore, offset: u64) -> Result<(u64, usize), Error> {
        let mut table = self.physical;
        for index in [
            ((offset >> 36) & 7) as usize,
            ((offset >> 25) & 2047) as usize,
        ] {
            let entry = store.table(table).ok_or(Error::CorruptTable)?.entry(index);
            if entry == 0 {
                return Err(Error::NotPrepared);
            }
            table = child_table(store, entry)?;
        }
        Ok((table, ((offset >> PAGE_SHIFT) & 2047) as usize))
    }
}

fn child_table(store: &impl TableStore, entry: u64) -> Result<u64, Error> {
    if entry & TYPE_MASK != 3 || entry & !(PHYSICAL_MASK | 3) != 0 {
        return Err(Error::CorruptTable);
    }
    let address = entry & PHYSICAL_MASK;
    store.table(address).ok_or(Error::CorruptTable)?;
    Ok(address)
}

const _: () = {
    assert!(core::mem::size_of::<Table>() == PAGE_SIZE as usize);
    assert!(core::mem::align_of::<Table>() == core::mem::align_of::<AtomicU64>());
};

#[cfg(test)]
mod tests;
