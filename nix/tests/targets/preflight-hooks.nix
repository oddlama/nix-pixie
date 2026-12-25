# Fixture programs for vm-preflight: one changes the device after planning,
# the other hands over a file that cannot survive a reboot.
{ pkgs }:
{
  change-disk = pkgs.writeShellScriptBin "change-disk" ''
    set -eu
    ${pkgs.coreutils}/bin/touch changed-disk
    ${pkgs.git}/bin/git add changed-disk
  '';
  transient-file = pkgs.writeShellScriptBin "transient-file" ''
    set -eu
    ${pkgs.coreutils}/bin/mkdir -p "$PIXIE_OUT/files/run"
    echo lost > "$PIXIE_OUT/files/run/lost"
  '';
}
