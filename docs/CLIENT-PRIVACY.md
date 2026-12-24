# Privacy Policy

Codeg Client, the Codeg app for iOS and Android, connects to Codeg running on your own computer or server and shows its interface.

The app does not track you and has no analytics or advertising SDKs. The only data it collects is for the optional SpaceRing sign-in, described below. The computers you add are kept on your device. Their access credentials are kept in the iOS Keychain on iOS; on Android they are encrypted with a key held in the Android Keystore and stored in the app's private storage.

**Your computer.** Projects, conversations, messages, files, terminal output and related activity are exchanged with the Codeg computer you add. How that data is handled depends on that computer and on the services you configure on it, such as model providers and code hosting.

**Relay.** When you connect through the Codeg relay (relay.codeg.app) instead of directly, the connection between your phone and your computer is end-to-end encrypted: the relay forwards it but cannot read it. While it forwards a connection, the relay sees network information such as IP addresses.

**Push notifications.** When the app starts, it obtains a push token from Apple (APNs) or Google (Firebase Cloud Messaging). Only when you turn notifications on for a computer and notifications are allowed does the app register the token with the Codeg push gateway (push.codeg.app), which seals it into a handle. The gateway has no database and does not log tokens or handles. The phone keeps the token and the handle in its secure storage, and gives the handle only to the computers you turn notifications on for, while notifications are allowed. Notification contents are encrypted on your computer and decrypted on your phone, so neither the gateway nor Apple or Google can read them.

**SpaceRing account.** If you choose to add computers from your SpaceRing account, you sign in on spacering.net. To identify the sign-in, the app sends SpaceRing an installation ID made by the app, the platform (iOS or Android) and the device's name; SpaceRing keeps them with your account to show your signed-in devices, as described in SpaceRing's own privacy policy. The app keeps the sign-in token on your device to list your computers. Signing out removes it from the device.

**Camera.** The camera is used only to scan pairing codes. Images are processed on your device and never leave it.

**Microphone.** The microphone is used only while you record for voice input. The recording is sent to the Codeg computer you are connected to, which turns it into text itself, or sends it to the cloud speech recognition provider set up on it. The app does not keep recordings.

If you contact the developer for support, information you provide in that communication may be used to respond to your request.

Contact: https://github.com/spacering-net/codeg/issues
