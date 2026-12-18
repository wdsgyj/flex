import Combine
import Foundation

// Shared by packaged iOS/macOS hosts. No Flutter channel carries RPC data.
enum RpcAcceptance {
  static func require(_ condition: Bool, _ message: String) throws {
    if !condition { throw BootstrapFailure(code: 36, message: message) }
  }
  static func install() async throws -> Flex {
    let flex = try Flex()
    _ = try await flex.registerStream("platform.stream") { call, output in
      if call.method == "throw" {
        throw FlexRpcFailure(
          9004, message: "stream remote failure", remoteStackTrace: "stream-origin:42")
      }
      if call.method == "hold" {
        try await Task.sleep(nanoseconds: 30_000_000_000)
        return
      }
      if call.method == "reverse" {
        let connection = try await flex.lookup("dart.stream")
        let stream = try await connection.openStream("normal", call.args)
        let counter = StreamCounter()
        let subscription = stream.messages.sink(
          receiveCompletion: { _ in }, receiveValue: { _ in counter.increment() })
        try await stream.waitUntilDone()
        withExtendedLifetime(subscription) {}
        try await output.send(try flex.buildMap { try $0.putInt64("count", Int64(counter.value)) })
      } else {
        for _ in 0..<3 { try await output.send(call.args) }
      }
    }
    _ = try await flex.registerCall("platform.rpc") { call in
      switch call.method {
      case "echo": return call.args
      case "throw": throw NSError(domain: "unexpected.native.failure", code: 99)
      case "customError":
        throw FlexRpcFailure(
          9001, message: "native business reason", remoteStackTrace: "origin-native:42")
      default: throw FlexRpcFailure.unknownMethod
      }
    }
    _ = try await flex.registerCall("platform.async") { call in
      switch call.method {
      case "throwAsync":
        try await Task.sleep(nanoseconds: 1_000_000)
        throw NSError(domain: "unexpected.native.async", code: 99)
      case "echo":
        try await Task.sleep(nanoseconds: 30_000_000)
        return call.args
      #if os(macOS)
        case "restartRemote":
          try RemoteAcceptance.restart()
          return call.args
        case "stopBroker":
          try await RemoteAcceptance.stopBroker()
          return call.args
      #endif
      case "roundtrip":
        let dart = try await flex.lookup("dart.rpc")
        return try await dart.call("echo", call.args)
      case "verify":
        let dart = try await flex.lookup("dart.rpc")
        let value = try await dart.call("async", call.args)
        try require(try value.getInt64("n") == 42, "Native→Dart async result")
        try await withThrowingTaskGroup(of: Void.self) { group in
          for _ in 0..<40 {
            group.addTask {
              let response = try await dart.call("echo", call.args)
              try require(try response.getInt64("n") == 42, "Concurrent RPC")
            }
          }
          try await group.waitForAll()
        }
        for (method, code) in [("unknown", UInt32(35)), ("throw", UInt32(36))] {
          do {
            _ = try await dart.call(method, call.args)
            throw FlexRpcFailure(1)
          } catch let error as FlexRpcFailure {
            try require(error.code == code, "Dart structured error")
            try require(
              !error.message.isEmpty && !error.remoteStackTrace.isEmpty, "Dart error details")
          }
        }
        let cancellation = FlexCancellation()
        let task = Task { try await dart.call("async", call.args, cancellation: cancellation) }
        try await Task.sleep(nanoseconds: 1_000_000)
        cancellation.cancel()
        do {
          _ = try await task.value
          throw FlexRpcFailure(36)
        } catch let error as FlexRpcFailure { try require(error.code == 31, "Native cancellation") }
        do {
          _ = try await dart.call("async", call.args, timeoutMillis: 1)
          throw FlexRpcFailure(36)
        } catch let error as FlexRpcFailure { try require(error.code == 32, "Native deadline") }
        let temporary = try Flex()
        let registration = try await temporary.registerCall("swift.temporary") { call in call.args }
        let old = try await flex.lookup("swift.temporary")
        let retained = try await old.call("echo", call.args).getMap("child")
        try await registration.unregister()
        do {
          _ = try await old.call("echo", call.args)
          throw FlexRpcFailure(36)
        } catch let error as FlexRpcFailure {
          try require(error.code == 33, "Native stale connection")
        }
        _ = try await temporary.registerCall("swift.temporary") { call in call.args }
        do {
          _ = try await old.call("echo", call.args)
          throw FlexRpcFailure(36)
        } catch let error as FlexRpcFailure { try require(error.code == 33, "Native replacement") }
        try await temporary.close()
        try require(try retained.getString("s").toString() == "retained", "Native retained subview")
        // Actor hopping belongs to the handler, not the registration itself.
        let actor = RpcActor()
        let actorValue = await actor.echo(value)
        let page = try await flex.debug.snapshot(limit: 4)
        try require(page.complete && page.sources[0].resources.count <= 4, "Swift Debug page")
        let process = try await flex.debug.inspect("process:0")
        try require(process?.kind == "process", "Swift Debug inspect")
        let graph = try await flex.debug.explainRetention("process:0")
        try require(graph.resources.contains { $0.kind == "process" }, "Swift Debug graph")
        print("FLEX_SWIFT_DEBUG_PASS")
        print("FLEX_SWIFT_RPC_PASS")
        return actorValue
      default: throw FlexRpcFailure.unknownMethod
      }
    }
    return flex
  }
}

private actor RpcActor { func echo(_ map: FlexMap) -> FlexMap { map } }

private final class StreamCounter: @unchecked Sendable {
  private let lock = NSLock()
  private var count = 0

  var value: Int { lock.withLock { count } }

  func increment() { lock.withLock { count += 1 } }
}
