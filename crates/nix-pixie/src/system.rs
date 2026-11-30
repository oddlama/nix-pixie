//! The NixOS configuration being installed, as the controller sees it: a few
//! facts evaluated from it, and the paths built from it. Uses the operator's
//! `nix`, so builds go wherever their Nix sends them (remote builders,
//! binfmt).

use std::collections::BTreeMap;

use anyhow::{Context, Result, bail};
use serde::Deserialize;
use tracing::info;

use crate::{nix, nixlog};

/// What the controller needs to know before building: evaluated without
/// building anything. Devices that aren't set evaluate to `null` instead of
/// failing, so the controller can say what's missing.
const FACTS: &str = r#"config: {
  system = config.nixpkgs.hostPlatform.system;
  disko =
    if config ? disko then {
      rootMountPoint = config.disko.rootMountPoint;
      disks = builtins.mapAttrs (_: disk: {
        device = let d = builtins.tryEval disk.device; in if d.success then d.value else null;
        partLabels =
          if (disk.content.type or null) == "gpt"
          then map (p: p.label) (builtins.attrValues disk.content.partitions)
          else [ ];
      }) config.disko.devices.disk;
      zpools = builtins.attrNames (config.disko.devices.zpool or { });
      # nix-pixie.nixosModules.default recreates /dev/disk/by-pixie on the
      # installed system, for the configurations that use it.
      byPixieLinks = config.system.build ? nixPixieDiskRules;
      encryption =
        let
          devices = config.disko.devices;
          # Only downwards: disko's nodes also point back at their parents.
          children = node:
            let partitions = node.partitions or { }; in
            [ (node.content or null) ]
            ++ (if builtins.isList partitions then partitions else builtins.attrValues partitions)
            ++ builtins.attrValues (node.lvs or { });
          luks = node:
            if !(builtins.isAttrs node) then [ ]
            else
              (if (node.type or null) == "luks" then [ {
                inherit (node) name askPassword passwordFile additionalKeyFiles;
                keyFile = node.settings.keyFile or node.keyFile;
              } ] else [ ])
              ++ builtins.concatMap luks (children node);
          tops = builtins.concatMap (kind: builtins.attrValues (devices.${kind} or { }))
            [ "disk" "mdadm" "lvm_vg" "nodev" ];
          datasets = pool:
            [ { inherit (pool) name; options = pool.rootFsOptions or { }; } ]
            ++ map (d: { name = "${pool.name}/${d.name}"; options = d.options or { }; })
              (builtins.attrValues (pool.datasets or { }));
          zfs = builtins.filter (d: d.keylocation != "none") (map (d: {
            inherit (d) name;
            keylocation = d.options.keylocation or "none";
            keyformat = d.options.keyformat or "none";
          }) (builtins.concatMap datasets (builtins.attrValues (devices.zpool or { }))));
        in {
          luks = builtins.concatMap luks tops;
          inherit zfs;
        };
    } else null;
  boot =
    let
      loader = config.boot.loader;
      grubDevices = builtins.concatMap (m: m.devices) loader.grub.mirroredBoots;
    in {
      systemdBoot = loader.systemd-boot.enable;
      lanzaboote = config.boot.lanzaboote.enable or false;
      # Its own enrollment on the first boot, in versions that have it.
      enrollKeys = (config.boot.lanzaboote.enable or false)
        && (config.boot.lanzaboote.autoEnrollKeys.enable or false);
      enrollReboots = config.boot.lanzaboote.autoEnrollKeys.autoReboot or false;
      grub = loader.grub.enable;
      grubEfi = loader.grub.efiSupport;
      grubBios = builtins.any (d: d != "nodev") grubDevices;
      efiVariables = loader.efi.canTouchEfiVariables;
      espMountPoint = loader.efi.efiSysMountPoint;
    };
  ssh = {
    inherit (config.services.openssh) enable ports;
    hostKeyPath =
      let keys = builtins.filter (k: (k.type or null) == "ed25519") config.services.openssh.hostKeys;
      in if keys == [ ] then null else (builtins.head keys).path;
    # Whether the SSH server waits for lanzaboote's key preparation, which
    # reboots (nix-pixie.nixosModules.default sees to that).
    afterKeyPreparation =
      let
        unit =
          if config.services.openssh.startWhenNeeded
          then config.systemd.sockets.sshd or { }
          else config.systemd.services.sshd or { };
      in builtins.elem "prepare-sb-auto-enroll.service" (unit.after or [ ]);
  };
  # Every mount of the installed system, for where what the install writes
  # ends up once it boots. Mounts of a systemd initrd below /sysroot are
  # the system's own.
  mounts =
    let
      fromSysroot = path:
        if path == "/sysroot" then "/"
        else if builtins.substring 0 9 path == "/sysroot/"
        then builtins.substring 8 (builtins.stringLength path) path
        else null;
      fileSystem = fs: {
        inherit (fs) mountPoint fsType options;
        source = fs.device;
      };
      unit = m: {
        mountPoint = m.where;
        source = m.what;
        fsType = m.type;
        options = builtins.filter (o: builtins.isString o && o != "") (builtins.split "," m.options);
      };
      # The initrd's own directories bound into the system (its /run) are
      # in memory, and boot.specialFileSystems has them already.
      initrd = m:
        let
          where = fromSysroot m.where;
          what = fromSysroot m.what;
          bind = builtins.match "(.*,)?r?bind(,.*)?" m.options != null;
        in
        if where == null || (bind && what == null) then [ ]
        else [ (unit m // { mountPoint = where; source = if what == null then m.what else what; }) ];
    in
    map fileSystem (builtins.attrValues config.fileSystems)
    ++ map fileSystem (builtins.attrValues config.boot.specialFileSystems)
    ++ map unit config.systemd.mounts
    ++ builtins.concatMap initrd config.boot.initrd.systemd.mounts;
}"#;

/// `nixosConfigurations.<name>` of a flake.
#[derive(Debug, Clone)]
pub struct Configuration {
    flake: String,
    name: String,
}

/// Facts about a configuration, see [`FACTS`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Facts {
    /// `nixpkgs.hostPlatform.system`, e.g. `x86_64-linux`.
    pub system: String,
    /// `None` when the configuration doesn't import disko.
    pub disko: Option<Disko>,
    pub boot: Boot,
    pub ssh: Ssh,
    /// Every mount of the installed system (see [`crate::persist`]).
    pub mounts: Vec<Mount>,
}

/// A mount of the installed system, from its `fileSystems`,
/// `boot.specialFileSystems`, `systemd.mounts`, or a systemd initrd's
/// `boot.initrd.systemd.mounts` below `/sysroot` (with that taken off).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Mount {
    pub mount_point: String,
    /// The device, or for a bind mount the directory shown at the mount
    /// point. `None` where the configuration names none (a tmpfs).
    pub source: Option<String>,
    /// `none` for most bind mounts, `""` where a unit leaves it to mount(8).
    pub fs_type: String,
    pub options: Vec<String>,
}

impl Mount {
    /// Shows another directory at the mount point.
    pub fn is_bind(&self) -> bool {
        self.options.iter().any(|o| o == "bind" || o == "rbind")
    }
}

/// The configuration's boot loaders, as far as the firmware matters.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent options of the configuration"
)]
pub struct Boot {
    pub systemd_boot: bool,
    /// lanzaboote (Secure Boot), if its module is imported.
    pub lanzaboote: bool,
    /// lanzaboote enrolls the Secure Boot keys on the first boot
    /// (`boot.lanzaboote.autoEnrollKeys`). That needs the firmware in Setup
    /// Mode; otherwise the machine runs without Secure Boot.
    pub enroll_keys: bool,
    /// It reboots right after preparing them (`autoEnrollKeys.autoReboot`),
    /// for the boot loader to enroll them.
    pub enroll_reboots: bool,
    pub grub: bool,
    /// GRUB installs an EFI binary.
    pub grub_efi: bool,
    /// GRUB installs to at least one disk's boot sector (BIOS).
    pub grub_bios: bool,
    /// `boot.loader.efi.canTouchEfiVariables`: writes boot entries into the
    /// firmware's variables. lanzaboote doesn't, whatever this says.
    pub efi_variables: bool,
    /// `boot.loader.efi.efiSysMountPoint`: where the EFI system partition is
    /// mounted, below the root.
    pub esp_mount_point: String,
}

/// The configuration's SSH server.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Ssh {
    /// `services.openssh.enable`: whether the host key can be checked after
    /// the first boot.
    pub enable: bool,
    pub ports: Vec<u16>,
    /// The first ed25519 entry of `services.openssh.hostKeys`: where a
    /// pulled host key goes.
    pub host_key_path: Option<String>,
    /// Whether the SSH server starts only after lanzaboote prepared the
    /// Secure Boot keys, so not on a first boot that reboots to enroll them.
    pub after_key_preparation: bool,
}

/// The configuration's disko setup.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Disko {
    /// Where the disko script mounts everything, `/mnt` by default.
    pub root_mount_point: String,
    /// `disko.devices.disk`, by name.
    pub disks: BTreeMap<String, DiskoDisk>,
    /// `disko.devices.zpool` names, exported before the first boot.
    pub zpools: Vec<String>,
    /// Whether the installed system recreates `/dev/disk/by-pixie/<role>`
    /// (`nixosModules.default` with agnostic disks).
    pub by_pixie_links: bool,
    /// What is encrypted, and where disko expects its keys.
    pub encryption: Encryption,
}

/// The encrypted parts of a disko layout.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
pub struct Encryption {
    pub luks: Vec<Luks>,
    /// ZFS datasets (and pools' root datasets) with a key location.
    pub zfs: Vec<ZfsKey>,
}

/// A LUKS device in the layout.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Luks {
    /// The mapper name.
    pub name: String,
    /// disko asks on its terminal when creating it.
    pub ask_password: bool,
    /// File on the target holding the passphrase for formatting.
    pub password_file: Option<String>,
    /// `settings.keyFile` (or the deprecated `keyFile`): a key file on the
    /// target, also used for unlocking at boot.
    pub key_file: Option<String>,
    /// More key files disko adds to the device.
    pub additional_key_files: Vec<String>,
}

/// A ZFS dataset's key, as disko creates it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct ZfsKey {
    /// `pool/dataset`, or `pool` for the root dataset.
    pub name: String,
    /// `prompt`, `file:///...` or `https://...`.
    pub keylocation: String,
    /// `passphrase`, `raw` or `hex`.
    pub keyformat: String,
}

/// One of disko's disks.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DiskoDisk {
    /// The device path, `None` if the configuration doesn't set it.
    pub device: Option<String>,
    /// GPT partition labels disko gives it. disko mounts by these, so no
    /// other disk on the target may carry them.
    pub part_labels: Vec<String>,
}

/// What gets pushed to the target.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Built {
    /// `system.build.diskoScript`: destroy, format and mount.
    pub disko_script: String,
    /// `system.build.toplevel`.
    pub toplevel: String,
}

impl Configuration {
    /// `name` must be a plain attribute name; it ends up in an attribute path.
    pub fn new(flake: &str, name: &str) -> Result<Self> {
        let plain = !name.is_empty()
            && name
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.' | b'\''));
        if !plain {
            bail!("nixosConfigurations.{name:?}: nix-pixie only handles plain attribute names");
        }
        Ok(Self {
            flake: flake.to_string(),
            name: name.to_string(),
        })
    }

    /// The configuration's attribute name.
    pub fn name(&self) -> &str {
        &self.name
    }

    /// The installable for `config<path>`, e.g. `.system.build.toplevel`.
    fn attr(&self, path: &str) -> String {
        format!(
            "{}#nixosConfigurations.\"{}\".config{path}",
            self.flake, self.name
        )
    }

    /// Evaluates [`Facts`]. Cheap compared to building.
    pub async fn facts(&self) -> Result<Facts> {
        let attr = self.attr("");
        let output = nix::command()
            .args(["eval", "--json", &attr, "--apply", FACTS])
            .output()
            .await
            .context("running `nix eval` (is Nix installed?)")?;
        if !output.status.success() {
            bail!(
                "evaluating nixosConfigurations.{} failed:\n{}",
                self.name,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        serde_json::from_slice(&output.stdout)
            .with_context(|| format!("unexpected facts about nixosConfigurations.{}", self.name))
    }

    /// Builds the disko script and the system in one evaluation, with Nix's
    /// progress on the running step.
    pub async fn build(&self) -> Result<Built> {
        let started = std::time::Instant::now();
        let mut command = nix::command();
        command
            .args(["build", "--no-link", "--json"])
            .arg(self.attr(".system.build.diskoScript"))
            .arg(self.attr(".system.build.toplevel"));
        let output = nixlog::run(command).await.context("running `nix build`")?;
        if !output.status.success() {
            bail!(
                "building nixosConfigurations.{} failed (see above)",
                self.name
            );
        }
        let built = parse_build_output(&output.stdout)?;
        let seconds = started.elapsed().as_secs_f64();
        // Nix's progress is only read on a live console.
        match output.progress.outcome() {
            done if done.is_empty() => info!(seconds, toplevel = %built.toplevel, "built"),
            done => info!(seconds, toplevel = %built.toplevel, nix = done, "built"),
        }
        Ok(built)
    }
}

/// `nix build --json` lists results in the order of the installables.
pub fn parse_build_output(json: &[u8]) -> Result<Built> {
    #[derive(Deserialize)]
    struct Result {
        outputs: BTreeMap<String, String>,
    }
    let results: Vec<Result> =
        serde_json::from_slice(json).context("unexpected output of `nix build --json`")?;
    let out = |r: &Result| r.outputs.get("out").cloned();
    match results.as_slice() {
        [disko, toplevel] => Ok(Built {
            disko_script: out(disko).context("the disko script has no `out`")?,
            toplevel: out(toplevel).context("the system has no `out`")?,
        }),
        other => bail!("`nix build` reported {} results, expected 2", other.len()),
    }
}
