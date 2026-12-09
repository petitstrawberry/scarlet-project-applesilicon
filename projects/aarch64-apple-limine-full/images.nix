# The Apple Silicon images, composed by scarlet-sdk's lib.mkImages
# (nix/packages.nix): Scarlet's bundles from the Scarlet flake input, then
# this project's bundles and files.
s:
let
  inherit (s) lib;
  # rootfs/ is the overlay of the root filesystem. Local media and documents
  # kept beside it for manual use stay out of the image even when a local,
  # untracked copy exists (a path: flake evaluation would otherwise see it).
  media = [ "mp4" "pdf" "png" "jpg" "jpeg" ];
  overlay = lib.fileset.toSource {
    root = s.here + "/rootfs";
    fileset = lib.fileset.fileFilter (
      file: !(lib.any file.hasExt media) && file.name != ".DS_Store"
    ) (s.here + "/rootfs");
  };
in
{
  initramfs = {
    format = "newc";
    output = ".scarlet/images/initramfs-aarch64-apple-full.cpio";
    layers = [
      s.scarlet.sgfx-native
      s.scarlet.base
      s.scarlet.cli-utils
      s.bundles.sgfx-agx
    ];
  };
  rootfs = {
    format = "ext2";
    output = ".scarlet/images/rootfs-aarch64-apple-full.ext2";
    layers = [
      s.scarlet.full
      s.bundles.sgfx-agx
      { kind = "copy"; source = overlay; to = "/"; }
    ];
  };
  boot = {
    format = "limine-uefi";
    output = ".scarlet/images/limine-aarch64-apple-full.img";
    cmdline = "console=ttyS0";
    deps = [ "initramfs" ];
    layers = [ { kind = "image"; source = "initramfs"; to = "/boot/initramfs"; } ];
  };
  usb-rootfs = {
    format = "gpt";
    output = ".scarlet/images/usb-rootfs-aarch64-apple-full.img";
    deps = [ "rootfs" ];
    partitions = [ { source = "rootfs"; name = "SCARLET_ROOT"; type = "linux-filesystem"; } ];
  };
}
