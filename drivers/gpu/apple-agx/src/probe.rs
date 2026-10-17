//! Boot-owned execution records. Failure never releases a mapped GPU page.
use crate::{
    heap::FirmwareHeap,
    job_compute::{ProbeMemory, Region},
    uat::Uat,
};
use agx_submit_wire::{Firmware, compute, microsequence, queue};
use agx_uat::Protection;

pub(crate) const VM_SLOT: u32 = 1;
pub(crate) const USC_BASE: u64 = 0x0011_0000_0000;

#[derive(Clone, Copy)]
struct Record {
    gpu: u64,
    cpu: usize,
    length: usize,
}

pub(crate) struct ProbeStorage {
    private: FirmwareHeap,
    shared: FirmwareHeap,
    user: FirmwareHeap,
    records: [Option<Record>; 15],
    attempted: bool,
    pub completed: bool,
}
impl ProbeStorage {
    pub fn new() -> Result<Self, &'static str> {
        Ok(Self {
            private: FirmwareHeap::new(
                0xffff_ffa6_0000_0000,
                0xffff_ffa7_0000_0000,
                Protection::FirmwarePrivateReadWrite,
            )?,
            shared: FirmwareHeap::new(
                0xffff_ffac_0000_0000,
                0xffff_ffad_0000_0000,
                Protection::FirmwareSharedReadWrite,
            )?,
            user: FirmwareHeap::new_work(
                0x0015_0000_0000,
                0x0016_0000_0000,
                Protection::GpuReadWrite,
            )?,
            records: [None; 15],
            attempted: false,
            completed: false,
        })
    }

    /// # Safety
    /// Store this owner in the persistent Bootstrap before calling. Slot 1 is
    /// prepared but unpublished; every success/error path retains its mappings.
    pub unsafe fn allocate(
        &mut self,
        uat: &mut Uat,
        firmware: Firmware,
    ) -> Result<(), &'static str> {
        if self.attempted {
            return Err("apple-agx: compute records already allocated");
        }
        self.attempted = true;
        // Heap selector: private FW=0, coherent shared FW=1, execution VM=2.
        let specifications = [
            (0, queue::info_size(firmware), 64),
            (0, queue::GPU_SCRATCH_SIZE, 64),
            (0, queue::CONTEXT_SIZE, 64),
            (1, queue::NOTIFIER_LIST_SIZE, 64),
            (1, queue::STATE_SIZE, 64),
            (1, 4 * 8, 64),
            (1, queue::notifier_size(firmware), 64),
            (1, 8, 64),
            (1, 4, 64),
            (1, 4, 64),
            (1, 16, 64),
            (0, compute::job_size(firmware), 64),
            (0, microsequence::compute_size(firmware), 64),
            (2, crate::job_compute::CONTROL_RESIDENT_SIZE, 0x4000),
            (2, compute::PREEMPT_SIZE, 0x4000),
        ];
        for (index, (selector, length, alignment)) in specifications.into_iter().enumerate() {
            let heap = match selector {
                0 => &mut self.private,
                1 => &mut self.shared,
                _ => &mut self.user,
            };
            let allocation = unsafe { heap.allocate(uat, length, alignment) }?;
            self.records[index] = Some(Record {
                gpu: allocation.gpu_address(),
                cpu: heap.cpu_address(&allocation)?,
                length,
            });
        }
        Ok(())
    }

    /// # Safety
    /// Called once before queue publication. The returned regions are final
    /// resident allocations and exclude every other CPU/FW/GPU reference.
    pub unsafe fn memory(&mut self) -> Result<ProbeMemory<'_>, &'static str> {
        if self.completed || self.records.iter().any(Option::is_none) {
            return Err("apple-agx: invalid compute record state");
        }
        let regions: [Region<'_>; 15] = core::array::from_fn(|index| {
            let record = self.records[index].expect("all resident records validated");
            Region {
                gpu: record.gpu,
                bytes: unsafe {
                    core::slice::from_raw_parts_mut(record.cpu as *mut u8, record.length)
                },
            }
        });
        let [
            queue_info,
            queue_scratch,
            context,
            notifier_list,
            state,
            ring,
            notifier,
            threshold,
            stamp,
            fw_stamp,
            timestamps,
            job,
            microsequence,
            control,
            preemption,
        ] = regions;
        Ok(ProbeMemory {
            queue_info,
            queue_scratch,
            context,
            notifier_list,
            state,
            ring,
            notifier,
            threshold,
            stamp,
            fw_stamp,
            timestamps,
            job,
            microsequence,
            control,
            preemption,
        })
    }
}
