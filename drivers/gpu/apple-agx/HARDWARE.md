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

The transfer test loads the real SGFX dylib and compares uploaded/readback
pixels and padding. It exercises a 37×23 patch and a strided partial readback.
Its buffer write crosses 16 KiB. These are transfer tests; CDM termination
does not execute a shader. Color clear, programmable Draw and presentation
are not claimed by these results, and their capabilities remain disabled.

The session's raw UART evidence is `/tmp/scarlet-agx-hardware-notifier.log`;
the failed probe's crash bytes are `/tmp/scarlet-agx-cdm-crash.bin`.
The base OS currently also reports an unrelated sshd userspace failure while
obtaining host-key randomness; SSH is not validated by this boot.
