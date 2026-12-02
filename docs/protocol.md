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
