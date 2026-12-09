# Nix-built Apple Silicon images. The kernel is scarlet-sdk's lib.mkKernel over
# this repository's BSP and driver modules; the images are lib.mkImages over
# projects/aarch64-apple-limine-full/images.nix, which layers Scarlet's
# bundles (the Scarlet flake input's `bundles` output) with this project's
# bundles and files.
{
  pkgs,
  # The Scarlet flake: its source is the kernel, and its `bundles` output the
  # Scarlet userspace the images install.
  scarlet,
  scarlet-sdk,
  # scarlet-rust-nix: the Rust toolchain and its Cargo builders.
  rustNix,
  # The pinned Mesa source the AGX shader compiler is built from.
  mesa-src,
}:
let
  inherit (pkgs) lib;
  inherit (pkgs.stdenv.hostPlatform) system;
  sdk = scarlet-sdk.packages.${system}.cargo-scarlet;
  toolchain = rustNix.packages.${system}.scarlet-rust-toolchain;
  nativeRuntime = scarlet-sdk.packages.${system}.scarlet-native-runtime;
  root = ../.;
  source =
    paths:
    lib.fileset.toSource {
      inherit root;
      fileset = lib.fileset.unions (map (path: root + path) paths);
    };

  project = "aarch64-apple-limine-full";
  projectDir = "/projects/${project}";
  arch = "aarch64";
  triple = "aarch64-unknown-scarlet";

  # Limine's prebuilt EFI loader, as Scarlet's own images use it.
  limineEfi =
    let
      version = "12.4.0";
      binary = pkgs.fetchurl {
        url = "https://github.com/Limine-Bootloader/Limine/releases/download/v${version}/limine-binary.tar.gz";
        hash = "sha256-GeDxB/Avgh4c5qpLfIf23ytDUavCpkbMDVqt/RMqg9k=";
      };
    in
    pkgs.runCommand "limine-${version}-BOOTAA64.EFI" { } ''
      tar -xzf ${binary} --strip-components=1 --wildcards '*/BOOTAA64.EFI'
      cp BOOTAA64.EFI $out
    '';

  # The BSP and the drivers name the Scarlet revision of the kernel; it must
  # be the Scarlet input, which also supplies the bundles, so the kernel and
  # the userspace come from one Scarlet.
  scarletGit = "https://github.com/petitstrawberry/Scarlet";
  scarletBinding = {
    "git:${scarletGit}#rev:${scarlet.rev}" = scarlet.outPath;
  };
  kernelRev = (lib.importTOML (root + "${projectDir}/scarlet.toml")).bsp.kernel.source.rev or null;
  # The release kernel, or the BSP's dev profile (opt-level 3 with debug
  # assertions), which tools/deploy_m1n1_usb.py boots unless --release.
  mkKernel =
    { release }:
    assert lib.assertMsg (kernelRev == scarlet.rev)
      "${projectDir}/scarlet.toml pins the kernel at ${toString kernelRev}, but the scarlet input is ${scarlet.rev}";
    let
      # The BSP with the drivers, the crates they share and the AVD
      # coprocessor firmware the AVD driver's build script compiles; without
      # the project's boot chain, run tools and image layers.
      src = lib.fileset.toSource {
        inherit root;
        fileset = lib.fileset.unions [
          (lib.fileset.difference (root + projectDir) (
            lib.fileset.unions (
              map (path: lib.fileset.maybeMissing (root + "${projectDir}/${path}")) [
                "tools"
                "rootfs"
                "bundles"
                "patches"
                "m1n1"
                "u-boot"
                "images.nix"
                "DEPLOY.md"
                "build-uboot.sh"
                "bsp/target"
              ]
            )
          ))
          (root + "/drivers")
          (root + "/shared")
          (lib.fileset.difference (root + "/firmware/apple-avd-fw-rs") (
            lib.fileset.maybeMissing (root + "/firmware/apple-avd-fw-rs/target")
          ))
        ];
      };
      vendor = rustNix.lib.vendorCargoDeps {
        inherit pkgs;
        name = "scarlet-kernel-${project}";
        lockFile = "${src}${projectDir}/bsp/Cargo.lock";
        hash = "sha256-+a45JnQEAL89n/Kz0qy31Ufd+nVG4ytbeTRMv/SDGKA=";
      };
      # The kernel is bound to the Scarlet input by path while the drivers
      # name it by Git revision; without this Cargo would build both. The AVD
      # driver's build script runs its own Cargo for the coprocessor
      # firmware, which needs the vendored sources too.
      cargoConfig = pkgs.runCommand "scarlet-kernel-${project}-cargo-config" { } ''
        cat ${vendor}/.cargo/config.toml > $out
        cat >> $out <<EOF

        [patch."https://github.com/petitstrawberry/Scarlet"]
        scarlet = { path = "${scarlet}/kernel" }
        scarlet-abi = { path = "${scarlet}/user/lib/scarlet-abi" }

        [env]
        SCARLET_APPLE_AVD_FW_CARGO_CONFIG = "${vendor}/.cargo/config.toml"
        EOF
      '';
    in
    scarlet-sdk.lib.mkKernel {
      inherit pkgs sdk toolchain cargoConfig release;
      name = "scarlet-kernel-${project}${lib.optionalString (!release) "-debug"}";
      project = "${src}${projectDir}";
      target = "${src}${projectDir}/bsp/aarch64-unknown-none-elf.json";
      cargoLock = "${src}${projectDir}/bsp/Cargo.lock";
      bindings = scarletBinding;
    }
    // {
      # For building the vendored sources alone (their hash).
      inherit vendor;
    };
  kernel = mkKernel { release = true; };
  debugKernel = mkKernel { release = false; };

  # This repository's userspace packages, which its bundles install.
  # build.py is there for its audit of the AGX driver library.
  bundleScript = "${projectDir}/bundles/sgfx-agx/build.py";
  userspaceSrc = source [
    "/userspace"
    "/shared"
    bundleScript
  ];
  buildEnv = {
    SCARLET_NATIVE_RUNTIME = "${nativeRuntime}";
  };
  crate =
    dir: args:
    rustNix.lib.buildRustPackage (
      {
        inherit pkgs;
        src = userspaceSrc;
        target = triple;
        dir = "userspace/${dir}";
        lockFile = "userspace/${dir}/Cargo.lock";
        env = buildEnv;
      }
      // args
    );

  # The Mesa AGX compiler the `programmable` driver links.
  agxCompiler = import (root + "/userspace/sgfx-shader-agx/native/default.nix") {
    inherit pkgs nativeRuntime;
    rustToolchain = toolchain;
    llvmSource = scarlet-sdk.inputs.llvm-src;
    mesaSource = mesa-src;
  };

  # bundles/sgfx-agx/build.py's build of the native SGFX driver: the
  # plugin's library with the programmable path, linked as a self-contained
  # DSO and audited as that script audits it.
  agxPlugin =
    let
      library = "libsgfx_scarlet_agx.so";
    in
    crate "sgfx-backend-scarlet-agx-plugin" {
      name = "sgfx-backend-scarlet-agx-plugin-${arch}";
      package = "sgfx-backend-scarlet-agx-plugin";
      cargoHash = "sha256-xcjmJNiPNYerPas0s0d+/XBJnLoKYpC4H8xY/6oi0+0=";
      features = [ "programmable" ];
      libraries = [ "sgfx_scarlet_agx" ];
      # The driver is userspace with the packaged std; never linked against
      # another SGFX backend.
      cargoConfigs = [
        (pkgs.writeText "sgfx-agx-plugin.toml" ''
          [target.${triple}]
          rustflags = ["-Zdefault-visibility=hidden", "--cfg", 'getrandom_backend="custom"']
        '')
      ];
      env = buildEnv // {
        AGX_MESA_LIB_DIR = "${agxCompiler}/lib";
        CARGO_PROFILE_RELEASE_LTO = "false";
        CARGO_PROFILE_RELEASE_CODEGEN_UNITS = "1";
      };
      rustcArgs = lib.concatMapStringsSep " " (arg: "-C link-arg=${arg}") [
        "--hash-style=both"
        "-z"
        "now"
        "-z"
        "defs"
        "--exclude-libs=ALL"
        "--entry=0"
        "-soname"
        library
      ];
      nativeBuildInputs = [ pkgs.llvmPackages_21.llvm ];
      postInstall = ''
        python3 - ${userspaceSrc}${bundleScript} $out/lib/${library} <<'EOF'
        import importlib.util, json, pathlib, sys
        spec = importlib.util.spec_from_file_location("sgfx_agx_build", sys.argv[1])
        module = importlib.util.module_from_spec(spec)
        spec.loader.exec_module(module)
        print(json.dumps(module.audit(pathlib.Path(sys.argv[2]))))
        EOF
      '';
    };

  # The AGX smoke test, linked as the project's userspace configuration
  # linked it: with Scarlet's dynamic loader as interpreter, dlopen, dlsym
  # and dlerror left for it to supply, and the SGFX runtime library as the
  # link's shared input, unneeded and so not recorded.
  agxSmoke =
    let
      virgl = "${scarlet.inputs.sgfx.packages.${system}.scarlet-aarch64}/lib/sgfx/libsgfx_scarlet_virgl.so";
    in
    crate "sgfx-agx-smoke" {
      name = "sgfx-agx-smoke-${arch}";
      package = "sgfx-agx-smoke";
      cargoHash = "sha256-nxZIdyQ1czPuuRNMJFYnxd1fiB4KZEFkPBzmR/P3KXI=";
      bins = [ "sgfx-agx-smoke" ];
      cargoConfigs = [
        (pkgs.writeText "sgfx-agx-smoke.toml" ''
          [target.${triple}]
          rustflags = [
            "--cfg", 'getrandom_backend="custom"', "-Zdefault-visibility=hidden",
            "-C", "link-arg=--dynamic-linker=/bin/scarlet-ld",
            "-C", "link-arg=--as-needed",
            "-C", "link-arg=${virgl}",
            "-C", "link-arg=--unresolved-symbols=ignore-all",
          ]
        '')
      ];
    };

  # What the bundles (bundles/*.nix) and images.nix are written in: Scarlet's
  # bundles (`s.scarlet.<name>`), this project's bundles (`s.bundles.<name>`)
  # and packages, the directory of the file (`s.here`), and nixpkgs' `lib`.
  scope = {
    scarlet = scarlet.bundles.${system}.${arch};
    packages = { inherit agxPlugin agxSmoke; };
    inherit lib root;
    bundles = lib.genAttrs [ "sgfx-agx" ] (
      name: import (root + "${projectDir}/bundles/${name}.nix") (scope // { here = root + "${projectDir}/bundles"; })
    );
  };
  images = import (root + "${projectDir}/images.nix") (scope // { here = root + projectDir; });

  image =
    {
      select,
      name,
      # The kernel the boot image carries, or null for filesystem images.
      kernel ? null,
    }:
    scarlet-sdk.lib.mkImages {
      inherit pkgs sdk images select name;
      target = "aarch64-unknown-none-elf";
      kernel = if kernel == null then null else "${kernel}/kernel.elf";
      limineEfi = if kernel == null then null else limineEfi;
    };
in
{
  scarlet-kernel-apple = kernel;
  scarlet-kernel-apple-debug = debugKernel;
  scarlet-agx-compiler = agxCompiler;
  sgfx-backend-scarlet-agx-plugin = agxPlugin;
  sgfx-agx-smoke = agxSmoke;

  # Checks that every file bundles/sgfx-agx.nix copies exists, without
  # building the images (which need Scarlet's whole userspace). CI builds it.
  # Sources are interpolated, as mkImages does, so path values reach the store.
  sgfx-agx-bundle-check = pkgs.runCommand "sgfx-agx-bundle-check" { } ''
    ${lib.concatMapStrings (layer: ''
      test -e ${lib.escapeShellArg "${layer.source}"} || { echo "missing source for ${layer.to}" >&2; exit 1; }
    '') scope.bundles.sgfx-agx}
    touch $out
  '';

  # The Limine UEFI image tools/deploy_m1n1_usb.py pushes to RAM: the kernel
  # and the initramfs.
  scarlet-boot-apple = image {
    select = [ "boot" ];
    name = "scarlet-boot-apple";
    inherit kernel;
  };
  scarlet-boot-apple-debug = image {
    select = [ "boot" ];
    name = "scarlet-boot-apple-debug";
    kernel = debugKernel;
  };

  scarlet-rootfs-apple = image {
    select = [ "rootfs" ];
    name = "scarlet-rootfs-apple";
  };

  # The root filesystem as a GPT disk for a USB drive.
  scarlet-usb-rootfs-apple = image {
    select = [ "usb-rootfs" ];
    name = "scarlet-usb-rootfs-apple";
  };
}
