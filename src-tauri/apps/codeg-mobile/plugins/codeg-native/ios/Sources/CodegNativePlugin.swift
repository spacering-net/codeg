// The Codeg mobile app's own native pieces on iOS (see `src/lib.rs`):
// the share sheet, the save dialog and the status bar's style. Called from
// the app's Rust only.

import Tauri
import UIKit
import WebKit

struct FileArgs: Decodable {
  let path: String
}

struct ThemeArgs: Decodable {
  let dark: Bool
}

class CodegNativePlugin: Plugin, UIDocumentPickerDelegate {
  /// The save dialog on screen, answered when it closes.
  private var pendingSave: Invoke?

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
