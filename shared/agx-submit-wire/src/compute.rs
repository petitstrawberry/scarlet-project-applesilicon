// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! G13 compute work command. Control streams and USC programs are supplied by
//! the actual AGX compiler; this encoder never substitutes a CPU operation.
use crate::{
    Error, Firmware, GpuRange, Le64, address,
    microsequence::{self, Attachment, ComputePointers, Event},
};
use core::mem::{align_of, offset_of, size_of};

pub const PREEMPT_SIZE: usize = 0x7fa0;

#[derive(Clone, Copy, Debug)]
pub struct Submission {
    pub job: u64,
    pub microsequence: u64,
    pub notifier: u64,
    pub event: Event,
    pub stamp: u64,
    pub event_slot: u32,
    pub client_sequence: u8,
    pub flush_stamps: bool,
}
impl Submission {
    pub fn validate(self, f: Firmware, job_size: usize, micro_size: usize) -> Result<(), Error> {
        GpuRange {
            address: self.job,
            length: job_size,
        }
        .validate(4)?;
        GpuRange {
            address: self.microsequence,
            length: micro_size,
        }
        .validate(4)?;
        for a in [self.notifier, self.stamp] {
            address(a, 4)?;
        }
        self.event.validate(f)?;
        if self.event_slot >= 128 {
            return Err(Error::InvalidValue);
        }
        if f == Firmware::V13_5
            && self.notifier.checked_add(0xa8) != Some(self.event.notifier_buffer)
        {
            return Err(Error::InvalidValue);
        }
        let mask = (1u64 << 40) - 1;
        let j = self.job & mask;
        let m = self.microsequence & mask;
        if j < m + micro_size as u64 && m < j + job_size as u64 {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Resources {
    pub preemption: GpuRange,
    pub control_stream: GpuRange,
    /// USC exec base is a dedicated aligned 4GiB window in this VM.
    pub usc_base: u64,
    /// Two coherent AtomicU64 words. No timestamp micro-ops are emitted unless
    /// user timestamps are explicitly implemented; these are still retained.
    pub timestamps: u64,
    pub samplers: u64,
    pub sampler_count: u32,
}
impl Resources {
    fn validate(self) -> Result<(), Error> {
        self.preemption.validate(0x40)?;
        self.control_stream.validate(4)?;
        GpuRange {
            address: self.usc_base,
            length: 1usize << 32,
        }
        .validate(1 << 32)?;
        GpuRange {
            address: self.timestamps,
            length: 16,
        }
        .validate(8)?;
        if [
            self.usc_base,
            self.control_stream.address,
            self.preemption.address,
        ]
        .iter()
        .any(|v| *v >= 1 << 39)
        {
            return Err(Error::InvalidAddress);
        }
        if self.preemption.length < PREEMPT_SIZE
            || self.control_stream.length & 3 != 0
            || self.sampler_count == u32::MAX
        {
            return Err(Error::InvalidValue);
        }
        if self.sampler_count != 0 || self.samplers != 0 {
            address(self.samplers, 8)?;
        }
        Ok(())
    }
}

pub const fn job_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => size_of::<crate::raw123::RunCompute>(),
        Firmware::V13_5 => size_of::<crate::raw135::RunCompute>(),
    }
}

/// Preflight every fallible input before touching either output. Both slices
/// must point at CPU writable resident storage for the supplied GPU addresses.
/// No heap allocation, per-command staging array or resource data copy occurs.
pub fn encode(
    job: &mut [u8],
    micro: &mut [u8],
    f: Firmware,
    s: Submission,
    r: Resources,
    attachments: &[Attachment],
) -> Result<(), Error> {
    s.validate(f, job_size(f), microsequence::compute_size(f))?;
    r.validate()?;
    if job.len() < job_size(f) || micro.len() < microsequence::compute_size(f) {
        return Err(Error::BufferTooSmall);
    }
    if job.as_ptr() as usize & 3 != 0 {
        return Err(Error::InvalidAddress);
    }
    // Check attachment arithmetic before writing either record.
    if attachments.len() > 16 {
        return Err(Error::InvalidValue);
    }
    for a in attachments {
        a.range.validate(1)?;
        if a.range.length.div_ceil(128) > u32::MAX as usize {
            return Err(Error::InvalidValue);
        }
    }
    macro_rules! write_job {
        ($raw:ident) => {{
            use crate::$raw::{ComputeJobParameters1, ComputeJobParameters2, RunCompute};
            let p = ComputePointers {
                unknown: s.job + offset_of!(RunCompute, unk_pointee) as u64,
                params1: s.job + offset_of!(RunCompute, job_params1) as u64,
                params2: s.job + offset_of!(RunCompute, job_params2) as u64,
                flag: 0,
            };
            #[allow(unused_mut)]
            let mut p = p;
            modern_flag!($raw, p, s);
            // All pointers and bounded arithmetic were validated. Generate the
            // complete microsequence before the job can expose its address.
            microsequence::encode_compute(micro, f, s.event, p, attachments)?;
            job[..size_of::<RunCompute>()].fill(0);
            // SAFETY: RunCompute contains only integer/byte-array fields; all
            // bit patterns are valid. Buffer size/alignment checked above and
            // the &mut slice excludes other Rust access for this reference.
            let j = unsafe { &mut *job.as_mut_ptr().cast::<RunCompute>() };
            j.tag = 3;
            j.vm_slot = s.event.vm_slot;
            j.notifier = Le64::new(s.notifier);
            modern_counter!($raw, j, s);
            let params: &mut ComputeJobParameters1 = &mut j.job_params1;
            params.preempt_buf1 = Le64::new(r.preemption.address);
            params.cdm_ctrl_stream_base = Le64::new(r.control_stream.address);
            params.preempt_buf2 = Le64::new(r.preemption.address + 0x7f80);
            params.preempt_buf3 = Le64::new(r.preemption.address + 0x7f88);
            params.preempt_buf4 = Le64::new(r.preemption.address + 0x7f90);
            params.preempt_buf5 = Le64::new(r.preemption.address + 0x7f98);
            params.usc_exec_base_cp = Le64::new(r.usc_base);
            params.unk_38 = Le64::new(0x8c60);
            params.unk_58 = 1;
            j.microsequence = Le64::new(s.microsequence);
            j.microsequence_size = microsequence::compute_size(f) as u32;
            let params: &mut ComputeJobParameters2 = &mut j.job_params2;
            params.preempt_buf1 = Le64::new(r.preemption.address);
            params.cdm_ctrl_stream_end =
                Le64::new(r.control_stream.address + r.control_stream.length as u64);
            j.encoder_params.unk_mask = u32::MAX;
            j.encoder_params.sampler_array = Le64::new(r.samplers);
            j.encoder_params.sampler_count = r.sampler_count;
            j.encoder_params.sampler_max = r.sampler_count + 1;
            j.meta.stamp = Le64::new(s.stamp);
            j.meta.fw_stamp = Le64::new(s.event.fw_stamp);
            j.meta.stamp_value = s.event.value.value();
            j.meta.stamp_slot = s.event_slot;
            j.meta.flush_stamps = u32::from(s.flush_stamps);
            j.meta.uuid = s.event.uuid;
            j.meta.event_seq = s.event.sequence as u32;
            j.timestamp_pointers.start_addr = Le64::new(r.timestamps);
            j.timestamp_pointers.end_addr = Le64::new(r.timestamps + 8);
            j.client_sequence = s.client_sequence;
        }};
    }
    macro_rules! modern_flag {
        (raw123,$p:ident,$s:ident) => {};
        (raw135,$p:ident,$s:ident) => {
            $p.flag = $s.job + offset_of!(crate::raw135::RunCompute, unk_flag) as u64;
        };
    }
    macro_rules! modern_counter {
        (raw123,$j:ident,$s:ident) => {};
        (raw135,$j:ident,$s:ident) => {
            $j.counter = Le64::new($s.event.counter);
        };
    }
    match f {
        Firmware::V12_3 => write_job!(raw123),
        Firmware::V13_5 => write_job!(raw135),
    };
    Ok(())
}

const _: () = {
    assert!(align_of::<crate::raw135::RunCompute>() == 4);
};

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn pinned_layout() {
        assert_eq!(job_size(Firmware::V12_3), 0x2dc);
        assert_eq!(job_size(Firmware::V13_5), 0x31c);
        assert_eq!(offset_of!(crate::raw135::RunCompute, job_params1), 0x70);
        assert_eq!(offset_of!(crate::raw135::RunCompute, microsequence), 0x1f0);
        assert_eq!(offset_of!(crate::raw135::RunCompute, unk_flag), 0x305);
    }
    #[test]
    fn stamp_wrap() {
        let a = crate::Stamp::new(0xffff_ff00).unwrap();
        assert_eq!(a.next().value(), 0);
        assert!(a.reached_by(0));
        assert!(!crate::Stamp::new(0x100).unwrap().reached_by(0));
    }
}
