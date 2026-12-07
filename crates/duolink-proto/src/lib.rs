//! Wire format for Duolink.
//!
//! Duolink speaks the KDE Connect protocol (version 8): newline-terminated JSON
//! packets, exchanged over TLS after a plaintext identity handshake. This crate
//! holds only data types and pure functions, with no I/O, so it can be shared
//! by the daemon, the CLI and tests.

use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::time::{SystemTime, UNIX_EPOCH};

pub const PROTOCOL_VERSION: u32 = 8;
pub const UDP_PORT: u16 = 1716;
pub const TCP_PORT_MIN: u16 = 1716;
pub const TCP_PORT_MAX: u16 = 1764;
/// Largest identity packet accepted before TLS is up.
pub const MAX_IDENTITY_SIZE: usize = 8 * 1024;
/// Largest packet accepted on an established link.
pub const MAX_PACKET_SIZE: usize = 4 * 1024 * 1024;
/// Longest device name we keep.
pub const MAX_NAME_CHARS: usize = 32;

/// Packet type strings.
pub mod kind {
    pub const IDENTITY: &str = "kdeconnect.identity";
    pub const PAIR: &str = "kdeconnect.pair";
    pub const PING: &str = "kdeconnect.ping";
    pub const BATTERY: &str = "kdeconnect.battery";
    pub const NOTIFICATION: &str = "kdeconnect.notification";
    pub const NOTIFICATION_REQUEST: &str = "kdeconnect.notification.request";
    pub const NOTIFICATION_REPLY: &str = "kdeconnect.notification.reply";
    pub const NOTIFICATION_ACTION: &str = "kdeconnect.notification.action";
    pub const CLIPBOARD: &str = "kdeconnect.clipboard";
    pub const CLIPBOARD_CONNECT: &str = "kdeconnect.clipboard.connect";
    pub const SHARE_REQUEST: &str = "kdeconnect.share.request";
    pub const TELEPHONY: &str = "kdeconnect.telephony";
    pub const TELEPHONY_MUTE: &str = "kdeconnect.telephony.request_mute";
    pub const SMS_MESSAGES: &str = "kdeconnect.sms.messages";
    pub const SMS_REQUEST: &str = "kdeconnect.sms.request";
    pub const SMS_REQUEST_CONVERSATIONS: &str = "kdeconnect.sms.request_conversations";
    pub const SMS_REQUEST_CONVERSATION: &str = "kdeconnect.sms.request_conversation";
}

/// Ports used for payload (file) transfers.
pub const PAYLOAD_PORT_MIN: u16 = 1739;
pub const PAYLOAD_PORT_MAX: u16 = 1764;
/// Longest clipboard or shared text accepted.
pub const MAX_TEXT_BYTES: usize = 1024 * 1024;

#[derive(Debug)]
pub enum Error {
    Json(serde_json::Error),
    WrongType { expected: &'static str, got: String },
    Invalid(&'static str),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::Json(e) => write!(f, "malformed packet: {e}"),
            Error::WrongType { expected, got } => write!(f, "expected {expected}, got {got}"),
            Error::Invalid(what) => write!(f, "invalid packet: {what}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<serde_json::Error> for Error {
    fn from(e: serde_json::Error) -> Self {
        Error::Json(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Packet {
    pub id: i64,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub body: Map<String, Value>,
    #[serde(
        rename = "payloadSize",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub payload_size: Option<i64>,
    #[serde(
        rename = "payloadTransferInfo",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub payload_transfer_info: Option<Map<String, Value>>,
}

fn now_millis() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

/// Seconds since the Unix epoch, used for pairing timestamps.
pub fn now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl Packet {
    /// Builds a packet from any serializable body. A body that does not
    /// serialize to a JSON object becomes an empty body.
    pub fn new<B: Serialize>(kind: &str, body: &B) -> Self {
        let body = match serde_json::to_value(body) {
            Ok(Value::Object(map)) => map,
            _ => Map::new(),
        };
        Packet {
            id: now_millis(),
            kind: kind.to_owned(),
            body,
            payload_size: None,
            payload_transfer_info: None,
        }
    }

    /// Serializes to one line, newline included.
    pub fn to_line(&self) -> Vec<u8> {
        let mut out = serde_json::to_vec(self).expect("packet serializes");
        out.push(b'\n');
        out
    }

    /// Parses one line (with or without the trailing newline).
    pub fn from_line(line: &[u8]) -> Result<Self> {
        Ok(serde_json::from_slice(line)?)
    }

    pub fn body_as<T: DeserializeOwned>(&self) -> Result<T> {
        Ok(serde_json::from_value(Value::Object(self.body.clone()))?)
    }

    /// Parses the body as `T` after checking the packet type.
    pub fn expect<T: DeserializeOwned>(&self, kind: &'static str) -> Result<T> {
        if self.kind != kind {
            return Err(Error::WrongType {
                expected: kind,
                got: self.kind.clone(),
            });
        }
        self.body_as()
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Identity {
    pub device_id: String,
    pub device_name: String,
    pub device_type: String,
    pub protocol_version: u32,
    #[serde(default)]
    pub incoming_capabilities: Vec<String>,
    #[serde(default)]
    pub outgoing_capabilities: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tcp_port: Option<u16>,
    /// Duolink extension: the sender's own IP addresses (Wi-Fi, Tailscale),
    /// so a paired device can redial it when it is not on the same network.
    /// Other KDE Connect clients ignore it.
    #[serde(
        rename = "duolinkAddresses",
        default,
        skip_serializing_if = "Vec::is_empty"
    )]
    pub addresses: Vec<String>,
}

impl Identity {
    /// Parses and validates an identity packet received from the network.
    pub fn from_packet(packet: &Packet) -> Result<Self> {
        let mut id: Identity = packet.expect(kind::IDENTITY)?;
        if !is_valid_device_id(&id.device_id) {
            return Err(Error::Invalid("device id"));
        }
        id.device_name = sanitize_name(&id.device_name);
        if id.device_name.is_empty() {
            return Err(Error::Invalid("device name"));
        }
        if !matches!(
            id.device_type.as_str(),
            "desktop" | "laptop" | "phone" | "tablet" | "tv"
        ) {
            id.device_type = "desktop".into();
        }
        id.addresses.truncate(8);
        Ok(id)
    }

    pub fn to_packet(&self) -> Packet {
        Packet::new(kind::IDENTITY, self)
    }
}

/// Device ids end up in file names and log lines, so only a safe alphabet is
/// accepted. KDE Connect v8 ids are 32 to 38 characters of `[A-Za-z0-9_]`;
/// older peers used shorter hex ids, so the range is wider here.
pub fn is_valid_device_id(id: &str) -> bool {
    (8..=64).contains(&id.len())
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// Removes control and markup characters and shortens a peer-supplied name.
pub fn sanitize_name(name: &str) -> String {
    name.chars()
        .filter(|c| !c.is_control() && !matches!(c, '"' | '\'' | '<' | '>' | '&' | '\\'))
        .take(MAX_NAME_CHARS)
        .collect::<String>()
        .trim()
        .to_owned()
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Pair {
    pub pair: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u64>,
    /// Duolink extension: the one-time token from a scanned pairing QR code.
    /// It proves the phone saw this computer's screen, so no code check is needed.
    #[serde(
        rename = "duolinkToken",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub token: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Ping {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Battery {
    pub current_charge: i32,
    pub is_charging: bool,
    #[serde(default)]
    pub threshold_event: i32,
}

/// A notification mirrored from the phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Notification {
    pub id: String,
    #[serde(default)]
    pub app_name: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub text: String,
    #[serde(default)]
    pub ticker: String,
    #[serde(default)]
    pub is_clearable: bool,
    /// The phone removed this notification.
    #[serde(default)]
    pub is_cancel: bool,
    /// Already on the phone when we connected: list it, do not pop it up.
    #[serde(default)]
    pub silent: bool,
    /// Present when the phone app supports a quick reply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request_reply_id: Option<String>,
    #[serde(default)]
    pub actions: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationRequest {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub request: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cancel: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct NotificationReply {
    pub request_reply_id: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct NotificationAction {
    pub key: String,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Clipboard {
    pub content: String,
    /// Only in `kdeconnect.clipboard.connect`: when the content was copied, in ms.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<u64>,
}

/// `kdeconnect.telephony`: a call on the phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Telephony {
    /// "ringing", "talking" or "missedCall".
    pub event: String,
    #[serde(default)]
    pub phone_number: String,
    #[serde(default)]
    pub contact_name: String,
    /// The call ended (for ringing/talking).
    #[serde(default)]
    pub is_cancel: bool,
}

/// One phone number in an SMS conversation. `name` is a Duolink extension
/// (the phone's contact name); KDE Connect ignores it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmsAddress {
    pub address: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
}

/// SMS `type`: received.
pub const SMS_INBOX: i32 = 1;
/// SMS `type`: sent.
pub const SMS_SENT: i32 = 2;

/// One text message, as Android's SMS provider describes it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmsMessage {
    #[serde(rename = "_id")]
    pub id: i64,
    pub thread_id: i64,
    #[serde(default)]
    pub body: String,
    #[serde(default)]
    pub addresses: Vec<SmsAddress>,
    /// Milliseconds since the epoch.
    pub date: i64,
    /// [`SMS_INBOX`], [`SMS_SENT`], or another Android box (outbox, failed...).
    #[serde(rename = "type")]
    pub kind: i32,
    #[serde(default)]
    pub read: i32,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SmsMessages {
    pub messages: Vec<SmsMessage>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<i32>,
}

/// `kdeconnect.sms.request`: send a text from the phone.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmsSend {
    pub addresses: Vec<SmsAddress>,
    pub message_body: String,
    pub version: i32,
}

/// `kdeconnect.sms.request_conversation`: the latest messages of one thread.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct SmsConversationRequest {
    #[serde(rename = "threadID")]
    pub thread_id: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_to_request: Option<u32>,
}

/// `kdeconnect.share.request`: exactly one of a file (with payload), a URL or text.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Share {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filename: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub open: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub number_of_files: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub total_payload_size: Option<u64>,
}

impl Packet {
    /// The TCP port a payload is offered on, if this packet carries one.
    pub fn payload_port(&self) -> Option<u16> {
        let port = self.payload_transfer_info.as_ref()?.get("port")?.as_u64()?;
        u16::try_from(port).ok().filter(|p| *p != 0)
    }

    pub fn with_payload(mut self, size: u64, port: u16) -> Self {
        self.payload_size = Some(size as i64);
        let mut info = Map::new();
        info.insert("port".into(), Value::from(port));
        self.payload_transfer_info = Some(info);
        self
    }
}

/// Makes a peer-supplied file name safe to create in the downloads folder:
/// no path parts, no control characters, no leading dots, bounded length.
pub fn safe_filename(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or("");
    let mut out: String = base
        .chars()
        .filter(|c| {
            !c.is_control() && !matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|')
        })
        .collect();
    out = out.trim().trim_start_matches('.').to_owned();
    while out.len() > 200 {
        out.pop();
    }
    if out.is_empty() {
        "received-file".into()
    } else {
        out
    }
}

/// The short code both users compare before accepting a pairing request.
///
/// SHA-256 over both public keys (larger one first) and the pairing request's
/// timestamp, first 8 hex digits, upper case. This follows KDE Connect's
/// published algorithm; it still needs checking against a real KDE Connect peer.
pub fn verification_key(our_spki: &[u8], their_spki: &[u8], timestamp: Option<u64>) -> String {
    let (a, b) = if our_spki >= their_spki {
        (our_spki, their_spki)
    } else {
        (their_spki, our_spki)
    };
    let mut h = Sha256::new();
    h.update(a);
    h.update(b);
    if let Some(ts) = timestamp {
        h.update(ts.to_string().as_bytes());
    }
    h.finalize()
        .iter()
        .take(4)
        .map(|b| format!("{b:02X}"))
        .collect()
}

/// Reads one DER element: returns (tag, header length, content length).
fn der_header(d: &[u8]) -> Option<(u8, usize, usize)> {
    let tag = *d.first()?;
    let first = *d.get(1)? as usize;
    if first < 0x80 {
        return Some((tag, 2, first));
    }
    let n = first & 0x7f;
    if n == 0 || n > 4 {
        return None;
    }
    let mut len = 0usize;
    for i in 0..n {
        len = (len << 8) | *d.get(2 + i)? as usize;
    }
    Some((tag, 2 + n, len))
}

/// Returns the next DER element (whole, header included) and the rest.
fn der_next(d: &[u8]) -> Option<(u8, &[u8], &[u8])> {
    let (tag, hl, cl) = der_header(d)?;
    let end = hl.checked_add(cl)?;
    if end > d.len() {
        return None;
    }
    Some((tag, &d[..end], &d[end..]))
}

fn der_content(elem: &[u8]) -> Option<&[u8]> {
    let (_, hl, _) = der_header(elem)?;
    elem.get(hl..)
}

/// Extracts the SubjectPublicKeyInfo element from an X.509 certificate in DER.
/// A tiny walker instead of a full X.509 parser keeps the dependency list short.
pub fn spki_from_cert(cert_der: &[u8]) -> Option<&[u8]> {
    let (tag, cert, _) = der_next(cert_der)?;
    if tag != 0x30 {
        return None;
    }
    let (tag, tbs, _) = der_next(der_content(cert)?)?;
    if tag != 0x30 {
        return None;
    }
    let mut rest = der_content(tbs)?;
    let (tag, _, after) = der_next(rest)?;
    if tag == 0xA0 {
        rest = after; // explicit version
    }
    // serial, signature algorithm, issuer, validity, subject
    for _ in 0..5 {
        let (_, _, after) = der_next(rest)?;
        rest = after;
    }
    let (tag, spki, _) = der_next(rest)?;
    (tag == 0x30).then_some(spki)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kde_connect_identity() {
        let line = br#"{"id":1733150000000,"type":"kdeconnect.identity","body":{"deviceId":"6d9f6a4b_1c2d_4e5f_8a9b_0c1d2e3f4a5b","deviceName":"Pixel 8","deviceType":"phone","protocolVersion":8,"incomingCapabilities":["kdeconnect.ping"],"outgoingCapabilities":["kdeconnect.battery"],"tcpPort":1716}}"#;
        let p = Packet::from_line(line).unwrap();
        let id = Identity::from_packet(&p).unwrap();
        assert_eq!(id.device_name, "Pixel 8");
        assert_eq!(id.tcp_port, Some(1716));
        assert_eq!(id.protocol_version, 8);
    }

    #[test]
    fn rejects_bad_ids_and_cleans_names() {
        assert!(!is_valid_device_id("../../etc/passwd"));
        assert!(!is_valid_device_id("short"));
        assert!(is_valid_device_id("abcdef0123456789"));
        assert_eq!(sanitize_name("  <b>Phone\n\"x\"</b> "), "bPhonex/b");
        assert_eq!(sanitize_name(&"a".repeat(100)).len(), MAX_NAME_CHARS);
    }

    #[test]
    fn packet_round_trip() {
        let p = Packet::new(
            kind::PING,
            &Ping {
                message: Some("hi".into()),
            },
        );
        let line = p.to_line();
        assert_eq!(*line.last().unwrap(), b'\n');
        let q = Packet::from_line(&line).unwrap();
        assert_eq!(p, q);
        assert_eq!(
            q.expect::<Ping>(kind::PING).unwrap().message.as_deref(),
            Some("hi")
        );
        assert!(q.expect::<Pair>(kind::PAIR).is_err());
    }

    #[test]
    fn verification_key_is_symmetric() {
        let a = b"key-a".as_slice();
        let b = b"key-b".as_slice();
        let k1 = verification_key(a, b, Some(1700000000));
        let k2 = verification_key(b, a, Some(1700000000));
        assert_eq!(k1, k2);
        assert_eq!(k1.len(), 8);
        assert_ne!(k1, verification_key(a, b, Some(1700000001)));
    }

    #[test]
    fn extracts_spki_from_generated_cert() {
        let key = rcgen::KeyPair::generate().unwrap();
        let params = rcgen::CertificateParams::new(vec!["x".into()]).unwrap();
        let cert = params.self_signed(&key).unwrap();
        let spki = spki_from_cert(cert.der()).unwrap();
        use rcgen::PublicKeyData;
        assert_eq!(spki, key.subject_public_key_info().as_slice());
        assert!(spki_from_cert(b"\x30\x05junk").is_none());
    }

    #[test]
    fn safe_filenames() {
        assert_eq!(safe_filename("../../.bashrc"), "bashrc");
        assert_eq!(safe_filename("C:\\x\\photo.jpg"), "photo.jpg");
        assert_eq!(safe_filename("a\nb.txt"), "ab.txt");
        assert_eq!(safe_filename(".."), "received-file");
        assert!(safe_filename(&"x".repeat(500)).len() <= 200);
    }

    #[test]
    fn parses_phone_notification_and_payload() {
        let line = br#"{"id":1,"type":"kdeconnect.notification","body":{"id":"0|com.whatsapp|1","appName":"WhatsApp","title":"Asha","text":"hi","isClearable":true,"requestReplyId":"r1"},"payloadSize":1234,"payloadTransferInfo":{"port":1739}}"#;
        let p = Packet::from_line(line).unwrap();
        let n: Notification = p.expect(kind::NOTIFICATION).unwrap();
        assert_eq!(n.app_name, "WhatsApp");
        assert_eq!(n.request_reply_id.as_deref(), Some("r1"));
        assert_eq!(p.payload_port(), Some(1739));
        let q = Packet::new(
            kind::SHARE_REQUEST,
            &Share {
                filename: Some("a".into()),
                ..Default::default()
            },
        )
        .with_payload(5, 1740);
        assert_eq!(q.payload_port(), Some(1740));
        assert_eq!(q.payload_size, Some(5));
    }

    #[test]
    fn sms_matches_kde_connect_shape() {
        let line = br#"{"id":1,"type":"kdeconnect.sms.messages","body":{"messages":[{"event":1,"body":"hi","addresses":[{"address":"+15550100"}],"date":1700000000000,"type":1,"read":0,"thread_id":7,"_id":42,"sub_id":1}],"version":2}}"#;
        let p = Packet::from_line(line).unwrap();
        let m: SmsMessages = p.body_as().unwrap();
        assert_eq!(m.messages[0].thread_id, 7);
        assert_eq!(m.messages[0].id, 42);
        assert_eq!(m.messages[0].kind, SMS_INBOX);
        let req = serde_json::to_value(SmsConversationRequest {
            thread_id: 7,
            number_to_request: None,
        })
        .unwrap();
        assert_eq!(req, serde_json::json!({"threadID": 7}));
        let t: Telephony =
            serde_json::from_str(r#"{"event":"ringing","phoneNumber":"1","contactName":"A"}"#)
                .unwrap();
        assert!(!t.is_cancel);
    }
}
