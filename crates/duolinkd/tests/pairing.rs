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
