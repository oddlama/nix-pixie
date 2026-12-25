//! Tests for `nix_pixie::preflight`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use nix_pixie::metadata::{BootCheck, Hook, HostKeyMode, Machine, PrepareKeys};
use nix_pixie::preflight::{check_boot, check_boot_check, check_machine, check_staging};
use nix_pixie::system::{Boot, Mount, Ssh};
use nix_pixie_proto::inventory::Firmware;

const BIOS: Firmware = Firmware {
    uefi: false,
    secure_boot: None,
    setup_mode: None,
};
const UEFI: Firmware = Firmware {
    uefi: true,
    secure_boot: Some(false),
    setup_mode: Some(false),
};

fn grub(efi: bool, bios: bool) -> Boot {
    Boot {
        grub: true,
        grub_efi: efi,
        grub_devices: vec![if bios { "/dev/vdb" } else { "nodev" }.into()],
        ..Boot::default()
    }
}

fn systemd_boot() -> Boot {
    Boot {
        systemd_boot: true,
        efi_variables: true,
        ..Boot::default()
    }
}

fn refusal(boot: &Boot, firmware: &Firmware) -> String {
    format!("{:#}", check_boot(boot, firmware, "web1").unwrap_err())
}

#[test]
fn loaders_that_fit_the_firmware_pass() {
    for (boot, firmware) in [
        (grub(false, true), &BIOS),
        (grub(true, true), &BIOS),
        (grub(true, true), &UEFI),
        (grub(true, false), &UEFI),
        (systemd_boot(), &UEFI),
        // No boot loader of ours: nothing to check.
        (Boot::default(), &BIOS),
        (Boot::default(), &UEFI),
    ] {
        assert!(
            check_boot(&boot, firmware, "web1").is_ok(),
            "{boot:?} on {firmware:?}"
        );
    }
}

#[test]
fn efi_loaders_are_refused_on_bios() {
    let sd = refusal(&systemd_boot(), &BIOS);
    assert!(
        sd.contains("systemd-boot") && sd.contains("BIOS (legacy) mode"),
        "{sd}"
    );
    let lanzaboote = Boot {
        lanzaboote: true,
        ..Boot::default()
    };
    assert!(refusal(&lanzaboote, &BIOS).contains("lanzaboote"));
    assert!(refusal(&grub(true, false), &BIOS).contains("GRUB for EFI only"));
    let variables = Boot {
        efi_variables: true,
        ..grub(false, true)
    };
    assert!(refusal(&variables, &BIOS).contains("canTouchEfiVariables"));
}

fn enrolling(setup_mode: Option<bool>) -> (Boot, Firmware) {
    let boot = Boot {
        lanzaboote: true,
        enroll_keys: true,
        ..Boot::default()
    };
    (boot, Firmware { setup_mode, ..UEFI })
}

#[test]
fn enrolling_secure_boot_keys_needs_setup_mode() {
    let (boot, firmware) = enrolling(Some(true));
    assert!(check_boot(&boot, &firmware, "web1").is_ok());
    let (boot, firmware) = enrolling(Some(false));
    let err = refusal(&boot, &firmware);
    assert!(
        err.contains("is not") && err.contains("Setup Mode") && err.contains("autoEnrollKeys"),
        "{err}"
    );
    let (boot, firmware) = enrolling(None);
    assert!(refusal(&boot, &firmware).contains("doesn't say whether it is"));
}

#[test]
fn lanzaboote_without_enrolling_leaves_the_keys_alone() {
    let boot = Boot {
        lanzaboote: true,
        ..Boot::default()
    };
    // Keys already enrolled, by hand or by an earlier install.
    assert!(check_boot(&boot, &UEFI, "web1").is_ok());
}

#[test]
fn bios_only_grub_is_refused_on_uefi() {
    let err = refusal(&grub(false, true), &UEFI);
    assert!(err.contains("BIOS only") && err.contains("CSM"), "{err}");
}

fn ssh(after_key_preparation: bool) -> Ssh {
    Ssh {
        enable: true,
        ports: vec![22],
        host_key_path: Some("/etc/ssh/ssh_host_ed25519_key".into()),
        after_key_preparation,
    }
}

#[test]
fn validate_the_effective_boot_check_and_hook_order_before_any_hook_runs() {
    let mut machine: Machine = serde_json::from_value(serde_json::json!({
        "configuration": "web1", "match": {"mac": [], "dmiSerial": []},
        "hostKey": {"mode": "none"}, "disks": {}, "facter": {}, "hooks": {}
    }))
    .unwrap();
    let check = |m: &Machine, how| check_machine("web1", m, how);
    check(&machine, BootCheck::Ssh).unwrap();
    assert!(check(&machine, BootCheck::Hooks).is_err());
    machine.hooks.insert(
        "watch".into(),
        Hook {
            command: "watch".into(),
            args: vec![],
            after: vec!["boot".into()],
            before: vec![],
        },
    );
    check(&machine, BootCheck::Hooks).unwrap();
    machine.host_key.mode = HostKeyMode::Push;
    assert!(check(&machine, BootCheck::Hooks).is_err());
    machine.host_key.mode = HostKeyMode::None;
    machine.disks.file = Some("devices/{id}/disks.json".into());
    assert!(check(&machine, BootCheck::Hooks).is_err());
    machine.disks.file = None;
    machine.secrets.recipients = vec!["invalid".into()];
    assert!(check(&machine, BootCheck::Hooks).is_err());
}

#[test]
fn an_ssh_check_needs_a_key_it_can_scan() {
    let server = Ssh {
        host_key_path: None,
        ..ssh(false)
    };
    let check =
        |how| check_boot_check(&Boot::default(), &server, how, PrepareKeys::Install, "web1");
    assert!(
        check(BootCheck::Ssh)
            .unwrap_err()
            .to_string()
            .contains("ed25519")
    );
    check(BootCheck::Hooks).unwrap();
    check(BootCheck::Nothing).unwrap();
}

#[test]
fn a_first_boot_that_reboots_to_enroll_must_not_answer_ssh() {
    let reboots = Boot {
        lanzaboote: true,
        enroll_keys: true,
        enroll_reboots: true,
        ..Boot::default()
    };
    let check = |boot: &Boot, ssh: &Ssh, by: BootCheck| {
        check_boot_check(boot, ssh, by, PrepareKeys::FirstBoot, "web1")
    };
    let err = format!(
        "{:#}",
        check(&reboots, &ssh(false), BootCheck::Ssh).unwrap_err()
    );
    assert!(err.contains("nixosModules.default"), "{err}");
    assert!(err.contains("autoReboot"), "{err}");

    // The SSH server waits for the keys; or nothing looks at it; or the first
    // boot doesn't reboot (the keys are enrolled on the next, whenever).
    assert!(check(&reboots, &ssh(true), BootCheck::Ssh).is_ok());
    assert!(check(&reboots, &ssh(false), BootCheck::Hooks).is_ok());
    assert!(check(&reboots, &ssh(false), BootCheck::Nothing).is_ok());
    let without_ssh = Ssh {
        enable: false,
        ..ssh(false)
    };
    assert!(check(&reboots, &without_ssh, BootCheck::Ssh).is_ok());
    let no_reboot = Boot {
        enroll_reboots: false,
        ..reboots.clone()
    };
    assert!(check(&no_reboot, &ssh(false), BootCheck::Ssh).is_ok());
}

#[test]
fn keys_staged_during_the_install_leave_the_first_boot_nothing_to_reboot_for() {
    let reboots = Boot {
        lanzaboote: true,
        enroll_keys: true,
        enroll_reboots: true,
        ..Boot::default()
    };
    assert!(
        check_boot_check(
            &reboots,
            &ssh(false),
            BootCheck::Ssh,
            PrepareKeys::Install,
            "web1"
        )
        .is_ok()
    );
}

fn mount(point: &str, source: &str, fs_type: &str, options: &[&str]) -> Mount {
    Mount {
        mount_point: point.into(),
        source: Some(source.into()),
        fs_type: fs_type.into(),
        options: options.iter().map(|o| (*o).to_string()).collect(),
    }
}

fn staging(pki_bundle: Option<&str>) -> Boot {
    Boot {
        lanzaboote: true,
        enroll_keys: true,
        pki_bundle: pki_bundle.map(Into::into),
        ..Boot::default()
    }
}

#[test]
fn keys_are_staged_only_where_the_installed_system_keeps_them() {
    let disk = [mount("/", "/dev/vda2", "ext4", &[])];
    let stage = |boot: &Boot, mounts: &[Mount]| {
        check_staging(boot, mounts, PrepareKeys::Install, "web1").map_err(|e| format!("{e:#}"))
    };
    stage(&staging(Some("/var/lib/sbctl")), &disk).unwrap();

    // Impermanence: a tmpfs root, the bundle bind-mounted from /persist.
    let impermanent = [
        mount("/", "none", "tmpfs", &["mode=755"]),
        mount("/persist", "/dev/vda2", "ext4", &[]),
        mount(
            "/var/lib/sbctl",
            "/persist/var/lib/sbctl",
            "none",
            &["bind"],
        ),
    ];
    let err = stage(&staging(Some("/var/lib/sbctl")), &impermanent).unwrap_err();
    assert!(
        err.contains("bind-mounts /persist/var/lib/sbctl over /var/lib/sbctl")
            && err.contains("Point boot.lanzaboote.pkiBundle at /persist/var/lib/sbctl,")
            && err.contains("secureBoot.prepareKeys = \"first-boot\""),
        "{err}"
    );
    // Pointed at the persistent path itself, as the refusal says.
    stage(&staging(Some("/persist/var/lib/sbctl")), &impermanent).unwrap();
    let err = stage(&staging(Some("/etc/secureboot")), &impermanent).unwrap_err();
    assert!(
        err.contains("mounts a tmpfs at /")
            && err.contains("a filesystem that is kept across boots"),
        "{err}"
    );
    let err = stage(&staging(None), &disk).unwrap_err();
    assert!(err.contains("sets no boot.lanzaboote.pkiBundle"), "{err}");
}

#[test]
fn keys_left_to_the_first_boot_are_none_of_the_installs_business() {
    let impermanent = [
        mount("/", "none", "tmpfs", &[]),
        mount(
            "/var/lib/sbctl",
            "/persist/var/lib/sbctl",
            "none",
            &["bind"],
        ),
    ];
    let boot = staging(Some("/var/lib/sbctl"));
    check_staging(&boot, &impermanent, PrepareKeys::FirstBoot, "web1").unwrap();
    // Nothing enrolls keys by itself: nothing to stage.
    let plain = Boot {
        enroll_keys: false,
        ..boot
    };
    check_staging(&plain, &impermanent, PrepareKeys::Install, "web1").unwrap();
}
