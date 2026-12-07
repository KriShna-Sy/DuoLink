//! Desktop side effects: freedesktop notifications over D-Bus, clipboard via
//! wl-clipboard (Wayland) or xclip (X11), and opening links and files.
//!
//! Everything here is best effort: if there is no session bus or no clipboard
//! tool, Duolink keeps working and the state is still visible through
//! `duolink` and the window.

use crate::app::Shared;
use crate::{debug, info, warn};
use duolink_proto::{Notification, Telephony};
use futures_util::StreamExt;
use std::collections::HashMap;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Mutex;
use tokio::io::AsyncWriteExt;
use tokio::process::Command;
use tokio::sync::OnceCell;
use zbus::zvariant::Value;

const DEST: &str = "org.freedesktop.Notifications";
const PATH: &str = "/org/freedesktop/Notifications";

/// Something that happened on the phone and should show on the desktop.
pub enum Effect {
    Notify {
        device: String,
        device_name: String,
        n: Notification,
    },
    Withdraw {
        device: String,
        notif: String,
    },
    /// A call is ringing, or was missed.
    Call {
        device: String,
        device_name: String,
        t: Telephony,
    },
    Clipboard(String),
    Link {
        device_name: String,
        url: String,
    },
    Text {
        device_name: String,
        text: String,
    },
    Download {
        device: String,
        device_name: String,
        ip: std::net::IpAddr,
        port: u16,
        size: u64,
        name: String,
        cert: Vec<u8>,
    },
}

/// What a click on one of our desktop notifications refers to.
#[derive(Clone)]
enum Target {
    Phone { device: String, notif: String },
    Url(String),
    File(PathBuf),
}

pub struct Desktop {
    enabled: bool,
    bus: OnceCell<Option<zbus::Connection>>,
    /// desktop notification id -> what it shows
    shown: Mutex<HashMap<u32, Target>>,
}

impl Desktop {
    pub fn new(enabled: bool) -> Self {
        Desktop {
            enabled,
            bus: OnceCell::new(),
            shown: Mutex::new(HashMap::new()),
        }
    }

    async fn bus(&self) -> Option<&zbus::Connection> {
        if !self.enabled {
            return None;
        }
        self.bus
            .get_or_init(|| async {
                match zbus::Connection::session().await {
                    Ok(c) => Some(c),
                    Err(e) => {
                        warn!("no session bus, desktop notifications off: {e}");
                        None
                    }
                }
            })
            .await
            .as_ref()
    }

    fn shown(&self) -> std::sync::MutexGuard<'_, HashMap<u32, Target>> {
        self.shown.lock().unwrap_or_else(|p| p.into_inner())
    }

    async fn notify(
        &self,
        app: &str,
        summary: &str,
        body: &str,
        actions: &[&str],
        target: Target,
        transient: bool,
    ) {
        let Some(bus) = self.bus().await else { return };
        let mut hints: HashMap<&str, Value> = HashMap::new();
        hints.insert("desktop-entry", Value::from("duolink"));
        if transient {
            hints.insert("transient", Value::from(true));
        }
        let res = bus
            .call_method(
                Some(DEST),
                PATH,
                Some(DEST),
                "Notify",
                &(app, 0u32, "phone", summary, body, actions, hints, -1i32),
            )
            .await;
        match res.and_then(|m| m.body().deserialize::<u32>()) {
            Ok(id) => {
                let mut shown = self.shown();
                if shown.len() > 500 {
                    shown.clear();
                }
                shown.insert(id, target);
            }
            Err(e) => debug!("Notify failed: {e}"),
        }
    }

    async fn close(&self, device: &str, notif: &str) {
        let ids: Vec<u32> = self
            .shown()
            .iter()
            .filter(|(_, t)| matches!(t, Target::Phone { device: d, notif: n } if d == device && n == notif))
            .map(|(id, _)| *id)
            .collect();
        let Some(bus) = self.bus().await else { return };
        for id in ids {
            let _ = bus
                .call_method(Some(DEST), PATH, Some(DEST), "CloseNotification", &(id,))
                .await;
            self.shown().remove(&id);
        }
    }

    /// Listens for clicks on our notifications' buttons.
    pub async fn listen_actions(app: Shared) {
        let Some(bus) = app.desktop.bus().await else {
            return;
        };
        let proxy = match zbus::Proxy::new(bus, DEST, PATH, DEST).await {
            Ok(p) => p,
            Err(e) => return debug!("notification proxy: {e}"),
        };
        let mut actions = match proxy.receive_signal("ActionInvoked").await {
            Ok(s) => s,
            Err(e) => return debug!("ActionInvoked subscription: {e}"),
        };
        while let Some(msg) = actions.next().await {
            let Ok((id, action)) = msg.body().deserialize::<(u32, String)>() else {
                continue;
            };
            let target = app.desktop.shown().get(&id).cloned();
            match (target, action.as_str()) {
                (Some(Target::Phone { device, .. }), "mute") => {
                    if let Err(e) = app.cmd_mute(&device) {
                        debug!("mute: {e}");
                    }
                }
                (Some(Target::Phone { device, notif }), "dismiss") => {
                    if let Err(e) = app.cmd_dismiss(&device, &notif) {
                        debug!("dismiss: {e}");
                    }
                }
                (Some(Target::Url(url)), "open") => open(&url).await,
                (Some(Target::File(path)), "open") => open(&path.to_string_lossy()).await,
                _ => {}
            }
        }
    }
}

/// Opens a link or file with the user's default app.
async fn open(what: &str) {
    if let Err(e) = Command::new("xdg-open")
        .arg(what)
        .stdin(Stdio::null())
        .spawn()
    {
        warn!("xdg-open: {e}");
    }
}

fn wayland() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some()
}

/// Puts text on the desktop clipboard.
pub async fn set_clipboard(text: &str) -> Result<(), String> {
    let mut cmd = if wayland() {
        Command::new("wl-copy")
    } else {
        let mut c = Command::new("xclip");
        c.args(["-selection", "clipboard"]);
        c
    };
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("no clipboard tool (install wl-clipboard or xclip): {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(text.as_bytes())
            .await
            .map_err(|e| e.to_string())?;
    }
    // wl-copy and xclip keep running to serve the selection; do not wait.
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

/// Reads text from the desktop clipboard.
pub async fn get_clipboard() -> Result<String, String> {
    let out = if wayland() {
        Command::new("wl-paste").arg("--no-newline").output().await
    } else {
        Command::new("xclip")
            .args(["-selection", "clipboard", "-o"])
            .output()
            .await
    }
    .map_err(|e| format!("no clipboard tool (install wl-clipboard or xclip): {e}"))?;
    if !out.status.success() {
        return Err("clipboard is empty or not text".into());
    }
    String::from_utf8(out.stdout).map_err(|_| "clipboard is not text".into())
}

/// Carries out effects off the link's task.
pub fn apply(app: &Shared, effects: Vec<Effect>) {
    if effects.is_empty() {
        return;
    }
    let app = app.clone();
    tokio::spawn(async move {
        for e in effects {
            run(&app, e).await;
        }
    });
}

async fn run(app: &Shared, e: Effect) {
    let d = &app.desktop;
    match e {
        Effect::Notify {
            device,
            device_name,
            n,
        } => {
            if n.silent {
                return;
            }
            let summary = if n.title.is_empty() {
                n.app_name.clone()
            } else {
                n.title.clone()
            };
            let body = if n.text.is_empty() {
                n.ticker.clone()
            } else {
                n.text.clone()
            };
            let app_label = format!("{} · {device_name}", n.app_name);
            let actions: &[&str] = if n.is_clearable {
                &["dismiss", "Dismiss on phone"]
            } else {
                &[]
            };
            d.notify(
                &app_label,
                &summary,
                &body,
                actions,
                Target::Phone {
                    device,
                    notif: n.id,
                },
                false,
            )
            .await;
        }
        Effect::Withdraw { device, notif } => d.close(&device, &notif).await,
        Effect::Call {
            device,
            device_name,
            t,
        } => {
            let who = match (t.contact_name.is_empty(), t.phone_number.is_empty()) {
                (false, _) => t.contact_name.clone(),
                (true, false) => t.phone_number.clone(),
                (true, true) => "Unknown number".to_owned(),
            };
            let app_label = format!("Calls · {device_name}");
            if t.event == "ringing" {
                info!("{device_name}: call from {who}");
                d.notify(
                    &app_label,
                    &format!("Call from {who}"),
                    &t.phone_number,
                    &["mute", "Mute ringer"],
                    Target::Phone {
                        device,
                        notif: crate::app::CALL_NOTIFICATION.into(),
                    },
                    false,
                )
                .await;
            } else {
                d.notify(
                    &app_label,
                    &format!("Missed call from {who}"),
                    &t.phone_number,
                    &[],
                    Target::Url(String::new()),
                    false,
                )
                .await;
            }
        }
        Effect::Clipboard(text) => {
            if d.enabled
                && let Err(e) = set_clipboard(&text).await
            {
                warn!("{e}");
            }
        }
        Effect::Link { device_name, url } => {
            info!("link from {device_name}: {url}");
            let summary = format!("Link from {device_name}");
            d.notify(
                "Duolink",
                &summary,
                &url,
                &["open", "Open"],
                Target::Url(url.clone()),
                false,
            )
            .await;
        }
        Effect::Text { device_name, text } => {
            if d.enabled {
                let _ = set_clipboard(&text).await;
            }
            let summary = format!("Text from {device_name} copied");
            let preview: String = text.chars().take(200).collect();
            d.notify(
                "Duolink",
                &summary,
                &preview,
                &[],
                Target::Url(String::new()),
                true,
            )
            .await;
        }
        Effect::Download {
            device,
            device_name,
            ip,
            port,
            size,
            name,
            cert,
        } => match crate::transfer::download(app, ip, port, size, &name, &cert).await {
            Ok(path) => {
                info!("received {} from {device_name}", path.display());
                app.record_received(&device, path.to_string_lossy().into_owned());
                let shown = path
                    .file_name()
                    .map(|n| n.to_string_lossy().into_owned())
                    .unwrap_or_default();
                let summary = format!("Received {shown} from {device_name}");
                d.notify(
                    "Duolink",
                    &summary,
                    "",
                    &["open", "Open"],
                    Target::File(path),
                    false,
                )
                .await;
            }
            Err(e) => warn!("receiving {name} from {device_name} failed: {e}"),
        },
    }
}
