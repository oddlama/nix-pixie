//! Tests for `nix_pixie::install`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use nix_pixie::install::*;

fn args(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| (*s).to_string()).collect()
}

#[test]
fn disk_arguments() {
    let parsed = parse_disk_args(&args(&["main=nvme0n1", "data=/dev/disk/by-id/ata-X"])).unwrap();
    assert_eq!(parsed["main"], "nvme0n1");
    assert_eq!(parsed["data"], "/dev/disk/by-id/ata-X");
    for bad in [
        &["main"][..],
        &["=vdb"],
        &["main="],
        &["main=vdb", "main=vdc"],
    ] {
        assert!(parse_disk_args(&args(bad)).is_err(), "{bad:?}");
    }
}

#[test]
fn tail_keeps_the_last_lines_and_strips_terminal_control() {
    let mut tail = Tail::default();
    for i in 0..100 {
        tail.push(format!("line {i}\n").as_bytes());
    }
    tail.push(b"\x1b[2Jcleared\n");
    let shown = tail.lines(3);
    assert_eq!(shown, "line 98\nline 99\n[2Jcleared");
}

#[test]
fn tail_is_bounded() {
    let mut tail = Tail::default();
    for _ in 0..1000 {
        tail.push(&[b'x'; 1024]);
    }
    tail.push(b"\nend");
    assert_eq!(tail.lines(1), "end");
    assert!(tail.lines(2).len() < 70 * 1024);
}

#[tokio::test]
async fn unseen_or_changed_pins_are_never_overwritten() {
    use nix_pixie::plan::Choice;
    use nix_pixie::state::private_dir;
    use nix_pixie::system::{Disko, DiskoDisk, Encryption};
    use std::fs;

    let checkout = private_dir().unwrap();
    let root = checkout.path();
    let file = "machines/web1/disks.json";
    let path = root.join(file);
    let config = |device: &str| Disko {
        root_mount_point: "/mnt".into(),
        disks: [(
            "main".into(),
            DiskoDisk {
                device: Some(device.into()),
                part_labels: vec![],
            },
        )]
        .into(),
        by_pixie_links: false,
        zpools: vec![],
        encryption: Encryption::default(),
    };
    let chosen = |id: &str| {
        [Choice {
            name: "main".into(),
            role: "main".into(),
            disk: "vdb".into(),
            pin: Some(format!("/dev/disk/by-id/{id}")),
            link: false,
        }]
    };
    let empty = config("/dev/disk/by-pixie/main");
    let pinned = config("/dev/disk/by-id/old");
    publish_pins(root, file, &empty, &chosen("old"))
        .await
        .unwrap();
    let old = fs::read(&path).unwrap();
    // Even valid pins must not be read or replaced through a linked parent.
    let outside = private_dir().unwrap();
    let linked = outside.path().join("disks.json");
    fs::write(&linked, &old).unwrap();
    std::os::unix::fs::symlink(outside.path(), root.join("machines/web2")).unwrap();
    for (name, planned) in [("disks.json", &pinned), ("other.json", &empty)] {
        let file = format!("machines/web2/{name}");
        assert!(
            publish_pins(root, &file, planned, &chosen("new"))
                .await
                .is_err()
        );
    }
    assert_eq!(fs::read(linked).unwrap(), old);
    assert!(!outside.path().join("other.json").exists());
    let error = publish_pins(root, file, &empty, &chosen("new"))
        .await
        .unwrap_err();
    assert!(error.to_string().contains("git add"), "{error}");
    assert_eq!(fs::read(&path).unwrap(), old);
    let lock = fs::File::open(&path).unwrap();
    lock.try_lock().unwrap();
    assert!(
        publish_pins(root, file, &pinned, &chosen("new"))
            .await
            .is_err()
    );
    drop(lock);
    publish_pins(root, file, &pinned, &chosen("new"))
        .await
        .unwrap();
    assert!(
        publish_pins(root, file, &pinned, &chosen("other"))
            .await
            .is_err()
    );
    assert_eq!(
        fs::read(&path).unwrap(),
        nix_pixie::plan::pins_json(&chosen("new")).unwrap()
    );
    for invalid in ["{", r#"{"extra":"/dev/disk/by-id/extra"}"#] {
        fs::write(&path, invalid).unwrap();
        assert!(
            publish_pins(root, file, &pinned, &chosen("new"))
                .await
                .is_err()
        );
        assert_eq!(fs::read_to_string(&path).unwrap(), invalid);
    }
}

fn disk(device: &str) -> nix_pixie::system::DiskoDisk {
    nix_pixie::system::DiskoDisk {
        device: Some(device.into()),
        part_labels: vec![],
    }
}

fn pinning() -> (nix_pixie::system::Facts, [nix_pixie::plan::Choice; 2]) {
    use nix_pixie::plan::Choice;
    use nix_pixie::system::{Boot, Disko, Encryption, Facts, Ssh};
    let facts = Facts {
        system: "x86_64-linux".into(),
        disko: Some(Disko {
            root_mount_point: "/mnt".into(),
            disks: [
                ("main".to_string(), disk("/dev/disk/by-pixie/main")),
                ("data".to_string(), disk("/dev/disk/by-id/nvme-data")),
            ]
            .into(),
            zpools: vec![],
            by_pixie_links: true,
            encryption: Encryption::default(),
        }),
        boot: Boot {
            grub: true,
            grub_devices: args(&[
                "/dev/disk/by-pixie/main",
                "nodev",
                "/dev/disk/by-id/nvme-data",
                "/dev/disk/by-id/wwn-data",
            ]),
            ..Boot::default()
        },
        ssh: Ssh {
            enable: true,
            ports: vec![22],
            host_key_path: None,
            after_key_preparation: false,
        },
        mounts: vec![nix_pixie::system::Mount {
            mount_point: "/".into(),
            source: Some("/dev/disk/by-pixie/main".into()),
            options: vec![],
            fs_type: "ext4".into(),
        }],
    };
    let choices = ["main", "data"].map(|role| Choice {
        name: role.into(),
        role: role.into(),
        disk: format!("nvme-{role}"),
        pin: Some(format!("/dev/disk/by-id/nvme-{role}")),
        link: false,
    });
    (facts, choices)
}

#[test]
fn every_build_must_match_the_planned_disks_after_pinning() {
    let (facts, choices) = pinning();
    let planned = planned_facts(&facts, &choices);
    let disks = &planned.disko.as_ref().unwrap().disks;
    // Recorded before the first build: what a rebuild evaluates to.
    assert_eq!(
        disks["main"].device.as_deref(),
        Some("/dev/disk/by-id/nvme-main")
    );
    assert_eq!(
        disks["data"].device.as_deref(),
        Some("/dev/disk/by-id/nvme-data")
    );
    assert_eq!(planned.ssh, facts.ssh);
    assert!(!planned.disko.as_ref().unwrap().by_pixie_links);
    assert_eq!(planned.mounts[0].source, choices[0].pin);
    planned.check_plan(&planned, "web1").unwrap();
    assert!(facts.check_plan(&planned, "web1").is_err());

    let mut actual = planned.clone();
    actual
        .disko
        .as_mut()
        .unwrap()
        .disks
        .insert("extra".into(), disk("/dev/sdc"));
    let error = actual.check_plan(&planned, "web1").unwrap_err();
    assert!(
        error
            .to_string()
            .contains("disks or disko settings changed")
    );
    let mut actual = planned.clone();
    actual
        .disko
        .as_mut()
        .unwrap()
        .disks
        .insert("main".into(), disk("/dev/sdc"));
    assert!(actual.check_plan(&planned, "web1").is_err());
    let mut actual = planned.clone();
    actual.mounts.clear();
    assert!(actual.check_plan(&planned, "web1").is_err());
}

#[test]
fn grub_follows_exact_pin_replacements_but_no_other_changes_at_build_time() {
    let (facts, mut choices) = pinning();
    let planned = planned_facts(&facts, &choices);
    assert_eq!(
        planned.boot.grub_devices,
        [
            "/dev/disk/by-id/nvme-main",
            "nodev",
            "/dev/disk/by-id/nvme-data",
            "/dev/disk/by-id/wwn-data",
        ]
    );
    for path in [
        "/dev/disk/by-pixie/main",
        "/dev/disk/by-id/other",
        "/dev/vdc",
    ] {
        let mut actual = planned.clone();
        actual.boot.grub_devices[0] = path.into();
        let error = actual.check_plan(&planned, "web1").unwrap_err();
        assert!(error.to_string().contains("GRUB devices changed"));
    }
    let mut extra = planned.clone();
    extra.boot.grub_devices.push("/dev/vdc".into());
    assert!(extra.check_plan(&planned, "web1").is_err());

    // Swap two pins in a single pass. An independent alias is not a pin.
    let [main, data] = &mut choices;
    std::mem::swap(&mut main.disk, &mut data.disk);
    std::mem::swap(&mut main.pin, &mut data.pin);
    let swapped = planned_facts(&planned, &choices);
    assert_eq!(
        swapped.boot.grub_devices,
        [
            "/dev/disk/by-id/nvme-data",
            "nodev",
            "/dev/disk/by-id/nvme-main",
            "/dev/disk/by-id/wwn-data",
        ]
    );
}
