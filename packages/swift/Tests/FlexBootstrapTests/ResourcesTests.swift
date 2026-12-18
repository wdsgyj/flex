import XCTest

@testable import FlexBootstrap

final class ResourcesTests: XCTestCase, @unchecked Sendable {
  func testConfiguredBuildersOwnersAndLongMethods() async throws {
    let binding = try BootstrapBinding()
    let flex = try Flex()
    let before = try flex.buildMap { try $0.putString("key", "stable") }
    func config(_ resources: [String: Any]) -> String {
      let input: [String: Any] = [
        "realm": "swift.resources", "role": "host", "backend": "local",
        "credential": Array(repeating: 76, count: 32), "debug": ["enabled": true],
        "resources": resources,
      ]
      return String(decoding: try! JSONSerialization.data(withJSONObject: input), as: UTF8.self)
    }
    var host = try await binding.command(
      1,
      json: config([
        "data": [
          "max_bytes": 1024, "max_elements": 2, "max_depth": 2, "metadata_bytes": 4096,
          "max_work": 4096,
        ], "diagnostics": ["default_rows": 1, "page_rows": 2],
      ]))
    XCTAssertEqual(try before.getString("key").toString(), "stable")
    func rejected(_ fill: () throws -> Void) {
      do {
        try fill()
        XCTFail("resource rejection expected")
      } catch let e as FlexFailure { XCTAssertEqual(e.code, 13) } catch { XCTFail("\(error)") }
    }
    rejected { _ = try flex.buildMap(initialCapacity: 1025) { _ in } }
    rejected { _ = try flex.buildList(initialCapacity: 1025) { _ in } }
    rejected {
      _ = try flex.buildMap { try $0.putString("s", String(repeating: "x", count: 1024)) }
    }
    rejected {
      _ = try flex.buildList {
        try $0.addNull()
        try $0.addNull()
        try $0.addNull()
      }
    }
    rejected { _ = try flex.buildList { try $0.addList { try $0.addList { _ in } } } }
    XCTAssertEqual(try flex.buildMap { try $0.putInt64("n", 42) }.getInt64("n"), 42)
    let page = try await flex.debug.snapshot()
    XCTAssertEqual(page.sources[0].resources.count, 1)
    _ = try await binding.command(7, handle: host.handle)
    host = try await binding.command(
      1,
      json: config([
        "data": ["max_bytes": 32 << 20, "max_depth": 256, "max_work": 128 << 20],
        "call": ["method_bytes": 512, "error_message_bytes": 7, "error_stack_bytes": 9],
        "bootstrap": ["input_bytes": 65536, "result_bytes": 131072],
        "registry": ["name_bytes": 20000],
      ]))
    func fill(_ b: FlexListBuilder, _ n: Int) throws {
      if n == 0 { try b.addInt64(42) } else { try b.addList { try fill($0, n - 1) } }
    }
    let deep = try flex.buildList { try fill($0, 100) }
    XCTAssertEqual(try flex.readList(deep.toBytes()).length, 1)
    let large = try flex.buildMap {
      try $0.putBytes("b", [UInt8](repeating: 7, count: (16 << 20) + 1))
    }
    XCTAssertEqual(try large.getBytes("b").length, (16 << 20) + 1)
    let server = try Flex()
    let client = try Flex()
    let method = String(repeating: "m", count: 512)
    _ = try await server.registerCall("resource.echo") { call in
      XCTAssertEqual(call.method, method)
      return call.args
    }
    let connection = try await client.lookup("resource.echo")
    let response = try await connection.call(method, before)
    XCTAssertEqual(try response.getString("key").toString(), "stable")
    _ = try await server.registerCall("resource.error") { _ in
      throw FlexRpcFailure(9001, message: "😀😀😀", remoteStackTrace: "中文😀abc")
    }
    let errors = try await client.lookup("resource.error")
    do {
      _ = try await errors.call("throw", before)
      XCTFail("Expected configured error")
    } catch let error as FlexRpcFailure {
      XCTAssertEqual(error.code, 9001)
      XCTAssertEqual(error.message, "😀")
      XCTAssertEqual(error.remoteStackTrace, "中文")
    }
    let context = try await binding.openContext("large.bootstrap")
    let endpoint = try await context.register(String(repeating: "n", count: 18000))
    XCTAssertGreaterThan(endpoint.json.utf8.count, 16384)
    try await context.close()
    try await server.close()
    try await client.close()
    _ = try await binding.command(7, handle: host.handle)
  }
}
