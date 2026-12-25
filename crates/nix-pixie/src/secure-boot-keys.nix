# lanzaboote's Secure Boot key preparation, done during the install instead
# of on the installed system's first boot. Applied to
# `nixosConfigurations.<name>` (the controller passes this file to `nix eval
# --apply`, the VM tests import it to prebuild the same derivation), it is a
# script that runs lanzaboote's own units inside the installed system
# (`nixos-enter`), as systemd would on the first boot: `generate-sb-keys`
# if the configuration has it, then `prepare-sb-auto-enroll`, each only if
# its conditions hold. The keys never leave the target. systemd-boot enrolls
# the staged `.auth` files on the first boot, and from then on both units
# skip themselves, by the paths their conditions say must not exist.
#
# Only units it can run as systemd would: a unit with settings this doesn't
# reproduce (another user, more commands, other conditions, a command line
# with anything to quote or expand) fails the evaluation, before anything is
# erased. Afterwards every such path must exist, so the first boot skips
# both. If anything fails, the paths it created go again, and the first
# boot starts over as if nothing had been staged.
#
# Prints which units ran, as JSON on stdout; theirs goes to stderr. The
# program is `bin/nix-pixie-secure-boot-keys` (programs on the target are
# files below a store path).
system:
let
  inherit (system) config;
  pkgs = system.pkgs or system._module.args.pkgs;
  inherit (pkgs) lib;
  services = config.systemd.services;
  esc = lib.escapeShellArg;

  refuse =
    name: why:
    throw "nix-pixie can't prepare the Secure Boot keys during the install: ${name}.service ${why}. Leave them to the first boot with the machine's secureBoot.prepareKeys = \"first-boot\".";

  # Settings of a unit that running its command alone would leave out.
  unsupported = [
    "User"
    "Group"
    "DynamicUser"
    "ExecCondition"
    "ExecStartPre"
    "ExecStartPost"
    "Environment"
    "EnvironmentFile"
    "PassEnvironment"
    "RootDirectory"
    "RootImage"
    "StateDirectory"
    "CacheDirectory"
    "LogsDirectory"
    "ConfigurationDirectory"
    "LoadCredential"
    "LoadCredentialEncrypted"
    "SetCredential"
    "SetCredentialEncrypted"
    "ImportCredential"
  ];

  # A command line that means the same to systemd and to the shell: a
  # program in the store and plain words, nothing to quote or expand. NixOS
  # ends a `script`'s with a space (for `scriptArgs`).
  word = "[-A-Za-z0-9._/+=,:@]+";
  plainCommand = "/nix/store/${word}([[:space:]]+${word})*[[:space:]]*";

  # The shell code that runs unit `name` as systemd would.
  run =
    name:
    let
      service = services.${name};
      settings = service.serviceConfig;
      conditions = lib.toList (service.unitConfig.ConditionPathExists or [ ]);
      # `!path` (also triggering, `|!path`): made by the unit, and what
      # makes the first boot skip it.
      made = map (lib.removePrefix "!") (
        lib.filter (lib.hasPrefix "!") (map (lib.removePrefix "|") conditions)
      );
      otherConditions = lib.filter (
        key: (lib.hasPrefix "Condition" key || lib.hasPrefix "Assert" key) && key != "ConditionPathExists"
      ) (lib.attrNames service.unitConfig);
      present = lib.filter (key: settings ? ${key}) unsupported;
      command = settings.ExecStart or null;
      runtime = lib.filter (d: d != "") (
        lib.concatMap (lib.splitString " ") (lib.toList (settings.RuntimeDirectory or [ ]))
      );
      workingDirectory = settings.WorkingDirectory or null;
      environment = lib.filterAttrs (_: value: value != null) (
        config.systemd.globalEnvironment // service.environment
      );
      variables = lib.mapAttrsToList (key: value: esc "${key}=${toString value}") environment;
    in
    if present != [ ] then
      refuse name "sets ${lib.concatStringsSep ", " present}"
    else if otherConditions != [ ] then
      refuse name "has ${lib.concatStringsSep ", " otherConditions}"
    else if made == [ ] then
      refuse name "has no condition that would skip it on the first boot"
    else if !(builtins.isString command && builtins.match plainCommand command != null) then
      refuse name "runs ${builtins.toJSON command}, not a plain command line"
    else if
      workingDirectory != null && (runtime == [ ] || workingDirectory != "/run/${lib.head runtime}")
    then
      refuse name "works in ${toString workingDirectory}, not in its RuntimeDirectory"
    else
      ''
        # ${name}.service
        if conditions_hold ${lib.escapeShellArgs conditions}; then
          for path in ${lib.escapeShellArgs made}; do
            if [[ ! -e $path ]]; then created+=("$path"); fi
          done
          work=$(mktemp -d)
          echo "nix-pixie: running ${name}.service" >&2
          (
            cd ${if workingDirectory == null then "/" else ''"$work"''}
            exec env -i ${lib.concatStringsSep " " variables} ${
              lib.optionalString (runtime != [ ]) ''RUNTIME_DIRECTORY="$work"''
            } ${command}
          ) >&2
          rm -rf -- "$work"
          work=
          ran+=(${esc ''"${name}":"ran"''})
        else
          echo "nix-pixie: ${name}.service skipped, as on the first boot: its conditions don't hold" >&2
          ran+=(${esc ''"${name}":"skipped"''})
        fi
        # Any one existing .auth file can make systemd skip the whole
        # unit. Only the complete set means enrollment is staged.
        for path in ${lib.escapeShellArgs made}; do
          if [[ ! -e $path ]]; then
            echo "nix-pixie: ${name}.service left no $path; Secure Boot preparation is incomplete" >&2
            exit 1
          fi
        done
      '';

  units = lib.filter (name: services ? ${name} && services.${name}.enable) [
    "generate-sb-keys"
    "prepare-sb-auto-enroll"
  ];
in
if !(lib.elem "prepare-sb-auto-enroll" units) then
  throw "nix-pixie: nixosConfigurations has no prepare-sb-auto-enroll.service (lanzaboote's autoEnrollKeys) to run during the install"
else
  pkgs.writeShellScriptBin "nix-pixie-secure-boot-keys" ''
    set -euo pipefail
    export PATH=${lib.makeBinPath [ pkgs.coreutils ]}

    # What the units' conditions name and didn't exist before: if anything
    # fails, it goes again, for the first boot to start over.
    created=()
    work=
    ran=()
    finish() {
      local status=$?
      if [[ -n $work ]]; then rm -rf -- "$work"; fi
      if (( status != 0 && ''${#created[@]} > 0 )); then
        echo "nix-pixie: removing ''${created[*]}, for the first boot to start over" >&2
        rm -rf -- "''${created[@]}"
      fi
    }
    trap finish EXIT

    # One condition of ConditionPathExists=, without its `|`.
    holds() {
      case $1 in
        '!'*) [[ ! -e ''${1#!} ]] ;;
        *) [[ -e $1 ]] ;;
      esac
    }

    # ConditionPathExists= as systemd checks it: every plain condition, and
    # one of the triggering ones (`|`), if there are any.
    conditions_hold() {
      local condition triggering=0 triggered=0
      for condition in "$@"; do
        if [[ $condition == '|'* ]]; then
          triggering=1
          if holds "''${condition#|}"; then triggered=1; fi
        elif ! holds "$condition"; then
          return 1
        fi
      done
      (( ! triggering || triggered ))
    }

    ${lib.concatMapStrings run units}
    (IFS=,; printf '{%s}\n' "''${ran[*]}")
  ''
