# M1 G13 native AGX driver

The t8103 driver registers `/dev/gpu0`, boots the paired iBoot firmware,
services RTKit/application rings, and exposes native buffer/image allocation
and linear BGRA8 upload/readback through the installed SGFX v2 plugin.

On 2026-10-17, an M1 MacBookPro17,1 with firmware 13.5 completed a real
shader-free CDM termination in execution VM 1. Its CPU stamp reached `0x100`.
The SGFX dynamic-loader transfer smoke also passed on that machine, including
strided image upload, partial patch/readback and a 16 KiB-crossing buffer write.
See [HARDWARE.md](HARDWARE.md) for the exact commands and evidence.
A boot-owned real GPU clear also passed: all 73×67 magenta pixels, row padding
and allocation-tail bytes matched after both vertex/fragment stamps completed.
The SGFX clear executor passed eight real jobs across four image sizes,
including arena growth, target remapping and a smaller target after growth.
Draw and presentation remain disabled. A firmware handshake alone is insufficient.

`FirmwareResources::from_device` accepts only `apple,agx-t8103` and normalized
firmware compatibility 12.3 or 13.5. It resolves named phandles specifically
under `/reserved-memory`, rejects reusable/overlapping/malformed regions, and
checks M1's 40-bit physical bounds. Calibration mappings use m1n1's logical
`debug,*-size` values, with exact ABI sizes and the t8103 chip identifier checked
before ASC startup. iBoot supplies the paired firmware; no firmware binary is
loaded from or shipped with a dylib.

The `pagetables` reservation supplies the inherited TTBR1 root. Its contents
are preserved. Fresh TTBR0 and missing intermediate pages use Scarlet's
`ContiguousPages::new_aligned`, not the boot reservation as an allocation pool.
Unknown inherited child addresses fail lookup instead of becoming unchecked
physical mappings. The boot firmware's entire inherited tree must remain
excluded from PMM, even when the host does not traverse those children.

`Uat::start_and_publish` starts gfx-ASC before the bounded PPL magic handshake,
then publishes context-zero TTBR0/TTBR1 and clears user slots under Dekker.
Outer-shareable CPU TLBI instructions retire the GPU translations. Mapping publication currently invalidates all GPU ASIDs. Execution VM 1 is
serialized globally. Retirement checks the exact physical mapping, excludes
new work and requires all relevant completion stamps before unmapping and
outer-shareable TLB synchronization.

Firmware records share PMM slabs. Their payload budgets leave PMM alignment
padding inside the same buddy order; small records do not consume separate
16 KiB pages. Tables use a separate growing table pool. Mapping borrows physical
extents, without copying resource data. InitData and channel records are written
directly into final resident storage, using untouched PMM-zeroed suballocations.
Only the three immutable boot calibration blobs are copied once to mutable
resident buffers and patched. Publication cleans changed slabs and orders
writes before mailbox messages. TX rings use private firmware memory; shared
states, RX rings and FWCtl use shared memory.

The buffer-manager high/low aliases retain one common physical page before
either PTE can be installed. The RTKit DMA bridge maps whole 16 KiB granules and
returns explicitly normalized 44-bit firmware pointers. Its boot/system buffers
are retained for the session lifetime, with no live address recycling. No generic
mapper or backing handle escapes the bootstrap owner.

The shared RTKit transport also preserves the full 44-bit buffer-request
address, validates outgoing pointer width, and rounds owned/zeroed DMA extent
lengths to its mapper's granule. Endpoint polling pumps at most one ASC message
per call. IOP-ON and endpoint-map phases retain one deadline across messages.

Native startup requires the platform owner to enable the GPU power domain and
retain the complete Bootstrap owner after startup is attempted, including
failure paths, until GPU and firmware quiescence is established. Ordinary
failed-probe cleanup cannot drop it. ASC CPU-stop alone does not prove GPU
quiescence. The persistent runtime owns these resources across every failure path.
The native clear queue has capacity one and retains an owned submission through
event-notified public stamps and verified image unmap/TLB retirement. Source-built Mesa
internal shaders live in `shared/agx-shader-pack`; no CPU renderer supplies
GPU output.

Validation uses syscall-free UAT, handoff, raw-layout, preflight, reservation and
arena tests, plus an actual AArch64 kernel-library build and a Scarlet userspace
target check. See `shared/agx-firmware/README.md`, `ATTRIBUTION.md`, and the
userspace sidecar README for immutable source references and their tests.

Final checks on 2026-10-17 include 36 driver host tests, 13 UAT tests,
12 shader-pack tests and seven smoke-fixture tests. Wire regression tests
also cover G13 clear control values and independent m1n1 sequence fixtures.
The native AArch64 library built with the project's custom target and
`scarlet/network`, and the Apple BSP built through `cargo scarlet build`.
The userspace sidecar passed both check and build for `aarch64-unknown-scarlet`.
Native driver Clippy passed with warnings denied.
These host/build checks supplement the hardware results recorded above.
