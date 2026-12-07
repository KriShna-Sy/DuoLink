# Staying connected away from home

On the same Wi-Fi, Duolink finds your phone by itself. When the phone and the
computer are on different networks (the phone on mobile data, the computer at
home or at work), they need a private network between them. Duolink does not
run a cloud service of its own; it uses [Tailscale](https://tailscale.com),
which is free for personal use (up to 100 devices), end-to-end encrypted
(WireGuard), and has open-source clients. Duolink's own TLS encryption and
pairing still apply on top.

## Set up (once, about 5 minutes)

1. **Computer:** install Tailscale and sign in:

   ```sh
   curl -fsSL https://tailscale.com/install.sh | sh
   sudo tailscale up
   ```

   Open the link it prints and sign in (Google, Microsoft, GitHub or Apple
   account, or an email).
2. **Phone:** install Tailscale (Play Store or F-Droid), open it, and sign in
   with **the same account**. Leave it switched on.
3. **Pair once**, either at home on the same Wi-Fi as usual, or from anywhere
   by scanning the QR code in the Duolink window (the code includes the
   computer's Tailscale address).

That's it. Each side now remembers the other's addresses, including its
Tailscale one, and tries them every minute and whenever the phone changes
network, so the link comes back by itself at any distance. Files work too.

To check: `tailscale status` on the computer lists the phone, and
`duolink devices` lists the addresses Duolink redials ("redials:") (the `100.x.y.z` one
is Tailscale).

## Notes

- Nothing else needs opening: no router or firewall changes.
- Battery: Tailscale on Android costs little; Duolink only dials while the
  computer is unreachable, once a minute.
- Prefer to run everything yourself? [Headscale](https://headscale.net) is a
  free, self-hosted server for the same Tailscale apps.
- Any other VPN that gives both devices a private address (WireGuard,
  ZeroTier, your own) works the same way, as long as the addresses are in a
  private range (10/8, 172.16/12, 192.168/16, 100.64/10 or fc00::/7).
