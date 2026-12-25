//! A probe must never evict a healthy listener or confuse IPv4 and IPv6.

use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};

use anyhow::Result;
use iroh::SecretKey;
use nix_pixie::net::{self, Relays};
use nix_pixie::rebind::vacant;

#[tokio::test]
async fn live_endpoint_keeps_its_bindings() -> Result<()> {
    let endpoint = net::bind(SecretKey::generate(), 0, &Relays::Disabled).await?;
    let sockets = endpoint.bound_sockets();
    assert!(sockets.iter().any(SocketAddr::is_ipv4));
    for addr in sockets {
        assert!(!vacant(addr), "{addr}");
    }
    endpoint.close().await;
    Ok(())
}

#[test]
fn a_v4_listener_does_not_hide_a_lost_v6_socket() -> Result<()> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0))?;
    let addr = socket.local_addr()?;
    assert!(!vacant(addr));
    assert!(!vacant((Ipv4Addr::UNSPECIFIED, 0).into()));
    if UdpSocket::bind((Ipv6Addr::LOCALHOST, addr.port())).is_ok() {
        assert!(vacant((Ipv6Addr::UNSPECIFIED, addr.port()).into()));
    }
    drop(socket);
    assert!(vacant(addr));
    Ok(())
}
