//! duolink: command line client for the Duolink service.

use serde_json::{Value, json};
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;
use std::path::PathBuf;
use std::process::exit;

const USAGE: &str = "usage: duolink [--control PATH] <command>

commands:
  devices              list known devices (default)
  pair <id>            ask a device to pair; compare the code on both screens
  accept <id>          accept a device's pairing request
  reject <id>          decline a pairing request
  unpair <id>          forget a paired device
  ping <id> [message]  send a ping to a paired device
  connect <ip[:port]>  connect to a device by address (when discovery is blocked)
  refresh              announce this computer on the network again

  notifications <id>             list the phone's notifications
  dismiss <id> <notification>    dismiss a notification on the phone
  reply <id> <notification> <message...>
                                 answer a message notification
  clipboard <id> [text...]       send text, or this computer's clipboard, to the phone
  share <id> <file|url>          send a file or a link to the phone
  share-text <id> <text...>      send a piece of text to the phone

  messages <id> [thread]         list text conversations, or one conversation
  sms <id> <number> <text...>    send a text from the phone
  mute <id>                      silence the phone's ringing call";

fn control_path() -> PathBuf {
    std::env::var_os("XDG_RUNTIME_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(std::env::temp_dir)
        .join("duolink.sock")
}

fn call(path: &PathBuf, req: Value) -> Result<Value, String> {
    let stream = UnixStream::connect(path)
        .map_err(|e| format!("cannot reach duolinkd at {} ({e}); is it running? try: systemctl --user start duolinkd", path.display()))?;
    let mut w = &stream;
    let mut line = serde_json::to_vec(&req).map_err(|e| e.to_string())?;
    line.push(b'\n');
    w.write_all(&line).map_err(|e| e.to_string())?;
    let mut reply = String::new();
    BufReader::new(&stream)
        .read_line(&mut reply)
        .map_err(|e| e.to_string())?;
    let reply: Value = serde_json::from_str(&reply).map_err(|e| format!("bad reply: {e}"))?;
    if reply["ok"].as_bool() == Some(true) {
        Ok(reply["result"].clone())
    } else {
        Err(reply["error"]
            .as_str()
            .unwrap_or("unknown error")
            .to_owned())
    }
}

fn print_devices(v: &Value) {
    let me = &v["self"];
    println!(
        "This computer: {} ({})",
        me["name"].as_str().unwrap_or("?"),
        me["id"].as_str().unwrap_or("?")
    );
    let devices = v["devices"].as_array().cloned().unwrap_or_default();
    if devices.is_empty() {
        println!("No devices yet. Open Duolink or KDE Connect on your phone, on the same network.");
        return;
    }
    for d in devices {
        let state = match (d["paired"].as_bool(), d["connected"].as_bool()) {
            (Some(true), Some(true)) => "paired, connected",
            (Some(true), _) => "paired, offline",
            (_, Some(true)) => "not paired",
            _ => "offline",
        };
        println!(
            "\n{}  [{}]  {}",
            d["name"].as_str().unwrap_or("?"),
            d["type"].as_str().unwrap_or("?"),
            state
        );
        println!("  id: {}", d["id"].as_str().unwrap_or("?"));
        if let Some(a) = d["address"].as_str() {
            println!("  address: {a}");
        }
        if let Some(list) = d["addresses"].as_array().filter(|l| !l.is_empty()) {
            let list: Vec<&str> = list.iter().filter_map(|v| v.as_str()).collect();
            println!("  redials: {}", list.join(", "));
        }
        if let Some(b) = d["battery"].as_object() {
            let charging = if b["charging"].as_bool() == Some(true) {
                ", charging"
            } else {
                ""
            };
            println!("  battery: {}%{charging}", b["charge"]);
        }
        match d["pairing"].as_str() {
            Some("incoming") => println!(
                "  wants to pair, code {}. If it matches the phone, run: duolink accept {}",
                d["code"].as_str().unwrap_or("?"),
                d["id"].as_str().unwrap_or("?")
            ),
            Some("requested") => println!(
                "  pairing requested, code {}; confirm on the phone",
                d["code"].as_str().unwrap_or("?")
            ),
            _ => {}
        }
        if let Some(n) = d["notifications"].as_u64().filter(|n| *n > 0) {
            println!(
                "  notifications: {n} (duolink notifications {})",
                d["id"].as_str().unwrap_or("?")
            );
        }
        if let Some(p) = d["lastPing"].as_str() {
            println!("  last ping: {p}");
        }
    }
}

/// Joins the arguments from `from` on, if there are any.
fn rest(args: &[String], from: usize) -> Option<String> {
    (args.len() > from).then(|| args[from..].join(" "))
}

fn who(addresses: &Value) -> String {
    addresses
        .as_array()
        .into_iter()
        .flatten()
        .map(|a| {
            a["name"]
                .as_str()
                .filter(|n| !n.is_empty())
                .or(a["address"].as_str())
                .unwrap_or("?")
                .to_owned()
        })
        .collect::<Vec<_>>()
        .join(", ")
}

fn print_messages(v: &Value) {
    if let Some(msgs) = v["messages"].as_array() {
        println!("{}", who(&v["addresses"]));
        if msgs.is_empty() {
            println!("  (asked the phone; run again in a moment)");
        }
        for m in msgs {
            let from = if m["type"] == 1 { "them" } else { "you" };
            println!("  {from}: {}", m["body"].as_str().unwrap_or(""));
        }
        return;
    }
    let list = v.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("No conversations yet (asked the phone; run again in a moment).");
    }
    for c in list {
        let unread = c["unread"].as_u64().unwrap_or(0);
        let unread = if unread > 0 {
            format!("  ({unread} unread)")
        } else {
            String::new()
        };
        println!("{}  [thread {}]{unread}", who(&c["addresses"]), c["thread"]);
        let body: String = c["last"]["body"]
            .as_str()
            .unwrap_or("")
            .chars()
            .take(100)
            .collect();
        println!("  {body}");
    }
}

fn print_notifications(v: &Value) {
    let list = v.as_array().cloned().unwrap_or_default();
    if list.is_empty() {
        println!("No notifications.");
    }
    for n in list {
        let reply = if n["requestReplyId"].is_string() {
            "  (can reply)"
        } else {
            ""
        };
        println!(
            "{}  {}{reply}",
            n["appName"].as_str().unwrap_or(""),
            n["id"].as_str().unwrap_or("")
        );
        println!(
            "  {}: {}",
            n["title"].as_str().unwrap_or(""),
            n["text"].as_str().unwrap_or("")
        );
    }
}

fn main() {
    let mut args: Vec<String> = std::env::args().skip(1).collect();
    let mut path = control_path();
    if args.first().map(String::as_str) == Some("--control") {
        if args.len() < 2 {
            eprintln!("{USAGE}");
            exit(2);
        }
        path = args.remove(1).into();
        args.remove(0);
    }
    let cmd = args.first().cloned().unwrap_or_else(|| "devices".into());
    let arg = |i: usize| -> String {
        args.get(i).cloned().unwrap_or_else(|| {
            eprintln!("{cmd} needs an argument\n\n{USAGE}");
            exit(2)
        })
    };
    let req = match cmd.as_str() {
        "devices" | "list" => json!({"cmd": "devices"}),
        "pair" | "accept" | "reject" | "unpair" => json!({"cmd": cmd, "id": arg(1)}),
        "ping" => {
            let msg = (args.len() > 2).then(|| args[2..].join(" "));
            json!({"cmd": "ping", "id": arg(1), "message": msg})
        }
        "connect" => json!({"cmd": "connect", "addr": arg(1)}),
        "notifications" => json!({"cmd": "notifications", "id": arg(1)}),
        "dismiss" => json!({"cmd": "dismiss", "id": arg(1), "notification": arg(2)}),
        "reply" => {
            let (id, n) = (arg(1), arg(2));
            json!({"cmd": "reply", "id": id, "notification": n, "message": rest(&args, 3).unwrap_or_else(|| arg(3))})
        }
        "clipboard" => json!({"cmd": "clipboard", "id": arg(1), "text": rest(&args, 2)}),
        "share" => {
            let what = arg(2);
            if what.starts_with("http://") || what.starts_with("https://") {
                json!({"cmd": "share", "id": arg(1), "url": what})
            } else {
                let path = std::fs::canonicalize(&what).unwrap_or_else(|e| {
                    eprintln!("duolink: {what}: {e}");
                    exit(1)
                });
                json!({"cmd": "share", "id": arg(1), "path": path})
            }
        }
        "share-text" => {
            json!({"cmd": "share", "id": arg(1), "text": rest(&args, 2).unwrap_or_else(|| arg(2))})
        }
        "refresh" => json!({"cmd": "refresh"}),
        "messages" => match args.get(2) {
            Some(t) => {
                let t: i64 = t.parse().unwrap_or_else(|_| {
                    eprintln!("duolink: thread must be a number");
                    exit(2)
                });
                json!({"cmd": "conversation", "id": arg(1), "thread": t, "refresh": true})
            }
            None => json!({"cmd": "conversations", "id": arg(1), "refresh": true}),
        },
        "sms" => {
            json!({"cmd": "sms", "id": arg(1), "to": [arg(2)], "message": rest(&args, 3).unwrap_or_else(|| arg(3))})
        }
        "mute" => json!({"cmd": "mute", "id": arg(1)}),
        "-h" | "--help" | "help" => {
            println!("{USAGE}");
            return;
        }
        "-V" | "--version" => {
            println!("duolink {}", env!("CARGO_PKG_VERSION"));
            return;
        }
        _ => {
            eprintln!("unknown command {cmd}\n\n{USAGE}");
            exit(2);
        }
    };
    match call(&path, req) {
        Ok(v) => match cmd.as_str() {
            "devices" | "list" => print_devices(&v),
            "pair" => println!(
                "Pairing requested. Code: {}. Confirm it on the phone.",
                v["code"].as_str().unwrap_or("?")
            ),
            "accept" => println!("Paired."),
            "connect" => println!("Connecting; run `duolink devices` in a moment."),
            "notifications" => print_notifications(&v),
            "messages" => print_messages(&v),
            "sms" => println!("Sending from the phone."),
            "share" => println!("Sent. Files start once the phone accepts them."),
            _ => println!("Done."),
        },
        Err(e) => {
            eprintln!("duolink: {e}");
            exit(1);
        }
    }
}
