//! Local control socket: one JSON request line in, one JSON reply line out.
//! The socket file is created with mode 0600, so only this user can use it.
//! The GTK window and the `duolink` CLI are both clients of it.

use crate::app::Shared;
use crate::link::read_line_limited;
use crate::{debug, warn};
use serde::Deserialize;
use serde_json::{Value, json};
use std::fs;
use std::os::unix::fs::PermissionsExt;
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};

#[derive(Deserialize)]
struct Request {
    cmd: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    message: Option<String>,
    #[serde(default)]
    addr: Option<String>,
    #[serde(default)]
    notification: Option<String>,
    #[serde(default)]
    path: Option<String>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default)]
    text: Option<String>,
    #[serde(default)]
    packet: Option<Value>,
    #[serde(default)]
    thread: Option<i64>,
    #[serde(default)]
    to: Vec<String>,
    #[serde(default)]
    refresh: bool,
}

pub fn bind(app: &Shared) -> std::io::Result<UnixListener> {
    let path = &app.cfg.control_path;
    if path.exists() {
        // A live daemon answers; a stale socket file is left from a crash.
        if std::os::unix::net::UnixStream::connect(path).is_ok() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AddrInUse,
                "another duolinkd is running",
            ));
        }
        let _ = fs::remove_file(path);
    }
    let listener = UnixListener::bind(path)?;
    fs::set_permissions(path, fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

pub async fn serve(app: Shared, listener: UnixListener) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                tokio::spawn(client(app.clone(), stream));
            }
            Err(e) => {
                warn!("control socket: {e}");
                tokio::time::sleep(std::time::Duration::from_millis(200)).await;
            }
        }
    }
}

async fn client(app: Shared, stream: UnixStream) {
    let (r, mut w) = stream.into_split();
    let mut r = BufReader::new(r);
    while let Ok(Some(line)) = read_line_limited(&mut r, 64 * 1024).await {
        let reply = match serde_json::from_slice::<Request>(&line) {
            Ok(req) => handle(&app, req).await,
            Err(e) => Err(format!("bad request: {e}")),
        };
        let reply = match reply {
            Ok(v) => json!({ "ok": true, "result": v }),
            Err(e) => json!({ "ok": false, "error": e }),
        };
        let mut out = serde_json::to_vec(&reply).unwrap_or_default();
        out.push(b'\n');
        if w.write_all(&out).await.is_err() {
            break;
        }
    }
    debug!("control client left");
}

async fn handle(app: &Shared, req: Request) -> Result<Value, String> {
    let id = || req.id.as_deref().ok_or_else(|| "missing id".to_string());
    match req.cmd.as_str() {
        "devices" => Ok(app.cmd_devices()),
        "qr" => app.cmd_qr(),
        "pair" => app.cmd_pair(id()?),
        "accept" => app.cmd_accept(id()?),
        "reject" => app.cmd_reject(id()?),
        "unpair" => app.cmd_unpair(id()?),
        "ping" => app.cmd_ping(id()?, req.message.clone()),
        "notifications" => app.cmd_notifications(id()?),
        "mute" => app.cmd_mute(id()?),
        "conversations" => app.cmd_conversations(id()?, req.refresh),
        "conversation" => {
            app.cmd_conversation(id()?, req.thread.ok_or("missing thread")?, req.refresh)
        }
        "sms" => app.cmd_sms(
            id()?,
            req.to.clone(),
            req.thread,
            req.message.clone().ok_or("missing message")?,
        ),
        "dismiss" => app.cmd_dismiss(
            id()?,
            req.notification.as_deref().ok_or("missing notification")?,
        ),
        "reply" => app.cmd_reply(
            id()?,
            req.notification.as_deref().ok_or("missing notification")?,
            req.message.clone().ok_or("missing message")?,
        ),
        "clipboard" => {
            // Explicit text, or whatever is on the desktop clipboard now.
            let text = match req.text.clone() {
                Some(t) => t,
                None => crate::desktop::get_clipboard().await?,
            };
            app.cmd_clipboard(id()?, text)
        }
        "share" => {
            let id = id()?;
            if let Some(path) = &req.path {
                crate::transfer::send_file(app.clone(), id.to_owned(), path.into()).await?;
                Ok(Value::Null)
            } else if let Some(url) = req.url.clone() {
                app.cmd_share_url(id, url)
            } else if let Some(text) = req.text.clone() {
                app.cmd_share_text(id, text)
            } else {
                Err("share needs a path, url or text".into())
            }
        }
        "raw" => app.cmd_raw(id()?, req.packet.clone().ok_or("missing packet")?),
        "refresh" => {
            crate::discovery::announce(app).await;
            app.bt_kick.notify_one();
            app.redial_kick.notify_one();
            Ok(Value::Null)
        }
        "connect" => {
            let addr = req.addr.as_deref().ok_or("missing addr")?;
            // Tests: a Unix socket stands in for a Bluetooth RFCOMM connection.
            if let Some(path) = addr.strip_prefix("unix:") {
                if !app.cfg.allow_raw {
                    return Err("unix: addresses are for tests (--allow-raw)".into());
                }
                let stream = tokio::net::UnixStream::connect(path)
                    .await
                    .map_err(|e| format!("{path}: {e}"))?;
                let app = app.clone();
                tokio::spawn(async move {
                    let t = crate::app::Transport::Bluetooth;
                    if let Err(e) = crate::link::dialed(app, stream, None, t, None).await {
                        warn!("stand-in Bluetooth link: {e}");
                    }
                });
                return Ok(Value::Null);
            }
            let addr: std::net::SocketAddr = match addr.parse() {
                Ok(a) => a,
                Err(_) => format!("{addr}:{}", duolink_proto::TCP_PORT_MIN)
                    .parse()
                    .map_err(|_| "bad address")?,
            };
            let app = app.clone();
            tokio::spawn(async move {
                if let Err(e) = crate::link::connect(app, addr, None).await {
                    warn!("connect to {addr}: {e}");
                }
            });
            Ok(Value::Null)
        }
        other => Err(format!("unknown command {other}")),
    }
}
