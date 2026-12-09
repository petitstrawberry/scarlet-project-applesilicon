extern crate std;

use self::std::{boxed::Box, vec::Vec};
use super::*;

struct Arena {
    tables: Vec<Box<Table>>,
    dirty: Vec<bool>,
    limit: usize,
}

impl Arena {
    fn new(limit: usize) -> Self {
        Self {
            tables: Vec::with_capacity(limit),
            dirty: Vec::with_capacity(limit),
            limit,
        }
    }

    fn index(address: u64) -> Option<usize> {
        if address < PAGE_SIZE || address % PAGE_SIZE != 0 {
            return None;
        }
        usize::try_from(address / PAGE_SIZE - 1).ok()
    }
}

// SAFETY: Box<Table> supplies stable aligned table memory. Synthetic physical
// addresses are unique for this test store; no firmware or other thread uses it.
unsafe impl TableStore for Arena {
    fn allocate_zeroed(&mut self) -> Result<u64, Error> {
        if self.tables.len() == self.limit {
            return Err(Error::OutOfTables);
        }
        self.tables.push(Box::new(Table::zeroed()));
        self.dirty.push(false);
        Ok(self.tables.len() as u64 * PAGE_SIZE)
    }

    fn table(&self, address: u64) -> Option<&Table> {
        self.tables.get(Self::index(address)?).map(Box::as_ref)
    }

    fn mark_dirty(&mut self, address: u64) {
        self.dirty[Self::index(address).unwrap()] = true;
    }
}

#[test]
fn reprotect_preserves_discontiguous_backing_and_never_allocates_tables() {
    for half in [Half::User, Half::Kernel] {
        let mut arena = Arena::new(3);
        let mut root = Root::new(&mut arena, half).unwrap();
        let start = if half == Half::User {
            0x100000000
        } else {
            0xffff_ffa0_0000_0000
        };
        root.prepare(&mut arena, start, 2 * PAGE_SIZE).unwrap();
        root.map(
            &mut arena,
            start,
            &[
                PhysicalSpan {
                    address: 0x8_0000_0000,
                    length: PAGE_SIZE,
                },
                PhysicalSpan {
                    address: 0x9_0000_0000,
                    length: PAGE_SIZE,
                },
            ],
            Protection::FirmwarePrivateReadWrite,
        )
        .unwrap();
        let count = arena.tables.len();
        root.reprotect(
            &mut arena,
            start,
            2 * PAGE_SIZE,
            Protection::FirmwarePrivateReadWrite,
            Protection::FirmwareSharedReadWrite,
        )
        .unwrap();
        assert_eq!(arena.tables.len(), count);
        assert_eq!(root.translate(&arena, start + 7), Ok(0x8_0000_0007));
        assert_eq!(
            root.translate(&arena, start + PAGE_SIZE + 13),
            Ok(0x9_0000_000d)
        );
        let (table, index) = root.leaf(&arena, half.offset(start).unwrap()).unwrap();
        let non_global = if half == Half::User { 1 << 11 } else { 0 };
        assert_eq!(
            arena.table(table).unwrap().entry(index),
            Protection::FirmwareSharedReadWrite
                .pte(0x8_0000_0000)
                .unwrap()
                | non_global
        );
    }
}

#[test]
fn reprotect_rejects_mismatched_tail_without_changing_prefix() {
    let mut arena = Arena::new(3);
    let mut root = Root::new(&mut arena, Half::Kernel).unwrap();
    let start = 0xffff_ffa0_0000_0000;
    root.prepare(&mut arena, start, 2 * PAGE_SIZE).unwrap();
    for (offset, protection) in [
        (0, Protection::FirmwarePrivateReadWrite),
        (PAGE_SIZE, Protection::FirmwareSharedReadWrite),
    ] {
        root.map(
            &mut arena,
            start + offset,
            &[PhysicalSpan {
                address: 0x8_0000_0000 + offset,
                length: PAGE_SIZE,
            }],
            protection,
        )
        .unwrap();
    }
    let (table, index) = root
        .leaf(&arena, Half::Kernel.offset(start).unwrap())
        .unwrap();
    let original = arena.table(table).unwrap().entry(index);
    assert_eq!(
        root.reprotect(
            &mut arena,
            start,
            2 * PAGE_SIZE,
            Protection::FirmwarePrivateReadWrite,
            Protection::FirmwareSharedReadWrite
        ),
        Err(Error::ProtectionMismatch)
    );
    assert_eq!(arena.table(table).unwrap().entry(index), original);
    assert_eq!(root.translate(&arena, start), Ok(0x8_0000_0000));
}

#[test]
fn m1_permissions_match_asahi_protection_records() {
    // Independently transcribed AP/high-bit/AttrIndex combinations from
    // Asahi pgtable.rs prot::{PROT_GPU_SHARED_*, PROT_*FW*}.
    assert_eq!(
        Protection::GpuReadOnly.pte(0x8_0000_0000).unwrap(),
        0x0080_0008_0000_048b
    );
    assert_eq!(
        Protection::GpuReadWrite.pte(0x8_0000_0000).unwrap(),
        0x00c0_0008_0000_048b
    );
    assert_eq!(
        Protection::FirmwareGpuSharedReadWrite.pte(0).unwrap(),
        0x00e0_0000_0000_040b
    );
    // Asahi PROT_GPU_RO_FW_PRIV_RW.as_uncached(): only AttrIndex changes.
    let private = Protection::FirmwareWriteGpuReadPrivate.pte(0).unwrap();
    let shared = Protection::FirmwareWriteGpuReadShared.pte(0).unwrap();
    assert_eq!(shared, 0x00e0_0000_0000_044b);
    assert_eq!(shared ^ private, 2 << 2);
    assert_eq!((shared >> 6) & 3, 1); // Do not grant GPU write access.
    assert_eq!(
        Protection::FirmwarePrivateReadWrite.pte(0).unwrap(),
        0x00c0_0000_0000_0443
    );
    assert_eq!(
        Protection::FirmwareMmioReadWrite.pte(0).unwrap(),
        0x00c0_0000_0000_0447
    );
    assert_eq!(Protection::GpuReadOnly.pte(4096), Err(Error::Alignment));
    assert_eq!(Protection::GpuReadOnly.pte(1 << 48), Err(Error::Address));
    assert_eq!(Protection::GpuReadOnly.pte(1 << 40), Err(Error::Address));
    assert_eq!(
        Protection::FirmwareMmioReadOnly.pte(0).unwrap(),
        0x0080_0000_0000_0447
    );
}

#[test]
fn inherited_leaf_outside_m1_output_width_is_not_silently_truncated() {
    let mut arena = Arena::new(3);
    let mut root = Root::new(&mut arena, Half::Kernel).unwrap();
    let address = 0xffff_ffa0_0000_0000;
    root.prepare(&mut arena, address, PAGE_SIZE).unwrap();
    root.map(
        &mut arena,
        address,
        &[PhysicalSpan {
            address: 0x8_0000_0000,
            length: PAGE_SIZE,
        }],
        Protection::FirmwareSharedReadWrite,
    )
    .unwrap();
    let (table, index) = root
        .leaf(&arena, Half::Kernel.offset(address).unwrap())
        .unwrap();
    arena.table(table).unwrap().entries[index].fetch_or(1 << 40, Ordering::Relaxed);
    assert_eq!(root.translate(&arena, address), Err(Error::CorruptTable));
}

#[test]
fn adopting_firmware_root_preserves_all_inherited_mappings() {
    let mut arena = Arena::new(8);
    let mut original = Root::new(&mut arena, Half::Kernel).unwrap();
    let start = 0xffff_ffa0_0000_0000;
    original.prepare(&mut arena, start, PAGE_SIZE).unwrap();
    original
        .map(
            &mut arena,
            start,
            &[PhysicalSpan {
                address: 0x8_0000_0000,
                length: PAGE_SIZE,
            }],
            Protection::FirmwarePrivateReadWrite,
        )
        .unwrap();
    let before: Vec<Vec<u64>> = arena
        .tables
        .iter()
        .map(|t| (0..TABLE_ENTRIES).map(|i| t.entry(i)).collect())
        .collect();
    // SAFETY: the test store retains every child and has no concurrent writer.
    let mut adopted = unsafe { Root::adopt_kernel(&arena, original.physical_address()) }.unwrap();
    assert_eq!(adopted.translate(&arena, start + 19), Ok(0x8_0000_0013));
    assert_eq!(
        adopted.map(
            &mut arena,
            start,
            &[PhysicalSpan {
                address: 0x9_0000_0000,
                length: PAGE_SIZE
            }],
            Protection::FirmwarePrivateReadWrite
        ),
        Err(Error::AlreadyMapped)
    );
    let after: Vec<Vec<u64>> = arena
        .tables
        .iter()
        .map(|t| (0..TABLE_ENTRIES).map(|i| t.entry(i)).collect())
        .collect();
    assert_eq!(before, after);
}

#[test]
fn scattered_backing_crosses_an_l3_boundary_without_more_allocations() {
    let mut arena = Arena::new(5);
    let mut root = Root::new(&mut arena, Half::User).unwrap();
    let start = (1 << 25) - PAGE_SIZE;
    root.prepare(&mut arena, start, 3 * PAGE_SIZE).unwrap();
    let allocated = arena.tables.len();
    let spans = [
        PhysicalSpan {
            address: 0x8_0000_0000,
            length: PAGE_SIZE,
        },
        PhysicalSpan {
            address: 0x9_0000_0000,
            length: 2 * PAGE_SIZE,
        },
    ];
    assert_eq!(
        root.map(&mut arena, start, &spans, Protection::GpuReadWrite),
        Ok(3 * PAGE_SIZE)
    );
    assert_eq!(arena.tables.len(), allocated);
    assert_eq!(root.translate(&arena, start + 17), Ok(0x8_0000_0011));
    assert_eq!(root.translate(&arena, start + PAGE_SIZE), Ok(0x9_0000_0000));
    assert_eq!(
        root.translate(&arena, start + 2 * PAGE_SIZE + 3),
        Ok(0x9_0000_4003)
    );
    let (table, index) = root.leaf(&arena, start).unwrap();
    assert_ne!(arena.table(table).unwrap().entry(index) & (1 << 11), 0);
    root.unmap(&mut arena, start, 3 * PAGE_SIZE).unwrap();
    assert_eq!(arena.tables.len(), allocated); // Retirement never frees tables.
    assert_eq!(root.translate(&arena, start), Err(Error::NotMapped));
}

#[test]
fn an_unprepared_or_occupied_tail_never_partially_maps_the_prefix() {
    let mut arena = Arena::new(6);
    let mut root = Root::new(&mut arena, Half::User).unwrap();
    let boundary = 1 << 25;
    let start = boundary - PAGE_SIZE;
    root.prepare(&mut arena, start, PAGE_SIZE).unwrap();
    let span = [PhysicalSpan {
        address: 0x8_0000_0000,
        length: 2 * PAGE_SIZE,
    }];
    assert_eq!(
        root.map(&mut arena, start, &span, Protection::GpuReadWrite),
        Err(Error::NotPrepared)
    );
    assert_eq!(root.translate(&arena, start), Err(Error::NotMapped));
    root.prepare(&mut arena, boundary, PAGE_SIZE).unwrap();
    root.map(
        &mut arena,
        boundary,
        &[PhysicalSpan {
            address: 0xa_0000_0000,
            length: PAGE_SIZE,
        }],
        Protection::GpuReadOnly,
    )
    .unwrap();
    assert_eq!(
        root.map(&mut arena, start, &span, Protection::GpuReadWrite),
        Err(Error::AlreadyMapped)
    );
    assert_eq!(root.translate(&arena, start), Err(Error::NotMapped));
    assert_eq!(root.translate(&arena, boundary), Ok(0xa_0000_0000));
}

#[test]
fn invalid_scatter_span_does_not_modify_existing_tables() {
    let mut arena = Arena::new(4);
    let mut root = Root::new(&mut arena, Half::User).unwrap();
    root.prepare(&mut arena, PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    let spans = [
        PhysicalSpan {
            address: 0x8_0000_0000,
            length: PAGE_SIZE,
        },
        PhysicalSpan {
            address: 0x9_0000_1000,
            length: PAGE_SIZE,
        },
    ];
    assert_eq!(
        root.map(&mut arena, PAGE_SIZE, &spans, Protection::GpuReadWrite),
        Err(Error::Alignment)
    );
    assert_eq!(root.translate(&arena, PAGE_SIZE), Err(Error::NotMapped));
    assert_eq!(
        root.map(&mut arena, PAGE_SIZE, &[], Protection::GpuReadWrite),
        Err(Error::Empty)
    );
    assert_eq!(
        root.prepare(&mut arena, HALF_SIZE - PAGE_SIZE, 2 * PAGE_SIZE),
        Err(Error::Address)
    );
}

#[test]
fn allocation_exhaustion_only_leaves_empty_tables_and_can_retry() {
    let mut arena = Arena::new(2);
    let mut root = Root::new(&mut arena, Half::User).unwrap();
    assert_eq!(
        root.prepare(&mut arena, PAGE_SIZE, PAGE_SIZE),
        Err(Error::OutOfTables)
    );
    assert_eq!(root.translate(&arena, PAGE_SIZE), Err(Error::NotPrepared));
    arena.limit = 3;
    root.prepare(&mut arena, PAGE_SIZE, PAGE_SIZE).unwrap();
    root.map(
        &mut arena,
        PAGE_SIZE,
        &[PhysicalSpan {
            address: 0x8_0000_0000,
            length: PAGE_SIZE,
        }],
        Protection::GpuReadOnly,
    )
    .unwrap();
    assert_eq!(root.translate(&arena, PAGE_SIZE), Ok(0x8_0000_0000));
}

#[test]
fn firmware_and_kernel_aliases_agree_without_accepting_arbitrary_upper_bits() {
    let mut arena = Arena::new(4);
    let mut root = Root::new(&mut arena, Half::Kernel).unwrap();
    let address = 0xffff_ffa0_0000_0000;
    root.prepare(&mut arena, address, PAGE_SIZE).unwrap();
    root.map(
        &mut arena,
        address,
        &[PhysicalSpan {
            address: 0x8_0000_0000,
            length: PAGE_SIZE,
        }],
        Protection::FirmwareSharedReadWrite,
    )
    .unwrap();
    assert_eq!(root.translate(&arena, 0x0fa0_0000_0000), Ok(0x8_0000_0000));
    assert_eq!(root.translate(&arena, 0x00a0_0000_0000), Ok(0x8_0000_0000));
    assert_eq!(
        root.translate(&arena, 0x02a0_0000_0000),
        Err(Error::Address)
    );
    assert_eq!(root.translate(&arena, 0x11_0000_0000), Err(Error::Address));
    let (table, index) = root
        .leaf(&arena, root.half.offset(address).unwrap())
        .unwrap();
    assert_eq!(arena.table(table).unwrap().entry(index) & (1 << 11), 0);
    assert_eq!(root.ttbr(63), (63 << 48) | root.physical_address() | 1);
}

#[test]
fn unmap_rejection_preserves_the_live_prefix_and_detects_corrupt_tables() {
    let mut arena = Arena::new(4);
    let mut root = Root::new(&mut arena, Half::User).unwrap();
    root.prepare(&mut arena, PAGE_SIZE, 2 * PAGE_SIZE).unwrap();
    root.map(
        &mut arena,
        PAGE_SIZE,
        &[PhysicalSpan {
            address: 0x8_0000_0000,
            length: PAGE_SIZE,
        }],
        Protection::GpuReadOnly,
    )
    .unwrap();
    assert_eq!(
        root.unmap(&mut arena, PAGE_SIZE, 2 * PAGE_SIZE),
        Err(Error::NotMapped)
    );
    assert_eq!(root.translate(&arena, PAGE_SIZE), Ok(0x8_0000_0000));
    arena.table(root.physical_address()).unwrap().entries[0].store(1, Ordering::Release);
    assert_eq!(root.translate(&arena, PAGE_SIZE), Err(Error::CorruptTable));
}

#[test]
fn validate_mapping_checks_scatter_tail_permissions_and_ng_without_side_effects() {
    for half in [Half::User, Half::Kernel] {
        let mut arena = Arena::new(4);
        let mut root = Root::new(&mut arena, half).unwrap();
        let start = (if half == Half::User {
            0
        } else {
            0xffff_ffa0_0000_0000
        }) + (1 << 25)
            - PAGE_SIZE;
        let spans = [
            PhysicalSpan {
                address: 0x8_0000_0000,
                length: PAGE_SIZE,
            },
            PhysicalSpan {
                address: 0x9_0000_0000,
                length: 2 * PAGE_SIZE,
            },
        ];
        let length = 3 * PAGE_SIZE;
        root.prepare(&mut arena, start, length).unwrap();
        root.map(&mut arena, start, &spans, Protection::GpuReadWrite)
            .unwrap();
        arena.dirty.fill(false);
        let tables = arena.tables.len();
        assert_eq!(
            root.validate_mapping(&arena, start, &spans, Protection::GpuReadWrite),
            Ok(length)
        );
        let mut wrong = spans;
        wrong[1].address += PAGE_SIZE;
        assert_eq!(
            root.validate_mapping(&arena, start, &wrong, Protection::GpuReadWrite),
            Err(Error::ProtectionMismatch)
        );
        assert_eq!(
            root.validate_mapping(&arena, start, &spans, Protection::GpuReadOnly),
            Err(Error::ProtectionMismatch)
        );
        // The prefix remains mapped when a bad tail/protection prevents the
        // caller from proceeding to unmap. Check every physical page.
        assert_eq!(root.translate(&arena, start), Ok(spans[0].address));
        assert_eq!(
            root.translate(&arena, start + PAGE_SIZE),
            Ok(spans[1].address)
        );
        assert_eq!(
            root.translate(&arena, start + 2 * PAGE_SIZE),
            Ok(spans[1].address + PAGE_SIZE)
        );
        assert_eq!(arena.tables.len(), tables);
        assert!(arena.dirty.iter().all(|dirty| !*dirty));
        let (table, index) = root
            .leaf(&arena, half.offset(start + 2 * PAGE_SIZE).unwrap())
            .unwrap();
        let entry = &arena.table(table).unwrap().entries[index];
        let original = entry.load(Ordering::Acquire);
        entry.store(original ^ (1 << 11), Ordering::Release);
        assert_eq!(
            root.validate_mapping(&arena, start, &spans, Protection::GpuReadWrite),
            Err(Error::ProtectionMismatch)
        );
        entry.store(original | (1 << 40), Ordering::Release);
        assert_eq!(
            root.validate_mapping(&arena, start, &spans, Protection::GpuReadWrite),
            Err(Error::ProtectionMismatch)
        );
        entry.store(original, Ordering::Release);
        assert_eq!(
            root.validate_mapping(&arena, start, &spans, Protection::GpuReadWrite),
            Ok(length)
        );
        assert!(arena.dirty.iter().all(|dirty| !*dirty));
        root.unmap(&mut arena, start, length).unwrap();
        assert_eq!(
            root.validate_mapping(&arena, start, &spans, Protection::GpuReadWrite),
            Err(Error::NotMapped)
        );
    }
}

#[test]
fn validate_mapping_rejects_invalid_metadata_before_any_table_access_or_mutation() {
    let mut arena = Arena::new(1);
    let root = Root::new(&mut arena, Half::User).unwrap();
    arena.dirty.fill(false);
    assert_eq!(
        root.validate_mapping(&arena, PAGE_SIZE, &[], Protection::GpuReadWrite),
        Err(Error::Empty)
    );
    for (span, error) in [
        (
            PhysicalSpan {
                address: 1 << 40,
                length: PAGE_SIZE,
            },
            Error::Address,
        ),
        (
            PhysicalSpan {
                address: PAGE_SIZE + 1,
                length: PAGE_SIZE,
            },
            Error::Alignment,
        ),
        (
            PhysicalSpan {
                address: PAGE_SIZE,
                length: 0,
            },
            Error::Empty,
        ),
        (
            PhysicalSpan {
                address: PAGE_SIZE,
                length: PAGE_SIZE + 1,
            },
            Error::Alignment,
        ),
    ] {
        assert_eq!(
            root.validate_mapping(&arena, PAGE_SIZE, &[span], Protection::GpuReadWrite),
            Err(error)
        );
    }
    assert_eq!(arena.tables.len(), 1);
    assert!(arena.dirty.iter().all(|dirty| !*dirty));
}
