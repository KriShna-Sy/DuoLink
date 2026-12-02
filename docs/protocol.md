# Protocol notes

Duolink implements the KDE Connect protocol, version 8. This page records how
the handshake works as implemented here, and what still needs checking
against real KDE Connect peers.

## Discovery

Each device sends its identity packet as one UDP datagram to
`255.255.255.255:1716` at start-up (and on `duolink refresh`). A device that
hears it opens a TCP connection to the sender's address at the `tcpPort` in
the packet. Duolink listens on the first free TCP port in 1716-1764.

## Handshake

1. The side that opened TCP sends its identity packet in plaintext, one line.
2. TLS starts. The side that **opened** the TCP connection is the TLS
   **server**; the side that accepted it is the TLS client. Both present
   their self-signed certificate (CN = device id).
3. Over TLS both send their identity again (protocol 8). The device id must
   match the plaintext one. Peers below protocol 8 are refused.

Certificates are not checked against any CA. Instead, pairing pins the
peer's certificate; a paired device that later shows a different certificate
is refused until the user unpairs and pairs again.

## Packets

Newline-terminated JSON: `{"id": <ms timestamp>, "type": "...", "body": {...}}`.

| Type | Body | Direction |
| --- | --- | --- |
| `kdeconnect.identity` | deviceId, deviceName, deviceType, protocolVersion, incoming/outgoingCapabilities, tcpPort | both |
| `kdeconnect.pair` | `pair` (bool), `timestamp` (seconds, on the request) | both |
| `kdeconnect.ping` | optional `message` | both |
| `kdeconnect.battery` | currentCharge, isCharging, thresholdEvent | phone to PC |
| `kdeconnect.notification` | id, appName, title, text, isClearable, isCancel, silent, requestReplyId | phone to PC |
| `kdeconnect.notification.request` | `request: true` (send all) or `cancel: <id>` (dismiss) | PC to phone |
| `kdeconnect.notification.reply` | requestReplyId, message | PC to phone |
| `kdeconnect.clipboard` | content | both |
| `kdeconnect.clipboard.connect` | content, timestamp (ms; 0 = nothing to sync) | both, on connect |
| `kdeconnect.share.request` | filename + payload, or url, or text | both |

Packets other than `pair` from unpaired devices are ignored. Lines over 4 MiB
(8 KiB before TLS) drop the connection.

## File transfers

A packet with a payload carries `payloadSize` and
`payloadTransferInfo: {"port": N}`. The sender listens on a port in
1739-1764; the receiver connects and the **sender is the TLS server**. Both
ends check the certificate equals the main link's. Files are written to a
hidden `.name.duolink-part` file and renamed when complete; names are
stripped of paths and control characters, and an existing file is never
overwritten (`photo (2).jpg`). Only http and https links are accepted.

## Bluetooth (Duolink only)

KDE Connect's own Bluetooth transport multiplexes channels and is not used.
Duolink's is simpler: the phone runs an RFCOMM service with UUID
`1b6c3f6e-2f0a-4d3e-9c8d-5d0e1a7b2c41`, and the computer connects to it
through a BlueZ profile (client role) on phones paired in Bluetooth settings.
Over that socket the handshake is exactly the TCP one: the computer opened
the connection, so it sends its identity in plaintext and is the TLS
server. The same certificates are pinned. Payload packets are refused over
Bluetooth (files need a network link). When a LAN link to the same device
comes up, it replaces the Bluetooth link on both sides; a LAN link is never
replaced by Bluetooth. The computer retries every 60 seconds, and right away
when a link drops or `duolink refresh` runs, while a paired device has no link.

## Pairing code

SHA-256 over both certificates' SubjectPublicKeyInfo (the byte-wise larger
one first), then the request's timestamp as decimal text; the first 4 bytes
as 8 upper-case hex digits.

## To verify with real devices

- [ ] Pairing code matches the one KDE Connect Android shows
- [ ] KDE Connect Android connects and stays connected
- [ ] Battery packets arrive from the phone
- [ ] Simultaneous connection from both sides does not drop both links
- [ ] Notifications, reply and dismiss with KDE Connect Android
- [ ] File transfer direction and TLS roles match KDE Connect Android
- [ ] Bluetooth: BlueZ connects the profile to the phone, link survives Wi-Fi off/on
