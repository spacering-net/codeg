// The Codeg mobile app's own native pieces on iOS (see `src/lib.rs`):
// the share sheet, the save dialog, the status bar's style, the screen kept
// on while a page records, signing in to SpaceRing in the system browser, the
// Universal Links that start a scene, and push notifications (`Push.swift`),
// called from the app's Rust only; swiping back from the screen's edge
// (`SwipeBack.swift`); and the code scanner's picture kept upright
// (`ScannerRotation.swift`).

import AuthenticationServices
import ObjectiveC
import Tauri
import UIKit
import WebKit

struct FileArgs: Decodable {
  let path: String
}

struct ThemeArgs: Decodable {
  let dark: Bool
}

struct KeepAwakeArgs: Decodable {
  let on: Bool
}

struct UrlArgs: Decodable {
  let url: String
}

struct LinkHandlerArgs: Decodable {
  let handler: Channel
}

struct LinkEvent: Encodable {
  let url: String
}

/// The scene delegate of the app's windowing library (tao): a Universal
/// Link that starts a scene comes with the scene's connection options,
/// which tao does not read (it hands on only the links reaching a scene
/// already there, as `RunEvent::Opened`).
private let sceneDelegateClass = "TaoSceneDelegate"

/// Where SpaceRing sends the sign-in's answer: an address of the app's
/// associated domain (`applinks:codeg.app`), which no other app can claim.
private let callbackHost = "codeg.app"
private let callbackPath = "/srn/callback"

/// Has the system decide once more where the status bar goes in the scene's
/// windows. An iPhone Duo runs it down the side of the screen, unless the
/// window's view controller keeps it on top; the system asks when the window
/// gets the controller. tao's window gets it before there is a scene, which
/// counts as keeping it on top: the bar was drawn down the side all the same,
/// over a page told to stay clear of the top.
private func placeStatusBarAgain(in scene: UIWindowScene) {
  guard #available(iOS 27.1, *) else { return }
  for window in scene.windows {
    guard let controller = window.rootViewController else { continue }
    window.rootViewController = nil
    window.rootViewController = controller
  }
}

/// Gives every page the whole screen from its first layout on. Every page here
/// asks for it (`viewport-fit=cover`) and keeps clear of the bars itself, but
/// WebKit lays a new page out within the safe area until it has read that, and
/// on iOS 18 may never send the full height after: the page stayed short by
/// both bars, its tab bar well above the bottom of the screen. WebKit takes
/// the height from the scroll view's insets as it lays the web view out, so
/// have it do so again in case it already has.
private func fillScreen(_ webview: WKWebView) {
  webview.scrollView.contentInsetAdjustmentBehavior = .never
  webview.setNeedsLayout()
}

class CodegNativePlugin: Plugin, UIDocumentPickerDelegate,
  ASWebAuthenticationPresentationContextProviding
{
  /// The save dialog on screen, answered when it closes.
  private var pendingSave: Invoke?
  /// The sign-in on screen: the session must be kept while it runs.
  private var authSession: ASWebAuthenticationSession?
  /// Which sign-in `authSession` is: one ended by a newer one must not
  /// drop the newer one's session when its own answer comes.
  private var authId = UUID()
  /// Where links that start a scene go (the app's Rust), once it is set;
  /// on the main thread, like the scene's callbacks.
  private var linkHandler: Channel?
  /// A link that came before the handler was set.
  private var pendingLink: String?
  private let swipeBack = SwipeBack()

  @objc public override func load(webview: WKWebView) {
    fillScreen(webview)
    swipeBack.attach(to: webview)
    NotificationCenter.default.addObserver(
      self, selector: #selector(enteredBackground),
      name: UIApplication.didEnterBackgroundNotification, object: nil)
  }

  /// A page suspended with the app may never say that it is done.
  @objc private func enteredBackground() {
    UIApplication.shared.isIdleTimerDisabled = false
  }

  /// The share sheet: with the file as a file, iOS offers sending it, the
  /// apps that open its type, and "Save to Files" (and "Save Image" for an
  /// image). Answers `done` once the sheet closes.
  @objc public func share(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(FileArgs.self)
    let url = URL(fileURLWithPath: args.path)
    DispatchQueue.main.async {
      guard let presenter = self.presenter() else {
        invoke.reject("there is no screen to show the share sheet on")
        return
      }
      let sheet = UIActivityViewController(activityItems: [url], applicationActivities: nil)
      sheet.completionWithItemsHandler = { _, completed, _, error in
        if let error = error {
          invoke.reject(error.localizedDescription)
        } else {
          invoke.resolve(["done": completed])
        }
      }
      // An iPad shows the sheet as a popover, which needs a place.
      if let popover = sheet.popoverPresentationController {
        popover.sourceView = presenter.view
        popover.sourceRect = CGRect(
          x: presenter.view.bounds.midX, y: presenter.view.bounds.maxY, width: 0, height: 0)
        popover.permittedArrowDirections = []
      }
      presenter.present(sheet, animated: true)
    }
  }

  /// The Files app's dialog for saving a copy of the file where the person
  /// chooses. Answers `done: false` when they cancel. One at a time: its
  /// answer does not say which file it was for.
  @objc public func save(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(FileArgs.self)
    let url = URL(fileURLWithPath: args.path)
    DispatchQueue.main.async {
      guard let presenter = self.presenter() else {
        invoke.reject("there is no screen to show the save dialog on")
        return
      }
      if self.pendingSave != nil {
        invoke.reject("another file is being saved")
        return
      }
      self.pendingSave = invoke
      let picker = UIDocumentPickerViewController(forExporting: [url], asCopy: true)
      picker.delegate = self
      presenter.present(picker, animated: true)
    }
  }

  public func documentPicker(
    _ controller: UIDocumentPickerViewController, didPickDocumentsAt urls: [URL]
  ) {
    finishSave(done: true)
  }

  public func documentPickerWasCancelled(_ controller: UIDocumentPickerViewController) {
    finishSave(done: false)
  }

  private func finishSave(done: Bool) {
    guard let invoke = pendingSave else { return }
    pendingSave = nil
    invoke.resolve(["done": done])
  }

  /// Light status bar content on a dark page, dark content on a light one.
  /// The app sets the style itself (`UIViewControllerBasedStatusBarAppearance`
  /// is off in its Info.plist): the window's view controller is Tauri's.
  /// Not by overriding the interface style, which the page would read as the
  /// system's (`prefers-color-scheme`).
  @objc public func setTheme(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(ThemeArgs.self)
    DispatchQueue.main.async {
      UIApplication.shared.setStatusBarStyle(
        args.dark ? .lightContent : .darkContent, animated: true)
      invoke.resolve()
    }
  }

  /// Keeps the screen on, or lets it go off by itself again.
  @objc public func setKeepAwake(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(KeepAwakeArgs.self)
    DispatchQueue.main.async {
      UIApplication.shared.isIdleTimerDisabled = args.on
      invoke.resolve()
    }
  }

  /// SpaceRing's authorization page in a browser sheet that shares Safari's
  /// cookies (not ephemeral: someone signed in to SpaceRing in Safari need
  /// not sign in again). It ends when the page goes to
  /// `https://codeg.app/srn/callback`, which the session catches itself
  /// (iOS 17.4's HTTPS callbacks, checked against the app's associated
  /// domain). Answers `{outcome: "callback", url}` or
  /// `{outcome: "cancelled"}`.
  @objc public func authenticate(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(UrlArgs.self)
    guard let url = URL(string: args.url), url.scheme == "https" else {
      invoke.reject("not an https address")
      return
    }
    DispatchQueue.main.async {
      guard #available(iOS 17.4, *) else {
        invoke.reject("signing in needs iOS 17.4")
        return
      }
      // One sign-in at a time: a new one ends the one before.
      self.authSession?.cancel()
      let id = UUID()
      self.authId = id
      let session = ASWebAuthenticationSession(
        url: url,
        callback: .https(host: callbackHost, path: callbackPath)
      ) { [weak self] callbackURL, error in
        DispatchQueue.main.async {
          if let self = self, self.authId == id {
            self.authSession = nil
          }
          if let callbackURL = callbackURL {
            invoke.resolve(["outcome": "callback", "url": callbackURL.absoluteString])
          } else if let error = error as? ASWebAuthenticationSessionError,
            error.code == .canceledLogin
          {
            invoke.resolve(["outcome": "cancelled"])
          } else {
            invoke.reject(error?.localizedDescription ?? "the sign-in ended without an answer")
          }
        }
      }
      session.presentationContextProvider = self
      session.prefersEphemeralWebBrowserSession = false
      self.authSession = session
      if !session.start() {
        self.authSession = nil
        invoke.reject("the sign-in could not be started")
      }
    }
  }

  /// The app's Rust takes the Universal Links that start a scene from now
  /// on, and one that came before. Not for pages: no permission names it.
  @objc public func setLinkHandler(_ invoke: Invoke) throws {
    let args = try invoke.parseArgs(LinkHandlerArgs.self)
    DispatchQueue.main.async {
      self.linkHandler = args.handler
      if let link = self.pendingLink {
        self.pendingLink = nil
        self.sendLink(link)
      }
    }
    invoke.resolve()
  }

  private func sendLink(_ link: String) {
    guard let handler = linkHandler else {
      pendingLink = link
      return
    }
    try? handler.send(LinkEvent(url: link))
  }

  /// Catches the Universal Links a scene is started with, and has the system
  /// place the status bar again: wraps the scene delegate's
  /// `scene(_:willConnectTo:options:)`. Done once, when the
  /// plugin is made: the app sets up on `didFinishLaunching` (it declares no
  /// scene manifest), before any scene connects. Without scenes (an older
  /// lifecycle), the app's delegate gets the links and tao hands them on.
  fileprivate func followSceneStart() {
    guard let delegate = NSClassFromString(sceneDelegateClass) else { return }
    let selector = NSSelectorFromString("scene:willConnectToSession:options:")
    guard let method = class_getInstanceMethod(delegate, selector) else { return }
    typealias Connect = @convention(c) (
      AnyObject, Selector, UIScene, UISceneSession, UIScene.ConnectionOptions
    ) -> Void
    let original = unsafeBitCast(method_getImplementation(method), to: Connect.self)
    let connect: @convention(block) (
      AnyObject, UIScene, UISceneSession, UIScene.ConnectionOptions
    ) -> Void = { [weak self] sceneDelegate, scene, session, options in
      original(sceneDelegate, selector, scene, session, options)
      if let scene = scene as? UIWindowScene { placeStatusBarAgain(in: scene) }
      for activity in options.userActivities
      where activity.activityType == NSUserActivityTypeBrowsingWeb {
        if let url = activity.webpageURL {
          self?.sendLink(url.absoluteString)
        }
      }
    }
    method_setImplementation(method, imp_implementationWithBlock(connect))
  }

  /// Android only: iOS opens the app's associated domain links by itself.
  @objc public func openLinkSettings(_ invoke: Invoke) throws {
    invoke.resolve()
  }

  /// The sign-in sheet goes over the app's key window.
  public func presentationAnchor(for session: ASWebAuthenticationSession)
    -> ASPresentationAnchor
  {
    let scenes = UIApplication.shared.connectedScenes.compactMap { $0 as? UIWindowScene }
    for scene in scenes {
      if let key = scene.windows.first(where: { $0.isKeyWindow }) {
        return key
      }
    }
    return scenes.first?.windows.first ?? ASPresentationAnchor()
  }

  /// What to present over: the top of whatever is on screen.
  private func presenter() -> UIViewController? {
    var top = manager.viewController
    while let presented = top?.presentedViewController {
      top = presented
    }
    return top
  }
}

@_cdecl("init_plugin_codeg_native")
func initPlugin() -> Plugin {
  let plugin = CodegNativePlugin()
  plugin.followSceneStart()
  keepScannerUpright()
  PushCenter.shared.start()
  return plugin
}
