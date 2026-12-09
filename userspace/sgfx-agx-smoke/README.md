# AGX SGFX transfer, Draw and presentation smoke

This executable opens the real AGX SGFX v2 plugin through the upstream
`sgfx-backend-loader` manifest discovery and dynamic loader. It does not link
an in-process fake backend. Default mode checks transfers; explicit `--clear`
adds real clear render passes. `--draw` requests caller-WGSL programmable Draw;
`--present-clear` and `--present` separately exercise native image presentation.

It requires a ready `/dev/gpu0`, `/bin/scarlet-ld`, and the installed pair:

- `/lib/sgfx/scarlet-agx.sgfx-driver`
- `/lib/sgfx/libsgfx_scarlet_agx.so`

The ABI and loader use SGFX `22c0ce20ae5d86869da7ac7c612028163c069010`;
core IR uses `040dbb5cf42b75489504e1765183d37f6131f54c`, matching the plugin.
Native GPU and handle APIs use Scarlet
`407a0f46f9ed46ee09bf6fdb5bebea35ac3f40c0`.

Build through the official project image recipe, which supplies the Scarlet
loader's dynamic-import linkage and installs the actual audited executable:

```sh
cargo scarlet image --project projects/aarch64-apple-limine-full
```

Use `/bin/sgfx-agx-smoke` from that image. A standalone Cargo check proves type
compatibility only; an arbitrary standalone release ELF is not an image input.
The executable must retain dynamic JUMP_SLOT imports for exactly `dlopen`, `dlsym`
and `dlerror`, supplied by `/bin/scarlet-ld`. Do not silence unresolved imports
with linker ignore flags. The plugin's `programmable` feature additionally needs
the genuine source-built Mesa runtime archive in the official recipe.

On the Scarlet shell:

```sh
/bin/sgfx-agx-smoke /dev/gpu0 /lib/sgfx
```

Both arguments are optional. For a different installed driver directory, pass
it as the second argument. To require real GPU clear jobs as well:

```sh
/bin/sgfx-agx-smoke --clear /dev/gpu0 /lib/sgfx
```

`--clear` requires the actual kernel `GPU_CLEAR_JOB` capability, READY state,
native QUEUE and transfer support, a 64-byte clear-only command limit (512
when the native Draw feature is also advertised), backend identity
`scarlet-agx-g13g`, and the exact supported AGX dialect token/version/features.
Missing support is a failure; there is no CPU clear or fallback. The pinned
public SGFX ABI has no dedicated clear capability bit; its general RENDERING
and ASYNC flags remain off. A read-only native capability query gates this
test, while resource creation, every job and readback use the real SGFX loader
and plugin exclusively. Plugin whole-batch preflight independently admits
the native clear transport.

The ELF interpreter supplies the only undefined
symbols (`dlopen`, `dlsym`, `dlerror`); the executable has no DT_NEEDED dependency
on a different SGFX backend.

The test records canonical borrowed SGFX IR and checks:

1. A real 32913-byte logical buffer write at offset 16375 with 271 bytes,
   crossing the 16 KiB boundary, completes through an accepted receipt.
2. A nonuniform 73×67 BGRA8 image uploads with a 303-byte input stride and
   reads back with a 309-byte output stride. Its native pitch is 320 bytes,
   so its allocation spans multiple GPU pages.
3. A 37×23 patch at (11,7), with a 161-byte input stride, preserves every
   untouched image pixel. A separate 51×41 readback at (7,5) preserves every
   destination byte outside the requested coordinates.
4. Row padding and 32 allocation canary bytes remain unchanged. Source slices
   omit trailing stride padding after their final row.
5. A native image duplicate is adopted, queried with the real `gpu-raw` API,
   and closed. Logical image/buffer retirement is synchronized, the session,
   context and device are dropped, and the retained receipt still completes.

Clear mode additionally gives the image `RENDER_ATTACHMENT` usage and performs
two separate real jobs. Before **each** job, it re-uploads and verifies the
nonuniform original image. Each clear recording contains only canonical
`BeginRenderPass(LoadOp::Clear, StoreOp::Store)` and `EndRenderPass`, targeting
the full 73×67 image with one BGRA8 attachment and no depth or draw commands.
The two expected BGRA colors are `[203, 91, 17, 247]` and `[79, 37, 231, 113]`,
converted to normalized RGBA only for the recorded clear color.

Each accepted receipt must reach COMPLETE before subsequent transfers. After
each clear, full and 51×41 partial readbacks compare every returned pixel
against the known color and verify every untouched destination pixel, 17-byte
row padding and 32 allocation canary bytes. The second color differs in all
channels, exposing stale first-job output. The last clear receipt remains live
through resource/session/device cleanup. No expected image is constructed on
the CPU; comparison uses four scalar expected bytes.

Each successful job prints `SGFX_AGX_SMOKE_CLEAR_JOB_OK`; both must pass before
`SGFX_AGX_SMOKE_CLEAR_PASS jobs=2 73x67`. Overall success still requires the
existing cleanup check and final `SGFX_AGX_SMOKE_PASS` marker. Default transfer
mode retains its existing checks and markers.

An optional size sweep keeps the **same context, session and resource table**
through the baseline clear test and three new image targets:

```sh
/bin/sgfx-agx-smoke --sweep /dev/gpu0 /lib/sgfx
```

`--sweep` includes the existing two-color 73×67 clear baseline; specifying
`--clear --sweep` has the same effect. It uses the same strict native
GPU_CLEAR_JOB/QUEUE/dialect gate and real SGFX loader. The subsequent targets
are 129×97, 2049×33, then 31×19, with native pitches 576, 8256, and 128 bytes.
These exercise pitch/target rebinding, larger tilemap/TPC arena requirements,
and reuse after growth. Kernel diagnostics establish whether capacity growth
and GPU VA remapping actually occurred; the smoke itself checks the resulting
image content and native metadata, without reading internal GPU addresses.

Each new target is added through the official resource snapshot and
`sync_resources` before it is referenced. Export/query forces native allocation
while the previous target remains live, and their resource identities must
differ. The old sweep target is then retired through another snapshot. The
third target reuses a previously retired resource-table slot at a new generation.
The original 73×67 target stays live until final cleanup.

Each sweep target receives two asymmetric clear colors. Before **each** job,
a nonuniform image is uploaded through canonical SGFX IR and fully verified.
A separate canonical full-image Clear/Store pass must complete before its
full readback is compared. Every pixel, 17 bytes of destination row padding,
32 prefix guard bytes and 32 allocation tail guard bytes are checked. Input
stride is `width*4+11`; output stride is `width*4+17`. Per-target input/output
allocations are cold test data, with no staging copy or full expected image.

Sweep logs include `SGFX_AGX_SMOKE_SWEEP_TARGET` and six
`SGFX_AGX_SMOKE_SWEEP_JOB_OK` lines, followed by
`SGFX_AGX_SMOKE_SWEEP_PASS targets=3 jobs=6`. The complete run therefore has
eight real clear jobs including the baseline; overall success still requires
cleanup and the final `SGFX_AGX_SMOKE_PASS`. The final sweep receipt is retained
through session/context/device destruction.

Success prints `SGFX_AGX_SMOKE_PASS` and exits zero. Failures print
`SGFX_AGX_SMOKE_FAIL: ...` and exit nonzero, including unsupported capabilities,
partial submissions, failed waits, pixel mismatches or dynamic-loader errors.
The buffer's contents cannot be read through this plugin's v2 table; its write
is checked by the native control result and completion, not a claimed content
comparison. Image bytes are compared against the deterministic input formula.

There are only input pixel buffers, a fixed buffer-write payload and one reused
readback allocation; no extra expected-image or upload staging allocation is
created by the test. Metadata snapshots and canonical command words are the
normal cold-path SGFX allocations.

Host tests execute the actual fixture IR and comparison code without issuing
Scarlet syscalls. They verify balanced full-image clear/store IR for both
colors, explicit CLI selection, and rejection of unwritten or stale old data;
they do not emulate GPU clear pixels:

```sh
cargo test --locked --manifest-path userspace/sgfx-agx-smoke/Cargo.toml
```

Building and host-testing this crate does not execute it on hardware.

## Caller-WGSL Draw

```sh
/bin/sgfx-agx-smoke --draw
```

This requires the real native Draw capability and a plugin built with its real
Mesa compiler. It records the application WGSL in `src/draw.rs`, with named
`triangle_vertex` / `triangle_fragment` entry points, no vertex buffer or bindings,
and three different vertex colors. Two canonical Clear/Store + programmable Draw
passes use the same pipeline and two asymmetric background colors. Failure to
compile or execute is a failure; no clear-only or fixed-shader replacement exists.

After each real COMPLETE receipt, full and partial strided readbacks check three
interior pixel centers against independent barycentric RGB values and six
background points. RGB tolerance covers interpolation/UNORM rounding; alpha is
exact. Prefix/suffix guards, row padding and all bytes outside a partial readback
must remain untouched. The checker observes point samples; it does not generate
or upload a CPU-rendered expected image. `SGFX_AGX_SMOKE_DRAW_PASS` requires both
jobs and all checks. Host tests validate the oracle and actual canonical recording,
not GPU execution.

## Direct GPU-image presentation

```sh
/bin/sgfx-agx-smoke --present-clear
/bin/sgfx-agx-smoke --present
```

`--present-clear` renders actual GPU clear passes and never enables/claims Draw.
`--present` implies `--draw`, runs the small-image Draw/readback proof first, then
renders full-canvas caller-WGSL images for presentation. Both modes require the
plugin's native PRESENTATION capability and a ready BGRA `/dev/display0`.

The test opens an ordinary display handle and uses the public SDK's
`DisplayInfo`, `DisplayPresentImage` and official display controls. No CPU scanout
mapping or image copy is constructed. Two distinct SGFX images match the exact
current display canvas; each exported handle is the actual owned native GPU image,
with PRESENTABLE usage, linear BGRA, 64-byte pitch and 16 KiB backing alignment.
Four frames alternate images 0/1/0/1. The current front is never rewritten.

Each frame waits for the real SGFX COMPLETE receipt before issuing
FULL_FRAME|SWAPCHAIN_BUFFER presentation; the successful display call observes
the matching hardware D589 flip completion before the previous image is reusable.
An error stops all reuse/flip attempts; kernel owners retain unresolved scanout
backing independently of userspace handle destruction. On success the test
restores the native framebuffer with the official DISPLAY_PRESENT control before
retiring either SGFX output image. Success markers distinguish PRESENT_CLEAR from
PRESENT_DRAW. Hardware proof must come from executing the audited image, not from
host lifecycle tests or a successful build.
