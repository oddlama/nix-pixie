# Planning and building can see different checkouts. Exercise the real Nix
# evaluations with two disposable disks; neither may receive any writes.
{
  pkgs,
  package,
  agentModule,
  nixpkgs,
  disko,
}:
let
  flake = import ./user-flake.nix { inherit pkgs nixpkgs disko; } {
    target = "preflight.nix";
    configurations.web1.disks.main = {
      device = ''if builtins.pathExists ./changed-disk then "/dev/disk/by-id/virtio-pixie-b" else "/dev/disk/by-id/virtio-pixie-a"'';
      built = "/dev/disk/by-id/virtio-pixie-b";
    };
    packages = "preflight-hooks.nix";
    machines = ''
      let
        change = marker: {
          command = "change-plan";
          args = [ marker ];
          after = [ "disks" ];
          before = [ "build" ];
        };
      in {
        web1.hooks.change = change "changed-disk";
        grub = {
          configuration = "web1";
          hooks.change = change "changed-grub";
        };
        missing-check = {
          configuration = "web1";
          match.mac = [ "52:54:00:12:01:02" ];
          bootCheck = "hooks";
        };
        hidden = {
          configuration = "web1";
          hooks.file = { command = "transient-file"; after = [ "build" ]; };
        };
      }
    '';
  };
in
pkgs.testers.runNixOSTest {
  name = "nix-pixie-preflight";
  nodes = {
    controller = {
      imports = [ flake.controllerModule ];
      environment.systemPackages = [ package ];
    };
    target = {
      imports = [ agentModule ];
      services.nix-pixie-agent = {
        enable = true;
        relay.enable = false;
        inherit package;
      };
      virtualisation.emptyDiskImages =
        map
          (serial: {
            size = 3072;
            driveConfig.deviceExtraOpts = { inherit serial; };
          })
          [
            "pixie-a"
            "pixie-b"
          ];
    };
  };
  testScript = ''
    start_all()
    target.wait_for_unit("nix-pixie-agent.service")
    ${flake.setupScript}

    # A boot sector write need not leave a filesystem or partition table.
    def writes():
        return target.succeed("awk '{print $7, $14}' /sys/block/vd[bc]/stat")

    before = writes()

    def refused(args, reason):
        target.wait_for_file("/run/nix-pixie/code")
        code = target.succeed("cat /run/nix-pixie/code").strip()
        # The test driver's console is a tty. A failed build must return
        # its diagnostic instead of waiting for an answer to a retry prompt.
        status, out = controller.execute(
            f"su - alice -c 'cd repo && nix-pixie controller install --yes --code {code} {args}' </dev/null 2>&1"
        )
        assert status == 4 and reason in out, (status, out)
        assert "This erases everything" not in out, out
        assert writes() == before, "sectors written or discarded"
        assert not target.succeed("lsblk -dnro PTTYPE,FSTYPE /dev/vdb /dev/vdc").strip()
        target.wait_until_succeeds(f'test -s /run/nix-pixie/code && test "$(cat /run/nix-pixie/code)" != {code}')

    with subtest("a matched machine needs an actual boot check"):
        refused("", "no hook runs after `boot`")

    with subtest("the first build must use the planned disks"):
        refused("--machine web1 --then stay", "disks or disko settings changed")
        controller.succeed("test -f ~alice/repo/changed-disk")

    with subtest("a hook file on a transient mount fails before erasure"):
        refused("--machine hidden --then stay", "/run/lost")

    with subtest("the first build must use the planned GRUB devices"):
        # changed-disk selected vdc. The next hook adds vdb only to GRUB.
        refused("--machine grub --then stay", "GRUB devices changed since planning")
        controller.succeed("test -f ~alice/repo/changed-grub")

    with subtest("an unapproved GRUB mirror already present at planning is refused"):
        refused("--machine grub --then stay", "GRUB would write to /dev/vdb")
  '';
}
