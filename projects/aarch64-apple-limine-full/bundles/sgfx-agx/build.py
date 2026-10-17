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
    for item in record["DynamicSymbols"]:
        s = item["Symbol"]
        name = s["Name"]["Name"]
        if name and s["Section"]["Value"] == 0:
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
            "relocations": dict(relocations), "sha256": hashlib.sha256(path.read_bytes()).hexdigest(),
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


def build(project, install_dir=None, verify_loader=False):
    output = project.resolve() / ".scarlet/sgfx-agx"
    target_dir = output / "build"
    output.mkdir(parents=True, exist_ok=True)
    # Always ask Cargo to validate and build the current locked source graph.
    # No existing output file or prior image lock can bypass this invocation.
    run(["cargo", "rustc", "--locked", "--release", "--target", TARGET,
         "--manifest-path", str(PLUGIN / "Cargo.toml"), "--lib", "--",
         "-C", "link-arg=--hash-style=both", "-C", "link-arg=-z", "-C", "link-arg=now",
         "-C", "link-arg=-z", "-C", "link-arg=defs", "-C", "link-arg=--exclude-libs=ALL",
         "-C", "link-arg=--entry=0", "-C", "link-arg=-soname", "-C", f"link-arg={LIBRARY}"],
        cwd=PLUGIN, env=environment(target_dir))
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
