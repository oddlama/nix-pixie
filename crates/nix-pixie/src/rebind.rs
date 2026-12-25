//! Recovery for iroh 1.4.1 / netwatch 0.19.3. On a network change netwatch
//! closes the socket before rebinding. A transient EADDRINUSE can leave it
//! closed indefinitely, even though `bound_sockets()` still lists it. A new
//! QUIC connection alone cannot restore the listener.

use std::net::SocketAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use anyhow::Result;
use iroh::endpoint::{Incoming, presets};
use iroh::{Endpoint, RelayMode};
use nix_pixie_proto::{ALPN_CTRL, ALPN_RESUME};
use rustix::net::{AddressFamily, SocketFlags, SocketType, bind, socket_with, sockopt};
use tokio::time::{Instant, Interval, MissedTickBehavior};
use tracing::{info, warn};

use crate::dns;

/// Test the actual socket, not iroh's cached address. Never enable port
/// sharing; a successful bind is positive evidence there is no listener.
/// Match netwatch's v6-only setting even on dual-stack Linux hosts.
pub fn vacant(addr: SocketAddr) -> bool {
    if addr.port() == 0 {
        return false;
    }
    let family = if addr.is_ipv4() {
        AddressFamily::INET
    } else {
        AddressFamily::INET6
    };
    let Ok(socket) = socket_with(family, SocketType::DGRAM, SocketFlags::CLOEXEC, None) else {
        return false;
    };
    if addr.is_ipv6() && sockopt::set_ipv6_v6only(&socket, true).is_err() {
        return false;
    }
    bind(&socket, &addr).is_ok()
}

/// The agent's original listener (including any relay) and replacements
/// only for the IP sockets it lost. All use the original identity, pairing
/// budget and session state. Don't reconnect a second endpoint to the same
/// relay, or shut down a working address family to repair the other one.
pub struct Listener {
    primary: Endpoint,
    sockets: Vec<SocketAddr>,
    v4: Option<Endpoint>,
    v6: Option<Endpoint>,
    check: Interval,
}

impl Listener {
    pub fn new(primary: &Endpoint) -> Self {
        let period = Duration::from_secs(5);
        let mut check = tokio::time::interval_at(Instant::now() + period, period);
        check.set_missed_tick_behavior(MissedTickBehavior::Delay);
        Self {
            primary: primary.clone(),
            sockets: primary.bound_sockets(),
            v4: None,
            v6: None,
            check,
        }
    }

    /// Accept either a pairing or a resume, under the same authorization
    /// checks as on the primary. Probe only while waiting for a controller.
    pub async fn accept(&mut self, waiting: &AtomicBool) -> Incoming {
        loop {
            // With no relay, losing both IP sockets can also terminate
            // the QUIC driver. None disables just that listener until the
            // next tick; the session and its resume queue must stay alive.
            tokio::select! {
                Some(conn) = self.primary.accept() => return conn,
                Some(conn) = incoming(self.v4.as_ref()) => return conn,
                Some(conn) = incoming(self.v6.as_ref()) => return conn,
                _ = self.check.tick() => {
                    if waiting.load(Ordering::Relaxed) {
                        Box::pin(self.repair()).await;
                    }
                }
            }
        }
    }

    async fn repair(&mut self) {
        for addr in self.sockets.iter().copied().filter(|a| vacant(*a)) {
            let slot = if addr.is_ipv4() {
                &mut self.v4
            } else {
                &mut self.v6
            };
            match replacement(&self.primary, addr).await {
                Ok(endpoint) => {
                    info!(%addr, "restored a lost UDP listener");
                    *slot = Some(endpoint);
                }
                Err(error) => warn!(%addr, "could not restore the UDP listener: {error:#}"),
            }
        }
    }

    pub async fn close(self) {
        for endpoint in [self.v4, self.v6].into_iter().flatten() {
            endpoint.close().await;
        }
    }
}

async fn incoming(endpoint: Option<&Endpoint>) -> Option<Incoming> {
    match endpoint {
        Some(endpoint) => endpoint.accept().await,
        None => std::future::pending().await,
    }
}

async fn replacement(primary: &Endpoint, addr: SocketAddr) -> Result<Endpoint> {
    Ok(Endpoint::builder(presets::Minimal)
        .secret_key(primary.secret_key().clone())
        .alpns(vec![ALPN_CTRL.to_vec(), ALPN_RESUME.to_vec()])
        .relay_mode(RelayMode::Disabled)
        .dns_resolver(dns::resolver())
        .clear_ip_transports()
        .bind_addr(addr)?
        .bind()
        .await?)
}
