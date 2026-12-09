// swift-tools-version: 6.0
import PackageDescription

let package = Package(
  name: "FlexBootstrap", platforms: [.macOS(.v12), .iOS(.v15)],
  products: [.library(name: "FlexBootstrap", targets: ["FlexBootstrap"])],
  targets: [
    .target(
      name: "CFlexRuntime", publicHeadersPath: "include",
      linkerSettings: [.linkedLibrary("flex_runtime")]),
    .target(name: "FlexBootstrap", dependencies: ["CFlexRuntime"]),
    .testTarget(name: "FlexBootstrapTests", dependencies: ["FlexBootstrap"]),
  ])
