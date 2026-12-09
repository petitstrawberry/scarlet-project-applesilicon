# M1 hardware validation — 2026-10-17

Machine: MacBookPro17,1 / J293 / t8103, 16 GiB. Paired OS firmware 13.5
(iBoot-8422.141.2), RTKit-2062.141.1.release. Boot uses RAM-only m1n1 HV,
U-Boot and Limine, an 80 MiB image and initramfs, without a rootfs.

After firmware initialization the kernel submits one shader-free CDM
STREAM_TERMINATE in execution VM 1 and waits for the actual shared CPU stamp.
Observed kernel output:

```text
[apple-agx] submitted CDM termination on VM 1, awaiting real stamp 0x100
[apple-agx] GPU CDM completed: RetiredBatch { end: 1, value: Stamp(256) }
[apple-agx] firmware Initialize consumed; native memory/transfers ready on gpu0
```

The initial attempt faulted inside firmware while traversing an uninitialized
NotifierList. The recovered register dump showed FAR `0x8`, ESR `0x96000004`.
Asahi's empty-list convention requires the second u64 to point to the list
itself. The corrected encoder also initializes Notifier control offset `0x10`
to `0x50`, matching the pinned source. Failure retained the DMA owners and
left the GPU unavailable. No completion stamp was synthesized.

On the Scarlet shell:

```sh
gpu-info
/bin/sgfx-agx-smoke /dev/gpu0 /lib/sgfx
```

Observed results:

```text
backend: scarlet-agx-g13g
state: ready
SGFX_AGX_SMOKE_DRIVER_OK /lib/sgfx/libsgfx_scarlet_agx.so
SGFX_AGX_SMOKE_DEVICE_OK caps=0xc
SGFX_AGX_SMOKE_IMAGE_HANDLE_OK handle=12 pitch=320 allocation=32768
SGFX_AGX_SMOKE_BASE_OK 73x67 buffer_offset=16375 bytes=271
SGFX_AGX_SMOKE_PATCH_AND_STRIDE_OK
SGFX_AGX_SMOKE_CLEANUP_OK
SGFX_AGX_SMOKE_PASS
```

## GPU color verification

The next boot executed source-built Mesa background-clear and end-of-tile
shaders with the actual enabled core mask `0xff`. Both real workqueue stamps
reached `0x100`, then the CPU invalidated its target cache alias and checked
every BGRA8 pixel, every row-padding byte and the allocation tail:

```text
[apple-agx] submitted real BGRA8 clear 73x67, core-mask=0xff
[apple-agx] GPU graphics completed: RetiredClear { vertex: RetiredBatch { end: 2, value: Stamp(256) }, fragment: RetiredBatch { end: 2, value: Stamp(256) } }
[apple-agx] GPU_BGRA8_CLEAR_PASS 73x67 pitch=320; pixels and padding verified
```

The target starts with PMM-provided zeros; no CPU pixel fill implements this
clear. The expected output is magenta `[255, 0, 255, 255]`. Shader code is
compiled reproducibly from pinned Mesa and copied once into final resident
storage. Uniforms, USC and PBE/texture/sampler descriptors use that storage.

Two bringup defects were fixed before this passed: the slab budget rejected
TVB's 32 KiB alignment, and the background-object control values omitted color
clear. The latter produced completed jobs with incorrect pixels. The main
G13 load record now uses `0x300 | 0x400`, and the partial record uses `0x300`,
matching pinned Mesa and Asahi. Completed stamps alone were not accepted as
color verification.

The same boot passed the SGFX transfer smoke with the final context-attachment
token fix in the dylib (SHA256
`4df54db3d6593aebe7a9fc9ab514e34b627447828004a81f077b86f975a591d8`).
Evidence: `/tmp/scarlet-agx-hardware-bgobj.log`.

The transfer test loads the real SGFX dylib and compares uploaded/readback
pixels and padding. It exercises a 37×23 patch and a strided partial readback.
Its buffer write crosses 16 KiB. The separate boot-owned color test executes
real shaders. Programmable Draw and presentation remain unimplemented and
unadvertised.

## SGFX clear queue and target-size sweep

The final boot uses GPU-read-only, FW-read/write AttrIndex2 command storage
(`PROT_GPU_RO_FW_PRIV_RW.as_uncached()`). Both fresh RX event notifications
and actual public stamps are required before checkpointing producer state.
QueueInfo, notifier state, ring cursors and completion stamps are preserved
between jobs. No normal request requires a GPU reset.

```sh
/bin/sgfx-agx-smoke --sweep /dev/gpu0 /lib/sgfx
gpu-info
```

Observed through the real SGFX v2 dynamic loader:

```text
SGFX_AGX_SMOKE_GPU_CLEAR_CAP_OK features=0x3
SGFX_AGX_SMOKE_CLEAR_JOB_OK job=1 bgra=[203, 91, 17, 247] stride=309
SGFX_AGX_SMOKE_CLEAR_JOB_OK job=2 bgra=[79, 37, 231, 113] stride=309
SGFX_AGX_SMOKE_CLEAR_PASS jobs=2 73x67
SGFX_AGX_SMOKE_SWEEP_TARGET stage=1 129x97 native_pitch=576 token=0x1b
SGFX_AGX_SMOKE_SWEEP_TARGET stage=2 2049x33 native_pitch=8256 token=0x25
SGFX_AGX_SMOKE_SWEEP_TARGET stage=3 31x19 native_pitch=128 token=0x2f
SGFX_AGX_SMOKE_SWEEP_PASS targets=3 jobs=6
SGFX_AGX_SMOKE_CLEANUP_OK
SGFX_AGX_SMOKE_PASS
state: ready
```

Every sweep target executes two distinct asymmetric colors. Each starts with
a verified nonuniform upload, then records a canonical Clear/Store render pass,
requires COMPLETE on its receipt, and compares all pixels plus stride/prefix/
tail guards. The baseline also checks partial readback. Targets change inside
one SGFX context/session; each new native image is allocated before retiring
its predecessor. Handle reuse does not reuse resource or attachment authority.

The 2049×33 target exceeds the initial tilemap capacity and exercises cold
arena growth. The final smaller target reuses the grown capacity. Shader
binaries are copied once; warm updates write only descriptors/uniforms and
completion-retired scene metadata. Host allocation instrumentation covers the
actual warm queue builder. Generic ABI receipts/resource snapshots retain
their normal allocations; this is not a claim of zero allocation end to end.

The native image maps its actual generic physical spans at `0x20_0000_0000`;
there is no intermediate native pixel BO or CPU image renderer. A successful
job unmaps the exact same physical spans and completes outer-shareable TLBI
before releasing its owned GpuSubmission. Faults retain both backing and DMA
state. Preparation rejection releases ownership only when no queue entry was
published and mapping retirement succeeded. Old firmware-visible arena owners
remain in the boot heaps after geometric capacity growth, until full device
quiescence; warm jobs reuse the active arena.

The final initramfs contains the dylib hash above and smoke SHA256
`cb2328d310db7e835be7e64b3998abf62f613c80b837b1bae9dc8e8d8d4983a5`.
Its exact image-built executable differs from the standalone build recipe.
Raw logs and final checks are preserved in
`projects/aarch64-apple-limine-full/.scarlet/validation/agx-m1-20261017/`.

The session's raw UART evidence is `/tmp/scarlet-agx-hardware-notifier.log`;
the failed probe's crash bytes are `/tmp/scarlet-agx-cdm-crash.bin`.
The base OS currently also reports an unrelated sshd userspace failure while
obtaining host-key randomness; SSH is not validated by this boot.
