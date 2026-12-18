import Foundation
import XCTest

@testable import FlexBootstrap

final class RuntimeTests: XCTestCase, @unchecked Sendable {
  func testUpgradePreservesConnectionsAndSharedLifecycle() async throws {
    let runtime = try FlexRuntime()
    try await runtime.initialize(debugEnabled: true)
    let flex = try Flex()
    let args = try flex.buildMap { try $0.putInt64("n", 42) }
    let registration = try await flex.registerCall("swift.upgrade") { call in call.args }
    let connection = try await flex.lookup("swift.upgrade")
    do {
      try await runtime.initialize()
      XCTFail("Duplicate initialization")
    } catch let e as BootstrapFailure { XCTAssertEqual(e.code, 2) }
    #if os(macOS)
      let directory = "/tmp/fswift-" + UUID().uuidString
      try FileManager.default.createDirectory(
        atPath: directory, withIntermediateDirectories: true,
        attributes: [.posixPermissions: 0o700])
      defer { try? FileManager.default.removeItem(atPath: directory) }
      let options = try CrossProcessOptions.server(directory: directory)
      try await withThrowingTaskGroup(of: Void.self) { group in
        for _ in 0..<12 {
          group.addTask { try await FlexRuntime().enableCrossProcess(options) }
        }
        try await group.waitForAll()
      }
      let config = try await runtime.exportClientConfiguration()
      XCTAssertEqual(config.description, "ClientConfiguration(<private>)")
      let client = try CrossProcessOptions.client(host: .decode(config.encode()))
      XCTAssertEqual(String(describing: client), "CrossProcessOptions(<private>)")
      do {
        try await runtime.enableCrossProcess(client)
        XCTFail("Role switch")
      } catch let e as BootstrapFailure { XCTAssertEqual(e.code, 2) }
      try await runtime.enableCrossProcess(.server(directory: directory + "/."))
      let bridge = try await flex.debug.inspect("registry_session:cross")
      XCTAssertEqual(bridge?.kind, "session")
    #else
      do {
        try await runtime.enableCrossProcess(.server())
        XCTFail("iOS cross-process upgrade")
      } catch let e as BootstrapFailure { XCTAssertEqual(e.code, 1) }
    #endif
    let response = try await connection.call("echo", args)
    XCTAssertEqual(try response.getInt64("n"), 42)
    try await registration.unregister()
    try await flex.close()
    try await runtime.shutdown()
    try await runtime.shutdown()
    XCTAssertEqual(try args.getInt64("n"), 42)
    do {
      _ = try await BootstrapBinding().openContext("closed")
      XCTFail("Passive resurrection")
    } catch let e as BootstrapFailure { XCTAssertEqual(e.code, 15) }
    try await runtime.initialize()
    try await runtime.shutdown()
  }
}
