# Scarlet AGX SGFX plugin

`libsgfx_scarlet_agx.so` implements the complete SGFX C ABI v2 table for the
`scarlet-agx-g13g` kernel device. It uses the native transport in
`../sgfx-backend-scarlet-agx`; it does not issue Scarlet syscalls on a host build.

Implemented operations:

- Device/context admission against the exact AGX version 1 transfer dialect.
- Backend-owned ResourceTable snapshots and generational native resource caches.
- Native BGRA8, one-level, one-layer images with transfer usage; native buffers.
- Whole-batch `WriteTexture` and `WriteBuffer` validation and native execution.
- Duplicated native image handles, owned BGRA image import and release.
- Native readback, preserving source rectangle coordinates in the destination.
- Synchronous submit receipts with correct rejection and partial-failure states.

The adapter advertises only native image upload/readback capabilities that the
admitted context actually reports. Rendering, presentation, asynchronous GPU
jobs, shader programs and non-transfer IR operations are unsupported. A batch
containing any unsupported operation is rejected before native allocations or
pixel/buffer mutation. No software rendering fallback is provided.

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
crate. Installation in a project image is intentionally left to the project
manifest once the matching kernel native resource contract is present.

Host tests exercise the actual canonical command recordings and ResourceTable
importer with a syscall-free test transport. They check validation before side
effects, unchanged source addresses, persistent resource reuse, readback bounds,
generation retirement, import ownership, partial failure, C output initialization,
negotiation and concurrent receipt observation. They do not establish hardware
execution or rendering support.

The boundary validation follows the Scarlet Maxwell SGFX plugin in
`scarlet-project-switch` (petitstrawberry, GPL-2.0-only).
