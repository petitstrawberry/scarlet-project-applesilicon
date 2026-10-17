// SPDX-License-Identifier: MIT
extern crate std;
use super::*;
use std::{format, vec::Vec};

const LEGACY: &str = include_str!("../../artifacts/oracle.json");
const RELOCATED: &str = include_str!("../../artifacts/resident_oracle.json");

// Test-only readers of the actual host Mesa generator's JSON. The runtime
// encoders do not parse JSON, link std, allocate or consume fixture bytes.
fn after<'a>(s: &'a str, key: &str) -> &'a str {
    s.split_once(&format!("\"{key}\":")).unwrap().1
}
fn number(s: &str, key: &str) -> u64 {
    after(s, key)
        .trim_start()
        .split(|c: char| !c.is_ascii_digit())
        .next()
        .unwrap()
        .parse()
        .unwrap()
}
fn bytes(s: &str, key: &str) -> Vec<u8> {
    let hex = after(s, key)
        .trim_start()
        .strip_prefix('"')
        .unwrap()
        .split('"')
        .next()
        .unwrap();
    assert_eq!(hex.len() % 2, 0);
    hex.as_bytes()
        .chunks_exact(2)
        .map(|p| u8::from_str_radix(core::str::from_utf8(p).unwrap(), 16).unwrap())
        .collect()
}
fn program<'a>(s: &'a str, name: &str) -> &'a str {
    // Program names occur once in each case.
    s.split_once(&format!("\"name\":\"{name}\"")).unwrap().1
}
fn image(s: &str) -> LinearBgra8 {
    let i = after(s, "image");
    LinearBgra8 {
        gpu_va: number(i, "gpu_va"),
        width: number(i, "width") as u32,
        height: number(i, "height") as u32,
        byte_pitch: number(i, "stride") as u32,
        byte_len: number(i, "size"),
    }
}
fn config() -> Config {
    Config {
        usc_base: 0x1100000000,
        resident_gpu: 0x1100010000,
        image: image(LEGACY),
        clear_rgba_bits: [0x3f800000, 0x3f000000, 0x3e800000, 0x3f800000],
    }
}
fn read32(s: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(s[offset..offset + 4].try_into().unwrap())
}
fn read64(s: &[u8], offset: usize) -> u64 {
    u64::from_le_bytes(s[offset..offset + 8].try_into().unwrap())
}

#[test]
fn integer_merge_matches_source_expression_for_every_dimension() {
    for dimension in 1..=16384 {
        let expected = (f64::from_bits(MERGE_TAN_60_F64_BITS) / f64::from(dimension)) as f32;
        assert_eq!(
            merge_upper_bits(dimension),
            Ok(expected.to_bits()),
            "dimension {dimension}"
        );
    }
    assert_eq!(merge_upper_bits(73), Ok(0x3cc25e8d));
    assert_eq!(merge_upper_bits(67), Ok(0x3cd3c68a));
    assert_eq!(merge_upper_bits(0), Err(Error::InvalidDimension));
    assert_eq!(merge_upper_bits(16385), Err(Error::InvalidDimension));
    assert_eq!(merge_upper_bits(u32::MAX), Err(Error::InvalidDimension));
}

#[test]
fn same_integer_rounder_matches_host_f32_division_for_every_dimension() {
    let bits = 0x3fddb3d9;
    let mantissa = u64::from((bits & 0x7fffff) | (1 << 23)) << 29;
    for dimension in 1..=16384 {
        let expected = f32::from_bits(bits) / (dimension as f32);
        assert_eq!(
            divide_merge_mantissa(mantissa, dimension),
            expected.to_bits(),
            "dimension {dimension}"
        );
    }
    // Source binary64 and pre-rounded binary32 really are distinct at 67px.
    assert_eq!((f32::from_bits(bits) / 67.0).to_bits(), 0x3cd3c68b);
}

#[test]
fn integer_rounding_handles_exact_ties_and_significand_carry() {
    assert_eq!(divide_merge_mantissa((1 << 52) + (1 << 28), 1), 0x3f800000);
    assert_eq!(
        divide_merge_mantissa((1 << 52) + (1 << 29) + (1 << 28), 1),
        0x3f800002
    );
    assert_eq!(
        divide_merge_mantissa((1 << 52) + (1 << 28) + 1, 1),
        0x3f800001
    );
    assert_eq!(divide_merge_mantissa((1 << 53) - (1 << 28), 1), 0x40000000);
}

#[test]
fn independent_mesa_fixture_matches_all_lower_encoders() {
    let image = image(LEGACY);
    let mut out = [0xa5; 64];
    encode_texture(&mut out, image).unwrap();
    assert_eq!(&out[..24], bytes(after(LEGACY, "image"), "texture"));
    assert_eq!(&out[24..], &[0xa5; 40]);
    encode_pbe(&mut out, image).unwrap();
    assert_eq!(&out[..24], bytes(after(LEGACY, "image"), "pbe"));
    encode_sampler(&mut out).unwrap();
    assert_eq!(&out[..8], bytes(after(LEGACY, "image"), "sampler"));
    for (kind, name) in [
        (Kind::BackgroundClear, "bg_clear"),
        (Kind::BackgroundLoad, "bg_load"),
        (Kind::EndOfTileStore, "eot_store"),
    ] {
        let fixture = program(LEGACY, name);
        let a = PipelineAddresses {
            usc_base: number(LEGACY, "shader_base"),
            code_gpu: number(LEGACY, "shader_base") + number(fixture, "shader_offset"),
            pipeline_gpu: number(LEGACY, "shader_base") + 0x40000,
            clear_gpu: number(fixture, "clear_gpu"),
            texture_gpu: number(fixture, "texture_gpu"),
            sampler_gpu: number(fixture, "sampler_gpu"),
            pbe_gpu: number(fixture, "pbe_gpu"),
        };
        out.fill(0xa5);
        let p = encode_pipeline(&mut out, kind, a).unwrap();
        let golden = bytes(fixture, "usc");
        assert_eq!(&out[..golden.len()], golden);
        assert!(out[golden.len()..].iter().all(|b| *b == 0xa5));
        assert_eq!(
            p.rsrc_spec.to_le_bytes().as_slice(),
            bytes(fixture, "counts")
        );
        assert_eq!(p.usc, 0x40004);
    }
}

#[test]
fn full_resident_matches_four_fresh_mesa_relocation_oracles() {
    let cases: Vec<_> = RELOCATED.split("{\"usc_base\":").skip(1).collect();
    assert_eq!(cases.len(), 4);
    for case in cases {
        // The split removed the first key; its numeric value starts the case.
        let base = case.split(',').next().unwrap().parse().unwrap();
        let cfg = Config {
            usc_base: base,
            resident_gpu: number(case, "resident_gpu"),
            image: image(case),
            ..config()
        };
        let mut out = [0xa5; RESIDENT_SIZE + 16];
        let r = initialize(&mut out, cfg).unwrap();
        assert_eq!(&out[RESIDENT_SIZE..], &[0xa5; 16]);
        assert_eq!(r.image_required_len, number(after(case, "image"), "size"));
        for (offset, key, len) in [
            (TEXTURE_OFFSET, "texture", 24),
            (PBE_OFFSET, "pbe", 24),
            (SAMPLER_OFFSET, "sampler", 8),
        ] {
            assert_eq!(&out[offset..offset + len], bytes(after(case, "image"), key));
        }
        for (i, (name, p)) in [
            ("bg_clear", r.clear),
            ("bg_load", r.load),
            ("eot_store", r.eot),
        ]
        .into_iter()
        .enumerate()
        {
            let fixture = program(case, name);
            let golden = bytes(fixture, "usc");
            assert_eq!(
                &out[PIPELINE_OFFSETS[i]..PIPELINE_OFFSETS[i] + golden.len()],
                golden
            );
            assert_eq!(
                p.rsrc_spec.to_le_bytes().as_slice(),
                bytes(fixture, "counts")
            );
            assert_eq!(
                p.usc,
                ((cfg.resident_gpu - cfg.usc_base) as u32 + PIPELINE_OFFSETS[i] as u32) | 4
            );
            assert_eq!(
                &out[CODE_OFFSETS[i]..CODE_OFFSETS[i] + crate::PROGRAMS[i].code.len()],
                crate::PROGRAMS[i].code
            );
        }
        // Decode relocated bindings independently of the writer.
        assert_eq!(
            (read64(&out, PIPELINE_OFFSETS[0]) >> 26) << 2,
            r.clear_color_gpu
        );
        assert_eq!(
            ((read64(&out, PIPELINE_OFFSETS[1]) >> 27) & ((1 << 36) - 1)) << 3,
            r.texture_gpu
        );
        assert_eq!(
            ((read64(&out, PIPELINE_OFFSETS[1] + 8) >> 27) & ((1 << 36) - 1)) << 3,
            r.sampler_gpu
        );
        assert_eq!(
            ((read64(&out, PIPELINE_OFFSETS[2]) >> 27) & ((1 << 36) - 1)) << 3,
            r.pbe_gpu
        );
        for (i, bits) in cfg.clear_rgba_bits.into_iter().enumerate() {
            assert_eq!(read32(&out, CLEAR_COLOR_OFFSET + i * 4), bits);
        }
    }
}

#[test]
fn invalid_config_never_partially_writes_resident_memory() {
    let good = config();
    let invalid = [
        Config {
            usc_base: good.usc_base + 256,
            ..good
        },
        Config {
            resident_gpu: good.resident_gpu + 128,
            ..good
        },
        Config {
            resident_gpu: good.usc_base - 256,
            ..good
        },
        Config {
            resident_gpu: good.usc_base + WINDOW_SIZE - 256,
            ..good
        },
        Config {
            resident_gpu: u64::MAX - 255,
            ..good
        },
        Config {
            image: LinearBgra8 {
                width: 0,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                width: 16385,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                height: 0,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                height: 16385,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                byte_pitch: 256,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                byte_pitch: 385,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                byte_pitch: (1 << 21) + 16,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                gpu_va: good.image.gpu_va + 1,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                gpu_va: USER_LIMIT - 16,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                byte_len: good.image.byte_len - 1,
                ..good.image
            },
            ..good
        },
        Config {
            image: LinearBgra8 {
                gpu_va: good.resident_gpu + PBE_OFFSET as u64,
                ..good.image
            },
            ..good
        },
        Config {
            clear_rgba_bits: [0x7fc00000, 0, 0, 0],
            ..good
        },
        Config {
            clear_rgba_bits: [0xff800000, 0, 0, 0],
            ..good
        },
    ];
    for cfg in invalid {
        let mut out = [0xa5; RESIDENT_SIZE + 16];
        assert!(
            initialize(&mut out, cfg).is_err(),
            "accepted invalid config: {cfg:?}"
        );
        assert_eq!(out, [0xa5; RESIDENT_SIZE + 16]);
    }
    let mut out = [0xa5; RESIDENT_SIZE];
    assert_eq!(
        initialize(&mut out[..RESIDENT_SIZE - 1], good),
        Err(Error::BufferTooSmall)
    );
    assert_eq!(out, [0xa5; RESIDENT_SIZE]);
}

#[test]
fn warm_colour_update_changes_only_uniform_and_rejects_nonfinite() {
    let mut out = [0; RESIDENT_SIZE + 16];
    initialize(&mut out, config()).unwrap();
    let before = out;
    let bits = [0, 0x80000000, 0x3f800000, 0x40000000];
    set_clear_color(&mut out, bits).unwrap();
    assert_eq!(&out[..CLEAR_COLOR_OFFSET], &before[..CLEAR_COLOR_OFFSET]);
    assert_eq!(
        &out[CLEAR_COLOR_OFFSET + 16..],
        &before[CLEAR_COLOR_OFFSET + 16..]
    );
    for (i, b) in bits.into_iter().enumerate() {
        assert_eq!(read32(&out, CLEAR_COLOR_OFFSET + i * 4), b);
    }
    let before = out;
    assert_eq!(
        set_clear_color(&mut out, [0x7f800000, 0, 0, 0]),
        Err(Error::InvalidColor)
    );
    assert_eq!(out, before);
}

#[test]
fn warm_target_rebind_matches_mesa_without_touching_cold_bytes() {
    let mut out = [0xa5; RESIDENT_SIZE + 64];
    let cfg = config();
    let programs = initialize(&mut out, cfg).unwrap();
    let before = out;
    for case in RELOCATED.split("{\"usc_base\":").skip(1) {
        // Reuse one unchanged-address slab, while moving/changing the image.
        let cfg = Config {
            image: image(case),
            clear_rgba_bits: [0, 0x3f800000, 0, 0x3f800000],
            ..cfg
        };
        assert_eq!(
            rebind_target(&mut out, cfg).unwrap(),
            number(after(case, "image"), "size")
        );
        assert_eq!(
            &out[TEXTURE_OFFSET..TEXTURE_OFFSET + 24],
            bytes(after(case, "image"), "texture")
        );
        assert_eq!(
            &out[PBE_OFFSET..PBE_OFFSET + 24],
            bytes(after(case, "image"), "pbe")
        );
        for (i, bit) in cfg.clear_rgba_bits.into_iter().enumerate() {
            assert_eq!(read32(&out, CLEAR_COLOR_OFFSET + i * 4), bit);
        }
        for i in 0..out.len() {
            if !REBIND_RANGES
                .iter()
                .any(|(start, len)| i >= *start && i < start + len)
            {
                assert_eq!(out[i], before[i], "modified cold/extra byte {i:#x}");
            }
        }
    }
    assert_eq!(programs.clear.usc, 0x10184);
    assert_eq!(programs.load.usc, 0x101c4);
    assert_eq!(programs.eot.usc, 0x10204);
}

#[test]
fn failed_rebind_preserves_previous_valid_target_and_colour() {
    let mut out = [0xa5; RESIDENT_SIZE + 64];
    let cfg = config();
    initialize(&mut out, cfg).unwrap();
    let before = out;
    for bad in [
        Config {
            image: LinearBgra8 {
                byte_pitch: 16,
                ..cfg.image
            },
            ..cfg
        },
        Config {
            image: LinearBgra8 {
                byte_len: 127,
                ..cfg.image
            },
            ..cfg
        },
        Config {
            image: LinearBgra8 {
                gpu_va: cfg.resident_gpu,
                ..cfg.image
            },
            ..cfg
        },
        Config {
            clear_rgba_bits: [0, 0, 0, 0x7fc00000],
            ..cfg
        },
        Config {
            resident_gpu: cfg.resident_gpu + 1,
            ..cfg
        },
        Config {
            usc_base: cfg.usc_base + (1 << 32),
            ..cfg
        },
    ] {
        assert!(rebind_target(&mut out, bad).is_err());
        assert_eq!(out, before);
    }
    assert_eq!(
        rebind_target(&mut out[..RESIDENT_SIZE - 1], cfg),
        Err(Error::BufferTooSmall)
    );
    assert_eq!(out, before);
}

#[test]
fn short_outputs_and_bad_pipeline_addresses_preserve_all_bytes() {
    let mut out = [0xa5; 64];
    assert_eq!(
        encode_texture(&mut out[..23], config().image),
        Err(Error::BufferTooSmall)
    );
    assert_eq!(
        encode_pbe(&mut out[..23], config().image),
        Err(Error::BufferTooSmall)
    );
    assert_eq!(encode_sampler(&mut out[..7]), Err(Error::BufferTooSmall));
    let cfg = config();
    let good = PipelineAddresses {
        usc_base: cfg.usc_base,
        code_gpu: cfg.resident_gpu,
        pipeline_gpu: cfg.resident_gpu + 0x180,
        clear_gpu: cfg.resident_gpu + 0x2c0,
        texture_gpu: cfg.resident_gpu + 0x240,
        sampler_gpu: cfg.resident_gpu + 0x280,
        pbe_gpu: cfg.resident_gpu + 0x300,
    };
    for (kind, a) in [
        (
            Kind::BackgroundClear,
            PipelineAddresses {
                code_gpu: good.code_gpu + 1,
                ..good
            },
        ),
        (
            Kind::BackgroundClear,
            PipelineAddresses {
                code_gpu: good.usc_base - WINDOW_SIZE,
                ..good
            },
        ),
        (
            Kind::BackgroundClear,
            PipelineAddresses {
                pipeline_gpu: good.pipeline_gpu + 4,
                ..good
            },
        ),
        (
            Kind::BackgroundClear,
            PipelineAddresses {
                clear_gpu: good.clear_gpu + 1,
                ..good
            },
        ),
        (
            Kind::BackgroundLoad,
            PipelineAddresses {
                texture_gpu: good.texture_gpu + 8,
                ..good
            },
        ),
        (
            Kind::BackgroundLoad,
            PipelineAddresses {
                sampler_gpu: 0,
                ..good
            },
        ),
        (
            Kind::EndOfTileStore,
            PipelineAddresses {
                pbe_gpu: good.pbe_gpu + 16,
                ..good
            },
        ),
    ] {
        assert!(encode_pipeline(&mut out, kind, a).is_err());
        assert_eq!(out, [0xa5; 64]);
    }
    assert_eq!(
        encode_pipeline(&mut out[..23], Kind::BackgroundClear, good),
        Err(Error::BufferTooSmall)
    );
    assert_eq!(out, [0xa5; 64]);
}
