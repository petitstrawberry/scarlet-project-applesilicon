//! Resident host table pages and borrowed firmware table reservations.
//!
//! PMM owns new pages. Boot firmware owns inherited pages. A table-store owner
//! must outlive all contexts and remain retained through GPU fault recovery;
//! only a quiesced GPU may release it. Cache publication does not invalidate
//! UAT TLBs or establish completion of in-flight GPU accesses.

use agx_uat::{Error, PAGE_SIZE, Table, TableStore};
use alloc::vec::Vec;
use scarlet::{arch, mem::page::ContiguousPages, vm};

const CPU_PAGES_PER_TABLE: usize = PAGE_SIZE as usize / scarlet::environment::PAGE_SIZE;
const M1_PHYSICAL_LIMIT: u64 = 1 << 40;
const MAX_TABLES_PER_BLOCK: usize = 127;

struct OwnedBlock {
    pages: ContiguousPages,
    used: usize,
    dirty: u128,
}

impl OwnedBlock {
    fn base(&self) -> u64 {
        self.pages.as_paddr()
    }
    fn capacity(&self) -> usize {
        self.pages.len() / CPU_PAGES_PER_TABLE
    }
}

struct BorrowedTables {
    physical: u64,
    virtual_address: usize,
    length: usize,
}

impl Drop for BorrowedTables {
    fn drop(&mut self) {
        vm::iounmap(self.virtual_address);
    }
}

/// Table storage for one GPU. Roots share it rather than copying page tables
/// or creating an image-sized physically contiguous address space.
pub struct PmmTables {
    owned: Vec<OwnedBlock>,
    borrowed: Vec<BorrowedTables>,
    current: Option<u64>,
    next_capacity: usize,
}

impl PmmTables {
    pub const fn new() -> Self {
        Self {
            owned: Vec::new(),
            borrowed: Vec::new(),
            current: None,
            next_capacity: 3,
        }
    }

    /// Borrow a boot-reserved page-table window without zeroing or freeing it.
    ///
    /// # Safety
    /// The entire range must be reserved from PMM and exclusively available to
    /// the GPU handoff protocol. Its CPU aliases must use Normal memory. The
    /// caller must keep this store alive until the GPU is fully quiesced.
    pub unsafe fn borrow_reserved(&mut self, physical: u64, length: usize) -> Result<(), Error> {
        if !physical.is_multiple_of(PAGE_SIZE)
            || !(length as u64).is_multiple_of(PAGE_SIZE)
            || length == 0
        {
            return Err(Error::Alignment);
        }
        let end = physical.checked_add(length as u64).ok_or(Error::Overflow)?;
        if end > M1_PHYSICAL_LIMIT {
            return Err(Error::Address);
        }
        for region in &self.borrowed {
            if physical < region.physical + region.length as u64 && region.physical < end {
                return Err(Error::Address);
            }
        }
        self.borrowed
            .try_reserve(1)
            .map_err(|_| Error::OutOfTables)?;
        let virtual_address = vm::memremap_normal(physical, length).map_err(|_| Error::Address)?;
        self.borrowed.push(BorrowedTables {
            physical,
            virtual_address,
            length,
        });
        Ok(())
    }

    fn block_index(&self, address: u64) -> Option<usize> {
        let index = self
            .owned
            .partition_point(|block| block.base() <= address)
            .checked_sub(1)?;
        let block = &self.owned[index];
        (address - block.base() < block.used as u64 * PAGE_SIZE).then_some(index)
    }

    /// Publish modified host-owned pages to memory before a handoff or UAT
    /// invalidation. Borrowed firmware pages are cleaned at mutation time.
    pub fn clean_dirty_pages(&mut self) {
        for block in &mut self.owned {
            while block.dirty != 0 {
                let index = block.dirty.trailing_zeros() as usize;
                arch::clean_dcache_to_poc_range(
                    block.pages.as_vaddr() + index * PAGE_SIZE as usize,
                    PAGE_SIZE as usize,
                );
                block.dirty &= !(1u128 << index);
            }
        }
        arch::io_wmb();
    }

    fn allocate_block(&mut self) -> Result<u64, Error> {
        self.owned.try_reserve(1).map_err(|_| Error::OutOfTables)?;
        let mut capacity = self.next_capacity;
        let pages = loop {
            if let Some(pages) =
                ContiguousPages::new_aligned(capacity * CPU_PAGES_PER_TABLE, PAGE_SIZE as usize)
            {
                break pages;
            }
            if capacity == 1 {
                return Err(Error::OutOfTables);
            }
            capacity = ((capacity - 1) / 2).max(1);
        };
        let base = pages.as_paddr();
        let end = base
            .checked_add((pages.len() * scarlet::environment::PAGE_SIZE) as u64)
            .ok_or(Error::Overflow)?;
        if end > M1_PHYSICAL_LIMIT {
            return Err(Error::Address);
        }
        let index = self.owned.partition_point(|block| block.base() < base);
        self.owned.insert(
            index,
            OwnedBlock {
                pages,
                used: 0,
                dirty: 0,
            },
        );
        self.next_capacity = (capacity * 2 + 1).min(MAX_TABLES_PER_BLOCK);
        self.current = Some(base);
        Ok(base)
    }
}

impl Default for PmmTables {
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: new table pages are zeroed, physically aligned PMM-owned allocations.
// Existing pages are borrowed only under borrow_reserved's handoff contract.
// Entries and addresses remain resident/stable throughout the store's lifetime.
unsafe impl TableStore for PmmTables {
    fn allocate_zeroed(&mut self) -> Result<u64, Error> {
        let base = match self.current {
            Some(base) => {
                let index = self
                    .owned
                    .binary_search_by_key(&base, OwnedBlock::base)
                    .map_err(|_| Error::CorruptTable)?;
                if self.owned[index].used < self.owned[index].capacity() {
                    base
                } else {
                    self.allocate_block()?
                }
            }
            None => self.allocate_block()?,
        };
        let index = self
            .owned
            .binary_search_by_key(&base, OwnedBlock::base)
            .map_err(|_| Error::CorruptTable)?;
        let block = &mut self.owned[index];
        let address = base + block.used as u64 * PAGE_SIZE;
        block.used += 1;
        Ok(address)
    }

    fn table(&self, address: u64) -> Option<&Table> {
        if !address.is_multiple_of(PAGE_SIZE) {
            return None;
        }
        if let Some(index) = self.block_index(address) {
            let block = &self.owned[index];
            let offset = usize::try_from(address - block.base()).ok()?;
            // SAFETY: this is one initialized table-sized slice of a retained
            // allocation. Table only requires AtomicU64 alignment in CPU VA.
            return Some(unsafe { &*((block.pages.as_vaddr() + offset) as *const Table) });
        }
        for region in &self.borrowed {
            if address >= region.physical && address < region.physical + region.length as u64 {
                let offset = usize::try_from(address - region.physical).ok()?;
                // SAFETY: borrow_reserved retains the mapped boot reservation;
                // the handoff contract excludes concurrent firmware mutation.
                return Some(unsafe { &*((region.virtual_address + offset) as *const Table) });
            }
        }
        None
    }

    fn mark_dirty(&mut self, address: u64) {
        if let Some(index) = self.block_index(address) {
            let block = &mut self.owned[index];
            block.dirty |= 1u128 << ((address - block.base()) / PAGE_SIZE);
        } else if let Some(table) = self.table(address) {
            arch::clean_dcache_to_poc_range(table as *const Table as usize, PAGE_SIZE as usize);
        }
    }
}
