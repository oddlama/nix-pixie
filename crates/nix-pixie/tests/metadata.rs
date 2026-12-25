//! Tests for `nix_pixie::metadata`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use std::fs;
use std::os::unix::fs::symlink;
use std::path::Path;

use nix_pixie::metadata::*;
use nix_pixie::state::private_dir;
use nix_pixie_proto::inventory::{Dmi, Inventory, Nic};

const METADATA: &str = r#"{
    "version": 1,
    "machines": {
        "web1": {
            "configuration": "web1",
            "match": { "mac": ["52:54:00:12:01:02"], "dmiSerial": [] },
            "disks": { "file": "machines/web1/disks.json" },
            "hostKey": { "mode": "none", "publicKeyPath": null },
            "hooks": {},
            "facter": { "reportPath": "machines/web1/facter.json" }
        },
        "db1": {
            "configuration": "db",
            "match": { "mac": [], "dmiSerial": ["SN-42"] },
            "disks": { "file": null },
            "hostKey": { "mode": "pull", "publicKeyPath": "machines/db1/host.pub" },
            "secureBoot": { "prepareKeys": "first-boot" },
            "hooks": {
                "rekey": { "command": "agenix-rekey", "args": ["rekey"], "after": ["host-key"], "before": ["build"] }
            },
            "facter": { "reportPath": null }
        }
    }
}"#;

fn inventory(mac: &str, serial: Option<&str>) -> Inventory {
    Inventory {
        nics: vec![Nic {
            name: "eth1".into(),
            mac: mac.into(),
            link_up: true,
            addrs: vec![],
        }],
        dmi: Dmi {
            serial: serial.map(Into::into),
            ..Dmi::default()
        },
        ..Inventory::default()
    }
}

#[test]
fn parses_and_suggests() {
    let metadata = parse(METADATA.as_bytes()).unwrap();
    assert_eq!(metadata.machines["db1"].configuration, "db");
    assert_eq!(
        metadata.machines["web1"].facter.report_path.as_deref(),
        Some("machines/web1/facter.json")
    );
    let db1 = &metadata.machines["db1"];
    assert_eq!(db1.host_key.mode, HostKeyMode::Pull);
    assert_eq!(
        db1.host_key.public_key_path.as_deref(),
        Some("machines/db1/host.pub")
    );
    assert_eq!(metadata.machines["web1"].host_key.mode, HostKeyMode::None);
    // Flakes from before the option: staged during the install.
    assert_eq!(
        metadata.machines["web1"].secure_boot.prepare_keys,
        PrepareKeys::Install
    );
    assert_eq!(db1.secure_boot.prepare_keys, PrepareKeys::FirstBoot);

    let by_mac = metadata.suggest(&inventory("52:54:00:12:01:02", None));
    assert_eq!(
        by_mac,
        [Suggestion {
            machine: "web1".into(),
            reasons: vec!["MAC 52:54:00:12:01:02 (eth1)".into()]
        }]
    );
    let by_serial = metadata.suggest(&inventory("aa:aa:aa:aa:aa:aa", Some("SN-42")));
    assert_eq!(
        by_serial
            .iter()
            .map(|s| s.machine.as_str())
            .collect::<Vec<_>>(),
        ["db1"]
    );
    assert_eq!(
        metadata.suggest(&inventory("aa:aa:aa:aa:aa:aa", None)),
        Vec::new()
    );
}

#[test]
fn rejects_other_versions() {
    let other = METADATA.replace("\"version\": 1", "\"version\": 2");
    let err = parse(other.as_bytes()).unwrap_err().to_string();
    assert!(err.contains("version 2"), "{err}");
}

#[test]
fn repo_paths_stay_inside() {
    let checkout = private_dir().unwrap();
    let root = checkout.path();
    assert_eq!(
        repo_path(root, "machines/a/facter.json").unwrap(),
        root.join("machines/a/facter.json")
    );
    for bad in [
        "",
        "/etc/passwd",
        "../x",
        "a/../../x",
        "./a",
        "a/.",
        "a/",
        "a/.git/config",
        "a\0b",
    ] {
        assert!(repo_path(root, bad).is_err(), "{bad}");
    }
}

async fn refused(root: &Path, path: &Path) {
    assert!(
        write_into_repo(root, path, b"new").await.is_err(),
        "{}",
        path.display()
    );
    assert!(
        create_in_repo(root, path, b"new").await.is_err(),
        "{}",
        path.display()
    );
}

#[tokio::test]
async fn publication_does_not_trust_a_previously_checked_path() {
    let sandbox = private_dir().unwrap();
    let root = &sandbox.path().join("repo");
    fs::create_dir(root).unwrap();
    let key = sandbox.path().join("host.pub");
    fs::write(&key, b"old").unwrap();
    let host = repo_path(root, "machines/web/host.pub").unwrap();
    let secret = repo_path(root, "machines/web/new/key.age").unwrap();
    let parent = root.join("machines/web");
    fs::create_dir(root.join("machines")).unwrap();
    symlink(sandbox.path(), &parent).unwrap();
    assert!(repo_path(root, "machines/web/host.pub").is_err());
    refused(root, &host).await;
    refused(root, &secret).await;
    refused(root, &key).await;
    refused(root, &root.join("../host.pub")).await;
    assert_eq!(fs::read(&key).unwrap(), b"old");
    assert_eq!(fs::read_dir(sandbox.path()).unwrap().count(), 2);
    assert!(parent.is_symlink());
}

#[tokio::test]
async fn publication_rejects_live_and_dangling_links_and_non_files() {
    let checkout = private_dir().unwrap();
    let root = checkout.path();
    fs::write(root.join("real"), b"old").unwrap();
    for target in ["real", "missing"] {
        let link = root.join("link");
        symlink(target, &link).unwrap();
        refused(root, &link).await;
        assert_eq!(fs::read_link(&link).unwrap(), Path::new(target));
        fs::remove_file(link).unwrap();
    }
    let directory = root.join("directory");
    fs::create_dir(&directory).unwrap();
    refused(root, &directory).await;
    assert_eq!(fs::read(root.join("real")).unwrap(), b"old");
    // No dangling target or leftover temporary files.
    assert_eq!(fs::read_dir(root).unwrap().count(), 2);
}

#[tokio::test]
async fn replacing_a_file_does_not_modify_its_other_links() {
    let sandbox = private_dir().unwrap();
    let root = sandbox.path().join("checkout");
    fs::create_dir(&root).unwrap();
    let original = sandbox.path().join("original");
    let path = root.join("host.pub");
    fs::write(&original, b"old").unwrap();
    fs::hard_link(&original, &path).unwrap();
    write_into_repo(&root, &path, b"new").await.unwrap();
    assert_eq!(fs::read(path).unwrap(), b"new");
    assert_eq!(fs::read(original).unwrap(), b"old");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn concurrent_publishers_stage_only_their_literal_paths() {
    use std::process::Command;
    use std::sync::Arc;
    use tokio::sync::Barrier;

    let checkout = private_dir().unwrap();
    let git = |args: &[&str]| {
        Command::new("git")
            .current_dir(checkout.path())
            .args(args)
            .output()
    };
    match git(&["init", "-q"]) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            eprintln!("skipping Git staging test: git not installed");
            return;
        }
        result => assert!(result.unwrap().status.success()),
    }
    let root = checkout.path().join("flake");
    fs::create_dir(&root).unwrap();
    fs::write(root.join("unrelated.pub"), b"not for the index").unwrap();
    let names = ["*.pub", "-host.pub", ":(glob)*.pub", "host[12].pub"];
    let ready = Arc::new(Barrier::new(names.len()));
    let mut tasks = tokio::task::JoinSet::new();
    for name in names {
        let root = root.clone();
        let ready = ready.clone();
        tasks.spawn(async move {
            ready.wait().await;
            let shared = root.join("new/machines/shared");
            let won = create_in_repo(&root, &shared, name.as_bytes())
                .await
                .unwrap();
            write_into_repo(&root, &root.join(name), name.as_bytes())
                .await
                .unwrap();
            won.then_some(name)
        });
    }
    let mut winners = Vec::new();
    while let Some(task) = tasks.join_next().await {
        winners.extend(task.unwrap());
    }
    assert_eq!(winners.len(), 1);
    let winner = winners[0].as_bytes();
    assert_eq!(fs::read(root.join("new/machines/shared")).unwrap(), winner);
    let index = git(&["ls-files", "-z"]).unwrap();
    assert!(index.status.success());
    assert_eq!(index.stdout, b"flake/*.pub\0flake/-host.pub\0flake/:(glob)*.pub\0flake/host[12].pub\0flake/new/machines/shared\0");
    let staged = git(&["show", ":flake/new/machines/shared"]).unwrap();
    assert!(staged.status.success());
    assert_eq!(staged.stdout, winner);
}

#[test]
fn recognises_local_flakes() {
    let checkout = private_dir().unwrap();
    let dir = checkout.path();
    fs::write(dir.join("flake.nix"), "{}").unwrap();
    let canonical = fs::canonicalize(dir).unwrap();
    let path = dir.to_str().unwrap();
    assert_eq!(local_flake_dir(path), Some(canonical.clone()));
    assert_eq!(
        local_flake_dir(&format!("path:{path}")),
        Some(canonical.clone())
    );
    assert_eq!(
        local_flake_dir(&format!("git+file://{path}?ref=main")),
        Some(canonical)
    );
    assert_eq!(local_flake_dir("github:oddlama/infra"), None);
    assert_eq!(local_flake_dir("/nonexistent/flake"), None);
    fs::rename(dir.join("flake.nix"), dir.join("real.nix")).unwrap();
    symlink("real.nix", dir.join("flake.nix")).unwrap();
    assert_eq!(local_flake_dir(path), None);
}
