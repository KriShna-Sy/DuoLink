# Duolink for Android

A small Kotlin app with no AndroidX, no Google Play Services and no
analytics: only the Android framework and the Kotlin standard library.

What it does:

- Finds computers running Duolink or KDE Connect on the same Wi-Fi, or
  connects by IP address
- Pairs by scanning the QR code the computer shows (built-in scanner, or
  your camera app), or after you compare an 8-character code on both screens
- Mirrors your notifications to the computer (after you allow notification
  access), with quick reply and dismiss from the computer
- Sends battery level
- Share > "Send to computer" for files, links and text
- Receives files into Downloads, links as a tap-to-open notification, and
  text and clipboard from the computer onto the phone's clipboard
- "Send clipboard" button (Android only lets apps read the clipboard while
  they are on screen)
- Calls and texts, after you tap "Allow calls and messages": tells the
  computer who is calling (and mutes the ringer when asked), shares your SMS
  conversations, and sends texts you write on the computer. It needs phone,
  call log, contacts and SMS permissions; nothing is read before you allow
  them. Because of the SMS permissions this app is meant for F-Droid or
  direct install, not Google Play.
- Bluetooth link when there is no shared Wi-Fi (messages only)

## Build

```sh
cd android
./gradlew assembleRelease
```

CI builds two APKs on every push; download them from the artifacts of the
latest CI run:

- **duolink-android-apk** (full): everything, including notification
  mirroring and text messages.
- **duolink-android-lite-apk** (lite): leaves out notification access, SMS
  and the call log. In some countries (India, Singapore and others) Google
  Play Protect blocks installing an APK from a browser or file manager when
  it asks for those, with "App blocked to protect your device". The lite
  build installs there; calls still show on the computer, without the
  number. Locally: `./gradlew assembleFullRelease` or `assembleLiteRelease`.

Needs Android 8.0 (API 26) or newer.
