// The app's notification service extension: every push of a computer
// comes to it before it is shown (`mutable-content`). It opens the push
// with the key the app gave that computer (the app's keychain group shared
// with this extension, `push.keys`) and words it in the phone's language:
// the computer's name as the title, the conversation's title (when the
// push carries it) under it, and what happened.
//
// A push it cannot open (the computer was removed from the app, or the
// keys cannot be read) is shown as APNs brought it: the generic text the
// app's `Localizable.xcstrings` gives `PUSH_TITLE` / `PUSH_FALLBACK`. iOS
// does not let an extension drop a notification without an entitlement
// Apple grants on request.

import Foundation
import PushCrypto
import Security
import UserNotifications

/// Where the app keeps the computers' keys: its secure store's service,
/// the item's account, and the keychain group the app and this extension
/// share (both entitlements name it).
private let keychainService = "app.codeg.mobile.secrets"
private let keysAccount = "push.keys"
private let sharedGroup = "9L8S788XMV.app.codeg.ios.shared"

final class NotificationService: UNNotificationServiceExtension {
  private var contentHandler: ((UNNotificationContent) -> Void)?
  private var fallback: UNNotificationContent?

  override func didReceive(
    _ request: UNNotificationRequest,
    withContentHandler contentHandler: @escaping (UNNotificationContent) -> Void
  ) {
    self.contentHandler = contentHandler
    fallback = request.content
    guard
      let sealed = request.content.userInfo["e"] as? String,
      let body = Base64URL.decode(sealed),
      let ring = readKeyRing(),
      let opened = openPush(body, ring: ring),
      let content = request.content.mutableCopy() as? UNMutableNotificationContent
    else {
      finish(request.content)
      return
    }
    let payload = opened.payload
    content.title = opened.key.name
    content.subtitle = payload.kind == .test ? "" : (payload.title ?? "")
    content.body = text(for: payload)
    let conversation = payload.conversationId.map(String.init) ?? "test"
    content.threadIdentifier = "\(opened.hostId):\(conversation)"
    var info: [AnyHashable: Any] = ["host": opened.hostId]
    if let conversationId = payload.conversationId {
      info["conversationId"] = NSNumber(value: conversationId)
    }
    if payload.kind == .test {
      // Shown even over that computer's page (`Push.swift`, `willPresent`).
      info["test"] = true
    }
    content.userInfo = info
    finish(content)
  }

  /// Out of time: the push as APNs brought it.
  override func serviceExtensionTimeWillExpire() {
    if let fallback = fallback {
      finish(fallback)
    }
  }

  private func finish(_ content: UNNotificationContent) {
    guard let handler = contentHandler else { return }
    contentHandler = nil
    handler(content)
  }
}

private func text(for payload: PushPayload) -> String {
  let (key, agent) = payload.textKey
  let template = NSLocalizedString(key, comment: "")
  guard let agent = agent else { return template }
  return String(format: template, agent)
}

/// The computers' keys, if the app has written them and the phone has been
/// unlocked since it started.
private func readKeyRing() -> KeyRing? {
  let query: [String: Any] = [
    kSecClass as String: kSecClassGenericPassword,
    kSecAttrService as String: keychainService,
    kSecAttrAccount as String: keysAccount,
    kSecAttrAccessGroup as String: sharedGroup,
    kSecReturnData as String: true,
    kSecMatchLimit as String: kSecMatchLimitOne,
  ]
  var result: AnyObject?
  guard SecItemCopyMatching(query as CFDictionary, &result) == errSecSuccess,
    let data = result as? Data
  else { return nil }
  return KeyRing.parse(data)
}
