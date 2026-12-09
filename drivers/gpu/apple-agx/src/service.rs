// SPDX-License-Identifier: GPL-2.0-only
//! Bounded, allocation-free firmware RX service. Run under the runtime worker's
//! single-consumer lock, never in the ASC IRQ handler.
//!
//! Wire source: AsahiLinux/linux 94fb23346d522edf53722357c426a3e58030beea,
//! drivers/gpu/drm/asahi/{channel.rs,fw/channels.rs}. Event flags request stamp
//! inspection; they do not prove that a job or a requested stamp has completed.
use agx_firmware::{FirmwareCompat, initdata::ChannelKind};
use core::{
    marker::PhantomData,
    ptr::NonNull,
    sync::atomic::{AtomicU32, Ordering},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RxChannel {
    Event,
    FwLog,
    KTrace,
    Stats,
}
impl RxChannel {
    pub const fn firmware_index(self) -> usize {
        match self {
            Self::Event => 13,
            Self::FwLog => 14,
            Self::KTrace => 15,
            Self::Stats => 16,
        }
    }
    const fn kind(self) -> ChannelKind {
        match self {
            Self::Event => ChannelKind::Event,
            Self::FwLog => ChannelKind::FwLog,
            Self::KTrace => ChannelKind::KTrace,
            Self::Stats => ChannelKind::Stats,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    MissingMemory,
    InvalidRegion,
    UnalignedState,
    CorruptCursor {
        channel: RxChannel,
        subchannel: u8,
        read: u32,
        write: u32,
    },
}

/// Raw resident memory, without manufacturing a slice over hardware-mutated
/// storage. Lifetime is tied to the retained heap owner supplying this window.
#[derive(Clone, Copy)]
pub struct Region<'a> {
    pointer: NonNull<u8>,
    length: usize,
    _owner: PhantomData<&'a ()>,
}
impl<'a> Region<'a> {
    /// # Safety
    /// The entire nonempty extent must remain mapped and resident for 'a. It
    /// must use a CPU/FW coherent mapping suitable for naturally aligned U32
    /// atomics (or an already established equivalent platform contract). WB
    /// aliases without GPU coherency are NOT sufficient; independently cleaning
    /// the read/write cursor cache line can overwrite firmware's cursor.
    /// No other CPU consumer may modify cursor fields. Published ring payloads
    /// remain FW-owned but immutable until this consumer releases their cursor.
    /// Never create concurrent mutable Rust references into this region.
    pub unsafe fn from_raw_parts(pointer: *mut u8, length: usize) -> Result<Self, Error> {
        let pointer = NonNull::new(pointer).ok_or(Error::InvalidRegion)?;
        if length == 0
            || length > isize::MAX as usize
            || (pointer.as_ptr() as usize).checked_add(length).is_none()
        {
            return Err(Error::InvalidRegion);
        }
        Ok(Self {
            pointer,
            length,
            _owner: PhantomData,
        })
    }
    fn check(self, offset: usize, length: usize) -> Result<(), Error> {
        if offset
            .checked_add(length)
            .is_none_or(|end| end > self.length)
        {
            Err(Error::InvalidRegion)
        } else {
            Ok(())
        }
    }
    fn atomic(self, offset: usize) -> Result<&'a AtomicU32, Error> {
        self.check(offset, 4)?;
        // SAFETY: bounds checked; constructor establishes resident atomic ABI.
        let pointer = unsafe { self.pointer.as_ptr().add(offset) };
        if !(pointer as usize).is_multiple_of(core::mem::align_of::<AtomicU32>()) {
            return Err(Error::UnalignedState);
        }
        Ok(unsafe { &*pointer.cast::<AtomicU32>() })
    }
    fn read(self, offset: usize, destination: &mut [u8]) -> Result<(), Error> {
        self.check(offset, destination.len())?;
        for (i, byte) in destination.iter_mut().enumerate() {
            // SAFETY: bounds checked, record held by unreleased RX cursor.
            *byte = unsafe { self.pointer.as_ptr().add(offset + i).read_volatile() };
        }
        Ok(())
    }
    fn byte(self, offset: usize) -> u8 {
        // Private: all callers have checked their complete span in advance.
        unsafe { self.pointer.as_ptr().add(offset).read_volatile() }
    }
}

pub struct ChannelMemory<'a> {
    pub state: Region<'a>,
    pub ring: Region<'a>,
}
/// Implement using retained FirmwareMemory allocations. Acquiring the worker
/// lock excludes other host consumers, not firmware: Region's mapping and
/// per-record ownership contract still applies.
pub trait RxMemory {
    fn channel(&self, channel: RxChannel) -> Result<ChannelMemory<'_>, Error>;
    fn log_payload(&self) -> Result<Region<'_>, Error>;
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Fault,
    Flags {
        firing: [u32; 4],
        unknown: u16,
    },
    Timeout {
        counter: u32,
        unknown: u32,
        event_slot: i32,
    },
    GrowTvb {
        vm_slot: u32,
        buffer_slot: u32,
        counter: u32,
    },
    ChannelError {
        error_type: u32,
        pipe_type: u32,
        event_slot: u32,
        event_value: u32,
    },
    Unknown(u32),
}
/// No UTF-8 assumption or log-payload copy. Only valid during log() before the
/// associated ring cursor is released. Reading an individual byte is volatile.
pub struct FirmwareText<'a> {
    region: Region<'a>,
    start: usize,
    length: usize,
}
impl FirmwareText<'_> {
    pub const fn len(&self) -> usize {
        self.length
    }
    pub const fn is_empty(&self) -> bool {
        self.length == 0
    }
    pub fn get(&self, index: usize) -> Option<u8> {
        (index < self.length).then(|| self.region.byte(self.start + index))
    }
}
pub struct LogRecord<'a> {
    pub level: u8,
    pub sequence: u32,
    pub timestamp: u64,
    pub text: FirmwareText<'a>,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LogError {
    MessageType(u32),
    Index(u64),
    PayloadType(u32),
    MissingTerminator,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TraceRecord {
    pub timestamp: u64,
    pub args: [u64; 4],
    pub code: u8,
    pub channel: u8,
    pub thread: u8,
    pub unknown_flag: u64,
}

/// Statistics stay a checked tag plus borrowed wire bytes, rather than casting
/// untrusted bytes into a Rust enum. Both ABI record lengths are preserved.
pub struct StatsRecord<'a> {
    pub kind: u32,
    pub bytes: &'a [u8],
}
pub trait RxSink {
    fn event(&mut self, _event: Event) {}
    /// Acquire-load the real retained event stamp and compare it with the
    /// queue's expected value. A Flag bit itself carries no stamp value.
    fn event_slot(&mut self, _slot: u8) {}
    fn log(&mut self, _record: LogRecord<'_>) {}
    fn malformed_log(&mut self, _level: u8, _error: LogError) {}
    fn trace(&mut self, _record: TraceRecord) {}
    fn stats(&mut self, _record: StatsRecord<'_>) {}
    fn unknown_record(&mut self, _channel: RxChannel, _subchannel: u8, _kind: u32, _bytes: &[u8]) {}
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PumpReport {
    pub consumed: usize,
    /// Worker must reschedule without requiring a fresh mailbox edge.
    pub pending: bool,
    pub recovery_required: bool,
    /// GrowTVB requires a real allocation/ack path outside this RX service.
    pub growth_requests: usize,
}
pub struct RxService {
    compat: FirmwareCompat,
    next_ring: usize,
}
const RINGS: usize = 9;
impl RxService {
    pub const fn new(compat: FirmwareCompat) -> Self {
        Self {
            compat,
            next_ring: 0,
        }
    }
    /// Processes at most budget records, rotating over all nine rings so that
    /// continuous event/log traffic cannot starve another channel. Callbacks
    /// complete before Release publication of read_ptr (including log payload).
    /// A corrupt cursor is never reduced modulo the ring size or acknowledged.
    pub fn pump(
        &mut self,
        memory: &impl RxMemory,
        sink: &mut impl RxSink,
        budget: usize,
    ) -> Result<PumpReport, Error> {
        let mut report = PumpReport::default();
        let mut empty = 0;
        while report.consumed < budget && empty < RINGS {
            let (channel, subchannel) = ring(self.next_ring);
            self.next_ring = (self.next_ring + 1) % RINGS;
            let Some(item) = self.peek(memory, channel, subchannel)? else {
                empty += 1;
                continue;
            };
            empty = 0;
            let mut bytes = [0u8; 0x40];
            let record = &mut bytes[..item.item_size];
            item.memory.ring.read(item.offset, record)?;
            match channel {
                RxChannel::Event => {
                    let event = decode_event(record);
                    match event {
                        Event::Fault | Event::Timeout { .. } | Event::ChannelError { .. } => {
                            report.recovery_required = true
                        }
                        Event::GrowTvb { .. } => report.growth_requests += 1,
                        _ => {}
                    }
                    sink.event(event);
                    if let Event::Flags { firing, .. } = event {
                        for (word_index, mut bits) in firing.into_iter().enumerate() {
                            while bits != 0 {
                                let bit = bits.trailing_zeros();
                                sink.event_slot((word_index * 32 + bit as usize) as u8);
                                bits &= bits - 1;
                            }
                        }
                    }
                    if let Event::Unknown(kind) = event {
                        sink.unknown_record(channel, subchannel, kind, record);
                    }
                }
                RxChannel::FwLog => consume_log(memory, sink, subchannel, record)?,
                RxChannel::KTrace => {
                    if word(record, 0) == 5 {
                        sink.trace(TraceRecord {
                            timestamp: double(record, 4),
                            args: core::array::from_fn(|i| double(record, 12 + i * 8)),
                            code: record[44],
                            channel: record[45],
                            thread: record[47],
                            unknown_flag: double(record, 48),
                        });
                    } else {
                        sink.unknown_record(channel, subchannel, word(record, 0), record);
                    }
                }
                RxChannel::Stats => {
                    let kind = word(record, 0);
                    if kind <= 0xe {
                        sink.stats(StatsRecord {
                            kind,
                            bytes: record,
                        });
                    } else {
                        sink.unknown_record(channel, subchannel, kind, record);
                    }
                }
            }
            // All region/offset validation precedes the callback. The cursor
            // store cannot fail after the callback has processed this record.
            item.read_pointer.store(item.next, Ordering::Release);
            report.consumed += 1;
        }
        for index in 0..RINGS {
            let (channel, subchannel) = ring(index);
            report.pending |= self.peek(memory, channel, subchannel)?.is_some();
        }
        Ok(report)
    }
    fn peek<'a>(
        &self,
        memory: &'a impl RxMemory,
        channel: RxChannel,
        subchannel: u8,
    ) -> Result<Option<Item<'a>>, Error> {
        let layout = channel.kind().layout(self.compat);
        let memory = memory.channel(channel)?;
        memory.state.check(0, layout.state_size)?;
        memory.ring.check(0, layout.ring_size)?;
        let state_offset =
            usize::from(subchannel) * core::mem::size_of::<agx_firmware::wire::ChannelState>();
        let read_pointer = memory.state.atomic(state_offset)?;
        let write_pointer = memory
            .state
            .atomic(state_offset + layout.write_ptr_offset)?;
        let read = read_pointer.load(Ordering::Acquire);
        let write = write_pointer.load(Ordering::Acquire);
        if read as usize >= layout.items || write as usize >= layout.items {
            return Err(Error::CorruptCursor {
                channel,
                subchannel,
                read,
                write,
            });
        }
        if read == write {
            return Ok(None);
        }
        let index = usize::from(subchannel)
            .checked_mul(layout.items)
            .and_then(|base| base.checked_add(read as usize))
            .ok_or(Error::InvalidRegion)?;
        let offset = index
            .checked_mul(layout.item_size)
            .ok_or(Error::InvalidRegion)?;
        memory.ring.check(offset, layout.item_size)?;
        let next = if read as usize + 1 == layout.items {
            0
        } else {
            read + 1
        };
        Ok(Some(Item {
            memory,
            read_pointer,
            next,
            offset,
            item_size: layout.item_size,
        }))
    }
}
struct Item<'a> {
    memory: ChannelMemory<'a>,
    read_pointer: &'a AtomicU32,
    next: u32,
    offset: usize,
    item_size: usize,
}
fn ring(index: usize) -> (RxChannel, u8) {
    match index {
        0 => (RxChannel::Event, 0),
        1..=6 => (RxChannel::FwLog, (index - 1) as u8),
        7 => (RxChannel::KTrace, 0),
        _ => (RxChannel::Stats, 0),
    }
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
fn double(bytes: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(bytes[offset..offset + 8].try_into().unwrap())
}
fn decode_event(bytes: &[u8]) -> Event {
    match word(bytes, 0) {
        0 => Event::Fault,
        1 => Event::Flags {
            firing: core::array::from_fn(|i| word(bytes, 4 + i * 4)),
            unknown: u16::from_le_bytes([bytes[20], bytes[21]]),
        },
        4 => Event::Timeout {
            counter: word(bytes, 4),
            unknown: word(bytes, 8),
            event_slot: word(bytes, 12) as i32,
        },
        7 => Event::GrowTvb {
            vm_slot: word(bytes, 4),
            buffer_slot: word(bytes, 8),
            counter: word(bytes, 12),
        },
        8 => Event::ChannelError {
            error_type: word(bytes, 4),
            pipe_type: word(bytes, 8),
            event_slot: word(bytes, 12),
            event_value: word(bytes, 16),
        },
        kind => Event::Unknown(kind),
    }
}
fn consume_log(
    memory: &impl RxMemory,
    sink: &mut impl RxSink,
    level: u8,
    bytes: &[u8],
) -> Result<(), Error> {
    let kind = word(bytes, 0);
    if kind != 2 {
        sink.malformed_log(level, LogError::MessageType(kind));
        return Ok(());
    }
    let index = double(bytes, 8);
    if index >= 0x100 {
        sink.malformed_log(level, LogError::Index(index));
        return Ok(());
    }
    let payload = memory.log_payload()?;
    let offset = (usize::from(level) * 0x100 + index as usize)
        * core::mem::size_of::<agx_firmware::wire::FwLogPayload>();
    payload.check(
        offset,
        core::mem::size_of::<agx_firmware::wire::FwLogPayload>(),
    )?;
    let mut header = [0u8; 16];
    payload.read(offset, &mut header)?;
    let kind = word(&header, 0);
    if kind != 3 {
        sink.malformed_log(level, LogError::PayloadType(kind));
        return Ok(());
    }
    let start = offset + 16;
    let Some(length) = (0..0xc8).find(|i| payload.byte(start + i) == 0) else {
        sink.malformed_log(level, LogError::MissingTerminator);
        return Ok(());
    };
    sink.log(LogRecord {
        level,
        sequence: word(&header, 4),
        timestamp: double(&header, 8),
        text: FirmwareText {
            region: payload,
            start,
            length,
        },
    });
    Ok(())
}

#[cfg(test)]
#[path = "service_tests.rs"]
mod tests;
