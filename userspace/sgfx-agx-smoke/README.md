# AGX SGFX transfer smoke

This executable opens the real AGX SGFX v2 plugin through the upstream
`sgfx-backend-loader` manifest discovery and dynamic loader. It does not link
an in-process fake backend, request a render pass, or claim GPU draw support.

It requires a ready `/dev/gpu0`, `/bin/scarlet-ld`, and the installed pair:

- `/lib/sgfx/scarlet-agx.sgfx-driver`
- `/lib/sgfx/libsgfx_scarlet_agx.so`

The ABI and loader use SGFX `22c0ce20ae5d86869da7ac7c612028163c069010`;
core IR uses `040dbb5cf42b75489504e1765183d37f6131f54c`, matching the plugin.
Native GPU and handle APIs use Scarlet
`78761c24e5f1b4f15d802bd136c79ab29f302148`.

From the Apple project repository root, build using the existing native SGFX
link configuration; this command does not modify that recipe or the project:

```sh
cargo build --release --locked \
  --manifest-path userspace/sgfx-agx-smoke/Cargo.toml \
  --target aarch64-unknown-scarlet \
  --config projects/aarch64-apple-limine-full/.scarlet/sgfx/userspace.toml
```

Artifact:
`userspace/sgfx-agx-smoke/target/aarch64-unknown-scarlet/release/sgfx-agx-smoke`.
Install this file as `/bin/sgfx-agx-smoke` alongside the dependencies above.
On the Scarlet shell:

```sh
/bin/sgfx-agx-smoke /dev/gpu0 /lib/sgfx
```

Both arguments are optional. For a different installed driver directory, pass
it as the second argument. The ELF interpreter supplies the only undefined
symbols (`dlopen`, `dlsym`, `dlerror`); the executable has no DT_NEEDED dependency
on the VirGL library named by the existing general SGFX link configuration.

The test records canonical borrowed SGFX IR and checks:

1. A real 32913-byte logical buffer write at offset 16375 with 271 bytes,
   crossing the 16 KiB boundary, completes through an accepted receipt.
2. A nonuniform 73×67 BGRA8 image uploads with a 303-byte input stride and
   reads back with a 309-byte output stride. Its native pitch is 320 bytes,
   so its allocation spans multiple GPU pages.
3. A 37×23 patch at (11,7), with a 161-byte input stride, preserves every
   untouched image pixel. A separate 51×41 readback at (7,5) preserves every
   destination byte outside the requested coordinates.
4. Row padding and 32 allocation canary bytes remain unchanged. Source slices
   omit trailing stride padding after their final row.
5. A native image duplicate is adopted, queried with the real `gpu-raw` API,
   and closed. Logical image/buffer retirement is synchronized, the session,
   context and device are dropped, and the retained receipt still completes.

Success prints `SGFX_AGX_SMOKE_PASS` and exits zero. Failures print
`SGFX_AGX_SMOKE_FAIL: ...` and exit nonzero, including unsupported capabilities,
partial submissions, failed waits, pixel mismatches or dynamic-loader errors.
The buffer's contents cannot be read through this plugin's v2 table; its write
is checked by the native control result and completion, not a claimed content
comparison. Image bytes are compared against the deterministic input formula.

There are only input pixel buffers, a fixed buffer-write payload and one reused
readback allocation; no extra expected-image or upload staging allocation is
created by the test. Metadata snapshots and canonical command words are the
normal cold-path SGFX allocations.

Host tests execute the actual fixture IR and comparison code without issuing
Scarlet syscalls:

```sh
cargo test --locked --manifest-path userspace/sgfx-agx-smoke/Cargo.toml
```

Building and host-testing this crate does not execute it on hardware.
