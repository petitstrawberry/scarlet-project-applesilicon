{
  description = "Pinned Mesa host compiler for M1 SGFX internal graphics shaders";
  inputs.nixpkgs.url = "github:NixOS/nixpkgs/b471514bed69eff5255c8e63c1f80e5fe56c616f";
  inputs.mesa = {
    url = "git+https://gitlab.freedesktop.org/mesa/mesa.git?rev=335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb&shallow=1";
    flake = false;
  };
  outputs = { self, nixpkgs, mesa }:
    let
      systems = [ "aarch64-darwin" "aarch64-linux" "x86_64-linux" ];
      each = f: nixpkgs.lib.genAttrs systems (system: f system (import nixpkgs { inherit system; }));
      pythonFor = p: p.python3.withPackages (ps: with ps; [ mako pyyaml packaging setuptools ]);
      producerSource = builtins.path {
        path = ./.;
        name = "agx-shader-producer";
        filter = path: type: builtins.elem (builtins.baseNameOf path)
          [ "agx-shader-pack" "build.py" "generator.c" "verify.py" ];
      };
      inputsFor = p: [ (pythonFor p) p.meson p.ninja p.pkg-config p.bison p.flex p.cmake
        p.llvmPackages.clang p.llvmPackages.llvm p.llvmPackages.libclang p.llvmPackages.libclang.lib p.llvmPackages.libclang.dev
        p.spirv-llvm-translator p.spirv-tools p.llvmPackages.libclc
        p.zlib p.zstd p.expat p.libxml2 ];
    in {
      devShells = each (system: p: { default = p.mkShell {
        packages = inputsFor p;
        shellHook = ''
          export CC=${p.llvmPackages.clang}/bin/clang
          export CXX=${p.llvmPackages.clang}/bin/clang++
          export LLVM_CONFIG=${p.llvmPackages.llvm.dev}/bin/llvm-config
          export AGX_CLANG_LIBDIR=${p.llvmPackages.libclang.lib}/lib
        '';
      }; });
      packages = each (system: p: {
        default = p.stdenv.mkDerivation {
          pname = "agx-shader-pack";
          version = "335d5698";
          src = mesa;
          nativeBuildInputs = inputsFor p;
          dontUseMesonConfigure = true;
          dontUseNinjaBuild = true;
          configurePhase = ''
            export CC=${p.llvmPackages.clang}/bin/clang
            export CXX=${p.llvmPackages.clang}/bin/clang++
            export LLVM_CONFIG=${p.llvmPackages.llvm.dev}/bin/llvm-config
            export AGX_CLANG_LIBDIR=${p.llvmPackages.libclang.lib}/lib
            python3 ${producerSource}/build.py --source . --build build --out artifacts --prepare-only
          '';
          buildPhase = ''
            python3 ${producerSource}/build.py --source . --build build --out artifacts --build-only
          '';
          installPhase = ''
            mkdir -p $out
            cp -R artifacts/. $out/
            cp ${./generator.c} $out/generator.c
            cp ${./NOTICE} $out/NOTICE
            cp ${./LICENSE-MESA} $out/LICENSE-MESA
          '';
        };
      });
    };
}
