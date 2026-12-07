//! Shared daemon state: known devices, live links and pairing.

use crate::config::{self, Config, TrustedDevice, hex, unhex};
use crate::desktop::{Desktop, Effect};
use crate::{debug, info, warn};
use duolink_proto::{
    Battery, Clipboard, Identity, MAX_TEXT_BYTES, Notification, NotificationReply,
    NotificationRequest, Packet, Pair, Ping, Share, SmsAddress, SmsConversationRequest, SmsMessage,
    SmsMessages, SmsSend, Telephony, kind, now_secs, spki_from_cert, verification_key,
};
use rustls::{ClientConfig, ServerConfig};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::net::SocketAddr;
use std::sync::atomic::{AtomicU16, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

pub const PAIR_TIMEOUT: Duration = Duration::from_secs(30);
/// Packets queued per link before senders get "busy".
pub const LINK_QUEUE: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PairState {
    Idle,
    /// We asked the peer; waiting for its answer.
    Requested {
        ts: u64,
        at: Instant,
    },
    /// The peer asked us; waiting for the user.
    Incoming {
        ts: u64,
    },
}

/// How a link reaches the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Transport {
    Lan(SocketAddr),
    /// RFCOMM: messages only, no file payloads.
    Bluetooth,
}

impl Transport {
    pub fn ip(self) -> Option<std::net::IpAddr> {
        match self {
            Transport::Lan(a) => Some(a.ip()),
            Transport::Bluetooth => None,
        }
    }
}

impl std::fmt::Display for Transport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Transport::Lan(a) => write!(f, "{a}"),
            Transport::Bluetooth => f.write_str("Bluetooth"),
        }
    }
}

pub const FILES_NEED_WIFI: &str =
    "files need Wi-Fi; this device is connected over Bluetooth, which carries messages only";

pub struct LinkHandle {
    pub link_gen: u64,
    pub transport: Transport,
    pub cert: Vec<u8>,
    pub tx: mpsc::Sender<Packet>,
}

pub struct Device {
    pub name: String,
    pub kind: String,
    pub trusted_cert: Option<Vec<u8>>,
    pub link: Option<LinkHandle>,
    pub pair: PairState,
    pub battery: Option<Battery>,
    pub last_ping: Option<String>,
    /// Notifications currently on the phone, newest last.
    pub notifications: Vec<Notification>,
    pub clipboard: Option<String>,
    /// Recently received files (paths), links and texts, newest last.
    pub received: Vec<String>,
    /// The call ringing or in progress on the phone.
    pub call: Option<Telephony>,
    /// Where the device's TCP listener was last reached, newest first.
    pub addrs: Vec<SocketAddr>,
    /// SMS threads as far as the phone has sent them: thread id -> messages, oldest first.
    /// Kept in memory only; the phone is the source of truth.
    pub sms: HashMap<i64, Vec<SmsMessage>>,
}

/// Keep at most this many messages per SMS thread, and this many threads.
const SMS_PER_THREAD: usize = 200;
const SMS_THREADS: usize = 500;
/// How many messages to ask for when a thread is opened.
const SMS_PAGE: u32 = 50;

/// Keep at most this many notifications and received items per device.
const KEEP: usize = 100;

impl Device {
    fn new(name: String, kind: String, trusted_cert: Option<Vec<u8>>) -> Self {
        Device {
            name,
            kind,
            trusted_cert,
            link: None,
            pair: PairState::Idle,
            battery: None,
            last_ping: None,
            notifications: Vec::new(),
            clipboard: None,
            received: Vec::new(),
            call: None,
            addrs: Vec::new(),
            sms: HashMap::new(),
        }
    }

    fn remember(&mut self, item: String) {
        if self.received.len() >= KEEP {
            self.received.remove(0);
        }
        self.received.push(item);
    }
}

#[derive(Default)]
pub struct State {
    pub devices: HashMap<String, Device>,
    pub connecting: HashSet<String>,
    next_gen: u64,
}

pub struct App {
    pub cfg: Config,
    pub server_tls: Arc<ServerConfig>,
    pub client_tls: Arc<ClientConfig>,
    pub tcp_port: AtomicU16,
    pub desktop: Desktop,
    /// Wakes the Bluetooth dialer (a link dropped, or the user asked to search).
    pub bt_kick: tokio::sync::Notify,
    /// One-time tokens from pairing QR codes shown in the window, with when they were made.
    qr_tokens: Mutex<Vec<(String, Instant)>>,
    /// Wakes the redialer for remembered addresses (same triggers).
    pub redial_kick: tokio::sync::Notify,
    state: Mutex<State>,
}

pub type Shared = Arc<App>;

impl App {
    pub fn new(cfg: Config) -> Result<Shared, String> {
        let (server_tls, client_tls) =
            crate::tls::configs(&cfg.cert, &cfg.key).map_err(|e| format!("TLS setup: {e}"))?;
        let mut state = State::default();
        for (id, dev) in config::load_trusted(&cfg.dir) {
            let Some(cert) = unhex(&dev.cert) else {
                continue;
            };
            let mut d = Device::new(dev.name, dev.kind, Some(cert));
            d.addrs = dev
                .addresses
                .iter()
                .filter_map(|a| a.parse().ok())
                .take(MAX_ADDRS)
                .collect();
            state.devices.insert(id, d);
        }
        Ok(Arc::new(App {
            server_tls,
            client_tls,
            tcp_port: AtomicU16::new(0),
            desktop: Desktop::new(cfg.desktop),
            bt_kick: tokio::sync::Notify::new(),
            qr_tokens: Mutex::new(Vec::new()),
            redial_kick: tokio::sync::Notify::new(),
            state: Mutex::new(state),
            cfg,
        }))
    }

    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn identity_packet(&self) -> Packet {
        let port = self.tcp_port.load(Ordering::Relaxed);
        let mut id = self.cfg.identity((port != 0).then_some(port));
        id.addresses = crate::discovery::local_ips()
            .iter()
            .map(|ip| ip.to_string())
            .collect();
        id.to_packet()
    }

    /// True when the device has a link that a new link over `t` would not replace.
    pub fn has_link_better_than(&self, id: &str, t: Transport) -> bool {
        self.lock()
            .devices
            .get(id)
            .and_then(|d| d.link.as_ref())
            .is_some_and(|l| !replaces(t, l.transport))
    }

    pub fn transport(&self, id: &str) -> Option<Transport> {
        self.lock()
            .devices
            .get(id)
            .and_then(|d| d.link.as_ref())
            .map(|l| l.transport)
    }

    /// Paired devices with no link at the moment.
    pub fn paired_offline(&self) -> usize {
        self.lock()
            .devices
            .values()
            .filter(|d| d.trusted_cert.is_some() && d.link.is_none())
            .count()
    }

    /// Marks an outgoing connection attempt; false if one is already running
    /// or the device is connected over the network.
    pub fn begin_connect(&self, id: &str) -> bool {
        let mut st = self.lock();
        // A Bluetooth link does not stop us from trying the network.
        if st
            .devices
            .get(id)
            .and_then(|d| d.link.as_ref())
            .is_some_and(|l| l.transport != Transport::Bluetooth)
        {
            return false;
        }
        st.connecting.insert(id.to_owned())
    }

    pub fn end_connect(&self, id: &str) {
        self.lock().connecting.remove(id);
    }

    /// Registers a new link after the TLS handshake and identity exchange.
    pub fn attach(
        &self,
        peer: &Identity,
        transport: Transport,
        cert: Vec<u8>,
    ) -> Result<(u64, mpsc::Receiver<Packet>), String> {
        let mut st = self.lock();
        st.next_gen += 1;
        let link_gen = st.next_gen;
        let dev = st.devices.entry(peer.device_id.clone()).or_insert_with(|| {
            Device::new(peer.device_name.clone(), peer.device_type.clone(), None)
        });
        if let Some(old) = &dev.link
            && !replaces(transport, old.transport)
        {
            return Err("already connected".into());
        }
        if let Some(pinned) = &dev.trusted_cert
            && *pinned != cert
        {
            return Err("certificate does not match the paired one; refusing (unpair and pair again if the phone was reset)".into());
        }
        if let Some(old) = &dev.link {
            // Dropping the old handle closes its queue, which ends that link.
            info!(
                "{}: switching from {} to {transport}",
                dev.name, old.transport
            );
        }
        let renamed = dev.name != peer.device_name || dev.kind != peer.device_type;
        dev.name = peer.device_name.clone();
        dev.kind = peer.device_type.clone();
        let learned = peer.tcp_port.is_some_and(|port| {
            // Where we reached it now first, then the addresses it says it has
            // (such as its Tailscale one), for when it is away from this network.
            let seen = match transport {
                Transport::Lan(a) => Some(a.ip()),
                Transport::Bluetooth => None,
            };
            let told = peer.addresses.iter().filter_map(|a| a.parse().ok());
            let mut fresh: Vec<SocketAddr> = Vec::new();
            for ip in seen.into_iter().chain(told.filter(|ip| redialable(*ip))) {
                let addr = SocketAddr::new(ip, port);
                if !fresh.contains(&addr) {
                    fresh.push(addr);
                }
            }
            // Keep older addresses too (a home and a work network), newest first.
            for a in &dev.addrs {
                if !fresh.contains(a) {
                    fresh.push(*a);
                }
            }
            fresh.truncate(MAX_ADDRS);
            let changed = fresh != dev.addrs;
            dev.addrs = fresh;
            changed
        });
        if renamed || learned {
            self.save(&peer.device_id, dev);
        }
        let (tx, rx) = mpsc::channel(LINK_QUEUE);
        if dev.trusted_cert.is_some() {
            let _ = tx.try_send(Self::notification_request());
            let _ = tx.try_send(Packet::new(kind::SMS_REQUEST_CONVERSATIONS, &json!({})));
        }
        dev.link = Some(LinkHandle {
            link_gen,
            transport,
            cert,
            tx,
        });
        Ok((link_gen, rx))
    }

    pub fn detach(&self, id: &str, link_gen: u64) {
        let mut st = self.lock();
        if let Some(dev) = st.devices.get_mut(id)
            && dev.link.as_ref().is_some_and(|l| l.link_gen == link_gen)
        {
            dev.link = None;
            dev.pair = PairState::Idle;
            dev.battery = None;
            dev.notifications.clear();
            dev.call = None;
            info!("{} ({id}) disconnected", dev.name);
            self.bt_kick.notify_one();
            self.redial_kick.notify_one();
        }
        // Forget unpaired devices once they leave.
        if st
            .devices
            .get(id)
            .is_some_and(|d| d.link.is_none() && d.trusted_cert.is_none())
        {
            st.devices.remove(id);
        }
    }

    fn send_locked(dev: &Device, pkt: Packet) -> Result<(), String> {
        let link = dev.link.as_ref().ok_or("device is not connected")?;
        link.tx
            .try_send(pkt)
            .map_err(|_| "link is busy, try again".to_string())
    }

    fn notification_request() -> Packet {
        Packet::new(
            kind::NOTIFICATION_REQUEST,
            &NotificationRequest {
                request: Some(true),
                cancel: None,
            },
        )
    }

    /// Sends a packet to a paired, connected device; returns the link's
    /// certificate (file transfers check it).
    pub fn send(&self, id: &str, pkt: Packet) -> Result<Vec<u8>, String> {
        self.with_device(id, |dev| {
            if dev.trusted_cert.is_none() {
                return Err("not paired".into());
            }
            let cert = dev.link.as_ref().map(|l| l.cert.clone());
            Self::send_locked(dev, pkt)?;
            cert.ok_or_else(|| "device is not connected".into())
        })
    }

    /// Records a finished download.
    pub fn record_received(&self, id: &str, item: String) {
        if let Some(dev) = self.lock().devices.get_mut(id) {
            dev.remember(item);
        }
    }

    fn trust(&self, id: &str, dev: &mut Device) {
        let Some(link) = &dev.link else { return };
        dev.trusted_cert = Some(link.cert.clone());
        dev.pair = PairState::Idle;
        self.save(id, dev);
        info!("paired with {} ({id})", dev.name);
        let _ = Self::send_locked(dev, Self::notification_request());
    }

    /// Writes a paired device's record (name, certificate, addresses).
    fn save(&self, id: &str, dev: &Device) {
        let Some(cert) = &dev.trusted_cert else {
            return;
        };
        let td = TrustedDevice {
            name: dev.name.clone(),
            kind: dev.kind.clone(),
            cert: hex(cert),
            addresses: dev.addrs.iter().map(|a| a.to_string()).collect(),
        };
        if let Err(e) = config::save_trusted(&self.cfg.dir, id, &td) {
            warn!("could not save pairing for {id}: {e}");
        }
    }

    /// Paired devices with no link, and the addresses they were last reached at.
    pub fn offline_with_addresses(&self) -> Vec<(String, Vec<SocketAddr>)> {
        self.lock()
            .devices
            .iter()
            .filter(|(_, d)| d.trusted_cert.is_some() && d.link.is_none() && !d.addrs.is_empty())
            .map(|(id, d)| (id.clone(), d.addrs.clone()))
            .collect()
    }

    fn untrust(&self, id: &str, dev: &mut Device) {
        dev.trusted_cert = None;
        dev.pair = PairState::Idle;
        config::remove_trusted(&self.cfg.dir, id);
        info!("unpaired from {} ({id})", dev.name);
    }

    /// Handles one packet received on a link.
    pub fn handle_packet(&self, id: &str, pkt: Packet) -> Vec<Effect> {
        let mut st = self.lock();
        let Some(dev) = st.devices.get_mut(id) else {
            return vec![];
        };
        if pkt.kind == kind::PAIR {
            match pkt.body_as::<Pair>() {
                Ok(p) => self.handle_pair(id, dev, p),
                Err(e) => debug!("bad pair packet from {id}: {e}"),
            }
            return vec![];
        }
        if dev.trusted_cert.is_none() {
            debug!("ignoring {} from unpaired {id}", pkt.kind);
            return vec![];
        }
        let mut effects = vec![];
        match pkt.kind.as_str() {
            kind::PING => {
                let msg = pkt
                    .body_as::<Ping>()
                    .ok()
                    .and_then(|p| p.message)
                    .unwrap_or_else(|| "Ping!".into());
                let msg = duolink_proto::sanitize_name(&msg);
                info!("ping from {}: {msg}", dev.name);
                dev.last_ping = Some(msg);
            }
            kind::BATTERY => match pkt.body_as::<Battery>() {
                Ok(b) => dev.battery = Some(b),
                Err(e) => debug!("bad battery packet from {id}: {e}"),
            },
            kind::NOTIFICATION => match pkt.body_as::<Notification>() {
                Ok(mut n) => {
                    dev.notifications.retain(|old| old.id != n.id);
                    if n.is_cancel {
                        effects.push(Effect::Withdraw {
                            device: id.to_owned(),
                            notif: n.id,
                        });
                    } else {
                        n.app_name = duolink_proto::sanitize_name(&n.app_name);
                        if dev.notifications.len() >= KEEP {
                            dev.notifications.remove(0);
                        }
                        dev.notifications.push(n.clone());
                        effects.push(Effect::Notify {
                            device: id.to_owned(),
                            device_name: dev.name.clone(),
                            n,
                        });
                    }
                }
                Err(e) => debug!("bad notification from {id}: {e}"),
            },
            kind::CLIPBOARD | kind::CLIPBOARD_CONNECT => match pkt.body_as::<Clipboard>() {
                Ok(c) if c.content.len() <= MAX_TEXT_BYTES && !c.content.is_empty() => {
                    // On connect the phone sends its clipboard with a timestamp;
                    // 0 means it has nothing worth syncing.
                    if pkt.kind == kind::CLIPBOARD_CONNECT && c.timestamp.unwrap_or(0) == 0 {
                        return effects;
                    }
                    if dev.clipboard.as_deref() != Some(c.content.as_str()) {
                        dev.clipboard = Some(c.content.clone());
                        effects.push(Effect::Clipboard(c.content));
                    }
                }
                Ok(_) => debug!("ignoring empty or oversized clipboard from {id}"),
                Err(e) => debug!("bad clipboard packet from {id}: {e}"),
            },
            kind::SHARE_REQUEST => match pkt.body_as::<Share>() {
                Ok(s) => {
                    if let (Some(name), Some(port), Some(size), Some(link)) =
                        (&s.filename, pkt.payload_port(), pkt.payload_size, &dev.link)
                    {
                        let Some(ip) = link.transport.ip() else {
                            warn!("{}: {name} not received: {FILES_NEED_WIFI}", dev.name);
                            return effects;
                        };
                        effects.push(Effect::Download {
                            device: id.to_owned(),
                            device_name: dev.name.clone(),
                            ip,
                            port,
                            size: size.max(0) as u64,
                            name: name.clone(),
                            cert: link.cert.clone(),
                        });
                    } else if let Some(url) = s.url.filter(|u| u.len() <= 8192) {
                        if url.starts_with("http://") || url.starts_with("https://") {
                            dev.remember(url.clone());
                            effects.push(Effect::Link {
                                device_name: dev.name.clone(),
                                url,
                            });
                        } else {
                            debug!("ignoring non-web link from {id}");
                        }
                    } else if let Some(text) = s.text.filter(|t| t.len() <= MAX_TEXT_BYTES) {
                        dev.remember(text.clone());
                        effects.push(Effect::Text {
                            device_name: dev.name.clone(),
                            text,
                        });
                    }
                }
                Err(e) => debug!("bad share packet from {id}: {e}"),
            },
            kind::TELEPHONY => match pkt.body_as::<Telephony>() {
                Ok(mut t) => {
                    t.phone_number = duolink_proto::sanitize_name(&t.phone_number);
                    t.contact_name = duolink_proto::sanitize_name(&t.contact_name);
                    let ringing_before = dev.call.as_ref().is_some_and(|c| c.event == "ringing");
                    match (t.event.as_str(), t.is_cancel) {
                        ("ringing", false) => {
                            dev.call = Some(t.clone());
                            effects.push(Effect::Call {
                                device: id.to_owned(),
                                device_name: dev.name.clone(),
                                t,
                            });
                        }
                        ("talking", false) => dev.call = Some(t),
                        ("missedCall", _) => {
                            dev.call = None;
                            effects.push(Effect::Call {
                                device: id.to_owned(),
                                device_name: dev.name.clone(),
                                t,
                            });
                        }
                        _ => dev.call = None,
                    }
                    // Android reports a ring twice (the second time with the number):
                    // replace the first notification instead of stacking a second one.
                    if ringing_before {
                        effects.insert(
                            0,
                            Effect::Withdraw {
                                device: id.to_owned(),
                                notif: CALL_NOTIFICATION.into(),
                            },
                        );
                    }
                }
                Err(e) => debug!("bad telephony packet from {id}: {e}"),
            },
            kind::SMS_MESSAGES => match pkt.body_as::<SmsMessages>() {
                Ok(m) => {
                    for mut msg in m.messages {
                        if msg.body.len() > MAX_TEXT_BYTES {
                            continue;
                        }
                        for a in &mut msg.addresses {
                            a.address = duolink_proto::sanitize_name(&a.address);
                            a.name = a.name.as_deref().map(duolink_proto::sanitize_name);
                        }
                        if !dev.sms.contains_key(&msg.thread_id) && dev.sms.len() >= SMS_THREADS {
                            continue;
                        }
                        let thread = dev.sms.entry(msg.thread_id).or_default();
                        match thread.iter_mut().find(|old| old.id == msg.id) {
                            Some(old) => *old = msg,
                            None => thread.push(msg),
                        }
                        thread.sort_by_key(|m| (m.date, m.id));
                        if thread.len() > SMS_PER_THREAD {
                            thread.drain(..thread.len() - SMS_PER_THREAD);
                        }
                    }
                }
                Err(e) => debug!("bad sms packet from {id}: {e}"),
            },
            kind::IDENTITY => {}
            other => debug!("unsupported packet {other} from {id}"),
        }
        effects
    }

    fn handle_pair(&self, id: &str, dev: &mut Device, p: Pair) {
        if !p.pair {
            if dev.trusted_cert.is_some() {
                self.untrust(id, dev);
            } else if dev.pair != PairState::Idle {
                info!("{} declined or cancelled pairing", dev.name);
                dev.pair = PairState::Idle;
            }
            return;
        }
        if dev.trusted_cert.is_some() {
            // Peer lost its pairing but we still trust it: confirm again.
            let _ = Self::send_locked(
                dev,
                Packet::new(
                    kind::PAIR,
                    &Pair {
                        pair: true,
                        timestamp: None,
                        token: None,
                    },
                ),
            );
            return;
        }
        if let Some(token) = &p.token
            && self.take_qr_token(token)
        {
            // The phone scanned our QR code (and checked our certificate against it).
            info!("{} paired by QR code", dev.name);
            let _ = Self::send_locked(
                dev,
                Packet::new(
                    kind::PAIR,
                    &Pair {
                        pair: true,
                        timestamp: None,
                        token: None,
                    },
                ),
            );
            self.trust(id, dev);
            return;
        }
        match dev.pair {
            PairState::Requested { at, .. } if at.elapsed() < PAIR_TIMEOUT => self.trust(id, dev),
            _ => {
                let ts = p.timestamp.unwrap_or_else(now_secs);
                dev.pair = PairState::Incoming { ts };
                let code = self.code(dev).unwrap_or_default();
                info!(
                    "pairing request from {} ({id}), code {code}; run `duolink accept {id}` if it matches",
                    dev.name
                );
            }
        }
    }

    /// Uses up a QR token if it is one we issued in the last [`QR_TTL`].
    fn take_qr_token(&self, token: &str) -> bool {
        let mut tokens = self.qr_tokens.lock().unwrap_or_else(|p| p.into_inner());
        tokens.retain(|(_, made)| made.elapsed() < QR_TTL);
        let before = tokens.len();
        // Compare every entry in full so timing says nothing about near misses.
        tokens.retain(|(t, _)| !constant_eq(t.as_bytes(), token.as_bytes()));
        tokens.len() != before
    }

    /// A pairing link for the window to show as a QR code:
    /// `duolink://pair?id=…&name=…&fp=…&token=…&addr=ip:port`.
    pub fn cmd_qr(&self) -> Result<Value, String> {
        let token = uuid::Uuid::new_v4().simple().to_string();
        {
            let mut tokens = self.qr_tokens.lock().unwrap_or_else(|p| p.into_inner());
            tokens.retain(|(_, made)| made.elapsed() < QR_TTL);
            tokens.truncate(4);
            tokens.push((token.clone(), Instant::now()));
        }
        let fp = hex(ring::digest::digest(&ring::digest::SHA256, &self.cfg.cert).as_ref());
        let port = self.tcp_port.load(Ordering::Relaxed);
        let mut uri = format!(
            "duolink://pair?v=1&id={}&name={}&fp={fp}&token={token}",
            self.cfg.device_id,
            percent(&self.cfg.device_name)
        );
        let addrs = crate::discovery::local_ips();
        if !addrs.is_empty() {
            let list: Vec<String> = addrs.iter().map(|ip| format!("{ip}:{port}")).collect();
            uri.push_str("&addr=");
            uri.push_str(&percent(&list.join(",")));
        }
        Ok(json!({ "uri": uri, "seconds": QR_TTL.as_secs() }))
    }

    fn code(&self, dev: &Device) -> Option<String> {
        let ts = match dev.pair {
            PairState::Requested { ts, .. } | PairState::Incoming { ts } => ts,
            PairState::Idle => return None,
        };
        let theirs = spki_from_cert(&dev.link.as_ref()?.cert)?;
        Some(verification_key(&self.cfg.spki, theirs, Some(ts)))
    }

    // ---- commands from the control socket ----

    fn with_device<T>(
        &self,
        id: &str,
        f: impl FnOnce(&mut Device) -> Result<T, String>,
    ) -> Result<T, String> {
        let mut st = self.lock();
        let dev = st.devices.get_mut(id).ok_or("unknown device")?;
        f(dev)
    }

    pub fn cmd_pair(&self, id: &str) -> Result<Value, String> {
        self.with_device(id, |dev| {
            if dev.trusted_cert.is_some() {
                return Err("already paired".into());
            }
            if let PairState::Incoming { .. } = dev.pair {
                return Err("this device asked to pair with us; use `accept`".into());
            }
            let ts = now_secs();
            Self::send_locked(
                dev,
                Packet::new(
                    kind::PAIR,
                    &Pair {
                        pair: true,
                        timestamp: Some(ts),
                        token: None,
                    },
                ),
            )?;
            dev.pair = PairState::Requested {
                ts,
                at: Instant::now(),
            };
            let code = self.code(dev).unwrap_or_default();
            info!("asked {} to pair, code {code}", dev.name);
            Ok(json!({ "code": code }))
        })
    }

    pub fn cmd_accept(&self, id: &str) -> Result<Value, String> {
        self.with_device(id, |dev| {
            let PairState::Incoming { .. } = dev.pair else {
                return Err("no pairing request from this device".into());
            };
            Self::send_locked(
                dev,
                Packet::new(
                    kind::PAIR,
                    &Pair {
                        pair: true,
                        timestamp: None,
                        token: None,
                    },
                ),
            )?;
            self.trust(id, dev);
            Ok(Value::Null)
        })
    }

    pub fn cmd_reject(&self, id: &str) -> Result<Value, String> {
        self.with_device(id, |dev| {
            if dev.pair == PairState::Idle {
                return Err("no pairing in progress".into());
            }
            let _ = Self::send_locked(
                dev,
                Packet::new(
                    kind::PAIR,
                    &Pair {
                        pair: false,
                        timestamp: None,
                        token: None,
                    },
                ),
            );
            dev.pair = PairState::Idle;
            Ok(Value::Null)
        })
    }

    pub fn cmd_unpair(&self, id: &str) -> Result<Value, String> {
        self.with_device(id, |dev| {
            if dev.trusted_cert.is_none() {
                return Err("not paired".into());
            }
            let _ = Self::send_locked(
                dev,
                Packet::new(
                    kind::PAIR,
                    &Pair {
                        pair: false,
                        timestamp: None,
                        token: None,
                    },
                ),
            );
            self.untrust(id, dev);
            Ok(Value::Null)
        })
    }

    pub fn cmd_ping(&self, id: &str, message: Option<String>) -> Result<Value, String> {
        self.with_device(id, |dev| {
            if dev.trusted_cert.is_none() {
                return Err("not paired".into());
            }
            Self::send_locked(dev, Packet::new(kind::PING, &Ping { message }))?;
            Ok(Value::Null)
        })
    }

    pub fn cmd_dismiss(&self, id: &str, notif: &str) -> Result<Value, String> {
        let req = NotificationRequest {
            request: None,
            cancel: Some(notif.to_owned()),
        };
        self.send(id, Packet::new(kind::NOTIFICATION_REQUEST, &req))?;
        if let Some(dev) = self.lock().devices.get_mut(id) {
            dev.notifications.retain(|n| n.id != notif);
        }
        Ok(Value::Null)
    }

    pub fn cmd_mute(&self, id: &str) -> Result<Value, String> {
        self.send(id, Packet::new(kind::TELEPHONY_MUTE, &json!({})))?;
        Ok(Value::Null)
    }

    /// The latest message of each SMS thread, newest thread first. With
    /// `refresh`, also asks the phone for an up-to-date list.
    pub fn cmd_conversations(&self, id: &str, refresh: bool) -> Result<Value, String> {
        if refresh {
            self.send(id, Packet::new(kind::SMS_REQUEST_CONVERSATIONS, &json!({})))?;
        }
        let st = self.lock();
        let dev = st.devices.get(id).ok_or("unknown device")?;
        let mut list: Vec<Value> = dev
            .sms
            .iter()
            .filter_map(|(thread, msgs)| {
                let last = msgs.last()?;
                let unread = msgs
                    .iter()
                    .filter(|m| m.kind == duolink_proto::SMS_INBOX && m.read == 0)
                    .count();
                Some(json!({
                    "thread": thread,
                    "addresses": thread_addresses(msgs),
                    "last": last,
                    "unread": unread,
                }))
            })
            .collect();
        list.sort_by_key(|c| std::cmp::Reverse(c["last"]["date"].as_i64().unwrap_or(0)));
        Ok(Value::Array(list))
    }

    /// Messages of one SMS thread, oldest first. With `refresh`, also asks the
    /// phone for its latest messages in that thread.
    pub fn cmd_conversation(&self, id: &str, thread: i64, refresh: bool) -> Result<Value, String> {
        if refresh {
            let req = SmsConversationRequest {
                thread_id: thread,
                number_to_request: Some(SMS_PAGE),
            };
            self.send(id, Packet::new(kind::SMS_REQUEST_CONVERSATION, &req))?;
        }
        let st = self.lock();
        let dev = st.devices.get(id).ok_or("unknown device")?;
        let msgs = dev.sms.get(&thread).cloned().unwrap_or_default();
        Ok(json!({ "thread": thread, "addresses": thread_addresses(&msgs), "messages": msgs }))
    }

    /// Sends a text from the phone, to `to` (phone numbers) or to an existing thread.
    pub fn cmd_sms(
        &self,
        id: &str,
        to: Vec<String>,
        thread: Option<i64>,
        message: String,
    ) -> Result<Value, String> {
        if message.trim().is_empty() {
            return Err("message is empty".into());
        }
        if message.len() > 10_000 {
            return Err("message is too long".into());
        }
        let addresses: Vec<SmsAddress> = if let Some(t) = thread {
            let st = self.lock();
            let dev = st.devices.get(id).ok_or("unknown device")?;
            let msgs = dev.sms.get(&t).ok_or("unknown conversation")?;
            thread_addresses(msgs)
        } else {
            to.into_iter()
                .map(|a| a.trim().to_owned())
                .filter(|a| !a.is_empty())
                .map(|address| SmsAddress {
                    address,
                    name: None,
                })
                .collect()
        };
        if addresses.is_empty() {
            return Err("no recipient".into());
        }
        if addresses.iter().any(|a| !is_phone_address(&a.address)) {
            return Err("recipients must be phone numbers".into());
        }
        let req = SmsSend {
            addresses: addresses
                .into_iter()
                .map(|a| SmsAddress {
                    address: a.address,
                    name: None,
                })
                .collect(),
            message_body: message,
            version: 2,
        };
        self.send(id, Packet::new(kind::SMS_REQUEST, &req))?;
        Ok(Value::Null)
    }

    pub fn cmd_reply(&self, id: &str, notif: &str, message: String) -> Result<Value, String> {
        let reply_id = {
            let st = self.lock();
            let dev = st.devices.get(id).ok_or("unknown device")?;
            let n = dev
                .notifications
                .iter()
                .find(|n| n.id == notif)
                .ok_or("no such notification")?;
            n.request_reply_id
                .clone()
                .ok_or("this notification cannot be replied to")?
        };
        let reply = NotificationReply {
            request_reply_id: reply_id,
            message,
        };
        self.send(id, Packet::new(kind::NOTIFICATION_REPLY, &reply))?;
        Ok(Value::Null)
    }

    pub fn cmd_notifications(&self, id: &str) -> Result<Value, String> {
        let st = self.lock();
        let dev = st.devices.get(id).ok_or("unknown device")?;
        serde_json::to_value(&dev.notifications).map_err(|e| e.to_string())
    }

    pub fn cmd_clipboard(&self, id: &str, content: String) -> Result<Value, String> {
        if content.is_empty() || content.len() > MAX_TEXT_BYTES {
            return Err("clipboard text is empty or too large".into());
        }
        let pkt = Packet::new(
            kind::CLIPBOARD,
            &Clipboard {
                content,
                timestamp: None,
            },
        );
        self.send(id, pkt)?;
        Ok(Value::Null)
    }

    pub fn cmd_share_url(&self, id: &str, url: String) -> Result<Value, String> {
        let share = Share {
            url: Some(url),
            ..Default::default()
        };
        self.send(id, Packet::new(kind::SHARE_REQUEST, &share))?;
        Ok(Value::Null)
    }

    pub fn cmd_share_text(&self, id: &str, text: String) -> Result<Value, String> {
        let share = Share {
            text: Some(text),
            ..Default::default()
        };
        self.send(id, Packet::new(kind::SHARE_REQUEST, &share))?;
        Ok(Value::Null)
    }

    /// Testing aid, only with `--allow-raw`: sends any packet as is.
    pub fn cmd_raw(&self, id: &str, packet: Value) -> Result<Value, String> {
        if !self.cfg.allow_raw {
            return Err("raw packets are disabled".into());
        }
        let pkt: Packet = serde_json::from_value(packet).map_err(|e| e.to_string())?;
        // Tests only: may also send to unpaired devices (pairing packets).
        self.with_device(id, |dev| Self::send_locked(dev, pkt))?;
        Ok(Value::Null)
    }

    pub fn cmd_devices(&self) -> Value {
        let st = self.lock();
        let mut list: Vec<Value> = st
            .devices
            .iter()
            .map(|(id, d)| {
                let pairing = match d.pair {
                    PairState::Idle => None,
                    PairState::Requested { at, .. } if at.elapsed() >= PAIR_TIMEOUT => None,
                    PairState::Requested { .. } => Some("requested"),
                    PairState::Incoming { .. } => Some("incoming"),
                };
                json!({
                    "id": id,
                    "name": d.name,
                    "type": d.kind,
                    "paired": d.trusted_cert.is_some(),
                    "connected": d.link.is_some(),
                    "address": d.link.as_ref().map(|l| l.transport.to_string()),
                    "addresses": d.addrs.iter().map(|a| a.to_string()).collect::<Vec<_>>(),
                    "transport": d.link.as_ref().map(|l| match l.transport {
                        Transport::Lan(_) => "lan",
                        Transport::Bluetooth => "bluetooth",
                    }),
                    "pairing": pairing,
                    "code": pairing.and_then(|_| self.code(d)),
                    "battery": d.battery.as_ref().map(|b| json!({"charge": b.current_charge, "charging": b.is_charging})),
                    "lastPing": d.last_ping,
                    "notifications": d.notifications.len(),
                    "clipboard": d.clipboard,
                    "received": d.received,
                    "call": d.call.as_ref().map(|c| json!({"event": c.event, "number": c.phone_number, "name": c.contact_name})),
                    "smsThreads": d.sms.len(),
                })
            })
            .collect();
        list.sort_by(|a, b| a["name"].as_str().cmp(&b["name"].as_str()));
        json!({ "self": { "id": self.cfg.device_id, "name": self.cfg.device_name }, "devices": list })
    }
}

/// A LAN link replaces a Bluetooth one (faster, carries files); otherwise the first link stays.
fn replaces(new: Transport, old: Transport) -> bool {
    matches!((new, old), (Transport::Lan(_), Transport::Bluetooth))
}

/// How many addresses to remember per device.
const MAX_ADDRS: usize = 6;

/// Addresses a device may ask us to redial: private networks and Tailscale's
/// range only, so a paired device cannot point the daemon at public hosts.
fn redialable(ip: std::net::IpAddr) -> bool {
    use std::net::IpAddr;
    match ip {
        IpAddr::V4(v) => {
            let o = v.octets();
            v.is_private() || (o[0] == 100 && (o[1] & 0xc0) == 64)
        }
        // Unique local addresses, which is where Tailscale's IPv6 lives (fd7a:115c:a1e0::/48).
        IpAddr::V6(v) => (v.segments()[0] & 0xfe00) == 0xfc00,
    }
}

/// The desktop notification that stands for the phone's ringing call.
pub const CALL_NOTIFICATION: &str = "duolink:call";

/// Everyone in a thread (other than the phone itself), with the best name seen.
fn thread_addresses(msgs: &[SmsMessage]) -> Vec<SmsAddress> {
    let mut out: Vec<SmsAddress> = Vec::new();
    for m in msgs.iter().rev() {
        for a in &m.addresses {
            match out.iter_mut().find(|o| o.address == a.address) {
                Some(o) if o.name.is_none() => o.name = a.name.clone(),
                Some(_) => {}
                None => out.push(a.clone()),
            }
        }
    }
    out
}

/// Digits with the usual separators, or a short alphanumeric sender is not
/// something we can text; only phone numbers are accepted as recipients.
fn is_phone_address(a: &str) -> bool {
    let digits = a.chars().filter(|c| c.is_ascii_digit()).count();
    (3..=20).contains(&digits)
        && a.chars()
            .all(|c| c.is_ascii_digit() || " +-().".contains(c))
}

/// How long a pairing QR code stays valid.
const QR_TTL: Duration = Duration::from_secs(300);

fn constant_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

/// Percent-encodes everything but unreserved URI characters.
fn percent(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

#[cfg(test)]
mod redial_tests {
    use super::redialable;

    #[test]
    fn only_private_and_tailscale_addresses_are_redialed() {
        for ok in [
            "192.168.1.5",
            "10.0.0.2",
            "172.20.1.1",
            "100.101.102.103",
            "fd7a:115c:a1e0::1",
        ] {
            assert!(redialable(ok.parse().unwrap()), "{ok}");
        }
        for no in ["8.8.8.8", "100.128.0.1", "127.0.0.1", "2001:db8::1", "::1"] {
            assert!(!redialable(no.parse().unwrap()), "{no}");
        }
    }
}
