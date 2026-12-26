// A computer's push, as the phone receives it: an RFC 8291 message
// (aes128gcm, RFC 8188) sealed to the key the phone gave that computer.
// The phone keeps one key per computer (`push.keys`, written by the app's
// Rust: `codeg_mobile_core::push::keys`), and tries each: the one that opens
// a push tells which computer sent it.

import CryptoKit
import Foundation

/// One computer's key, as `push.keys` holds it (base64url, no padding).
public struct PushKey: Decodable, Equatable {
  /// The computer's name in the app: the notification's title.
  public let name: String
  /// The private scalar (32 bytes).
  public let d: String
  /// The public point the computer encrypts to (65 bytes, uncompressed).
  public let p: String
  /// The auth secret (16 bytes).
  public let auth: String

  public init(name: String, d: String, p: String, auth: String) {
    self.name = name
    self.d = d
    self.p = p
    self.auth = auth
  }
}

/// `push.keys`: `{"v":1,"hosts":{"<record id>":{name,d,p,auth}}}`.
public struct KeyRing: Decodable {
  public let v: Int
  public let hosts: [String: PushKey]

  public init(hosts: [String: PushKey]) {
    self.v = 1
    self.hosts = hosts
  }

  public static func parse(_ data: Data) -> KeyRing? {
    guard let ring = try? JSONDecoder().decode(KeyRing.self, from: data), ring.v == 1 else {
      return nil
    }
    return ring
  }
}

public enum Base64URL {
  /// Base64url or base64, padded or not (APNs carries what the gateway
  /// was given).
  public static func decode(_ text: String) -> Data? {
    var standard = text.trimmingCharacters(in: .whitespacesAndNewlines)
      .replacingOccurrences(of: "-", with: "+")
      .replacingOccurrences(of: "_", with: "/")
    while standard.count % 4 != 0 {
      standard.append("=")
    }
    return Data(base64Encoded: standard)
  }
}

public enum Aes128Gcm {
  private static let saltLength = 16
  private static let pointLength = 65
  private static let tagLength = 16

  /// The plaintext of `body` (salt ‖ rs ‖ idlen ‖ sender key ‖ one
  /// record), when `key` opens it; nil otherwise.
  public static func open(_ body: Data, with key: PushKey) -> Data? {
    let body = [UInt8](body)
    guard
      let d = Base64URL.decode(key.d), d.count == 32,
      let auth = Base64URL.decode(key.auth), auth.count == 16,
      let receiver = try? P256.KeyAgreement.PrivateKey(rawRepresentation: d)
    else { return nil }
    let header = saltLength + 4 + 1
    guard body.count >= header + pointLength + tagLength + 1 else { return nil }
    let salt = Data(body[0..<saltLength])
    let recordSize =
      Int(body[16]) << 24 | Int(body[17]) << 16 | Int(body[18]) << 8 | Int(body[19])
    let idLength = Int(body[20])
    guard idLength == pointLength else { return nil }
    let senderBytes = Data(body[header..<(header + pointLength)])
    let sealed = Data(body[(header + pointLength)...])
    // One record, as a push is: it must fit the record size.
    guard sealed.count > tagLength, sealed.count <= recordSize,
      let sender = try? P256.KeyAgreement.PublicKey(x963Representation: senderBytes),
      let shared = try? receiver.sharedSecretFromKeyAgreement(with: sender)
    else { return nil }
    let receiverPoint = receiver.publicKey.x963Representation
    var keyInfo = Data("WebPush: info\u{0}".utf8)
    keyInfo.append(receiverPoint)
    keyInfo.append(senderBytes)
    let ikm = shared.hkdfDerivedSymmetricKey(
      using: SHA256.self, salt: auth, sharedInfo: keyInfo, outputByteCount: 32)
    let cek = HKDF<SHA256>.deriveKey(
      inputKeyMaterial: ikm, salt: salt, info: Data("Content-Encoding: aes128gcm\u{0}".utf8),
      outputByteCount: 16)
    let nonce = HKDF<SHA256>.deriveKey(
      inputKeyMaterial: ikm, salt: salt, info: Data("Content-Encoding: nonce\u{0}".utf8),
      outputByteCount: 12)
    guard
      let gcmNonce = try? AES.GCM.Nonce(data: nonce.withUnsafeBytes { Data($0) }),
      let box = try? AES.GCM.SealedBox(
        nonce: gcmNonce, ciphertext: sealed.dropLast(tagLength), tag: sealed.suffix(tagLength)),
      let record = try? AES.GCM.open(box, using: cek)
    else { return nil }
    // The last record: the plaintext, 0x02, then zeros.
    guard let end = record.lastIndex(where: { $0 != 0 }), record[end] == 0x02 else {
      return nil
    }
    return Data(record[record.startIndex..<end])
  }
}

/// What a push says: `{v:1, hostId?, kind, conversationId?, title?, agent?,
/// reason?, source?, at}`. `title`, `agent` and `source` are left out when
/// the person chose to hide the content.
public struct PushPayload: Equatable {
  public enum Kind: String, CaseIterable {
    case turnComplete = "turn_complete"
    case permissionRequest = "permission_request"
    case questionRequest = "question_request"
    case error = "error"
    case test = "test"
  }

  public let kind: Kind
  /// The conversation on the computer; nil only for a test push.
  public let conversationId: Int64?
  public let title: String?
  public let agent: String?
  /// Set when the question is what a stopped conversation goes on with: why
  /// what it ran on can't be used.
  public let reason: String?
  /// The name of what it ran on.
  public let source: String?

  /// Nil for anything else: another version, a field of the wrong shape.
  public static func parse(_ data: Data) -> PushPayload? {
    guard let object = try? JSONSerialization.jsonObject(with: data) as? [String: Any],
      (object["v"] as? NSNumber)?.intValue == 1,
      let kindName = object["kind"] as? String,
      let kind = Kind(rawValue: kindName)
    else { return nil }
    var conversationId: Int64?
    if let number = object["conversationId"] as? NSNumber,
      CFGetTypeID(number) != CFBooleanGetTypeID(),
      number.int64Value > 0, number.doubleValue == Double(number.int64Value)
    {
      conversationId = number.int64Value
    } else if kind != .test {
      return nil
    }
    func text(_ name: String) -> String? {
      guard let value = object[name] as? String else { return nil }
      let trimmed = value.trimmingCharacters(in: .whitespacesAndNewlines)
      return trimmed.isEmpty ? nil : trimmed
    }
    return PushPayload(
      kind: kind, conversationId: conversationId, title: text("title"), agent: text("agent"),
      reason: text("reason"), source: text("source"))
  }

  /// The localized text's key (`Localizable.xcstrings`), and the name to put
  /// in it (`%@`) when the key takes one.
  public var textKey: (key: String, name: String?) {
    let base: String
    switch kind {
    case .turnComplete: base = "PUSH_TURN_COMPLETE"
    case .permissionRequest: base = "PUSH_PERMISSION_REQUEST"
    case .questionRequest:
      if let reason = reason { return stopKey(reason) }
      base = "PUSH_QUESTION_REQUEST"
    case .error: base = "PUSH_ERROR"
    case .test: return ("PUSH_TEST", nil)
    }
    if let agent = agent {
      return (base, agent)
    }
    return (base + "_GENERIC", nil)
  }

  private func stopKey(_ reason: String) -> (key: String, name: String?) {
    guard let source = source else { return ("PUSH_STOP_GENERIC", nil) }
    switch reason {
    case "usage_limit": return ("PUSH_STOP_LIMIT", source)
    case "no_balance": return ("PUSH_STOP_BALANCE", source)
    case "signed_out": return ("PUSH_STOP_SIGN_IN", source)
    // One newer than this app too.
    default: return ("PUSH_STOP_UNUSABLE", source)
    }
  }
}

/// A push opened: the computer that sent it (its record id), its key, and
/// what it says.
public struct OpenedPush {
  public let hostId: String
  public let key: PushKey
  public let payload: PushPayload
}

/// Tries every computer's key on `body`. Nil when none opens it, or what
/// it opens is not a push the phone can read.
public func openPush(_ body: Data, ring: KeyRing) -> OpenedPush? {
  for (hostId, key) in ring.hosts.sorted(by: { $0.key < $1.key }) {
    guard let plaintext = Aes128Gcm.open(body, with: key) else { continue }
    guard let payload = PushPayload.parse(plaintext) else { return nil }
    return OpenedPush(hostId: hostId, key: key, payload: payload)
  }
  return nil
}
