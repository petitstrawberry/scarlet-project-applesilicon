// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! M1 single-layer, single-sample BGRA8 render-pass work commands. Actual
//! background/EOT USC programs and VDM control streams must come from an AGX
//! compiler. This builds firmware jobs, not shaders or a substitute renderer.
use crate::{
    Error, Firmware, GpuRange, Le64, address,
    compute::Submission,
    microsequence::{self, Attachment, RenderPointers},
};
use core::mem::{offset_of, size_of};

pub const VERTEX_PREEMPT_SIZE: usize = 0x7e0;
pub const AUX_FB_SIZE: usize = 0x8000;

#[derive(Clone, Copy, Debug)]
pub struct Program {
    pub rsrc_spec: u32,
    pub usc: u32,
}
impl Program {
    fn validate(self) -> Result<(), Error> {
        // This is a USC pipeline offset with hardware flags, not an absolute
        // shader address. The caller owns the complete 4GiB USC window.
        if self.usc == 0 || self.usc & 3 != 0 {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }
}
#[derive(Clone, Copy, Debug)]
pub struct Bgra8Pass {
    pub width: u32,
    pub height: u32,
    pub usc_base: u64,
    pub background: Program,
    pub eot: Program,
    pub partial_background: Program,
    pub partial_eot: Program,
    pub scissor_array: u64,
    pub depth_bias_array: u64,
    pub merge_upper_x_bits: u32,
    pub merge_upper_y_bits: u32,
    pub process_empty_tiles: bool,
    pub samplers: u64,
    pub sampler_count: u32,
}
impl Bgra8Pass {
    pub fn tiling(self) -> Result<Tiling, Error> {
        for p in [
            self.background,
            self.eot,
            self.partial_background,
            self.partial_eot,
        ] {
            p.validate()?;
        }
        GpuRange {
            address: self.usc_base,
            length: 1usize << 32,
        }
        .validate(1 << 32)?;
        if self.usc_base >= 1 << 39 {
            return Err(Error::InvalidAddress);
        }
        for p in [self.scissor_array, self.depth_bias_array] {
            address(p, 4)?;
        }
        if self.sampler_count == u32::MAX {
            return Err(Error::InvalidValue);
        }
        if self.sampler_count != 0 || self.samplers != 0 {
            address(self.samplers, 8)?;
        }
        // Positive finite IEEE-754 f32. The Mesa/user encoder computes these;
        // the kernel does no floating point arithmetic or payload conversion.
        for b in [self.merge_upper_x_bits, self.merge_upper_y_bits] {
            if b == 0 || b >> 31 != 0 || b & 0x7f80_0000 == 0x7f80_0000 {
                return Err(Error::InvalidValue);
            }
        }
        Tiling::new(self.width, self.height)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Tiling {
    pub width: u32,
    pub height: u32,
    pub tiles_x: u32,
    pub tiles_y: u32,
    pub macro_x: u32,
    pub macro_y: u32,
    pub rgn_size: u32,
    pub tilemap_size: usize,
    pub tpc_size: usize,
    pub min_tvb_blocks: usize,
}
impl Tiling {
    pub fn new(width: u32, height: u32) -> Result<Self, Error> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(Error::InvalidValue);
        }
        let tiles_x = width.div_ceil(32);
        let tiles_y = height.div_ceil(32);
        let macro_x = (tiles_x.div_ceil(4) + 3) & !3;
        let macro_y = (tiles_y.div_ceil(4) + 3) & !3;
        let per_macro = macro_x * macro_y;
        let rgn_size = (5 * per_macro).div_ceil(4);
        Ok(Self {
            width,
            height,
            tiles_x,
            tiles_y,
            macro_x,
            macro_y,
            rgn_size,
            tilemap_size: (4 * rgn_size * 16) as usize,
            tpc_size: (8 * per_macro * 16) as usize,
            min_tvb_blocks: ((tiles_x * tiles_y).div_ceil(128) as usize + 7) & !7,
        })
    }
    pub const fn tile_count(self) -> u32 {
        self.tiles_x * self.tiles_y
    }
    pub const fn tile_counts(self) -> u32 {
        ((self.tiles_y - 1) << 12) | (self.tiles_x - 1)
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Scene {
    pub buffer: u64,
    pub scene: u64,
    pub slot: u32,
    pub kernel_buffer: GpuRange,
    pub tilemap: GpuRange,
    pub heapmeta: GpuRange,
    pub preemption: GpuRange,
    pub tpc: GpuRange,
    pub aux_fb: GpuRange,
    pub timestamps: GpuRange,
    /// Read from GPU identification; M1 may have fused-off cores.
    pub core_mask: u32,
}
impl Scene {
    fn validate(self, t: Tiling) -> Result<(), Error> {
        address(self.buffer, 4)?;
        address(self.scene, 4)?;
        for (r, min, align) in [
            (self.kernel_buffer, 0x40, 4),
            (self.tilemap, t.tilemap_size, 64),
            (self.heapmeta, 0x200, 64),
            (self.preemption, VERTEX_PREEMPT_SIZE, 64),
            (self.tpc, t.tpc_size, 64),
            (self.aux_fb, AUX_FB_SIZE, 64),
            (self.timestamps, 32, 8),
        ] {
            r.validate(align)?;
            if r.length < min {
                return Err(Error::InvalidValue);
            }
        }
        for r in [
            self.tilemap,
            self.heapmeta,
            self.preemption,
            self.tpc,
            self.aux_fb,
        ] {
            if r.address >= 1 << 39 {
                return Err(Error::InvalidAddress);
            }
        }
        if self.slot >= 127 || self.core_mask == 0 || self.core_mask & !0xff != 0 {
            return Err(Error::InvalidValue);
        }
        Ok(())
    }
}

pub const fn fragment_job_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => size_of::<crate::raw123::RunFragment>(),
        Firmware::V13_5 => size_of::<crate::raw135::RunFragment>(),
    }
}
pub const fn vertex_job_size(f: Firmware) -> usize {
    match f {
        Firmware::V12_3 => size_of::<crate::raw123::RunVertex>(),
        Firmware::V13_5 => size_of::<crate::raw135::RunVertex>(),
    }
}

fn check(
    out: &[u8],
    micro: &[u8],
    f: Firmware,
    s: Submission,
    pass: Bgra8Pass,
    scene: Scene,
    job_size: usize,
    micro_size: usize,
) -> Result<Tiling, Error> {
    s.validate(f, job_size, micro_size)?;
    let t = pass.tiling()?;
    scene.validate(t)?;
    if out.len() < job_size || micro.len() < micro_size {
        return Err(Error::BufferTooSmall);
    }
    if out.as_ptr() as usize & 3 != 0 {
        return Err(Error::InvalidAddress);
    }
    Ok(t)
}

macro_rules! common {
    ($j:ident,$s:ident,$p:ident,$scene:ident,$timestamp:expr) => {
        $j.notifier = Le64::new($s.notifier);
        $j.vm_slot = $s.event.vm_slot;
        $j.buffer = Le64::new($scene.buffer);
        $j.scene = Le64::new($scene.scene);
        $j.unk_buffer_buf = Le64::new($scene.kernel_buffer.address);
        $j.microsequence = Le64::new($s.microsequence);
        $j.encoder_params.unk_mask = u32::MAX;
        $j.encoder_params.sampler_array = Le64::new($p.samplers);
        $j.encoder_params.sampler_count = $p.sampler_count;
        $j.encoder_params.sampler_max = $p.sampler_count + 1;
        $j.meta.stamp = Le64::new($s.stamp);
        $j.meta.fw_stamp = Le64::new($s.event.fw_stamp);
        $j.meta.stamp_value = $s.event.value.value();
        $j.meta.stamp_slot = $s.event_slot;
        $j.meta.flush_stamps = u32::from($s.flush_stamps);
        $j.meta.uuid = $s.event.uuid;
        $j.meta.event_seq = $s.event.sequence as u32;
        $j.timestamp_pointers.start_addr = Le64::new($timestamp);
        $j.timestamp_pointers.end_addr = Le64::new($timestamp + 8);
        $j.client_sequence = $s.client_sequence;
    };
}
macro_rules! counter {
    (raw123,$j:ident,$s:ident) => {};
    (raw135,$j:ident,$s:ident) => {
        $j.counter = Le64::new($s.event.counter);
    };
}
macro_rules! aux {
    (raw123,$p:expr) => {};
    (raw135,$p:expr) => {
        $p.unk3 = Le64::new(0x100000);
    };
}

/// Encode fragment Start/Wait/Finalize/Retire plus its work command directly in
/// resident storage. BGRA8-only, no depth, one layer/sample, all 32x32 uTiles.
/// The fragment queue needs a barrier waiting on the matching vertex event.
/// Programs must implement the requested clear/load/store and partial reload.
#[allow(clippy::too_many_arguments)]
pub fn encode_fragment(
    out: &mut [u8],
    micro: &mut [u8],
    f: Firmware,
    s: Submission,
    pass: Bgra8Pass,
    scene: Scene,
    attachments: &[Attachment],
) -> Result<(), Error> {
    let t = check(
        out,
        micro,
        f,
        s,
        pass,
        scene,
        fragment_job_size(f),
        microsequence::fragment_size(f),
    )?;
    macro_rules! encode {
        ($raw:ident) => {{
            use crate::$raw::RunFragment;
            let ptr = RenderPointers {
                job: s.job,
                params1: s.job + offset_of!(RunFragment, job_params1) as u64,
                params2: s.job + offset_of!(RunFragment, job_params2) as u64,
                buffer: scene.buffer,
                scene: scene.scene,
                buffer_slot: scene.slot,
                unknown: s.job + offset_of!(RunFragment, unk_pointee) as u64,
                job_buffer: s.job + offset_of!(RunFragment, unk_buf_0) as u64,
                flag: s.job + offset_of!(RunFragment, unk_758_flag) as u64,
                busy: s.job + offset_of!(RunFragment, busy_flag) as u64,
                overflow: s.job + offset_of!(RunFragment, tvb_overflow_count) as u64,
            };
            microsequence::encode_fragment(micro, f, s.event, ptr, attachments)?;
            out[..size_of::<RunFragment>()].fill(0);
            // SAFETY: only integer fields/arrays, checked size/alignment; the caller
            // must exclude firmware access until all encoding/cleaning completes.
            let j = unsafe { &mut *out.as_mut_ptr().cast::<RunFragment>() };
            j.tag = 1;
            counter!($raw, j, s);
            common!(j, s, pass, scene, scene.timestamps.address + 16);
            j.microsequence_size = microsequence::fragment_size(f) as u32;
            j.tvb_tilemap = Le64::new(scene.tilemap.address);
            j.ppp_multisamplectl = Le64::new(0x88);
            // Mesa aligns BGRA8 tilebuffer samples to 8 bytes (not the 4-byte BO pixel).
            j.samples = 1;
            j.tiles_per_mtile_y = t.macro_y as u16;
            j.tiles_per_mtile_x = t.macro_x as u16;
            j.isp_merge_upper_x = pass.merge_upper_x_bits;
            j.isp_merge_upper_y = pass.merge_upper_y_bits;
            j.tile_count = Le64::new(t.tile_count() as u64);
            let config = 0x280 | if pass.process_empty_tiles { 0x10000 } else { 0 };
            let p = &mut j.job_params1;
            p.utile_config = 0xa000;
            p.bg.rsrc_spec = Le64::new(pass.background.rsrc_spec as u64);
            p.bg.address = Le64::new(pass.background.usc as u64);
            p.ppp_multisamplectl = Le64::new(0x88);
            p.isp_scissor_base = Le64::new(pass.scissor_array);
            p.isp_dbias_base = Le64::new(pass.depth_bias_array);
            p.aux_fb_info.isp_ctl = 0xc000;
            p.aux_fb_info.width = pass.width;
            p.aux_fb_info.height = pass.height;
            aux!($raw, p.aux_fb_info);
            p.isp_zls_pixels = Le64::new(((pass.height - 1) << 15 | pass.width - 1) as u64);
            p.tvb_tilemap = Le64::new(scene.tilemap.address);
            p.tvb_layermeta = Le64::new(scene.heapmeta.address + 0x200);
            p.mtile_stride_dwords = Le64::new((4 * t.rgn_size as u64) << 24);
            p.tvb_heapmeta = Le64::new(scene.heapmeta.address);
            p.tile_config = Le64::new(config);
            p.aux_fb = Le64::new(scene.aux_fb.address);
            p.usc_exec_base_isp = Le64::new(pass.usc_base);
            p.unk_140 = Le64::new(0x8c60);
            p.unk_158 = Le64::new(0x1c);
            let p = &mut j.job_params2;
            p.eot_rsrc_spec = pass.eot.rsrc_spec;
            p.eot_usc = pass.eot.usc;
            p.isp_merge_upper_x = pass.merge_upper_x_bits;
            p.isp_merge_upper_y = pass.merge_upper_y_bits;
            p.utiles_per_mtile_y = t.macro_y as u16;
            p.utiles_per_mtile_x = t.macro_x as u16;
            p.tile_counts = t.tile_counts();
            p.tib_blocks = 4;
            p.isp_bgobjdepth = 0x3f800000;
            // Mesa's no-depth/stencil BGOBJVALS is 0x300. G13's main-load
            // record additionally sets 0x400 (Asahi queue/render.rs:442-444).
            p.isp_bgobjvals = 0x700;
            p.unk_3c = 1;
            let p = &mut j.job_params3;
            p.isp_dbias_base.ptr = Le64::new(pass.depth_bias_array);
            p.isp_scissor_base.ptr = Le64::new(pass.scissor_array);
            p.unk_partial_bg.rsrc_spec = Le64::new(pass.partial_background.rsrc_spec as u64);
            p.unk_partial_bg.address = Le64::new(pass.partial_background.usc as u64);
            p.partial_bg = p.unk_partial_bg;
            p.tib_blocks = 4;
            p.aux_fb_info.isp_ctl = 0xc000;
            p.aux_fb_info.width = pass.width;
            p.aux_fb_info.height = pass.height;
            aux!($raw, p.aux_fb_info);
            p.tile_config = Le64::new(config);
            p.unk_partial_eot.rsrc_spec = pass.partial_eot.rsrc_spec;
            p.unk_partial_eot.address = pass.partial_eot.usc;
            p.partial_eot = p.unk_partial_eot;
            p.isp_bgobjdepth = 0x3f800000;
            p.isp_bgobjvals = 0x300;
            p.sample_size = 8;
            p.isp_zls_pixels = Le64::new(((pass.height - 1) << 15 | pass.width - 1) as u64);
            j.process_empty_tiles = u32::from(pass.process_empty_tiles);
            j.no_clear_pipeline_textures = 1;
            j.unk_buf_10 = Le64::new(1);
        }};
    }
    match f {
        Firmware::V12_3 => encode!(raw123),
        Firmware::V13_5 => encode!(raw135),
    };
    Ok(())
}

/// Encode G13 tiler/vertex work for the same single-layer BGRA8 scene. The VDM
/// stream is real GPU control data supplied by the compiler; an empty clear
/// pass still needs a valid VDM stream terminating in STREAM_TERMINATE.
#[allow(clippy::too_many_arguments)]
pub fn encode_vertex(
    out: &mut [u8],
    micro: &mut [u8],
    f: Firmware,
    s: Submission,
    pass: Bgra8Pass,
    scene: Scene,
    vdm: GpuRange,
    fragment_slot: u32,
    fragment_value: crate::Stamp,
    attachments: &[Attachment],
) -> Result<(), Error> {
    let t = check(
        out,
        micro,
        f,
        s,
        pass,
        scene,
        vertex_job_size(f),
        microsequence::vertex_size(f),
    )?;
    vdm.validate(4)?;
    if fragment_slot >= 128 {
        return Err(Error::InvalidValue);
    }
    macro_rules! encode {
        ($raw:ident) => {{
            use crate::$raw::RunVertex;
            let ptr = RenderPointers {
                job: s.job,
                params1: s.job + offset_of!(RunVertex, job_params1) as u64,
                params2: s.job + offset_of!(RunVertex, tiling_params) as u64,
                buffer: scene.buffer,
                scene: scene.scene,
                buffer_slot: scene.slot,
                unknown: s.job + offset_of!(RunVertex, unk_pointee) as u64,
                job_buffer: s.job + offset_of!(RunVertex, unk_buf_0) as u64,
                flag: 0,
                busy: 0,
                overflow: 0,
            };
            microsequence::encode_vertex(micro, f, s.event, ptr, attachments, false)?;
            out[..size_of::<RunVertex>()].fill(0);
            // SAFETY: integer/array layout, validated output size and alignment.
            let j = unsafe { &mut *out.as_mut_ptr().cast::<RunVertex>() };
            j.tag = 0;
            counter!($raw, j, s);
            common!(j, s, pass, scene, scene.timestamps.address);
            j.buffer_slot = scene.slot;
            j.microsequence_size = microsequence::vertex_size(f) as u32;
            let p = &mut j.job_params1;
            p.unk_0 = Le64::new(0x200);
            p.unk_8 = 0x1e3ce508;
            p.unk_c = 0x1e3ce508;
            p.tvb_tilemap = Le64::new(scene.tilemap.address);
            p.tpc = Le64::new(scene.tpc.address);
            p.tvb_heapmeta = Le64::new(scene.heapmeta.address | 0x8000_0000_0000_0000);
            p.iogpu_unk_54 = Le64::new(0x3a0012006b0003);
            p.iogpu_unk_56 = Le64::new(1);
            p.utile_config = 0xa000;
            p.ppp_multisamplectl = Le64::new(0x88);
            p.tvb_layermeta = Le64::new(scene.heapmeta.address + 0x200);
            p.core_mask = [scene.core_mask, 0];
            p.preempt_buf1 = Le64::new(scene.preemption.address);
            p.preempt_buf2 = Le64::new(scene.preemption.address + 0x540);
            p.unk_80 = Le64::new(1);
            p.preempt_buf3 = Le64::new((scene.preemption.address + 0x7c0) | 0x4_0000_0000_0000);
            p.vdm_ctrl_stream_base = Le64::new(vdm.address);
            p.tiling_control = 0xa041;
            p.usc_exec_base_ta = Le64::new(pass.usc_base);
            p.unk_f0 = Le64::new(0x1c);
            p.unk_f8 = Le64::new(0x8c60);
            p.unk_118 = 0x1c;
            let p = &mut j.tiling_params;
            p.rgn_size = t.rgn_size;
            p.unk_4 = 0x88;
            p.ppp_ctrl = 0x203;
            p.x_max = (pass.width - 1) as u16;
            p.y_max = (pass.height - 1) as u16;
            p.te_screen = t.tile_counts();
            p.te_mtile1 = t.macro_x * 3 | ((t.macro_x * 2) << 9) | (t.macro_x << 18);
            p.te_mtile2 = t.macro_y * 3 | ((t.macro_y * 2) << 9) | (t.macro_y << 18);
            p.tiles_per_mtile = t.macro_x * t.macro_y;
            p.tpc_stride = 2 * t.macro_x * t.macro_y;
            p.unk_24 = 0x100;
            p.unk_28 = 0x8000;
            j.tpc = Le64::new(scene.tpc.address);
            j.tpc_size = Le64::new(t.tpc_size as u64);
            j.fragment_stamp_slot = fragment_slot;
            j.fragment_stamp_value = fragment_value.value();
            j.job_params2.preempt_buf1 = Le64::new(scene.preemption.address);
        }};
    }
    match f {
        Firmware::V12_3 => encode!(raw123),
        Firmware::V13_5 => encode!(raw135),
    };
    Ok(())
}
