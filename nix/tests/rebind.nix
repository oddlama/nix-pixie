# netwatch can close the old sockets and then fail to bind the new ones.
# Make the failure deterministic on both ends of a real, approved session:
# block bind(2) for the service during one network change. Removing the
# restriction is NOT a second network change that could wake netwatch up.
{
  pkgs,
  package,
  agentModule,
  pixieLib,
}:
let
  pixie = pkgs.writeText "pixie.json" (
    builtins.toJSON (
      pixieLib.mkPixie {
        nixosConfigurations.web1 = null;
        config.machines.web1.facter.reportPath = "report.json";
      }
    )
  );
  flake = pkgs.writeText "flake.nix" ''
    { outputs = _: { pixie = builtins.fromJSON (builtins.readFile ./pixie.json); }; }
  '';
  # Only in the two test processes. Fail a real netwatch rebind on demand,
  # without relying on winning the race between close(2) and bind(2).
  busy = pkgs.runCommandCC "udp-bind-busy.so" { } ''
    $CC -shared -fPIC -Wall -Werror -x c - -o "$out" -ldl <<'EOF'
    #define _GNU_SOURCE
    #include <dlfcn.h>
    #include <errno.h>
    #include <sys/socket.h>
    #include <unistd.h>

    int bind(int fd, const struct sockaddr *addr, socklen_t len) {
        int type;
        socklen_t size = sizeof(type);
        if ((addr->sa_family == AF_INET || addr->sa_family == AF_INET6) &&
            access("/run/hold-udp", F_OK) == 0 &&
            getsockopt(fd, SOL_SOCKET, SO_TYPE, &type, &size) == 0 && type == SOCK_DGRAM) {
            errno = EADDRINUSE;
            return -1;
        }
        return ((__typeof__(&bind))dlsym(RTLD_NEXT, "bind"))(fd, addr, len);
    }
    EOF
  '';
  # Let the test cut the network while the agent is working on this request.
  facter = pkgs.writeShellScriptBin "nixos-facter" ''
    set -eu
    test "$1" = --output
    echo called >> /run/facter-calls
    until test -f /run/reply; do sleep 0.1; done
    echo '{"complete":true}' > "$2"
  '';
in
pkgs.testers.runNixOSTest {
  name = "nix-pixie-rebind";
  nodes = {
    controller = {
      environment.systemPackages = [ package ];
    };
    target = {
      imports = [ agentModule ];
      services.nix-pixie-agent = {
        enable = true;
        relay.enable = false;
        inherit package;
      };
      systemd.services.nix-pixie-agent = {
        environment.LD_PRELOAD = "${busy}";
        path = pkgs.lib.mkBefore [ facter ];
      };
    };
  };
  testScript = ''
    import json

    start_all()
    for vm in [controller, target]:
        vm.wait_for_unit("multi-user.target")
    target.wait_for_file("/run/nix-pixie/code")
    code = target.succeed("cat /run/nix-pixie/code").strip()
    identity = target.succeed("cat /run/nix-pixie/endpoint-id").strip()
    controller.succeed("mkdir /root/repo && cp ${flake} /root/repo/flake.nix && cp ${pixie} /root/repo/pixie.json")
    controller.succeed(
        "systemd-run --unit=pair --remain-after-exit -E HOME=/root -E PATH=/run/current-system/sw/bin"
        " -E LD_PRELOAD=${busy} -p StandardOutput=file:/tmp/report -p StandardError=journal"
        f" ${pkgs.lib.getExe package} controller pair --code {code} --flake /root/repo --machine web1 --yes --no-relay"
    )
    target.wait_for_file("/run/facter-calls", timeout=60)

    with subtest("a transient bind failure leaves no UDP listener"):
        for vm, unit in [(target, "nix-pixie-agent"), (controller, "pair")]:
            vm.succeed("touch /run/hold-udp && ip addr add 192.0.2.1/32 dev eth1")
            vm.wait_until_succeeds(f"journalctl -u {unit} -o cat | grep -F 'failed to rebind transports'", timeout=15)
            if vm == target:
                vm.succeed("test -z \"$(ss -H -lun 'sport = :47011')\"")
            vm.succeed("rm /run/hold-udp")
        target.succeed("touch /run/reply")

    with subtest("the original session resumes and replays its reply exactly once"):
        target.wait_until_succeeds("journalctl -u nix-pixie-agent | grep -F 'restored a lost UDP listener'", timeout=75)
        controller.wait_until_succeeds("systemctl show -P SubState pair | grep -Ex 'exited|failed'", timeout=90)
        controller.succeed("journalctl -u pair | grep -F 'restored the controller'")
        controller.succeed("journalctl -u pair | grep -F 'reconnected; the session goes on'")
        target.succeed("journalctl -u nix-pixie-agent | grep -F 'the controller is back'")
        report = json.loads(controller.succeed("cat /tmp/report"))
        assert report["target"] == identity and report["facterReport"] == {"path": "report.json"}, report
        assert json.loads(controller.succeed("cat /root/repo/report.json")) == {"complete": True}
        assert target.succeed("cat /run/facter-calls").splitlines() == ["called"]

    with subtest("the listener accepts the next pairing as well"):
        target.wait_until_succeeds(f'test -s /run/nix-pixie/code && test "$(cat /run/nix-pixie/code)" != {code}')
        again = target.succeed("cat /run/nix-pixie/code").strip()
        report = json.loads(controller.succeed(f"nix-pixie controller pair --code {again} --yes --no-relay"))
        assert report["target"] == identity, report
  '';
}
