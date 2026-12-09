//! Persistent platform owner: firmware memory survives failed initialization.
use crate::{
    backend::{Backend, NativeBackend},
    bootstrap::Bootstrap,
    resources::FirmwareResources,
};
use alloc::{boxed::Box, string::String, sync::Arc, vec};
use core::sync::atomic::{AtomicBool, Ordering};
use scarlet::{
    device::{
        DeviceInfo,
        gpu::register_gpu_control_device,
        manager::{DeviceManager, DriverPriority, probe_defer},
        platform::{PlatformDeviceDriver, PlatformDeviceInfo},
    },
    println,
    sched::scheduler,
    sync::{Mutex, Waker},
    task,
};
use scarlet_driver_apple_asc::{AppleAsc, AscRxReadyHandler, get_apple_asc_by_phandle};
use scarlet_driver_apple_pmgr::{PmgrDomain, pmgr_get_domain_by_phandle};

static DEVICE: Mutex<Option<Arc<Runtime>>> = Mutex::new(None);
static WORK: Waker = Waker::new_uninterruptible("agx-service");
static CLEAR_PENDING: AtomicBool = AtomicBool::new(false);
const POLL_INTERVAL_NS: u64 = 10_000_000;

fn clear_ready() {
    // Called at admission: no locks, allocations or GPU execution here.
    CLEAR_PENDING.store(true, Ordering::Release);
    WORK.wake_one();
}

struct Runtime {
    backend: Arc<Backend>,
    asc: Arc<AppleAsc>,
    _power: PmgrDomain,
    pending: AtomicBool,
}
impl AscRxReadyHandler for Runtime {
    fn rx_ready(&self) {
        // ASC already queued its messages. IRQ work never takes a sleepable
        // mutex, allocates firmware memory, or executes the application rings.
        self.pending.store(true, Ordering::Release);
        WORK.wake_one();
    }
}
fn cell(device: &PlatformDeviceInfo, name: &str) -> Result<u32, &'static str> {
    let bytes = device
        .property(name)
        .ok_or("apple-agx: required phandle missing")?
        .value();
    if bytes.len() != 4 {
        return Err("apple-agx: malformed phandle property");
    }
    let value = u32::from_be_bytes(bytes.try_into().map_err(|_| "apple-agx: phandle size")?);
    if value == 0 || value == u32::MAX {
        return Err("apple-agx: invalid phandle");
    }
    Ok(value)
}

fn probe(device: &PlatformDeviceInfo) -> Result<(), &'static str> {
    if DEVICE.lock().is_some() {
        return Ok(());
    }
    let firmware = FirmwareResources::from_device(device)?;
    let mailbox = cell(device, "mboxes")?;
    let Some(asc) = get_apple_asc_by_phandle(mailbox) else {
        return probe_defer();
    };
    let power = match pmgr_get_domain_by_phandle(cell(device, "power-domains")?) {
        Ok(power) => power,
        Err("pmgr: registry not initialized" | "pmgr: pwrstate phandle not found") => {
            return probe_defer();
        }
        Err(error) => return Err(error),
    };
    // Check every immutable firmware input before enabling/releasing the GPU.
    // These FDT nodes are bootloader-owned no-map reservations; Scarlet's PMM
    // obtains only usable EFI memory from Limine, never these reserved ranges.
    let calibration = unsafe { firmware.map_calibration(device) }?;
    power.enable()?;
    let core_mask = crate::resources::read_core_mask(device)?;
    let boot = Arc::new(Mutex::new(unsafe {
        Bootstrap::new(Arc::clone(&asc), firmware.compat, firmware.regions)
    }?));
    let backend = Backend::new(boot)?;
    let runtime = Arc::new(Runtime {
        backend: Arc::clone(&backend),
        asc: Arc::clone(&asc),
        _power: power,
        pending: AtomicBool::new(false),
    });
    {
        let mut global = DEVICE.lock();
        if global.is_some() {
            return Err("apple-agx: concurrent duplicate platform probe");
        }
        // Retain BEFORE start can publish any host-owned DMA/table pointer.
        // Neither error returns nor device close can drop the failed session.
        *global = Some(Arc::clone(&runtime));
    }
    let (_, name) = register_gpu_control_device(Arc::new(NativeBackend(Arc::clone(&backend))))?;
    println!(
        "[apple-agx] {} {} firmware={:?} ttbs={:#x} tables={:#x} handoff={:#x}",
        device.name(),
        name,
        firmware.compat,
        firmware.regions.ttbs().address,
        firmware.regions.pagetables().address,
        firmware.regions.handoff().address
    );
    let result = {
        let mut boot = backend.boot.lock();
        unsafe { boot.start(calibration.blobs()) }
            .and_then(|()| unsafe { boot.probe_execution() })
            .and_then(|()| unsafe { boot.probe_clear(core_mask) })
    };
    match result {
        Ok(()) => {
            backend.initialized();
            backend.set_clear_waker(clear_ready)?;
            asc.set_rx_ready_handler(Some(runtime.clone()));
            let worker = task::new_kernel_task(String::from("agx-service"), 1, worker);
            worker.init();
            scheduler::add_task(worker, scarlet::arch::get_cpu().get_cpuid());
            // The connected worker owns accepted submissions through both
            // event-notified stamps and verified image unmap/TLB retirement.
            unsafe { backend.enable_clear_executor() }?;
            // Draw uses the same independently driven, owned two-queue path;
            // native admission additionally pins/validates non-mappable code.
            unsafe { backend.enable_draw_executor() }?;
            println!(
                "[apple-agx] native memory/transfers and owned GPU graphics queue ready on {}",
                name
            );
        }
        Err(error) => println!(
            "[apple-agx] initialization failed: {}; retaining DMA owner, {} unavailable",
            error, name
        ),
    }
    Ok(())
}
fn remove(_device: &PlatformDeviceInfo) -> Result<(), &'static str> {
    Err("apple-agx: live GPU removal requires hardware quiescence")
}
fn worker() {
    let Some(runtime) = DEVICE.lock().as_ref().cloned() else {
        return;
    };
    loop {
        runtime.pending.store(false, Ordering::Release);
        CLEAR_PENDING.store(false, Ordering::Release);
        let result = runtime.backend.boot.lock().service_bounded();
        match result {
            Ok(pending) => {
                if pending {
                    runtime.pending.store(true, Ordering::Release);
                }
            }
            Err(error) => {
                runtime.backend.lost();
                runtime.asc.set_rx_ready_handler(None);
                println!(
                    "[apple-agx] firmware service failed: {}; device lost, DMA owner retained",
                    error
                );
                return;
            }
        }
        if let Some(pending) = runtime.backend.take_pending_clear() {
            if pending.command().is_none() {
                // Ordered empty checkpoints carry no GPU accesses.
                if unsafe { runtime.backend.complete_clear(pending) }.is_err() {
                    runtime.asc.set_rx_ready_handler(None);
                    return;
                }
            } else {
                // Drop every firmware/UAT lock before generic completion can
                // release physical owners or invoke resource destructors.
                let result = runtime.backend.boot.lock().execute_native(&pending);
                match result {
                    Ok(()) => {
                        if unsafe { runtime.backend.complete_clear(pending) }.is_err() {
                            runtime.asc.set_rx_ready_handler(None);
                            return;
                        }
                    }
                    Err(crate::bootstrap::ClearRunError::Unstarted(reason)) => {
                        println!("[apple-agx] clear preparation rejected: {}", reason);
                        if unsafe {
                            runtime.backend.reject_unstarted_clear(
                                pending,
                                scarlet::device::gpu::GpuCompletionFailure::Execution,
                            )
                        }
                        .is_err()
                        {
                            runtime.asc.set_rx_ready_handler(None);
                            return;
                        }
                    }
                    Err(crate::bootstrap::ClearRunError::Fault(reason)) => {
                        println!("[apple-agx] clear failed: {}; DMA owner retained", reason);
                        runtime.backend.fail_clear(
                            pending,
                            scarlet::device::gpu::GpuCompletionFailure::Execution,
                        );
                        runtime.asc.set_rx_ready_handler(None);
                        return;
                    }
                }
            }
        }
        let Some(task) = task::mytask() else {
            scarlet::arch::instruction::idle();
        };
        if !runtime.pending.load(Ordering::Acquire) && !CLEAR_PENDING.load(Ordering::Acquire) {
            WORK.wait_with_timeout(task.get_id(), task.get_trapframe(), Some(POLL_INTERVAL_NS));
        } else {
            // A bounded drain with backlog must give other tasks a turn without
            // allocating a timer just to synthesize a yield.
            scheduler::schedule(task.get_trapframe());
        }
    }
}
fn register() {
    let driver = PlatformDeviceDriver::new("apple-agx", probe, remove, vec!["apple,agx-t8103"]);
    DeviceManager::get_manager().register_driver(Box::new(driver), DriverPriority::Late);
}
scarlet::driver_initcall!(register);
#[used]
static ANCHOR: fn() = force_link;
#[inline(never)]
pub fn force_link() {}
