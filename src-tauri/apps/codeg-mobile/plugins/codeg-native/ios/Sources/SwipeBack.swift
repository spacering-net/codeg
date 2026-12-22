// Swiping back from the screen's edge, on a computer's page. (Android's back
// gesture goes through the WebView's history by itself.)
//
// The page keeps its screens in the WebView's history, so WebKit's own swipe
// does it, the screen below sliding in under the finger — while a back leads
// to another address of the same computer. The rest goes to the page, which
// knows what a back means there (`NATIVE_BACK_EVENT` in
// `src/components/mobile/mobile-navigator.tsx`):
//   - an entry with the same address: a drawer or sheet to close, or what a
//     closed one left behind, which a back must step over;
//   - no entry of this computer below: a conversation a notification opened
//     goes to its list, and a list stays, rather than leaving the computer.

import UIKit
import WebKit

/// Tells the page of the swipe; `true` when the page took it.
private let notifyPage =
  "!window.dispatchEvent(new Event('codeg:native-back', { cancelable: true }))"

final class SwipeBack: NSObject, UIGestureRecognizerDelegate {
  private weak var webView: WKWebView?
  /// The swipe WebKit's does not take. The two start alike, so WebKit's
  /// waits for this one to fail whenever this one is to take the swipe.
  private let pan = UIScreenEdgePanGestureRecognizer()

  func attach(to webView: WKWebView) {
    guard self.webView !== webView else { return }
    self.webView = webView
    // Always on: it is also what makes WebKit keep a picture of each screen
    // left, to slide in later.
    webView.allowsBackForwardNavigationGestures = true
    pan.edges = .left
    pan.delegate = self
    pan.addTarget(self, action: #selector(panned))
    // Around the WebView, not on it: on it, WebKit holds the swipe back until
    // the page has had the touch, and a page that keeps it for itself (what is
    // under an open sheet does not scroll) stops the swipe.
    (webView.superview ?? webView).addGestureRecognizer(pan)
  }

  private var webKitSlides: Bool {
    guard let list = webView?.backForwardList else { return false }
    return backStaysOnComputer(list) && list.backItem?.url != list.currentItem?.url
  }

  private func backStaysOnComputer(_ list: WKBackForwardList) -> Bool {
    guard let back = list.backItem?.url, let current = list.currentItem?.url else {
      return false
    }
    return back.scheme == current.scheme && back.host == current.host
      && back.port == current.port
  }

  @objc private func panned() {
    guard pan.state == .ended, let webView = webView else { return }
    let far = pan.translation(in: webView).x > webView.bounds.width / 3
    let fast = pan.velocity(in: webView).x > 500
    guard far || fast else { return }
    webView.evaluateJavaScript(notifyPage) { [weak self, weak webView] taken, _ in
      // A computer whose Codeg does not know the event yet.
      guard taken as? Bool != true, let self = self, let webView = webView,
        self.backStaysOnComputer(webView.backForwardList)
      else { return }
      webView.goBack()
    }
  }

  /// As a finger comes down. There is no swiping forward: what a back closed
  /// (a drawer) would slide in as a picture and be gone. WebKit makes its
  /// recognizers itself, and may again.
  func gestureRecognizer(
    _ gestureRecognizer: UIGestureRecognizer, shouldReceive touch: UITouch
  ) -> Bool {
    for case let edge as UIScreenEdgePanGestureRecognizer
      in webView?.gestureRecognizers ?? [] where edge.edges == .right
    {
      edge.isEnabled = false
    }
    return true
  }

  func gestureRecognizerShouldBegin(_ gestureRecognizer: UIGestureRecognizer) -> Bool {
    return !webKitSlides
  }

  /// Beside WebKit handing the page its touches, which would stop the swipe
  /// the same way.
  func gestureRecognizer(
    _ gestureRecognizer: UIGestureRecognizer,
    shouldRecognizeSimultaneouslyWith other: UIGestureRecognizer
  ) -> Bool {
    return !(other is UIPanGestureRecognizer)
  }

  /// WebKit's swipe, and the page's scrolling, wait for this one to be ruled
  /// out: at once, for a finger that did not come down at the edge.
  func gestureRecognizer(
    _ gestureRecognizer: UIGestureRecognizer,
    shouldBeRequiredToFailBy other: UIGestureRecognizer
  ) -> Bool {
    return other is UIPanGestureRecognizer && !webKitSlides
  }
}
