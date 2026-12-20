import Foundation
import Security
import Tauri

struct KeyArgs: Decodable {
  let key: String
}

struct SetArgs: Decodable {
  let key: String
  let value: String
}

struct IdArgs: Decodable {
  let id: String
}

/// `value` is left out when there is none (the Rust side reads it as such).
struct MaybeValue: Encodable {
  let value: String?
}

struct LegacyList: Encodable {
  let format: String
  /// Base64 of the previous app's `codeg.servers.v1` (the JSON of its
  /// `[ServerProfile]`).
  let data: String?
}

struct KeychainFailure: Error {
  let status: OSStatus
  let doing: String

  var message: String { "Keychain \(doing) failed (OSStatus \(status))" }
}

/// The app's secrets: Keychain generic passwords of a service of its own.
///
/// `AfterFirstUnlockThisDeviceOnly`: readable whenever the phone has been
/// unlocked once since it started (the app also runs in the background),
/// never synced to iCloud Keychain and never restored onto another phone.
///
/// One item is shared with the app's notification service extension: the
/// computers' push keys (`push.keys`), which it decrypts their pushes with.
/// It lives in the keychain group both name in their entitlements; every
/// other item stays in the app's own group (the first of its
/// `keychain-access-groups`, where items naming no group go).
enum AppKeychain {
  static let service = "app.codeg.mobile.secrets"

  /// The items the extension reads, and the group they live in.
  private static let sharedKeys: Set<String> = ["push.keys"]
  private static let sharedGroup = "9L8S788XMV.app.codeg.ios.shared"

  #if targetEnvironment(simulator)
    // A simulator build without the `application-identifier` entitlement has
    // no Keychain (errSecMissingEntitlement): the value goes to the app's
    // defaults instead, there only. Compiled out of device builds, where the
    // Keychain is the only store. The prefix is not the previous app's
    // `codeg.`, whose keys are erased after the import.
    private static let fallbackPrefix = "app.codeg.mobile.simulator-secret."
  #endif

  private static func query(_ key: String) -> [String: Any] {
    var query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: service,
      kSecAttrAccount as String: key,
      kSecAttrSynchronizable as String: false,
    ]
    #if !targetEnvironment(simulator)
      // A simulator build is signed without the group (and keeps secrets
      // in its defaults when it has no Keychain): the item stays the app's.
      if sharedKeys.contains(key) {
        query[kSecAttrAccessGroup as String] = sharedGroup
      }
    #endif
    return query
  }

  static func get(_ key: String) throws -> String? {
    var query = query(key)
    query[kSecReturnData as String] = true
    query[kSecMatchLimit as String] = kSecMatchLimitOne
    var result: AnyObject?
    let status = SecItemCopyMatching(query as CFDictionary, &result)
    switch status {
    case errSecSuccess:
      guard let data = result as? Data else { return nil }
      return String(data: data, encoding: .utf8)
    case errSecItemNotFound:
      #if targetEnvironment(simulator)
        return UserDefaults.standard.string(forKey: fallbackPrefix + key)
      #else
        return nil
      #endif
    default:
      #if targetEnvironment(simulator)
        if status == errSecMissingEntitlement {
          return UserDefaults.standard.string(forKey: fallbackPrefix + key)
        }
      #endif
      throw KeychainFailure(status: status, doing: "read")
    }
  }

  static func set(_ key: String, _ value: String) throws {
    let data = Data(value.utf8)
    // Add, or update the item in place: never a delete-then-add window in
    // which a failure would lose the value kept before.
    var add = query(key)
    add[kSecValueData as String] = data
    add[kSecAttrAccessible as String] = kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly
    var status = SecItemAdd(add as CFDictionary, nil)
    if status == errSecDuplicateItem {
      let changes: [String: Any] = [
        kSecValueData as String: data,
        kSecAttrAccessible as String: kSecAttrAccessibleAfterFirstUnlockThisDeviceOnly,
      ]
      status = SecItemUpdate(query(key) as CFDictionary, changes as CFDictionary)
    }
    #if targetEnvironment(simulator)
      if status == errSecMissingEntitlement {
        UserDefaults.standard.set(value, forKey: fallbackPrefix + key)
        return
      }
    #endif
    if status != errSecSuccess {
      throw KeychainFailure(status: status, doing: "write")
    }
  }

  static func remove(_ key: String) throws {
    let status = SecItemDelete(query(key) as CFDictionary)
    #if targetEnvironment(simulator)
      UserDefaults.standard.removeObject(forKey: fallbackPrefix + key)
      if status == errSecMissingEntitlement { return }
    #endif
    if status != errSecSuccess && status != errSecItemNotFound {
      throw KeychainFailure(status: status, doing: "delete")
    }
  }
}

/// What the previous iOS app (`codeg-ios`, same bundle id) kept: its server
/// list in the defaults (`codeg.servers.v1`, `ServerStore.swift`) and each
/// server's token as a Keychain generic password (service
/// `com.codeg.ios.server-token`, account the server's UUID, `Keychain.swift`).
enum PreviousApp {
  static let serversKey = "codeg.servers.v1"
  static let tokenService = "com.codeg.ios.server-token"
  /// Every key the previous app wrote to the defaults starts with this.
  static let defaultsPrefix = "codeg."
  #if targetEnvironment(simulator)
    // Where the previous app kept tokens on a simulator without Keychain.
    static let fallbackTokenPrefix = "codeg.token.fallback."
  #endif

  static func list() -> LegacyList {
    let data = UserDefaults.standard.data(forKey: serversKey)
    return LegacyList(format: "ios-user-defaults", data: data?.base64EncodedString())
  }

  static func token(_ id: String) throws -> String? {
    let query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: tokenService,
      kSecAttrAccount as String: id,
      kSecReturnData as String: true,
      kSecMatchLimit as String: kSecMatchLimitOne,
    ]
    var result: AnyObject?
    let status = SecItemCopyMatching(query as CFDictionary, &result)
    if status == errSecSuccess, let data = result as? Data {
      return String(data: data, encoding: .utf8)
    }
    #if targetEnvironment(simulator)
      if let token = UserDefaults.standard.string(forKey: fallbackTokenPrefix + id) {
        return token
      }
      if status == errSecMissingEntitlement { return nil }
    #endif
    if status == errSecSuccess || status == errSecItemNotFound { return nil }
    throw KeychainFailure(status: status, doing: "read the previous app's token")
  }

  static func erase() throws {
    let query: [String: Any] = [
      kSecClass as String: kSecClassGenericPassword,
      kSecAttrService as String: tokenService,
    ]
    let status = SecItemDelete(query as CFDictionary)
    let defaults = UserDefaults.standard
    for key in defaults.dictionaryRepresentation().keys where key.hasPrefix(defaultsPrefix) {
      defaults.removeObject(forKey: key)
    }
    #if targetEnvironment(simulator)
      let tolerated = [errSecSuccess, errSecItemNotFound, errSecMissingEntitlement]
    #else
      let tolerated = [errSecSuccess, errSecItemNotFound]
    #endif
    if !tolerated.contains(status) {
      throw KeychainFailure(status: status, doing: "delete the previous app's tokens")
    }
  }
}

class SecretsPlugin: Plugin {
  @objc public func getSecret(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(KeyArgs.self)
    do {
      invoke.resolve(MaybeValue(value: try AppKeychain.get(args.key)))
    } catch let failure as KeychainFailure {
      invoke.reject(failure.message, code: "storage")
    }
  }

  @objc public func setSecret(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(SetArgs.self)
    do {
      try AppKeychain.set(args.key, args.value)
      invoke.resolve()
    } catch let failure as KeychainFailure {
      invoke.reject(failure.message, code: "storage")
    }
  }

  @objc public func removeSecret(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(KeyArgs.self)
    do {
      try AppKeychain.remove(args.key)
      invoke.resolve()
    } catch let failure as KeychainFailure {
      invoke.reject(failure.message, code: "storage")
    }
  }

  @objc public func legacyList(_ invoke: Invoke) {
    invoke.resolve(PreviousApp.list())
  }

  @objc public func legacyToken(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(IdArgs.self)
    do {
      invoke.resolve(MaybeValue(value: try PreviousApp.token(args.id)))
    } catch let failure as KeychainFailure {
      invoke.reject(failure.message, code: "storage")
    }
  }

  @objc public func legacyErase(_ invoke: Invoke) {
    do {
      try PreviousApp.erase()
      invoke.resolve()
    } catch let failure as KeychainFailure {
      invoke.reject(failure.message, code: "storage")
    } catch {
      invoke.reject("\(error)", code: "storage")
    }
  }
}

@_cdecl("init_plugin_codeg_secrets")
func initPlugin() -> Plugin {
  return SecretsPlugin()
}
