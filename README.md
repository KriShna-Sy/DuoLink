# Duolink

Duolink links your Android phone with your Linux desktop, in the spirit of
Windows Phone Link: notifications, messages, files and clipboard shared
across both, over your local Wi-Fi or Bluetooth. Nothing goes through a
cloud service.

It speaks the [KDE Connect](https://kdeconnect.kde.org/) protocol (version 8),
so the desktop side also works today with the KDE Connect Android app.

**Status: early development (milestone 3).** What works now:

- Finding devices on the local network (UDP 1716), or connecting by IP
- Encrypted link (TLS 1.2/1.3 with per-device certificates)
- Pairing confirmed by an 8-character code shown on both sides
- Phone notifications on the desktop, with "Dismiss on phone" and quick reply
- Shared clipboard: the phone's copies land on the desktop clipboard;
  `duolink clipboard <id>` sends the desktop clipboard to the phone
- Sending and receiving files, links and text (files go to your Downloads
  folder and never overwrite existing ones)
- Ping and battery level

## Design goals

- **Small and light.** One single-threaded background service. Measured on
  x86-64: `duolinkd` is about 2.7 MB, `duolink` 0.4 MB, and the idle service
  uses about 5 MB of memory and 0% CPU (no polling).
- **Private by default.** Local network only, certificates pinned at pairing,
  config and keys readable only by you.
- **Distribution friendly.** GPL-3.0-or-later, only dependencies already
  packaged in Debian, aiming for inclusion in Debian and Ubuntu.

## Build and run

Needs Rust 1.88 or newer, and for the window `libgtk-4-dev` and
`libadwaita-1-dev` (GTK 4.12+, libadwaita 1.4+; Ubuntu 24.04 has both).

```sh
cargo build --release
./target/release/duolinkd &          # the service
./target/release/duolink devices     # list phones it can see
./target/release/duolink pair <id>   # then confirm the code on the phone
./target/release/duolink ping <id> "hello"
./target/release/duolink notifications <id>
./target/release/duolink reply <id> <notification> "on my way"
./target/release/duolink share <id> ~/Pictures/photo.jpg
./target/release/duolink clipboard <id>
./target/release/duolink-gtk         # the window
```

![Duolink window](docs/screenshots/window.png)

The window shows each phone with its battery, pairing with the code to
compare, the phone's notifications (reply and dismiss), received files and
links, and buttons to send a file, the clipboard or a ping. It only talks to
the service, so you can close it any time.

For the clipboard, install `wl-clipboard` (Wayland, Ubuntu's default) or
`xclip` (X11). GNOME on Wayland does not let background apps watch the
clipboard, so sending the desktop clipboard to the phone is a command (bind it
to a keyboard shortcut) rather than automatic.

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
| `crates/duolink-gtk` | The Duolink window (GTK 4 + libadwaita) |
| `android/` | Android app (Kotlin, no Play Services) |
| `scripts/interop.sh` | Checks the Android code against `duolinkd` |
| `debian/` | Debian packaging (draft) |
| `docs/` | Protocol notes and roadmap |

## Roadmap

1. **The link:** discovery, pairing, encrypted connection, ping, battery (done)
2. **Daily use:** notification mirroring and reply, shared clipboard, file and link sharing (done)

Milestones 1 to 3 are tested between two Duolink instances and between the
Android app's protocol code and `duolinkd` on a JVM; testing on real phones
is still to do.
3. **Android app:** Kotlin, no Google Play Services (done; F-Droid submission to come)
4. **Bluetooth:** RFCOMM link when there is no shared Wi-Fi
5. **Phone Link window:** GTK4 window (first version done); SMS conversations, call alerts and photos to come
6. **Extras:** call audio through the PC, remote input, phone storage browsing

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
