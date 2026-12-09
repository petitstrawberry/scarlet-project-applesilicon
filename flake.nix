{
  description = "scarlet-applesilicon development environment";

  nixConfig = {
    extra-substituters = [ "https://scarlet-rust-toolchain.cachix.org" ];
    extra-trusted-public-keys = [
      "scarlet-rust-toolchain.cachix.org-1:p+coBExi0nNTIvWF/oM9H9/1/GhwFtqGZ2Vs+4pYl6o="
    ];
  };

  inputs = {
    # The Scarlet revision the kernel and userspace come from; it must match
    # the revision projects/aarch64-apple-limine-full pins. The SDK, toolchain
    # and package set are Scarlet's own, so its cached builds are reused.
    scarlet.url = "github:petitstrawberry/Scarlet/407a0f46f9ed46ee09bf6fdb5bebea35ac3f40c0";
    nixpkgs.follows = "scarlet/nixpkgs";
    scarlet-rust-toolchain.follows = "scarlet/scarlet-rust-toolchain";
    scarlet-sdk.follows = "scarlet/scarlet-sdk";
    mesa-src = {
      url = "git+https://gitlab.freedesktop.org/mesa/mesa.git?rev=335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb&shallow=1";
      flake = false;
    };
    macvdmtool-src = {
      url = "github:AsahiLinux/macvdmtool/b22ae51eb43a0e1daa21d41616ac899f28e7bf8a";
      flake = false;
    };
  };

  outputs =
    {
      nixpkgs,
      scarlet,
      scarlet-rust-toolchain,
      scarlet-sdk,
      macvdmtool-src,
      mesa-src,
      ...
    }:
    let
      supportedSystems = [
        "x86_64-linux"
        "aarch64-linux"
        "aarch64-darwin"
      ];
      forAllSystems = f: nixpkgs.lib.genAttrs supportedSystems (system: f system);

    in
    {
      packages = forAllSystems (
        system:
        import ./nix/packages.nix {
          pkgs = import nixpkgs { inherit system; };
          inherit scarlet scarlet-sdk mesa-src;
          rustNix = scarlet-rust-toolchain;
        }
      );

      devShells = forAllSystems (
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          rustToolchain = scarlet-rust-toolchain.packages.${system}.scarlet-rust-toolchain;
          pythonEnv = pkgs.python3.withPackages (ps: [
            ps.construct
            ps.pyserial
            ps.mako
            ps.pyyaml
            ps.packaging
            ps.setuptools
          ]);

          cargo-scarlet = scarlet-sdk.packages.${system}.cargo-scarlet;
          cargo-scarlet-plugin-limine = scarlet-sdk.packages.${system}.cargo-scarlet-plugin-limine;

          macvdmtool = pkgs.stdenv.mkDerivation {
            pname = "macvdmtool";
            version = "unstable-b22ae51-no1";
            src = macvdmtool-src;

            nativeBuildInputs = [ pkgs.gnumake ];
            patches = [
              (pkgs.writeText "macvdmtool-no-1.patch" ''
                diff --git a/main.cpp b/main.cpp
                --- a/main.cpp
                +++ b/main.cpp
                @@ -325,1 +325,1 @@ int main2(int argc, char **argv)
                -    int no = 0;
                +    int no = 1;
              '')
            ];

            installPhase = ''
              runHook preInstall
              install -Dm755 macvdmtool "$out/bin/macvdmtool"
              runHook postInstall
            '';

            meta = {
              description = "Apple Silicon Virtualization.framework companion tool";
              homepage = "https://github.com/AsahiLinux/macvdmtool";
              license = pkgs.lib.licenses.asl20;
              mainProgram = "macvdmtool";
              platforms = [ "aarch64-darwin" ];
            };
          };

        in
        {
          default = pkgs.mkShell {
            packages = [
              cargo-scarlet
              cargo-scarlet-plugin-limine
              pkgs.qemu
              pkgs.git
              pkgs.curl
              pkgs.gnumake
              pkgs.meson
              pkgs.ninja
              pkgs.pkg-config
              pkgs.bison
              pkgs.flex
              pkgs.cmake
              pkgs.perl
              pkgs.dtc
              pkgs.e2fsprogs
              pkgs.mtools
              pkgs.gnutar
              pkgs.which
              pkgs.picocom
              pkgs.rsync
              pkgs.tmux
              pkgs.llvmPackages.llvm
              pkgs.clang
              pkgs.lld
              pkgs.llvmPackages.libclang
              pkgs.llvmPackages.libclang.lib
              pkgs.llvmPackages.libclang.dev
              pkgs.llvmPackages.libclc
              pkgs.spirv-llvm-translator
              pkgs.spirv-tools
              pkgs.pkgsCross.aarch64-multiplatform.buildPackages.gcc
              pythonEnv
            ]
            ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isDarwin [ macvdmtool ];
            hardeningDisable = [ "zerocallusedregs" ];
            shellHook = ''
              export PATH="${rustToolchain}/bin:$PATH"
              export SCARLET_RUST_ACTIVE_BIN="${rustToolchain}/bin"
              export SCARLET_RUST_TOOLCHAIN="${rustToolchain}"
              export SCARLET_NATIVE_RUNTIME="${scarlet-sdk.packages.${system}.scarlet-native-runtime}"
              export SCARLET_AGX_MESA_SOURCE="${mesa-src}"
              export SCARLET_LLVM_LIBC_SOURCE_DIR="${scarlet-sdk.inputs.llvm-src}/libc"
              export SCARLET_NATIVE_CC="${pkgs.llvmPackages.clang-unwrapped}/bin/clang"
              export SCARLET_NATIVE_CXX="${pkgs.llvmPackages.clang-unwrapped}/bin/clang++"
              export SCARLET_NATIVE_AR="${pkgs.llvmPackages.llvm}/bin/llvm-ar"
              export SCARLET_AGX_BUILD_PYTHON="${pythonEnv}/bin/python3"
              export LLVM_CONFIG="${pkgs.llvmPackages.llvm.dev}/bin/llvm-config"
              export AGX_CLANG_LIBDIR="${pkgs.llvmPackages.libclang.lib}/lib"
              # Adding cross GCC to the shell must not select it for host
              # configure checks (for example Vulkan-Headers' CMake project).
              export CC="${pkgs.clang}/bin/clang"
              export CXX="${pkgs.clang}/bin/clang++"
              # Default cross C builds to plain Clang, without the native Nix
              # wrapper's host libc headers and hardening flags. cc-rs prefers
              # CC_<target> over TARGET_CC, so an application can still pick
              # its own compiler in .cargo/config.toml.
              export TARGET_CC="${pkgs.llvmPackages.clang-unwrapped}/bin/clang"
              export SCARLET_PROBE_CC="${pkgs.llvmPackages.clang-unwrapped}/bin/clang"
            '';
          };
        }
      );
    };
}
