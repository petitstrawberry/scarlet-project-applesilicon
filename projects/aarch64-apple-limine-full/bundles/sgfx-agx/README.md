# Project-local AGX runtime bundle

`../sgfx-agx.nix` is included in both initramfs and rootfs (`../../images.nix`).
It installs:

- `/lib/sgfx/libsgfx_scarlet_agx.so`
- `/lib/sgfx/scarlet-agx.sgfx-driver`
- `/bin/sgfx-agx-smoke`

`/lib/sgfx` is Scarlet's default SGFX driver directory. The manifest's library
filename is resolved alongside the manifest by the normal SGFX backend loader.

The files come from the flake's packages (`nix/packages.nix`):

- `scarlet-agx-compiler` builds the pinned Mesa AGX compiler from source, as
  `build.py` does: the host build generates libagx with LLVM/CLC, then the
  Scarlet cross build compiles the compiler archive against it
  (`userspace/sgfx-shader-agx/native/default.nix`).
- `sgfx-backend-scarlet-agx-plugin` is `build.py`'s
  `cargo rustc --locked --release --target aarch64-unknown-scarlet
  --features programmable --lib` over the locked plugin sources, with the same
  link arguments, `-Zdefault-visibility=hidden`, no LTO and one codegen unit.
- `sgfx-agx-smoke` is the smoke test, linked as the project's userspace Cargo
  configuration linked it: `/bin/scarlet-ld` as interpreter, with `dlopen`,
  `dlsym` and `dlerror` left for it.

The plugin's build runs `build.py`'s `audit` on the resulting ELF with
`llvm-readobj`: Scarlet OS ABI, AArch64, shared object, zero entry point, AGX
SONAME, supported relocations, both symbol hashes, and exactly the SGFX v2
entry export. Dependencies, TLS, writable executable segments, text
relocations, RELR and symbol versioning are rejected; the only import allowed
is the runtime's weak `environ`. A driver that fails the audit fails the build.

Build an image from the repository root:

```sh
nix build --accept-flake-config .#scarlet-boot-apple
```

`build.py` still builds and audits the driver in the development shell, into
the project's `.scarlet/sgfx-agx`. For an offline loader check:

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
