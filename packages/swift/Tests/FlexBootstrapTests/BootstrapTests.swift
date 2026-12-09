import XCTest

@testable import FlexBootstrap

final class BootstrapTests: XCTestCase, @unchecked Sendable {
  func testSharedInstanceContextOwnershipAndShutdown() async throws {
    let first = try BootstrapBinding()
    let second = try BootstrapBinding(expectedInstance: first.instance)
    XCTAssertEqual(first.instance, second.instance)
    XCTAssertThrowsError(try BootstrapBinding(expectedInstance: [UInt8](repeating: 0, count: 16)))
    let config =
      "{\"realm\":\"swift.test\",\"role\":\"host\",\"backend\":\"local\",\"credential\":["
      + Array(repeating: "19", count: 32).joined(separator: ",") + "]}"
    let host = try await first.command(1, json: config)
    do {
      _ = try await FlexDebug().snapshot()
      XCTFail("Debug permission bypass")
    } catch let error as FlexFailure { XCTAssertEqual(error.code, 5) }
    let a = try await first.openContext("engine-a")
    let b = try await second.openContext("engine-b")
    _ = try await a.register("swift.service")
    _ = try await b.lookup("swift.service")
    try await a.close()
    do {
      _ = try await b.lookup("swift.service")
      XCTFail("service survived context exit")
    } catch let e as BootstrapFailure { XCTAssertEqual(e.code, 11) }
    _ = try await b.register("survivor")
    _ = try await first.command(7, handle: host.handle)
    do {
      _ = try await b.register("stale")
      XCTFail("old context still active")
    } catch let e as BootstrapFailure { XCTAssertEqual(e.code, 6) }
  }
}
