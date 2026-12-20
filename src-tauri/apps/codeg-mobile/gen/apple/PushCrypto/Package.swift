// swift-tools-version:5.9

// Opening the computers' push notifications (RFC 8291 aes128gcm) and reading
// what they say: shared by the app's notification service extension (the
// `NotificationService` target of `project.yml`), and tested on its own
// (`swift test`) against the vectors the Rust and Kotlin tests open too
// (`apps/codeg-mobile/push-vectors.json`).

import PackageDescription

let package = Package(
  name: "PushCrypto",
  platforms: [
    .iOS(.v17),
    .macOS(.v13),
  ],
  products: [
    .library(name: "PushCrypto", targets: ["PushCrypto"])
  ],
  targets: [
    .target(name: "PushCrypto"),
    .testTarget(name: "PushCryptoTests", dependencies: ["PushCrypto"]),
  ]
)
