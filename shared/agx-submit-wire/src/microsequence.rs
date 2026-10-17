// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! G13 firmware interpreter programs, ported from Asahi fw/microseq.rs and
//! queue/{compute,render}.rs at 94fb23346d522edf53722357c426a3e58030beea.
//! Programs use Start -> WaitForIdle -> Finalize -> RetireStamp. Finalize's
//! restart branch is relative to the Finalize opcode, not the next opcode.
use crate::{Error, Firmware, GpuRange, Stamp, Writer, address};

#[derive(Clone, Copy, Debug)]
pub struct Event {
    pub queue: u64,
    pub stats: u64,
    pub vm_slot: u32,
    pub generation: u32,
    pub sequence: u64,
    pub uuid: u32,
    pub counter: u64,
    pub fw_stamp: u64,
    pub value: Stamp,
    /// FW 13.5 notifier.state.unk_buf (notifier + 0xa8).
    pub notifier_buffer: u64,
}
impl Event {
    pub fn validate(self, firmware: Firmware) -> Result<(), Error> {
        for p in [self.queue, self.stats, self.fw_stamp] {
            address(p, 4)?;
        }
        if self.vm_slot >= 64 {
            return Err(Error::InvalidValue);
        }
        if firmware == Firmware::V13_5 {
            address(self.notifier_buffer, 4)?;
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Attachment {
    pub range: GpuRange,
}
fn validate_attachments(attachments: &[Attachment]) -> Result<(), Error> {
    if attachments.len() > 16 {
        return Err(Error::InvalidValue);
    }
    for a in attachments {
        a.range.validate(1)?;
        if a.range.length.div_ceil(128) > u32::MAX as usize {
            return Err(Error::InvalidValue);
        }
    }
    Ok(())
}
fn write_attachments(w: &mut Writer<'_>, base: usize, attachments: &[Attachment]) {
    for (i, a) in attachments.iter().enumerate() {
        let p = base + i * 16;
        w.u64(p, a.range.address);
        w.u32(p + 8, a.range.length.div_ceil(128) as u32);
        // Same conservative settings as Asahi queue::build_attachments.
        w.u16(p + 12, 0x17);
        w.u16(p + 14, 1);
    }
    w.u32(base + 0x100, attachments.len() as u32);
}

#[derive(Clone, Copy, Debug)]
pub struct ComputePointers {
    pub unknown: u64,
    pub params1: u64,
    pub params2: u64,
    pub flag: u64,
}
pub const fn compute_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => 0x1c0,
        Firmware::V13_5 => 0x1f0,
    }
}
pub fn encode_compute(
    out: &mut [u8],
    f: Firmware,
    e: Event,
    p: ComputePointers,
    attachments: &[Attachment],
) -> Result<usize, Error> {
    e.validate(f)?;
    validate_attachments(attachments)?;
    for v in [p.unknown, p.params1, p.params2] {
        address(v, 4)?;
    }
    // U32 is deliberately unaligned in this firmware ABI.
    if f == Firmware::V13_5 {
        address(p.flag, 1)?;
    }
    let start_size = if f == Firmware::V13_5 { 0x16c } else { 0x154 };
    let final_base = start_size + 4;
    let mut w = Writer::zeroed(out, compute_size(f))?;
    w.u32(0, 0x29);
    w.u64(4, p.unknown);
    w.u64(12, p.params1);
    w.u64(0x14, e.stats);
    w.u64(0x1c, e.queue);
    w.u32(0x24, e.vm_slot);
    w.u32(0x28, 1);
    w.u32(0x2c, e.generation);
    w.u64(0x30, e.sequence);
    w.u64(0x3c, p.params2);
    w.u32(0x48, e.uuid);
    write_attachments(&mut w, 0x4c, attachments);
    if f == Firmware::V13_5 {
        w.u64(0x154, p.flag);
        w.u64(0x15c, e.counter);
        w.u64(0x164, e.notifier_buffer);
    }
    w.u32(start_size, 0x0080_0001); // WaitForIdle(Compute = (1 << 15) << 8)
    let b = final_base;
    let shift = if f == Firmware::V13_5 { 0 } else { 4 };
    w.u32(b, 0x2a);
    w.u64(b + 4, e.stats);
    w.u64(b + 12, e.queue);
    w.u32(b + 0x14, e.vm_slot);
    w.u64(b + 0x18 + shift, p.params2);
    w.u32(b + 0x24 + shift, e.uuid);
    w.u64(b + 0x28 + shift, e.fw_stamp);
    w.u32(b + 0x30 + shift, e.value.value());
    w.u32(b + 0x58 + shift, (0u32).wrapping_sub(b as u32));
    w.u32(b + 0x5c + shift, u32::from(!attachments.is_empty()));
    if f == Firmware::V13_5 {
        w.u64(b + 0x6d, p.flag);
    }
    w.u32(compute_size(f) - 4, 0x4000_0018);
    Ok(compute_size(f))
}

#[derive(Clone, Copy, Debug)]
pub struct RenderPointers {
    pub job: u64,
    pub params1: u64,
    pub params2: u64,
    pub buffer: u64,
    pub scene: u64,
    pub buffer_slot: u32,
    pub unknown: u64,
    pub job_buffer: u64,
    pub flag: u64,
    pub busy: u64,
    pub overflow: u64,
}
impl RenderPointers {
    fn validate(self) -> Result<(), Error> {
        for v in [
            self.job,
            self.params1,
            self.params2,
            self.buffer,
            self.scene,
            self.unknown,
            self.job_buffer,
            self.flag,
            self.busy,
            self.overflow,
        ] {
            address(v, 4)?;
        }
        // Firmware has 127 buffer-manager slots, including the reserved slot.
        if self.buffer_slot >= 127 {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }
}
pub const fn fragment_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => 0x238,
        Firmware::V13_5 => 0x268,
    }
}
pub fn encode_fragment(
    out: &mut [u8],
    f: Firmware,
    e: Event,
    p: RenderPointers,
    attachments: &[Attachment],
) -> Result<usize, Error> {
    e.validate(f)?;
    p.validate()?;
    validate_attachments(attachments)?;
    let modern = f == Firmware::V13_5;
    let start = if modern { 0x1ac } else { 0x194 };
    let b = start + 4;
    let mut w = Writer::zeroed(out, fragment_size(f))?;
    w.u32(0, 0x24);
    w.u64(4, p.params2);
    w.u64(12, p.params1);
    w.u64(0x14, p.scene);
    w.u64(0x1c, e.stats);
    w.u64(0x24, p.busy);
    w.u64(0x2c, p.overflow);
    w.u64(0x34, p.unknown);
    w.u64(0x3c, e.queue);
    w.u64(0x44, p.job);
    w.u32(0x4c, e.vm_slot);
    w.u32(0x50, 1);
    w.u32(0x54, e.generation);
    w.u32(0x58, p.buffer_slot);
    w.u64(0x60, e.sequence);
    w.u64(0x6c, p.flag);
    w.u64(0x74, p.job_buffer);
    let s = if modern { 8 } else { 0 };
    w.u32(0x88 + s, e.uuid);
    write_attachments(&mut w, 0x8c + s, attachments);
    if modern {
        w.u64(0x19c, e.counter);
        w.u64(0x1a4, e.notifier_buffer);
    }
    w.u32(start, 0x0001_0001); // WaitForIdle(Fragment)
    w.u32(b, 0x25);
    w.u32(b + 4, e.uuid);
    w.u64(b + 12, e.fw_stamp);
    w.u32(b + 0x14, e.value.value());
    w.u64(b + 0x1c, p.scene);
    w.u64(b + 0x24, p.buffer);
    w.u64(b + 0x2c, 1);
    w.u64(b + 0x34, e.stats);
    w.u64(b + 0x3c, p.unknown);
    w.u64(b + 0x44, p.busy);
    w.u64(b + 0x4c, e.queue);
    w.u64(b + 0x54, p.job);
    w.u32(b + 0x5c, e.vm_slot);
    w.u64(b + 0x64, p.flag);
    w.u32(b + 0x94 + s, (0u32).wrapping_sub(b as u32));
    w.u32(b + 0x98 + s, u32::from(!attachments.is_empty()));
    w.u32(fragment_size(f) - 4, 0x4000_0018);
    Ok(fragment_size(f))
}

pub const fn vertex_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => 0x1f8,
        Firmware::V13_5 => 0x218,
    }
}
/// For vertex work, params2 is the embedded TilingParameters address. The busy,
/// overflow and flag fields are unused by this pipe and need not be provided.
pub fn encode_vertex(
    out: &mut [u8],
    f: Firmware,
    e: Event,
    p: RenderPointers,
    attachments: &[Attachment],
    clustering: bool,
) -> Result<usize, Error> {
    e.validate(f)?;
    validate_attachments(attachments)?;
    for v in [
        p.params1,
        p.params2,
        p.buffer,
        p.scene,
        p.unknown,
        p.job_buffer,
    ] {
        address(v, 4)?;
    }
    if p.buffer_slot >= 127 {
        return Err(Error::InvalidValue);
    }
    let modern = f == Firmware::V13_5;
    let start = if modern { 0x18c } else { 0x17c };
    let b = start + 4;
    let mut w = Writer::zeroed(out, vertex_size(f))?;
    w.u32(0, 0x22);
    w.u64(4, p.params2);
    w.u64(12, p.params1);
    w.u64(0x14, p.buffer);
    w.u64(0x1c, p.scene);
    w.u64(0x24, e.stats);
    w.u64(0x2c, e.queue);
    w.u32(0x34, e.vm_slot);
    w.u32(0x38, 1);
    w.u32(0x3c, e.generation);
    w.u32(0x40, p.buffer_slot);
    w.u64(0x48, e.sequence);
    w.u64(0x54, p.unknown);
    w.u64(0x5c, p.job_buffer);
    w.u32(0x6c, e.uuid);
    write_attachments(&mut w, 0x70, attachments);
    if modern {
        w.u64(0x178, e.counter);
        w.u64(0x180, e.notifier_buffer);
        w.u32(0x188, u32::from(!clustering));
    }
    w.u32(start, 0x0000_0101); // WaitForIdle(Vertex)
    w.u32(b, 0x23);
    w.u64(b + 4, p.scene);
    w.u64(b + 12, p.buffer);
    w.u64(b + 0x14, e.stats);
    w.u64(b + 0x1c, e.queue);
    w.u32(b + 0x24, e.vm_slot);
    w.u64(b + 0x2c, p.unknown);
    w.u32(b + 0x38, e.uuid);
    w.u64(b + 0x3c, e.fw_stamp);
    w.u32(b + 0x44, e.value.value());
    w.u32(b + 0x6c, (0u32).wrapping_sub(b as u32));
    w.u32(b + 0x70, u32::from(!attachments.is_empty()));
    w.u32(vertex_size(f) - 4, 0x4000_0018);
    Ok(vertex_size(f))
}

pub fn encode_barrier(
    out: &mut [u8],
    fw_stamp: u64,
    wait: Stamp,
    wait_slot: u32,
    own: Stamp,
    uuid: u32,
) -> Result<(), Error> {
    address(fw_stamp, 4)?;
    if wait_slot >= 128 {
        return Err(Error::InvalidValue);
    }
    // Current pinned Asahi includes the zero G14X extension on all generations.
    let mut w = Writer::zeroed(out, 0x40)?;
    w.u32(0, 4);
    w.u64(4, fw_stamp);
    w.u32(12, wait.value());
    w.u32(16, wait_slot);
    w.u32(20, own.value());
    w.u32(24, uuid);
    Ok(())
}
