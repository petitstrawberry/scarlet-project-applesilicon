// SPDX-License-Identifier: GPL-2.0-only OR MIT
//! Allocation-free M1/G13 programmable triangle-list PPP and VDM packets.
//!
//! Layout/bitfield authority: Mesa 335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb,
//! src/asahi/genxml/cmdbuf.xml, agx_pack_header.h (__gen_to_groups),
//! src/asahi/lib/agx_ppp.h (record order), src/asahi/libagx/libagx_dgc.h
//! (agx_vdm_draw), gallium/drivers/asahi/agx_state.c (viewport and raster state),
//! and src/asahi/lib/agx_helpers.h (fragment face 2). These hardware packets
//! are separate from AsahiLinux 94fb23346d522edf53722357c426a3e58030beea's
//! firmware RunVertex/RunFragment work records.
//!
//! Supported: actual caller-compiled VS/FS, position + FP32 color varyings,
//! one viewport, single-sample triangle lists, RT0 replace, no depth/stencil,
//! culling, textures, samplers, indexed/indirect draws or tessellation. No
//! shader substitution, compilation, image fill, allocation or hardware access.
//! Pipelines/coefficient tables and all GPU addresses are trusted kernel-built
//! resident objects. This is NOT the native userspace validation boundary.
use crate::{Error, GpuRange};

pub const PPP_SIZE: usize = 140;
pub const SCISSOR_SIZE: usize = 16;
pub const PPP_ALIGNMENT: u64 = 4;
pub const VDM_ALIGNMENT: u64 = 4;
/// Mesa agx_state.c:3801-3805 reserves this much mapped padding beyond the
/// final VDM/link packet for GPU overreads. It is not part of used stream size.
pub const VDM_OVERREAD_SIZE: usize = 0x800;
pub const MAX_DRAWS: usize = 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct StreamFlags {
    /// Emit Mesa's four-byte USC cache-invalidation barrier at pass start.
    pub begin: bool,
    /// Emit STREAM_TERMINATE only for the last chunk of this render pass.
    pub end: bool,
}
impl StreamFlags {
    pub const COMPLETE: Self = Self {
        begin: true,
        end: true,
    };
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Requirements {
    /// Used command bytes. Caller separately reserves GPU stream-overread space.
    pub vdm: usize,
    pub ppp: usize,
    pub scissor: usize,
}
/// One complete state update followed by N nonindexed, single-instance draws.
/// Concatenate chunks with distinct PPP/scissor storage to change programs or
/// raster state in the SAME pass. Clear/load is selected once by RunFragment;
/// these packets never reset the tilebuffer or publish another render job.
pub fn requirements(draw_count: usize, flags: StreamFlags) -> Result<Requirements, Error> {
    if draw_count == 0 || draw_count > MAX_DRAWS {
        return Err(Error::InvalidValue);
    }
    Ok(Requirements {
        // PPP_STATE(8), VDM_STATE(24), INDEX_LIST(16 each), optional 4/32.
        // The barrier is FOUR bytes. Do not add arbitrary zero-word padding:
        // zero decodes as a PPP_STATE packet, not as a NOP.
        vdm: 32 + 16 * draw_count + usize::from(flags.begin) * 4 + usize::from(flags.end) * 32,
        ppp: PPP_SIZE,
        scissor: SCISSOR_SIZE,
    })
}
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct Resources {
    /// Compiler push_count in half-registers, not packed groups. 0..=512.
    pub uniform_register_count: u16,
    /// Compiler nr_preamble_gprs. 0..=256; ABI1 callers normally require zero.
    pub preshader_register_count: u16,
}
impl Resources {
    pub fn word(self) -> Result<u32, Error> {
        if self.uniform_register_count > 512 || self.preshader_register_count > 256 {
            return Err(Error::InvalidValue);
        }
        // Mesa groups(): zero clamps to ONE group; the full group count is
        // encoded as zero. No textures => groups(0,8,5)=1; sampler enum zero.
        Ok((groups(self.uniform_register_count, 64, 8) << 1)
            | (1 << 4)
            | (groups(self.preshader_register_count, 16, 16) << 12))
    }
}
fn groups(count: u16, size: u16, limit: u16) -> u32 {
    let groups = count.div_ceil(size).max(1);
    if groups == limit {
        0
    } else {
        u32::from(groups)
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ShaderState {
    /// USC-window-relative 64-byte-aligned pipeline offset. Unlike background
    /// programs this MUST NOT include the RT0 binding flag `| 4`.
    pub pipeline: u32,
    pub resources: Resources,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Varyings {
    /// One packed VDM_STATE_VERTEX_OUTPUTS word, not two words.
    pub vertex_outputs: u32,
    /// Compiler UVS output select OR linked FS output select.
    pub output_select: u32,
    pub output_size: u32,
    /// Packed smooth[7:0], flat[15:8], linear[23:16] counts from actual linker.
    pub counts_32: u32,
    pub counts_16: u32,
    /// USC-window-relative offset of actual CF header + binding table.
    pub cf_bindings: u32,
    /// Binding record count, NOT the number of color components. Perspective
    /// interpolation also needs an implicit W binding (slot 0, linear).
    pub cf_binding_count: u8,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    /// IEEE-754 bits in hardware order: translateX, scaleX, translateY, scaleY,
    /// translateZ, scaleZ. The encoder performs no floating-point arithmetic.
    pub bits: [u32; 6],
}
impl Viewport {
    /// Full positive-height viewport with WebGPU/D3D [0,1] clip depth.
    /// Use explicit bits for a Y-flipped viewport or subrectangle.
    pub fn full_frame(width: u32, height: u32) -> Result<Self, Error> {
        if width == 0 || height == 0 || width > 16384 || height > 16384 {
            return Err(Error::InvalidValue);
        }
        let x = half_integer_bits(width);
        let y = half_integer_bits(height);
        Ok(Self {
            bits: [x, x, y, y, 0, 0x3f80_0000],
        })
    }
}
fn half_integer_bits(n: u32) -> u32 {
    // Exact for supported dimensions: normalize integer n and subtract one
    // from its exponent, producing n/2 without touching the CPU FP registers.
    let e = 31 - n.leading_zeros();
    ((e + 126) << 23) | ((n << (23 - e)) & 0x7f_ffff)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scissor {
    pub min_x: u16,
    pub min_y: u16,
    /// Exclusive upper pixel bounds, as in Mesa SCISSOR and region clipping.
    pub max_x: u16,
    pub max_y: u16,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Draw {
    pub first_vertex: u32,
    pub vertex_count: u32,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EncodeInfo {
    /// Kernel-assigned full lower-half GPU VA of Storage.ppp.
    pub ppp_gpu: u64,
    pub vertex: ShaderState,
    pub fragment: ShaderState,
    pub varyings: Varyings,
    /// Actual linked FS word. This subset accepts opaque/no-discard state
    /// (0x200, including XML's required unknown bit 9) only.
    pub fragment_control: u32,
    pub viewport: Viewport,
    pub scissor: Scissor,
    /// Index in RunFragment's ISP_SCISSOR_BASE array; Storage.scissor must be
    /// precisely that resident record. Depth-bias index is zero/disabled.
    pub scissor_index: u16,
    pub front_face_ccw: bool,
    pub flags: StreamFlags,
}
pub struct Storage<'a> {
    pub vdm: &'a mut [u8],
    pub ppp: &'a mut [u8],
    pub scissor: &'a mut [u8],
}
fn validate(info: EncodeInfo, draws: &[Draw]) -> Result<(), Error> {
    GpuRange {
        address: info.ppp_gpu,
        length: PPP_SIZE,
    }
    .validate(PPP_ALIGNMENT)?;
    if info.ppp_gpu >= 1 << 39
        || info.vertex.pipeline & 63 != 0
        || info.fragment.pipeline & 63 != 0
        || info.fragment_control != 0x200
    {
        return Err(Error::InvalidValue);
    }
    info.vertex.resources.word()?;
    info.fragment.resources.word()?;
    let v = info.varyings;
    let outputs = v.vertex_outputs & 0xff;
    if v.vertex_outputs >> 16 != 0 || outputs < 4 || (v.vertex_outputs >> 8) != outputs
        || v.output_size != outputs
        // No point size, layers, viewport index or clip distances in this ABI.
        || v.output_select & !((1 << 16) | (1 << 21) | (1 << 22)) != 0
        || v.counts_32 >> 24 != 0 || v.counts_16 != 0
        || v.cf_binding_count > 127 || v.cf_bindings & 3 != 0
        || (v.output_select & (1 << 16) != 0) != (v.cf_binding_count != 0)
        || (v.cf_binding_count == 0 && v.cf_bindings != 0)
        || u64::from(v.cf_bindings) + 4 * (u64::from(v.cf_binding_count) + 1) > 1 << 32
    {
        return Err(Error::InvalidValue);
    }
    let varying_count =
        (v.counts_32 & 0xff) + ((v.counts_32 >> 8) & 0xff) + ((v.counts_32 >> 16) & 0xff);
    if varying_count > outputs - 4 {
        return Err(Error::InvalidValue);
    }
    if info
        .viewport
        .bits
        .iter()
        .any(|b| b & 0x7f80_0000 == 0x7f80_0000)
        || info.viewport.bits[1] & 0x7fff_ffff == 0
        || info.viewport.bits[3] & 0x7fff_ffff == 0
    {
        return Err(Error::InvalidValue);
    }
    let s = info.scissor;
    if s.min_x >= s.max_x || s.min_y >= s.max_y || s.max_x > 16384 || s.max_y > 16384 {
        return Err(Error::InvalidValue);
    }
    for draw in draws {
        if draw.vertex_count == 0 || draw.first_vertex.checked_add(draw.vertex_count).is_none() {
            return Err(Error::InvalidValue);
        }
    }
    Ok(())
}
fn put(out: &mut [u8], offset: usize, word: u32) {
    out[offset..offset + 4].copy_from_slice(&word.to_le_bytes());
}
fn push(out: &mut [u8], offset: &mut usize, word: u32) {
    put(out, *offset, word);
    *offset += 4;
}
/// Encode only into supplied backing, touching exactly requirements() bytes.
/// Every checked failure occurs BEFORE the first output write. No CPU pointer
/// casts/alignment assumptions, shader payload copies, allocation or MMIO occur.
///
/// Caller validates compiled shader semantics/resource ownership, USC window
/// offsets and CF table contents at the native boundary. Retain immutable code,
/// pipelines, PPP/scissors and VDM plus image/queue owners through the actual
/// vertex AND fragment retirement and cache/TLB requirements. The GPU mappings
/// must match these kernel-assigned addresses; mutable aliases, hot rewrites of
/// in-flight records and user-chosen GPU addresses are forbidden by that owner.
/// All output is published with caller's cache/coherency/permission contracts.
pub fn encode(out: Storage<'_>, info: EncodeInfo, draws: &[Draw]) -> Result<Requirements, Error> {
    let req = requirements(draws.len(), info.flags)?;
    if out.vdm.len() < req.vdm || out.ppp.len() < req.ppp || out.scissor.len() < req.scissor {
        return Err(Error::BufferTooSmall);
    }
    validate(info, draws)?;
    let vertex_resources = info.vertex.resources.word()?;
    let fragment_resources = info.fragment.resources.word()?;
    let v = info.varyings;
    let s = info.scissor;
    let mut p = 0;
    // cmdbuf.xml PPP_HEADER bits, pushed in agx_ppp_update_size() field order.
    push(out.ppp, &mut p, 0x1fef_0dff);
    push(out.ppp, &mut p, 0x0001_0200); // fragment_control: required bit + scissor
    push(out.ppp, &mut p, info.fragment_control);
    for _ in 0..2 {
        // front then back, both no depth/stencil
        push(out.ppp, &mut p, 0x0720_0f00); // ALWAYS, depth write off, line width 1
        push(out.ppp, &mut p, 0x07e0_0000); // UNCHANGED conservative depth, triangle
        push(out.ppp, &mut p, 0x0e00_ffff); // stencil ALWAYS/KEEP, masks ff
    }
    push(out.ppp, &mut p, u32::from(info.scissor_index));
    push(
        out.ppp,
        &mut p,
        (u32::from(s.max_x).div_ceil(32) - 1) | (u32::from(s.min_x / 32) << 16) | (1 << 31),
    );
    push(
        out.ppp,
        &mut p,
        (u32::from(s.max_y).div_ceil(32) - 1) | (u32::from(s.min_y / 32) << 16),
    );
    push(out.ppp, &mut p, 0); // viewport_control
    for bits in info.viewport.bits {
        push(out.ppp, &mut p, bits);
    }
    push(out.ppp, &mut p, 0x2edb_e6ff); // Mesa's 1e-10f W clamp
    push(out.ppp, &mut p, v.output_select);
    push(out.ppp, &mut p, v.counts_32);
    push(out.ppp, &mut p, v.counts_16);
    push(
        out.ppp,
        &mut p,
        (3 << 7) | (1 << 10) | (u32::from(info.front_face_ccw) << 16),
    );
    push(out.ppp, &mut p, 1 << 5); // cull2 clamp W, no primitive-ID generation
    push(
        out.ppp,
        &mut p,
        fragment_resources | (u32::from(v.cf_binding_count) << 16),
    );
    push(out.ppp, &mut p, info.fragment.pipeline);
    push(out.ppp, &mut p, v.cf_bindings);
    push(out.ppp, &mut p, 0); // FS word3: no textures
    push(out.ppp, &mut p, 0); // occlusion_query disabled
    push(out.ppp, &mut p, 0); // occlusion_query2
    push(out.ppp, &mut p, 0); // output_unknown
    push(out.ppp, &mut p, v.output_size);
    push(out.ppp, &mut p, 0);
    push(out.ppp, &mut p, 0); // varying2
    debug_assert_eq!(p, req.ppp);
    put(
        out.scissor,
        0,
        u32::from(s.max_x) | (u32::from(s.min_x) << 16),
    );
    put(
        out.scissor,
        4,
        u32::from(s.max_y) | (u32::from(s.min_y) << 16),
    );
    put(out.scissor, 8, 0);
    put(out.scissor, 12, 0x3f80_0000);
    let mut d = 0;
    if info.flags.begin {
        push(out.vdm, &mut d, 0x2000_0008);
    }
    push(
        out.vdm,
        &mut d,
        (info.ppp_gpu >> 32) as u32 | ((PPP_SIZE as u32 / 4) << 8),
    );
    push(out.vdm, &mut d, info.ppp_gpu as u32);
    push(out.vdm, &mut d, 0x4000_002e);
    push(out.vdm, &mut d, vertex_resources);
    push(out.vdm, &mut d, info.vertex.pipeline);
    push(out.vdm, &mut d, v.vertex_outputs);
    push(out.vdm, &mut d, 2); // VDM flat shading vertex 2, no discard/primitive ID
    push(out.vdm, &mut d, 0); // ONLY the specified VDM_STATE length pad
    for draw in draws {
        push(out.vdm, &mut d, 0x61c0_0600); // triangle list, count+instances+start
        push(out.vdm, &mut d, draw.vertex_count);
        push(out.vdm, &mut d, 1);
        push(out.vdm, &mut d, draw.first_vertex);
    }
    if info.flags.end {
        push(out.vdm, &mut d, 0xc000_0000);
        for _ in 0..7 {
            push(out.vdm, &mut d, 0);
        }
    }
    debug_assert_eq!(d, req.vdm);
    Ok(req)
}
