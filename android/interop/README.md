# Interop check

`Interop.kt` plays the phone using the app's own `Proto` and `KeyMaker` code,
on a plain JVM, against a real `duolinkd`. It checks, in both connection
directions: the TLS roles, identity exchange, that both sides compute the
same pairing code, notifications and replies, battery, and file transfers
both ways with certificate checks.

Run it with `scripts/interop.sh` (see the script header for requirements).
