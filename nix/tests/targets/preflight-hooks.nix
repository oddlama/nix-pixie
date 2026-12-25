# Fixture programs for vm-preflight: one changes disko or GRUB after planning,
# the other hands over a file that cannot survive a reboot.
{ pkgs }:
{
  change-plan = pkgs.writeShellScriptBin "change-plan" ''
    set -eu
    ${pkgs.coreutils}/bin/touch "$1"
    ${pkgs.git}/bin/git add "$1"
  '';
  transient-file = pkgs.writeShellScriptBin "transient-file" ''
    set -eu
    ${pkgs.coreutils}/bin/mkdir -p "$PIXIE_OUT/files/run"
    echo lost > "$PIXIE_OUT/files/run/lost"
  '';
}
