# Duolink

Duolink links your Android phone with your Linux desktop, in the spirit of
Windows Phone Link: notifications, messages, files and clipboard shared
across both, over your local Wi-Fi or Bluetooth. Nothing goes through a
cloud service.

It speaks the [KDE Connect](https://kdeconnect.kde.org/) protocol (version 8),
so the desktop side also works today with the KDE Connect Android app.

**Status: early development (milestone 1).** What works now:

- Finding devices on the local network (UDP 1716), or connecting by IP
- Encrypted link (TLS 1.2/1.3 with per-device certificates)
- Pairing confirmed by an 8-character code shown on both sides
- Ping and battery level

## Design goals

- **Small and light.** One single-threaded background service. Measured on
  x86-64: `duolinkd` is about 2.1 MB, `duolink` 0.4 MB, and the idle service
  uses about 4 MB of memory and 0% CPU (no polling).
- **Private by default.** Local network only, certificates pinned at pairing,
  config and keys readable only by you.
- **Distribution friendly.** GPL-3.0-or-later, only dependencies already
  packaged in Debian, aiming for inclusion in Debian and Ubuntu.

## Build and run

Needs Rust 1.88 or newer.

```sh
cargo build --release
./target/release/duolinkd &          # the service
./target/release/duolink devices     # list phones it can see
./target/release/duolink pair <id>   # then confirm the code on the phone
./target/release/duolink ping <id> "hello"
```

If your firewall is on, allow UDP 1716 and TCP 1716-1764 (`sudo ufw allow 1716:1764/tcp`
and `sudo ufw allow 1716/udp`). If your network blocks broadcast, use
`duolink connect <phone-ip>`.

To run it as a user service:

```sh
sudo install -m755 target/release/duolinkd target/release/duolink /usr/local/bin/
install -Dm644 packaging/systemd/duolinkd.service ~/.config/systemd/user/duolinkd.service
sed -i 's|/usr/bin|/usr/local/bin|' ~/.config/systemd/user/duolinkd.service
systemctl --user enable --now duolinkd
```

## Layout

| Path | What |
| --- | --- |
| `crates/duolink-proto` | Packet types and pure protocol helpers |
| `crates/duolinkd` | The background service |
| `crates/duolink-cli` | The `duolink` command |
| `android/` | Android app (milestone 3) |
| `debian/` | Debian packaging (draft) |
| `docs/` | Protocol notes and roadmap |

## Roadmap

1. **The link:** discovery, pairing, encrypted connection, ping, battery (done, needs testing with real phones)
2. **Daily use:** notification mirroring and reply, shared clipboard, file and link sharing
3. **Android app:** Kotlin, no Google Play Services, on F-Droid
4. **Bluetooth:** RFCOMM link when there is no shared Wi-Fi
5. **Phone Link window:** GTK4 app with SMS conversations, call alerts, photos
6. **Extras:** call audio through the PC, remote input, phone storage browsing

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
