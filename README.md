# Duolink

Duolink links your Android phone with your Linux desktop, in the spirit of
Windows Phone Link: notifications, messages, files and clipboard shared
across both, over your local Wi-Fi, Bluetooth, or from anywhere through a
private network such as Tailscale. Nothing goes through a Duolink cloud
service.

It speaks the [KDE Connect](https://kdeconnect.kde.org/) protocol (version 8),
so the desktop side also works today with the KDE Connect Android app.

**Status: early development (milestone 5).** What works now:

- Finding devices on the local network (UDP 1716), or connecting by IP
- Encrypted link (TLS 1.2/1.3 with per-device certificates)
- Pairing by scanning a QR code on the computer, or by comparing an
  8-character code shown on both sides
- Phone notifications on the desktop, with "Dismiss on phone" and quick reply
- Shared clipboard: the phone's copies land on the desktop clipboard;
  `duolink clipboard <id>` sends the desktop clipboard to the phone
- Sending and receiving files, links and text (files go to your Downloads
  folder and never overwrite existing ones)
- Ping and battery level
- Calls: "Incoming call from …" on the desktop with a Mute ringer button, and
  missed-call alerts
- Text messages: read your SMS conversations and reply or start new ones
  from the computer (the phone sends them; MMS and group texts not yet)
- Bluetooth fallback when there is no shared Wi-Fi (everything but files)
- Connected from anywhere: paired devices remember each other's addresses
  and redial them, so with [Tailscale](docs/anywhere.md) (free) the link
  works at any distance

## Design goals

- **Small and light.** One single-threaded background service. Measured on
  x86-64: `duolinkd` is about 2.7 MB, `duolink` 0.4 MB, and the idle service
  uses about 5 MB of memory and 0% CPU (no polling).
- **Private by default.** Local network only, certificates pinned at pairing,
  config and keys readable only by you.
- **Distribution friendly.** GPL-3.0-or-later, only dependencies already
  packaged in Debian, aiming for inclusion in Debian and Ubuntu.

## Quick install for testing (Ubuntu 24.04 or newer)

Every CI run builds a `duolink-linux-x86_64` bundle. Download it from the
latest run on the Actions tab, then:

```sh
unzip duolink-linux-x86_64.zip && tar xzf duolink-linux-x86_64.tar.gz
sh duolink-linux-x86_64/install.sh
```

That installs into `~/.local/bin` (no sudo), starts the `duolinkd` user
service, and adds Duolink to the app menu.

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
./target/release/duolink messages <id>          # SMS conversations
./target/release/duolink sms <id> +15550100 "running late"
./target/release/duolink-gtk         # the window
```

![Duolink window](docs/screenshots/window.png)

The window shows each phone with its battery, pairing with the code to
compare, the phone's notifications (reply and dismiss), received files and
links, and buttons to send a file, the clipboard or a ping. It only talks to
the service, so you can close it any time.

![Messages in the window](docs/screenshots/messages-list.png)
![A conversation](docs/screenshots/messages-thread.png)

Calls ringing on the phone show at the top with Mute ringer. Messages lists
your SMS conversations (newest first, unread counts); open one to read it and
reply. Texts are kept in the service's memory only, never written to disk on
the computer; the phone stays the source of truth.

For the clipboard, install `wl-clipboard` (Wayland, Ubuntu's default) or
`xclip` (X11). GNOME on Wayland does not let background apps watch the
clipboard, so sending the desktop clipboard to the phone is a command (bind it
to a keyboard shortcut) rather than automatic.

**Bluetooth:** when the phone and computer share no network, Duolink falls
back to Bluetooth for notifications, replies, clipboard, links and pairing.
Pair the phone with the computer once in Bluetooth settings (and allow
Bluetooth in the Duolink app on Android 12+); `duolinkd` then connects on
its own whenever there is no Wi-Fi link, and switches back to Wi-Fi as soon
as it can. Files need Wi-Fi. If the computer never finds Duolink on the
phone, turn Bluetooth off and on again on the phone after installing the app
so BlueZ sees the new service. `--no-bluetooth` turns this off.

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
3. **Android app:** Kotlin, no Google Play Services (done; F-Droid submission to come)
4. **Bluetooth:** RFCOMM link when there is no shared Wi-Fi (done; messages only, files need Wi-Fi)
5. **Phone Link window:** GTK4 window, SMS conversations and call alerts (done); photos and MMS to come
6. **Extras:** call audio through the PC, remote input, phone storage browsing

So far everything is tested between two Duolink instances and between the
Android app's protocol code and `duolinkd` on a JVM (Bluetooth with a Unix
socket standing in for RFCOMM); testing on real phones is still to do.

## License

GPL-3.0-or-later. See [LICENSE](LICENSE).
