//! End-to-end: two daemons on loopback find each other, pair after both
//! sides see the same code, then exchange a ping.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::net::{TcpListener, UdpSocket};
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::process::{Child, Command};
use std::time::{Duration, Instant};

struct Daemon {
    child: Child,
    dir: PathBuf,
    sock: PathBuf,
}

impl Drop for Daemon {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn free_port() -> u16 {
    loop {
        let t = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = t.local_addr().unwrap().port();
        if UdpSocket::bind(("0.0.0.0", port)).is_ok() {
            return port;
        }
    }
}

fn start(name: &str, udp: u16, tcp: u16, announce_udp: u16) -> Daemon {
    let dir = std::env::temp_dir().join(format!("duolink-test-{}-{name}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    start_in(dir, name, udp, tcp, announce_udp)
}

/// Starts a daemon on an existing config directory (keeps identity and pairings).
fn start_in(dir: PathBuf, name: &str, udp: u16, tcp: u16, announce_udp: u16) -> Daemon {
    let sock = dir.join("ctl.sock");
    let child = Command::new(env!("CARGO_BIN_EXE_duolinkd"))
        .args(["--config-dir", dir.to_str().unwrap(), "--name", name])
        .args([
            "--udp-port",
            &udp.to_string(),
            "--tcp-port",
            &tcp.to_string(),
        ])
        .args(["--announce", &format!("127.0.0.1:{announce_udp}")])
        .args(["--control", sock.to_str().unwrap()])
        .args(["--download-dir", dir.join("downloads").to_str().unwrap()])
        .args(["--no-desktop", "--no-bluetooth", "--allow-raw"])
        .env("DUOLINK_LOG", "debug")
        .spawn()
        .unwrap();
    let d = Daemon { child, dir, sock };
    wait_for(|| UnixStream::connect(&d.sock).is_ok(), "control socket");
    d
}

fn call(sock: &Path, req: Value) -> Value {
    let s = UnixStream::connect(sock).unwrap();
    let mut line = serde_json::to_vec(&req).unwrap();
    line.push(b'\n');
    (&s).write_all(&line).unwrap();
    let mut reply = String::new();
    BufReader::new(&s).read_line(&mut reply).unwrap();
    serde_json::from_str(&reply).unwrap()
}

fn device(sock: &Path, name: &str) -> Option<Value> {
    let r = call(sock, json!({"cmd": "devices"}));
    r["result"]["devices"]
        .as_array()?
        .iter()
        .find(|d| d["name"] == name)
        .cloned()
}

fn wait_for(mut f: impl FnMut() -> bool, what: &str) {
    let start = Instant::now();
    while start.elapsed() < Duration::from_secs(10) {
        if f() {
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    panic!("timed out waiting for {what}");
}

#[test]
fn discover_pair_and_ping() {
    let (ua, ta, ub, tb) = (free_port(), free_port(), free_port(), free_port());
    let a = start("Alpha", ua, ta, ub);
    // B starts second, so only B's announcement reaches A and A dials B.
    let b = start("Beta", ub, tb, ua);

    wait_for(
        || device(&a.sock, "Beta").is_some_and(|d| d["connected"] == true),
        "Alpha to see Beta",
    );
    wait_for(
        || device(&b.sock, "Alpha").is_some_and(|d| d["connected"] == true),
        "Beta to see Alpha",
    );
    let b_id = device(&a.sock, "Beta").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let a_id = device(&b.sock, "Alpha").unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();

    // Unpaired devices cannot ping.
    assert_eq!(
        call(&a.sock, json!({"cmd": "ping", "id": b_id}))["ok"],
        false
    );

    let r = call(&a.sock, json!({"cmd": "pair", "id": b_id}));
    assert_eq!(r["ok"], true, "{r}");
    let code_a = r["result"]["code"].as_str().unwrap().to_owned();
    assert_eq!(code_a.len(), 8);

    wait_for(
        || device(&b.sock, "Alpha").is_some_and(|d| d["pairing"] == "incoming"),
        "pair request at Beta",
    );
    let code_b = device(&b.sock, "Alpha").unwrap()["code"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(code_a, code_b, "both screens must show the same code");

    let r = call(&b.sock, json!({"cmd": "accept", "id": a_id}));
    assert_eq!(r["ok"], true, "{r}");
    wait_for(
        || device(&a.sock, "Beta").is_some_and(|d| d["paired"] == true),
        "Alpha to be paired",
    );
    assert!(a.dir.join("trusted").join(format!("{b_id}.json")).exists());
    assert!(b.dir.join("trusted").join(format!("{a_id}.json")).exists());

    let r = call(
        &a.sock,
        json!({"cmd": "ping", "id": b_id, "message": "hello"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    wait_for(
        || device(&b.sock, "Alpha").is_some_and(|d| d["lastPing"] == "hello"),
        "ping at Beta",
    );

    // Unpairing on one side clears the other.
    let r = call(&b.sock, json!({"cmd": "unpair", "id": a_id}));
    assert_eq!(r["ok"], true, "{r}");
    wait_for(
        || device(&a.sock, "Beta").is_some_and(|d| d["paired"] == false),
        "Alpha to be unpaired",
    );
    assert!(!a.dir.join("trusted").join(format!("{b_id}.json")).exists());
}

/// Starts two daemons and pairs them; returns (alpha, beta, alpha id, beta id).
fn paired() -> (Daemon, Daemon, String, String) {
    let (ua, ta, ub, tb) = (free_port(), free_port(), free_port(), free_port());
    let a = start(&format!("Alpha{ua}"), ua, ta, ub);
    let b = start(&format!("Beta{ub}"), ub, tb, ua);
    let (an, bn) = (format!("Alpha{ua}"), format!("Beta{ub}"));
    wait_for(
        || device(&a.sock, &bn).is_some_and(|d| d["connected"] == true),
        "link",
    );
    wait_for(
        || device(&b.sock, &an).is_some_and(|d| d["connected"] == true),
        "link",
    );
    let b_id = device(&a.sock, &bn).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let a_id = device(&b.sock, &an).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    assert_eq!(
        call(&a.sock, json!({"cmd": "pair", "id": b_id}))["ok"],
        true
    );
    wait_for(
        || device(&b.sock, &an).is_some_and(|d| d["pairing"] == "incoming"),
        "request",
    );
    assert_eq!(
        call(&b.sock, json!({"cmd": "accept", "id": a_id}))["ok"],
        true
    );
    wait_for(
        || device(&a.sock, &bn).is_some_and(|d| d["paired"] == true),
        "paired",
    );
    (a, b, a_id, b_id)
}

fn field(sock: &Path, id: &str, key: &str) -> Value {
    let r = call(sock, json!({"cmd": "devices"}));
    r["result"]["devices"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == id)
        .map(|d| d[key].clone())
        .unwrap_or(Value::Null)
}

#[test]
fn notifications_mirror_dismiss_and_reply() {
    let (a, b, a_id, b_id) = paired();
    // Alpha plays the phone: it posts a notification to Beta.
    let n = json!({"id": 1, "type": "kdeconnect.notification", "body": {
        "id": "0|chat|7", "appName": "Chat", "title": "Asha", "text": "Lunch?",
        "isClearable": true, "requestReplyId": "r-7"}});
    assert_eq!(
        call(&a.sock, json!({"cmd": "raw", "id": b_id, "packet": n}))["ok"],
        true
    );
    wait_for(
        || field(&b.sock, &a_id, "notifications") == 1,
        "notification at Beta",
    );
    let list = call(&b.sock, json!({"cmd": "notifications", "id": a_id}));
    assert_eq!(list["result"][0]["title"], "Asha");

    let r = call(
        &b.sock,
        json!({"cmd": "reply", "id": a_id, "notification": "0|chat|7", "message": "Yes"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    let r = call(
        &b.sock,
        json!({"cmd": "reply", "id": a_id, "notification": "nope", "message": "x"}),
    );
    assert_eq!(r["ok"], false);

    // The phone withdraws it.
    let cancel = json!({"id": 2, "type": "kdeconnect.notification", "body": {"id": "0|chat|7", "isCancel": true}});
    call(&a.sock, json!({"cmd": "raw", "id": b_id, "packet": cancel}));
    wait_for(
        || field(&b.sock, &a_id, "notifications") == 0,
        "notification withdrawn",
    );

    // Dismissing from the desktop removes it locally too.
    call(&a.sock, json!({"cmd": "raw", "id": b_id, "packet": n}));
    wait_for(
        || field(&b.sock, &a_id, "notifications") == 1,
        "notification again",
    );
    let r = call(
        &b.sock,
        json!({"cmd": "dismiss", "id": a_id, "notification": "0|chat|7"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    assert_eq!(field(&b.sock, &a_id, "notifications"), 0);
}

#[test]
fn clipboard_links_text_and_files() {
    let (a, b, a_id, b_id) = paired();

    let r = call(
        &a.sock,
        json!({"cmd": "clipboard", "id": b_id, "text": "copied on alpha"}),
    );
    assert_eq!(r["ok"], true, "{r}");
    wait_for(
        || field(&b.sock, &a_id, "clipboard") == "copied on alpha",
        "clipboard",
    );

    call(
        &a.sock,
        json!({"cmd": "share", "id": b_id, "url": "https://example.org/x"}),
    );
    call(
        &a.sock,
        json!({"cmd": "share", "id": b_id, "text": "a note"}),
    );
    // Non-web links are not accepted.
    call(
        &a.sock,
        json!({"cmd": "share", "id": b_id, "url": "file:///etc/passwd"}),
    );
    wait_for(
        || {
            field(&b.sock, &a_id, "received")
                .as_array()
                .is_some_and(|r| r.len() == 2)
        },
        "link and text",
    );
    let got = field(&b.sock, &a_id, "received");
    assert_eq!(got[0], "https://example.org/x");
    assert_eq!(got[1], "a note");

    // A 300 KB file, sent twice: the second copy must not overwrite the first.
    let src = a.dir.join("photo.jpg");
    let data: Vec<u8> = (0..300_000u32).map(|i| (i % 251) as u8).collect();
    std::fs::write(&src, &data).unwrap();
    for _ in 0..2 {
        let r = call(&a.sock, json!({"cmd": "share", "id": b_id, "path": src}));
        assert_eq!(r["ok"], true, "{r}");
        let before = field(&b.sock, &a_id, "received").as_array().unwrap().len();
        wait_for(
            || field(&b.sock, &a_id, "received").as_array().unwrap().len() == before + 1,
            "file",
        );
    }
    let dl = b.dir.join("downloads");
    assert_eq!(std::fs::read(dl.join("photo.jpg")).unwrap(), data);
    assert_eq!(std::fs::read(dl.join("photo (2).jpg")).unwrap(), data);
    let leftovers: Vec<_> = std::fs::read_dir(&dl)
        .unwrap()
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().ends_with(".duolink-part"))
        .collect();
    assert!(leftovers.is_empty());
}

#[test]
fn calls_and_text_messages() {
    let (a, b, a_id, b_id) = paired();
    let raw = |p: Value| call(&a.sock, json!({"cmd": "raw", "id": b_id, "packet": p}));

    // Alpha plays the phone: a call rings, is answered, ends.
    raw(json!({"id": 1, "type": "kdeconnect.telephony", "body": {
        "event": "ringing", "phoneNumber": "+15550100", "contactName": "Asha"}}));
    wait_for(
        || field(&b.sock, &a_id, "call")["event"] == "ringing",
        "ringing call",
    );
    assert_eq!(field(&b.sock, &a_id, "call")["name"], "Asha");
    assert_eq!(
        call(&b.sock, json!({"cmd": "mute", "id": a_id}))["ok"],
        true
    );
    raw(
        json!({"id": 2, "type": "kdeconnect.telephony", "body": {"event": "talking", "phoneNumber": "+15550100"}}),
    );
    wait_for(
        || field(&b.sock, &a_id, "call")["event"] == "talking",
        "call answered",
    );
    raw(
        json!({"id": 3, "type": "kdeconnect.telephony", "body": {"event": "talking", "isCancel": true}}),
    );
    wait_for(|| field(&b.sock, &a_id, "call").is_null(), "call ended");

    // Two threads arrive, then one message is updated (read) and a new one added.
    let msg = |id: i64, thread: i64, date: i64, kind: i32, read: i32, body: &str| {
        json!({"_id": id, "thread_id": thread, "body": body, "date": date, "type": kind,
               "read": read, "event": 1, "sub_id": 1,
               "addresses": [{"address": format!("+1555010{thread}"), "name": format!("Contact {thread}")}]})
    };
    raw(
        json!({"id": 4, "type": "kdeconnect.sms.messages", "body": {"version": 2, "messages": [
            msg(10, 1, 1000, 1, 0, "hello"),
            msg(20, 2, 3000, 2, 1, "on my way"),
        ]}}),
    );
    wait_for(|| field(&b.sock, &a_id, "smsThreads") == 2, "two threads");
    raw(
        json!({"id": 5, "type": "kdeconnect.sms.messages", "body": {"version": 2, "messages": [
            msg(10, 1, 1000, 1, 1, "hello"),
            msg(11, 1, 5000, 1, 0, "lunch?"),
        ]}}),
    );
    wait_for(
        || {
            let c = call(
                &b.sock,
                json!({"cmd": "conversation", "id": a_id, "thread": 1}),
            );
            c["result"]["messages"]
                .as_array()
                .is_some_and(|m| m.len() == 2)
        },
        "thread updated",
    );
    let list = call(&b.sock, json!({"cmd": "conversations", "id": a_id}));
    let list = list["result"].as_array().unwrap();
    assert_eq!(list[0]["thread"], 1, "newest thread first");
    assert_eq!(list[0]["last"]["body"], "lunch?");
    assert_eq!(list[0]["unread"], 1);
    assert_eq!(list[0]["addresses"][0]["name"], "Contact 1");
    let conv = call(
        &b.sock,
        json!({"cmd": "conversation", "id": a_id, "thread": 1, "refresh": true}),
    );
    assert_eq!(conv["result"]["messages"][0]["body"], "hello");

    // Sending: to a thread, to a number, and refusals.
    let ok = |r: Value| r["ok"] == true;
    assert!(ok(call(
        &b.sock,
        json!({"cmd": "sms", "id": a_id, "thread": 1, "message": "yes"})
    )));
    assert!(ok(call(
        &b.sock,
        json!({"cmd": "sms", "id": a_id, "to": ["+1 555 0199"], "message": "hi"})
    )));
    assert!(!ok(call(
        &b.sock,
        json!({"cmd": "sms", "id": a_id, "to": ["BANK"], "message": "hi"})
    )));
    assert!(!ok(call(
        &b.sock,
        json!({"cmd": "sms", "id": a_id, "thread": 99, "message": "hi"})
    )));
    assert!(!ok(call(
        &b.sock,
        json!({"cmd": "sms", "id": a_id, "thread": 1, "message": "  "})
    )));
}

#[test]
fn qr_code_pairs_without_a_code_check() {
    let (ua, ta, ub, tb) = (free_port(), free_port(), free_port(), free_port());
    let (an, bn) = (format!("Alpha{ua}"), format!("Beta{ub}"));
    let a = start(&an, ua, ta, ub);
    let b = start(&bn, ub, tb, ua);
    wait_for(
        || device(&a.sock, &bn).is_some_and(|d| d["connected"] == true),
        "link",
    );
    wait_for(
        || device(&b.sock, &an).is_some_and(|d| d["connected"] == true),
        "link",
    );
    let b_id = s(&device(&a.sock, &bn).unwrap()["id"]);
    let a_id = s(&device(&b.sock, &an).unwrap()["id"]);

    // Alpha shows a QR code; its link carries the id, fingerprint and token.
    let qr = call(&a.sock, json!({"cmd": "qr"}));
    let uri = s(&qr["result"]["uri"]);
    assert!(uri.starts_with("duolink://pair?v=1&id="), "{uri}");
    assert!(uri.contains(&a_id));
    let token = uri
        .split("token=")
        .nth(1)
        .unwrap()
        .split('&')
        .next()
        .unwrap()
        .to_owned();
    assert_eq!(
        uri.split("fp=")
            .nth(1)
            .unwrap()
            .split('&')
            .next()
            .unwrap()
            .len(),
        64
    );

    let pair = |t: &str| json!({"id": 1, "type": "kdeconnect.pair", "body": {"pair": true, "timestamp": 1, "duolinkToken": t}});
    // A wrong token is an ordinary request that waits for the code check.
    call(
        &b.sock,
        json!({"cmd": "raw", "id": a_id, "packet": pair("nope")}),
    );
    wait_for(
        || device(&a.sock, &bn).is_some_and(|d| d["pairing"] == "incoming"),
        "plain request",
    );
    assert_eq!(device(&a.sock, &bn).unwrap()["paired"], false);
    call(&a.sock, json!({"cmd": "reject", "id": b_id}));

    // The right token pairs at once.
    call(
        &b.sock,
        json!({"cmd": "raw", "id": a_id, "packet": pair(&token)}),
    );
    wait_for(
        || device(&a.sock, &bn).is_some_and(|d| d["paired"] == true),
        "paired by QR",
    );

    // Tokens are single use.
    call(&a.sock, json!({"cmd": "unpair", "id": b_id}));
    wait_for(
        || device(&a.sock, &bn).is_some_and(|d| d["paired"] == false),
        "unpaired",
    );
    call(
        &b.sock,
        json!({"cmd": "raw", "id": a_id, "packet": pair(&token)}),
    );
    wait_for(
        || device(&a.sock, &bn).is_some_and(|d| d["pairing"] == "incoming"),
        "reused token needs the code check",
    );
    assert_eq!(device(&a.sock, &bn).unwrap()["paired"], false);
}

fn s(v: &Value) -> String {
    v.as_str().unwrap_or_default().to_owned()
}

/// Away from the local network (e.g. both on Tailscale) there is no UDP
/// discovery; a paired device is reached again at its remembered address.
#[test]
fn paired_devices_reconnect_without_discovery() {
    let (a, b, a_id, b_id) = paired();
    let remembered = field(&a.sock, &b_id, "addresses");
    assert!(
        remembered.as_array().is_some_and(|v| !v.is_empty()),
        "Alpha remembers where Beta was: {remembered}"
    );
    let saved =
        std::fs::read_to_string(a.dir.join("trusted").join(format!("{b_id}.json"))).unwrap();
    assert!(saved.contains("addresses"), "{saved}");

    // Restart Beta on the same TCP port, but announcing into the void and
    // listening on a UDP port nobody announces to.
    let tcp: u16 = remembered[0]
        .as_str()
        .unwrap()
        .rsplit(':')
        .next()
        .unwrap()
        .parse()
        .unwrap();
    let name = field(&a.sock, &b_id, "name").as_str().unwrap().to_owned();
    let (mut b, dir) = (b, PathBuf::new());
    let dir = std::mem::replace(&mut b.dir, dir);
    drop(b);
    // Drop removed nothing (dir was swapped out); Alpha notices the link went away.
    wait_for(|| field(&a.sock, &b_id, "connected") == false, "Beta gone");
    let b = start_in(dir, &name, free_port(), tcp, free_port());
    let _ = call(&a.sock, json!({"cmd": "refresh"}));
    wait_for(
        || field(&a.sock, &b_id, "connected") == true,
        "redial to Beta",
    );
    wait_for(
        || field(&b.sock, &a_id, "paired") == true,
        "Beta still trusts Alpha",
    );
}
