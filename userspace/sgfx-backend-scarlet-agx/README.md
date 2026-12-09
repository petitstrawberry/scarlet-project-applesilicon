# Native AGX transport sidecar

This is a library for the parent's SGFX plugin, not a cdylib or a plugin table.
It implements native device discovery, response validation, owning resource
allocation and syscall-free AIL BGRA8 layout/transfers. It has no
rendering/clear/draw implementation, command dialect, firmware interface,
CPU renderer, or SGFX capability advertisement.

Dependencies are pinned to Scarlet `ca2145bdbae8f3dd0548d04de04724331492c898`
and sgfx-core `040dbb5cf42b75489504e1765183d37f6131f54c`.

## Parent integration

On `target_os = "scarlet"`, use:

- `Device::probe(path, expected_backend_id)` to inspect a validated snapshot,
  including unavailable/lost state. The parent supplies its actual kernel
  identity; this library invents neither an AGX ID nor a hardware-info schema.
- `Device::open(path, expected_backend_id)` to own a connection to a ready,
  exact-match backend. A ready memory-only backend needs no queue or dialect.
- `Device::query_info()` to refresh state against the initial identity.
- `Device::allocate_buffer(byte_len, cpu_visible)` for a real native allocation.
- `Device::allocate_bgra_image(extent)` for a real single-level BGRA8 allocation
  with transfer-source/destination usage. It requests neither rendering nor
  presentation. Backend-selected layout and modifier remain unchanged.

Both allocation methods re-query readiness/memory support, then perform real
generic controls. Explicit native results, ABI versions, echoed descriptors,
tokens, allocation bounds and follow-up metadata are checked. Successful child
handles are owned before further validation, so metadata failures close them.
Handle zero is valid. Buffer/image handles close through Scarlet's RAII owner;
they are independent of this userspace connection's lifetime.

`Admission` describes native state only. Its reported queue limit and kernel
support bits are not SGFX rendering capabilities or approval of any dialect.
The parent must keep rendering, presentation, depth, programmable graphics and
async SGFX bits clear until it implements those paths. Image allocation alone
does not establish upload/readback support. Upload/readback are intentionally
absent from the native transport: those generic controls require a real native
context, which requires an implemented execution dialect. This sidecar does
not fabricate one. The pure layout helper below handles byte storage directly
when the owner already has a matching mapping and CPU-access authority.

Host builds contain pure validation, layout/transfers and SGFX types. Native calls,
including handle destruction, are compiled exclusively for Scarlet. Device
identity checks reject oversized lengths before slicing; they never use the
gpu-raw accessors that clamp malformed lengths. Unknown result/state/support
values fail closed against the pinned ABI. Native compile-time assertions tie
the pure validator's constants to gpu-raw.

The native wrapper adds no userspace collections or resource-payload copies.
Only fixed-size query/request records are moved. The pinned native `Gpu::open`
path does allocate a temporary NUL-terminated filename, and handle adoption
performs object-info queries. Resource backing allocation occurs in the kernel.
The pure transfer helper makes one direct scatter/gather of pixel bytes with
no staging buffer or allocation. This makes no claim of zero kernel allocation
or zero copying in a future submission path. Neither module maps buffers or
establishes CPU/device coherency.

## BGRA8 layout and SGFX upload preparation

`layout::Bgra8Layout` specializes pinned Mesa AIL for uncompressed BGRA8,
one level, one layer and one sample. Its writable-image allocation is aligned
to 16 KiB; its level end is aligned to 128 bytes. It supports:

- `Tiling::Gpu`: AIL_TILING_GPU, with 64×64 BGRA8 tiles and the small-image
  power-of-two rule.
- `Tiling::Twiddled`: AIL_TILING_TWIDDLED, with power-of-two allocation and
  square Morton tiles along the image's major axis.

The two modes are distinct. The helper must not be applied to a native image
merely because it is BGRA8. The parent must establish the exact tiling and
layout contract; native image modifiers are neither guessed nor replaced.
Compressed images, multisampling, additional mip levels and array layers are
outside this helper's implemented subset. The 16384-pixel dimension bound is
from AIL's bit-spreading range, not a device capability claim.

Integration for a borrowed SGFX `TextureWrite`:

```rust
let layout = Bgra8Layout::new(extent, Tiling::Gpu)?;
let plan = layout.preflight_write(&write)?;
// Before batch execution, also check backing size/layout/identity and every
// other command. The owner must provide quiescent, CPU-visible backing.
plan.upload_into(mapped_backing)?;
```

`preflight_write` checks the region, source pitch/length and mip/layer selection
without cloning command data or touching pixels. The returned `UploadPlan`
borrows the original source and layout. `upload_into` validates the backing
size before mutation and writes each BGRA pixel once, directly to its tiled
address. `readback_into` gathers directly into caller storage after validating
both spans. Byte slices permit unaligned source/destination pointers and row
pitches. Source row padding is skipped; destination padding and untouched
pixels are preserved. Trailing stride padding after the last row is optional.
The caller owns initialization of unuploaded image padding.

References at Mesa `335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb`:

- [layout.c](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/layout/layout.c):
  `ail_initialize_gpu_tiled`, `ail_initialize_twiddled`, writable layer alignment.
- [layout.h](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/layout/layout.h):
  `ail_space_bits`, AIL modes and size limits.
- [tiling.cc](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/layout/tiling.cc):
  tile-row addressing and the incremental Morton walk.
- [test-twiddling.cpp](https://gitlab.freedesktop.org/mesa/mesa/-/blob/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi/layout/tests/test-twiddling.cpp):
  independent bit-loop reference used in host tests.

MIT attribution is retained in `LICENSE-MESA` and the derived source headers.

## Verification

```sh
cargo test --offline --manifest-path userspace/sgfx-backend-scarlet-agx/Cargo.toml
cargo check --offline --manifest-path userspace/sgfx-backend-scarlet-agx/Cargo.toml --target aarch64-unknown-scarlet
```

Host tests exercise response policy without executing any Scarlet syscalls.
They also compare tiling and direct transfers to the Mesa reference, including
NPOT/tiny/rectangular images, tile crossings, partial writes, padding, exact
last-row spans, 16384×16384 layout arithmetic and failure before mutation.
Native checking requires the Scarlet Rust toolchain and target standard library.

## Native context and transfer implementation

This section supersedes the discovery-only native integration notes above.
The native implementation now pins Scarlet
`78761c24e5f1b4f15d802bd136c79ab29f302148`; its buffer transfers use the official
`gpu_raw::GpuContextUploadBuffer::new` request and
`commands::GPU_CONTEXT_UPLOAD_BUFFER` constant through the owned native context.
There is no duplicated wire structure or private numeric control opcode.
The native module now implements the kernel's actual resource/transfer dialect:
backend identity `scarlet-agx-g13g`, dialect index zero, token
`0x4147580000000001`, and the exact 16-byte `TRANSFER_DIALECT_INFO` descriptor
(`AGX1`, little-endian version one, little-endian feature bits one).
`Device::create_context(&TRANSFER_DIALECT_INFO)` validates the complete query,
echoed creation fields and a follow-up context query before returning ownership.
No queue or rendering support is inferred from context creation.

The SGFX plugin keeps native attachments in its resource table:

- `Context::bind_image` / `unbind_image` and `bind_buffer` / `unbind_buffer`
  perform real capability attachment and detachment. The caller retains the
  native owners; the kernel context retains attached backing until retirement.
- `Context::upload_bgra` and `readback_bgra` operate on already attached images.
  Upload starts at the source slice origin. Readback writes at the rectangle's
  original image coordinates in the destination, as required by the native ABI.
  Bounds, strides and exact last-row spans are checked before controls run.
- `Context::write_buffer` borrows the original payload for the context-scoped
  native buffer upload control. The kernel owns direct backing access and the
  cache clean. It creates no userspace mapping or staging buffer. Offset and
  length are bounded by the logical resource size, excluding allocation padding;
  a request is non-empty and at most 64 MiB. Success requires a complete uploaded
  byte count and unchanged echoed request fields. A failed usercopy can leave a
  written prefix; errors do not promise rollback.
- `Context::attach_image` and `attach_buffer` provide stack-only borrowed RAII
  guards for callers without a persistent resource table. Explicit `detach`
  exposes retirement errors; guard destruction attempts remaining detachment.
- `Device::import_bgra_image` consumes an owning `NativeHandle` on every path.
  It validates extent, transfer usage, token and immutable linear BGRA layout.
  Attachment then validates backend/device authority. `Image::duplicate_handle`
  returns one independent owning capability without copying image contents.

Native images use modifier zero, one uncompressed BGRA8 plane, 64-byte row
pitch alignment and 16 KiB backing alignment. A mismatching layout fails rather
than applying the pure AIL helper or converting pixels. Transfer capability
methods require both admitted kernel support bits and the verified dialect
feature. Resource creation and transfers contain no userspace payload clone,
pixel staging allocation or CPU rendering path. Kernel native controls own
coherency; no direct-map cache maintenance is attempted by userspace.

`policy` is also available to host builds. The native transport calls these same
pure functions for dialect, layout, coordinate, strided-span and buffer-range
admission. Its host unit tests execute the native policy without issuing any
Scarlet syscall or defining a second copy of the checks. The native wire types
and calls themselves are compiled against the Scarlet target.

## Bounded native GPU-clear transport

`Device::create_supported_context()` (also `create_native_context()`) negotiates
the actual descriptor and admits only the known feature sets one and three.
The original `create_context(expected)` still checks the caller's exact bytes.
The shared `agx-submit-wire::native` module defines both negotiation and command
encoding, so this library does not invent a second wire layout.

`Context::supports_gpu_clear()` (also `supports_clear()`) requires the real
GPU-clear descriptor feature, generic native QUEUE support and a validated
async queue whose reported command limit is exactly 64 and pending capacity
is exactly one. The official `GPU_QUEUE_QUERY_ASYNC` response is required;
legacy queue support alone never admits clear. Queue creation and metadata
queries run once when admitting the context. A transfer-only kernel creates no
queue and retains the previous image upload/readback behavior.

`Context::clear_bgra(&image, full_image_rect, rgba)` uses the already attached
image token and one stack-resident 64-byte packet. It sends the official generic
`GpuQueueSubmitAsync` request and validates all response fields. The kernel must
resolve that token in the submitting context, validate immutable BGRA8 extent,
TRANSFER_DST usage and backing, reserve GPU access, publish the real job and
retain an owned `GpuSubmission` through an independently driven worker. That
submission owns the physical backing, including across faults and timeouts;
metadata references alone are insufficient. The command
accepts no GPU VA, firmware pointers, shader bytes or indirect payloads.

Acceptance transfers the completion authority independently of the admission
result; handle zero is valid. The library adopts it before validating other
response fields, then queries the official `GpuCompletionInfo` and polls the
read-only handle without driving the kernel queue. The caller blocks until
terminal observation. Only COMPLETE with no failure returns success. FAILED
does not certify GPU quiescence. Failed admission with acceptance, malformed
responses and observation errors never imply cancellation or safe replay.
Dropping a completion, queue or context does not release the worker's retained
physical owners. There is no fallback to legacy synchronous queue submission.

The command's image token is the context attachment token returned by
`GPU_CONTEXT_ATTACH_IMAGE`, not `Image::token()` from the immutable resource
query. A context-local sorted registry caches the actual attachment tokens for
images and buffers. Each owning wrapper receives one checked, never-reused
private lookup key on allocation/import. Neither backend resource IDs nor
reusable native handle numbers identify registry entries. Separately imported
duplicates have separate wrapper keys and native attachment references.
Initial bind reserves metadata capacity before the control call; repeated bind checks that
the returned token remains nonzero and stable and tracks matching detach
references. Final detach removes the entry, so a later rebind may receive a
different token. A clear performs only a binary lookup and allocates nothing.
Unexpected token changes or uncertain attachment/detachment responses make the
registry unusable instead of submitting a stale token. Context calls remain
externally serialized, as required by the SGFX object ABI.

The initial operation accepts only the complete image, with dimensions up to
16384. All finite RGBA f32 component bits are preserved, including finite values
outside [0,1]; format conversion/clamping belongs to the kernel GPU encoder.
There is no userspace pixel conversion, image copy, CPU clear loop or staging
allocation. The pinned generic kernel queue transport still copies the bounded
64-byte command into owned command storage; this is not a claim of zero kernel
allocation. Queue result errors do not guarantee rollback.

This narrow operation does not establish arbitrary draw, presentation, depth
or programmable-graphics support. The SGFX plugin keeps the broad RENDERING
and ASYNC capabilities clear because its clear API waits synchronously.
Kernel queue/feature advertisement remains gated
on its actual connected and verified hardware executor.

## Cached compiled storage for Draw integration

`CodeBuffer::upload(&Device, Rc<Context>, &[u8])` creates a cold cache entry
using the existing generic allocation/attachment/upload controls. Its backing
is explicitly **not CPU-visible**: a CPU-visible generic buffer may have a
persistent writable userspace mapping, which would bypass upload controls and
the backend CPU/GPU access gate. The wrapper keeps its buffer capability private
and exposes no raw handle, mapping, re-upload, or detachable buffer reference.
Replacing compiled storage creates a new entry with a never-reused wrapper
`generation()`, independent of SGFX resource indices and native handle reuse.

Upload borrows the original compiled bytes and copies them directly once into
kernel-owned backing, with no userspace staging. The official kernel upload
acquires the backend CPU-access guard, copies and cleans to PoC, then releases
the guard. This is not a zero-copy upload. A failed/partial upload cannot escape
as a successful cache entry: the already-installed owner detaches during error
cleanup while its buffer and context are still live.

`range(offset, byte_len)` returns a stack-only `CodeBufferRange` borrowing the
owner. It validates nonempty logical bounds (excluding allocation padding),
resolves current context attachment authority, and allocates or copies no code.
The view exposes scalar range/generation metadata and the actual context token;
`belongs_to(&Context)` permits callers to reject cross-context resources before
submission. Dropping the entry detaches before either native owner closes.
Kernel-owned accepted submissions must independently retain physical owners,
GPU mappings and the global CPU/GPU gate until retirement or quarantine.

This storage helper does not admit shaders, validate instruction/graphics ABI
metadata or submit Draw. Those require the parent-owned bounded Draw wire and
kernel implementation. Kernel code admission must independently reject backing
that permits CPU mappings; userspace wrapper discipline alone is insufficient
against raw clients. Immutable buffer creation flags were published in Scarlet
`1278d52f91cbe3a3a2ddd3f6c3193f800b496b72` (`GpuBufferCreateInfo.flags`,
`with_flags`, `cpu_visible()`) to enable that backend check without changing mmap
policy for other buffers. The per-job kernel mapping is expected to be GPU
read-only, with pointers constructed from validated offsets rather than a
userspace GPU VA. No shader substitution or CPU rendering is implemented.

## Bounded native Draw transport

`Context::draw_bgra(image, rect, clear_rgba, &code_range, &metadata,
&coefficients, first_vertex, vertex_count)` encodes the shared 512-byte
`DrawCommand` containing a combined full-image clear and TriangleList Draw.
Resource tokens come from this context's actual image/code attachments;
cross-context code owners are rejected. The shared encoder validates stage
bounds, metadata, coefficients and draw limits before the first native call.
No compiled code/source bytes or userspace GPU addresses enter the packet:
it carries the code attachment token and checked offset/length. Up to 256
coefficient bytes are copied into the bounded command, distinct from the
persistent code payload. The kernel constructs executable pointers from its
mappings and validated metadata.

`supports_draw()` requires the real negotiated `GPU_DRAW_JOB` feature, QUEUE
support and admitted owned async queue. Such a queue must report exactly 512
bytes consistently in device/create/query/async admission; clear-only queues
still require exactly 64 bytes. The smaller clear commands remain usable
after Draw admission. A larger limit alone never enables Draw. Submission
uses the official owned async ABI and waits for terminal COMPLETE, preserving
response echo and independently retained physical-owner checks.

This transport implementation does not establish hardware proof or public
SGFX capabilities. Compiler integration, kernel execution and actual Draw
tests are coordinated separately. No broad programmable graphics or
presentation capability is inferred merely from these methods existing.

BGRA allocation now requests the actual combined usage `0x2b`:
RENDER_TARGET, PRESENTABLE, TRANSFER_DST and TRANSFER_SRC. The kernel-selected
linear layout/backing remains the same; neither a presentation copy nor a
second allocation is introduced. Creation/query echoes must preserve the exact
usage. `Context::supports_presentation()` reads the actual native PRESENTATION
execution bit, independently of these usage flags. The plugin must additionally
open/query a ready real display and await native GPU completion before flipping
an exported native image through the display's swapchain API. An image handle
duplicate retains actual generic kernel backing ownership; it is not a copied
framebuffer or a userspace GPU address.
