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
| `kdeconnect.telephony` | event (ringing, talking, missedCall), phoneNumber, contactName, isCancel | phone |
| `kdeconnect.telephony.request_mute` | (empty) | computer |
| `kdeconnect.sms.request_conversations` | (empty): newest message of every thread | computer |
| `kdeconnect.sms.request_conversation` | threadID, numberToRequest | computer |
| `kdeconnect.sms.messages` | messages: [{_id, thread_id, body, addresses [{address, name}], date, type, read}], version 2 | phone |
| `kdeconnect.sms.request` | addresses [{address}], messageBody, version 2 | computer |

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

## Calls and SMS

Android reports a ringing call twice, the second time with the number, so
the computer replaces its call notification rather than stacking two. A
call that was ringing and ends without being answered becomes `missedCall`.
`name` in SMS addresses is a Duolink addition (the phone's contact name);
KDE Connect ignores it. SMS is kept in the computer's memory only, at most
200 messages per thread and 500 threads. The phone reports new and sent
texts through a content observer. Only single-recipient SMS can be sent;
MMS is not covered yet.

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

## QR pairing (Duolink only)

The window's "Pair a phone" shows a QR code for
`duolink://pair?v=1&id=<deviceId>&name=<name>&fp=<sha256 of the certificate, hex>&token=<one-time token>&addr=<ip:port,…>`.
The phone dials an address from it (or uses an existing link), checks that the
computer's TLS certificate hashes to `fp` (refusing otherwise), and sends a
normal `kdeconnect.pair` request with an extra `duolinkToken`. The computer
accepts at once if the token is one it issued in the last 5 minutes, and
forgets it after one use. Each side has thus authenticated the other: the
phone by the fingerprint it read off the screen, the computer by the token
that only the phone that saw the screen can know. Other apps ignore the
extra field and fall back to the code check.

## Remembered addresses (Duolink only)

Identity packets may carry `duolinkAddresses`: the sender's own IP literals
(the default-route one and any Tailscale or other private-network one). Each
side stores, per paired device, where it reached it and those addresses
combined with the device's `tcpPort`, newest first, at most 6. While a paired
device has no link, both sides dial these every 60 seconds (and on a network
change or `duolink refresh`). Only private ranges are taken from the packet
(10/8, 172.16/12, 192.168/16, 100.64/10, fc00::/7), so a peer cannot point us
at public hosts. Other apps ignore the field. See [anywhere.md](anywhere.md).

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
- [ ] Calls and SMS with KDE Connect Android (it may send MMS threads too)
- [ ] Bluetooth: BlueZ connects the profile to the phone, link survives Wi-Fi off/on
