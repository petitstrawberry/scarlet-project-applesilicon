// SPDX-License-Identifier: MIT
// Layouts: Mesa 335d5698 src/asahi/genxml/cmdbuf.xml (Copyright
// 2021-2025 Alyssa Rosenzweig; 2023-2025 Valve Corporation). See NOTICE.
//! Ordinary monolithic VS/FS USC state, encoded directly into resident memory.
//! The kernel supplies actual GPU mappings; no userspace GPU VA is authority.
//! Code bytes are neither copied nor generated here. Caller owns cache clean,
//! GPU read-only mappings and retirement before rewriting resident state.
use crate::draw::ShaderCode;

pub const PIPELINE_SIZE_VS: usize = 16;
pub const PIPELINE_SIZE_FS: usize = 20;
pub const PIPELINE_ALIGNMENT: u64 = 64;
const WINDOW_SIZE: u64 = 1 << 32;
const USER_LIMIT: u64 = 1 << 39;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    BufferTooSmall,
    InvalidAddress,
    OutsideShaderWindow,
    UnsupportedShader,
    InvalidFragmentProperties,
    Overlap,
}

fn window_offset(base: u64, address: u64, size: u64, alignment: u64) -> Result<u32, Error> {
    if base == 0
        || base & (WINDOW_SIZE - 1) != 0
        || base
            .checked_add(WINDOW_SIZE)
            .is_none_or(|end| end > USER_LIMIT)
        || address == 0
        || address & (alignment - 1) != 0
        || size == 0
        || address.checked_add(size).is_none_or(|end| end > USER_LIMIT)
    {
        return Err(Error::InvalidAddress);
    }
    let offset = address
        .checked_sub(base)
        .ok_or(Error::OutsideShaderWindow)?;
    if offset.checked_add(size).is_none_or(|end| end > WINDOW_SIZE) {
        return Err(Error::OutsideShaderWindow);
    }
    u32::try_from(offset).map_err(|_| Error::OutsideShaderWindow)
}

/// Encode the exact no-resources/no-preamble subset of Mesa's ordinary linker.
/// `code_gpu` is the **stage base**, with ShaderCode.offset already added by
/// the caller. This function never adds that offset a second time.
///
/// None selects VS/shared_none; Some supplies the validated packed ordinary FS
/// properties and selects the normal 32x32/stride8/sample1 tilebuffer layout.
/// `loads_varyings` must be metadata.cf_binding_count > 0 for FS, false for VS.
/// Constant FS (no coefficient bindings) is supported without fabricated loads.
///
/// All checks precede writes. Trailing output bytes are preserved. Returned
/// pipeline address is a plain 64-byte-aligned USC-window offset, without BG |4.
pub fn encode_pipeline(
    out: &mut [u8],
    shader: &ShaderCode,
    usc_base: u64,
    code_gpu: u64,
    pipeline_gpu: u64,
    fragment_properties: Option<u32>,
    loads_varyings: bool,
) -> Result<u32, Error> {
    let fragment = fragment_properties.is_some();
    let size = if fragment {
        PIPELINE_SIZE_FS
    } else {
        PIPELINE_SIZE_VS
    };
    if out.len() < size {
        return Err(Error::BufferTooSmall);
    }
    if shader.size == 0
        || shader.size > 1024 * 1024
        || shader.offset & 127 != 0
        || shader.main_offset != 0
        || shader.main_size == 0
        || shader.main_size > shader.size
        || shader.nr_gprs == 0
        || shader.nr_gprs > 256
        || shader.push_count != 0
        || shader.nr_preamble_gprs != 0
        || shader.reserved != 0
        || (!fragment && loads_varyings)
    {
        return Err(Error::UnsupportedShader);
    }
    // ABI1 admits ordinary opaque RT0 only. Includes the exact USC tag, early-Z,
    // unknown bits and no discard. Future modes require metadata validation too.
    if fragment_properties.is_some_and(|props| props != 0x2_f358) {
        return Err(Error::InvalidFragmentProperties);
    }
    let code = window_offset(usc_base, code_gpu, u64::from(shader.size), 128)?;
    let pipeline = window_offset(
        usc_base,
        pipeline_gpu,
        PIPELINE_ALIGNMENT,
        PIPELINE_ALIGNMENT,
    )?;
    if code_gpu < pipeline_gpu + PIPELINE_ALIGNMENT
        && pipeline_gpu < code_gpu + u64::from(shader.size)
    {
        return Err(Error::Overlap);
    }
    // agx_usc_shared_none: VERTEX_COMPUTE, 65536 bytes -> groups(256) max=0.
    // FS agx_usc_shared: 32x32, uses_shared, stride8, 8192 bytes -> 32 groups.
    let shared: u32 = if fragment {
        0x4d | (1 << 8) | (0x2f << 10) | (1 << 20) | (32 << 24)
    } else {
        0x4d | (0x24 << 10)
    };
    out[..4].copy_from_slice(&shared.to_le_bytes());
    out[4] = 0x0d;
    out[5] = (u8::from(fragment && loads_varyings)) | (if fragment { 2 } else { 3 } << 2);
    out[6..10].copy_from_slice(&code.to_le_bytes());
    // Mesa __gen_to_groups(count,8,5): 256 registers encodes zero, not 32.
    let groups = (u32::from(shader.nr_gprs).div_ceil(8)) & 31;
    let registers = 0x8d | (groups << 8) | (u32::from(fragment) << 13) | (1 << 24);
    out[10..14].copy_from_slice(&registers.to_le_bytes());
    let cursor = if let Some(properties) = fragment_properties {
        out[14..18].copy_from_slice(&properties.to_le_bytes());
        18
    } else {
        14
    };
    out[cursor..cursor + 2].copy_from_slice(&[0x88, 0]);
    Ok(pipeline)
}

#[cfg(test)]
mod tests {
    use super::*;
    const BASE: u64 = 0x11_0000_0000;
    fn shader(gprs: u16) -> ShaderCode {
        ShaderCode {
            offset: 0x800,
            size: 128,
            main_size: 64,
            nr_gprs: gprs,
            ..Default::default()
        }
    }
    #[test]
    fn ordinary_vertex_and_fragment_match_mesa_xml_fields() {
        let cases: &[(Option<u32>, bool, u16, &[u8])] = &[
            (
                None,
                false,
                1,
                &[
                    0x4d, 0x90, 0, 0, 0x0d, 0x0c, 0, 0x20, 0, 0, 0x8d, 1, 0, 1, 0x88, 0,
                ],
            ),
            (
                Some(0x2_f358),
                false,
                9,
                &[
                    0x4d, 0xbd, 0x10, 0x20, 0x0d, 8, 0, 0x20, 0, 0, 0x8d, 0x22, 0, 1, 0x58, 0xf3,
                    2, 0, 0x88, 0,
                ],
            ),
            (
                Some(0x2_f358),
                true,
                256,
                &[
                    0x4d, 0xbd, 0x10, 0x20, 0x0d, 9, 0, 0x20, 0, 0, 0x8d, 0x20, 0, 1, 0x58, 0xf3,
                    2, 0, 0x88, 0,
                ],
            ),
        ];
        for &(props, varyings, gprs, expected) in cases {
            let mut output = [0xa5; 64];
            assert_eq!(
                encode_pipeline(
                    &mut output,
                    &shader(gprs),
                    BASE,
                    BASE + 0x2000,
                    BASE + 0x4000,
                    props,
                    varyings
                ),
                Ok(0x4000)
            );
            assert_eq!(&output[..expected.len()], expected);
            assert!(output[expected.len()..].iter().all(|v| *v == 0xa5));
        }
    }
    #[test]
    fn every_gpr_bucket_preserves_stage_and_no_background_flag() {
        for gprs in 1..=256 {
            let mut output = [0; PIPELINE_SIZE_VS];
            let offset = encode_pipeline(
                &mut output,
                &shader(gprs),
                BASE,
                BASE + 0x2000,
                BASE + 0x4040,
                None,
                false,
            )
            .unwrap();
            assert_eq!(offset & 63, 0);
            let encoded = (u32::from_le_bytes(output[10..14].try_into().unwrap()) >> 8) & 31;
            assert_eq!(encoded, u32::from(gprs).div_ceil(8) % 32);
        }
    }
    #[test]
    fn invalid_shader_addresses_or_short_output_never_write() {
        let original = shader(8);
        for bad in [
            ShaderCode {
                nr_gprs: 0,
                ..original
            },
            ShaderCode {
                nr_gprs: 257,
                ..original
            },
            ShaderCode {
                main_offset: 128,
                ..original
            },
            ShaderCode {
                main_size: 129,
                ..original
            },
            ShaderCode {
                push_count: 1,
                ..original
            },
            ShaderCode {
                nr_preamble_gprs: 1,
                ..original
            },
            ShaderCode {
                reserved: 1,
                ..original
            },
            ShaderCode {
                offset: 1,
                ..original
            },
        ] {
            let mut output = [0xa5; 64];
            assert!(
                encode_pipeline(
                    &mut output,
                    &bad,
                    BASE,
                    BASE + 0x2000,
                    BASE + 0x4000,
                    None,
                    false
                )
                .is_err()
            );
            assert_eq!(output, [0xa5; 64]);
        }
        for (base, code, pipeline, props, varyings) in [
            (BASE + 1, BASE + 0x2000, BASE + 0x4000, None, false),
            (BASE, BASE - 128, BASE + 0x4000, None, false),
            (BASE, BASE + WINDOW_SIZE, BASE + 0x4000, None, false),
            (BASE, BASE + 0x2001, BASE + 0x4000, None, false),
            (BASE, BASE + 0x2000, BASE + 0x4001, None, false),
            (BASE, BASE + 0x2000, BASE + 0x2000, None, false),
            (BASE, BASE + 0x2000, BASE + 0x4000, Some(0), false),
            (BASE, BASE + 0x2000, BASE + 0x4000, None, true),
        ] {
            let mut output = [0xa5; 64];
            assert!(
                encode_pipeline(
                    &mut output,
                    &original,
                    base,
                    code,
                    pipeline,
                    props,
                    varyings
                )
                .is_err()
            );
            assert_eq!(output, [0xa5; 64]);
        }
        let mut short = [0xa5; PIPELINE_SIZE_VS - 1];
        assert_eq!(
            encode_pipeline(
                &mut short,
                &original,
                BASE,
                BASE + 0x2000,
                BASE + 0x4000,
                None,
                false
            ),
            Err(Error::BufferTooSmall)
        );
        assert!(short.iter().all(|v| *v == 0xa5));
    }
    #[test]
    fn window_end_and_stage_relative_code_are_not_truncated_or_added_twice() {
        let mut output = [0; PIPELINE_SIZE_VS];
        let code = BASE + WINDOW_SIZE - 128;
        let pipeline = BASE + WINDOW_SIZE - 192;
        assert_eq!(
            encode_pipeline(&mut output, &shader(8), BASE, code, pipeline, None, false),
            Ok(0xffff_ff40)
        );
        assert_eq!(
            u32::from_le_bytes(output[6..10].try_into().unwrap()),
            0xffff_ff80
        );
    }
}
