//! Tests for `nix_pixie::disko`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use std::path::PathBuf;

use nix_pixie::disko::*;
use nix_pixie::inventory::mark_formatted;
use nix_pixie::state::StateDir;
use nix_pixie_proto::ctrl::DiskAssignment;
use nix_pixie_proto::inventory::{Content, Disk};

fn assignment(role: &str, device: &str) -> DiskAssignment {
    DiskAssignment {
        role: role.into(),
        device: device.into(),
        link: true,
    }
}

#[test]
fn plain_names() {
    for ok in ["main", "data0", "nvme0n1", "mmcblk0", "a.b_c-d"] {
        assert!(is_plain_name(ok), "{ok}");
    }
    for bad in [
        "",
        "-x",
        ".hidden",
        "a/b",
        "..",
        "a b",
        "x\n",
        &"a".repeat(65),
    ] {
        assert!(!is_plain_name(bad), "{bad:?}");
    }
}

#[test]
fn assignments_must_be_unique_and_plain() {
    assert_eq!(
        check_assignments(&[assignment("main", "vdb"), assignment("data", "vdc")]),
        Ok(())
    );
    assert!(check_assignments(&[]).is_err());
    let twice_role = check_assignments(&[assignment("main", "vdb"), assignment("main", "vdc")]);
    assert!(twice_role.unwrap_err().contains("role main"));
    let twice_disk = check_assignments(&[assignment("main", "vdb"), assignment("data", "vdb")]);
    assert!(twice_disk.unwrap_err().contains("vdb"));
    assert!(check_assignments(&[assignment("../etc", "vdb")]).is_err());
    assert!(check_assignments(&[assignment("main", "../sda")]).is_err());
}

#[test]
fn links_like_udev_and_replaces_atomically() {
    let dir: PathBuf =
        std::env::temp_dir().join(format!("nix-pixie-test-links-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let by_pixie = dir.join("disk/by-pixie");

    let plan = plan("vdb");
    assert!(plan.check_links(&by_pixie).is_err());
    link(&by_pixie, "main", "vdb").unwrap();
    plan.check_links(&by_pixie).unwrap();
    assert_eq!(
        std::fs::read_link(by_pixie.join("main")).unwrap(),
        PathBuf::from("../../vdb")
    );
    // A second install with another disk replaces the link.
    link(&by_pixie, "main", "vdc").unwrap();
    assert!(plan.check_links(&by_pixie).is_err());
    assert_eq!(
        std::fs::read_link(by_pixie.join("main")).unwrap(),
        PathBuf::from("../../vdc")
    );
    let names: Vec<_> = std::fs::read_dir(&by_pixie)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(names, ["main"], "no temporary files left");
    std::fs::remove_dir_all(&dir).unwrap();
}

fn plan(device: &str) -> DiskPlan {
    DiskPlan {
        disks: vec![assignment("main", device)],
        labels: ["disk-main-root".into(), "zroot".into()].into(),
    }
}

fn disk() -> Disk {
    Disk {
        name: "vdb".into(),
        diskseq: 12,
        by_id: vec!["virtio-one".into(), "wwn-one".into()],
        serial: Some("one".into()),
        size_bytes: 1 << 30,
        ..Disk::default()
    }
}

fn installed() -> Disk {
    Disk {
        partition_table: Some("gpt".into()),
        partition_table_uuid: Some("original".into()),
        contents: vec![Content {
            device: "vdb1".into(),
            partlabel: Some("disk-main-root".into()),
            fstype: Some("ext4".into()),
            uuid: Some("filesystem".into()),
            ..Content::default()
        }],
        mounts: vec!["/mnt".into()],
        ..disk()
    }
}

#[test]
fn checks_both_inventories_not_just_the_current_name_and_installability() {
    let plan = plan("vdb");
    let original = [disk()];
    plan.check(&original, &original).unwrap();
    assert!(plan.check(&original, &[]).is_err());
    assert!(plan.check(&[], &original).is_err());
    for changed in [
        Disk {
            diskseq: 13,
            ..disk()
        },
        Disk {
            diskseq: 0,
            ..disk()
        },
        Disk {
            serial: None,
            ..disk()
        },
        Disk {
            serial: Some("two".into()),
            ..disk()
        },
        Disk {
            by_id: vec!["virtio-one".into()],
            ..disk()
        },
        Disk {
            size_bytes: 2 << 30,
            ..disk()
        },
        Disk {
            read_only: true,
            ..disk()
        },
        Disk {
            mounts: vec!["/iso".into()],
            ..disk()
        },
        Disk {
            mounts: vec!["[SWAP]".into()],
            ..disk()
        },
        Disk {
            partition_table: Some("gpt".into()),
            ..disk()
        },
        Disk {
            contents: vec![Content::default()],
            ..disk()
        },
        Disk {
            formatted_this_boot: true,
            ..disk()
        },
    ] {
        let changed = [changed];
        assert!(plan.check(&original, &changed).is_err(), "{changed:?}");
        assert!(plan.check(&changed, &original).is_err(), "{changed:?}");
        if !changed[0].installable() {
            assert!(plan.check(&changed, &changed).is_err());
        }
    }
    let anonymous = [Disk {
        serial: None,
        by_id: vec![],
        ..disk()
    }];
    plan.check(&anonymous, &anonymous).unwrap();
    let mut replaced = anonymous.clone();
    replaced[0].diskseq += 1;
    assert!(plan.check(&anonymous, &replaced).is_err());
}

#[test]
fn approval_to_wipe_data_does_not_cover_different_data_or_mounts() {
    let plan = plan("vdb");
    let original = [Disk {
        formatted_this_boot: true,
        ..installed()
    }];
    plan.check(&original, &original).unwrap();
    let mut changed = original.clone();
    changed[0].contents[0].uuid = Some("new-filesystem".into());
    assert!(plan.check(&original, &changed).is_err());
    let mut changed = original.clone();
    changed[0].partition_table_uuid = Some("different".into());
    assert!(plan.check(&original, &changed).is_err());
    let mut changed = original.clone();
    changed[0].mounts.push("/elsewhere".into());
    assert!(plan.check(&original, &changed).is_err());
}

#[test]
fn late_clashes_and_ambiguous_targets_are_refused_but_unrelated_changes_are_fine() {
    let original = [disk()];
    let plan = plan("vdb");
    let mut present = [
        disk(),
        Disk {
            name: "vdc".into(),
            diskseq: 13,
            by_id: vec!["virtio-two".into()],
            ..disk()
        },
    ];
    plan.check(&original, &present).unwrap();
    present[1].contents = installed().contents;
    let reason = plan.check(&original, &present).unwrap_err();
    assert!(reason.contains("vdc (disk-main-root)"), "{reason}");
    present[1].contents = vec![Content {
        fstype: Some("zfs_member".into()),
        label: Some("zroot".into()),
        ..Content::default()
    }];
    assert!(
        plan.check(&original, &present)
            .unwrap_err()
            .contains("vdc (zroot)")
    );
    present[1].contents.clear();
    present[1].by_id.push("wwn-one".into());
    assert!(plan.check(&original, &present).is_err());
    present[1].by_id.clear();
    present[1].diskseq = 12;
    assert!(plan.check(&original, &present).is_err());
    present[1].diskseq = 13;
    present[1].name = "vdb".into();
    assert!(plan.check(&original, &present).is_err());
}

#[test]
fn every_assignment_is_checked_even_if_the_first_disk_still_matches() {
    let mut plan = plan("vdb");
    plan.disks.push(DiskAssignment {
        link: false,
        ..assignment("data", "vdc")
    });
    let original = [
        disk(),
        Disk {
            name: "vdc".into(),
            diskseq: 13,
            by_id: vec!["virtio-two".into()],
            ..disk()
        },
    ];
    let mut fresh = original.clone();
    fresh.reverse();
    assert_eq!(
        plan.check(&original, &fresh).unwrap(),
        [&original[0], &original[1]]
    );
    fresh[0].diskseq += 1;
    assert!(plan.check(&original, &fresh).unwrap_err().contains("vdc"));
}

#[test]
fn boot_loader_rechecks_aliases_and_identity_after_the_copy_not_old_contents() {
    let dir = nix_pixie::state::private_dir().unwrap();
    let links = dir.path().join("disk/by-pixie");
    let plan = plan("vdb");
    let original = [disk()];
    let check = |present: &[Disk]| plan.check_install(&original, present, &links);
    link(&links, "main", "vdb").unwrap();
    check(&[installed()]).unwrap();

    // GRUB may use a secondary alias, not just the pin or the role.
    let mut formatted = installed();
    let alias = formatted.by_id.pop().unwrap();
    let other = Disk {
        name: "vdc".into(),
        diskseq: 13,
        by_id: vec![alias],
        ..Disk::default()
    };
    assert!(check(&[formatted, other]).is_err());
    let mut replaced = installed();
    replaced.diskseq += 1;
    assert!(check(&[replaced]).is_err());
    link(&links, "main", "vdc").unwrap();
    assert!(check(&[installed()]).is_err());
}

#[test]
fn only_the_exact_successful_install_is_trusted_across_agent_restarts() {
    let dir = nix_pixie::state::private_dir().unwrap();
    let state = StateDir::create(dir.path().to_owned()).unwrap();
    let plan = plan("vdb");
    let original = [disk()];
    for bad in ["vdb", "{broken"] {
        state.write("formatted", bad).unwrap();
        assert_eq!(formatted(&state), Vec::<Disk>::new());
    }
    let replaced = Disk {
        diskseq: 14,
        ..installed()
    };
    assert!(
        plan.record_success(&state, &original, std::slice::from_ref(&replaced))
            .is_err()
    );
    assert_eq!(formatted(&state), Vec::<Disk>::new());
    plan.record_success(&state, &original, &[installed()])
        .unwrap();
    let saved = formatted(&StateDir::create(dir.path().to_owned()).unwrap());
    let mut retry = [installed()];
    mark_formatted(&mut retry, &saved);
    assert!(retry[0].formatted_this_boot && retry[0].installable() && retry[0].has_data());
    plan.check(&retry, &retry).unwrap();
    let mut untrusted = [
        replaced,
        Disk {
            by_id: vec![],
            ..installed()
        },
        Disk {
            mounts: vec!["/other".into()],
            ..installed()
        },
        Disk {
            contents: vec![],
            ..installed()
        },
        Disk {
            serial: None,
            ..installed()
        },
    ];
    mark_formatted(&mut untrusted, &saved);
    assert!(
        untrusted
            .iter()
            .all(|d| !d.formatted_this_boot && !d.installable())
    );
    let previous = serde_json::json!({"boot_id":"earlier-boot", "disks":saved});
    state.write("formatted", &previous.to_string()).unwrap();
    assert_eq!(formatted(&state), Vec::<Disk>::new());
}

#[test]
fn kept_key_files_are_overwritten_and_removed() {
    use std::os::unix::fs::PermissionsExt;

    let dir = std::env::temp_dir().join(format!("nix-pixie-test-wipe-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let key = dir.join("secret.key");
    std::fs::write(&key, b"secretsecret").unwrap();
    std::fs::set_permissions(&key, std::fs::Permissions::from_mode(0o400)).unwrap();
    // Its contents, seen through another name once it is gone.
    let other = dir.join("other-name");
    std::fs::hard_link(&key, &other).unwrap();
    drop(nix_pixie::disko::KeyFiles::new(vec![key.clone()]));
    assert!(!key.exists());
    assert_eq!(std::fs::read(&other).unwrap(), vec![0; 12]);
    std::fs::remove_dir_all(dir).unwrap();
}
