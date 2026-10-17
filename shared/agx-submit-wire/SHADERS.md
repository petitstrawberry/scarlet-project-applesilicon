# Source-based AGX shader integration for M1

Research snapshot: 2026-10-17. This document is the only repository file changed
by this research task. No kernel build input, compiler, generated shader,
firmware image or hardware state was changed. The paths below were inspected;
the proposed compiler integration has **not** been built or executed.

The shortest graphics-clear path is a source-built Mesa host generator for
three internal shader variants, with a small native USC/descriptor emitter.
General WGSL compilation is a separate extension. A firmware bootstrap or an
empty compute completion establishes neither graphics-clear nor WGSL support.

## Revisions and reproducibility

| Source | Inspected revision | Relevant role |
| --- | --- | --- |
| [Official Mesa](https://gitlab.freedesktop.org/mesa/mesa/-/tree/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb) | `335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb` | NIR-to-AGX, internal shaders, USC, image layouts |
| `../scarlet-project-chromebook` | `0a7d1400cc7b195d7cfb636a35028844d81d16ca` | Reproducible host-generated fixed shader pack and symbolic command lowering |
| `../scarlet-project-switch` | `dc7c0b9f06b6b5cd6625ce5e566c710802357953` | Runtime semantic shader compilation, reflection, native resource binding |
| `../sgfx` | `22c0ce20ae5d86869da7ac7c612028163c069010` | Current local SGFX module/IR definitions and Naga frontend |

The sibling files cited below were clean at these revisions, apart from four
untracked Chromebook NV12 binary/disassembly artifacts which were not used.
Switch's shader crate pins SGFX dependencies to
`040dbb5cf42b75489504e1765183d37f6131f54c`; its lock pins Naga `24.0.0`.
Do not silently combine the local SGFX HEAD with a different published core ABI.
The Chromebook producer separately records its own older Mesa revision
`3f1b217baffffa00cb8f53e158713a33e1bd4632`; its machine code is not AGX input.

All proposed source inputs should remain Git revisions with reproducible source
hashes. Shader bytes should be generated from those sources during the build,
not checked in as hardware captures, copied dumps or unexplained hex arrays.

## The three real programs needed for one BGRA8 clear

Mesa's [internal shader generator](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/lib/agx_bg_eot.c)
contains these actual implementations:

| Program | Source generator | Shader operation |
| --- | --- | --- |
| Initial background clear | `agx_build_background_shader`, `AGX_BG_CLEAR` | Load four color components from preamble uniforms, write the color output through tilebuffer lowering |
| Partial-render background reload | Same generator, `AGX_BG_LOAD` | Fetch the existing attachment using pixel coordinates and write it back into the tilebuffer |
| Normal and partial end-of-tile store | `agx_build_end_of_tile_shader`, `AGX_EOT_STORE` | Emit `nir_image_store_block_agx` from the tilebuffer's physical format and byte offset |

EOT is created as a compute-stage NIR shader but is installed as the render
job's EOT program. It is not an ordinary dispatched SGFX compute workload.
The fragment background key disables tilebuffer dependency tracking for this
internal use. Both go through the same AGX compiler after the appropriate NIR
lowering. These operations are source-defined, not substitute fullscreen shaders.

For the initial subset choose exactly one `PIPE_FORMAT_B8G8R8A8_UNORM` color
attachment, one sample, one layer, no depth/stencil, no compression and no spilled
render target. Build the tilebuffer layout using Mesa's own function. Set only
RT0's operation; leave absent targets as `AGX_BG_EOT_NONE`.

The [render pipeline builder](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/gallium/drivers/asahi/agx_state.c#L3052)
forces partial background rendering to **load**, even when the initial pass was
a clear. Its EOT path installs a writable PBE descriptor. Treating the partial
background as another clear would destroy data after an interrupted tile pass.

The [submission builder](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/gallium/drivers/asahi/agx_pipe.c#L1361)
uses the same store pipeline for ordinary EOT and partial EOT. Thus the initial
subset needs three unique compiled programs, not four independently guessed
binaries. The same file's `agx_flush_render` constructs all three pipelines and
terminates the VDM stream; an attachment clear does not require a user VS/FS draw.
It still requires the actual tiler/fragment jobs, scene, TVB and completion path.

## Clear parameters and tilebuffer layout

[`agx_clear`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/gallium/drivers/asahi/agx_pipe.c#L1076)
clamps the logical color for the target format and uploads a 16-byte RGBA value,
aligned to 16 bytes. This is parameter data, not a CPU fill of the image.
For RT0 the background pipeline maps that value at uniform half-slot 4 for
8 half-slots. Its reserved preamble extent becomes 12. Keep the compiler key
and USC mapping consistent; do not turn a four-byte BGRA pixel into the uniform.

[`agx_usc_uniform`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/libagx/libagx_dgc.h#L578)
uses **16-bit half-slot units** and has bounded range/chunk requirements.
The load and EOT variants do not need the clear-color mapping. Use their actual
compiler-reported uniform/preamble requirements rather than copying the clear
variant's counts.

[`formats.c`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/layout/formats.c)
maps BGRA8 UNORM to the R8G8B8A8 channel encoding with UNORM type and U8NORM
tilebuffer format. BGRA memory ordering is handled by format/view swizzles.
[`agx_build_tilebuffer_layout`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/lib/agx_tilebuffer.c)
computes offsets and rounds sample storage to eight bytes. For this one-target
case: RT0 offset 0, sample size 8 bytes, 32x32 uTiles, total tilebuffer 8192 bytes.
The firmware's 2KiB block count is therefore 4. The existing `graphics` encoder
already uses these sizes. Reproduce the same `USC_SHARED` state: one sample,
sample stride 1 in eight-byte units, 8192-byte allocation, 32x32 layout.

## USC and firmware binding: compiler metadata is mandatory

The actual builder sequence is in `agx_build_bg_eot`. Bind the per-variant
uniform/texture/sampler records first, then tilebuffer shared state, main shader,
register allocation and either preshader or no-preshader state. In particular:

| Item | Authoritative value |
| --- | --- |
| Main entry | Compiled GPU allocation plus `info.main_offset` |
| Preshader entry | Same allocation plus `info.preamble_offset`, only if `has_preamble` |
| GPR count | `info.nr_gprs` |
| Uniform and preshader counts | `info.push_count`, `info.nr_preamble_gprs` |
| Texture/sampler counts | Descriptors actually installed by this variant, including reload's sampler |
| Resource specification | Generated `COUNTS` packet, not a fixed hexadecimal constant |

[`agx_compile.h`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/compiler/agx_compile.h)
also exposes binary size, main size, scratch/preamble-scratch, rodata mapping and
shader resource metadata. The current internal-pipeline builder asserts that
these BG/EOT shaders have no rodata. Preserve that invariant or explicitly
implement `agx_usc_immediates`; never omit an unexpected constant section.
Reject unsupported scratch requirements until backing/helper support exists.

[`agx_device.h`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/lib/agx_device.h#L228)
defines `agx_usc_addr` as checked subtraction of the 4GiB-aligned shader base.
The [device allocator](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/lib/agx_device.c)
reserves a dedicated 4GiB USC window. Shader entry fields are 32-bit offsets in
that window. Use explicit checked subtraction, including for USC pipeline
addresses, instead of an unchecked cast of an arbitrary 64-bit GPU VA.

`agx_pipe.c` copies the packed four-byte COUNTS into each firmware `rsrc_spec`.
For a single target its USC pipeline reference carries flag `| 4`; all three
pipelines are allocated with 64-byte alignment. Preserve that observed encoding;
the source itself leaves a TODO about the wider multi-target flag choice.
Do not generalize the single-target flag to arbitrary render-target counts.

The canonical field definitions are generated from
[`genxml/cmdbuf.xml`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/genxml/cmdbuf.xml):
USC_UNIFORM/TEXTURE/SAMPLER, USC_SHARED, USC_SHADER, USC_REGISTERS,
USC_PRESHADER/NO_PRESHADER and COUNTS. Keep generated packing as the oracle for
a checked Rust emitter; preserve packet-size and grouping/address modifiers.
Do not import the CL helper program's USC settings into BG/EOT: their shader
flags and descriptor needs differ.

## PBE store and TEXTURE reload describe the same actual allocation

Both descriptor kinds occupy 24 bytes, but their layouts and stride encodings
differ. The relevant implementations are `agx_batch_upload_pbe` and
`agx_pack_texture` in `agx_state.c`; their definitions are in the XML above.

| Single-layer linear BGRA8 case | EOT PBE | Partial-reload TEXTURE |
| --- | --- | --- |
| Storage reference | Real mapped image base, level/layer offsets | Same allocation and view |
| Format | Channel/type mapping plus inverse storage swizzle | Format swizzle composed with view swizzle |
| Row pitch | Actual linear stride **minus 4** | Actual linear stride **minus 16**, with XML shift modifier |
| Subresource | 2D, level 0, one level/layer | 2D, first/last level 0, depth 1 |
| Compression | Disabled for this subset | Disabled for the same allocation |
| Residency alignment used by Mesa | PBE storage aligned 256 bytes | Texture descriptor storage aligned 64 bytes |

Reload binds texture state at `rt * 2`, and a sampler at slot 0; EOT binds PBE
state at `rt`. For RT0 both start at 0, but do not assume this for MRT.
Use the reload sampler built by Mesa, including pixel coordinates, its LOD and
filter settings; `texelFetch` is not a reason to omit required sampler state.

[`ail_make_miptree` and linear initialization](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/layout/layout.c)
support a linear noncompressed 2D, single-level, single-sample image. An
unspecified pitch is rounded to the 128-byte AIL cacheline; supplied pitches
must be 16-byte aligned. Allocation/layer size includes layout padding.
Validate pitch against width and the actual BO span in our native boundary.
This is a feasible first GPU-clear target without a tiling conversion or a
second image, **provided** kernel image allocation exposes exactly that layout.
This feasibility conclusion is an inference from the source, not a hardware test.
Do not reinterpret an existing private-tiled image as linear or infer display
interchange compatibility from a successful offscreen render.

## Feasible source-build integration

Recommended first implementation, deliberately separate from arbitrary WGSL:

1. Fetch the pinned Mesa Git source in a reproducible native host derivation.
   Add a small C producer that creates the three internal NIR variants and runs
   the same lowering sequence as `agx_compile_bg_eot_shader`. Its current helpers
   are static and coupled to cache/BO upload; expose/refactor the pure compiler
   boundary with a reviewed source patch or maintain an attributed minimal NIR
   builder port. Do not use preprocessor tricks to override `static` or construct
   a fake DRM device to satisfy the cache wrapper.
2. Return compiler bytes and versioned metadata before BO upload. The host tool
   has no DRM/hardware dependency at runtime. Generate the packet packer from
   the same XML and use it as an independent descriptor/USC oracle.
3. Emit a build-produced artifact with source revision, format/tilebuffer key,
   per-program offsets/sizes, compiler metadata and integrity hashes. Preserve
   shader bytes exactly. The generated package is a build output; keep its
   generator, patches and source references reviewable in Git.
4. Install each immutable program once into native executable GPU memory,
   aligned as Mesa's shader uploads require (128 bytes). Cache by complete key.
   Construct USC pipelines using the actual mapped shader base and descriptor
   handles. Kernel submissions continue using validated resource identities and
   bounded relocations, not unchecked userspace firmware pointers.
5. Connect the initial/partial/EOT bindings to the real vertex and fragment
   packets, TVB initialization/barrier and event retirement. Verify full-image
   clear, BGRA channel order and partial reload before advertising GPU clear.

This is not a claim that `asahi_clc` already accepts a BG/EOT key. It is a
different precompilation tool. The precise build graph matters:

| Mesa build input | Fact checked in Meson |
| --- | --- |
| `compiler/meson.build` | `libasahi_compiler`: generated AGX opcodes/builders, NIR algebraic passes, NIR, Mesa util, `idep_libagx`, disassembler |
| `libagx/meson.build` | Generates `libagx.spv` using `prog_mesa_clc`, then C/header bindings with `prog_vtn_bindgen2` |
| `clc/meson.build` | `asahi_clc` links AGX compiler, SPIR-V-to-NIR, NIR and util; supports a system precompiler setting |
| `lib/meson.build` | Full `libasahi_lib` also includes DRM, vdrm, device/BO code and generated helper programs |
| `layout/meson.build` | `libasahi_layout` is a separate target using Mesa util and generated packer |

Therefore do not copy the Chromebook producer's `llvm=disabled` command and
claim it builds current Asahi. Resolve the actual native OpenCL/SPIR-V generator
dependencies, or prove and review an explicit compiler-dependency split. Do not
replace generated headers with stubs. No such build was attempted in this task.

Compiler metadata crossing a future C/Rust boundary should use a small,
versioned explicit record, not `memcpy(sizeof(agx_shader_info))`: that upstream
structure contains C booleans, unions and internal metadata whose layout can
change. Include length/offset bounds, stage, GPR/preamble/push counts, rodata and
scratch requirements. A malformed or unsupported result must fail closed.

## Existing SGFX code to reuse, and what it does not provide

Chromebook's
[`sgfx_compile.c`](../../../scarlet-project-chromebook/shared/adreno-a6xx-shader-pack/artifacts/a618/sgfx_compile.c)
creates NIR in a host tool and invokes Mesa IR3. Its
[`README`](../../../scarlet-project-chromebook/shared/adreno-a6xx-shader-pack/artifacts/a618/README.md)
documents source revision, a narrow Meson target patch, disassembly and metadata
verification. Reuse that reproducibility pattern. Its existing checked-in
Adreno machine code, ISA, state and fixed shader identities cannot implement AGX.
Its current backend explicitly rejects unimplemented programmable operations.

Switch's
[`sgfx-shader-maxwell`](../../../scarlet-project-switch/userspace/sgfx-shader-maxwell/src/lib.rs)
does runtime semantic compilation: SGFX module/stage/entry point -> Naga/TGSI
reflection -> NAK IR -> register allocation/scheduling -> Maxwell machine code.
It rejects unsupported scratch/code sizes. Its
[`programmable` backend](../../../scarlet-project-switch/userspace/sgfx-backend-scarlet-maxwell/src/programmable.rs)
validates stage linkage and bindings and caches compiled pipelines.
Its [code generator](../../../scarlet-project-switch/userspace/sgfx-codegen-maxwell/src/compiler.rs)
produces symbolic resource references; the native side materializes GPU addresses.
Reuse these boundaries and lifetime/cache patterns, not the Maxwell ISA lowering.

For future arbitrary shaders, a feasible **proposed** path is:

```text
SGFX WGSL -> Naga parse + semantic validation -> SPIR-V
SGFX SPIR-V -------------------------------> validated SPIR-V
    -> Mesa spirv_to_nir -> AGX-specific resource/IO lowering
    -> agx_compile_shader_nir -> binary + reflection -> native USC/VDM/PPP
```

The [SGFX shader descriptor](../../../sgfx/crates/sgfx-core/src/ir/shader.rs)
accepts WGSL and decoded SPIR-V words, but construction checks only bounded
structure/text, not full semantics. The
[existing frontend](../../../sgfx/crates/sgfx-codegen-virgl/src/programmable.rs)
parses both using Naga and validates before selecting the entry point. Its parser
is currently private and its output is TGSI-oriented: factor a reusable bounded
frontend/reflection layer instead of pretending TGSI is AGX machine code.
Switch's tests already exercise Naga's SPIR-V writer, including explicit
coordinate-space options. Select and test that convention once for AGX.

Mesa's
[`spirv_to_nir`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/compiler/spirv/spirv_to_nir.c#L7880)
takes stage, entry point, specialization and address-format/compiler options.
[`hk_shader.c`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/vulkan/hk_shader.c)
shows the additional descriptor, explicit-memory and IO lowering, stage-specific
keys and prolog/epilog work. `agx_compile_shader_nir` requires lowered IO; calling
it immediately on newly imported SPIR-V is not a complete pipeline compiler.
Native Scarlet would need its own descriptor-address ABI and bounded lowering,
not the entire Vulkan device object graph. This is more work than the initial
three internal clear programs and should not block their source-built generator.

## Allocation, copy and verification boundaries

Compilation is cold work: cache immutable shader artifacts by source/entry point,
specialization, target features and full layout/pipeline key. The clear color
does not belong in that key. A new clear updates only its small uniform record
and transient bindings. Use caller-owned mapped descriptor slabs and completion-
retired arenas; do not allocate a PMM owner per USC packet or clone command IR.

[`pool.c`](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/lib/pool.c)
suballocates aligned records from 256KiB BO slabs. That is an upstream pooling
example, not a mandated Scarlet allocation size. Retain existing PMM layout/
alignment APIs and measured bounds. One upload of compiled program bytes into
resident executable storage is distinct from repeated image copies. Do not claim
the entire syscall transport is copy-free without measuring its actual path.

Suggested acceptance work, not tests performed here: reproducible source build;
compiler metadata/offset and generated-packer comparisons; independent decoding;
odd-sized linear BGRA8 render/readback with nontrivial pitch; exact endpoint
colors to expose RGBA/BGRA mistakes; a real partial-render reload test; hardware
event/stamp completion and fault retention. Enable only the capabilities those
paths actually pass. General programmable graphics needs separate WGSL/SPIR-V
pipeline, bindings and stage-linkage tests.

Mesa's referenced AGX/layout sources are MIT-licensed, with their original
copyright notices. Preserve those notices in any future source port/producer.
The existing Scarlet project code has its own per-file license; a compiler
integration must record both provenances rather than relabeling upstream code.
