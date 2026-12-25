//! Control stream exchanges with a loopback target.
#![allow(clippy::unwrap_used, reason = "tests fail by panicking")]

use std::collections::BTreeSet;
use std::net::{Ipv4Addr, SocketAddr};
use std::time::Duration;

use iroh::endpoint::{Connection, VarInt};
use iroh::{Endpoint, EndpointAddr, SecretKey};
use nix_pixie::child;
use nix_pixie::discovery::Peer;
use nix_pixie::link::Link;
use nix_pixie::net::{self, Relays, Stream};
use nix_pixie_proto::ALPN_CTRL;
use nix_pixie_proto::announce::Pairing;
use nix_pixie_proto::ctrl::{ControllerMsg, ExecBytes, MAX_CONTROLLER_FRAME, TargetMsg};
use nix_pixie_proto::frame::{read_frame, write_frame};
use tokio::io::AsyncWriteExt;
use tokio::process::Command;

async fn session() -> (Link, Endpoint, Connection, Stream) {
    let controller = net::bind(SecretKey::generate(), 0, &Relays::Disabled)
        .await
        .unwrap();
    let target = net::bind(SecretKey::generate(), 0, &Relays::Disabled)
        .await
        .unwrap();
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, net::bound_port(&target).unwrap()));
    let peer = Peer {
        id: target.id(),
        pairing: Pairing::ShowsCode { nameplate: 123_456 },
        label: "target".into(),
        addrs: [addr].into(),
        relays: BTreeSet::new(),
    };
    let (client, server) = tokio::join!(
        controller.connect(
            EndpointAddr::from_parts(peer.id, net::routes(&peer)),
            ALPN_CTRL
        ),
        async { target.accept().await.unwrap().await.unwrap() },
    );
    let client = client.unwrap();
    let (send, recv) = client.open_bi().await.unwrap();
    let link = Link::new(
        &controller,
        Relays::Disabled,
        &peer,
        client,
        tokio::io::join(recv, send),
    );
    let approve = ControllerMsg::Approve { machine: None };
    link.tell(&approve).await.unwrap();
    let (send, recv) = server.accept_bi().await.unwrap();
    let mut stream = tokio::io::join(recv, send);
    assert_eq!(request(&mut stream).await, approve);
    (link, target, server, stream)
}

async fn request(stream: &mut Stream) -> ControllerMsg {
    read_frame(stream, MAX_CONTROLLER_FRAME).await.unwrap()
}

#[tokio::test]
async fn a_bulk_retry_reports_the_path_that_finished_the_copy() {
    let (link, _target, _server, _stream) = session().await;
    let (bulk, _bulk_target, _bulk_server, _bulk_stream) = session().await;
    let addr = Ipv4Addr::LOCALHOST.into();
    link.set_bulk(addr, bulk.connection());
    let mut attempts = Vec::new();
    let used = link
        .on_bulk_connection(async |conn, via| {
            attempts.push(via);
            if conn.stable_id() == bulk.connection().stable_id() {
                conn.close(VarInt::from_u32(0), b"path lost");
                anyhow::bail!("copy interrupted");
            }
            assert_eq!(conn.stable_id(), link.connection().stable_id());
            Ok(via)
        })
        .await
        .unwrap();
    assert_eq!(attempts, [Some(addr), None]);
    assert_eq!(used, None);
}

#[tokio::test]
async fn short_requests_wait_for_transport_loss_without_restarting_a_frame() {
    let (link, _target, _server, mut stream) = session().await;
    let limit = Duration::from_millis(10);
    let (reply, ()) = tokio::join!(
        link.request(&ControllerMsg::RequestAddresses, limit, "addresses"),
        async {
            assert_eq!(request(&mut stream).await, ControllerMsg::RequestAddresses);
            let mut frame = Vec::new();
            write_frame(
                &mut frame,
                &TargetMsg::Addresses {
                    addrs: vec![],
                    nics: vec![],
                },
            )
            .await
            .unwrap();
            let (header, body) = frame.split_at(4);
            stream.write_all(header).await.unwrap();
            tokio::time::sleep(limit * 3).await;
            stream.write_all(body).await.unwrap();
        },
    );
    assert!(matches!(reply.unwrap(), TargetMsg::Addresses { .. }));
}

#[tokio::test]
async fn a_cancelled_request_cannot_answer_the_next_one() {
    let (link, _target, _server, mut stream) = session().await;
    let addresses = || {
        link.request(
            &ControllerMsg::RequestAddresses,
            Duration::from_secs(1),
            "addresses",
        )
    };
    let seen = tokio::select! {
        _ = addresses() => None,
        seen = request(&mut stream) => Some(seen),
    };
    assert_eq!(seen, Some(ControllerMsg::RequestAddresses));
    write_frame(
        &mut stream,
        &TargetMsg::Addresses {
            addrs: vec![],
            nics: vec![],
        },
    )
    .await
    .unwrap();
    assert!(
        addresses()
            .await
            .unwrap_err()
            .to_string()
            .contains("interrupted")
    );
}

fn program() -> Command {
    let mut cmd = Command::new("sh");
    cmd.args(["-c", "printf out; printf oops >&2"]);
    cmd
}

#[tokio::test]
async fn exec_counts_both_pipes_even_after_disconnect() {
    let (_link, _target, server, mut stream) = session().await;
    server.close(VarInt::from_u32(0), b"disconnected");
    assert_eq!(
        child::exec(program(), &mut stream, None).await.unwrap(),
        TargetMsg::ExecExited {
            code: Some(0),
            bytes: ExecBytes {
                stdout: 3,
                stderr: 4
            },
        }
    );
}

#[tokio::test]
async fn exec_requires_complete_output_but_not_a_nonempty_stream() {
    let (link, _target, _server, mut stream) = session().await;
    let exec = ControllerMsg::Exec {
        program: "test".into(),
        args: vec![],
        root: None,
        input: None,
    };
    for (stdout, stderr) in [(3, 4), (7, 4), (3, 5), (0, 0)] {
        let mut output = Vec::new();
        let mut errors = Vec::new();
        let (reply, ()) = tokio::join!(
            link.request_with_output(&exec, async |frame| {
                if let TargetMsg::ExecOutput { stderr, chunk } = frame {
                    if stderr {
                        errors.extend(chunk);
                    } else {
                        output.extend(chunk);
                    }
                }
            }),
            async {
                assert_eq!(request(&mut stream).await, exec);
                if stdout != 0 {
                    child::exec(program(), &mut stream, None).await.unwrap();
                }
                // On resume only this final reply is replayed, not any
                // output the controller missed.
                let exit = TargetMsg::ExecExited {
                    code: Some(0),
                    bytes: ExecBytes { stdout, stderr },
                };
                write_frame(&mut stream, &exit).await.unwrap();
            },
        );
        if stdout != 0 {
            assert_eq!(output, b"out");
            assert_eq!(errors, b"oops");
        }
        let reply = reply.unwrap();
        if stdout > 3 || stderr > 4 {
            assert!(
                matches!(reply, TargetMsg::ExecFailed { error } if error.contains("output is incomplete"))
            );
        } else {
            assert!(matches!(reply, TargetMsg::ExecExited { code: Some(0), .. }));
        }
    }
}
