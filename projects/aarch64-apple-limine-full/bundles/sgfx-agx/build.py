#!/usr/bin/env python3
"""Build the current AGX plugin sources, audit native linkage, and install."""

import argparse
from collections import Counter
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile

RECIPE = Path(__file__).resolve().parent
PROJECT = RECIPE.parents[1]
ROOT = PROJECT.parents[1]
PLUGIN = ROOT / "userspace/sgfx-backend-scarlet-agx-plugin"
TARGET = "aarch64-unknown-scarlet"
LIBRARY = "libsgfx_scarlet_agx.so"
MANIFEST = "scarlet-agx.sgfx-driver"
ENTRY = "sgfx_backend_get_api_v2"


def environment(target_dir, native=True):
    env = os.environ.copy()
    # This is userspace with the packaged std, independent of BSP build-std and
    # application linkage flags. Never link the plugin to another SGFX backend.
    for key in ("CARGO_ENCODED_RUSTFLAGS", "CARGO_UNSTABLE_BUILD_STD",
                "CARGO_UNSTABLE_BUILD_STD_FEATURES"):
        env.pop(key, None)
    env.update(CARGO_TARGET_DIR=str(target_dir),
               RUSTFLAGS='-Zdefault-visibility=hidden --cfg getrandom_backend="custom"' if native else "",
               CARGO_PROFILE_RELEASE_LTO="false", CARGO_PROFILE_RELEASE_CODEGEN_UNITS="1")
    return env


def run(args, **kwargs):
    subprocess.run(args, check=True, **kwargs)


def audit(path):
    """Check loader requirements without running any native code on the host."""
    raw = subprocess.check_output([
        "llvm-readobj", "--elf-output-style=JSON", "--file-headers",
        "--program-headers", "--dynamic-table", "--dyn-symbols", "--relocations", str(path),
    ], text=True)
    records = json.loads(raw)
    if len(records) != 1:
        raise ValueError("expected one native ELF object")
    record = records[0]
    header = record["ElfHeader"]
    if (header["Ident"]["Class"]["Value"] != 2
            or header["Ident"]["DataEncoding"]["Value"] != 1
            or header["Ident"]["OS/ABI"] != 0x53
            or header["Machine"]["Value"] != 183
            or header["Type"] != "SharedObject (0x3)" or header["Entry"] != 0
            or record["FileSummary"]["LoadName"] != LIBRARY):
        raise ValueError("expected an AArch64 Scarlet shared library with the AGX SONAME")
    for item in record["ProgramHeaders"]:
        p = item["ProgramHeader"]
        if p["Type"]["Value"] in (3, 7):
            raise ValueError("native DSO must not require an interpreter or TLS")
        if p["Flags"]["Value"] & 3 == 3:
            raise ValueError("native DSO has a writable executable segment")
    tags = {item["Tag"]: item["Value"] for item in record["DynamicSection"]}
    unsupported = {1, 22, 35, 36, 37, 0x6FFFFFF0, 0x6FFFFFFC, 0x6FFFFFFE}
    if unsupported.intersection(tags) or tags.get(30, 0) & 4:
        raise ValueError("native DSO requires dependencies, text relocation, RELR, or symbol versioning")
    if not {4, 0x6FFFFEF5}.issubset(tags):
        raise ValueError("native DSO must provide both SysV and GNU symbol hashes")
    exports = set()
    runtime_imports = []
    for item in record["DynamicSymbols"]:
        s = item["Symbol"]
        name = s["Name"]["Name"]
        if name and s["Section"]["Value"] == 0:
            # Scarlet 1278d52 scarlet-dl::runtime::initialize registers this
            # process.envp data address before loading DSOs/constructors. The
            # SDK a071222 C runtime intentionally imports it as extern_weak.
            # No other undefined symbol (including strong environ) is allowed.
            if (name == "environ" and s["Binding"]["Value"] == 2
                    and s["Type"]["Value"] in (0, 1)):
                runtime_imports.append("environ")
            else:
                raise ValueError(f"unresolved dynamic symbol: {name}")
        if s["Section"]["Value"] and s["Binding"]["Value"] in (1, 2) and s["Other"]["Value"] & 3 in (0, 3):
            if name == ENTRY and s["Type"]["Value"] != 2:
                raise ValueError("SGFX entry must be a function")
            exports.add(name)
    if exports != {ENTRY}:
        raise ValueError(f"unexpected native public symbols: {sorted(exports)}")
    relocations = Counter()
    for section in record["Relocations"]:
        for item in section["Relocs"]:
            relocation = item["Relocation"]["Type"]
            if relocation["Value"] not in (0, 257, 1025, 1026, 1027):
                raise ValueError(f"unsupported native relocation: {relocation['Name']}")
            relocations[relocation["Name"]] += 1
    descriptor = (PLUGIN / MANIFEST).read_text()
    expected = f"abi=2\nname=scarlet-agx\ngpu_backend=scarlet-agx-g13g\nlibrary={LIBRARY}\n"
    if descriptor != expected:
        raise ValueError("driver descriptor differs from the native SGFX contract")
    return {"target": TARGET, "soname": LIBRARY, "exports": sorted(exports),
            "relocations": dict(relocations), "runtime_imports": runtime_imports, "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
            "cargo_lock_sha256": hashlib.sha256((PLUGIN / "Cargo.lock").read_bytes()).hexdigest()}


def verify_host_loader(output):
    """Load a host build through the pinned real SGFX loader, without GPU calls."""
    host = next(line.split(": ", 1)[1] for line in subprocess.check_output(
        ["rustc", "-vV"], text=True).splitlines() if line.startswith("host: "))
    target_dir = output / "host-build"
    env = environment(target_dir, native=False)
    run(["cargo", "build", "--locked", "--release", "--target", host,
         "--manifest-path", str(PLUGIN / "Cargo.toml"), "--lib"], cwd=PLUGIN, env=env)
    suffix = ".dylib" if sys.platform == "darwin" else ".so"
    artifact = target_dir / host / "release" / f"libsgfx_scarlet_agx{suffix}"
    # The loader resolves the exact installed descriptor/library basename.
    # Temporary copies are only for the host ABI probe, never image inputs.
    with tempfile.TemporaryDirectory(prefix="sgfx-agx-loader-") as directory:
        destination = Path(directory)
        shutil.copy2(artifact, destination / LIBRARY)
        shutil.copy2(PLUGIN / MANIFEST, destination / MANIFEST)
        run(["cargo", "run", "--locked", "--release", "--target", host,
             "--manifest-path", str(RECIPE / "loader-probe/Cargo.toml"), "--", directory], cwd=RECIPE, env=env)


def build_compiler(output):
    """Build the pinned host generators and genuine target compiler in place.

    These are normal persistent build trees. Immutable source files are
    symlinked by the producer; no copied Git dependency checkout is created.
    Ninja checks current source/port inputs on every image build.
    """
    producer = ROOT / "userspace/sgfx-shader-agx/native"
    source_value = os.environ.get("SCARLET_AGX_MESA_SOURCE")
    if not source_value or not Path(source_value).is_dir():
        raise ValueError("SCARLET_AGX_MESA_SOURCE is required; use the project nix develop shell")
    source = Path(source_value).resolve()
    python = os.environ.get("SCARLET_AGX_BUILD_PYTHON", sys.executable)
    compiler = output / "compiler"
    compiler.mkdir(parents=True, exist_ok=True)
    host = compiler / "host"
    native = compiler / "native"
    cross = compiler / "scarlet.ini"
    run([python, str(producer / "scarlet-cross.py"), "--output", str(cross)])
    run([python, str(producer / "build.py"), "--source", str(source), "--work", str(host)])
    generated = host / "build/src/asahi/libagx"
    run([python, str(producer / "build.py"), "--source", str(source), "--work", str(native),
         "--cross", str(cross), "--generated-libagx", str(generated)])
    library = native / "lib"
    archive = library / "libscarlet_agx.a"
    if not archive.is_file():
        raise ValueError("source-built native Mesa compiler is missing")
    report = {
        "mesa_rev": "335d5698dca1d1b9d11ef18cf5f523cc0f7f58fb",
        "archive_sha256": hashlib.sha256(archive.read_bytes()).hexdigest(),
        "runtime": os.environ.get("SCARLET_NATIVE_RUNTIME"),
        "producer_sha256": {str(p.relative_to(producer)): hashlib.sha256(p.read_bytes()).hexdigest()
                            for p in sorted(producer.rglob("*")) if p.is_file() and "__pycache__" not in p.parts},
    }
    (compiler / "source-build.json").write_text(json.dumps(report, indent=2) + "\n")
    return library


def build(project, install_dir=None, verify_loader=False):
    output = project.resolve() / ".scarlet/sgfx-agx"
    target_dir = output / "build"
    output.mkdir(parents=True, exist_ok=True)
    compiler_library = build_compiler(output)
    env = environment(target_dir)
    env["AGX_MESA_LIB_DIR"] = str(compiler_library)
    # Always ask Cargo to validate and build the current locked source graph.
    # No existing output file or prior image lock can bypass this invocation.
    run(["cargo", "rustc", "--locked", "--release", "--target", TARGET,
         "--manifest-path", str(PLUGIN / "Cargo.toml"), "--features", "programmable", "--lib", "--",
         "-C", "link-arg=--hash-style=both", "-C", "link-arg=-z", "-C", "link-arg=now",
         "-C", "link-arg=-z", "-C", "link-arg=defs", "-C", "link-arg=--exclude-libs=ALL",
         "-C", "link-arg=--entry=0", "-C", "link-arg=-soname", "-C", f"link-arg={LIBRARY}"],
        cwd=PLUGIN, env=env)
    artifact = target_dir / TARGET / "release" / LIBRARY
    report = audit(artifact)
    (output / "driver-elf.json").write_text(json.dumps(report, indent=2) + "\n")
    if verify_loader:
        verify_host_loader(output)
    if install_dir is not None:
        install_dir.mkdir(parents=True, exist_ok=True)
        shutil.copy2(artifact, install_dir / LIBRARY)
        shutil.copy2(PLUGIN / MANIFEST, install_dir / MANIFEST)
    print(f"Native AGX SGFX driver audited: {artifact}")
    return artifact


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--project", type=Path, default=PROJECT)
    parser.add_argument("--install-dir", type=Path)
    parser.add_argument("--verify-host-loader", action="store_true")
    args = parser.parse_args()
    build(args.project, args.install_dir, args.verify_host_loader)


if __name__ == "__main__":
    main()
