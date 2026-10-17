use super::*;
extern crate std;
use core::cell::UnsafeCell;
use std::{boxed::Box, vec, vec::Vec};

struct TestChannel {
    state: Box<[AtomicU32]>,
    ring: Box<[UnsafeCell<u8>]>,
}
impl TestChannel {
    fn new(kind: ChannelKind, compat: FirmwareCompat) -> Self {
        let layout = kind.layout(compat);
        Self {
            state: (0..layout.state_size / 4)
                .map(|_| AtomicU32::new(0))
                .collect(),
            ring: (0..layout.ring_size).map(|_| UnsafeCell::new(0)).collect(),
        }
    }
    fn cursor(&self, sub: usize, offset: usize) -> &AtomicU32 {
        &self.state[(sub * 0x30 + offset) / 4]
    }
    fn write(&self, offset: usize, bytes: &[u8]) {
        for (destination, value) in self.ring[offset..offset + bytes.len()].iter().zip(bytes) {
            // Test firmware owns slots until publishing write_ptr.
            unsafe {
                *destination.get() = *value;
            }
        }
    }
    fn memory(&self) -> ChannelMemory<'_> {
        ChannelMemory {
            state: unsafe {
                Region::from_raw_parts(self.state.as_ptr().cast_mut().cast(), self.state.len() * 4)
            }
            .unwrap(),
            ring: unsafe {
                Region::from_raw_parts(self.ring.as_ptr().cast_mut().cast(), self.ring.len())
            }
            .unwrap(),
        }
    }
}
struct Memory {
    channels: [TestChannel; 4],
    log: Box<[UnsafeCell<u8>]>,
}
impl Memory {
    fn new(compat: FirmwareCompat) -> Self {
        Self {
            channels: [
                TestChannel::new(ChannelKind::Event, compat),
                TestChannel::new(ChannelKind::FwLog, compat),
                TestChannel::new(ChannelKind::KTrace, compat),
                TestChannel::new(ChannelKind::Stats, compat),
            ],
            log: (0..6 * 0x100 * 0xd8).map(|_| UnsafeCell::new(0)).collect(),
        }
    }
    fn get(&self, channel: RxChannel) -> &TestChannel {
        &self.channels[channel.firmware_index() - 13]
    }
    fn push(
        &self,
        channel: RxChannel,
        sub: usize,
        index: usize,
        bytes: &[u8],
        compat: FirmwareCompat,
    ) {
        let layout = channel.kind().layout(compat);
        assert_eq!(bytes.len(), layout.item_size);
        self.get(channel)
            .write((sub * layout.items + index) * layout.item_size, bytes);
        self.get(channel)
            .cursor(sub, 0x20)
            .store(((index + 1) % layout.items) as u32, Ordering::Release);
    }
    fn log_write(&self, offset: usize, bytes: &[u8]) {
        for (destination, value) in self.log[offset..offset + bytes.len()].iter().zip(bytes) {
            unsafe {
                *destination.get() = *value;
            }
        }
    }
}
impl RxMemory for Memory {
    fn channel(&self, channel: RxChannel) -> Result<ChannelMemory<'_>, Error> {
        Ok(self.get(channel).memory())
    }
    fn log_payload(&self) -> Result<Region<'_>, Error> {
        unsafe { Region::from_raw_parts(self.log.as_ptr().cast_mut().cast(), self.log.len()) }
    }
}
#[derive(Default)]
struct Sink {
    events: Vec<Event>,
    slots: Vec<u8>,
    logs: Vec<(u8, u32, u64, Vec<u8>)>,
    errors: Vec<(u8, LogError)>,
    traces: Vec<TraceRecord>,
    stats: Vec<(u32, usize)>,
    unknown: Vec<(RxChannel, u8, u32)>,
}
impl RxSink for Sink {
    fn event(&mut self, event: Event) {
        self.events.push(event);
    }
    fn event_slot(&mut self, slot: u8) {
        self.slots.push(slot);
    }
    fn log(&mut self, record: LogRecord<'_>) {
        self.logs.push((
            record.level,
            record.sequence,
            record.timestamp,
            (0..record.text.len())
                .map(|i| record.text.get(i).unwrap())
                .collect(),
        ));
        assert_eq!(record.text.get(record.text.len()), None);
    }
    fn malformed_log(&mut self, level: u8, error: LogError) {
        self.errors.push((level, error));
    }
    fn trace(&mut self, record: TraceRecord) {
        self.traces.push(record);
    }
    fn stats(&mut self, record: StatsRecord<'_>) {
        self.stats.push((record.kind, record.bytes.len()));
    }
    fn unknown_record(&mut self, channel: RxChannel, sub: u8, kind: u32, _: &[u8]) {
        self.unknown.push((channel, sub, kind));
    }
}
fn put(bytes: &mut [u8], offset: usize, value: u32) {
    bytes[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(bytes: &mut [u8], offset: usize, value: u64) {
    bytes[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}

#[test]
fn event_tags_and_signed_timeout_are_decoded_without_enum_transmutes() {
    let mut bytes = [0u8; 56];
    assert_eq!(decode_event(&bytes), Event::Fault);
    put(&mut bytes, 0, 4);
    put(&mut bytes, 4, 0x1234);
    put(&mut bytes, 8, 0x5678);
    put(&mut bytes, 12, u32::MAX);
    assert_eq!(
        decode_event(&bytes),
        Event::Timeout {
            counter: 0x1234,
            unknown: 0x5678,
            event_slot: -1
        }
    );
    put(&mut bytes, 0, 7);
    assert_eq!(
        decode_event(&bytes),
        Event::GrowTvb {
            vm_slot: 0x1234,
            buffer_slot: 0x5678,
            counter: u32::MAX
        }
    );
    put(&mut bytes, 0, 8);
    put(&mut bytes, 16, 0x900);
    assert_eq!(
        decode_event(&bytes),
        Event::ChannelError {
            error_type: 0x1234,
            pipe_type: 0x5678,
            event_slot: u32::MAX,
            event_value: 0x900
        }
    );
    for kind in [2, 3, 5, 6, 9, u32::MAX] {
        put(&mut bytes, 0, kind);
        assert_eq!(decode_event(&bytes), Event::Unknown(kind));
    }
}

#[test]
fn flag_reports_all_128_slots_without_faking_completion_or_recovery() {
    let memory = Memory::new(FirmwareCompat::V13_5);
    let mut bytes = [0xff; 56];
    put(&mut bytes, 0, 1);
    memory.push(RxChannel::Event, 0, 0, &bytes, FirmwareCompat::V13_5);
    let mut sink = Sink::default();
    let report = RxService::new(FirmwareCompat::V13_5)
        .pump(&memory, &mut sink, 1)
        .unwrap();
    assert_eq!(sink.slots, (0..128).collect::<Vec<u8>>());
    assert!(!report.recovery_required);
    assert!(!report.pending);
    assert_eq!(report.consumed, 1);
    assert_eq!(
        memory
            .get(RxChannel::Event)
            .cursor(0, 0)
            .load(Ordering::Acquire),
        1
    );
}

#[test]
fn shared_budget_round_robins_all_nine_rings() {
    let compat = FirmwareCompat::V13_5;
    let memory = Memory::new(compat);
    for index in 0..RINGS {
        let (channel, sub) = ring(index);
        let size = channel.kind().layout(compat).item_size;
        let mut bytes = [0u8; 64];
        put(&mut bytes, 0, u32::MAX);
        for slot in 0..3 {
            memory.push(channel, usize::from(sub), slot, &bytes[..size], compat);
        }
    }
    let mut service = RxService::new(compat);
    let mut sink = Sink::default();
    for index in 0..RINGS {
        let report = service.pump(&memory, &mut sink, 1).unwrap();
        assert_eq!(report.consumed, 1);
        assert!(report.pending);
        let (channel, sub) = ring(index);
        assert_eq!(
            memory
                .get(channel)
                .cursor(usize::from(sub), 0)
                .load(Ordering::Acquire),
            1
        );
    }
    assert_eq!(service.pump(&memory, &mut sink, 100).unwrap().consumed, 18);
    assert!(!service.pump(&memory, &mut sink, 0).unwrap().pending);
}

#[test]
fn zero_budget_and_empty_rings_never_advance_a_cursor() {
    let memory = Memory::new(FirmwareCompat::V12_3);
    let mut service = RxService::new(FirmwareCompat::V12_3);
    let mut sink = Sink::default();
    assert_eq!(
        service.pump(&memory, &mut sink, 1000).unwrap(),
        PumpReport::default()
    );
    memory.push(RxChannel::Event, 0, 0, &[0; 56], FirmwareCompat::V12_3);
    assert_eq!(
        service.pump(&memory, &mut sink, 0).unwrap(),
        PumpReport {
            pending: true,
            ..PumpReport::default()
        }
    );
    assert_eq!(
        memory
            .get(RxChannel::Event)
            .cursor(0, 0)
            .load(Ordering::Acquire),
        0
    );
    assert!(sink.events.is_empty());
}

#[test]
fn cursor_wrap_is_explicit_and_fault_timeout_mark_recovery() {
    let compat = FirmwareCompat::V13_5;
    let memory = Memory::new(compat);
    let channel = memory.get(RxChannel::Event);
    channel.cursor(0, 0).store(255, Ordering::Release);
    let mut timeout = [0; 56];
    put(&mut timeout, 0, 4);
    put(&mut timeout, 12, 127);
    memory.push(RxChannel::Event, 0, 255, &timeout, compat);
    memory.push(RxChannel::Event, 0, 0, &[0; 56], compat);
    let mut service = RxService::new(compat);
    let mut sink = Sink::default();
    let first = service.pump(&memory, &mut sink, 1).unwrap();
    assert!(first.recovery_required);
    assert!(first.pending);
    assert_eq!(channel.cursor(0, 0).load(Ordering::Acquire), 0);
    let last = service.pump(&memory, &mut sink, 1).unwrap();
    assert!(last.recovery_required);
    assert!(!last.pending);
    assert_eq!(channel.cursor(0, 0).load(Ordering::Acquire), 1);
    assert_eq!(sink.events[1], Event::Fault);
}

#[test]
fn corrupt_cursor_is_neither_modulo_repaired_nor_acknowledged() {
    for (read, write) in [(256, 0), (0, 256), (u32::MAX, u32::MAX)] {
        let memory = Memory::new(FirmwareCompat::V12_3);
        let channel = memory.get(RxChannel::Event);
        channel.cursor(0, 0).store(read, Ordering::Release);
        channel.cursor(0, 0x20).store(write, Ordering::Release);
        let mut sink = Sink::default();
        assert_eq!(
            RxService::new(FirmwareCompat::V12_3).pump(&memory, &mut sink, 1),
            Err(Error::CorruptCursor {
                channel: RxChannel::Event,
                subchannel: 0,
                read,
                write
            })
        );
        assert_eq!(channel.cursor(0, 0).load(Ordering::Acquire), read);
        assert!(sink.events.is_empty());
    }
}

#[test]
fn grow_requests_and_channel_errors_are_reported_without_completing_slots() {
    let compat = FirmwareCompat::V13_5;
    let memory = Memory::new(compat);
    let mut bytes = [0; 56];
    put(&mut bytes, 0, 7);
    put(&mut bytes, 4, 1);
    put(&mut bytes, 8, 3);
    put(&mut bytes, 12, 5);
    memory.push(RxChannel::Event, 0, 0, &bytes, compat);
    let mut service = RxService::new(compat);
    let mut sink = Sink::default();
    let grow = service.pump(&memory, &mut sink, 1).unwrap();
    assert_eq!(grow.growth_requests, 1);
    assert!(!grow.recovery_required);
    put(&mut bytes, 0, 8);
    put(&mut bytes, 16, 0x500);
    memory.push(RxChannel::Event, 0, 1, &bytes, compat);
    assert!(
        service
            .pump(&memory, &mut sink, 1)
            .unwrap()
            .recovery_required
    );
    assert!(sink.slots.is_empty());
    assert_eq!(
        sink.events,
        vec![
            Event::GrowTvb {
                vm_slot: 1,
                buffer_slot: 3,
                counter: 5
            },
            Event::ChannelError {
                error_type: 1,
                pipe_type: 3,
                event_slot: 5,
                event_value: 0x500
            }
        ]
    );
}

#[test]
fn firmware_log_uses_level_partition_and_is_processed_before_ack() {
    let compat = FirmwareCompat::V13_5;
    let memory = Memory::new(compat);
    for level in 0..6 {
        let mut record = [0; 56];
        put(&mut record, 0, 2);
        put64(&mut record, 8, 255);
        let mut payload = [0; 0xd8];
        put(&mut payload, 0, 3);
        put(&mut payload, 4, level as u32 + 900);
        put64(&mut payload, 8, 0x1234_5678_9000 + level as u64);
        payload[16..19].copy_from_slice(&[b'A' + level as u8, 0xff, 0]);
        memory.log_write((level * 256 + 255) * 0xd8, &payload);
        memory.push(RxChannel::FwLog, level, 0, &record, compat);
    }
    struct BeforeAck<'a> {
        memory: &'a Memory,
        count: usize,
    }
    impl RxSink for BeforeAck<'_> {
        fn log(&mut self, record: LogRecord<'_>) {
            assert_eq!(
                self.memory
                    .get(RxChannel::FwLog)
                    .cursor(record.level as usize, 0)
                    .load(Ordering::Acquire),
                0
            );
            assert_eq!(record.text.len(), 2);
            assert_eq!(record.text.get(0), Some(b'A' + record.level));
            assert_eq!(record.text.get(1), Some(0xff));
            assert_eq!(record.sequence, 900 + u32::from(record.level));
            assert_eq!(record.timestamp, 0x1234_5678_9000 + u64::from(record.level));
            self.count += 1;
        }
    }
    let mut sink = BeforeAck {
        memory: &memory,
        count: 0,
    };
    let report = RxService::new(compat).pump(&memory, &mut sink, 6).unwrap();
    assert_eq!(sink.count, 6);
    assert_eq!(report.consumed, 6);
    assert!(!report.pending);
}

#[test]
fn bad_log_records_are_bounded_and_do_not_poison_later_records() {
    let compat = FirmwareCompat::V13_5;
    let memory = Memory::new(compat);
    let mut record = [0; 56];
    memory.push(RxChannel::FwLog, 0, 0, &record, compat);
    put(&mut record, 0, 2);
    put64(&mut record, 8, u64::MAX);
    memory.push(RxChannel::FwLog, 0, 1, &record, compat);
    put64(&mut record, 8, 0);
    memory.push(RxChannel::FwLog, 0, 2, &record, compat);
    put64(&mut record, 8, 1);
    memory.push(RxChannel::FwLog, 0, 3, &record, compat);
    let mut payload = [b'x'; 0xd8];
    put(&mut payload, 0, 3);
    memory.log_write(0xd8, &payload);
    let mut sink = Sink::default();
    let report = RxService::new(compat).pump(&memory, &mut sink, 4).unwrap();
    assert_eq!(
        sink.errors,
        vec![
            (0, LogError::MessageType(0)),
            (0, LogError::Index(u64::MAX)),
            (0, LogError::PayloadType(0)),
            (0, LogError::MissingTerminator)
        ]
    );
    assert_eq!(report.consumed, 4);
    assert!(!report.pending);
}

#[test]
fn stats_preserve_both_record_sizes_and_unknown_tags_are_not_cast() {
    for compat in [FirmwareCompat::V12_3, FirmwareCompat::V13_5] {
        let memory = Memory::new(compat);
        let size = ChannelKind::Stats.layout(compat).item_size;
        let mut record = [0; 64];
        put(&mut record, 0, 0xe);
        memory.push(RxChannel::Stats, 0, 0, &record[..size], compat);
        put(&mut record, 0, 0xf);
        memory.push(RxChannel::Stats, 0, 1, &record[..size], compat);
        let mut sink = Sink::default();
        RxService::new(compat).pump(&memory, &mut sink, 2).unwrap();
        assert_eq!(sink.stats, vec![(0xe, size)]);
        assert_eq!(sink.unknown, vec![(RxChannel::Stats, 0, 0xf)]);
    }
}

#[test]
fn ktrace_unaligned_packed_u64_fields_keep_exact_offsets() {
    let compat = FirmwareCompat::V13_5;
    let memory = Memory::new(compat);
    let mut record = [0; 56];
    put(&mut record, 0, 5);
    put64(&mut record, 4, 0x0123_4567_89ab_cdef);
    for i in 0..4 {
        put64(&mut record, 12 + i * 8, 0x100_0000_0000 + i as u64);
    }
    record[44] = 0x0c;
    record[45] = 1;
    record[47] = 5;
    put64(&mut record, 48, u64::MAX);
    memory.push(RxChannel::KTrace, 0, 0, &record, compat);
    let mut sink = Sink::default();
    RxService::new(compat).pump(&memory, &mut sink, 1).unwrap();
    assert_eq!(
        sink.traces,
        vec![TraceRecord {
            timestamp: 0x0123_4567_89ab_cdef,
            args: [
                0x100_0000_0000,
                0x100_0000_0001,
                0x100_0000_0002,
                0x100_0000_0003
            ],
            code: 0x0c,
            channel: 1,
            thread: 5,
            unknown_flag: u64::MAX
        }]
    );
}

#[test]
fn ktrace_uses_512_slot_wrap_instead_of_event_ring_wrap() {
    let compat = FirmwareCompat::V12_3;
    let memory = Memory::new(compat);
    let channel = memory.get(RxChannel::KTrace);
    channel.cursor(0, 0).store(511, Ordering::Release);
    let mut record = [0; 56];
    put(&mut record, 0, 5);
    memory.push(RxChannel::KTrace, 0, 511, &record, compat);
    let mut sink = Sink::default();
    let report = RxService::new(compat).pump(&memory, &mut sink, 1).unwrap();
    assert_eq!(report.consumed, 1);
    assert!(!report.pending);
    assert_eq!(channel.cursor(0, 0).load(Ordering::Acquire), 0);
    assert_eq!(sink.traces.len(), 1);
}

#[test]
fn firmware_that_keeps_publishing_cannot_exceed_the_worker_budget() {
    let compat = FirmwareCompat::V13_5;
    let memory = Memory::new(compat);
    let mut record = [0; 56];
    put(&mut record, 0, 1);
    memory.push(RxChannel::Event, 0, 0, &record, compat);
    struct Publishing<'a> {
        memory: &'a Memory,
        count: usize,
    }
    impl RxSink for Publishing<'_> {
        fn event(&mut self, _: Event) {
            self.count += 1;
            let mut record = [0; 56];
            put(&mut record, 0, 1);
            self.memory.push(
                RxChannel::Event,
                0,
                self.count,
                &record,
                FirmwareCompat::V13_5,
            );
        }
    }
    let mut sink = Publishing {
        memory: &memory,
        count: 0,
    };
    let mut service = RxService::new(compat);
    let report = service.pump(&memory, &mut sink, 17).unwrap();
    assert_eq!(report.consumed, 17);
    assert_eq!(sink.count, 17);
    assert!(report.pending);
    assert_eq!(
        memory
            .get(RxChannel::Event)
            .cursor(0, 0)
            .load(Ordering::Acquire),
        17
    );
}

#[test]
fn region_validation_checks_overflow_bounds_and_atomic_alignment() {
    assert!(matches!(
        unsafe { Region::from_raw_parts(core::ptr::null_mut(), 8) },
        Err(Error::InvalidRegion)
    ));
    assert!(matches!(
        unsafe { Region::from_raw_parts(usize::MAX as *mut u8, 2) },
        Err(Error::InvalidRegion)
    ));
    let bytes = [AtomicU32::new(0), AtomicU32::new(0)];
    let region = unsafe { Region::from_raw_parts(bytes.as_ptr().cast_mut().cast(), 8) }.unwrap();
    assert_eq!(region.atomic(1).err(), Some(Error::UnalignedState));
    assert_eq!(region.atomic(5).err(), Some(Error::InvalidRegion));
    assert_eq!(region.read(usize::MAX, &mut [0]), Err(Error::InvalidRegion));
    assert!(region.read(8, &mut []).is_ok());
}

#[test]
fn truncated_backing_fails_before_record_callback_or_cursor_update() {
    struct Truncated(Memory);
    impl RxMemory for Truncated {
        fn channel(&self, channel: RxChannel) -> Result<ChannelMemory<'_>, Error> {
            let mut result = self.0.channel(channel)?;
            if channel == RxChannel::Event {
                result.ring.length -= 1;
            }
            Ok(result)
        }
        fn log_payload(&self) -> Result<Region<'_>, Error> {
            self.0.log_payload()
        }
    }
    let memory = Truncated(Memory::new(FirmwareCompat::V13_5));
    memory
        .0
        .push(RxChannel::Event, 0, 0, &[0; 56], FirmwareCompat::V13_5);
    let mut sink = Sink::default();
    assert_eq!(
        RxService::new(FirmwareCompat::V13_5).pump(&memory, &mut sink, 1),
        Err(Error::InvalidRegion)
    );
    assert!(sink.events.is_empty());
    assert_eq!(
        memory
            .0
            .get(RxChannel::Event)
            .cursor(0, 0)
            .load(Ordering::Acquire),
        0
    );
}
