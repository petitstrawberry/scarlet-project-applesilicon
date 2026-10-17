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

pub struct Bootstrap {
    memory: FirmwareMemory,
    rtkit: Arc<AppleRtkit>,
    uat: Arc<Mutex<Uat>>,
    asc: Arc<AppleAsc>,
    ttbs_physical: u64,
    state: State,
    rx: crate::service::RxService,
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
        if self.rtkit.is_crashed() {
            return Err("apple-agx: RTKit crashed");
        }
        self.memory.check_running()?;
        for _ in 0..16 {
            let mut message = RtkitMessage { ep: 0, msg: 0 };
            if !self.rtkit.recv(&mut message)? {
                break;
            }
            if message.ep != ENDPOINT_FIRMWARE || message.msg != RX_NOTIFICATION {
                return Err("apple-agx: unexpected application message");
            }
        }
        let report = self
            .rx
            .pump(&self.memory, &mut EventSink, 64)
            .map_err(|_| "apple-agx: invalid firmware RX channel state")?;
        if report.recovery_required {
            return Err("apple-agx: firmware reported fault or timeout");
        }
        if report.growth_requests != 0 {
            return Err("apple-agx: unhandled firmware TVB growth request");
        }
        Ok(report.pending || self.asc.can_recv())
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

struct EventSink;
impl crate::service::RxSink for EventSink {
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
