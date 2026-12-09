# scarlet-project-applesilicon

Apple Silicon support for the [Scarlet](https://github.com/petitstrawberry/Scarlet) operating system.

This repository is a standalone cargo-scarlet project that adds Apple Silicon
(M1/T8103/T8112/...) bring-up support to Scarlet. It is licensed under the GNU
General Public License v2 (GPL-2.0-only). Included submodules and referenced
upstream implementations retain their own licenses and notices; m1n1, for
example, is MIT licensed. See [ATTRIBUTION.md](ATTRIBUTION.md) for the verified
driver and firmware source map.

## What lives here

- `projects/aarch64-apple-limine-full/` — cargo-scarlet project manifest, BSP
  package, m1n1/U-Boot submodules, deploy tooling
- `drivers/` — Apple-specific driver crates (AIC, DART, PMGR, RTKit, ASC, DCP,
  AVD, MCA, ADMAC, PCIe, DWC3, ATCPHY, S5L UART, etc.) plus the Apple SoC
  cpufreq driver extracted from the kernel
- `firmware/apple-avd-fw-rs/` — firmware payload for the Apple AVD video
  decode coprocessor

## Build model

The kernel and the images are built with Nix. The flake's `scarlet` input is
the Scarlet revision everything comes from: the kernel source, the SDK and
toolchain, and the reusable filesystem bundles (its `bundles` output). The BSP
and the drivers pin the same revision, and the build fails if they differ, so
moving to a new Scarlet updates both ("Track Scarlet").

- `nix/packages.nix` builds the kernel with scarlet-sdk's `lib.mkKernel` over
  `projects/aarch64-apple-limine-full` (its `scarlet.toml` names the BSP and the
  driver modules), and the images with `lib.mkImages`.
- `projects/aarch64-apple-limine-full/images.nix` describes the images: Scarlet's
  bundles, this project's bundles (`bundles/*.nix`) and its root filesystem
  overlay (`rootfs/`).

Build with:

```bash
nix build --accept-flake-config .#scarlet-boot-apple        # kernel + initramfs, Limine UEFI
nix build --accept-flake-config .#scarlet-rootfs-apple      # ext2 root filesystem
nix build --accept-flake-config .#scarlet-usb-rootfs-apple  # the root filesystem on a GPT disk
```

`scarlet-kernel-apple` is the kernel alone; the `-debug` variants of the kernel
and the boot image use the BSP's dev profile.

Deployment to Apple Silicon hardware requires m1n1 and a USB recovery
workflow. See [`projects/aarch64-apple-limine-full/DEPLOY.md`](projects/aarch64-apple-limine-full/DEPLOY.md)
for the full procedure.

## Status

Experimental bring-up. Hardware-specific rough edges. Pinned to a specific
Scarlet revision; advancing the Scarlet pin requires coordinated testing on
real Apple Silicon hardware.

## License

GPL-2.0-only. See [`LICENSE`](LICENSE) and the upstream notices recorded in
[`ATTRIBUTION.md`](ATTRIBUTION.md).
