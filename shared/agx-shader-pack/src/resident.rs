// SPDX-License-Identifier: MIT
// Packet layouts: Mesa 335d5698 src/asahi/genxml/cmdbuf.xml (Copyright
// 2021-2025 Alyssa Rosenzweig; 2023-2025 Valve Corporation). See NOTICE.
//! Fixed one-target BGRA8 pipelines written directly into resident memory.
//! All GPU addresses are live lower-half user-VM addresses, never host pointers.
//! The caller owns mappings, executable permissions, cache maintenance and GPU
//! synchronization. Do not rewrite memory still being read by the GPU.
use crate::{BG_CLEAR, BG_LOAD, EOT_STORE, Kind, Program};

pub const RESIDENT_SIZE: usize = 0x400;
pub const RESIDENT_ALIGNMENT: u64 = 0x100;
pub const CODE_OFFSETS: [usize; 3] = [0, 0x80, 0x100];
pub const PIPELINE_OFFSETS: [usize; 3] = [0x180, 0x1c0, 0x200];
pub const TEXTURE_OFFSET: usize = 0x240;
pub const SAMPLER_OFFSET: usize = 0x280;
pub const CLEAR_COLOR_OFFSET: usize = 0x2c0;
pub const PBE_OFFSET: usize = 0x300;
pub const TEXTURE_SIZE: usize = 24;
pub const PBE_SIZE: usize = 24;
pub const SAMPLER_SIZE: usize = 8;
const USER_LIMIT: u64 = 1 << 39;
const WINDOW_SIZE: u64 = 1 << 32;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    BufferTooSmall,
    InvalidAddress,
    OutsideShaderWindow,
    InvalidImage,
    InvalidDimension,
    ImageTooSmall,
    Overlap,
    InvalidColor,
    UnsupportedShader,
}

/// m1n1 e132477a, proxyclient/m1n1/agx/render.py:485: TAN_60 = 1.732051.
/// Python divides this binary64 literal before packing the result as binary32.
pub const MERGE_TAN_60_F64_BITS: u64 = 0x3ffb_b67b_1c00_10c7;

/// m1n1's ISP_MERGE_UPPER value, with no floating-point instructions or helper
/// library. The supported image range always yields a normal binary32 number.
/// Do not pre-round TAN_60 to f32: that changes 1790 dimensions in this range.
pub fn merge_upper_bits(dimension: u32) -> Result<u32, Error> {
    if dimension == 0 || dimension > 16384 {
        return Err(Error::InvalidDimension);
    }
    let mantissa = (1u64 << 52) | (MERGE_TAN_60_F64_BITS & ((1u64 << 52) - 1));
    Ok(divide_merge_mantissa(mantissa, dimension))
}

// Input is a positive significand with 52 fractional bits and exponent zero.
// Keep the quotient and remainder of one integer division. At least 39 quotient
// bits remain, so we can round to 24 significant bits without u128 or softfloat.
fn divide_merge_mantissa(mantissa: u64, dimension: u32) -> u32 {
    let divisor = u64::from(dimension);
    let quotient = mantissa / divisor;
    let remainder = mantissa - quotient * divisor;
    let significant_bits = 64 - quotient.leading_zeros();
    let discard = significant_bits - 24;
    let mut significand = quotient >> discard;
    let fraction = quotient & ((1u64 << discard) - 1);
    let halfway = 1u64 << (discard - 1);
    if fraction > halfway || (fraction == halfway && (remainder != 0 || significand & 1 != 0)) {
        significand += 1;
    }
    let mut exponent = 127 + significant_bits - 53;
    if significand == 1 << 24 {
        significand >>= 1;
        exponent += 1;
    }
    (exponent << 23) | (significand as u32 & 0x7f_ffff)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LinearBgra8 {
    pub gpu_va: u64,
    pub width: u32,
    pub height: u32,
    pub byte_pitch: u32,
    /// Capacity of the image allocation, including any AIL layer padding.
    pub byte_len: u64,
}
impl LinearBgra8 {
    /// AIL's single-layer size, rounded up to its 128-byte cache line.
    pub fn required_len(self) -> Result<u64, Error> {
        if self.width == 0
            || self.width > 16384
            || self.height == 0
            || self.height > 16384
            || self.byte_pitch < self.width * 4
            || self.byte_pitch & 15 != 0
            || self.byte_pitch > 1 << 21
        {
            return Err(Error::InvalidImage);
        }
        Ok((u64::from(self.byte_pitch) * u64::from(self.height) + 127) & !127)
    }
    pub fn validate(self) -> Result<(), Error> {
        let required = self.required_len()?;
        user_range(self.gpu_va, self.byte_len, 16)?;
        if self.byte_len < required {
            return Err(Error::ImageTooSmall);
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    /// Aligned base of the dedicated 4-GiB USC window.
    pub usc_base: u64,
    pub resident_gpu: u64,
    pub image: LinearBgra8,
    /// IEEE-754 bits of logical RGBA floats, independent of BGRA memory order.
    /// Finite out-of-range colours are clamped by the GPU UNORM conversion.
    pub clear_rgba_bits: [u32; 4],
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Pipeline {
    /// Window-relative 64-byte-aligned pipeline address OR'd with RT0 flag 4.
    pub usc: u32,
    /// Mesa COUNTS packed into the firmware graphics program resource word.
    pub rsrc_spec: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Resident {
    pub clear: Pipeline,
    pub load: Pipeline,
    pub eot: Pipeline,
    pub texture_gpu: u64,
    pub sampler_gpu: u64,
    pub pbe_gpu: u64,
    pub clear_color_gpu: u64,
    pub image_required_len: u64,
}

/// Explicit relocations for the lower-level pipeline encoder. Only the binding
/// addresses used by the selected Kind must be nonzero. Code and pipelines
/// must both be within usc_base's dedicated 4-GiB window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PipelineAddresses {
    pub usc_base: u64,
    pub code_gpu: u64,
    pub pipeline_gpu: u64,
    pub clear_gpu: u64,
    pub texture_gpu: u64,
    pub sampler_gpu: u64,
    pub pbe_gpu: u64,
}

pub const fn pipeline_size(kind: Kind) -> usize {
    match kind {
        Kind::BackgroundLoad => 32,
        _ => 24,
    }
}

fn user_range(start: u64, len: u64, alignment: u64) -> Result<(), Error> {
    if start == 0
        || start & (alignment - 1) != 0
        || len == 0
        || start.checked_add(len).is_none_or(|end| end > USER_LIMIT)
    {
        return Err(Error::InvalidAddress);
    }
    Ok(())
}
fn window_offset(base: u64, gpu: u64, size: u64, alignment: u64) -> Result<u32, Error> {
    user_range(base, WINDOW_SIZE, WINDOW_SIZE)?;
    user_range(gpu, size, alignment)?;
    let offset = gpu.checked_sub(base).ok_or(Error::OutsideShaderWindow)?;
    if offset.checked_add(size).is_none_or(|end| end > WINDOW_SIZE) {
        return Err(Error::OutsideShaderWindow);
    }
    u32::try_from(offset).map_err(|_| Error::OutsideShaderWindow)
}
fn color_valid(bits: [u32; 4]) -> Result<(), Error> {
    if bits.iter().any(|b| b & 0x7f80_0000 == 0x7f80_0000) {
        return Err(Error::InvalidColor);
    }
    Ok(())
}
fn put32(out: &mut [u8], offset: usize, value: u32) {
    out[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
}
fn put64(out: &mut [u8], offset: usize, value: u64) {
    out[offset..offset + 8].copy_from_slice(&value.to_le_bytes());
}
fn texture_write(out: &mut [u8], image: LinearBgra8) {
    // 2D / linear / R8G8B8A8 channels / UNORM; logical RGBA -> BGRA.
    put64(
        out,
        0,
        2 | (0x28 << 6)
            | (2 << 16)
            | (1 << 19)
            | (3 << 25)
            | (u64::from(image.width - 1) << 28)
            | (u64::from(image.height - 1) << 42),
    );
    put64(
        out,
        8,
        ((image.gpu_va >> 4) << 2) | (u64::from((image.byte_pitch - 16) >> 4) << 46),
    );
    put64(out, 16, 0);
}
fn pbe_write(out: &mut [u8], image: LinearBgra8) {
    put64(
        out,
        0,
        2 | (0x28 << 6)
            | (2 << 16)
            | (1 << 18)
            | (3 << 22)
            | (u64::from(image.width - 1) << 24)
            | (u64::from(image.height - 1) << 38),
    );
    put64(
        out,
        8,
        (image.gpu_va >> 4) | (u64::from(image.byte_pitch - 4) << 40),
    );
    put64(out, 16, 0);
}
fn sampler_write(out: &mut [u8]) {
    // Mesa clamps +inf maximum LOD to 14.0 (six fractional bits).
    // magnify linear, minify nearest, no mip filter, clamp edges, compare ALWAYS.
    put64(out, 0, (0x380 << 10) | (1 << 23) | (1 << 38) | (6 << 39));
}
pub fn encode_texture(out: &mut [u8], image: LinearBgra8) -> Result<(), Error> {
    if out.len() < TEXTURE_SIZE {
        return Err(Error::BufferTooSmall);
    }
    image.validate()?;
    texture_write(out, image);
    Ok(())
}
pub fn encode_pbe(out: &mut [u8], image: LinearBgra8) -> Result<(), Error> {
    if out.len() < PBE_SIZE {
        return Err(Error::BufferTooSmall);
    }
    image.validate()?;
    pbe_write(out, image);
    Ok(())
}
pub fn encode_sampler(out: &mut [u8]) -> Result<(), Error> {
    if out.len() < SAMPLER_SIZE {
        return Err(Error::BufferTooSmall);
    }
    sampler_write(out);
    Ok(())
}

// Mesa __gen_to_groups: zero clamps to one group; zero encoding means all.
fn groups(value: u32, group_size: u32, bits: u32) -> u32 {
    let count = value.div_ceil(group_size).max(1);
    if count == 1 << bits { 0 } else { count }
}
fn shader(kind: Kind) -> &'static Program {
    match kind {
        Kind::BackgroundClear => &BG_CLEAR,
        Kind::BackgroundLoad => &BG_LOAD,
        Kind::EndOfTileStore => &EOT_STORE,
    }
}
#[derive(Clone, Copy)]
struct PipelinePlan {
    result: Pipeline,
    code: u32,
    gprs: u16,
}
fn pipeline_plan(kind: Kind, a: PipelineAddresses) -> Result<PipelinePlan, Error> {
    let p = shader(kind);
    let m = p.metadata;
    // Only this reviewed pack is supported; future compiler features need their
    // own bindings/preamble implementation rather than silently being omitted.
    let expected_push = if kind == Kind::BackgroundClear { 12 } else { 0 };
    if !p.validate()
        || m.has_preamble
        || m.gprs > 256
        || m.preamble_gprs != 0
        || m.push_count != expected_push
        || m.reserved_preamble != expected_push
        || m.main_offset & 127 != 0
    {
        return Err(Error::UnsupportedShader);
    }
    let code = window_offset(a.usc_base, a.code_gpu, u64::from(m.binary_size), 128)?;
    let pipeline = window_offset(a.usc_base, a.pipeline_gpu, 64, 64)?;
    match kind {
        Kind::BackgroundClear => user_range(a.clear_gpu, 16, 4)?,
        Kind::BackgroundLoad => {
            user_range(a.texture_gpu, TEXTURE_SIZE as u64, 64)?;
            user_range(a.sampler_gpu, SAMPLER_SIZE as u64, 64)?;
        }
        Kind::EndOfTileStore => user_range(a.pbe_gpu, PBE_SIZE as u64, 256)?,
    }
    let counts = (groups(u32::from(m.push_count), 64, 3) << 1)
        | (groups(u32::from(kind != Kind::BackgroundClear), 8, 5) << 4)
        | (u32::from(kind == Kind::BackgroundLoad) << 9)
        | (groups(u32::from(m.preamble_gprs), 16, 4) << 12)
        | if kind != Kind::EndOfTileStore {
            0xffff_0000
        } else {
            0
        };
    Ok(PipelinePlan {
        result: Pipeline {
            usc: pipeline | 4,
            rsrc_spec: counts,
        },
        code: code + m.main_offset,
        gprs: m.gprs,
    })
}
fn pipeline_write(out: &mut [u8], kind: Kind, a: PipelineAddresses, plan: PipelinePlan) {
    let mut cursor = 0;
    match kind {
        Kind::BackgroundClear => {
            put64(
                out,
                cursor,
                0x1d | (4 << 8) | (8 << 20) | ((a.clear_gpu >> 2) << 26),
            );
            cursor += 8;
        }
        Kind::BackgroundLoad => {
            put64(out, cursor, 0xdd | (1 << 20) | ((a.texture_gpu >> 3) << 27));
            put64(
                out,
                cursor + 8,
                0x9d | (1 << 20) | ((a.sampler_gpu >> 3) << 27),
            );
            cursor += 16;
        }
        Kind::EndOfTileStore => {
            put64(out, cursor, 0xdd | (1 << 20) | ((a.pbe_gpu >> 3) << 27));
            cursor += 8;
        }
    }
    // 32x32 / one sample / stride 8B / 8192B threadgroup allocation.
    put32(
        out,
        cursor,
        0x4d | (1 << 8) | (0x2f << 10) | (1 << 20) | (32 << 24),
    );
    cursor += 4;
    out[cursor] = 0x0d;
    out[cursor + 1] = 0;
    put32(out, cursor + 2, plan.code);
    cursor += 6;
    put32(
        out,
        cursor,
        0x8d | (groups(u32::from(plan.gprs), 8, 5) << 8),
    );
    cursor += 4;
    out[cursor] = 0x88;
    out[cursor + 1] = 0;
}

/// All checks precede the first write. Leaves trailing bytes unchanged.
pub fn encode_pipeline(
    out: &mut [u8],
    kind: Kind,
    a: PipelineAddresses,
) -> Result<Pipeline, Error> {
    if out.len() < pipeline_size(kind) {
        return Err(Error::BufferTooSmall);
    }
    let plan = pipeline_plan(kind, a)?;
    pipeline_write(out, kind, a, plan);
    Ok(plan.result)
}

fn color_write(out: &mut [u8], bits: [u32; 4]) {
    for (i, value) in bits.into_iter().enumerate() {
        put32(out, CLEAR_COLOR_OFFSET + i * 4, value);
    }
}
/// Per-clear update: writes only the 16-byte uniform, never shaders or pixels.
/// Caller must wait until the preceding GPU use of this uniform has completed.
pub fn set_clear_color(resident: &mut [u8], rgba_bits: [u32; 4]) -> Result<(), Error> {
    if resident.len() < RESIDENT_SIZE {
        return Err(Error::BufferTooSmall);
    }
    color_valid(rgba_bits)?;
    color_write(resident, rgba_bits);
    Ok(())
}

/// Byte ranges modified by rebind_target, for the caller's cache publication.
/// Cache operations may round these ranges to the CPU's cache-line boundaries.
pub const REBIND_RANGES: [(usize, usize); 3] = [
    (TEXTURE_OFFSET, TEXTURE_SIZE),
    (CLEAR_COLOR_OFFSET, 16),
    (PBE_OFFSET, PBE_SIZE),
];

/// Retarget an already initialized, unchanged-address resident shader slab.
/// Returns AIL's required padded image capacity. All checks precede any write.
/// Only texture/PBE descriptors and the clear uniform change; no shader, USC,
/// sampler, scissor, pixel data or trailing storage is touched or copied.
///
/// Caller must establish BOTH previous vertex and fragment retirement plus any
/// required firmware cache/TLB retirement before mutating these shared bytes.
/// The next job must use the new image dimensions, pitch, target owner/scissor,
/// and merge values, and retain that owner through completion. Publish these
/// descriptor/uniform writes before publishing the next workqueue entries.
/// This function neither rearms queues nor resets firmware-owned memory.
pub fn rebind_target(out: &mut [u8], config: Config) -> Result<u64, Error> {
    if out.len() < RESIDENT_SIZE {
        return Err(Error::BufferTooSmall);
    }
    window_offset(
        config.usc_base,
        config.resident_gpu,
        RESIDENT_SIZE as u64,
        RESIDENT_ALIGNMENT,
    )?;
    config.image.validate()?;
    let required = config.image.required_len()?;
    color_valid(config.clear_rgba_bits)?;
    if config.resident_gpu < config.image.gpu_va + config.image.byte_len
        && config.image.gpu_va < config.resident_gpu + RESIDENT_SIZE as u64
    {
        return Err(Error::Overlap);
    }
    texture_write(&mut out[TEXTURE_OFFSET..], config.image);
    pbe_write(&mut out[PBE_OFFSET..], config.image);
    color_write(out, config.clear_rgba_bits);
    Ok(required)
}

/// Cold-boot initialization: copies only the three small shader binaries once;
/// descriptors, pipelines and uniforms are encoded into caller resident bytes.
/// No heap allocation, command staging buffer, image read/write or pixel copy.
/// On error, the entire caller buffer is unchanged.
pub fn initialize(out: &mut [u8], config: Config) -> Result<Resident, Error> {
    if out.len() < RESIDENT_SIZE {
        return Err(Error::BufferTooSmall);
    }
    window_offset(
        config.usc_base,
        config.resident_gpu,
        RESIDENT_SIZE as u64,
        RESIDENT_ALIGNMENT,
    )?;
    config.image.validate()?;
    let image_required_len = config.image.required_len()?;
    color_valid(config.clear_rgba_bits)?;
    if config.resident_gpu < config.image.gpu_va + config.image.byte_len
        && config.image.gpu_va < config.resident_gpu + RESIDENT_SIZE as u64
    {
        return Err(Error::Overlap);
    }
    let addresses = |index: usize| PipelineAddresses {
        usc_base: config.usc_base,
        code_gpu: config.resident_gpu + CODE_OFFSETS[index] as u64,
        pipeline_gpu: config.resident_gpu + PIPELINE_OFFSETS[index] as u64,
        clear_gpu: config.resident_gpu + CLEAR_COLOR_OFFSET as u64,
        texture_gpu: config.resident_gpu + TEXTURE_OFFSET as u64,
        sampler_gpu: config.resident_gpu + SAMPLER_OFFSET as u64,
        pbe_gpu: config.resident_gpu + PBE_OFFSET as u64,
    };
    let a = [addresses(0), addresses(1), addresses(2)];
    let kinds = [
        Kind::BackgroundClear,
        Kind::BackgroundLoad,
        Kind::EndOfTileStore,
    ];
    let plans = [
        pipeline_plan(kinds[0], a[0])?,
        pipeline_plan(kinds[1], a[1])?,
        pipeline_plan(kinds[2], a[2])?,
    ];
    for kind in kinds {
        if shader(kind).code.len() > 128 {
            return Err(Error::UnsupportedShader);
        }
    }
    out[..RESIDENT_SIZE].fill(0);
    for index in 0..3 {
        let p = shader(kinds[index]);
        let offset = CODE_OFFSETS[index];
        out[offset..offset + p.code.len()].copy_from_slice(p.code);
        pipeline_write(
            &mut out[PIPELINE_OFFSETS[index]..],
            kinds[index],
            a[index],
            plans[index],
        );
    }
    texture_write(&mut out[TEXTURE_OFFSET..], config.image);
    sampler_write(&mut out[SAMPLER_OFFSET..]);
    pbe_write(&mut out[PBE_OFFSET..], config.image);
    color_write(out, config.clear_rgba_bits);
    Ok(Resident {
        clear: plans[0].result,
        load: plans[1].result,
        eot: plans[2].result,
        texture_gpu: a[0].texture_gpu,
        sampler_gpu: a[0].sampler_gpu,
        pbe_gpu: a[0].pbe_gpu,
        clear_color_gpu: a[0].clear_gpu,
        image_required_len,
    })
}

#[cfg(test)]
mod tests;
