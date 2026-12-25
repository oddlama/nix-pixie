//! Tests for `nix_pixie::hooks`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use std::collections::BTreeMap;
use std::path::Path;

use nix_pixie::hooks::{Context, Runner, Step, schedule};
use nix_pixie::metadata::Hook;
use nix_pixie::state::private_ram_dir;

fn hook(after: &[&str], before: &[&str]) -> Hook {
    Hook {
        command: "x".into(),
        args: Vec::new(),
        after: after.iter().map(|s| (*s).to_string()).collect(),
        before: before.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn hooks(list: &[(&str, Hook)]) -> BTreeMap<String, Hook> {
    list.iter()
        .map(|(n, h)| ((*n).to_string(), h.clone()))
        .collect()
}

fn order(list: &[(&str, Hook)]) -> Vec<(Step, String)> {
    schedule(&hooks(list))
        .unwrap()
        .all()
        .map(|(step, hook)| (step, hook.to_string()))
        .collect()
}

fn refusal(list: &[(&str, Hook)]) -> String {
    format!("{:#}", schedule(&hooks(list)).unwrap_err())
}

#[test]
fn hooks_run_right_after_their_last_dependency() {
    assert_eq!(order(&[]), []);
    assert_eq!(
        order(&[
            ("rekey", hook(&["host-key"], &["build"])),
            ("notify", hook(&["boot"], &[])),
            ("early", hook(&[], &["build"])),
        ]),
        [
            (Step::Approve, "early".to_string()),
            (Step::HostKey, "rekey".to_string()),
            (Step::Boot, "notify".to_string()),
        ]
    );
}

#[test]
fn hooks_can_bring_the_secure_boot_keys_or_use_them_once_staged() {
    assert_eq!(
        order(&[
            ("enroll-tpm", hook(&["secure-boot"], &[])),
            ("own-keys", hook(&["install"], &["secure-boot"])),
        ]),
        [
            (Step::Install, "own-keys".to_string()),
            (Step::SecureBoot, "enroll-tpm".to_string()),
        ]
    );
}

#[test]
fn hooks_can_order_each_other() {
    // `b` must wait for `a`, `c` must come before `a`: c, a, b. Same names
    // and constraints, alphabetical among the free.
    assert_eq!(
        order(&[
            ("a", hook(&["disks"], &["build"])),
            ("b", hook(&["a"], &[])),
            ("c", hook(&[], &["a"])),
        ]),
        [
            (Step::Approve, "c".to_string()),
            (Step::Disks, "a".to_string()),
            (Step::Disks, "b".to_string()),
        ]
    );
    let schedule = schedule(&hooks(&[
        ("z", hook(&["copy"], &[])),
        ("y", hook(&["copy"], &[])),
    ]))
    .unwrap();
    assert_eq!(schedule.after(Step::Copy), ["y", "z"]);
    assert_eq!(schedule.after(Step::Build), [] as [String; 0]);
}

#[test]
fn refuses_cycles_and_unknown_names() {
    let cycle = refusal(&[("a", hook(&["b"], &[])), ("b", hook(&["a"], &[]))]);
    assert!(
        cycle.contains("cycle") && cycle.contains("hook a"),
        "{cycle}"
    );
    // Through the steps: after the build, but before the disks are chosen.
    let backwards = refusal(&[("late", hook(&["build"], &["disks"]))]);
    assert!(backwards.contains("cycle"), "{backwards}");

    let unknown = refusal(&[("a", hook(&["biuld"], &[]))]);
    assert!(
        unknown.contains("`biuld`") && unknown.contains("host-key"),
        "{unknown}"
    );
    let clash = refusal(&[("build", hook(&[], &[]))]);
    assert!(clash.contains("named like a step"), "{clash}");
    let too_early = refusal(&[("a", hook(&[], &["approve"]))]);
    assert!(too_early.contains("before `approve`"), "{too_early}");
}

#[test]
fn commands_are_flake_outputs_unless_they_name_a_flake() {
    use nix_pixie::hooks::installable;
    assert_eq!(installable("/repo", "rekey"), "/repo#rekey");
    assert_eq!(installable("/repo", "hooks.notify"), "/repo#hooks.notify");
    assert_eq!(
        installable("/repo", "github:owner/repo#app"),
        "github:owner/repo#app"
    );
}

#[test]
fn shared_installables_are_evaluated_once_without_parsing_attribute_paths() {
    use nix_pixie::hooks::by_installable;

    let mut again = hook(&["copy"], &[]);
    again.command = "/repo#x".into();
    again.args.push("--again".into());
    let mut other = hook(&[], &[]);
    other.command = r#"github:owner/repo#hooks."a.b""#.into();
    let hooks = hooks(&[("a", hook(&[], &[])), ("b", again), ("c", other)]);
    let groups = by_installable("/repo", &hooks);
    assert_eq!(groups.len(), 2);
    assert_eq!(groups["/repo#x"], ["a", "b"]);
    assert_eq!(groups[r#"github:owner/repo#hooks."a.b""#], ["c"]);
}

fn runner(dir: &Path, scripts: &[(&str, Step, &str)]) -> Runner {
    let mut hooks = BTreeMap::new();
    let mut programs = BTreeMap::new();
    for &(name, step, script) in scripts {
        let mut h = hook(&[step.name()], &[]);
        h.args = vec!["-c".into(), script.into()];
        hooks.insert(name.to_string(), h);
        programs.insert(name.to_string(), "sh".into());
    }
    Runner::new(hooks, programs, dir.into(), Context::default()).unwrap()
}

#[tokio::test]
async fn report_stops_at_the_hook_that_ran_but_failed() {
    let dir = private_ram_dir().unwrap();
    let mut runner = runner(
        dir.path(),
        &[
            ("a", Step::Build, "true"),
            ("b", Step::Build, r#"echo key > "$PIXIE_OUT/seen-host-key""#),
            ("c", Step::Build, "true"),
            ("d", Step::Copy, "true"),
        ],
    );
    let error = runner.after(Step::Build, None).await.unwrap_err();
    assert!(error.to_string().contains("hook b wrote seen-host-key"));
    let report = runner.report();
    assert_eq!(report[0]["ran"], true);
    assert_eq!(report[1]["ran"], true);
    assert_eq!(report[2]["ran"], false);
    assert_eq!(report[3]["ran"], false);
}

#[tokio::test]
async fn cancelling_a_running_hook_stops_its_descendants_and_removes_its_private_directory() {
    use rustix::event::{PollFd, PollFlags, poll};
    use rustix::process::{Pid, PidfdFlags, pidfd_open};
    use tokio::time::{Duration, sleep};

    let dir = private_ram_dir().unwrap();
    let mut runner = runner(
        dir.path(),
        &[(
            "wait",
            Step::Approve,
            r#"echo secret > "$PIXIE_OUT/host-key"
               echo $$ > pids
               sh -c 'sleep 10 & echo "$$ $!" >> pids; ln -s "$PIXIE_OUT" out; wait' &
               wait"#,
        )],
    );
    let out = dir.path().join("out");
    let (scratch, processes) = tokio::select! {
        result = runner.after(Step::Approve, None) => panic!("hook exited: {result:?}"),
        () = sleep(Duration::from_secs(5)) => panic!("hook did not start"),
        path = async {
            while !out.join("host-key").exists() {
                sleep(Duration::from_millis(10)).await;
            }
            let processes = std::fs::read_to_string(dir.path().join("pids")).unwrap()
                .split_whitespace()
                .map(|pid| {
                    let pid = Pid::from_raw(pid.parse().unwrap()).unwrap();
                    (pid, pidfd_open(pid, PidfdFlags::empty()).unwrap())
                })
                .collect::<Vec<_>>();
            (std::fs::read_link(&out).unwrap(), processes)
        } => path,
    };
    assert!(!scratch.parent().unwrap().try_exists().unwrap());
    assert_eq!(runner.report()[0]["ran"], true);
    // A pidfd becomes readable on exit, even before an orphan is reaped.
    assert_eq!(processes.len(), 3);
    for (pid, fd) in processes {
        let mut fds = [PollFd::new(&fd, PollFlags::IN)];
        let timeout = Duration::from_secs(1).try_into().unwrap();
        assert_eq!(poll(&mut fds, Some(&timeout)).unwrap(), 1, "{pid} survived");
    }
}

#[tokio::test]
async fn encrypted_outputs_only_go_into_the_local_checkout() {
    use std::fs;
    use std::os::unix::fs::symlink;

    let dir = private_ram_dir().unwrap();
    let root = dir.path().canonicalize().unwrap();
    let mut runner = runner(
        &root,
        &[(
            "recover",
            Step::Build,
            r#"mkdir -p "$PIXIE_OUT/encrypted/keys"
               echo recovery > "$PIXIE_OUT/encrypted/keys/host.age""#,
        )],
    );
    let recipient = age::x25519::Identity::generate().to_public();
    runner.encrypt_to(vec![recipient.to_string()]);
    runner.context.flake = "github:owner/infra".into();
    assert!(runner.after(Step::Build, None).await.is_err());
    let keys = root.join("keys");
    assert!(!keys.exists());

    let outside = private_ram_dir().unwrap();
    fs::write(root.join("flake.nix"), "{}").unwrap();
    runner.context.flake = root.to_str().unwrap().into();
    symlink(outside.path(), &keys).unwrap();
    assert!(runner.after(Step::Build, None).await.is_err());
    assert!(!outside.path().join("host.age").exists());

    fs::remove_file(&keys).unwrap();
    runner.after(Step::Build, None).await.unwrap();
    let encrypted = fs::read(keys.join("host.age")).unwrap();
    assert!(encrypted.starts_with(b"age-encryption.org/v1"));
}

#[tokio::test]
async fn pre_erase_checks_mounts_without_consuming_the_files() {
    use nix_pixie::system::Mount;

    let dir = private_ram_dir().unwrap();
    let mut runner = runner(
        dir.path(),
        &[(
            "seed",
            Step::Build,
            r#"mkdir -p "$PIXIE_OUT/files/var"
               echo data > "$PIXIE_OUT/files/var/seed"
               echo '{"/var/seed":{"user":1000,"group":100}}' > "$PIXIE_OUT/files.json""#,
        )],
    );
    runner.after(Step::Build, None).await.unwrap();
    let mounts = [Mount {
        mount_point: "/var".into(),
        source: None,
        fs_type: "tmpfs".into(),
        options: vec![],
    }];
    let error = runner
        .check_pending(&mounts, "test")
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("/var/seed") && error.contains("nixosConfigurations.test"),
        "{error}"
    );
    runner.check_pending(&[], "test").unwrap();
    assert_eq!(runner.take_files()[0].path, "/var/seed");
    runner.check_pending(&mounts, "test").unwrap();
}

#[tokio::test]
async fn named_owners_must_wait_for_install_even_for_directories() {
    let dir = private_ram_dir().unwrap();
    for kind in ["user", "group"] {
        let manifest = format!(r#"echo '{{"/srv":{{"{kind}":"web"}}}}' > "$PIXIE_OUT/files.json""#);
        let mut early = runner(dir.path(), &[("data", Step::Approve, &manifest)]);
        early.after(Step::Approve, None).await.unwrap();
        let error = early.check_pending(&[], "test").unwrap_err().to_string();
        assert!(
            error.contains(&format!("/srv names {kind}")) && error.contains("after `install`"),
            "{error}"
        );

        let mut late = runner(dir.path(), &[("data", Step::Copy, &manifest)]);
        assert!(late.after(Step::Copy, None).await.is_err());
        let mut installed = runner(dir.path(), &[("data", Step::Install, &manifest)]);
        installed.after(Step::Install, None).await.unwrap();
        assert_eq!(installed.take_files()[0].path, "/srv");
    }
}

#[test]
fn collects_regular_files_with_their_modes() {
    use std::os::unix::fs::PermissionsExt;

    use nix_pixie::hooks::collect_files;

    let dir = std::env::temp_dir().join(format!("nix-pixie-test-hook-out-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    let files = dir.join("files");
    let write = |path: &str, contents: &[u8], mode: u32| {
        let path = files.join(path);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, contents).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(mode)).unwrap();
    };
    assert_eq!(collect_files(&files).unwrap(), []);
    write("etc/hook.conf", b"x", 0o644);
    // Sticky (setuid can't be created in the Nix build sandbox).
    write("var/lib/secrets/key", b"secret", 0o1600);

    let collected = collect_files(&files).unwrap();
    let summary: Vec<(&str, u32, &[u8])> = collected
        .iter()
        .map(|f| (f.path.as_str(), f.mode, f.contents.as_slice()))
        .collect();
    // Special bits are gone already here; the agent drops them as well.
    assert_eq!(
        summary,
        [
            ("/etc/hook.conf", 0o644, &b"x"[..]),
            ("/var/lib/secrets/key", 0o600, &b"secret"[..]),
        ]
    );

    std::os::unix::fs::symlink("/etc/shadow", files.join("etc/link")).unwrap();
    let err = format!("{:#}", collect_files(&files).unwrap_err());
    assert!(err.contains("only regular files"), "{err}");
    std::fs::remove_dir_all(&dir).unwrap();
}

#[test]
fn outputs_are_files_disk_keys_and_a_host_key() {
    use nix_pixie::hooks::collect_outputs;

    let out = std::env::temp_dir().join(format!("nix-pixie-test-outputs-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&out);
    std::fs::create_dir_all(out.join("files/etc")).unwrap();
    std::fs::create_dir_all(out.join("disk-keys/tmp")).unwrap();
    std::fs::write(out.join("files/etc/motd"), b"hi").unwrap();
    std::fs::write(out.join("disk-keys/tmp/secret.key"), b"secretsecret").unwrap();
    std::fs::write(out.join("host-key"), b"PRIVATE").unwrap();

    let outputs = collect_outputs(&out).unwrap();
    assert_eq!(outputs.files.len(), 1);
    assert_eq!(outputs.files[0].path, "/etc/motd");
    let keys: Vec<(&str, &[u8])> = outputs
        .disk_keys
        .iter()
        .map(|(p, k)| (p.as_str(), k.as_slice()))
        .collect();
    assert_eq!(keys, [("/tmp/secret.key", &b"secretsecret"[..])]);
    assert_eq!(
        outputs.host_key.as_deref().map(Vec::as_slice),
        Some(&b"PRIVATE"[..])
    );

    // A typo is an error, not silently ignored.
    std::fs::create_dir(out.join("file")).unwrap();
    let err = format!("{:#}", collect_outputs(&out).unwrap_err());
    assert!(err.contains("file: a hook's outputs are files/,"), "{err}");
    std::fs::remove_dir_all(&out).unwrap();
}
