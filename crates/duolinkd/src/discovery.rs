//! Finding devices: UDP announcements on port 1716, plus a TCP listener that
//! peers connect to after hearing our announcement.

use crate::app::Shared;
use crate::{debug, info, warn};
use duolink_proto::{Identity, Packet, TCP_PORT_MAX, TCP_PORT_MIN};
use socket2::{Domain, Protocol, Socket, Type};
use std::io;
use std::net::{Ipv4Addr, SocketAddr};
use tokio::net::{TcpListener, UdpSocket};

/// Binds the first free TCP port in KDE Connect's range (or the fixed one).
pub async fn bind_tcp(fixed: Option<u16>) -> io::Result<TcpListener> {
    let range = match fixed {
        Some(p) => p..=p,
        None => TCP_PORT_MIN..=TCP_PORT_MAX,
    };
    let mut last = io::Error::new(io::ErrorKind::AddrInUse, "no free port");
    for port in range {
        match TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(l) => return Ok(l),
            Err(e) => last = e,
        }
    }
    Err(last)
}

pub async fn serve_tcp(app: Shared, listener: TcpListener) {
    loop {
        match listener.accept().await {
            Ok((stream, addr)) => {
                let _ = stream.set_nodelay(true);
                tokio::spawn(crate::link::accept(app.clone(), stream, addr));
            }
            Err(e) => {
                warn!("accept failed: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

fn bind_udp(port: u16) -> io::Result<UdpSocket> {
    let s = Socket::new(Domain::IPV4, Type::DGRAM, Some(Protocol::UDP))?;
    s.set_reuse_address(true)?;
    s.set_broadcast(true)?;
    s.set_nonblocking(true)?;
    s.bind(&SocketAddr::from((Ipv4Addr::UNSPECIFIED, port)).into())?;
    UdpSocket::from_std(s.into())
}

/// Listens for announcements and connects to each new device heard.
pub async fn listen_udp(app: Shared) -> io::Result<()> {
    let sock = bind_udp(app.cfg.udp_port)?;
    info!("listening for devices on UDP {}", app.cfg.udp_port);
    let mut buf = vec![0u8; duolink_proto::MAX_IDENTITY_SIZE];
    loop {
        let (n, from) = sock.recv_from(&mut buf).await?;
        let Ok(pkt) = Packet::from_line(&buf[..n]) else {
            continue;
        };
        let Ok(peer) = Identity::from_packet(&pkt) else {
            continue;
        };
        if peer.device_id == app.cfg.device_id {
            continue;
        }
        let Some(port) = peer.tcp_port.filter(|p| *p != 0) else {
            continue;
        };
        if !app.begin_connect(&peer.device_id) {
            continue;
        }
        debug!("heard {} at {from}", peer.device_name);
        let app = app.clone();
        tokio::spawn(async move {
            let id = peer.device_id.clone();
            if let Err(e) =
                crate::link::connect(app.clone(), SocketAddr::new(from.ip(), port), Some(peer))
                    .await
            {
                debug!("link to {id} at {from} ended: {e}");
            }
            app.end_connect(&id);
        });
    }
}

/// Sends our identity to every announce target (broadcast by default).
pub async fn announce(app: &Shared) {
    let res = async {
        let sock = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).await?;
        sock.set_broadcast(true)?;
        let line = app.identity_packet().to_line();
        for target in &app.cfg.announce_to {
            if let Err(e) = sock.send_to(&line, target).await {
                debug!("announce to {target} failed: {e}");
            }
        }
        Ok::<(), io::Error>(())
    }
    .await;
    if let Err(e) = res {
        warn!("announce failed: {e}");
    }
}

/// This computer's addresses that a phone could dial: the one on the
/// default route, and a Tailscale (100.64.0.0/10) address if there is one.
pub fn local_ips() -> Vec<std::net::IpAddr> {
    use std::net::{IpAddr, UdpSocket};
    let mut out = Vec::new();
    // "Connecting" a UDP socket sends nothing; it only picks the route.
    for probe in ["192.0.2.1:9", "100.100.100.100:9"] {
        if let Ok(s) = UdpSocket::bind("0.0.0.0:0")
            && s.connect(probe).is_ok()
            && let Ok(a) = s.local_addr()
        {
            let ip = a.ip();
            let tailscale =
                matches!(ip, IpAddr::V4(v) if v.octets()[0] == 100 && (v.octets()[1] & 0xc0) == 64);
            let wanted = if probe.starts_with("100.") {
                tailscale
            } else {
                !ip.is_loopback()
            };
            if wanted && !ip.is_unspecified() && !out.contains(&ip) {
                out.push(ip);
            }
        }
    }
    out
}

/// How often to redial paired devices that are away from the local network.
const REDIAL: std::time::Duration = std::time::Duration::from_secs(60);

/// Keeps trying the last known addresses of paired devices that have no
/// link. Broadcast discovery only reaches the local network; this is what
/// reconnects over Tailscale (or any routed network) from anywhere.
pub async fn redial(app: Shared) {
    loop {
        for (id, addrs) in app.offline_with_addresses() {
            if !app.begin_connect(&id) {
                continue;
            }
            let app = app.clone();
            tokio::spawn(async move {
                for addr in addrs {
                    match crate::link::connect(app.clone(), addr, None).await {
                        // The link ran and has now ended; redial on the next round.
                        Ok(()) => break,
                        Err(e) => debug!("redial {addr}: {e}"),
                    }
                }
                app.end_connect(&id);
            });
        }
        let _ = tokio::time::timeout(REDIAL, app.redial_kick.notified()).await;
        tokio::time::sleep(std::time::Duration::from_secs(2)).await;
    }
}
