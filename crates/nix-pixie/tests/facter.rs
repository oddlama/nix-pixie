//! The controller's report policy, without a target or a running Nix daemon.
#![allow(clippy::unwrap_used, clippy::panic, reason = "tests fail by panicking")]

use std::fs;
use std::path::PathBuf;

use nix_pixie::facter::{Mode, Outcome, fetch_with};
use serde_json::{Value, json};

fn checkout() -> PathBuf {
    let root = std::env::temp_dir().join(format!("pixie-facter-{}", rand::random::<u64>()));
    fs::create_dir(&root).unwrap();
    fs::write(root.join("flake.nix"), "{}").unwrap();
    root
}

fn report(value: &Value) -> impl Future<Output = anyhow::Result<(Vec<u8>, Value)>> {
    std::future::ready(Ok((value.to_string().into_bytes(), value.clone())))
}

#[tokio::test]
async fn shared_reports_are_written_once_and_compared_with_the_configured_exclusions() {
    let root = checkout();
    let flake = root.to_str().unwrap();
    let path = "machines/facter.json";
    let contents = || fs::read_to_string(root.join(path)).unwrap();
    let first = json!({"disk": {"serial": "A", "revision": 1, "size": 10}});
    let second = json!({"disk": {"serial": "B", "revision": 2, "size": 20}});
    let ignore = ["revision".to_string()];
    let outcome = fetch_with(flake, path, Mode::Compare, &ignore, report(&first))
        .await
        .unwrap();
    assert_eq!(outcome, Outcome::Written);
    let kept = fetch_with(flake, path, Mode::Missing, &[], async {
        panic!("a present report must not be requested again")
    })
    .await
    .unwrap();
    assert_eq!(kept, Outcome::Kept);
    let compared = fetch_with(flake, path, Mode::Compare, &ignore, report(&second))
        .await
        .unwrap();
    assert_eq!(compared, Outcome::Compared(vec!["/disk/size".into()]));
    assert_eq!(contents(), first.to_string());

    fetch_with(flake, path, Mode::Write, &[], report(&second))
        .await
        .unwrap();
    assert_eq!(contents(), second.to_string());
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn only_one_concurrent_install_can_publish_a_shared_baseline() {
    use nix_pixie::metadata::create_in_repo;
    let root = checkout();
    let path = root.join("facter.json");
    let (a, b) = tokio::join!(
        create_in_repo(&root, &path, b"first"),
        create_in_repo(&root, &path, b"other"),
    );
    let first = a.unwrap();
    assert_ne!(first, b.unwrap());
    assert_eq!(
        fs::read(path).unwrap(),
        if first { b"first" } else { b"other" }
    );
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn missing_rechecks_after_the_target_replies() {
    let root = checkout();
    let path = "facter.json";
    let outcome = fetch_with(root.to_str().unwrap(), path, Mode::Missing, &[], async {
        fs::write(root.join(path), "{}")?;
        report(&json!({"other": true})).await
    })
    .await
    .unwrap();
    assert_eq!(outcome, Outcome::Kept);
    assert_eq!(fs::read(root.join(path)).unwrap(), b"{}");
    fs::remove_dir_all(root).unwrap();
}

#[tokio::test]
async fn unresolved_ids_and_read_errors_never_turn_into_writes() {
    let root = checkout();
    let flake = root.to_str().unwrap();
    fs::create_dir(root.join("directory")).unwrap();
    std::os::unix::fs::symlink("missing", root.join("dangling")).unwrap();
    for mode in [Mode::Write, Mode::Compare, Mode::Missing] {
        for path in ["directory", "dangling", "devices/{id}/facter.json"] {
            let error = fetch_with(flake, path, mode, &[], async {
                panic!("bad paths must fail before asking the target")
            })
            .await
            .unwrap_err()
            .to_string();
            assert!(error.contains(path), "{error}");
            if path.contains("{id}") {
                assert!(error.contains("controller install --id"), "{error}");
            } else {
                assert!(error.contains("reading"), "{error}");
            }
        }
    }
    assert!(!root.join("devices").exists());
    assert!(root.join("dangling").is_symlink());
    fs::remove_dir_all(root).unwrap();
}
