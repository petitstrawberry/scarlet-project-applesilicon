// Copyright 2021-2022 Alyssa Rosenzweig
// Copyright 2019 Collabora, Ltd.
// SPDX-License-Identifier: MIT
//
// BGRA8 specialization of Mesa AIL layout.c, layout.h and tiling.cc at
// 335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb. See LICENSE-MESA.

//! Single-level, single-layer, single-sample, uncompressed BGRA8 storage.
//!
//! These helpers describe explicit AIL modes, not a queried native image's
//! modifier. The owner must establish that its backing uses the chosen mode,
//! and must acquire CPU access/coherency before lending that backing here.
//! No allocation, staging buffer, device call or rendering is performed.

use sgfx_core::ir::TextureWrite;

use crate::{Extent2D, PixelRect};

/// AIL_PAGESIZE: backing/layer alignment for writable PBE images.
pub const PAGE_SIZE_BYTES: usize = 0x4000;
const CACHELINE_BYTES: usize = 0x80;
/// `ail_space_bits` supports fully twiddled tiles through 16384×16384.
pub const MAX_DIMENSION: u32 = 1 << 14;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Tiling {
    /// AIL_TILING_GPU: 64×64 BGRA8 tiles, with AIL's small-image POT rule.
    Gpu,
    /// AIL_TILING_TWIDDLED: POT allocation with square Morton tiles.
    Twiddled,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    DimensionLimit,
    Overflow,
    OutOfBounds,
    UnsupportedSubresource,
    StrideTooSmall,
    LinearBufferTooSmall,
    TiledBufferTooSmall,
}
impl core::fmt::Display for LayoutError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        write!(f, "AGX BGRA8 layout: {self:?}")
    }
}
impl core::error::Error for LayoutError {}

/// Immutable layout matching AIL with `writeable_image = true`, depth = 1,
/// levels = 1, samples = 1 and compression disabled. Storage includes padding;
/// padding is never implicitly initialized by an upload.
#[derive(Debug)]
pub struct Bgra8Layout {
    extent: Extent2D,
    tiling: Tiling,
    tile_side: u32,
    stride_pixels: u32,
    tiles_per_row: u32,
    level_size: usize,
    allocation_size: usize,
}

impl Bgra8Layout {
    pub fn new(extent: Extent2D, tiling: Tiling) -> Result<Self, LayoutError> {
        let width = extent.width();
        let height = extent.height();
        if width > MAX_DIMENSION || height > MAX_DIMENSION {
            return Err(LayoutError::DimensionLimit);
        }
        let pot_width = width.next_power_of_two();
        let pot_height = height.next_power_of_two();
        let (tile_side, stride_pixels, stored_pixels) = match tiling {
            Tiling::Gpu if width >= 64 && height >= 64 => (
                64,
                width,
                u64::from(width.div_ceil(64)) * u64::from(height.div_ceil(64)) * 64 * 64,
            ),
            Tiling::Gpu => (
                width.min(height).next_power_of_two(),
                width,
                u64::from(pot_width) * u64::from(pot_height),
            ),
            Tiling::Twiddled => (
                pot_width.min(pot_height),
                pot_width,
                u64::from(pot_width) * u64::from(pot_height),
            ),
        };
        let bytes = stored_pixels.checked_mul(4).ok_or(LayoutError::Overflow)?;
        let bytes = usize::try_from(bytes).map_err(|_| LayoutError::Overflow)?;
        let level_size = align(bytes, CACHELINE_BYTES)?;
        let allocation_size = align(level_size, PAGE_SIZE_BYTES)?;
        if allocation_size > isize::MAX as usize {
            return Err(LayoutError::Overflow);
        }
        Ok(Self {
            extent,
            tiling,
            tile_side,
            stride_pixels,
            tiles_per_row: stride_pixels.div_ceil(tile_side),
            level_size,
            allocation_size,
        })
    }

    pub const fn extent(&self) -> Extent2D {
        self.extent
    }
    pub const fn tiling(&self) -> Tiling {
        self.tiling
    }
    pub const fn tile_side_px(&self) -> u32 {
        self.tile_side
    }
    /// AIL stride_el[0], not a linear byte stride.
    pub const fn stride_pixels(&self) -> u32 {
        self.stride_pixels
    }
    /// Cacheline-aligned level end, before writable layer/page padding.
    pub const fn level_size_bytes(&self) -> usize {
        self.level_size
    }
    pub const fn allocation_size_bytes(&self) -> usize {
        self.allocation_size
    }

    /// Byte offset of a logical pixel, preserving BGRA channel byte order.
    pub fn pixel_offset_bytes(&self, x: u32, y: u32) -> Result<usize, LayoutError> {
        if x >= self.extent.width() || y >= self.extent.height() {
            return Err(LayoutError::OutOfBounds);
        }
        let side = self.tile_side;
        let tile = (y / side) * self.tiles_per_row + (x / side);
        let in_tile = spread(x % side) | (spread(y % side) << 1);
        Ok((tile as usize * side as usize * side as usize + in_tile as usize) * 4)
    }

    /// Validate a borrowed SGFX upload without touching backing or cloning data.
    /// Resource identity, BGRA8 format, native layout agreement and CPU access
    /// belong to the owner. Call for every command before executing a batch.
    pub fn preflight_write<'layout, 'data>(
        &'layout self,
        write: &TextureWrite<'data>,
    ) -> Result<UploadPlan<'layout, 'data>, LayoutError> {
        if write.mip_level() != 0 || write.array_layer() != 0 {
            return Err(LayoutError::UnsupportedSubresource);
        }
        let region = write.destination();
        let stride = write.bytes_per_row() as usize;
        let required = self.linear_span(region, stride)?;
        if write.data().len() < required {
            return Err(LayoutError::LinearBufferTooSmall);
        }
        Ok(UploadPlan {
            layout: self,
            source: write.data(),
            region,
            stride,
            required,
        })
    }

    /// Gather bytes directly into the caller's destination. Both spans are
    /// validated before any mutation. Row padding and trailing bytes survive.
    /// Completion/CPU visibility must already have been established by the owner.
    pub fn readback_into(
        &self,
        tiled: &[u8],
        region: PixelRect,
        destination: &mut [u8],
        destination_stride: u32,
    ) -> Result<(), LayoutError> {
        let stride = destination_stride as usize;
        let required = self.linear_span(region, stride)?;
        self.check_backing(tiled.len())?;
        if destination.len() < required {
            return Err(LayoutError::LinearBufferTooSmall);
        }
        self.visit(region, stride, |linear, tiled_offset| {
            destination[linear..linear + 4].copy_from_slice(&tiled[tiled_offset..tiled_offset + 4]);
        });
        Ok(())
    }

    fn linear_span(&self, region: PixelRect, stride: usize) -> Result<usize, LayoutError> {
        if !region.is_within(self.extent) {
            return Err(LayoutError::OutOfBounds);
        }
        let row_bytes = (region.width() as usize)
            .checked_mul(4)
            .ok_or(LayoutError::Overflow)?;
        if stride < row_bytes {
            return Err(LayoutError::StrideTooSmall);
        }
        (region.height() as usize - 1)
            .checked_mul(stride)
            .and_then(|value| value.checked_add(row_bytes))
            .ok_or(LayoutError::Overflow)
    }

    fn check_backing(&self, len: usize) -> Result<(), LayoutError> {
        if len < self.allocation_size {
            Err(LayoutError::TiledBufferTooSmall)
        } else {
            Ok(())
        }
    }

    // AIL memcpy_small's incremental Morton walk. Wrapping subtraction is
    // intentional: it increments only bits selected by the spaced mask.
    fn visit(&self, region: PixelRect, stride: usize, mut pixel: impl FnMut(usize, usize)) {
        let side = self.tile_side;
        let shift = side.trailing_zeros();
        let x_mask = spread(side - 1);
        let y_mask = x_mask << 1;
        let x_start = spread(region.x() & (side - 1));
        let mut y_spaced = spread(region.y() & (side - 1)) << 1;
        for row in 0..region.height() {
            let y = region.y() + row;
            let tile_row = (y >> shift) * self.tiles_per_row;
            let mut x_spaced = x_start;
            for column in 0..region.width() {
                let x = region.x() + column;
                let tile = tile_row + (x >> shift);
                let tiled = (tile as usize * side as usize * side as usize
                    + (x_spaced | y_spaced) as usize)
                    * 4;
                let linear = row as usize * stride + column as usize * 4;
                pixel(linear, tiled);
                x_spaced = x_spaced.wrapping_sub(x_mask) & x_mask;
            }
            y_spaced = y_spaced.wrapping_sub(y_mask) & y_mask;
        }
    }
}

/// Borrowed source and checked scalar upload state; no command/resource clone.
/// The plan cannot outlive the caller's original upload data or its layout.
#[derive(Debug)]
pub struct UploadPlan<'layout, 'data> {
    layout: &'layout Bgra8Layout,
    source: &'data [u8],
    region: PixelRect,
    stride: usize,
    required: usize,
}
impl<'data> UploadPlan<'_, 'data> {
    pub const fn source(&self) -> &'data [u8] {
        self.source
    }
    pub const fn region(&self) -> PixelRect {
        self.region
    }
    pub const fn required_source_bytes(&self) -> usize {
        self.required
    }

    /// One direct scatter from original upload bytes into supplied tiled backing.
    /// No intermediate image, allocation or copy of padding. An undersized
    /// backing is rejected before any pixel is touched.
    pub fn upload_into(&self, tiled: &mut [u8]) -> Result<(), LayoutError> {
        self.layout.check_backing(tiled.len())?;
        self.layout
            .visit(self.region, self.stride, |linear, tiled_offset| {
                tiled[tiled_offset..tiled_offset + 4]
                    .copy_from_slice(&self.source[linear..linear + 4]);
            });
        Ok(())
    }
}

fn align(value: usize, alignment: usize) -> Result<usize, LayoutError> {
    value
        .checked_add(alignment - 1)
        .map(|value| value & !(alignment - 1))
        .ok_or(LayoutError::Overflow)
}

// Bit spreading from AIL ail_space_bits; masks implement the same mapping
// without a fourteen-iteration loop. Coordinates are bounded below 1<<14.
fn spread(value: u32) -> u32 {
    let mut value = value;
    value = (value | (value << 8)) & 0x00ff_00ff;
    value = (value | (value << 4)) & 0x0f0f_0f0f;
    value = (value | (value << 2)) & 0x3333_3333;
    (value | (value << 1)) & 0x5555_5555
}
