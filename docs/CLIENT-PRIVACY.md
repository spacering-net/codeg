# Privacy Policy

*Codeg for Android and Codeg Client for iPhone and iPad. Last updated: December 25, 2026.*

Codeg, the mobile app for Android and iOS (Codeg Client on the App Store), connects to Codeg running on your own computer or server and shows its interface.

The app does not track you and has no analytics or advertising SDKs. The only data it collects is what push notifications and the optional SpaceRing sign-in need, described below. The computers you add are kept on your device. Their access credentials are kept in the iOS Keychain on iOS; on Android they are encrypted with a key held in the Android Keystore and stored in the app's private storage.

**Your computer.** Projects, conversations, messages, files, terminal output and related activity are exchanged with the Codeg computer you add. How that data is handled depends on that computer and on the services you configure on it, such as model providers and code hosting.

**Relay.** When you connect through the Codeg relay (relay.codeg.app) instead of directly, the connection between your phone and your computer is end-to-end encrypted: the relay forwards it but cannot read it. While it forwards a connection, the relay sees network information such as IP addresses.

**Push notifications.** When the app starts, it obtains a push token from Apple (APNs) or Google (Firebase Cloud Messaging). On Android, Firebase makes an installation ID for this, which serves as the token, and receives the app's version and the phone's model and Android version with it. Only when you turn notifications on for a computer and notifications are allowed does the app register the token with the Codeg push gateway (push.codeg.app), which seals it into a handle. The gateway has no database and does not log tokens or handles. The phone keeps the token and the handle in the app's private storage, and gives the handle only to the computers you turn notifications on for, while notifications are allowed. Notification contents are encrypted on your computer and decrypted on your phone, so neither the gateway nor Apple or Google can read them.

**SpaceRing account.** If you choose to add computers from your SpaceRing account, you sign in on spacering.net. To identify the sign-in, the app sends SpaceRing an installation ID made by the app, the platform (iOS or Android) and the device's name; SpaceRing keeps them with your account to show your signed-in devices, as described in SpaceRing's own privacy policy. The app keeps the sign-in token on your device to list your computers. Signing out removes it from the device.

**Camera.** The camera is used only to scan pairing codes. Images are processed on your device and never leave it.

**Microphone.** The microphone is used only while you record for voice input. The recording is sent to the Codeg computer you are connected to, which turns it into text itself, or sends it to the cloud speech recognition provider set up on it. The app does not keep recordings.

**Keeping and deleting data.** The app's developer has no copy of the computers you add or of anything you do on them. Removing a computer in the app also removes your phone from that computer's list of devices, and deletes the computer's credentials from your phone. If the computer can't be reached then, the app keeps the credentials in secure storage only to finish this later: it deletes them once that succeeds, or when it next tries after 90 days. On Android, uninstalling the app deletes everything it stored on the phone. SpaceRing deletes the record of an app sign-in 30 days after the sign-out reaches it, or 60 days after the sign-in was last used.

**Deleting your SpaceRing account.** Write to [privacy@spacering.net](mailto:privacy@spacering.net), from the email address of the account if you can. Your name, email address, picture, sign-in methods, sessions, app sign-ins and computer list are deleted; the ring number is retired and never given to anyone else, and SpaceRing's security log is kept for 12 months. You can ask the same way to have only some of this data deleted. The app works without a SpaceRing account. See also [SpaceRing's privacy policy](https://spacering.net/privacy/).

If you contact the developer for support, information you provide in that communication may be used to respond to your request.

Contact: [privacy@spacering.net](mailto:privacy@spacering.net) or https://github.com/spacering-net/codeg/issues
