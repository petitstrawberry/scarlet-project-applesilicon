//! Explicit M1 firmware bootstrap. This owner does not advertise a GPU backend:
//! consuming DC_Init proves the bootstrap, not hardware render submission.
use crate::{firmware::FirmwareMemory, reservation::BootRegions, uat::Uat};
use agx_firmware::{
    DOORBELL_DEVICE_CONTROL, DOORBELL_KICK_FIRMWARE, ENDPOINT_DOORBELL, ENDPOINT_FIRMWARE,
    FirmwareCompat, INIT_DATA_MASK, Message, RX_NOTIFICATION, initdata::CalibrationBlobs,
};
use agx_uat::{PAGE_SIZE, PhysicalSpan, Protection};
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, Ordering};
use scarlet::{
    device::remoteproc::{RemoteprocDmaMapper, RemoteprocError},
    sync::Mutex,
    time,
};
use scarlet_driver_apple_asc::AppleAsc;
use scarlet_driver_apple_rtkit::{AppleRtkit, RtkitMessage};

const RTKIT_BASE: u64 = 0xffff_ffae_0000_0000;
const RTKIT_END: u64 = 0xffff_ffae_1000_0000;

struct DmaMapper {
    uat: Arc<Mutex<Uat>>,
    next: AtomicU64,
}
impl RemoteprocDmaMapper for DmaMapper {
    fn alignment(&self) -> usize {
        PAGE_SIZE as usize
    }
    fn map(&self, physical: u64, size: usize) -> Result<u64, RemoteprocError> {
        // RTKit allocates/zeroes the WHOLE granule before this callback. Never
        // silently round mapping size over memory the caller does not own.
        if size == 0
            || !(size as u64).is_multiple_of(PAGE_SIZE)
            || !physical.is_multiple_of(PAGE_SIZE)
        {
            return Err(RemoteprocError::LoadFailed);
        }
        let address = self
            .next
            .fetch_update(Ordering::Relaxed, Ordering::Relaxed, |next| {
                next.checked_add(size as u64)
                    .filter(|end| *end <= RTKIT_END)
            })
            .map_err(|_| RemoteprocError::LoadFailed)?;
        let spans = [PhysicalSpan {
            address: physical,
            length: size as u64,
        }];
        // SAFETY: private bridge is used only by this boot's RTKit instance;
        // its system buffers remain allocated through the session's lifetime.
        unsafe {
            self.uat
                .lock()
                .map_firmware(address, &spans, Protection::FirmwareSharedReadWrite)
        }
        .map_err(|_| RemoteprocError::LoadFailed)?;
        // The RTKit envelope has a 44-bit pointer field, unlike a Rust/CPU VA.
        Ok(address & INIT_DATA_MASK)
    }
    fn translate(&self, address: u64) -> Option<usize> {
        usize::try_from(self.uat.lock().translate_firmware(address)?).ok()
    }
    fn unmap(&self, address: u64, size: usize) {
        // RTKit keeps boot/system buffers resident and does not call unmap.
        // Release is reserved for whole-session hardware quiescence; refusing
        // to recycle live addresses here preserves its boot-lifetime ownership.
        // No generic public mapper or mutable backing handle escapes this type.
        let _ = (address, size);
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum State {
    Prepared,
    Starting,
    FirmwareInitialized,
    Failed,
}

pub(crate) enum ClearRunError {
    /// No referencing queue entry was published, and image mappings retired.
    Unstarted(&'static str),
    /// Hardware may still access the submission or its mapping; retain owners.
    Fault(&'static str),
}

pub struct Bootstrap {
    memory: FirmwareMemory,
    rtkit: Arc<AppleRtkit>,
    uat: Arc<Mutex<Uat>>,
    asc: Arc<AppleAsc>,
    ttbs_physical: u64,
    state: State,
    rx: crate::service::RxService,
    compat: FirmwareCompat,
    probe: Option<crate::probe::ProbeStorage>,
    clear: Option<crate::clear_storage::ClearStorage>,
    events: [u64; 128],
    clear_config: Option<crate::job_graphics::ClearConfig>,
}

impl Bootstrap {
    /// # Safety
    /// The caller owns the target M1 GPU's ASC/power and all boot reservations,
    /// with the exclusion/alias guarantees documented on Uat::new. Keep this
    /// entire session resident after start is attempted, including errors,
    /// until BOTH GPU and firmware are quiesced. Do not hand ownership to code
    /// that might automatically drop a failed probe or repeat startup.
    pub unsafe fn new(
        asc: Arc<AppleAsc>,
        compat: FirmwareCompat,
        regions: BootRegions,
    ) -> Result<Self, &'static str> {
        let memory = FirmwareMemory::new(compat)?;
        let uat = Arc::new(Mutex::new(unsafe { Uat::new(regions) }?));
        let mapper = Arc::new(DmaMapper {
            uat: Arc::clone(&uat),
            next: AtomicU64::new(RTKIT_BASE),
        });
        let rtkit = Arc::new(AppleRtkit::new_with_dma_mapper(Arc::clone(&asc), mapper));
        Ok(Self {
            memory,
            rtkit,
            uat,
            asc,
            ttbs_physical: regions.ttbs().address,
            state: State::Prepared,
            rx: crate::service::RxService::new(compat),
            compat,
            probe: None,
            clear: None,
            events: [0; 128],
            clear_config: None,
        })
    }
    pub const fn state(&self) -> State {
        self.state
    }

    /// Run only in the runtime worker under the owner mutex, never in IRQ.
    /// RX flags identify event slots to inspect; they are not GPU completion.
    pub fn service_bounded(&mut self) -> Result<bool, &'static str> {
        if self.state != State::FirmwareInitialized {
            return Err("apple-agx: firmware service before initialization");
        }
        service_parts(
            &self.rtkit,
            &self.memory,
            &mut self.rx,
            &self.asc,
            &mut self.events,
        )
    }

    /// Execute a genuine, shader-free CDM termination and require its CPU
    /// completion stamp. This alone never enables SGFX rendering or QUEUE.
    /// # Safety
    /// The Bootstrap is retained globally and exclusively owns execution VM 1
    /// and event slot 0. On failure do not free or reuse any execution storage.
    pub unsafe fn probe_execution(&mut self) -> Result<(), &'static str> {
        if self.state != State::FirmwareInitialized || self.probe.is_some() {
            return Err("apple-agx: execution probe in invalid state");
        }
        let firmware = match self.compat {
            FirmwareCompat::V12_3 => agx_submit_wire::Firmware::V12_3,
            FirmwareCompat::V13_5 => agx_submit_wire::Firmware::V13_5,
        };
        // Retain the empty owner before the first fallible mapping operation.
        self.probe = Some(crate::probe::ProbeStorage::new()?);
        {
            let mut uat = self.uat.lock();
            uat.prepare_work_context()?;
            unsafe {
                self.probe
                    .as_mut()
                    .ok_or("apple-agx: probe owner missing")?
                    .allocate(&mut uat, firmware)
            }?;
            unsafe { uat.publish_work_context() }?;
        }
        let storage = self
            .probe
            .as_mut()
            .ok_or("apple-agx: probe owner missing")?;
        let memory = unsafe { storage.memory() }?;
        let config = crate::job_compute::ProbeConfig {
            firmware,
            vm_slot: crate::probe::VM_SLOT,
            event_slot: 0,
            generation: 1,
            stats_compute: self.memory.stats()[2],
            usc_base: crate::probe::USC_BASE,
        };
        let mut probe = unsafe { crate::job_compute::prepare_terminating_probe(memory, config) }
            .map_err(|_| "apple-agx: execution probe encoding failed")?;
        for (pointer, length) in probe.dirty_ranges() {
            scarlet::arch::clean_dcache_to_poc_range(pointer, length);
        }
        scarlet::arch::io_wmb();
        let slot = self
            .memory
            .reserve_pipe(0, agx_submit_wire::queue::Pipe::Compute)?;
        let message = unsafe { probe.publish() }
            .map_err(|_| "apple-agx: probe workqueue publication failed")?;
        if let Err(error) = self.memory.publish_pipe(slot, message) {
            probe.fail();
            return Err(error);
        }
        let bell = Message::pipe(0, agx_firmware::Pipe::Compute)
            .map_err(|_| "apple-agx: invalid compute doorbell")?;
        if self
            .rtkit
            .send(&RtkitMessage {
                ep: bell.endpoint(),
                msg: bell.payload(),
            })
            .is_err()
        {
            probe.fail();
            return Err("apple-agx: execution probe doorbell failed");
        }
        scarlet::println!(
            "[apple-agx] submitted CDM termination on VM 1, awaiting real stamp 0x100"
        );
        let start = time::current_time();
        let mut spins = 100_000_000u32;
        loop {
            if let Err(error) = service_parts(
                &self.rtkit,
                &self.memory,
                &mut self.rx,
                &self.asc,
                &mut self.events,
            ) {
                probe.fail();
                return Err(error);
            }
            match probe.poll() {
                Ok(Some(retired)) => {
                    scarlet::println!("[apple-agx] GPU CDM completed: {:?}", retired);
                    storage.completed = true;
                    return Ok(());
                }
                Ok(None) => {}
                Err(_) => {
                    probe.fail();
                    return Err("apple-agx: corrupt execution completion state");
                }
            }
            if time::current_time().wrapping_sub(start) >= 5_000_000 || spins == 0 {
                probe.fail();
                return Err("apple-agx: GPU execution probe timed out; resident records retained");
            }
            spins -= 1;
            core::hint::spin_loop();
        }
    }

    /// Execute the real source-built background/EOT shaders and compare pixels.
    /// # Safety
    /// Persistent boot ownership and exclusive VM/event slots are required.
    /// All owners survive every failure, including a partly submitted pair.
    pub unsafe fn probe_clear(&mut self, core_mask: u32) -> Result<(), &'static str> {
        if self.state != State::FirmwareInitialized
            || !self.probe.as_ref().is_some_and(|probe| probe.completed)
            || self.clear.is_some()
        {
            return Err("apple-agx: graphics probe in invalid state");
        }
        let firmware = match self.compat {
            FirmwareCompat::V12_3 => agx_submit_wire::Firmware::V12_3,
            FirmwareCompat::V13_5 => agx_submit_wire::Firmware::V13_5,
        };
        self.clear = Some(crate::clear_storage::ClearStorage::new()?);
        let storage = self
            .clear
            .as_mut()
            .ok_or("apple-agx: missing graphics owner")?;
        unsafe { storage.allocate(&mut self.uat.lock(), firmware) }?;
        let config = crate::job_graphics::ClearConfig {
            firmware,
            vm_slot: crate::probe::VM_SLOT,
            vertex_event_slot: 1,
            fragment_event_slot: 2,
            buffer_slot: 0,
            generation: 2,
            stats_vertex: self.memory.stats()[0],
            stats_fragment: self.memory.stats()[1],
            core_mask,
        };
        let mut published = false;
        unsafe {
            storage.with_clear(config, |clear| {
                drive_graphics(
                    &self.rtkit,
                    &mut self.memory,
                    &mut self.rx,
                    &self.asc,
                    &mut self.events,
                    clear,
                    &mut published,
                    true,
                )
            })
        }?;
        unsafe { storage.verify() }?;
        self.clear_config = Some(config);
        scarlet::println!(
            "[apple-agx] GPU_BGRA8_CLEAR_PASS 73x67 pitch=320; pixels and padding verified"
        );
        Ok(())
    }

    /// Execute one admitted, owned request while the backend's GPU gate is held.
    /// Generic completion/destructors run only after this method releases locks.
    pub(crate) fn execute_native(
        &mut self,
        pending: &crate::backend::PendingClear,
    ) -> Result<(), ClearRunError> {
        use ClearRunError::{Fault, Unstarted};
        let command = pending
            .command()
            .ok_or(Unstarted("apple-agx: missing native clear"))?;
        let info = pending
            .image_info()
            .ok_or(Unstarted("apple-agx: missing image identity"))?;
        let layout = pending
            .image_layout()
            .ok_or(Unstarted("apple-agx: missing image layout"))?;
        let backing = pending
            .backing()
            .ok_or(Unstarted("apple-agx: missing image backing"))?;
        let spans = pending
            .physical_spans()
            .ok_or(Unstarted("apple-agx: missing physical spans"))?;
        let config = self
            .clear_config
            .ok_or(Unstarted("apple-agx: clear executor not initialized"))?;
        if self.state != State::FirmwareInitialized {
            return Err(Unstarted("apple-agx: firmware unavailable"));
        }
        command
            .validate_extent(info.width, info.height)
            .map_err(|_| Unstarted("apple-agx: clear/image extent mismatch"))?;
        let target = crate::clear_storage::NativeTarget {
            width: info.width,
            height: info.height,
            pitch: layout.planes[0].row_pitch,
            length: usize::try_from(backing.allocation_size)
                .map_err(|_| Unstarted("apple-agx: image allocation overflow"))?,
            rgba_bits: command.rgba.map(f32::to_bits),
        };
        let storage = self
            .clear
            .as_mut()
            .ok_or(Unstarted("apple-agx: missing graphics arena"))?;
        if let Err(reason) =
            unsafe { storage.prepare_native(&mut self.uat.lock(), target, spans, config) }
        {
            unsafe { storage.abort_native_unstarted(&mut self.uat.lock(), spans) }
                .map_err(Fault)?;
            return Err(Unstarted(reason));
        }
        if let Some(draw) = pending.draw_command() {
            let (physical, allocation) = pending
                .code_backing()
                .ok_or(Fault("apple-agx: admitted Draw lost code ownership"))?;
            if let Err(reason) =
                unsafe { storage.prepare_draw(&mut self.uat.lock(), draw, physical, allocation) }
            {
                unsafe { storage.abort_native_unstarted(&mut self.uat.lock(), spans) }
                    .map_err(Fault)?;
                return Err(Unstarted(reason));
            }
        }
        // No UAT mutex crosses RTKit service, which can reenter DMA mapping.
        let mut published = false;
        let result = unsafe {
            storage.with_native(|clear| {
                drive_graphics(
                    &self.rtkit,
                    &mut self.memory,
                    &mut self.rx,
                    &self.asc,
                    &mut self.events,
                    clear,
                    &mut published,
                    false,
                )
            })
        };
        if let Err(reason) = result {
            if published {
                return Err(Fault(reason));
            }
            unsafe { storage.abort_native_unstarted(&mut self.uat.lock(), spans) }
                .map_err(Fault)?;
            return Err(Unstarted(reason));
        }
        unsafe { storage.retire_native(&mut self.uat.lock(), spans) }.map_err(Fault)?;
        Ok(())
    }

    /// # Safety
    /// Ensure power domains/clocks are on and retain this session on every
    /// return path. The calibration blobs must belong to this GPU/ABI. No other
    /// driver may consume its ASC queues, UAT or application channel memory.
    pub unsafe fn start(&mut self, calibration: CalibrationBlobs<'_>) -> Result<(), &'static str> {
        if self.state != State::Prepared {
            return Err("apple-agx: bootstrap already attempted");
        }
        self.state = State::Starting;
        match unsafe { self.start_inner(calibration) } {
            Ok(()) => {
                self.state = State::FirmwareInitialized;
                Ok(())
            }
            Err(error) => {
                self.state = State::Failed;
                Err(error)
            }
        }
    }
    unsafe fn start_inner(
        &mut self,
        calibration: CalibrationBlobs<'_>,
    ) -> Result<(), &'static str> {
        self.memory.validate_calibration(&calibration)?;
        scarlet::println!("[apple-agx] starting gfx-ASC and UAT handoff");
        unsafe { self.uat.lock().start_and_publish(&self.asc) }?;
        scarlet::println!("[apple-agx] UAT context zero published; preparing firmware memory");
        // Do not hold the UAT host mutex through RTKit boot: system endpoint
        // buffer negotiation reenters DmaMapper::map and takes that mutex.
        unsafe {
            self.memory
                .prepare(&mut self.uat.lock(), self.ttbs_physical, calibration)
        }?;
        scarlet::println!("[apple-agx] firmware memory published; negotiating RTKit endpoints");
        self.rtkit
            .wake_with_endpoints(&[ENDPOINT_FIRMWARE, ENDPOINT_DOORBELL])?;
        let init = self
            .memory
            .prepared()
            .ok_or("apple-agx: InitData was not prepared")?
            .message;
        self.send(init)?;
        self.send(
            Message::doorbell(DOORBELL_DEVICE_CONTROL)
                .map_err(|_| "apple-agx: invalid DeviceControl doorbell")?,
        )?;
        self.send(
            Message::doorbell(DOORBELL_KICK_FIRMWARE)
                .map_err(|_| "apple-agx: invalid firmware kick")?,
        )?;
        scarlet::println!(
            "[apple-agx] InitData and Initialize sent; waiting for firmware consumption"
        );
        let start = time::current_time();
        let mut spins_left = 100_000_000u32;
        loop {
            if self.rtkit.is_crashed() {
                return Err("apple-agx: RTKit crashed during initialization");
            }
            if self.memory.initialization_consumed()? {
                self.memory.update_idle_timestamp()?;
                self.send(
                    Message::doorbell(DOORBELL_DEVICE_CONTROL)
                        .map_err(|_| "apple-agx: invalid idle timestamp doorbell")?,
                )?;
                return Ok(());
            }
            if time::current_time().wrapping_sub(start) >= 1_000_000 || spins_left == 0 {
                return Err("apple-agx: firmware did not consume Initialize before timeout");
            }
            spins_left -= 1;
            let mut message = RtkitMessage { ep: 0, msg: 0 };
            if self.rtkit.recv_endpoint(ENDPOINT_FIRMWARE, &mut message)?
                && message.msg != RX_NOTIFICATION
            {
                return Err("apple-agx: unexpected firmware initialization notification");
            }
            core::hint::spin_loop();
        }
    }
    fn send(&self, message: Message) -> Result<(), &'static str> {
        self.rtkit.send(&RtkitMessage {
            ep: message.endpoint(),
            msg: message.payload(),
        })
    }
}

/// The upstream lifetime boundary is a real RX notification followed by an
/// Acquire load of the public stamp, not a synthetic timer or firmware-idle
/// assumption. Mutable command storage is initially mapped with AttrIndex2.
#[allow(clippy::too_many_arguments)]
unsafe fn drive_graphics<T>(
    rtkit: &AppleRtkit,
    memory: &mut FirmwareMemory,
    rx: &mut crate::service::RxService,
    asc: &AppleAsc,
    events: &mut [u64; 128],
    clear: &mut crate::job_graphics::ResidentClear<'_, T>,
    published: &mut bool,
    trace: bool,
) -> Result<(), &'static str> {
    service_parts(rtkit, memory, rx, asc, events)?;
    let before = [events[1], events[2]];
    for (pointer, length) in clear.dirty_ranges() {
        scarlet::arch::clean_dcache_to_poc_range(pointer, length);
    }
    scarlet::arch::io_wmb();
    let fragment = memory.reserve_pipe(0, agx_submit_wire::queue::Pipe::Fragment)?;
    let vertex = memory.reserve_pipe(0, agx_submit_wire::queue::Pipe::Vertex)?;
    *published = true;
    let submit =
        unsafe { clear.publish() }.map_err(|_| "apple-agx: graphics queue publication failed")?;
    let result = (|| {
        memory.publish_pipe(fragment, submit.fragment)?;
        memory.publish_pipe(vertex, submit.vertex)?;
        for pipe in [agx_firmware::Pipe::Fragment, agx_firmware::Pipe::Vertex] {
            let bell =
                Message::pipe(0, pipe).map_err(|_| "apple-agx: invalid graphics doorbell")?;
            rtkit.send(&RtkitMessage {
                ep: bell.endpoint(),
                msg: bell.payload(),
            })?;
        }
        let start = time::current_time();
        let mut spins = 100_000_000u32;
        let mut retired = None;
        loop {
            service_parts(rtkit, memory, rx, asc, events)?;
            if let Some(value) = clear
                .poll()
                .map_err(|_| "apple-agx: corrupt graphics completion")?
            {
                retired = Some(value);
            }
            if events[1] != before[0]
                && events[2] != before[1]
                && retired.is_some()
                && clear.can_checkpoint()
            {
                if trace {
                    scarlet::println!(
                        "[apple-agx] GPU graphics completed after RX events: {:?}",
                        retired
                    );
                }
                return Ok(());
            }
            if time::current_time().wrapping_sub(start) >= 5_000_000 || spins == 0 {
                return Err("apple-agx: graphics retirement timed out; owners retained");
            }
            spins -= 1;
            core::hint::spin_loop();
        }
    })();
    if result.is_err() {
        clear.fail();
    }
    result
}

fn service_parts(
    rtkit: &AppleRtkit,
    memory: &FirmwareMemory,
    rx: &mut crate::service::RxService,
    asc: &AppleAsc,
    events: &mut [u64; 128],
) -> Result<bool, &'static str> {
    if rtkit.is_crashed() {
        return Err("apple-agx: RTKit crashed");
    }
    memory.check_running()?;
    for _ in 0..16 {
        let mut message = RtkitMessage { ep: 0, msg: 0 };
        if !rtkit.recv(&mut message)? {
            break;
        }
        if message.ep != ENDPOINT_FIRMWARE || message.msg != RX_NOTIFICATION {
            return Err("apple-agx: unexpected application message");
        }
    }
    let report = rx
        .pump(memory, &mut EventSink { events }, 64)
        .map_err(|_| "apple-agx: invalid firmware RX channel state")?;
    if report.recovery_required {
        return Err("apple-agx: firmware reported fault or timeout");
    }
    if report.growth_requests != 0 {
        return Err("apple-agx: unhandled firmware TVB growth request");
    }
    Ok(report.pending || asc.can_recv())
}

struct EventSink<'a> {
    events: &'a mut [u64; 128],
}
impl crate::service::RxSink for EventSink<'_> {
    fn event_slot(&mut self, slot: u8) {
        let counter = &mut self.events[usize::from(slot)];
        *counter = counter.wrapping_add(1);
    }
    fn event(&mut self, event: crate::service::Event) {
        use crate::service::Event;
        if matches!(
            event,
            Event::Fault
                | Event::Timeout { .. }
                | Event::ChannelError { .. }
                | Event::GrowTvb { .. }
        ) {
            scarlet::println!("[apple-agx] firmware event: {:?}", event);
        }
    }
}
