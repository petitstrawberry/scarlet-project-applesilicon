# Scarlet AGX SGFX plugin

`libsgfx_scarlet_agx.so` implements the complete SGFX C ABI v2 table for the
`scarlet-agx-g13g` kernel device. It uses the native transport in
`../sgfx-backend-scarlet-agx`; it does not issue Scarlet syscalls on a host build.

Implemented operations:

- Device/context admission against the validated AGX version 1 feature dialect.
- Backend-owned ResourceTable snapshots and generational native resource caches.
- Native BGRA8, one-level, one-layer images with transfer usage; native buffers.
- Whole-batch `WriteTexture` and `WriteBuffer` validation and native execution.
- Full-image BGRA8 clear passes through the native GPU clear operation, only
  when the admitted native context reports GPU clear and a working queue.
- Duplicated native image handles, owned BGRA image import and release.
- Native readback, preserving source rectangle coordinates in the destination.
- Synchronous submit receipts with correct rejection and partial-failure states.

The adapter advertises only native image upload/readback capabilities that the
admitted context actually reports. Clear-only execution does not set SGFX's broad
`RENDERING` capability. PRESENTATION additionally requires the native kernel
presentation bit and a successfully queried, supported BGRA display canvas. The
image callback exports a real owning native GPU image duplicate with PRESENTABLE
usage; presentation uses the official display API outside this ABI table, without
pixel copies. Asynchronous SGFX submission and compute remain unsupported. The
default build supports clear/transfer and admitted image export; the optional
programmable path is described below. A batch containing any
unsupported operation is rejected before native allocations or pixel/buffer
mutation. No software rendering fallback is provided.

A supported clear pass has one BGRA8 color attachment, no depth attachment,
the complete image as its render area, `LoadOp::Clear` and `StoreOp::Store`.
The complete command stream must have balanced, non-nested Begin/End pairs;
transfers are allowed only outside passes. The original four finite RGBA floats
go directly to the native operation, without constructing or uploading pixels.
Native queue submission must retire before a later transfer or receipt completion.
The kernel must advertise the clear feature only after actual GPU job support is
available; this adapter does not infer it from memory or transfer readiness.
Internally the native transport uses an owned asynchronous submission and waits
on its completion capability. SGFX calls remain synchronous and do not advertise
`ASYNC`. A failed or unobservable completion does not establish GPU quiescence;
the independent kernel worker retains the submission and physical owners on fault.

Commands are walked directly from borrowed canonical SGFX words in three passes:
validation, preparation of missing resources, and execution. Original upload
slices go straight to the native transport. No command clone or upload staging
allocation is constructed. Images and buffers remain attached in their owning
context between calls, avoiding per-transfer attachment allocations. New and
retired resources allocate only on cold paths; submit allocates one independent
terminal receipt. Native transfer limits (64 MiB per operation) are preflighted.

Native calls are synchronous. A failure after mutation may have started returns
a partial receipt and poisons the session. A failed metadata synchronization also
poisons the mirror, because the core snapshot importer can have applied a prefix.
Receipts contain immutable terminal state and outlive sessions and contexts.
All opaque allocations are destroyed inside this library.

Build and validate:

```sh
cargo test --manifest-path userspace/sgfx-backend-scarlet-agx-plugin/Cargo.toml
cargo build --release --target aarch64-unknown-scarlet \
  --manifest-path userspace/sgfx-backend-scarlet-agx-plugin/Cargo.toml
```

The native artifact is under `target/aarch64-unknown-scarlet/release/` in this
crate. The flake's `sgfx-backend-scarlet-agx-plugin` package builds and audits
the DSO, and the project's `bundles/sgfx-agx.nix` installs it and the
descriptor under `/lib/sgfx`.

Host tests exercise the actual canonical command recordings and ResourceTable
importer with a syscall-free test transport. They check validation before side
effects, unchanged source addresses, persistent resource reuse, readback bounds,
generation retirement, import ownership, partial failure, C output initialization,
negotiation and concurrent receipt observation. Clear tests spy on native calls
and original scalar bits; they do not emulate rendering or fill pixels. They
cover feature rejection, pass balance, unsupported draw rejection before clear,
native failure, execution ordering and resource reuse. These tests do not
establish hardware execution or rendering support.

The boundary validation follows the Scarlet Maxwell SGFX plugin in
`scarlet-project-switch` (petitstrawberry, GPL-2.0-only).

## Programmable Draw

`--features programmable` links `sgfx-shader-agx` with the real source-built Mesa
compiler. It also requires the negotiated native `GPU_DRAW_JOB` feature. Enabling
this Cargo feature alone does not prove GPU execution or add broad SGFX capability
flags. The caller's WGSL/SPIR-V and selected vertex/fragment entry names are passed
to the compiler unchanged; there is no fixed shader substitution or CPU renderer.

The first native contract admits one non-indexed, single-instance TriangleList
Draw per full BGRA8 clear/store pass, replace blending, all color channels, no
culling or depth, no vertex buffers, bindings or push constants. Explicit viewport
and scissor must equal the full image. The compiler independently validates its
supported shader interfaces. Whole-batch preflight rejects unsupported state and
the native vertex-count limit before allocation, compilation or prior uploads.

At EndRenderPass the plugin submits the requested clear and Draw as one GPU job.
An empty pass retains the existing clear operation. Program preparation occurs
before execution; compiler failure permits retry without applying earlier pixel
or buffer uploads. A native mutation failure poisons the session.

At SGFX revision `040dbb5`, program identities are immutable, append-only,
table-qualified indices, bounded to 256 definitions. The cache uses the complete
pipeline ID. The public shader getter copies a module on a cold miss only; a
combined VS/FS module is copied once. Hot Draws borrow the cached program without
source lookup/copy, compilation, code upload or pipeline-state allocation. Each
program owns its non-CPU-visible CodeBuffer, context, metadata and coefficient
bytes. The fixed 512-byte stack packet carries metadata and bounded coefficients,
with no code payload or userspace GPU address. Existing receipt allocation remains
per submission. Hardware evidence is recorded separately from host dispatch tests.

```sh
cargo clippy --manifest-path userspace/sgfx-backend-scarlet-agx-plugin/Cargo.toml --all-targets --features programmable -- -D warnings
```
