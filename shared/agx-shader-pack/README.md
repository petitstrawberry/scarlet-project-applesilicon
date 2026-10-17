# M1 internal graphics shader pack

This host producer compiles the real Mesa NIR/AGX backend at Git commit
`335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb`. It specializes Mesa's internal
background and end-of-tile builders to one BGRA8 UNORM target, one sample,
one layer, with no tilebuffer spilling. Clear colour remains a uniform.

From the project root:

```sh
nix build path:./shared/agx-shader-pack --out-link shared/agx-shader-pack/result
python3 shared/agx-shader-pack/verify.py shared/agx-shader-pack/result
```

The flake locks official Mesa Git and nixpkgs. The generator target links the
actual compiler, NIR lowering passes, layout code and XML-generated packer.
Two checked build-graph adjustments accommodate a separate Clang library
directory in Nix and exclude the macOS IOKit analysis wrapper from tools-only
builds. They do not change the compiler, ISA, shader lowering or packet layouts.

For incremental development against a writable checkout of that same commit:

```sh
nix develop path:./shared/agx-shader-pack --command \
  python3 shared/agx-shader-pack/build.py \
  --source /path/to/mesa --build /path/to/mesa-build \
  --out shared/agx-shader-pack/artifacts
cargo test --manifest-path shared/agx-shader-pack/Cargo.toml
```

`build.py` rejects mismatching source hashes before adding its Meson executable.
`artifacts/` contains the generated binaries, disassembly, schema-versioned
metadata, Rust bindings, SHA-256 manifest, and source-generated descriptor/USC
oracle. These files contain no captured hardware programs.

## Runtime integration

The dependency-free `no_std` Rust crate exposes `BG_CLEAR`, `BG_LOAD`,
`EOT_STORE`, and `PROGRAMS`. Each `Program` holds an immutable byte slice and
explicit `Metadata`; reading it allocates and copies nothing. Upload each
binary once to a resident executable GPU allocation aligned to 128 bytes.
`main_offset` and `preamble_offset` are relative to that uploaded binary.
USC shader addresses are checked offsets from the kernel's shader base within
the same 4 GiB window. Do not use the oracle's example addresses as runtime
addresses. USC pipelines themselves require 64-byte alignment.

| Program | Bindings before SHARED/SHADER/REGISTERS/PRESHADER |
| --- | --- |
| `BG_CLEAR` | UNIFORM start 4, size 8 halfwords: 16-byte logical RGBA float colour |
| `BG_LOAD` | TEXTURE slot 0: 24-byte reload descriptor; SAMPLER slot 0: 8-byte sampler |
| `EOT_STORE` | TEXTURE slot 0: 24-byte PBE descriptor |

`BG_LOAD` is also the partial-render reload program. `EOT_STORE` is used for
both normal and partial end-of-tile stores; there is no fourth unique shader.
Its Mesa stage is compute because that is how the internal tile store shader
is compiled; dispatch it as the graphics job's end-of-tile program.

Build COUNTS from the program's actual `push_count` and `preamble_gprs`, with
texture counts 0/1/1 and sampler encodings 0/4-COMPACT/0 respectively. Set the
COUNTS unknown field to `0xffff` for both backgrounds, zero for EOT. The
metadata also specifies whether to emit PRESHADER or NO_PRESHADER. No shader
uses scratch or read-only constant storage; the producer rejects such output.

BGRA8 uses an 8-byte-per-sample tilebuffer, 32×32-pixel tile, four 2-KiB shared
blocks. The linear backing image remains four bytes per pixel. Use BGRA
descriptor swizzles, `PBE.stride = byte_pitch - 4`, and
`TEXTURE.stride = byte_pitch - 16`. The oracle uses an odd 67×35 image to expose
pitch errors. Its descriptors and USC streams come from Mesa's actual packer,
allowing the job encoder to compare exact bytes independently.

Generation and disassembly validate compiler output, not firmware submission
or completed rendering. The parent firmware/backend and graphics job assembly
must still supply valid live GPU addresses, queue state, job resources and
completion handling, and verify pixels after actual GPU completion.

The upstream-derived code is MIT; see `NOTICE` and `LICENSE-MESA`.

## Resident encoder API

`resident::initialize(&mut [u8], Config) -> Result<Resident, Error>` writes into
the caller's final resident mapping. It needs **0x400 bytes**, with a GPU base
aligned to 256 bytes, wholly inside the dedicated lower-half user-VM 4-GiB
`usc_base` window. The CPU slice need not share that numerical address or
alignment: stores explicitly encode little-endian bytes, with no typed casts.

| Offset | Content | Bytes used |
| ---: | --- | ---: |
| 0x000 / 0x080 / 0x100 | CLEAR / LOAD / EOT machine code | 50 / 44 / 34 |
| 0x180 / 0x1c0 / 0x200 | CLEAR / LOAD / EOT USC pipelines | 24 / 32 / 24 |
| 0x240 | Reload texture descriptor | 24 |
| 0x280 | Reload sampler | 8 |
| 0x2c0 | Logical RGBA float uniform | 16 |
| 0x300 | EOT PBE descriptor | 24 |

```rust,ignore
use agx_shader_pack::{merge_upper_bits, resident::{self, Config, LinearBgra8}};
let resident = resident::initialize(bytes, Config {
    usc_base, resident_gpu,
    image: LinearBgra8 { gpu_va: image_gpu, width, height, byte_pitch, byte_len },
    clear_rgba_bits: [0x3f800000, 0, 0, 0x3f800000], // opaque red
})?;
let merge_x = merge_upper_bits(width)?;
let merge_y = merge_upper_bits(height)?;
// graphics background <- resident.clear; partial background <- resident.load;
// EOT and partial EOT <- resident.eot. Each has usc and rsrc_spec fields.
```

`usc` is already the window-relative pipeline address **OR 4**; `rsrc_spec` is
the actual Mesa COUNTS encoding. For `CompiledClear`, pipeline region order is
**CLEAR, EOT, LOAD**, whereas this pack's `PIPELINE_OFFSETS` order is
**CLEAR, LOAD, EOT**. Pair the actual addresses/slices with the matching program.
Use `resident.sampler_gpu` and sampler count one. Reserve the parent's additional
64-byte, initially zero scissor/depth-bias slab separately (e.g. at offset 0x400
in a 0x440-byte combined mapping); it is outside `RESIDENT_SIZE` and untouched.

`LinearBgra8` checks dimensions 1..16384, 16-byte-aligned GPU image address and
pitch, pitch at least width×4 and at most 2 MiB, and capacity including AIL's
128-byte layer padding. Resident and image GPU allocations must not overlap.
The API receives no CPU image slice and never accesses pixel data. Initialization
uploads only the existing 128 bytes of compiled shader code once, zeros its
0x400-byte slab, and encodes packets directly. Errors leave the entire buffer
unchanged; extra bytes beyond 0x400 are preserved.

`set_clear_color(bytes, rgba_f32_bits)` subsequently changes only 16 uniform
bytes. Colours must be finite; the GPU handles UNORM clamping. Synchronize
previous GPU use before updating and publish the CPU writes/cache maintenance
before submission. The parent retains the complete allocation owners through
both graphics completion stamps; this encoder does not manage GPU lifetime.

Lower-level `encode_pipeline`, `encode_texture`, `encode_pbe`, and
`encode_sampler` also write directly to caller buffers and preflight inputs.
`resident_oracle.json` is generated by the actual Mesa packer for four relocated
layouts, including the last 1024 bytes of a USC window, odd extents, maximum
dimension, minimum pitch and maximum PBE pitch. Rust tests compare every USC
and image descriptor byte against those independent fixtures.

For a reusable executor, after both previous jobs and required firmware
cache/TLB accesses retire, `rebind_target(bytes, Config) -> Result<u64, Error>`
changes only the texture descriptor, PBE descriptor and 16-byte colour uniform.
Keep the same initialized slab address and USC base. The return value is the new
image's padded required capacity (the initial `Resident.image_required_len` is
a snapshot). `REBIND_RANGES` lists the three modified byte ranges for cache
publication. Code, all USC programs, sampler and the parent's extra64B remain
byte-identical. Update the next job's dimensions, pitch, owner, merge/scissor
values separately; the API neither resets nor rearms live workqueues. No pixels
are copied and no heap allocation occurs. Failed updates preserve the previous
target/colour completely. The two warm-rebinding tests bring the host total to
twelve; all pass, together with `aarch64-unknown-none` library checking.

`merge_upper_bits(dimension)` uses the exact m1n1 `TAN_60 = 1.732051` binary64
constant and one u64 integer division, rounding the final binary32 result to
nearest, ties to even. No FP or softfloat is used. Pre-rounding the constant to
f32 gives a different result for 1790 dimensions, including 67. Tests cover all
1..16384 dimensions against the source's host binary64-division-then-f32 result,
the same integer rounder against host f32 division, and explicit tie/carry cases.
The native AArch64 release assembly for this API contains one `udiv`, integer
instructions and no floating-point instructions or helper calls.

Resident validation on 2026-10-17: all ten host tests and the
`aarch64-unknown-none` library check passed. The fresh Mesa oracle build is
`/nix/store/rlcbw8qall65xrp9zhyr8m5z9gdsar8v-agx-shader-pack-335d5698`;
its original shader/oracle files are byte-identical to the initial build, with
`resident_oracle.json` added. Changes in this follow-up were left unstaged and
uncommitted for the parent integration.

## Verified build

On 2026-10-17, the writable-source host build and an independent Nix build
from the pinned Git input produced byte-identical results for all ten artifact
files, including all three machine-code binaries, disassembly, metadata and
oracle. `verify.py` and the Rust crate's two host tests passed on
`aarch64-darwin`. The Linux recipes are supplied but have not been executed.

| Program | Binary bytes | GPRs | Push halfwords | Scratch / rodata / preamble |
| --- | ---: | ---: | ---: | --- |
| BG_CLEAR | 50 | 8 | 12 | none |
| BG_LOAD | 44 | 8 | 0 | none |
| EOT_STORE | 34 | 2 | 0 | none |

The successful Nix output is
`/nix/store/zvbg8wrlaqscjgmldfz32ydhfgd3gxmf-agx-shader-pack-335d5698`.
These results establish source generation and reproducibility; no hardware
boot, queue submission or pixel readback was performed by this producer task.
