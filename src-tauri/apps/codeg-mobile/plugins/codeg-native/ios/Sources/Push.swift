// Push notifications on iOS (see `src/lib.rs`): the system's permission,
// the APNs device token, the notifications tapped, and which computer is
// on screen. The pushes themselves are decrypted and worded by the app's
// notification service extension (`gen/apple/NotificationService`), which
// hands each one the computer's record id and conversation (`userInfo`).
//
// tao's app delegate has no remote-notification callbacks: the two APNs
// answers are added to its class when the plugin is made, while the app
// launches and before the application has its delegate; the token is asked
// for once it has (`registerOnceLaunched`). The notification center's
// delegate is set when the plugin is made too, so a tap that launched the
// app is delivered (and kept until the app's Rust listens).

import ObjectiveC
import Tauri
import UIKit
import UserNotifications

struct PushHandlerArgs: Decodable {
  let handler: Channel
}

struct OpenHostArgs: Decodable {
  let host: String?
}

struct PushOpenEvent: Encodable {
  let host: String
  let conversationId: Int64?
}

/// Says only that the token changed: `pushState` says what it is.
struct PushTokenEvent: Encodable {}

/// The class name of tao's app delegate, should the delegate not be set
/// yet when the plugin is made.
private let appDelegateClass = "AppDelegate"

final class PushCenter: NSObject, UNUserNotificationCenterDelegate {
  static let shared = PushCenter()

  // All on the main thread.
  /// The device token (hex), once APNs gave it.
  private var token: String?
  private var tokenHandler: Channel?
  private var openHandler: Channel?
  /// A tap that came before the open handler was set (the one that
  /// launched the app).
  private var pendingOpen: PushOpenEvent?
  /// The computer whose page is on screen.
  private var openHost: String?

  /// Done once, when the plugin is made (`initPlugin`).
  func start() {
    UNUserNotificationCenter.current().delegate = self
    onMain {
      self.addTokenCallbacks()
      self.registerOnceLaunched()
    }
  }

  /// Asks APNs for the device token once tao's app delegate is in place:
  /// the plugin is made before `UIApplicationMain` sets it, and APNs's
  /// answer to a request made then never reaches the callbacks.
  private func registerOnceLaunched() {
    if UIApplication.shared.delegate != nil {
      UIApplication.shared.registerForRemoteNotifications()
      return
    }
    var observer: NSObjectProtocol?
    observer = NotificationCenter.default.addObserver(
      forName: UIApplication.didFinishLaunchingNotification, object: nil, queue: .main
    ) { _ in
      if let observer = observer {
        NotificationCenter.default.removeObserver(observer)
      }
      UIApplication.shared.registerForRemoteNotifications()
    }
  }

  // MARK: The APNs device token

  private func addTokenCallbacks() {
    let delegateClass: AnyClass? = UIApplication.shared.delegate.flatMap { object_getClass($0) }
    guard let cls = delegateClass ?? NSClassFromString(appDelegateClass) else { return }
    let registered: @convention(block) (AnyObject, UIApplication, Data) -> Void = { _, _, data in
      let hex = data.map { String(format: "%02x", $0) }.joined()
      PushCenter.shared.received(token: hex)
    }
    let failed: @convention(block) (AnyObject, UIApplication, NSError) -> Void = { _, _, error in
      NSLog("Codeg: APNs registration failed: %@", error.localizedDescription)
    }
    add(
      to: cls,
      NSSelectorFromString("application:didRegisterForRemoteNotificationsWithDeviceToken:"),
      unsafeBitCast(registered, to: AnyObject.self))
    add(
      to: cls,
      NSSelectorFromString("application:didFailToRegisterForRemoteNotificationsWithError:"),
      unsafeBitCast(failed, to: AnyObject.self))
  }

  /// Gives `cls` the method `selector` (`application`, one object); one it
  /// has already runs first, then `block`.
  private func add(to cls: AnyClass, _ selector: Selector, _ block: AnyObject) {
    typealias Callback = @convention(c) (AnyObject, Selector, UIApplication, AnyObject) -> Void
    let ours = imp_implementationWithBlock(block)
    if let method = class_getInstanceMethod(cls, selector) {
      let original = unsafeBitCast(method_getImplementation(method), to: Callback.self)
      let theirs = unsafeBitCast(ours, to: Callback.self)
      let both: @convention(block) (AnyObject, UIApplication, AnyObject) -> Void = {
        delegate, application, value in
        original(delegate, selector, application, value)
        theirs(delegate, selector, application, value)
      }
      method_setImplementation(method, imp_implementationWithBlock(both))
    } else {
      class_addMethod(cls, selector, ours, "v@:@@")
    }
  }

  private func received(token: String) {
    onMain {
      guard token != self.token else { return }
      self.token = token
      try? self.tokenHandler?.send(PushTokenEvent())
    }
  }

  // MARK: The permission

  /// `{permission, platform: "apns", token?, env}`.
  func state(_ done: @escaping ([String: Any]) -> Void) {
    UNUserNotificationCenter.current().getNotificationSettings { settings in
      let permission: String
      switch settings.authorizationStatus {
      case .authorized, .provisional, .ephemeral: permission = "granted"
      case .denied: permission = "denied"
      case .notDetermined: permission = "prompt"
      @unknown default: permission = "denied"
      }
      self.onMain {
        var answer: [String: Any] = [
          "permission": permission, "platform": "apns", "env": apsEnvironment(),
        ]
        if let token = self.token {
          answer["token"] = token
        }
        done(answer)
      }
    }
  }

  /// The system's question (only asked once; later it answers at once),
  /// then `state`.
  func requestPermission(_ done: @escaping ([String: Any]) -> Void) {
    UNUserNotificationCenter.current().requestAuthorization(options: [.alert, .sound, .badge]) {
      granted, _ in
      if granted {
        self.onMain { UIApplication.shared.registerForRemoteNotifications() }
      }
      self.state(done)
    }
  }

  func setTokenHandler(_ handler: Channel) {
    onMain { self.tokenHandler = handler }
  }

  // MARK: Taps

  func setOpenHandler(_ handler: Channel) {
    onMain {
      self.openHandler = handler
      if let open = self.pendingOpen {
        self.pendingOpen = nil
        try? handler.send(open)
      }
    }
  }

  func setOpenHost(_ host: String?) {
    onMain { self.openHost = host }
  }

  /// A notification of the computer on screen is not shown while the app
  /// is in the foreground: the page tells of it itself.
  func userNotificationCenter(
    _ center: UNUserNotificationCenter, willPresent notification: UNNotification,
    withCompletionHandler completionHandler: @escaping (UNNotificationPresentationOptions) -> Void
  ) {
    let info = notification.request.content.userInfo
    let host = info["host"] as? String
    // A test push is what the person just asked for: shown on any page.
    let test = (info["test"] as? Bool) == true
    onMain {
      let active = UIApplication.shared.applicationState == .active
      if active, !test, let host = host, host == self.openHost {
        completionHandler([])
      } else {
        completionHandler([.banner, .list, .sound])
      }
    }
  }

  func userNotificationCenter(
    _ center: UNUserNotificationCenter, didReceive response: UNNotificationResponse,
    withCompletionHandler completionHandler: @escaping () -> Void
  ) {
    let info = response.notification.request.content.userInfo
    // A notification the extension could not read names no computer: it
    // only brings the app up.
    guard response.actionIdentifier == UNNotificationDefaultActionIdentifier,
      let host = info["host"] as? String
    else {
      completionHandler()
      return
    }
    let conversationId = (info["conversationId"] as? NSNumber)?.int64Value
    let open = PushOpenEvent(host: host, conversationId: conversationId)
    onMain {
      if let handler = self.openHandler {
        try? handler.send(open)
      } else {
        self.pendingOpen = open
      }
      completionHandler()
    }
  }

  private func onMain(_ work: @escaping () -> Void) {
    if Thread.isMainThread {
      work()
    } else {
      DispatchQueue.main.async(execute: work)
    }
  }
}

/// `sandbox` for a development-signed build (its provisioning profile says
/// `aps-environment: development`; the simulator has none), `production`
/// for TestFlight and the App Store (no profile in the app, or a
/// distribution one).
private func apsEnvironment() -> String {
  #if targetEnvironment(simulator)
    return "sandbox"
  #else
    guard
      let url = Bundle.main.url(forResource: "embedded", withExtension: "mobileprovision"),
      let data = try? Data(contentsOf: url),
      let text = String(data: data, encoding: .isoLatin1),
      let start = text.range(of: "<?xml"),
      let end = text.range(of: "</plist>", range: start.upperBound..<text.endIndex),
      let xml = text[start.lowerBound..<end.upperBound].data(using: .isoLatin1),
      let profile = try? PropertyListSerialization.propertyList(from: xml, format: nil)
        as? [String: Any],
      let entitlements = profile["Entitlements"] as? [String: Any],
      let environment = entitlements["aps-environment"] as? String
    else {
      return "production"
    }
    return environment == "development" ? "sandbox" : "production"
  #endif
}

extension CodegNativePlugin {
  /// `{permission, platform, token?, env}`.
  @objc public func pushState(_ invoke: Invoke) throws {
    PushCenter.shared.state { invoke.resolve($0) }
  }

  @objc public func requestPushPermission(_ invoke: Invoke) throws {
    PushCenter.shared.requestPermission { invoke.resolve($0) }
  }

  @objc public func setPushTokenHandler(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(PushHandlerArgs.self)
    PushCenter.shared.setTokenHandler(args.handler)
    invoke.resolve()
  }

  @objc public func setPushOpenHandler(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(PushHandlerArgs.self)
    PushCenter.shared.setOpenHandler(args.handler)
    invoke.resolve()
  }

  @objc public func setOpenHost(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(OpenHostArgs.self)
    PushCenter.shared.setOpenHost(args.host)
    invoke.resolve()
  }
}
