import XCTest

@testable import FlexBootstrap

final class RpcTests: XCTestCase, @unchecked Sendable {
  func testLocalStateMachineAndAsyncAdapters() async throws {
    let binding = try BootstrapBinding()
    let config =
      "{\"debug\":{\"enabled\":true},\"realm\":\"swift.rpc.test\",\"role\":\"host\",\"backend\":\"local\",\"credential\":["
      + Array(repeating: "49", count: 32).joined(separator: ",") + "]}"
    let host = try await binding.command(1, json: config)
    let server = try Flex()
    let client = try Flex()
    let args = try server.buildMap { try $0.putInt64("n", 42) }
    let registration = try await server.registerCall("swift.rpc") { call in
      if call.method == "throw" { throw NSError(domain: "unexpected.swift", code: 77) }
      if call.method == "customError" {
        throw FlexRpcFailure(9001, message: "swift reason 中文😀", remoteStackTrace: "origin-swift:42")
      }
      if call.method == "captureError" {
        throw FlexRpcFailure(9002, message: "captured at construction")
      }
      if call.method == "longError" {
        throw FlexRpcFailure(
          9003, message: String(repeating: "😀", count: 40000),
          remoteStackTrace: String(repeating: "中文😀", count: 40000))
      }
      if call.method != "echo" { throw FlexRpcFailure.unknownMethod }
      return call.args
    }
    let connection = try await client.lookup("swift.rpc")
    let debug = client.debug
    let debugPage = try await debug.snapshot(limit: 4)
    XCTAssertTrue(debugPage.complete)
    XCTAssertLessThanOrEqual(debugPage.sources[0].resources.count, 4)
    let process = try await debug.inspect("process:0")
    XCTAssertEqual(process?.kind, "process")
    let missing = try await debug.inspect("storage:999999999")
    XCTAssertNil(missing)
    let graph = try await debug.explainRetention("process:0")
    XCTAssertTrue(graph.resources.contains { $0.kind == "process" })
    let response = try await connection.call("echo", args)
    XCTAssertEqual(try response.getInt64("n"), 42)
    do {
      _ = try await connection.call("unknown", args)
      XCTFail("UnknownMethod")
    } catch let error as FlexRpcFailure { XCTAssertEqual(error.code, 35) }
    for method in ["throw", "customError", "captureError", "longError"] {
      do {
        _ = try await connection.call(method, args)
        XCTFail("Expected detailed failure")
      } catch let error as FlexRpcFailure {
        XCTAssertFalse(error.message.isEmpty)
        XCTAssertFalse(error.remoteStackTrace.isEmpty)
        XCTAssertTrue(error.description.contains(error.remoteStackTrace))
        switch method {
        case "throw":
          XCTAssertEqual(error.code, 36)
          XCTAssertTrue(error.message.contains("unexpected.swift"))
          XCTAssertTrue(error.remoteStackTrace.contains("throw-site unavailable"))
        case "customError":
          XCTAssertEqual(error.code, 9001)
          XCTAssertEqual(error.message, "swift reason 中文😀")
          XCTAssertEqual(error.remoteStackTrace, "origin-swift:42")
        case "captureError": XCTAssertEqual(error.code, 9002)
        default:
          XCTAssertEqual(error.code, 9003)
          XCTAssertLessThanOrEqual(error.message.utf8.count, 4096)
          XCTAssertLessThanOrEqual(error.remoteStackTrace.utf8.count, 32768)
          XCTAssertFalse(error.message.contains("�"))
          XCTAssertFalse(error.remoteStackTrace.contains("�"))
        }
      }
    }
    _ = try await server.registerCall("swift.async") { call in
      try await Task.sleep(nanoseconds: 20_000_000)
      if call.method == "throw" { throw FlexRpcFailure(9004, message: "async swift failure") }
      return call.args
    }
    let delayed = try await client.lookup("swift.async")
    do {
      _ = try await delayed.call("echo", args, timeoutMillis: 1)
      XCTFail("Deadline")
    } catch let error as FlexRpcFailure { XCTAssertEqual(error.code, 32) }
    do {
      _ = try await delayed.call("throw", args)
      XCTFail("Expected async failure")
    } catch let error as FlexRpcFailure {
      XCTAssertEqual(error.code, 9004)
      XCTAssertEqual(error.message, "async swift failure")
      XCTAssertFalse(error.remoteStackTrace.isEmpty)
    }
    let cancellation = FlexCancellation()
    cancellation.cancel()
    do {
      _ = try await delayed.call("echo", args, cancellation: cancellation)
      XCTFail("Canceled")
    } catch let error as FlexRpcFailure { XCTAssertEqual(error.code, 31) }
    let task = Task { try await delayed.call("echo", args) }
    task.cancel()
    do {
      _ = try await task.value
      XCTFail("Task canceled")
    } catch let error as FlexRpcFailure { XCTAssertEqual(error.code, 31) }
    try await withThrowingTaskGroup(of: Void.self) { group in
      for _ in 0..<100 {
        group.addTask {
          let result = try await connection.call("echo", args)
          XCTAssertEqual(try result.getInt64("n"), 42)
        }
      }
      try await group.waitForAll()
    }
    try await registration.unregister()
    do {
      _ = try await connection.call("echo", args)
      XCTFail("Withdrawn")
    } catch let error as FlexRpcFailure { XCTAssertEqual(error.code, 33) }
    _ = try await server.registerCall("swift.rpc") { call in call.args }
    do {
      _ = try await connection.call("echo", args)
      XCTFail("Old connection rebound")
    } catch let error as FlexRpcFailure { XCTAssertEqual(error.code, 33) }
    let pending = Task { try await delayed.call("echo", args) }
    try await Task.sleep(nanoseconds: 2_000_000)
    let internalContext = try await client.rpcClient().context
    _ = try await binding.command(3, handle: internalContext.handle)
    do {
      _ = try await pending.value
      XCTFail("Context close")
    } catch let error as FlexRpcFailure { XCTAssertEqual(error.code, 34) }
    try await server.close()
    try await client.close()
    XCTAssertEqual(try response.getInt64("n"), 42)
    try await Task.sleep(nanoseconds: 30_000_000)
    _ = try await binding.command(7, handle: host.handle)
  }
}
