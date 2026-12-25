//! Tests for `nix_pixie_proto`.
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing,
    reason = "tests fail by panicking"
)]

use nix_pixie_proto::ctrl::{ControllerMsg, DiskAssignment, ExecBytes, StreamRequest, TargetMsg};
use nix_pixie_proto::inventory::{Content, Disk, Inventory, Nic};
use nix_pixie_proto::*;

#[test]
fn alpns_carry_the_protocol_version() {
    let suffix = format!("/{PROTOCOL_VERSION}");
    for alpn in [ALPN_CTRL, ALPN_RESUME, ALPN_STORE, ALPN_LOG] {
        let alpn = std::str::from_utf8(alpn).unwrap();
        assert!(alpn.starts_with("nix-pixie/"), "{alpn}");
        assert!(alpn.ends_with(&suffix), "{alpn}");
    }
}

/// The version the current shape of each message came with. Keep the
/// matches exhaustive for additions, and the fixtures below for field and
/// discriminant changes that compile even without a version bump.
fn controller_msg_since(message: &ControllerMsg) -> u32 {
    match message {
        ControllerMsg::Approve { .. }
        | ControllerMsg::Reject { .. }
        | ControllerMsg::RequestFacterReport
        | ControllerMsg::PrepareStore { .. }
        | ControllerMsg::PrepareDisks { .. }
        | ControllerMsg::RunDisko { .. }
        | ControllerMsg::GenerateHostKey
        | ControllerMsg::Install { .. }
        | ControllerMsg::Finish { .. }
        | ControllerMsg::PlaceFiles { .. }
        | ControllerMsg::ProvideHostKey { .. }
        | ControllerMsg::RequestAddresses
        | ControllerMsg::Exec { .. }
        | ControllerMsg::Resume { .. } => 1,
        ControllerMsg::AddBootEntry { .. }
        | ControllerMsg::SetClock { .. }
        | ControllerMsg::OpenBulk { .. } => 2,
    }
}

/// As [`controller_msg_since`], for the target's.
fn target_msg_since(message: &TargetMsg) -> u32 {
    match message {
        TargetMsg::Hello { .. }
        | TargetMsg::FacterReport { .. }
        | TargetMsg::FacterFailed { .. }
        | TargetMsg::StoreReady { .. }
        | TargetMsg::StoreRefused { .. }
        | TargetMsg::DisksReady
        | TargetMsg::DisksRefused { .. }
        | TargetMsg::Output { .. }
        | TargetMsg::DiskoDone
        | TargetMsg::DiskoFailed { .. }
        | TargetMsg::HostKey { .. }
        | TargetMsg::HostKeyFailed { .. }
        | TargetMsg::InstallDone
        | TargetMsg::InstallFailed { .. }
        | TargetMsg::Finished { .. }
        | TargetMsg::FinishFailed { .. }
        | TargetMsg::FilesPlaced
        | TargetMsg::FilesRefused { .. }
        | TargetMsg::ExecOutput { .. }
        | TargetMsg::ExecFailed { .. }
        | TargetMsg::Resumed { .. } => 1,
        TargetMsg::Addresses { .. }
        | TargetMsg::Clock { .. }
        | TargetMsg::ClockFailed { .. }
        | TargetMsg::BootEntry { .. }
        | TargetMsg::BootEntryFailed { .. }
        | TargetMsg::Bulk { .. }
        | TargetMsg::BulkFailed { .. } => 2,
        TargetMsg::Inventory(_) | TargetMsg::ExecExited { .. } => 3,
    }
}

fn wire<T>(message: T, bytes: &str)
where
    T: serde::Serialize + serde::de::DeserializeOwned + std::fmt::Debug + Eq,
{
    assert_eq!(
        hex::encode(&postcard::to_allocvec(&message).unwrap()),
        bytes
    );
    assert_eq!(
        postcard::from_bytes::<T>(&hex::decode(bytes).unwrap()).unwrap(),
        message
    );
}

#[test]
fn version_three_control_frames() {
    assert_eq!(PROTOCOL_VERSION, 3);
    let clock = ControllerMsg::SetClock { unix_ms: 300 };
    assert_eq!(controller_msg_since(&clock), 2);
    wire(clock, "10ac02");
    wire(
        ControllerMsg::PrepareDisks {
            disks: vec![DiskAssignment {
                role: "r".into(),
                device: "sda".into(),
                link: true,
            }],
            labels: vec!["p".into()],
        },
        "040101720373646101010170",
    );
    wire(ControllerMsg::Resume { answered: 19 }, "0d13");
    wire(TargetMsg::Resumed { answered: 20 }, "1714");
    let exit = TargetMsg::ExecExited {
        code: Some(1),
        bytes: ExecBytes {
            stdout: 300,
            stderr: 7,
        },
    };
    assert_eq!(target_msg_since(&exit), PROTOCOL_VERSION);
    wire(exit, "150102ac0207");
    wire(
        StreamRequest::Zstd(Box::new(StreamRequest::LiveStore)),
        "0201",
    );
}

#[test]
fn version_three_inventory_includes_nics_and_disk_identity() {
    let inventory = Inventory {
        nics: vec![Nic {
            name: "n".into(),
            mac: "m".into(),
            link_up: true,
            addrs: vec!["192.0.2.1".parse().unwrap()],
        }],
        disks: vec![Disk {
            name: "vda".into(),
            diskseq: 42,
            by_id: vec!["id".into()],
            size_bytes: 4096,
            partition_table: Some("gpt".into()),
            partition_table_uuid: Some("t".into()),
            contents: vec![Content {
                device: "p".into(),
                uuid: Some("u".into()),
                partuuid: Some("a".into()),
                parttype: Some("b".into()),
                start_sector: Some(2048),
                ..Content::default()
            }],
            ..Disk::default()
        }],
        ..Inventory::default()
    };
    let message = TargetMsg::Inventory(Box::new(inventory));
    assert_eq!(target_msg_since(&message), PROTOCOL_VERSION);
    wire(
        message,
        concat!(
            "0100000000000000000000000000000001016e016d010100c0000201",
            "01037664612a0102696480200000000000000103677074010174",
            "010170000001017500000101610101620180100000"
        ),
    );
}
