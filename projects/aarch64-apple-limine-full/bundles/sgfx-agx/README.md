# Project-local AGX runtime bundle

`../sgfx-agx.toml` is included in both initramfs and rootfs. It installs:

- `/lib/sgfx/libsgfx_scarlet_agx.so`
- `/lib/sgfx/scarlet-agx.sgfx-driver`

This is Scarlet's default SGFX driver directory. The manifest's library filename
is resolved alongside the manifest by the normal SGFX backend loader.

Every image build runs `install.sh`, which calls `build.py` and invokes
`cargo rustc --locked --release --target aarch64-unknown-scarlet` on the current
project-local plugin sources. There is no prebuilt input or script `output`
cache that can bypass Cargo's source/dependency checks. Cargo's build cache is
kept in the project's `.scarlet/sgfx-agx/build`; `Cargo.lock` pins the dependency
graph. The script uses the caller's toolchain/Cargo home and removes inherited
kernel build-std and application linkage flags for the native DSO build.

The resulting ELF is audited with `llvm-readobj` from the development shell
before installation: Scarlet OS ABI, AArch64, shared object, zero entry point,
AGX SONAME, supported relocations, both symbol hashes, and exactly the SGFX v2
entry export. Dependencies, TLS, writable executable segments, text relocations,
RELR and symbol versioning are rejected. The audit and artifact/lock hashes are
saved as `.scarlet/sgfx-agx/driver-elf.json`.

Build through the regular pipeline from the repository root:

```sh
nix develop --accept-flake-config --command \
  cargo scarlet image --project projects/aarch64-apple-limine-full
```

For an offline loader check:

```sh
nix develop --accept-flake-config --command python3 \
  projects/aarch64-apple-limine-full/bundles/sgfx-agx/build.py --verify-host-loader
```

This also builds the plugin for the host and uses the pinned SGFX backend loader
to discover its actual descriptor, `dlopen` it, negotiate the complete v2 table,
check resident library reuse and verify output initialization across the DSO
boundary. The host plugin rejects native device access. Temporary host staging
is removed automatically. This check neither boots hardware nor proves native
GPU execution.

The bundle adds the AGX driver without replacing the existing SGFX runtime
bundle or application linkage configuration. Its native feature advertisement
remains the plugin's actual upload/readback support; installation adds no rendering
or presentation capability.
