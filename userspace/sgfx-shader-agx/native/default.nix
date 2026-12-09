# The source-built Mesa AGX compiler archive the plugin's `programmable`
# feature links (AGX_MESA_LIB_DIR), built the way
# projects/aarch64-apple-limine-full/bundles/sgfx-agx/build.py builds it: the
# host build generates libagx with LLVM/CLC once, then the Scarlet cross build
# compiles the compiler against that generated header without LLVM.
{
  pkgs,
  rustToolchain,
  nativeRuntime,
  llvmSource,
  # The pinned Mesa source (335d5698); native/build.py verifies its files.
  mesaSource,
}:
let
  python = pkgs.python3.withPackages (ps: [
    ps.mako
    ps.pyyaml
    ps.packaging
    ps.setuptools
  ]);
  llvm = pkgs.llvmPackages_21;
in
pkgs.clangStdenv.mkDerivation {
  pname = "scarlet-agx-compiler";
  version = "335d5698";
  src = mesaSource;
  nativeBuildInputs = [
    python
    pkgs.meson
    pkgs.ninja
    pkgs.pkg-config
    pkgs.bison
    pkgs.flex
    pkgs.cmake
    # Not the unwrapped Clang: its `clang` would shadow the stdenv's wrapped
    # compiler the host build uses. The cross build names it by path.
    llvm.llvm
    llvm.llvm.dev
    llvm.lld
    llvm.libclc
    pkgs.spirv-llvm-translator
    pkgs.spirv-tools
  ];
  buildInputs = [
    llvm.llvm
    llvm.libclang
    llvm.libclang.lib
    llvm.libclang.dev
    llvm.libclc
    pkgs.spirv-llvm-translator
    pkgs.spirv-tools
    pkgs.zlib
    pkgs.zstd
    pkgs.expat
    pkgs.libxml2
  ]
  ++ pkgs.lib.optionals pkgs.stdenv.hostPlatform.isLinux [ pkgs.libdrm ];
  # native/build.py overlays the pristine source with symlinks and checks its
  # hashes, so it reads the input as is.
  dontUnpack = true;
  dontConfigure = true;
  dontUseMesonConfigure = true;
  dontUseNinjaBuild = true;
  dontUseNinjaInstall = true;
  dontUseCmakeConfigure = true;
  dontFixup = true;
  hardeningDisable = [ "all" ];
  buildPhase = ''
    runHook preBuild
    export PYTHONDONTWRITEBYTECODE=1
    export CC=$NIX_CC/bin/cc CXX=$NIX_CC/bin/c++
    export LLVM_CONFIG=${llvm.llvm.dev}/bin/llvm-config
    export AGX_CLANG_LIBDIR=${llvm.libclang.lib}/lib
    export SCARLET_NATIVE_RUNTIME=${nativeRuntime}
    export SCARLET_RUST_TOOLCHAIN=${rustToolchain}
    export SCARLET_LLVM_LIBC_SOURCE_DIR=${llvmSource}/libc
    export SCARLET_NATIVE_CC=${llvm.clang-unwrapped}/bin/clang
    export SCARLET_NATIVE_CXX=${llvm.clang-unwrapped}/bin/clang++
    export SCARLET_NATIVE_AR=${llvm.llvm}/bin/llvm-ar
    python3 ${./.}/scarlet-cross.py --output "$PWD/scarlet.ini"
    python3 ${./.}/build.py --source "$src" --work "$PWD/host" --jobs "$NIX_BUILD_CORES"
    python3 ${./.}/build.py --source "$src" --work "$PWD/native" \
      --cross "$PWD/scarlet.ini" --generated-libagx "$PWD/host/build/src/asahi/libagx" \
      --jobs "$NIX_BUILD_CORES"
    runHook postBuild
  '';
  installPhase = ''
    runHook preInstall
    mkdir -p "$out/lib" "$out/share/sgfx-shader-agx"
    cp native/lib/libscarlet_agx.a "$out/lib/"
    cp host/build/src/asahi/libagx/provenance.json "$out/share/sgfx-shader-agx/libagx-provenance.json"
    cp ${./mesa-inputs.json} ${../NOTICE} ${../LICENSE-MESA} ${../LICENSE-LLVM} "$out/share/sgfx-shader-agx/"
    runHook postInstall
  '';
  meta = {
    description = "Source-built Mesa AGX compiler for Scarlet SGFX userspace";
    license = pkgs.lib.licenses.mit;
    platforms = [
      "aarch64-darwin"
      "aarch64-linux"
      "x86_64-linux"
    ];
  };
}
