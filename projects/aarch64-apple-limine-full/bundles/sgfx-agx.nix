# The native AGX SGFX driver and its smoke test. Include after Scarlet's
# sgfx-native bundle (directly, or through full), whose loader finds the
# driver by its manifest in /lib/sgfx. See sgfx-agx/README.md.
s:
[
  { kind = "copy"; source = "${s.packages.agxPlugin}/lib/libsgfx_scarlet_agx.so"; to = "/lib/sgfx/libsgfx_scarlet_agx.so"; }
  {
    kind = "copy";
    source = s.root + "/userspace/sgfx-backend-scarlet-agx-plugin/scarlet-agx.sgfx-driver";
    to = "/lib/sgfx/scarlet-agx.sgfx-driver";
  }
  { kind = "copy"; source = "${s.packages.agxSmoke}/bin/sgfx-agx-smoke"; to = "/bin/sgfx-agx-smoke"; }
]
