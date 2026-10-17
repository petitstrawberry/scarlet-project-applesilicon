// Copyright 2024 Alyssa Rosenzweig
// Copyright 2022 Collabora, Ltd.
// SPDX-License-Identifier: MIT
// Reference Morton algorithm adapted from Mesa tests/test-twiddling.cpp at
// 335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb. See LICENSE-MESA.

use sgfx_backend_scarlet_agx::{
    Extent2D, PixelRect,
    layout::{Bgra8Layout, LayoutError as E, MAX_DIMENSION, PAGE_SIZE_BYTES, Tiling},
};
use sgfx_core::ir::TextureWrite;

fn extent(width: u32, height: u32) -> Extent2D {
    Extent2D::new(width, height).unwrap()
}

// Independent, deliberately slow bit loop and tile-row formula from Mesa's
// test reference. Production uses masks/incremental carries instead.
fn reference_offset(x: u32, y: u32, tile_side: u32, stride: u32) -> usize {
    let mut morton = 0;
    for bit in 0..14 {
        morton |= (((x % tile_side) >> bit) & 1) << (2 * bit);
        morton |= (((y % tile_side) >> bit) & 1) << (2 * bit + 1);
    }
    let aligned_stride = stride.div_ceil(tile_side) * tile_side;
    ((y / tile_side * aligned_stride * tile_side)
        + (x / tile_side * tile_side * tile_side)
        + morton) as usize
        * 4
}

#[test]
fn layout_sizes_match_pinned_ail_level_zero_vectors() {
    // (w,h,mode,tile,stride,cacheline-aligned level end,page-aligned size).
    for (w, h, mode, tile, stride, level, size) in [
        (1, 1, Tiling::Gpu, 1, 1, 128, 16384),
        (3, 5, Tiling::Gpu, 4, 3, 128, 16384),
        (3, 5, Tiling::Twiddled, 4, 4, 128, 16384),
        (33, 33, Tiling::Gpu, 64, 33, 16384, 16384),
        (17, 213, Tiling::Gpu, 32, 17, 32768, 32768),
        (213, 17, Tiling::Gpu, 32, 213, 32768, 32768),
        (63, 129, Tiling::Gpu, 64, 63, 65536, 65536),
        (64, 64, Tiling::Gpu, 64, 64, 16384, 16384),
        (129, 129, Tiling::Gpu, 64, 129, 147456, 147456),
        (129, 129, Tiling::Twiddled, 256, 256, 262144, 262144),
        (233, 173, Tiling::Gpu, 64, 233, 196608, 196608),
        (233, 173, Tiling::Twiddled, 256, 256, 262144, 262144),
        (283, 171, Tiling::Gpu, 64, 283, 245760, 245760),
        (283, 171, Tiling::Twiddled, 256, 512, 524288, 524288),
    ] {
        let layout = Bgra8Layout::new(extent(w, h), mode).unwrap();
        assert_eq!(layout.tile_side_px(), tile, "{w}x{h} {mode:?}");
        assert_eq!(layout.stride_pixels(), stride);
        assert_eq!(layout.level_size_bytes(), level);
        assert_eq!(layout.allocation_size_bytes(), size);
        assert_eq!(size % PAGE_SIZE_BYTES, 0);
        assert_eq!(layout.extent(), extent(w, h));
        assert_eq!(layout.tiling(), mode);
    }
}

#[test]
fn known_morton_and_gpu_tile_boundary_offsets() {
    let small = Bgra8Layout::new(extent(4, 4), Tiling::Twiddled).unwrap();
    for (x, y, expected) in [
        (0, 0, 0),
        (1, 0, 4),
        (0, 1, 8),
        (1, 1, 12),
        (2, 0, 16),
        (0, 2, 32),
        (3, 3, 60),
    ] {
        assert_eq!(small.pixel_offset_bytes(x, y), Ok(expected));
    }
    let gpu = Bgra8Layout::new(extent(129, 129), Tiling::Gpu).unwrap();
    for (x, y, expected) in [
        (63, 63, 16380),
        (64, 0, 16384),
        (128, 0, 32768),
        (0, 64, 49152),
        (64, 64, 65536),
        (128, 128, 131072),
    ] {
        assert_eq!(gpu.pixel_offset_bytes(x, y), Ok(expected));
    }
    let twiddled = Bgra8Layout::new(extent(129, 129), Tiling::Twiddled).unwrap();
    assert_eq!(twiddled.pixel_offset_bytes(128, 0), Ok(65536));
}

#[test]
fn rectangular_twiddled_images_put_square_tiles_along_the_major_axis() {
    for (w, h, x, y) in [(8, 4, 4, 0), (4, 8, 0, 4)] {
        let layout = Bgra8Layout::new(extent(w, h), Tiling::Twiddled).unwrap();
        assert_eq!(layout.pixel_offset_bytes(x, y), Ok(64));
        assert_eq!(layout.pixel_offset_bytes(w - 1, h - 1), Ok(124));
    }
}

#[test]
fn all_pixels_match_reference_and_have_unique_in_bounds_locations() {
    for (w, h, mode, tile, stride) in [
        (3, 5, Tiling::Gpu, 4, 3),
        (213, 17, Tiling::Gpu, 32, 213),
        (17, 213, Tiling::Gpu, 32, 17),
        (63, 129, Tiling::Gpu, 64, 63),
        (233, 173, Tiling::Gpu, 64, 233),
        (283, 171, Tiling::Gpu, 64, 283),
        (283, 171, Tiling::Twiddled, 256, 512),
    ] {
        let layout = Bgra8Layout::new(extent(w, h), mode).unwrap();
        let mut seen = vec![false; layout.level_size_bytes() / 4];
        for y in 0..h {
            for x in 0..w {
                let offset = layout.pixel_offset_bytes(x, y).unwrap();
                assert_eq!(offset, reference_offset(x, y, tile, stride));
                assert!(offset + 4 <= layout.level_size_bytes());
                assert!(!seen[offset / 4], "aliased {x},{y} in {w}x{h}");
                seen[offset / 4] = true;
            }
        }
    }
}

#[test]
fn maximum_dimensions_work_without_allocating_an_image() {
    for mode in [Tiling::Gpu, Tiling::Twiddled] {
        let layout = Bgra8Layout::new(extent(MAX_DIMENSION, MAX_DIMENSION), mode).unwrap();
        assert_eq!(layout.allocation_size_bytes(), 1 << 30);
        assert_eq!(
            layout.pixel_offset_bytes(MAX_DIMENSION - 1, MAX_DIMENSION - 1),
            Ok((1 << 30) - 4)
        );
        assert_eq!(
            layout.pixel_offset_bytes(MAX_DIMENSION, 0),
            Err(E::OutOfBounds)
        );
    }
    for (w, h) in [
        (MAX_DIMENSION + 1, 1),
        (1, MAX_DIMENSION + 1),
        (u32::MAX, u32::MAX),
    ] {
        assert!(matches!(
            Bgra8Layout::new(extent(w, h), Tiling::Gpu),
            Err(E::DimensionLimit)
        ));
    }
}

#[test]
fn full_upload_matches_reference_not_just_a_roundtrip() {
    for (mode, tile, layout_stride) in [(Tiling::Gpu, 64, 233), (Tiling::Twiddled, 256, 256)] {
        let (w, h) = (233, 173);
        let layout = Bgra8Layout::new(extent(w, h), mode).unwrap();
        let row_stride = w * 4 + 17; // Byte slices also permit unaligned rows.
        let required = ((h - 1) * row_stride + w * 4) as usize;
        let source: Vec<u8> = (0..required)
            .map(|i| (i.wrapping_mul(17) >> 3) as u8)
            .collect();
        let write =
            TextureWrite::new(PixelRect::new(0, 0, w, h).unwrap(), row_stride, &source).unwrap();
        let plan = layout.preflight_write(&write).unwrap();
        assert_eq!(plan.source().as_ptr(), source.as_ptr());
        assert_eq!(plan.required_source_bytes(), required);
        let mut actual = vec![0xa5; layout.allocation_size_bytes()];
        let mut reference = actual.clone();
        plan.upload_into(&mut actual).unwrap();
        for y in 0..h {
            for x in 0..w {
                let src = (y * row_stride + x * 4) as usize;
                let dst = reference_offset(x, y, tile, layout_stride);
                reference[dst..dst + 4].copy_from_slice(&source[src..src + 4]);
            }
        }
        assert_eq!(actual, reference);
    }
}

#[test]
fn tiny_images_and_one_pixel_strips_scatter_correctly() {
    for (w, h, tile) in [(1, 1, 1), (1, 129, 1), (129, 1, 1), (3, 5, 4), (5, 3, 4)] {
        for mode in [Tiling::Gpu, Tiling::Twiddled] {
            let layout = Bgra8Layout::new(extent(w, h), mode).unwrap();
            let stride = if mode == Tiling::Gpu {
                w
            } else {
                w.next_power_of_two()
            };
            let source: Vec<u8> = (0..w * h * 4).map(|value| value as u8).collect();
            let write =
                TextureWrite::new(PixelRect::new(0, 0, w, h).unwrap(), w * 4, &source).unwrap();
            let mut actual = vec![0xcc; layout.allocation_size_bytes()];
            let mut expected = actual.clone();
            layout
                .preflight_write(&write)
                .unwrap()
                .upload_into(&mut actual)
                .unwrap();
            for y in 0..h {
                for x in 0..w {
                    let src = ((y * w + x) * 4) as usize;
                    let dst = reference_offset(x, y, tile, stride);
                    expected[dst..dst + 4].copy_from_slice(&source[src..src + 4]);
                }
            }
            assert_eq!(actual, expected, "{w}x{h} {mode:?}");
        }
    }
}

#[test]
fn partial_upload_crosses_tiles_and_preserves_padding_and_other_pixels() {
    let layout = Bgra8Layout::new(extent(283, 171), Tiling::Gpu).unwrap();
    let region = PixelRect::new(3, 61, 131, 7).unwrap();
    let stride = 131 * 4 + 9;
    let required = (6 * stride + 131 * 4) as usize;
    let source: Vec<u8> = (0..required + 1).map(|i| (i * 23) as u8).collect();
    let write = TextureWrite::new(region, stride, &source[1..]).unwrap();
    let plan = layout.preflight_write(&write).unwrap();
    let size = layout.allocation_size_bytes();
    let mut actual = vec![0xcc; size + 2];
    let mut reference = actual.clone();
    plan.upload_into(&mut actual[1..size + 1]).unwrap();
    for row in 0..7 {
        for column in 0..131 {
            let src = (row * stride + column * 4) as usize + 1;
            let dst = reference_offset(column + 3, row + 61, 64, 283) + 1;
            reference[dst..dst + 4].copy_from_slice(&source[src..src + 4]);
        }
    }
    assert_eq!(actual, reference);
    assert_eq!(plan.region(), region);
}

#[test]
fn readback_matches_independent_tiled_input_and_preserves_linear_padding() {
    for (mode, tile, layout_stride) in [(Tiling::Gpu, 64, 129), (Tiling::Twiddled, 256, 256)] {
        let layout = Bgra8Layout::new(extent(129, 129), mode).unwrap();
        let mut tiled = vec![0; layout.allocation_size_bytes()];
        for y in 0..129 {
            for x in 0..129 {
                let at = reference_offset(x, y, tile, layout_stride);
                tiled[at..at + 4].copy_from_slice(&[x as u8, y as u8, 0x5a, 0xff]);
            }
        }
        let region = PixelRect::new(61, 62, 7, 5).unwrap();
        let stride = 35;
        let mut actual = vec![0xcc; 4 * stride + 7 * 4 + 2];
        let mut expected = actual.clone();
        layout
            .readback_into(&tiled, region, &mut actual[1..], stride as u32)
            .unwrap();
        for row in 0..5 {
            for col in 0..7 {
                let at = 1 + row * stride + col * 4;
                expected[at..at + 4].copy_from_slice(&[
                    (61 + col) as u8,
                    (62 + row) as u8,
                    0x5a,
                    0xff,
                ]);
            }
        }
        assert_eq!(actual, expected);
    }
}

#[test]
fn preflight_rejects_unsupported_mips_layers_bounds_and_short_sources() {
    let layout = Bgra8Layout::new(extent(4, 4), Tiling::Gpu).unwrap();
    let source = [7; 64];
    let valid = TextureWrite::new(PixelRect::new(0, 0, 4, 4).unwrap(), 16, &source).unwrap();
    for write in [valid.with_mip_level(1), valid.with_array_layer(1)] {
        assert!(matches!(
            layout.preflight_write(&write),
            Err(E::UnsupportedSubresource)
        ));
    }
    let outside = TextureWrite::new(PixelRect::new(3, 0, 2, 1).unwrap(), 8, &source).unwrap();
    assert!(matches!(
        layout.preflight_write(&outside),
        Err(E::OutOfBounds)
    ));
    let overflow =
        TextureWrite::new(PixelRect::new(u32::MAX - 1, 0, 1, 1).unwrap(), 4, &source).unwrap();
    assert!(matches!(
        layout.preflight_write(&overflow),
        Err(E::OutOfBounds)
    ));
    let bad_stride = TextureWrite::new(valid.destination(), 15, &source).unwrap();
    assert!(matches!(
        layout.preflight_write(&bad_stride),
        Err(E::StrideTooSmall)
    ));
    let short = TextureWrite::new(valid.destination(), 16, &source[..63]).unwrap();
    assert!(matches!(
        layout.preflight_write(&short),
        Err(E::LinearBufferTooSmall)
    ));
}

#[test]
fn last_row_needs_no_trailing_stride_padding() {
    let layout = Bgra8Layout::new(extent(2, 2), Tiling::Twiddled).unwrap();
    let source = [0x42; 20]; // 12-byte pitch + 8 bytes on the last row.
    let write = TextureWrite::new(PixelRect::new(0, 0, 2, 2).unwrap(), 12, &source).unwrap();
    let plan = layout.preflight_write(&write).unwrap();
    assert_eq!(plan.required_source_bytes(), 20);
    let mut tiled = vec![0; layout.allocation_size_bytes()];
    plan.upload_into(&mut tiled).unwrap();
    let mut output = [0; 20];
    layout
        .readback_into(&tiled, write.destination(), &mut output, 12)
        .unwrap();
    assert_eq!(&output[..8], &[0x42; 8]);
    assert_eq!(&output[8..12], &[0; 4]);
    assert_eq!(&output[12..], &[0x42; 8]);
}

#[test]
fn invalid_backing_and_readback_requests_mutate_nothing() {
    let layout = Bgra8Layout::new(extent(4, 4), Tiling::Gpu).unwrap();
    let source = [0x55; 64];
    let region = PixelRect::new(0, 0, 4, 4).unwrap();
    let write = TextureWrite::new(region, 16, &source).unwrap();
    let plan = layout.preflight_write(&write).unwrap();
    let mut short = vec![0xcc; layout.allocation_size_bytes() - 1];
    assert_eq!(plan.upload_into(&mut short), Err(E::TiledBufferTooSmall));
    assert!(short.iter().all(|value| *value == 0xcc));
    let tiled = vec![0; layout.allocation_size_bytes()];
    let mut output = [0xcc; 64];
    assert_eq!(
        layout.readback_into(&short, region, &mut output, 16),
        Err(E::TiledBufferTooSmall)
    );
    assert_eq!(output, [0xcc; 64]);
    assert_eq!(
        layout.readback_into(&tiled, region, &mut output[..63], 16),
        Err(E::LinearBufferTooSmall)
    );
    assert_eq!(output, [0xcc; 64]);
    assert_eq!(
        layout.readback_into(&tiled, region, &mut output, 15),
        Err(E::StrideTooSmall)
    );
    assert_eq!(output, [0xcc; 64]);
}
