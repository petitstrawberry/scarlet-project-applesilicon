//! Syscall-free tests of the actual imported.rs mapping/lifetime algorithm.
//! Run: rustc --edition=2024 --test tests/imported_host.rs -o /tmp/dcp-import-tests
//! These DART stubs test ownership/rollback, not hardware presentation.
extern crate alloc;
extern crate self as scarlet;
extern crate self as scarlet_driver_apple_dart;

use std::{
    collections::BTreeMap,
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

pub mod sync {
    pub struct IrqSpinLock<T>(std::sync::Mutex<T>);
    impl<T> IrqSpinLock<T> {
        pub fn new(value: T) -> Self {
            Self(std::sync::Mutex::new(value))
        }
        pub fn lock(&self) -> std::sync::MutexGuard<'_, T> {
            self.0.lock().unwrap()
        }
    }
}
pub mod device {
    pub mod graphics {
        use super::super::*;
        #[derive(Clone, Copy, PartialEq, Eq)]
        pub struct Segment(u64, usize);
        impl Segment {
            pub fn physical_addr(&self) -> u64 {
                self.0
            }
            pub fn length(&self) -> usize {
                self.1
            }
        }
        pub struct Owner(pub Arc<AtomicUsize>);
        impl Drop for Owner {
            fn drop(&mut self) {
                self.0.fetch_add(1, Ordering::SeqCst);
            }
        }
        #[derive(Clone)]
        pub struct GpuLinearDisplayBacking {
            pub segments: Arc<[Segment]>,
            pub owner: Arc<Owner>,
        }
        impl PartialEq for GpuLinearDisplayBacking {
            fn eq(&self, other: &Self) -> bool {
                self.segments == other.segments
            }
        }
        impl GpuLinearDisplayBacking {
            pub fn stride(&self) -> u32 {
                320
            }
            pub fn allocation_size(&self) -> u64 {
                32768
            }
            pub fn physical_segments(&self) -> &[Segment] {
                &self.segments
            }
            pub fn new(a: u64, b: u64, drops: Arc<AtomicUsize>) -> Self {
                Self {
                    segments: Arc::from([Segment(a, 16384), Segment(b, 16384)]),
                    owner: Arc::new(Owner(drops)),
                }
            }
        }
    }
}
#[derive(Default)]
pub struct DartPageTable {
    entries: BTreeMap<usize, (usize, u64)>,
    maps: usize,
    fail_map: Option<usize>,
    fail_unmap: Option<usize>,
}
impl DartPageTable {
    pub fn translate_iova(&self, iova: usize) -> Option<usize> {
        self.entries.get(&iova).map(|e| e.0)
    }
    pub fn map_contiguous(
        &mut self,
        iova: usize,
        pa: usize,
        len: usize,
        flags: u64,
    ) -> Result<(), &'static str> {
        for offset in (0..len).step_by(16384) {
            self.maps += 1;
            if self.fail_map == Some(iova + offset) {
                return Err("injected map failure");
            }
            self.entries.insert(iova + offset, (pa + offset, flags));
        }
        Ok(())
    }
    pub fn unmap_page(&mut self, iova: usize) -> Result<(), &'static str> {
        if self.fail_unmap == Some(iova) {
            return Err("injected unmap failure");
        }
        self.entries.remove(&iova);
        Ok(())
    }
}
#[derive(Default)]
pub struct DartInstance {
    syncs: AtomicUsize,
    fail_sync: AtomicUsize,
}
impl DartInstance {
    pub fn page_shift(&self) -> u32 {
        14
    }
    pub fn sync_page_tables(&self) -> Result<(), &'static str> {
        let call = self.syncs.fetch_add(1, Ordering::SeqCst) + 1;
        if self.fail_sync.load(Ordering::SeqCst) == call {
            Err("injected sync failure")
        } else {
            Ok(())
        }
    }
}
#[path = "../src/import_layout.rs"]
mod import_layout;
#[path = "../src/imported.rs"]
mod imported;
use device::graphics::GpuLinearDisplayBacking as Backing;
use sync::IrqSpinLock;

struct Fixture {
    imports: imported::ImportedScanouts,
    a: Arc<IrqSpinLock<DartPageTable>>,
    b: Arc<IrqSpinLock<DartPageTable>>,
    da: Arc<DartInstance>,
}
fn fixture() -> Fixture {
    let a = Arc::new(IrqSpinLock::new(DartPageTable::default()));
    let b = Arc::new(IrqSpinLock::new(DartPageTable::default()));
    let da = Arc::new(DartInstance::default());
    let db = Arc::new(DartInstance::default());
    let imports =
        imported::ImportedScanouts::new(a.clone(), b.clone(), da.clone(), db, 0xf00000000).unwrap();
    Fixture { imports, a, b, da }
}
fn backing(pa: u64) -> Backing {
    Backing::new(pa, pa + 0x8000, Arc::new(AtomicUsize::new(0)))
}

#[test]
fn segmented_order_and_read_only_cached_flip_without_remap() {
    let mut f = fixture();
    let mut retired = [None, None];
    let a = backing(0x800000000);
    let b = backing(0x800010000);
    let (i, va) = f.imports.prepare(a.clone(), 73, 67, &mut retired).unwrap();
    assert_eq!(va, 0xf60000000);
    for t in [&f.a, &f.b] {
        let t = t.lock();
        assert_eq!(t.entries[&0x60000000], (0x800000000, 0x81));
        assert_eq!(t.entries[&0x60004000], (0x800008000, 0x81));
    }
    f.imports.completed(i);
    let (i, _) = f.imports.prepare(b, 73, 67, &mut retired).unwrap();
    f.imports.completed(i);
    let maps = f.a.lock().maps;
    let syncs = f.da.syncs.load(Ordering::SeqCst);
    assert_eq!(f.imports.prepare(a, 73, 67, &mut retired).unwrap().0, 0);
    assert_eq!(f.a.lock().maps, maps);
    assert_eq!(f.da.syncs.load(Ordering::SeqCst), syncs);
}
#[test]
fn reject_active_alias_before_pte_mutation() {
    let mut f = fixture();
    let mut retired = [None, None];
    let (i, _) = f
        .imports
        .prepare(backing(0x800000000), 73, 67, &mut retired)
        .unwrap();
    f.imports.completed(i);
    let maps = f.a.lock().maps;
    assert!(
        f.imports
            .prepare(backing(0x800008000), 73, 67, &mut retired)
            .is_err()
    );
    assert_eq!(f.a.lock().maps, maps);
    assert!(!f.imports.faulted);
    assert!(f.imports.has_front());
}
#[test]
fn partial_mapping_failure_rolls_back_both_domains_without_losing_front() {
    let mut f = fixture();
    let mut retired = [None, None];
    let (i, _) = f
        .imports
        .prepare(backing(0x800000000), 73, 67, &mut retired)
        .unwrap();
    f.imports.completed(i);
    f.b.lock().fail_map = Some(0x64004000);
    assert!(
        f.imports
            .prepare(backing(0x800010000), 73, 67, &mut retired)
            .is_err()
    );
    for t in [&f.a, &f.b] {
        let t = t.lock();
        assert!(t.entries.keys().all(|va| *va < 0x64000000));
        assert_eq!(t.entries.len(), 2);
    }
    assert!(!f.imports.faulted);
    assert!(f.imports.has_front());
    assert!(retired[1].is_some());
}
#[test]
fn failed_rollback_quarantines_physical_owner_and_stops_admission() {
    let mut f = fixture();
    let mut retired = [None, None];
    let drops = Arc::new(AtomicUsize::new(0));
    f.b.lock().fail_map = Some(0x60004000);
    f.a.lock().fail_unmap = Some(0x60000000);
    let source = Backing::new(0x800000000, 0x800008000, drops.clone());
    assert!(f.imports.prepare(source, 73, 67, &mut retired).is_err());
    assert!(f.imports.faulted);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    let maps = f.a.lock().maps;
    assert!(
        f.imports
            .prepare(backing(0x800010000), 73, 67, &mut retired)
            .is_err()
    );
    assert_eq!(f.a.lock().maps, maps);
    drop(f.imports);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    assert!(Arc::strong_count(&f.a) > 1);
}
#[test]
fn eviction_keeps_owner_until_both_tlbis_and_caller_drops_retired() {
    let mut f = fixture();
    let mut retired = [None, None];
    let drops = Arc::new(AtomicUsize::new(0));
    f.imports
        .prepare(
            Backing::new(0x800000000, 0x800008000, drops.clone()),
            73,
            67,
            &mut retired,
        )
        .unwrap();
    f.imports.native_replaced();
    let syncs = f.da.syncs.load(Ordering::SeqCst);
    f.imports
        .prepare(backing(0x800010000), 73, 67, &mut retired)
        .unwrap();
    assert!(f.da.syncs.load(Ordering::SeqCst) >= syncs + 2);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(retired);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}

#[test]
fn cached_alias_rejected_after_return_from_native_scanout() {
    let mut f = fixture();
    let mut retired = [None, None];
    let (i, _) = f
        .imports
        .prepare(backing(0x800000000), 73, 67, &mut retired)
        .unwrap();
    f.imports.completed(i);
    let b = backing(0x800010000);
    let (i, _) = f.imports.prepare(b.clone(), 73, 67, &mut retired).unwrap();
    f.imports.completed(i);
    f.imports.native_replaced();
    // With neither import active, an alias can replace slot 0 safely. It must
    // not subsequently make cached slot 1 eligible while slot 0 is scanning.
    let (i, _) = f
        .imports
        .prepare(backing(0x800018000), 73, 67, &mut retired)
        .unwrap();
    f.imports.completed(i);
    let maps = f.a.lock().maps;
    assert!(f.imports.prepare(b, 73, 67, &mut retired).is_err());
    assert_eq!(f.a.lock().maps, maps);
}

#[test]
fn publication_sync_error_rolls_back_before_owner_release() {
    let mut f = fixture();
    let mut retired = [None, None];
    f.da.fail_sync.store(1, Ordering::SeqCst);
    let drops = Arc::new(AtomicUsize::new(0));
    assert!(
        f.imports
            .prepare(
                Backing::new(0x800000000, 0x800008000, drops.clone()),
                73,
                67,
                &mut retired
            )
            .is_err()
    );
    assert!(f.a.lock().entries.is_empty());
    assert!(f.b.lock().entries.is_empty());
    assert!(!f.imports.faulted);
    assert_eq!(drops.load(Ordering::SeqCst), 0);
    drop(retired);
    assert_eq!(drops.load(Ordering::SeqCst), 1);
}
