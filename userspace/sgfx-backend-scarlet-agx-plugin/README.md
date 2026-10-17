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
`RENDERING` capability. Presentation, asynchronous submission, draws, pipelines,
shader programs and compute dispatch remain unsupported. A batch containing any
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
crate. The project-local `bundles/sgfx-agx.toml` recipe rebuilds and audits the
current sources before installing the DSO and descriptor under `/lib/sgfx`.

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
