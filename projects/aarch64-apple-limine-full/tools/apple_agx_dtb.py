#!/usr/bin/env python3
# SPDX-License-Identifier: MIT
"""Supply M1 calibration placeholders before the inner m1n1 fills them.

Source: m1n1 e132477, src/kboot_gpu.c:400-418 and 727-784. m1n1
allocates/fills actual calibration blobs, writes reg/status, then debug sizes.
Asahi Linux 94fb233, arch/arm64/boot/dts/apple/t8103.dtsi defines these exact
three disabled nodes and the GPU's six named memory-region references.
No calibration, runtime address or debug size is invented.
Assigned nonzero reg values are rejected: start from a fresh pre-boot DTB.
"""

import argparse
import pathlib
import tempfile

from apple_avd_dtb import FDT_MAGIC, _next_phandle, _payload_dtb_offset, _run, _tool

NODES = ("hw-cal-a", "hw-cal-b", "globals")
RESERVED = "/reserved-memory"
UAT_REGIONS = {"ttbs": "uat-ttbs", "pagetables": "uat-pagetables", "handoff": "uat-handoff"}


class AgxDtbError(RuntimeError):
    pass


def _get(dtb, path, name, kind="bx"):
    return _run([_tool("fdtget"), "-t", kind, dtb, path, name]).stdout.split()


def _phandle(dtb, path):
    props = _run([_tool("fdtget"), "-p", dtb, path]).stdout.split()
    values = [_get(dtb, path, prop, "x") for prop in ("phandle", "linux,phandle") if prop in props]
    if not values:
        return None
    if any(len(value) != 1 for value in values) or len({tuple(value) for value in values}) != 1:
        raise AgxDtbError(f"conflicting phandle properties: {path}")
    value = int(values[0][0], 16)
    if value in (0, 0xffffffff):
        raise AgxDtbError(f"invalid reservation phandle: {path}")
    return value


def _gpu_regions(dtb, gpu):
    names = _get(dtb, gpu, "memory-region-names", "s")
    refs = [int(value, 16) for value in _get(dtb, gpu, "memory-region", "x")]
    if len(names) != len(refs) or len(set(names)) != len(names) or len(set(refs)) != len(refs):
        raise AgxDtbError("GPU reservation names/phandles are mismatched or duplicated")
    children = _run([_tool("fdtget"), "-l", dtb, RESERVED]).stdout.split()
    for name, node in {**UAT_REGIONS, **{name: name for name in NODES}}.items():
        if name not in names:
            if name in UAT_REGIONS:
                raise AgxDtbError(f"GPU is missing the original UAT reference: {name}")
            continue
        if node not in children or _phandle(dtb, RESERVED + "/" + node) != refs[names.index(name)]:
            raise AgxDtbError(f"GPU reservation reference conflicts with {node}: {name}")
    return names, refs


def _append_gpu_regions(dtb):
    gpu = _get(dtb, "/aliases", "gpu", "s")[0]
    names, refs = _gpu_regions(dtb, gpu)
    next_id = _next_phandle(dtb)
    for name in NODES:
        if name in names:
            continue
        path = RESERVED + "/" + name
        handle = _phandle(dtb, path)
        if handle is None:
            if next_id >= 0xffffffff:
                raise AgxDtbError("reservation phandle space exhausted")
            handle = next_id
            next_id += 1
            _run([_tool("fdtput"), "-t", "x", dtb, path, "phandle", f"{handle:x}"])
        names.append(name)
        refs.append(handle)
    _run([_tool("fdtput"), "-t", "s", dtb, gpu, "memory-region-names", *names])
    _run([_tool("fdtput"), "-t", "x", dtb, gpu, "memory-region", *(f"{value:x}" for value in refs)])


def _needs_patch(dtb):
    if "apple,t8103" not in _get(dtb, "/", "compatible", "s"):
        raise AgxDtbError("AGX calibration patch requires an M1/t8103 DTB")
    gpu = _get(dtb, "/aliases", "gpu", "s")
    if len(gpu) != 1 or "apple,agx-t8103" not in _get(dtb, gpu[0], "compatible", "s"):
        raise AgxDtbError("GPU alias must identify the M1/t8103 AGX node")
    if (_get(dtb, RESERVED, "#address-cells", "x") != ["2"]
            or _get(dtb, RESERVED, "#size-cells", "x") != ["2"]
            or _get(dtb, RESERVED, "ranges")):
        raise AgxDtbError("reserved-memory must use identity 64-bit address/size cells")
    children = _run([_tool("fdtget"), "-l", dtb, RESERVED]).stdout.split()
    names, _ = _gpu_regions(dtb, gpu[0])
    changed = any(name not in names for name in NODES)
    for name in NODES:
        if any(child.startswith(name + "@") for child in children):
            raise AgxDtbError(f"conflicting unit-addressed reservation: {name}")
        if name not in children:
            changed = True
            continue
        path = RESERVED + "/" + name
        props = set(_run([_tool("fdtget"), "-p", dtb, path]).stdout.split())
        if props - {"reg", "status", "no-map", "phandle", "linux,phandle"}:
            raise AgxDtbError(f"conflicting reservation properties: {path}")
        if _run([_tool("fdtget"), "-l", dtb, path]).stdout.split():
            raise AgxDtbError(f"conflicting children in {path}")
        if "reg" in props and [int(v, 16) for v in _get(dtb, path, "reg")] != [0] * 16:
            raise AgxDtbError(f"{path} is already assigned or malformed; use a fresh pre-boot DTB")
        if "status" in props and _get(dtb, path, "status") != [format(v, "x") for v in b"disabled\0"]:
            raise AgxDtbError(f"{path} is not a disabled pre-boot placeholder")
        if "no-map" in props and _get(dtb, path, "no-map"):
            raise AgxDtbError(f"{path}.no-map must be empty")
        changed |= not {"reg", "status", "no-map"}.issubset(props)
    return changed


def patch_dtb_file(input_dtb, output_dtb):
    original = input_dtb.read_bytes()
    if not _needs_patch(input_dtb):
        if input_dtb.resolve() != output_dtb.resolve():
            output_dtb.write_bytes(original)
        return False
    nodes = "\n".join(f'{name} {{ reg = <0 0 0 0>; no-map; status = "disabled"; }};' for name in NODES)
    with tempfile.TemporaryDirectory(prefix="scarlet-agx-dtb-") as directory:
        temporary = pathlib.Path(directory)
        overlay = temporary / "agx.dts"
        compiled = temporary / "agx.dtbo"
        patched = temporary / "patched.dtb"
        overlay.write_text('/dts-v1/; /plugin/; / { fragment@0 { target-path = "/reserved-memory"; __overlay__ {\n' + nodes + '\n}; }; };\n')
        _run([_tool("dtc"), "-@", "-I", "dts", "-O", "dtb", "-o", compiled, overlay])
        _run([_tool("fdtoverlay"), "-i", input_dtb, "-o", patched, compiled])
        # GPU consumers resolve these by name and phandle, not by absolute
        # path. Preserve all original pairs and existing node identities.
        _append_gpu_regions(patched)
        if _needs_patch(patched):
            raise AgxDtbError("AGX placeholders failed post-patch validation")
        output_dtb.write_bytes(patched.read_bytes())
    return True


def patch_dtb_bytes(dtb):
    with tempfile.TemporaryDirectory(prefix="scarlet-agx-dtb-") as directory:
        source = pathlib.Path(directory) / "input.dtb"
        output = pathlib.Path(directory) / "output.dtb"
        source.write_bytes(dtb)
        changed = patch_dtb_file(source, output)
        return output.read_bytes(), changed


def patch_payload_bytes(payload, m1n1_bin=None):
    # Reuse the existing canonical m1n1+DTB+compressed-U-Boot split. An explicit
    # m1n1 binary fixes the boundary, even if its code contains FDT magic bytes.
    if m1n1_bin is not None:
        prefix = m1n1_bin.read_bytes()
        if not payload.startswith(prefix + FDT_MAGIC):
            raise AgxDtbError("payload does not match the selected m1n1+DTB prefix")
    offset = _payload_dtb_offset(payload, m1n1_bin)
    if len(payload) < offset + 8:
        raise AgxDtbError("payload FDT header is truncated")
    size = int.from_bytes(payload[offset + 4:offset + 8], "big")
    end = offset + size
    if size < 40 or end > len(payload):
        raise AgxDtbError("payload FDT totalsize is invalid")
    dtb, changed = patch_dtb_bytes(payload[offset:end])
    return (payload[:offset] + dtb + payload[end:], True) if changed else (payload, False)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("input", type=pathlib.Path)
    parser.add_argument("output", type=pathlib.Path)
    parser.add_argument("--m1n1-bin", type=pathlib.Path)
    parser.add_argument("--dtb", action="store_true", help="input is a standalone DTB")
    args = parser.parse_args()
    if args.dtb:
        changed = patch_dtb_file(args.input, args.output)
    else:
        patched, changed = patch_payload_bytes(args.input.read_bytes(), args.m1n1_bin)
        args.output.write_bytes(patched)
    print("Patched M1 AGX calibration placeholders" if changed else "AGX placeholders already present")


if __name__ == "__main__":
    main()
