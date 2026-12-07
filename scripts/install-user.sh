#!/bin/sh
# Installs a Duolink Linux bundle (from CI) for the current user only:
# binaries in ~/.local/bin, a user service, and a menu entry. No sudo.
# Needs Ubuntu 24.04 or newer (GTK 4.14, libadwaita 1.5).
set -eu
here=$(cd "$(dirname "$0")" && pwd)
bin="$HOME/.local/bin"
mkdir -p "$bin" "$HOME/.config/systemd/user" "$HOME/.local/share/applications"
install -m755 "$here/duolinkd" "$here/duolink" "$here/duolink-gtk" "$bin/"
sed "s|/usr/bin/duolinkd|$bin/duolinkd|" "$here/duolinkd.service" > "$HOME/.config/systemd/user/duolinkd.service"
sed "s|^Exec=duolink-gtk|Exec=$bin/duolink-gtk|" "$here/io.github.krishnasy.Duolink.desktop" \
  > "$HOME/.local/share/applications/io.github.krishnasy.Duolink.desktop"
systemctl --user daemon-reload
systemctl --user enable --now duolinkd
systemctl --user restart duolinkd
echo "Duolink installed. Open \"Duolink\" from the app menu, or run: $bin/duolink-gtk"
if command -v ufw >/dev/null 2>&1 && ufw status 2>/dev/null | grep -q "Status: active"; then
  echo "Your firewall is on. Allow Duolink with:"
  echo "  sudo ufw allow 1716:1764/tcp && sudo ufw allow 1716/udp"
fi
