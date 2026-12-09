# G13 submission wire records

No allocator or dependencies. Encoders write directly into caller-owned resident
storage. They do not compile shaders or advertise execution capabilities.
Real shader-free CDM completion was verified on M1 firmware 13.5 on
2026-10-17 (CPU stamp `0x100`). A real source-built Mesa clear subsequently
passed all 73×67 BGRA8 pixels and padding after both graphics stamps completed;
see the Apple driver's `HARDWARE.md`. The connected native SGFX clear queue
subsequently passed eight jobs across four sizes, including arena growth.

The `native` module contains the separately agreed Scarlet dialect identity:
`scarlet-agx-g13g`, index 0, token `0x4147580000000001`, descriptor
`AGX1 + u32le(1) + u64le(features)`. Bit 0 is actual linear BGRA transfer; bit 1
requires an actually connected GPU-clear job. None are firmware opcodes.

## Parent integration: one terminating compute work item

The Apple driver links this crate and registers the `workqueue` and
`job_compute` modules. `Bootstrap::probe_execution` submits the resident probe
after firmware initialization and requires actual CPU-stamp completion.

`drivers/gpu/apple-agx/src/job_compute.rs` provides:

```text
unsafe prepare_terminating_probe(ProbeMemory, ProbeConfig)
    -> TerminatingComputeProbe
probe.dirty_ranges() -> (cpu_address, length) iterator
unsafe probe.publish() -> RunQueue
probe.poll() -> Result<Option<RetiredBatch>, Error>
probe.fail() // retains pending state; never releases on failure
```

This initializes the entire resident descriptor chain for one RunCompute.
Its GPU stream is Mesa's 8-byte CDM STREAM_TERMINATE:
`00 00 00 40 00 00 00 00`. It performs no shader or image operation. Completion
would prove the queue transport, not GPU clear/draw. The probe is one-shot;
repeat publish is rejected even after completion because its job targets 0x100.

The parent supplies distinct, initially zeroed resident regions. Small records
should share existing mapped PMM slabs; these are not 15 separate PMM allocations.

| Region | FW 13.5 bytes | CPU/GPU alignment |
| --- | ---: | ---: |
| queue_info | 0xb8 | 4 |
| queue_scratch | 0x2c18 | 4 |
| context | 0x40 | 4 |
| notifier_list | 0x18 | 4 |
| state | 0x60 | 4 |
| ring | 0x20 (4 entries) | 8 |
| notifier | 0xb0 | 4 |
| threshold | 8 | 8 |
| stamp, fw_stamp | 4 each | 4 |
| timestamps | 0x10 | 8 |
| job | 0x31c | 4 |
| microsequence | 0x1f0 | 4 |
| control | 0x4000 (overread-safe resident page) | 4 |
| preemption | 0x7fa0 (round owned backing to 0x8000) | 64 |

For 12.3 use `queue::info_size`, `queue::notifier_size`, `compute::job_size` and
`microsequence::compute_size`; do not reuse 13.5 sizes.

`ProbeConfig.vm_slot` must identify a **published real UAT context**. Its lower
half includes control/preemption; its upper half includes all firmware records.
`usc_base` reserves a 4GiB-aligned lower-half USC window (no program is fetched
by this terminating stream). `stats_compute` is the actual GPU VA stored in
InitData runtime's stats-compute pointer, not its CPU alias. The event slot is
exclusively leased; both stamps initially zero. State, stamps, threshold, ring
and notifier require coherent shared firmware memory. All mappings/owners must
survive failures and hardware access.

Clean `dirty_ranges()` to PoC and finish UAT/write publication. Reserve room in
the compute Pipe channel before `publish`. It sets the workqueue producer to 1
and returns the 48-byte RunQueue message; encode directly into the reserved slot.
Priority is 0, Compute=2: channel-array index 2, mailbox
`Message::pipe(0, Pipe::Compute)` (doorbell 2). Publish that channel's producer
pointer and send its RTKit doorbell. Parent RX servicing must continue.
`poll()` reads the real coherent CPU stamp using Acquire; IRQs, mailbox sends
and event bitmaps are not completion. Firmware faults/timeouts require `fail()`.
Retain buffers through positive GPU/FW quiescence and cache/TLB retirement;
there is no rollback that frees live GPU mappings.

## Graphics path and remaining shader work

`graphics::encode_vertex` and `encode_fragment` generate G13 firmware jobs and
Start/Wait/Finalize/Retire programs for one BGRA8 target, one sample/layer, 32x32
uTiles, M1 single-cluster execution. The caller supplies actual VDM data,
background/EOT/partial-reload USC programs, scene/TVB storage, scissor/dbias
arrays, active core mask and event leases. `buffer` builds TVB page/block lists,
BufferInfo, Scene and InitBuffer; `Tiling` reports tilemap/TPC/TVB requirements.
Submit InitBuffer before the first vertex job; put a Barrier waiting on its FW
stamp before RunFragment. Increase notifier threshold and buffer-manager counter
for new events/pass before publication, as upstream queue/render.rs does.
These lifetime/counter changes belong to the parent, outside wire encoding.

BGRA8 BO pixels occupy four bytes, but Mesa aligns tilebuffer samples to eight.
Jobs therefore use **sample_size=8 and four 2KiB blocks per 32x32 uTile**.
USC tilebuffer state must match. EOT image descriptors/storage layout must agree;
a raw BO address is insufficient.

No shader binary was substituted. Pinned Mesa builds AGX_BG_CLEAR/AGX_BG_LOAD in
`agx_build_background_shader` and AGX_EOT_STORE in
`agx_build_end_of_tile_shader`; `agx_compile_shader_nir` generates binaries.
Clear color arrives via preamble uniforms, not a CPU fill. GPU clear still needs
those binaries, USC bindings, render-target descriptors and a VDM terminate
stream. General SGFX draw additionally needs vertex/fragment IR lowering and
VDM/PPP state. Do not enable native bit 1 or QUEUE/render capabilities solely
because these encoders or the empty probe exist.

## Sources and attribution

Firmware ports retain `GPL-2.0-only OR MIT` from
[AsahiLinux/linux 94fb23346d522edf53722357c426a3e58030beea](https://github.com/AsahiLinux/linux/tree/94fb23346d522edf53722357c426a3e58030beea/drivers/gpu/drm/asahi):
`fw/{workqueue,job,event,buffer,compute,fragment,vertex,microseq}.rs`,
`queue/{compute,render,mod}.rs`, `event.rs`, `buffer.rs`, `hw/t8103.rs`.
`raw123`/`raw135` explicitly expand the G13 versions. U64/GpuPointer have
alignment **one**, native u32/atomics four. The 13.5 compute flag is at 0x305.
Raw-layout atomics are wire integers for unpublished records; live RingState
has actual AtomicU32 fields.

Independent sequence fixtures use MIT-licensed
[m1n1 e132477af421247dbdad654e527ff230c0abfb71](https://github.com/AsahiLinux/m1n1/tree/e132477af421247dbdad654e527ff230c0abfb71)
`proxyclient/m1n1/fw/agx/microsequence.py`. Regenerate with
`python3 tests/generate_m1n1_fixtures.py` using m1n1 Python dependencies.
All six complete sequences (three pipes, two versions) compare byte-for-byte.
Current pinned Linux full job records differ from m1n1's older job records;
these jobs were ported from Linux and are **not** claimed to match m1n1's older
full job layouts. That distinction does not affect the six sequence oracles.

[Mesa 335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb](https://gitlab.freedesktop.org/mesa/mesa/-/tree/335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb/src/asahi)
provides MIT-licensed `genxml/cmdbuf.xml`, `lib/agx_tilebuffer.c` and
`lib/agx_bg_eot.c` definitions/requirements. No unverified shader is bundled.

## Validation

```sh
cargo test --manifest-path shared/agx-submit-wire/Cargo.toml
cargo check --manifest-path shared/agx-submit-wire/Cargo.toml \
  --target aarch64-unknown-none -Z build-std=core
```

Host tests include actual driver workqueue/job_compute modules, model coherent
firmware writes, exercise stamp wrap, fault retention, full-ring rejection,
one-shot rejection, compute/render bindings and independent m1n1 fixtures.
They supplement the real CDM and boot-owned GPU color/readback tests.
