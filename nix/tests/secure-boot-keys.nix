# The script that stages lanzaboote's Secure Boot keys during the install
# (`crates/nix-pixie/src/secure-boot-keys.nix`), with stand-ins for
# lanzaboote's units, in the build sandbox: a unit runs only if its
# conditions hold, as systemd would run it, and must make what its
# conditions name; if anything fails, what the script made goes again. Units
# it can't run as systemd would are refused when evaluating.
#
# `checks.vm-iso-secure-boot` runs it with lanzaboote's own units.
{ pkgs }:
let
  inherit (pkgs) lib;
  stage = import ../../crates/nix-pixie/src/secure-boot-keys.nix;

  # The sandbox's build directory, where the stand-ins' paths can be.
  dir = "/build/root";
  bin = "${lib.getBin pkgs.coreutils}/bin";

  # A stand-in for nixosConfigurations.<name>: what the script reads of it.
  system = services: {
    inherit pkgs;
    config.systemd = {
      globalEnvironment.TZDIR = "/zoneinfo";
      inherit services;
    };
  };
  unit =
    {
      command,
      conditions,
      settings ? { },
      unitConfig ? { },
    }:
    {
      enable = true;
      environment.PATH = bin;
      serviceConfig = {
        Type = "oneshot";
        ExecStart = command;
      }
      // settings;
      unitConfig = {
        ConditionPathExists = conditions;
      }
      // unitConfig;
    };

  # Like lanzaboote's: keys made once, `.auth` files made in the unit's
  # runtime directory and put on the ESP.
  generate = unit {
    command = "${bin}/mkdir -p ${dir}/sbctl/keys";
    conditions = "!${dir}/sbctl/keys";
  };
  auth = map (name: "${dir}/esp/auto/${name}.auth") [
    "PK"
    "KEK"
    "db"
  ];
  prepareWith =
    text:
    unit {
      # NixOS ends a `script`'s command line with a space.
      command = "${pkgs.writeShellScript "prepare" text} ";
      conditions = map (path: "!${path}") auth;
      settings = {
        RuntimeDirectory = "prepare-sb-auto-enroll";
        WorkingDirectory = "/run/prepare-sb-auto-enroll";
      };
    };
  prepare = prepareWith ''
    set -eu
    # A fresh working directory and the unit's environment, nothing else.
    [ "$PWD" = "$RUNTIME_DIRECTORY" ] && [ -z "$(ls -A)" ]
    [ "$TZDIR" = /zoneinfo ] && [ -z "''${HOME:-}" ]
    [ -d ${dir}/sbctl/keys ]
    touch PK.auth KEK.auth db.auth
    mkdir -p ${dir}/esp/auto
    install PK.auth KEK.auth db.auth ${dir}/esp/auto/
  '';

  script = services: lib.getExe (stage (system services));
  both = script {
    generate-sb-keys = generate;
    prepare-sb-auto-enroll = prepare;
  };
  withoutGenerating = script { prepare-sb-auto-enroll = prepare; };
  failing = script {
    generate-sb-keys = generate;
    prepare-sb-auto-enroll = prepareWith ''
      mkdir -p ${dir}/esp/auto
      touch ${dir}/esp/auto/PK.auth
      exit 3
    '';
  };
  makingNothing = script {
    generate-sb-keys = generate;
    prepare-sb-auto-enroll = prepareWith "true";
  };
  disabled = script {
    generate-sb-keys = generate // {
      enable = false;
    };
    prepare-sb-auto-enroll = prepare;
  };

  refused =
    services: !(builtins.tryEval (builtins.seq (stage (system services)).drvPath true)).success;
  refusals = {
    no-prepare = {
      generate-sb-keys = generate;
    };
    other-user = {
      prepare-sb-auto-enroll = prepare // {
        serviceConfig = prepare.serviceConfig // {
          User = "sbctl";
        };
      };
    };
    more-commands = {
      prepare-sb-auto-enroll = prepare // {
        serviceConfig = prepare.serviceConfig // {
          ExecStartPre = "${bin}/true";
        };
      };
    };
    other-condition = {
      prepare-sb-auto-enroll = prepare // {
        unitConfig = prepare.unitConfig // {
          ConditionSecurity = "uefi-secureboot";
        };
      };
    };
    no-skipping-condition = {
      prepare-sb-auto-enroll = prepare // {
        unitConfig.ConditionPathExists = "${dir}/esp";
      };
    };
    specifier = {
      prepare-sb-auto-enroll = prepare // {
        serviceConfig = prepare.serviceConfig // {
          ExecStart = "${bin}/true %i";
        };
      };
    };
    quoted = {
      prepare-sb-auto-enroll = prepare // {
        serviceConfig = prepare.serviceConfig // {
          ExecStart = "${bin}/echo 'a b'";
        };
      };
    };
    prefixed = {
      prepare-sb-auto-enroll = prepare // {
        serviceConfig = prepare.serviceConfig // {
          ExecStart = "-${bin}/true";
        };
      };
    };
    other-working-directory = {
      prepare-sb-auto-enroll = prepare // {
        serviceConfig = prepare.serviceConfig // {
          WorkingDirectory = "/var/lib/sbctl";
        };
      };
    };
  };
  notRefused = lib.attrNames (lib.filterAttrs (_: services: !refused services) refusals);
in
assert lib.assertMsg (notRefused == [ ]) "not refused: ${toString notRefused}";
pkgs.runCommand "nix-pixie-secure-boot-keys" { } ''
  set -euo pipefail
  if [ "$NIX_BUILD_TOP" != /build ]; then
    echo "needs the sandbox, whose build directory is /build" >&2
    exit 1
  fi
  expect() {
    if [ "$1" != "$2" ]; then
      echo "expected $2, got $1" >&2
      exit 1
    fi
  }
  fresh() { rm -rf ${dir}; mkdir -p ${dir}; }

  echo "both units run, as on a first boot" >&2
  fresh
  expect "$(${both})" '{"generate-sb-keys":"ran","prepare-sb-auto-enroll":"ran"}'
  test -d ${dir}/sbctl/keys
  for f in ${toString auth}; do test -f "$f"; done

  echo "and skip themselves from then on" >&2
  expect "$(${both})" '{"generate-sb-keys":"skipped","prepare-sb-auto-enroll":"skipped"}'

  echo "one existing file skips the unit, but is not a complete set" >&2
  fresh
  mkdir -p ${dir}/esp/auto
  echo original > ${dir}/esp/auto/PK.auth
  if ${both} 2> err; then exit 1; fi
  grep -q 'left no ${dir}/esp/auto/KEK.auth' err
  grep -qx original ${dir}/esp/auto/PK.auth
  test ! -e ${dir}/sbctl/keys

  echo "keys a hook brought are staged, not made" >&2
  fresh
  mkdir -p ${dir}/sbctl/keys
  expect "$(${both})" '{"generate-sb-keys":"skipped","prepare-sb-auto-enroll":"ran"}'

  echo "without autoGenerateKeys, or a unit turned off" >&2
  fresh
  mkdir -p ${dir}/sbctl/keys
  expect "$(${withoutGenerating})" '{"prepare-sb-auto-enroll":"ran"}'
  fresh
  mkdir -p ${dir}/sbctl/keys
  expect "$(${disabled})" '{"prepare-sb-auto-enroll":"ran"}'

  echo "a failing unit: what was made goes again" >&2
  fresh
  if ${failing} 2> err; then exit 1; fi
  cat err >&2
  grep -q 'removing' err
  test ! -e ${dir}/sbctl/keys && test ! -e ${dir}/esp/auto/PK.auth

  echo "a unit that leaves what its conditions name unmade" >&2
  fresh
  if ${makingNothing} 2> err; then exit 1; fi
  cat err >&2
  grep -q 'left no ${dir}/esp/auto/PK.auth' err
  test ! -e ${dir}/sbctl/keys

  # The working directories went, whatever happened.
  test -z "$(find "$TMPDIR" -maxdepth 1 -name 'tmp.*')"
  touch $out
''
