//! Tests for `nix_pixie::hostkey`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use nix_pixie::hostkey::*;

const A: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJm8/tSnY/QFVJt1/GwZ/gYCu33MyS0qLVSO3OiU+MZo";
const B: &str = "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIBe4xglErMJq4pkR96Qbf1v0cUObzexN8WjG1QvJzoJH";
const ECDSA: &str = "ecdsa-sha2-nistp256 AAAAE2VjZHNhLXNoYTItbmlzdHAyNTYAAAAIbmlzdHAyNTYAAABBBLcf7d7IxN39ypJEOirTD2qcURSlMw2mvCU96TaWDAr1ubFljDm4Sdy12gNLs/jYvCYKx5u7Kj+Tr2Kp+OimLEw=";

#[test]
fn parses_ed25519_keys_strictly() {
    let key = PublicKey::parse(&format!("{A} root@web1\n")).unwrap();
    assert_eq!(key.to_string(), A);
    assert_eq!(PublicKey::parse(A).unwrap(), key);
    assert_ne!(PublicKey::parse(B).unwrap(), key);
    for bad in [
        "",
        "ssh-ed25519",
        ECDSA,
        // Truncated, and the right length but not an ed25519 blob.
        A.strip_suffix('o').unwrap(),
        "ssh-ed25519 AAAAB3NzaC1yc2EAAAADAQABAAABAQC1234567890abcdefghijklmnopqrstuvwxyzABCDEF",
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIJm8/tSnY/QFVJt1/GwZ/gYCu33MyS0qLVSO3OiU+MZ$",
    ] {
        assert!(PublicKey::parse(bad).is_err(), "{bad:?}");
    }
}

#[test]
fn pub_file_lines_keep_only_plain_comments() {
    let key = PublicKey::parse(A).unwrap();
    assert_eq!(key.to_line(Some("root@web1")), format!("{A} root@web1\n"));
    assert_eq!(key.to_line(None), format!("{A}\n"));
    assert_eq!(key.to_line(Some("evil\ncomment")), format!("{A}\n"));
}

#[test]
fn reads_keyscan_output() {
    let output = format!(
        "# 192.168.1.3:22 SSH-2.0-OpenSSH_10.0\n192.168.1.3 {A}\n192.168.1.3 {ECDSA}\n\
         [192.168.1.3]:2222 {B}\ngarbage\n"
    );
    let keys: Vec<String> = parse_keyscan(&output)
        .into_iter()
        .map(|k| k.to_string())
        .collect();
    let mut expected = vec![A.to_string(), B.to_string()];
    expected.sort();
    assert_eq!(keys, expected);
}

#[test]
fn judges_answers_while_the_target_reboots() {
    let new_key = PublicKey::parse(A).unwrap();
    let live_key = PublicKey::parse(B).unwrap();
    let keys = |list: &[&PublicKey]| list.iter().map(|k| (*k).clone()).collect();

    // Pull mode: the installer still answering means waiting, not a mismatch.
    assert_eq!(
        judge(&keys(&[&live_key]), Some(&new_key), Some(&live_key)),
        Verdict::Wait
    );
    assert_eq!(
        judge(&keys(&[]), Some(&new_key), Some(&live_key)),
        Verdict::Wait
    );
    assert_eq!(
        judge(&keys(&[&new_key]), Some(&new_key), Some(&live_key)),
        Verdict::Seen(new_key.clone())
    );
    // Without knowing the installer's key, any other key is a mismatch.
    assert_eq!(
        judge(&keys(&[&live_key]), Some(&new_key), None),
        Verdict::Mismatch(live_key.clone())
    );

    // Mode "none": the first key that isn't the installer's.
    assert_eq!(
        judge(&keys(&[&live_key]), None, Some(&live_key)),
        Verdict::Wait
    );
    assert_eq!(
        judge(&keys(&[&new_key]), None, Some(&live_key)),
        Verdict::Seen(new_key)
    );
}

#[test]
fn short_keys_keep_their_end() {
    let key = PublicKey::parse(A).unwrap();
    assert_eq!(key.short(), "ssh-ed25519 …LVSO3OiU+MZo");
}

#[test]
fn checks_at_a_steady_pace_and_once_more_at_the_deadline() {
    let start = std::time::Instant::now();
    let secs = std::time::Duration::from_secs;
    let mut cadence = Cadence::new(start, secs(30), secs(70));
    assert_eq!(cadence.next(), Some(start + secs(30)));
    cadence.checked(start + secs(30));
    assert_eq!(cadence.next(), Some(start + secs(60)));
    // Enter: right away, and the pace counts from there.
    cadence.checked(start + secs(45));
    assert_eq!(cadence.next(), Some(start + secs(70)));
    cadence.checked(start + secs(70));
    assert_eq!(cadence.next(), None);
}

#[test]
fn a_cadence_has_a_pace() {
    let start = std::time::Instant::now();
    let cadence = Cadence::new(
        start,
        std::time::Duration::ZERO,
        std::time::Duration::from_secs(5),
    );
    assert_eq!(
        cadence.next(),
        Some(start + std::time::Duration::from_secs(1))
    );
    let never = Cadence::new(
        start,
        std::time::Duration::from_secs(1),
        std::time::Duration::ZERO,
    );
    assert_eq!(never.next(), None);
}

#[test]
fn asks_each_address_once() {
    let hosts = hosts(&[
        "192.168.1.3:47011".parse().unwrap(),
        "192.168.1.3:47012".parse().unwrap(),
        "[fe80::1%2]:47011".parse().unwrap(),
    ]);
    assert_eq!(hosts.len(), 2);
    assert_eq!(describe_hosts(&hosts), "192.168.1.3, fe80::1%2");
}

#[test]
fn macs_make_eui64_link_local_addresses() {
    use nix_pixie::hostkey::eui64_link_local;
    // As the kernel made them, in the VM tests and on a laptop's USB NIC.
    assert_eq!(
        eui64_link_local("52:54:00:12:01:02"),
        Some("fe80::5054:ff:fe12:102".parse().unwrap())
    );
    assert_eq!(
        eui64_link_local("c0:ea:c3:69:08:3d"),
        Some("fe80::c2ea:c3ff:fe69:83d".parse().unwrap())
    );
    assert_eq!(eui64_link_local("not a mac"), None);
    assert_eq!(eui64_link_local("52:54:00:12:01"), None);
}

#[test]
fn new_leases_only_count_on_a_link_already_shared_with_the_installer() {
    let own = [
        (
            2,
            "192.168.4.10".parse().unwrap(),
            "255.255.255.0".parse().unwrap(),
        ),
        (
            3,
            "10.0.2.15".parse().unwrap(),
            "255.255.255.0".parse().unwrap(),
        ),
    ];
    let fresh = [
        "192.168.4.11",
        "192.168.4.10",
        "10.0.2.16",
        "203.0.113.1",
        "fe80::2",
    ]
    .map(|s| s.parse().unwrap());
    assert_eq!(
        local_leases(&fresh, &[2].into(), &own),
        ["192.168.4.11:0".parse().unwrap()]
    );
    assert_eq!(
        local_leases(&fresh, &[].into(), &own),
        Vec::<std::net::SocketAddr>::new()
    );
}

#[test]
fn derived_addresses_are_only_on_links_shared_with_the_target() {
    use std::collections::BTreeSet;
    use std::net::SocketAddr;

    use nix_pixie::hostkey::{from_macs, shared_links};
    let found: Vec<SocketAddr> = [
        "[fe80::2%5]:22",
        "192.168.1.2:22",
        "[2001:db8::1]:22",
        "203.0.113.9:22",
    ]
    .map(|a| a.parse().unwrap())
    .to_vec();
    let own = [
        (
            3,
            "192.168.1.1".parse().unwrap(),
            "255.255.255.0".parse().unwrap(),
        ),
        (4, "10.0.0.1".parse().unwrap(), "255.0.0.0".parse().unwrap()),
    ];
    let links = shared_links(&found, &own);
    assert_eq!(links, BTreeSet::from([3, 5]));
    let derived = from_macs(&["52:54:00:12:01:02".into(), "bad".into()], &links);
    let expected: Vec<SocketAddr> = [
        "[fe80::5054:ff:fe12:102%3]:0",
        "[fe80::5054:ff:fe12:102%5]:0",
    ]
    .map(|a| a.parse().unwrap())
    .to_vec();
    assert_eq!(derived, expected);
}
