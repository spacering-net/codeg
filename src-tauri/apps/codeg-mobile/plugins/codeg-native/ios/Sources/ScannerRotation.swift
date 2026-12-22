// Keeps the picture of the code scanner's camera upright.
//
// The scanner (`tauri-plugin-barcode-scanner`) turns the picture by the
// interface's orientation, as if the camera sat in every display the same
// way. The inner display of an iPhone Duo is a quarter turn off from the
// camera, and the picture came out on its side there. The system knows how
// each camera sits in the display it is shown on (`RotationCoordinator`), so
// its angle is applied after the scanner's own, at every layout and whenever
// it changes: folding and unfolding moves the app between the displays.

import AVFoundation
import ObjectiveC
import UIKit

/// The scanner's view around the camera's picture.
private let cameraViewClass = "tauri_plugin_barcode_scanner.CameraView"

private var rotationKey: UInt8 = 0

/// Turns one camera picture as the system says. Kept by the picture's layer,
/// so it ends with the scan.
@available(iOS 17.0, *)
private final class ScannerRotation {
  private weak var preview: AVCaptureVideoPreviewLayer?
  private let coordinator: AVCaptureDevice.RotationCoordinator
  private var observation: NSKeyValueObservation?

  init(preview: AVCaptureVideoPreviewLayer, camera: AVCaptureDevice) {
    self.preview = preview
    coordinator = AVCaptureDevice.RotationCoordinator(device: camera, previewLayer: preview)
    // On the main thread, as the system changes it.
    observation = coordinator.observe(\.videoRotationAngleForHorizonLevelPreview) {
      [weak self] _, _ in
      self?.apply()
    }
  }

  func apply() {
    let angle = coordinator.videoRotationAngleForHorizonLevelPreview
    guard let connection = preview?.connection,
      connection.isVideoRotationAngleSupported(angle)
    else { return }
    connection.videoRotationAngle = angle
  }

  static func follow(in view: UIView) {
    // The system has no angle for a picture that is not on screen.
    guard view.window != nil else { return }
    for case let preview as AVCaptureVideoPreviewLayer in view.layer.sublayers ?? [] {
      if let rotation = objc_getAssociatedObject(preview, &rotationKey) as? ScannerRotation {
        rotation.apply()
        continue
      }
      let inputs = preview.session?.inputs.compactMap { $0 as? AVCaptureDeviceInput }
      guard let camera = inputs?.first?.device else { continue }
      let rotation = ScannerRotation(preview: preview, camera: camera)
      objc_setAssociatedObject(preview, &rotationKey, rotation, .OBJC_ASSOCIATION_RETAIN_NONATOMIC)
      rotation.apply()
    }
  }
}

/// Follows the layout of the scanner's view. Done once, when the plugin is
/// made. Without that class the scanner is left as it is.
func keepScannerUpright() {
  guard #available(iOS 17.0, *), let view = NSClassFromString(cameraViewClass) else { return }
  let selector = #selector(UIView.layoutSubviews)
  guard let method = class_getInstanceMethod(view, selector) else { return }
  typealias Layout = @convention(c) (UIView, Selector) -> Void
  let original = unsafeBitCast(method_getImplementation(method), to: Layout.self)
  let layout: @convention(block) (UIView) -> Void = { view in
    original(view, selector)
    ScannerRotation.follow(in: view)
  }
  // On this class alone, even if it stops having a layout of its own.
  class_replaceMethod(
    view, selector, imp_implementationWithBlock(layout), method_getTypeEncoding(method))
}
