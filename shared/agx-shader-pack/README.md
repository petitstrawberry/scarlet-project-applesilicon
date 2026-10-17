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
