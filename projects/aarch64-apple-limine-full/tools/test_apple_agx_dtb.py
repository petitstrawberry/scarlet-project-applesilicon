#!/usr/bin/env python3
"""M1 pre-boot placeholders and source-preserving runtime payload patch tests."""
import pathlib
import shutil
import tempfile
import unittest

import apple_agx_dtb as agx

PROJECT = pathlib.Path(__file__).resolve().parents[1]
BASE = PROJECT / "m1n1/payloads/dtb/t8103-j293.dtb"
PAYLOAD = PROJECT / ".scarlet/firmware/boot-j293.bin"
M1N1 = PROJECT / "m1n1/build/m1n1.bin"


@unittest.skipUnless(BASE.is_file() and all(shutil.which(x) for x in ("dtc", "fdtoverlay", "fdtget", "fdtput")), "DTB/dtc tools unavailable")
class AgxDtbTests(unittest.TestCase):
    def test_real_j293_only_adds_disabled_zero_reg_no_map_placeholders(self):
        original = BASE.read_bytes()
        patched, changed = agx.patch_dtb_bytes(original)
        self.assertTrue(changed)
        with tempfile.TemporaryDirectory() as directory:
            dtb = pathlib.Path(directory) / "patched.dtb"
            dtb.write_bytes(patched)
            for name in agx.NODES:
                path = agx.RESERVED + "/" + name
                self.assertEqual(agx._get(dtb, path, "reg", "x"), ["0"] * 4)
                self.assertEqual(agx._get(dtb, path, "status", "s"), ["disabled"])
                self.assertEqual(agx._get(dtb, path, "no-map"), [])
            # Real UAT reservations, GPU parameters and the source DTB stay intact.
            for node in ("uat-handoff", "uat-pagetables", "uat-ttbs"):
                path = agx.RESERVED + "/" + node
                self.assertEqual(agx._get(dtb, path, "reg"), agx._get(BASE, path, "reg"))
            gpu = agx._get(BASE, "/aliases", "gpu", "s")[0]
            self.assertEqual(agx._run([agx._tool("fdtget"), "-p", dtb, gpu]).stdout,
                             agx._run([agx._tool("fdtget"), "-p", BASE, gpu]).stdout)
            names, refs = agx._gpu_regions(dtb, gpu)
            self.assertEqual(names, ["ttbs", "pagetables", "handoff", "hw-cal-a", "hw-cal-b", "globals"])
            self.assertEqual(refs[:3], [int(value, 16) for value in agx._get(BASE, gpu, "memory-region", "x")])
            for name, handle in zip(names, refs):
                node = agx.UAT_REGIONS.get(name, name)
                self.assertEqual(agx._phandle(dtb, agx.RESERVED + "/" + node), handle)
            props = agx._run([agx._tool("fdtget"), "-p", BASE, gpu]).stdout.split()
            for prop in set(props) - {"memory-region", "memory-region-names"}:
                self.assertEqual(agx._get(dtb, gpu, prop), agx._get(BASE, gpu, prop))
        self.assertEqual(BASE.read_bytes(), original)
        second, changed = agx.patch_dtb_bytes(patched)
        self.assertFalse(changed)
        self.assertEqual(second, patched)

    @unittest.skipUnless(PAYLOAD.is_file() and M1N1.is_file(), "current canonical payload unavailable")
    def test_actual_boot_payload_preserves_exact_m1n1_and_compressed_uboot(self):
        original = PAYLOAD.read_bytes()
        offset = len(M1N1.read_bytes())
        self.assertTrue(original.startswith(M1N1.read_bytes() + agx.FDT_MAGIC))
        old_end = offset + int.from_bytes(original[offset + 4:offset + 8], "big")
        patched, changed = agx.patch_payload_bytes(original, M1N1)
        self.assertTrue(changed)
        new_end = offset + int.from_bytes(patched[offset + 4:offset + 8], "big")
        self.assertEqual(patched[:offset], original[:offset])
        self.assertEqual(patched[new_end:], original[old_end:])
        second, changed = agx.patch_payload_bytes(patched, M1N1)
        self.assertFalse(changed)
        self.assertEqual(second, patched)
        self.assertEqual(PAYLOAD.read_bytes(), original)

    def test_assigned_region_rejected_without_overwriting_input_or_output(self):
        patched, _ = agx.patch_dtb_bytes(BASE.read_bytes())
        with tempfile.TemporaryDirectory() as directory:
            source = pathlib.Path(directory) / "assigned.dtb"
            output = pathlib.Path(directory) / "output.dtb"
            source.write_bytes(patched)
            # Deliberately synthetic assigned range; production supplies no PA.
            agx._run([agx._tool("fdtput"), "-t", "x", source,
                      "/reserved-memory/hw-cal-b", "reg", "0", "10000", "0", "4000"])
            before = source.read_bytes()
            output.write_bytes(b"preserve existing output")
            with self.assertRaisesRegex(agx.AgxDtbError, "fresh pre-boot DTB"):
                agx.patch_dtb_file(source, output)
            self.assertEqual(source.read_bytes(), before)
            self.assertEqual(output.read_bytes(), b"preserve existing output")

    def test_other_soc_and_wrong_gpu_are_rejected(self):
        for path, value in (("/", "apple,t6000"), ("/soc/gpu@206400000", "apple,agx-t6000")):
            with self.subTest(path=path), tempfile.TemporaryDirectory() as directory:
                source = pathlib.Path(directory) / "wrong.dtb"
                source.write_bytes(BASE.read_bytes())
                agx._run([agx._tool("fdtput"), "-t", "s", source, path, "compatible", value])
                with self.assertRaisesRegex(agx.AgxDtbError, "M1/t8103"):
                    agx.patch_dtb_bytes(source.read_bytes())

    def test_unit_address_conflict_and_bad_payload_boundary_reject(self):
        with tempfile.TemporaryDirectory() as directory:
            source = pathlib.Path(directory) / "conflict.dtb"
            source.write_bytes(BASE.read_bytes())
            agx._run([agx._tool("fdtput"), "-c", source, "/reserved-memory/hw-cal-a@10000"])
            with self.assertRaisesRegex(agx.AgxDtbError, "unit-addressed"):
                agx.patch_dtb_bytes(source.read_bytes())
        with self.assertRaisesRegex(agx.AgxDtbError, "totalsize"):
            agx.patch_payload_bytes(agx.FDT_MAGIC + (0xffffffff).to_bytes(4, "big"))

    def test_previous_node_only_patch_is_migrated_without_changing_node_phandles(self):
        patched, _ = agx.patch_dtb_bytes(BASE.read_bytes())
        with tempfile.TemporaryDirectory() as directory:
            dtb = pathlib.Path(directory) / "node-only.dtb"
            dtb.write_bytes(patched)
            gpu = agx._get(dtb, "/aliases", "gpu", "s")[0]
            original_ids = [agx._phandle(dtb, agx.RESERVED + "/" + name) for name in agx.NODES]
            for prop, kind in (("memory-region-names", "s"), ("memory-region", "x")):
                agx._run([agx._tool("fdtput"), "-t", kind, dtb, gpu, prop, *agx._get(BASE, gpu, prop, kind)])
            migrated, changed = agx.patch_dtb_bytes(dtb.read_bytes())
            self.assertTrue(changed)
            dtb.write_bytes(migrated)
            self.assertEqual(agx._gpu_regions(dtb, gpu)[1][3:], original_ids)
            self.assertEqual(agx.patch_dtb_bytes(migrated), (migrated, False))

    def test_misbound_or_duplicate_gpu_region_names_reject(self):
        patched, _ = agx.patch_dtb_bytes(BASE.read_bytes())
        with tempfile.TemporaryDirectory() as directory:
            dtb = pathlib.Path(directory) / "misbound.dtb"
            dtb.write_bytes(patched)
            gpu = agx._get(dtb, "/aliases", "gpu", "s")[0]
            names, refs = agx._gpu_regions(dtb, gpu)
            refs[3], refs[4] = refs[4], refs[3]
            agx._run([agx._tool("fdtput"), "-t", "x", dtb, gpu, "memory-region", *(f"{value:x}" for value in refs)])
            with self.assertRaisesRegex(agx.AgxDtbError, "reference conflicts"):
                agx.patch_dtb_bytes(dtb.read_bytes())
            names[4] = names[3]
            agx._run([agx._tool("fdtput"), "-t", "s", dtb, gpu, "memory-region-names", *names])
            with self.assertRaisesRegex(agx.AgxDtbError, "duplicated"):
                agx.patch_dtb_bytes(dtb.read_bytes())


if __name__ == "__main__":
    unittest.main()
