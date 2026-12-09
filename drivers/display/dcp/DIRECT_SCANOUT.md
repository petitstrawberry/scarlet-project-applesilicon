# Direct linear GPU scanout

The internal M1 DCP accepts `present_gpu_resource_region_with_options` with a
linear BGRA8888 `GpuDisplayResource` and `GpuPresentOptions::swapchain_buffer()`.
The surface must match the current display canvas, use a 64-byte-aligned pitch,
and fit one 64 MiB import window. Segments must be 16 KiB aligned and fit the
existing DART implementation's 36-bit physical address field. Damage rectangles
are validated; the full image remains the scanout surface.

The AGX backend exports only `GpuBackendLinearDisplayInfo` (offset, actual pitch,
BGRA format). Scarlet's generic image supplies the physical segments and the
strong physical backing owner. A metadata Arc or a borrowed physical address is
not an allocation owner. Before presenting, the producer must retire GPU access
and publish writes to memory visible to DCP. After success it must not write
that image again until another swapchain image has been presented successfully.
This contract covers both GPU and CPU writers; the display API does not revoke
other writable handles or enforce the producer's swapchain promise.

Two fixed IOVA windows map segments into both DCP and display DARTs read-only.
An alternating pair reuses mappings. New images evict only an inactive window:
remove both sets of PTEs, complete both TLB invalidations, then release the old
owner outside the DCP state lock. New owners are retained before PTE installation.
Partial installation failures roll back both domains before releasing backing.
Failed rollback or an ambiguous firmware swap retains backing and mappings and
blocks further surface swaps. The driver never interprets a timeout as release.
D589 completion is the transition that makes the preceding surface inactive.
Driver destruction without controller-off proof quarantines the bounded owners
and their page tables rather than freeing possible DMA targets.

Asahi Linux `94fb23346d522edf53722357c426a3e58030beea` allocates
`round_up(pitch * height, 16384)` in `apple/apple_drv.c:55-64`; `plane.c:241-252`
describes that exact visible size, and DMA-BUF import uses the supplied object
size (`drm_gem_dma_helper.c:469-490`). No extra 24-page tail is required here.
Only the page-rounded visible span within real owned segments is mapped.

The initial implementation supports the internal panel. It rejects imported
presentation while the boot-time external mirror is active; that transport has
a different release/completion protocol. Non-swapchain presentation, modifiers,
scaling to a different source canvas and software copying are unsupported.
No presentation capability or hardware success is inferred from these hooks.

IOMFB allocates its firmware-sized A408 request scratch once at initialization
and restores it even on RPC failure. Fixed D124/D129 callback metadata uses stack
arrays. Existing command/callback nesting vectors retain capacity after use;
this change does not claim every unrelated RPC callback is allocation-free.

Host verification (no hardware):

```sh
rustc --edition=2024 -Dwarnings --test tests/imported_host.rs -o /tmp/dcp-import-tests
/tmp/dcp-import-tests
python3 tests/verify_swap_request.py
```

The host DART/RPC stubs exercise the production mapping and submit bodies. Actual
DCP scanout, colors and repeated swaps still require hardware verification.
