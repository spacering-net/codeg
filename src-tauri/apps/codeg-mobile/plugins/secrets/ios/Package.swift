// swift-tools-version:5.3

import PackageDescription

let package = Package(
  name: "tauri-plugin-codeg-secrets",
  platforms: [
    .macOS(.v10_13),
    .iOS(.v13),
  ],
  products: [
    .library(
      name: "tauri-plugin-codeg-secrets",
      type: .static,
      targets: ["tauri-plugin-codeg-secrets"])
  ],
  dependencies: [
    // Copied in by the plugin's build script (`tauri-plugin`).
    .package(name: "Tauri", path: "../.tauri/tauri-api")
  ],
  targets: [
    .target(
      name: "tauri-plugin-codeg-secrets",
      dependencies: [
        .byName(name: "Tauri")
      ],
      path: "Sources")
  ]
)
