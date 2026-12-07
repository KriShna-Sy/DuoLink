//! File transfers. A packet that carries a payload names a TCP port; the
//! receiver connects to it and the *sender* is the TLS server. Both ends
//! check that the certificate is the same one the main link uses.

use crate::app::Shared;
use crate::{info, warn};
use duolink_proto::{PAYLOAD_PORT_MAX, PAYLOAD_PORT_MIN, Packet, Share, kind, safe_filename};
use rustls_pki_types::ServerName;
use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::fs::{self, File};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::timeout;
use tokio_rustls::{TlsAcceptor, TlsConnector};

const WAIT: Duration = Duration::from_secs(60);
const IDLE: Duration = Duration::from_secs(30);

fn bad(msg: &str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.to_owned())
}

fn check_cert(
    seen: Option<&[rustls_pki_types::CertificateDer<'_>]>,
    expected: &[u8],
) -> io::Result<()> {
    match seen.and_then(|c| c.first()) {
        Some(c) if c.as_ref() == expected => Ok(()),
        _ => Err(bad("transfer certificate does not match the device")),
    }
}

/// Copies exactly `size` bytes, failing if the stream stalls or ends early.
async fn copy_exact<R: AsyncRead + Unpin, W: AsyncWrite + Unpin>(
    r: &mut R,
    w: &mut W,
    size: u64,
) -> io::Result<()> {
    let mut buf = vec![0u8; 64 * 1024];
    let mut left = size;
    while left > 0 {
        let want = buf.len().min(left as usize);
        let n = timeout(IDLE, r.read(&mut buf[..want]))
            .await
            .map_err(|_| bad("transfer stalled"))??;
        if n == 0 {
            return Err(bad("transfer ended early"));
        }
        w.write_all(&buf[..n]).await?;
        left -= n as u64;
    }
    w.flush().await
}

/// Picks `name`, or `name (2).ext`, ... so nothing is overwritten.
async fn unique_path(dir: &Path, name: &str) -> PathBuf {
    let p = Path::new(name);
    let stem = p
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_owned());
    let ext = p
        .extension()
        .map(|e| format!(".{}", e.to_string_lossy()))
        .unwrap_or_default();
    let mut candidate = dir.join(name);
    let mut i = 2;
    while fs::try_exists(&candidate).await.unwrap_or(false) {
        candidate = dir.join(format!("{stem} ({i}){ext}"));
        i += 1;
    }
    candidate
}

/// Downloads a payload into the downloads folder and returns its path.
pub async fn download(
    app: &Shared,
    ip: IpAddr,
    port: u16,
    size: u64,
    name: &str,
    cert: &[u8],
) -> io::Result<PathBuf> {
    let dir = &app.cfg.download_dir;
    fs::create_dir_all(dir).await?;
    let name = safe_filename(name);
    let part = dir.join(format!(".{name}.duolink-part"));
    let res = async {
        let tcp = timeout(WAIT, TcpStream::connect((ip, port)))
            .await
            .map_err(|_| bad("connect timeout"))??;
        let server = ServerName::try_from("duolink").expect("static name");
        let mut tls = timeout(
            WAIT,
            TlsConnector::from(app.client_tls.clone()).connect(server, tcp),
        )
        .await
        .map_err(|_| bad("TLS timeout"))??;
        check_cert(tls.get_ref().1.peer_certificates(), cert)?;
        let mut file = File::create(&part).await?;
        copy_exact(&mut tls, &mut file, size).await?;
        file.sync_all().await?;
        let dest = unique_path(dir, &name).await;
        fs::rename(&part, &dest).await?;
        Ok(dest)
    }
    .await;
    if res.is_err() {
        let _ = fs::remove_file(&part).await;
    }
    res
}

async fn bind_payload_port() -> io::Result<TcpListener> {
    let mut last = io::Error::new(io::ErrorKind::AddrInUse, "no free payload port");
    for port in PAYLOAD_PORT_MIN..=PAYLOAD_PORT_MAX {
        match TcpListener::bind((Ipv4Addr::UNSPECIFIED, port)).await {
            Ok(l) => return Ok(l),
            Err(e) => last = e,
        }
    }
    // All of KDE Connect's range is busy (tests, many transfers): any port works.
    TcpListener::bind((Ipv4Addr::UNSPECIFIED, 0))
        .await
        .map_err(|_| last)
}

/// Offers a file to a paired device and serves it once.
pub async fn send_file(app: Shared, device: String, path: PathBuf) -> Result<(), String> {
    let meta = fs::metadata(&path)
        .await
        .map_err(|e| format!("{}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("{} is not a file", path.display()));
    }
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .ok_or("path has no file name")?;
    if app.transport(&device) == Some(crate::app::Transport::Bluetooth) {
        return Err(crate::app::FILES_NEED_WIFI.into());
    }
    let listener = bind_payload_port().await.map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    let size = meta.len();
    let share = Share {
        filename: Some(name.clone()),
        number_of_files: Some(1),
        total_payload_size: Some(size),
        ..Default::default()
    };
    let cert = app.send(
        &device,
        Packet::new(kind::SHARE_REQUEST, &share).with_payload(size, port),
    )?;
    tokio::spawn(async move {
        let res = async {
            let (tcp, peer): (TcpStream, SocketAddr) = timeout(WAIT, listener.accept())
                .await
                .map_err(|_| bad("device did not fetch the file"))??;
            drop(listener);
            let mut tls = timeout(WAIT, TlsAcceptor::from(app.server_tls.clone()).accept(tcp))
                .await
                .map_err(|_| bad("TLS timeout"))??;
            check_cert(tls.get_ref().1.peer_certificates(), &cert)?;
            let mut file = File::open(&path).await?;
            copy_exact(&mut file, &mut tls, size).await?;
            tls.shutdown().await?;
            Ok::<SocketAddr, io::Error>(peer)
        }
        .await;
        match res {
            Ok(peer) => info!("sent {name} ({size} bytes) to {peer}"),
            Err(e) => warn!("sending {name} failed: {e}"),
        }
    });
    Ok(())
}
