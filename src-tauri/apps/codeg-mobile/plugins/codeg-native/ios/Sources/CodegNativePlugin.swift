// The Codeg mobile app's own native pieces on iOS (see `src/lib.rs`):
// the share sheet, the save dialog, the status bar's style and signing in
// to SpaceRing in the system browser. Called from the app's Rust only.

import AuthenticationServices
import Tauri
import UIKit
import WebKit

struct FileArgs: Decodable {
  let path: String
}

struct ThemeArgs: Decodable {
  let dark: Bool
}

struct UrlArgs: Decodable {
  let url: String
}

/// Where SpaceRing sends the sign-in's answer: an address of the app's
/// associated domain (`applinks:codeg.app`), which no other app can claim.
private let callbackHost = "codeg.app"
private let callbackPath = "/srn/callback"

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
  return CodegNativePlugin()
}
