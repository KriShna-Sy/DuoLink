//! One TLS link to one device, over TCP or Bluetooth RFCOMM.
//!
//! KDE Connect's handshake: the side that heard the other's UDP announcement
//! opens the TCP connection and sends its identity in plaintext; then the
//! side that *opened* the connection acts as the TLS server. With protocol
//! version 8 both sides send their identity again once TLS is up.

use crate::app::{Shared, Transport};
use crate::{debug, info, warn};
use duolink_proto::{Identity, MAX_IDENTITY_SIZE, MAX_PACKET_SIZE, PROTOCOL_VERSION, Packet};
use std::io;
use std::net::SocketAddr;
use std::time::Duration;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::TcpStream;
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector, TlsStream};

const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

/// Reads one newline-terminated line of at most `max` bytes. `Ok(None)` on a
/// clean end of stream.
pub async fn read_line_limited<R: AsyncBufRead + Unpin>(
    r: &mut R,
    max: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut out = Vec::new();
    loop {
        let buf = r.fill_buf().await?;
        if buf.is_empty() {
            return if out.is_empty() {
                Ok(None)
            } else {
                Err(io::ErrorKind::UnexpectedEof.into())
            };
        }
        if let Some(pos) = buf.iter().position(|&b| b == b'\n') {
            out.extend_from_slice(&buf[..pos]);
            r.consume(pos + 1);
            return Ok(Some(out));
        }
        let n = buf.len();
        out.extend_from_slice(buf);
        r.consume(n);
        if out.len() > max {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "packet too large",
            ));
        }
    }
}

fn bad(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

async fn read_identity<R: AsyncBufRead + Unpin>(r: &mut R) -> io::Result<Identity> {
    loop {
        let line = read_line_limited(r, MAX_IDENTITY_SIZE)
            .await?
            .ok_or_else(|| bad("closed before identity"))?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let pkt = Packet::from_line(&line).map_err(|e| bad(e.to_string()))?;
        let id = Identity::from_packet(&pkt).map_err(|e| bad(e.to_string()))?;
        if id.protocol_version < PROTOCOL_VERSION {
            return Err(bad(format!(
                "{} speaks protocol {}, need {PROTOCOL_VERSION}; update its app",
                id.device_name, id.protocol_version
            )));
        }
        return Ok(id);
    }
}

/// A peer connected to our TCP port: it sends its identity, then we are the TLS client.
pub async fn accept(app: Shared, stream: TcpStream, addr: SocketAddr) {
    let res = async {
        let mut reader = BufReader::new(stream);
        let pre = timeout(HANDSHAKE_TIMEOUT, read_identity(&mut reader))
            .await
            .map_err(|_| bad("identity timeout"))??;
        if !reader.buffer().is_empty() {
            return Err(bad("unexpected data after identity"));
        }
        if pre.device_id == app.cfg.device_id
            || app.has_link_better_than(&pre.device_id, Transport::Lan(addr))
        {
            return Ok(());
        }
        let name = rustls_pki_types::ServerName::try_from("duolink").expect("static name");
        let tls = timeout(
            HANDSHAKE_TIMEOUT,
            TlsConnector::from(app.client_tls.clone()).connect(name, reader.into_inner()),
        )
        .await
        .map_err(|_| bad("TLS timeout"))??;
        run(
            app,
            TlsStream::Client(tls),
            Some(pre),
            Transport::Lan(addr),
            None,
        )
        .await
    }
    .await;
    if let Err(e) = res {
        debug!("incoming connection from {addr} failed: {e}");
    }
}

/// We connect to a peer (after hearing its announcement, or by address):
/// we send our identity, then we are the TLS server.
pub async fn connect(app: Shared, addr: SocketAddr, hint: Option<Identity>) -> io::Result<()> {
    let stream = timeout(HANDSHAKE_TIMEOUT, TcpStream::connect(addr))
        .await
        .map_err(|_| bad("connect timeout"))??;
    let _ = stream.set_nodelay(true);
    dialed(app, stream, hint, Transport::Lan(addr), None).await
}

/// We opened `stream` (TCP, or a Bluetooth RFCOMM socket): same handshake as
/// [`connect`], we send our identity, then we are the TLS server.
pub async fn dialed<S: AsyncRead + AsyncWrite + Unpin>(
    app: Shared,
    mut stream: S,
    hint: Option<Identity>,
    transport: Transport,
    on_attach: Option<OnAttach>,
) -> io::Result<()> {
    stream.write_all(&app.identity_packet().to_line()).await?;
    let tls = timeout(
        HANDSHAKE_TIMEOUT,
        TlsAcceptor::from(app.server_tls.clone()).accept(stream),
    )
    .await
    .map_err(|_| bad("TLS timeout"))??;
    run(app, TlsStream::Server(tls), hint, transport, on_attach).await
}

/// Told the device id once the peer has identified itself over TLS.
pub type OnAttach = Box<dyn FnOnce(&str) + Send>;

async fn run<S: AsyncRead + AsyncWrite + Unpin>(
    app: Shared,
    tls: TlsStream<S>,
    hint: Option<Identity>,
    transport: Transport,
    on_attach: Option<OnAttach>,
) -> io::Result<()> {
    let cert = tls
        .get_ref()
        .1
        .peer_certificates()
        .and_then(|c| c.first())
        .map(|c| c.to_vec())
        .ok_or_else(|| bad("peer sent no certificate"))?;
    let (r, mut w) = tokio::io::split(tls);
    let mut r = BufReader::new(r);
    w.write_all(&app.identity_packet().to_line()).await?;
    w.flush().await?;
    let peer = timeout(HANDSHAKE_TIMEOUT, read_identity(&mut r))
        .await
        .map_err(|_| bad("identity timeout"))??;
    if let Some(h) = &hint
        && h.device_id != peer.device_id
    {
        return Err(bad("device id changed during handshake"));
    }
    if peer.device_id == app.cfg.device_id {
        return Ok(());
    }
    let id = peer.device_id.clone();
    if let Some(f) = on_attach {
        f(&id);
    }
    let (link_gen, mut rx) = match app.attach(&peer, transport, cert) {
        Ok(v) => v,
        Err(e) => {
            if e != "already connected" {
                warn!("{} ({id}): {e}", peer.device_name);
            }
            return Ok(());
        }
    };
    info!("{} ({id}) connected via {transport}", peer.device_name);

    let reader = async {
        loop {
            match read_line_limited(&mut r, MAX_PACKET_SIZE).await? {
                None => return Ok::<(), io::Error>(()),
                Some(line) if line.iter().all(u8::is_ascii_whitespace) => continue,
                Some(line) => match Packet::from_line(&line) {
                    Ok(pkt) => {
                        let effects = app.handle_packet(&id, pkt);
                        crate::desktop::apply(&app, effects);
                    }
                    Err(e) => debug!("dropping malformed packet from {id}: {e}"),
                },
            }
        }
    };
    let writer = async {
        while let Some(pkt) = rx.recv().await {
            w.write_all(&pkt.to_line()).await?;
            w.flush().await?;
        }
        Ok::<(), io::Error>(())
    };
    let res = tokio::select! {
        r = reader => r,
        r = writer => r,
    };
    app.detach(&id, link_gen);
    // A call that was ringing when the link dropped should not stay on screen.
    crate::desktop::apply(
        &app,
        vec![crate::desktop::Effect::Withdraw {
            device: id.clone(),
            notif: crate::app::CALL_NOTIFICATION.into(),
        }],
    );
    let _ = w.shutdown().await;
    res
}
