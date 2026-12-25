# Keep disko's normal BIOS GRUB destination and add a second, independent
# write target when the controller's hook changes the checkout.
{ lib, ... }:
{
  imports = [ ./minimal.nix ];

  boot.loader.grub.mirroredBoots = lib.optional (builtins.pathExists ../changed-grub) {
    path = "/boot-alt";
    devices = [ "/dev/vdb" ];
  };
}
