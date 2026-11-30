//! Tests for `nix_pixie::persist`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use nix_pixie::persist::{Placement, check_files, check_host_key, placement};
use nix_pixie::system::Mount;

fn mount(point: &str, source: Option<&str>, fs_type: &str, options: &[&str]) -> Mount {
    Mount {
        mount_point: point.into(),
        source: source.map(Into::into),
        fs_type: fs_type.into(),
        options: options.iter().map(|o| (*o).to_string()).collect(),
    }
}

/// An ext4 root and ESP, as disko makes them, and NixOS's own mounts.
fn plain() -> Vec<Mount> {
    vec![
        mount(
            "/",
            Some("/dev/disk/by-partlabel/disk-main-root"),
            "ext4",
            &["defaults"],
        ),
        mount(
            "/boot",
            Some("/dev/disk/by-partlabel/disk-main-ESP"),
            "vfat",
            &["umask=0077"],
        ),
        mount(
            "/run",
            Some("tmpfs"),
            "tmpfs",
            &["nosuid", "nodev", "strictatime", "mode=755"],
        ),
        mount(
            "/proc",
            Some("proc"),
            "proc",
            &["nosuid", "noexec", "nodev"],
        ),
    ]
}

/// A tmpfs root with `/persist` on disk, and impermanence's bind mount for
/// `/var/lib/sbctl` (`systemd.mounts`, as its current version declares
/// them).
fn impermanent() -> Vec<Mount> {
    vec![
        mount(
            "/",
            Some("none"),
            "tmpfs",
            &["defaults", "size=2G", "mode=755"],
        ),
        mount(
            "/nix",
            Some("/dev/disk/by-partlabel/disk-main-nix"),
            "ext4",
            &["defaults"],
        ),
        mount(
            "/persist",
            Some("/dev/disk/by-partlabel/disk-main-persist"),
            "ext4",
            &["defaults"],
        ),
        mount(
            "/boot",
            Some("/dev/disk/by-partlabel/disk-main-ESP"),
            "vfat",
            &["umask=0077"],
        ),
        mount(
            "/var/lib/sbctl",
            Some("/persist/var/lib/sbctl"),
            "none",
            &["bind", "x-gvfs-hide"],
        ),
    ]
}

#[test]
fn paths_on_the_disks_are_kept() {
    for path in [
        "/var/lib/sbctl",
        "/etc/ssh/ssh_host_ed25519_key",
        "/boot/loader/keys",
    ] {
        assert_eq!(placement(&plain(), path), Placement::Kept, "{path}");
    }
    for path in [
        "/nix/persist/ssh_host_ed25519_key",
        "/persist/var/lib/sbctl/keys",
    ] {
        assert_eq!(placement(&impermanent(), path), Placement::Kept, "{path}");
    }
    assert_eq!(placement(&[], "/etc/motd"), Placement::Kept);
}

#[test]
fn bind_mounts_hide_what_is_below_them() {
    let mounts = impermanent();
    let at = placement(&mounts, "/var/lib/sbctl");
    assert!(matches!(at, Placement::Hidden { .. }), "{at:?}");
    assert_eq!(at.instead(), Some("/persist/var/lib/sbctl"));
    let below = placement(&mounts, "/var/lib/sbctl/keys/db/db.key");
    assert_eq!(
        below.instead(),
        Some("/persist/var/lib/sbctl/keys/db/db.key")
    );
    // Mount points compare by components, not by characters.
    assert!(matches!(
        placement(&mounts, "/var/lib/sbctlx/file"),
        Placement::Lost(_)
    ));
}

#[test]
fn bind_mounts_from_file_systems_count_too() {
    let mut mounts = plain();
    mounts.push(mount(
        "/etc/ssh",
        Some("/persist/etc/ssh"),
        "none",
        &["rbind"],
    ));
    let at = placement(&mounts, "/etc/ssh/ssh_host_ed25519_key");
    assert_eq!(at.instead(), Some("/persist/etc/ssh/ssh_host_ed25519_key"));
}

#[test]
fn memory_loses_what_is_written_to_it() {
    assert!(matches!(
        placement(&impermanent(), "/etc/ssh/ssh_host_ed25519_key"),
        Placement::Lost(m) if m.mount_point == "/"
    ));
    assert!(matches!(
        placement(&plain(), "/run/keys/secret"),
        Placement::Lost(m) if m.mount_point == "/run"
    ));
    assert!(matches!(placement(&plain(), "/proc/x"), Placement::Lost(_)));
}

#[test]
fn of_several_mounts_at_one_point_the_one_that_hides_wins() {
    let mut mounts = plain();
    mounts.push(mount("/srv", Some("/dev/vdb1"), "ext4", &[]));
    mounts.push(mount("/srv", Some("/data/srv"), "none", &["bind"]));
    assert!(matches!(
        placement(&mounts, "/srv/www"),
        Placement::Hidden { .. }
    ));
}

#[test]
fn a_bind_mount_without_a_source_hides_all_the_same() {
    let mut mounts = plain();
    mounts.push(mount("/srv", None, "none", &["bind"]));
    let at = placement(&mounts, "/srv/www");
    assert!(matches!(at, Placement::Hidden { .. }), "{at:?}");
    assert_eq!(at.instead(), None);
    let err = check_files(&mounts, ["/srv/www"], "web1").unwrap_err();
    assert!(
        format!("{err}").contains("a filesystem that is kept across boots"),
        "{err}"
    );
}

#[test]
fn host_keys_are_refused_where_the_system_wouldnt_find_them() {
    let mut mounts = impermanent();
    mounts.push(mount(
        "/etc/ssh",
        Some("/persist/etc/ssh"),
        "none",
        &["bind"],
    ));
    let err = format!(
        "{:#}",
        check_host_key(&mounts, "/etc/ssh/ssh_host_ed25519_key", "web1").unwrap_err()
    );
    assert!(
        err.contains("bind-mounts /persist/etc/ssh over /etc/ssh")
            && err.contains("at /persist/etc/ssh/ssh_host_ed25519_key instead"),
        "{err}"
    );
    let lost = format!(
        "{:#}",
        check_host_key(&impermanent(), "/etc/ssh/ssh_host_ed25519_key", "web1").unwrap_err()
    );
    assert!(
        lost.contains("mounts a tmpfs at /") && lost.contains("nothing written there is kept"),
        "{lost}"
    );
    check_host_key(
        &impermanent(),
        "/persist/etc/ssh/ssh_host_ed25519_key",
        "web1",
    )
    .unwrap();
}

#[test]
fn hooks_files_are_refused_with_where_they_belong() {
    let err = format!(
        "{:#}",
        check_files(
            &impermanent(),
            ["/persist/ok", "/var/lib/sbctl/keys/db/db.key"],
            "web1"
        )
        .unwrap_err()
    );
    assert!(
        err.contains("a hook's file would go to /var/lib/sbctl/keys/db/db.key")
            && err.contains("$PIXIE_OUT/files/persist/var/lib/sbctl/keys/db/db.key instead"),
        "{err}"
    );
    check_files(
        &plain(),
        ["/var/lib/sbctl/keys/db/db.key", "/etc/motd"],
        "web1",
    )
    .unwrap();
}
