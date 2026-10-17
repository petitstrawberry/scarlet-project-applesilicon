# M1 G13 native AGX bootstrap

This library implements native t8103 UAT and firmware bootstrap. It is not yet
a registered Scarlet GPU execution backend or an installed SGFX plugin. No
rendering capability is advertised. `Bootstrap::start` waits for firmware to
consume DeviceControl.Initialize; that state does not establish a render queue.
Hardware execution has not been verified.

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
Outer-shareable CPU TLBI instructions retire the GPU translations. The mapping
methods are for cold bootstrap: they currently invalidate all GPU ASIDs.
Hardware submission needs context-specific range invalidation and explicit
cache/completion retirement before enabling a resource execution backend.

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
quiescence. These obligations are explicit unsafe API contracts; the project
does not auto-enable this library as a platform module while the full GPU
execution/lifetime manager remains absent.

Still needed for operational SGFX: persistent platform ownership and IRQ/ring
service, context/BO/image backend registration, work queues and microsequences,
AGX shader generation, completion/fault retirement, and the SGFX ABI v2 dylib.
The userspace sidecar already supplies validated native allocation/discovery
and explicit AIL BGRA8 transfer/layout helpers; those alone do not claim a GPU
execution dialect or rendering support.

Validation uses syscall-free UAT, handoff, raw-layout, preflight, reservation and
arena tests, plus an actual AArch64 kernel-library build and a Scarlet userspace
target check. See `shared/agx-firmware/README.md`, `ATTRIBUTION.md`, and the
userspace sidecar README for immutable source references and their tests.

Validation on 2026-10-17: 69 host tests passed (UAT 9, firmware 21, reservation/
arena 5, native response/layout helpers 28, RTKit granule/address/deadline 6).
The native AArch64 library built with the project's custom target and
`scarlet/network`, and the Apple BSP built through `cargo scarlet build`.
The userspace sidecar passed both check and build for `aarch64-unknown-scarlet`.
Host and native kernel-library Clippy passed with warnings denied.
These checks do not execute M1 firmware or GPU work.
