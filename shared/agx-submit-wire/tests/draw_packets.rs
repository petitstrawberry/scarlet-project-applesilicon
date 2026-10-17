// SPDX-License-Identifier: GPL-2.0-only OR MIT
use agx_submit_wire::{Error, draw::*};
use std::alloc::{GlobalAlloc, Layout, System};
use std::cell::Cell;
std::thread_local! { static ALLOCATIONS:Cell<Option<usize>>=const {Cell::new(None)}; }
struct CountingAllocator;
unsafe impl GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, l: Layout) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|n| {
            if let Some(v) = n.get() {
                n.set(Some(v + 1));
            }
        });
        unsafe { System.alloc(l) }
    }
    unsafe fn dealloc(&self, p: *mut u8, l: Layout) {
        unsafe { System.dealloc(p, l) }
    }
    unsafe fn realloc(&self, p: *mut u8, l: Layout, n: usize) -> *mut u8 {
        let _ = ALLOCATIONS.try_with(|c| {
            if let Some(v) = c.get() {
                c.set(Some(v + 1));
            }
        });
        unsafe { System.realloc(p, l, n) }
    }
}
#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;
fn info() -> EncodeInfo {
    EncodeInfo {
        ppp_gpu: 0x1500300000,
        vertex: ShaderState {
            pipeline: 0x20000000,
            resources: Resources::default(),
        },
        fragment: ShaderState {
            pipeline: 0x20000040,
            resources: Resources::default(),
        },
        varyings: Varyings {
            vertex_outputs: 0x0808,
            output_select: 1 << 16,
            output_size: 8,
            counts_32: 4,
            counts_16: 0,
            cf_bindings: 0x20000080,
            cf_binding_count: 2,
        },
        fragment_control: 0x200,
        viewport: Viewport {
            bits: [
                36.5f32.to_bits(),
                36.5f32.to_bits(),
                48.5f32.to_bits(),
                (-48.5f32).to_bits(),
                0,
                1.0f32.to_bits(),
            ],
        },
        scissor: Scissor {
            min_x: 7,
            min_y: 9,
            max_x: 70,
            max_y: 94,
        },
        scissor_index: 3,
        front_face_ccw: true,
        flags: StreamFlags::COMPLETE,
    }
}
fn draws() -> [Draw; 2] {
    [
        Draw {
            first_vertex: 5,
            vertex_count: 3,
        },
        Draw {
            first_vertex: 11,
            vertex_count: 6,
        },
    ]
}
fn word(bytes: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
}
#[test]
fn all_bytes_match_pinned_mesa_xml_c_packer() {
    let mut vdm = [0xaa; 108];
    let mut ppp = [0xaa; 148];
    let mut scissor = [0xaa; 24];
    let req = encode(
        Storage {
            vdm: &mut vdm[1..],
            ppp: &mut ppp[1..],
            scissor: &mut scissor[1..],
        },
        info(),
        &draws(),
    )
    .unwrap();
    assert_eq!(
        req,
        Requirements {
            vdm: 100,
            ppp: 140,
            scissor: 16
        }
    );
    assert_eq!(&vdm[1..101], include_bytes!("fixtures/draw_vdm.bin"));
    assert_eq!(&ppp[1..141], include_bytes!("fixtures/draw_ppp.bin"));
    assert_eq!(&scissor[1..17], include_bytes!("fixtures/draw_scissor.bin"));
    // The byte encoder needs no CPU alignment and never writes tail guards.
    assert_eq!((vdm[0], ppp[0], scissor[0]), (0xaa, 0xaa, 0xaa));
    assert!(
        vdm[101..]
            .iter()
            .chain(ppp[141..].iter())
            .chain(scissor[17..].iter())
            .all(|b| *b == 0xaa)
    );
}
#[test]
fn resource_minimum_zero_and_maximum_group_encodings_match_real_packer() {
    let cases = [
        (0, 0),
        (1, 1),
        (64, 16),
        (65, 17),
        (511, 255),
        (512, 256),
        (128, 32),
        (256, 64),
    ];
    for (i, (uniform_register_count, preshader_register_count)) in cases.into_iter().enumerate() {
        assert_eq!(
            Resources {
                uniform_register_count,
                preshader_register_count
            }
            .word()
            .unwrap(),
            word(include_bytes!("fixtures/draw_resources.bin"), i * 4)
        );
    }
    assert_eq!(Resources::default().word().unwrap(), 0x1012);
    assert_eq!(
        Resources {
            uniform_register_count: 512,
            preshader_register_count: 256
        }
        .word()
        .unwrap(),
        0x10
    );
    assert_eq!(
        Resources {
            uniform_register_count: 513,
            preshader_register_count: 0
        }
        .word(),
        Err(Error::InvalidValue)
    );
    assert_eq!(
        Resources {
            uniform_register_count: 0,
            preshader_register_count: 257
        }
        .word(),
        Err(Error::InvalidValue)
    );
}
#[derive(Default, Debug, PartialEq, Eq)]
struct Decoded {
    barriers: usize,
    ppp: usize,
    states: usize,
    draws: usize,
    terminates: usize,
    vertices: u32,
}
/// Independent packet walker, using Mesa decode.c's packet lengths. In
/// particular, barriers are4B and only VDM_STATE has explicit8B length padding.
fn decode(bytes: &[u8]) -> Decoded {
    let mut r = Decoded::default();
    let mut at = 0;
    while at < bytes.len() {
        let h = word(bytes, at);
        match h >> 29 {
            0 => {
                assert_ne!(word(bytes, at + 4), 0);
                assert_eq!((h >> 8) & 0xff, 35);
                r.ppp += 1;
                at += 8;
            }
            1 => {
                assert_eq!(h, 0x20000008);
                r.barriers += 1;
                at += 4;
            }
            2 => {
                assert_eq!(h, 0x4000002e);
                assert_eq!(word(bytes, at + 20), 0);
                r.states += 1;
                at += 24;
            }
            3 => {
                assert_eq!(h, 0x61c00600);
                assert_eq!(word(bytes, at + 8), 1);
                r.vertices += word(bytes, at + 4);
                r.draws += 1;
                at += 16;
            }
            6 => {
                assert!(bytes[at + 4..at + 32].iter().all(|b| *b == 0));
                r.terminates += 1;
                at += 32;
                assert_eq!(at, bytes.len());
            }
            _ => panic!("unsupported VDM packet"),
        }
    }
    assert_eq!(at, bytes.len());
    r
}
#[test]
fn chunks_concatenate_without_intermediate_terminate_or_padding_nops() {
    let mut stream = [0xcc; 256];
    let mut ppp1 = [0; 140];
    let mut ppp2 = [0; 140];
    let mut scissors = [[0; 16]; 2];
    let mut a = info();
    a.flags.end = false;
    let first = encode(
        Storage {
            vdm: &mut stream,
            ppp: &mut ppp1,
            scissor: &mut scissors[0],
        },
        a,
        &draws()[..1],
    )
    .unwrap();
    assert_eq!(first.vdm, 52);
    let mut b = info();
    b.ppp_gpu += 0x400;
    b.scissor_index += 1;
    b.flags.begin = false;
    let second = encode(
        Storage {
            vdm: &mut stream[first.vdm..],
            ppp: &mut ppp2,
            scissor: &mut scissors[1],
        },
        b,
        &draws()[1..],
    )
    .unwrap();
    assert_eq!(second.vdm, 80);
    assert_eq!(
        decode(&stream[..first.vdm + second.vdm]),
        Decoded {
            barriers: 1,
            ppp: 2,
            states: 2,
            draws: 2,
            terminates: 1,
            vertices: 9
        }
    );
    assert!(stream[first.vdm + second.vdm..].iter().all(|v| *v == 0xcc));
    // Retain both immutable PPP records, each with its own scissor index.
    assert_eq!(word(&ppp1, 36), 3);
    assert_eq!(word(&ppp2, 36), 4);
}
#[test]
fn constant_fs_uses_no_coefficients_and_no_varying_select() {
    let mut i = info();
    i.varyings = Varyings {
        vertex_outputs: 0x0404,
        output_select: 0,
        output_size: 4,
        counts_32: 0,
        counts_16: 0,
        cf_binding_count: 0,
        cf_bindings: 0,
    };
    let mut stream = [0; 84];
    let mut ppp = [0; 140];
    let mut scissor = [0; 16];
    encode(
        Storage {
            vdm: &mut stream,
            ppp: &mut ppp,
            scissor: &mut scissor,
        },
        i,
        &draws()[..1],
    )
    .unwrap();
    assert_eq!(word(&ppp, 80), 0); // OUTPUT_SELECT
    assert_eq!(word(&ppp, 100), 0x1012); // FS resources, CF count zero
    assert_eq!(word(&ppp, 108), 0); // CF pointer
    assert_eq!(
        decode(&stream),
        Decoded {
            barriers: 1,
            ppp: 1,
            states: 1,
            draws: 1,
            terminates: 1,
            vertices: 3
        }
    );
}
#[test]
fn cw_ccw_is_explicit_and_never_implicitly_flipped_with_viewport() {
    for ccw in [false, true] {
        let mut i = info();
        i.front_face_ccw = ccw;
        let mut stream = [0; 100];
        let mut ppp = [0; 140];
        let mut scissor = [0; 16];
        encode(
            Storage {
                vdm: &mut stream,
                ppp: &mut ppp,
                scissor: &mut scissor,
            },
            i,
            &draws(),
        )
        .unwrap();
        assert_eq!(word(&ppp, 92), 0x580 | (u32::from(ccw) << 16));
        assert_eq!(word(&ppp, 92) & 3, 0); // both cull flags off
        assert_eq!(word(&ppp, 64), (-48.5f32).to_bits());
    }
}
#[test]
fn high_pointer_bits_survive_and_alignment_flags_are_rejected() {
    let mut i = info();
    i.ppp_gpu = 0x7f12345678;
    let mut stream = [0; 100];
    let mut ppp = [0; 140];
    let mut scissor = [0; 16];
    encode(
        Storage {
            vdm: &mut stream,
            ppp: &mut ppp,
            scissor: &mut scissor,
        },
        i,
        &draws(),
    )
    .unwrap();
    assert_eq!(word(&stream, 4), 0x237f);
    assert_eq!(word(&stream, 8), 0x12345678);
    for case in 0..20 {
        let mut i = info();
        match case {
            0 => i.ppp_gpu += 1,
            1 => i.ppp_gpu = 1 << 39,
            2 => i.ppp_gpu = (1 << 39) - 4,
            3 => i.vertex.pipeline |= 4,
            4 => i.fragment.pipeline |= 4,
            5 => i.varyings.cf_bindings |= 1,
            6 => i.varyings.cf_bindings = 0xffff_fffc,
            7 => i.varyings.cf_binding_count = 128,
            8 => i.varyings.vertex_outputs |= 1 << 16,
            9 => i.varyings.output_size = 9,
            10 => i.varyings.counts_32 = 5,
            11 => i.varyings.output_select |= 1 << 20,
            12 => i.varyings.counts_16 = 1,
            13 => i.varyings.cf_binding_count = 0,
            14 => i.fragment_control |= 1 << 21,
            15 => i.viewport.bits[0] = f32::NAN.to_bits(),
            16 => i.viewport.bits[3] = 0,
            17 => i.scissor.max_x = i.scissor.min_x,
            18 => i.scissor.max_y = 16385,
            _ => i.vertex.resources.uniform_register_count = 513,
        }
        let mut v = [0xa5; 100];
        let mut p = [0xa5; 140];
        let mut s = [0xa5; 16];
        assert!(
            encode(
                Storage {
                    vdm: &mut v,
                    ppp: &mut p,
                    scissor: &mut s
                },
                i,
                &draws()
            )
            .is_err(),
            "case {case}"
        );
        assert!(
            v.iter().chain(p.iter()).chain(s.iter()).all(|b| *b == 0xa5),
            "case {case} partially wrote"
        );
    }
}
#[test]
fn size_bounds_bad_final_draw_and_short_destinations_do_not_write_prefixes() {
    assert!(requirements(0, StreamFlags::COMPLETE).is_err());
    assert!(requirements(MAX_DRAWS + 1, StreamFlags::COMPLETE).is_err());
    assert_eq!(
        requirements(MAX_DRAWS, StreamFlags::COMPLETE).unwrap().vdm,
        16452
    );
    for case in 0..5 {
        let mut v = [0xa6; 100];
        let mut p = [0xa6; 140];
        let mut s = [0xa6; 16];
        let mut d = draws();
        if case == 3 {
            d[1].vertex_count = 0;
        }
        if case == 4 {
            d[1].first_vertex = u32::MAX;
        }
        let out = Storage {
            vdm: if case == 0 { &mut v[..99] } else { &mut v },
            ppp: if case == 1 { &mut p[..139] } else { &mut p },
            scissor: if case == 2 { &mut s[..15] } else { &mut s },
        };
        assert!(encode(out, info(), &d).is_err());
        assert!(v.iter().chain(p.iter()).chain(s.iter()).all(|b| *b == 0xa6));
    }
}
#[test]
fn integer_viewport_conversion_is_exact_for_all_supported_dimensions() {
    for n in 1..=16384 {
        let v = Viewport::full_frame(n, n).unwrap();
        let bits = (n as f32 / 2.0).to_bits();
        assert_eq!(v.bits, [bits, bits, bits, bits, 0, 1.0f32.to_bits()]);
    }
    assert!(Viewport::full_frame(0, 10).is_err());
    assert!(Viewport::full_frame(16385, 10).is_err());
}
#[test]
fn actual_encoder_allocates_nothing_with_preallocated_backing() {
    let mut v = [0; 100];
    let mut p = [0; 140];
    let mut s = [0; 16];
    ALLOCATIONS.with(|n| n.set(Some(0)));
    let result = encode(
        Storage {
            vdm: &mut v,
            ppp: &mut p,
            scissor: &mut s,
        },
        info(),
        &draws(),
    );
    let count = ALLOCATIONS.with(|n| n.replace(None).unwrap());
    assert!(result.is_ok());
    assert_eq!(count, 0);
}
