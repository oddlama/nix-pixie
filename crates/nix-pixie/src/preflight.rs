//! Checks that fail before anything is erased, when the configuration can't
//! work on the target as it is.

use anyhow::{Result, bail};
use nix_pixie_proto::inventory::Firmware;

use crate::hooks::{self, Step};
use crate::metadata::{BootCheck, HostKeyMode, ID, Machine, PrepareKeys};
use crate::persist::{self, Placement};
use crate::system::{Boot, Mount, Ssh};

/// Checks that depend only on the chosen machine, not on how it was picked
/// or whether its NixOS configuration can already be evaluated.
pub fn check_machine(name: &str, machine: &Machine, boot_check: BootCheck) -> Result<()> {
    let schedule = hooks::schedule(&machine.hooks)?;
    if machine.host_key.mode == HostKeyMode::Push
        && !schedule.all().any(|(step, _)| step < Step::HostKey)
    {
        bail!(
            "{name} has hostKey.mode = \"push\" but no hook before `host-key` to provide \
             $PIXIE_OUT/host-key"
        );
    }
    if boot_check == BootCheck::Hooks && schedule.after(Step::Boot).is_empty() {
        bail!(
            "{name} checks its first boot with hooks (bootCheck = \"hooks\"), but no hook runs \
             after `boot`"
        );
    }
    if let Some(file) = &machine.disks.file
        && file.contains(ID)
    {
        bail!(
            "disks.file ({file}) can't depend on the id: the configuration reads one file. \
             For many devices, choose their disks with disks.rules"
        );
    }
    crate::encrypt::check_recipients(&machine.secrets.recipients)
}

/// Whether checking the installed system by its SSH host key can be fooled:
/// a first boot that reboots to enroll the Secure Boot keys (lanzaboote's
/// `autoReboot`) would answer with the key, and the check report it up,
/// unless the SSH server waits for the keys. Keys staged during the
/// install leave the first boot nothing to reboot for.
pub fn check_boot_check(
    boot: &Boot,
    ssh: &Ssh,
    boot_check: BootCheck,
    prepare: PrepareKeys,
    configuration: &str,
) -> Result<()> {
    if !ssh.enable || boot_check != BootCheck::Ssh {
        return Ok(());
    }
    if ssh.host_key_path.is_none() {
        bail!(
            "nixosConfigurations.{configuration}: the SSH boot check needs an ed25519 key in \
             services.openssh.hostKeys. Add one, or use bootCheck = \"hooks\" or \"none\""
        );
    }
    if boot.enroll_keys
        && !boot.stages_keys(prepare)
        && boot.enroll_reboots
        && !ssh.after_key_preparation
    {
        bail!(
            "nixosConfigurations.{configuration} reboots on its first boot to enroll its Secure \
             Boot keys (boot.lanzaboote.autoEnrollKeys.autoReboot), and its SSH server may \
             answer before that: the check after the install would report the machine up \
             before Secure Boot is. Import nix-pixie.nixosModules.default, which has the SSH \
             server wait for the keys, or order sshd after prepare-sb-auto-enroll.service \
             yourself; or check another way (bootCheck = \"hooks\" or \"none\")"
        );
    }
    Ok(())
}

/// Whether the install can make and stage the Secure Boot keys where the
/// installed system finds them: below `boot.lanzaboote.pkiBundle`, on a
/// filesystem the install writes to and the system mounts again.
pub fn check_staging(
    boot: &Boot,
    mounts: &[Mount],
    prepare: PrepareKeys,
    configuration: &str,
) -> Result<()> {
    if !boot.stages_keys(prepare) {
        return Ok(());
    }
    let first_boot = "or leave the keys to the first boot (the machine's \
                      secureBoot.prepareKeys = \"first-boot\")";
    let Some(bundle) = &boot.pki_bundle else {
        bail!(
            "nixosConfigurations.{configuration} enrolls Secure Boot keys, but sets no \
             boot.lanzaboote.pkiBundle for them to be made or found in: set it, {first_boot}"
        );
    };
    let keys = format!("{}/keys", bundle.trim_end_matches('/'));
    let placement = persist::placement(mounts, &keys);
    let Some(problem) = placement.problem("the Secure Boot keys", &keys, configuration) else {
        return Ok(());
    };
    match placement {
        Placement::Hidden { .. } => bail!(
            "{problem}. Point boot.lanzaboote.pkiBundle at {}, where they are kept, {first_boot}",
            placement
                .instead()
                .and_then(|path| path.strip_suffix("/keys"))
                .unwrap_or("the directory shown there")
        ),
        Placement::Lost(_) | Placement::Kept => bail!(
            "{problem}. Point boot.lanzaboote.pkiBundle at a filesystem that is kept across \
             boots, {first_boot}"
        ),
    }
}

/// Whether the configuration's boot loader can boot on the target's
/// firmware, judged by how the target booted the installer.
pub fn check_boot(boot: &Boot, firmware: &Firmware, configuration: &str) -> Result<()> {
    let who = format!("nixosConfigurations.{configuration}");
    let grub_bios = boot.grub_targets().next().is_some();
    if firmware.uefi {
        if grub_bios && !boot.grub_efi && !boot.systemd_boot && !boot.lanzaboote {
            bail!(
                "{who} installs GRUB for BIOS only, but the target booted the installer with UEFI: \
                 it would only boot with legacy boot (CSM) enabled. Boot the installer in legacy \
                 mode if that is what you want, or use an EFI boot loader (systemd-boot, or \
                 boot.loader.grub.efiSupport)"
            );
        }
        if boot.enroll_keys && firmware.setup_mode != Some(true) {
            let state = if firmware.setup_mode.is_none() {
                "doesn't say whether it is"
            } else {
                "is not"
            };
            bail!(
                "{who} enrolls its Secure Boot keys on its first boot \
                 (boot.lanzaboote.autoEnrollKeys), which works only while the firmware is in \
                 Setup Mode. The target's firmware {state}, so the machine would run without \
                 Secure Boot. Clear its Secure Boot keys in the firmware settings (\"Reset to \
                 Setup Mode\", \"Delete all keys\" or similar), then boot the installer again"
            );
        }
        return Ok(());
    }
    let bios = "the target booted the installer in BIOS (legacy) mode. If it has UEFI, boot \
                the installer with UEFI; otherwise use GRUB for BIOS (a 1M partition of type \
                EF02)";
    if boot.systemd_boot {
        bail!("{who} uses systemd-boot, which needs UEFI, but {bios}");
    }
    if boot.lanzaboote {
        bail!("{who} uses lanzaboote, which needs UEFI, but {bios}");
    }
    if boot.grub && boot.grub_efi && !grub_bios {
        bail!("{who} installs GRUB for EFI only, but {bios}");
    }
    if boot.efi_variables {
        bail!("{who} sets boot.loader.efi.canTouchEfiVariables, which needs UEFI, but {bios}");
    }
    Ok(())
}
