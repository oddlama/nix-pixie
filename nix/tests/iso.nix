# The shipped installer image, booted with UEFI on one machine: it installs a
# systemd-boot system onto the machine's disk, powers off, and the firmware
# then boots the installed system from that disk, like a real machine whose
# disk comes first in the boot order.
#
# With lanzaboote's source, the system has Secure Boot instead
# (`targets/secure-boot.nix`). The firmware starts in Setup Mode, without
# keys, so the unsigned installer boots. The install makes the keys in the
# installed system and stages them, and systemd-boot enrolls them on the
# first boot, before Linux starts; or, with `prepareKeys = "first-boot"`,
# the first boot makes them and reboots for systemd-boot to enroll them.
#
# The image is `packages.installer-iso` plus the test driver's backdoor (and
# lighter compression). Its network is our installer's: no DHCP server on the
# test network, so the controller finds it, and later the installed system,
# by IPv6 link-local address only.
{
  pkgs,
  package,
  nixpkgs,
  disko,
  lanzaboote ? null,
  # With lanzaboote: the machine's `secureBoot.prepareKeys`.
  prepareKeys ? "install",
}:
let
  inherit (pkgs) lib;
  secureBoot = lanzaboote != null;
  staged = secureBoot && prepareKeys == "install";

  flake =
    import ./user-flake.nix
      {
        inherit
          pkgs
          nixpkgs
          disko
          lanzaboote
          ;
      }
      {
        target = if secureBoot then "secure-boot.nix" else "uefi.nix";
        configurations.web1.disks.main = {
          device = ''"/dev/disk/by-pixie/main"'';
          built = "/dev/disk/by-pixie/main";
        };
        machines = ''
          {
            web1.hostKey = {
              mode = "pull";
              publicKeyPath = "machines/web1/ssh_host_ed25519_key.pub";
            };
            web1.secureBoot.prepareKeys = "${prepareKeys}";
          }
        '';
      };

  installer = nixpkgs.lib.nixosSystem {
    modules = [
      ../nixos/installer-iso.nix
      "${pkgs.path}/nixos/modules/testing/test-instrumentation.nix"
      {
        nixpkgs.hostPlatform = pkgs.stdenv.hostPlatform.system;
        services.nix-pixie-agent.package = package;
        # Seconds instead of minutes to build; the contents are the same.
        isoImage.squashfsCompression = "zstd -Xcompression-level 1";
      }
    ];
  };
  iso = "${installer.config.system.build.isoImage}/iso/${installer.config.image.fileName}";

  # Python lines for the body of a subtest.
  body = lines: lib.concatMapStrings (line: "    ${line}\n") lines;
  # Staged: systemd-boot enrolls the keys and resets before Linux starts
  # (in the same QEMU, which `allow_reboot` keeps running), so the first
  # Linux boot is the only one.
  enrollingBoots = lib.optionalString (secureBoot && !staged) (body [
    "# The first boot creates the keys, leaves them on the ESP for"
    "# systemd-boot and reboots; systemd-boot enrolls them and resets."
    "target.connect()"
    "target.connected = False"
    "target.connect()"
  ]);
  bootEntry = body (
    if secureBoot then
      [
        "# lanzaboote writes no boot entry; nix-pixie made one, as the"
        "# configuration lets it (canTouchEfiVariables), for its systemd-boot."
        "assert \"Linux Boot Manager\" in status, status"
        "assert \"/EFI/systemd/systemd-bootx64.efi\" in status, status"
      ]
    else
      [
        "# canTouchEfiVariables: the install wrote a boot entry."
        "assert \"Linux Boot Manager\" in status, status"
      ]
  );
  secureBootOn = lib.optionalString secureBoot (
    body (
      [
        "assert \"Secure Boot: enabled (user)\" in status, status"
        "boots = target.succeed(\"journalctl --list-boots --quiet\").strip().splitlines()"
        "# Made on the target, and nowhere else."
        "target.succeed(\"test -s /var/lib/sbctl/keys/db/db.key\")"
      ]
      ++ (
        if staged then
          [
            "# The installed system started once, with Secure Boot on: the"
            "# keys were staged, and both of lanzaboote's units skipped themselves."
            "assert len(boots) == 1, boots"
            "for unit in ['generate-sb-keys', 'prepare-sb-auto-enroll']:"
            "    result = target.succeed(f'systemctl show -P ConditionResult {unit}').strip()"
            "    assert result == 'no', (unit, result)"
            "target.succeed(\"test -s /boot/loader/keys/auto/db.auth\")"
            "target.succeed(\"journalctl -b 0 -u sshd | grep -q 'Server listening'\")"
          ]
        else
          [
            "assert len(boots) == 2, boots"
            "# The boot that prepared the keys never answered SSH: the controller"
            "# saw this one (nix-pixie.nixosModules.default)."
            "target.succeed(\"journalctl -b -1 -u prepare-sb-auto-enroll | grep -q .\")"
            "target.fail(\"journalctl -b -1 -u sshd | grep -q 'Server listening'\")"
            "target.succeed(\"journalctl -b 0 -u sshd | grep -q 'Server listening'\")"
          ]
      )
    )
  );
  toldAboutKeys = lib.optionalString secureBoot (
    body (
      [
        "# Told while it waited."
        "assert report[\"bootEntry\"][\"created\"], report"
      ]
      ++ (
        if staged then
          [
            "assert \"keys made, staged for systemd-boot\" in output, output"
            "assert \"systemd-boot enrolls its Secure Boot keys and restarts once\" in output, output"
            "assert report[\"secureBoot\"] == {\"keys\": \"staged\", \"units\": {"
            "    \"generate-sb-keys\": \"ran\", \"prepare-sb-auto-enroll\": \"ran\"}}, report"
          ]
        else
          [
            "assert \"prepares its Secure Boot keys and reboots by itself\" in output, output"
            "assert report[\"secureBoot\"] == {\"keys\": \"first-boot\"}, report"
          ]
      )
    )
  );

  install = lib.concatStringsSep " " [
    "nix-pixie controller install --code CODE --machine web1 --disk main=vda"
    "--yes --then poweroff --boot-timeout 300 --boot-check-interval 5"
  ];
in
pkgs.testers.runNixOSTest {
  name =
    if staged then
      "nix-pixie-iso-secure-boot"
    else if secureBoot then
      "nix-pixie-iso-secure-boot-first-boot"
    else
      "nix-pixie-iso-uefi";

  nodes = {
    controller = {
      imports = [ flake.controllerModule ];
      environment.systemPackages = [ package ];
    };

    # The machine: an empty disk (first in the boot order) and the installer
    # image (second), UEFI firmware with its variables kept across starts.
    # Its own configuration only matters for QEMU's command line.
    target = {
      virtualisation = {
        memorySize = 2048;
        useBootLoader = true;
        useEFIBoot = true;
        # Otherwise the variables come from an image of this configuration.
        efi.keepVariables = false;
        useDefaultFilesystems = false;
        diskImage = "./disk.qcow2";
        diskSize = 4096;
        fileSystems."/" = {
          device = "/dev/disk/by-label/unused";
          fsType = "ext4";
        };
        qemu.options = [
          "-drive file=${iso},if=none,id=installer,media=cdrom,readonly=on,format=raw"
          # Second: OVMF puts QEMU's order (bootindex) before any other on
          # every boot, so a USB stick left in, first in the firmware's own
          # boot order, can't be had here. That nix-pixie's boot entry comes
          # first, the agent checks itself.
          "-device ide-cd,drive=installer,bus=ide.0,bootindex=2"
        ];
      };
    };
  };

  testScript = ''
    import json

    controller.start()
    target.start()
    target.wait_for_unit("nix-pixie-agent.service", timeout=300)
    target.succeed("test -d /sys/firmware/efi")
    ${flake.setupScript}

    def install_output():
        return controller.succeed("cat /tmp/install.out")

    def wait_for_output(text):
        # If the install fails, stop at once.
        controller.wait_until_succeeds(
            f"grep -q '{text}' /tmp/install.out"
            + " || test \"$(systemctl show -P Result pixie-install)\" != success",
            timeout=600,
        )
        result = controller.succeed("systemctl show -P Result pixie-install").strip()
        assert result == "success", f"the install failed ({result}):\n{install_output()}"

    with subtest("tty1 shows the code, and takes commands"):
        target.wait_for_file("/run/nix-pixie/code")
        code = target.succeed("cat /run/nix-pixie/code").strip()
        # The screen's text, row after row.
        target.wait_until_succeeds(f"grep -qF 'Pairing code:  {code}' /dev/vcs1", timeout=60)
        target.succeed("grep -qF 'Alt+F2: a shell (tty2)' /dev/vcs1")
        target.fail("systemctl is-active getty@tty1.service")
        # No relay is in reach here: typed on tty1, `relay off` gets a
        # short code for this network instead.
        target.send_chars("relay off\n")
        # The old file disappears before the new one arrives. Test and
        # capture the changed line in a single read; a failed read must retry.
        code = target.wait_until_succeeds(f"grep -Fvx -- '{code}' /run/nix-pixie/code").strip()
        assert len(code.split("-")[0]) <= 2, code
        target.wait_until_succeeds(f"grep -qF 'Pairing code:  {code}' /dev/vcs1", timeout=30)
        target.succeed("grep -qF 'now using no relay' /dev/vcs1")
        status = target.succeed("pixie relay")
        assert "No relays: only controllers on this network" in status, status

    with subtest("the ISO installs and powers off"):
        controller.succeed(
            "systemd-run --unit=pixie-install --remain-after-exit --uid=alice"
            + " --working-directory=/home/alice/repo -E HOME=/home/alice"
            + " -E PATH=/run/current-system/sw/bin"
            + " -p StandardOutput=file:/tmp/install.out -p StandardError=inherit"
            + " " + "${install}".replace("CODE", code)
        )
        wait_for_output("is powered off")
        target.wait_for_shutdown()

    with subtest("the firmware boots the installed system with systemd-boot"):
        target.start(${lib.optionalString secureBoot "allow_reboot=True"})
    ${enrollingBoots}
        target.wait_for_unit("multi-user.target", timeout=300)
        target.fail("test -e /iso")
        source = target.succeed("findmnt -n -o SOURCE /").strip()
        assert source == "/dev/vda2", source
        status = target.succeed("bootctl status 2>&1")
        print(status)
        assert "Product: systemd-boot" in status, status
    ${bootEntry}
    ${secureBootOn}
    with subtest("the controller checks the host key over link-local"):
        controller.wait_until_succeeds(
            "systemctl show -P SubState pixie-install | grep -qx -e exited -e failed",
            timeout=300,
        )
        result = controller.succeed("systemctl show -P Result pixie-install").strip()
        output = install_output()
        print(output)
        assert result == "success", result
        report = json.loads(next(l for l in reversed(output.splitlines()) if l.lstrip().startswith("{")))
        print(json.dumps(report, indent=2))
        host_key = report["hostKey"]
        recorded = controller.succeed("cat ~alice/repo/machines/web1/ssh_host_ed25519_key.pub")
        assert host_key["verified"] and host_key["seen"] == " ".join(recorded.split()[:2]), host_key
        assert host_key["address"].startswith("fe80:"), host_key
    ${toldAboutKeys}
  '';
}
