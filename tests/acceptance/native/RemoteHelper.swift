import Foundation

// Standalone macOS helper, linked to the same dynamic Core as the packaged host.
@main struct RemoteHelper {
  static func main() async throws {
    guard let config = readLine() else { return }
    let binding = try BootstrapBinding()
    _ = try await binding.command(1, json: config)
    let service = try RemoteService()
    try await service.install()
    // The inherited stdin pipe makes unexpected host exit terminate this helper.
    while readLine() != nil {}
    try await service.close()
  }
}

private actor RemoteService {
  let flex: Flex
  var registration: Registration?
  var reverse: FlexConnection?

  init() throws { flex = try Flex() }

  func install() async throws {
    registration = try await flex.register("remote.rpc") { call in
      switch call.method {
      case "echo": return call.args
      case "throw": throw NSError(domain: "unexpected.remote", code: 99)
      case "customError":
        throw FlexRpcFailure(
          9001, message: "remote business reason", remoteStackTrace: "origin-remote:42")
      default: throw FlexRpcFailure.unknownMethod
      }
    }
    _ = try await flex.registerAsync("remote.keep") { [self] call in try await handle(call) }
  }

  func handle(_ call: FlexCall) async throws -> FlexMap {
    switch call.method {
    case "throwAsync":
      try await Task.sleep(nanoseconds: 1_000_000)
      throw NSError(domain: "unexpected.remote.async", code: 99)
    case "forwardError":
      guard let reverse else { throw FlexRpcFailure(37) }
      return try await reverse.call("throw", call.args)
    case "prepare": reverse = try await flex.lookup("dart.remote")
    case "echo": break
    case "async": try await Task.sleep(nanoseconds: 100_000_000)
    case "roundtrip":
      guard let reverse else { throw FlexRpcFailure(37) }
      return try await reverse.call("async", call.args)
    case "verify":
      guard let reverse else { throw FlexRpcFailure(37) }
      for method in ["echo", "async"] {
        let r = try await reverse.call(method, call.args)
        guard try r.getInt64("n") == 42 else { throw FlexRpcFailure(36) }
      }
      do {
        _ = try await reverse.call("unknown", call.args)
        throw FlexRpcFailure(36)
      } catch let error as FlexRpcFailure { guard error.code == 35 else { throw error } }
      do {
        _ = try await reverse.call("async", call.args, timeoutMillis: 1)
        throw FlexRpcFailure(36)
      } catch let error as FlexRpcFailure { guard error.code == 32 else { throw error } }
      let cancel = FlexCancellation()
      let task = Task { try await reverse.call("async", call.args, cancellation: cancel) }
      cancel.cancel()
      do {
        _ = try await task.value
        throw FlexRpcFailure(36)
      } catch let error as FlexRpcFailure { guard error.code == 31 else { throw error } }
    case "withdraw":
      try await registration?.unregister()
      registration = nil
    case "replace": registration = try await flex.register("remote.rpc") { $0.args }
    case "die": exit(0)
    default: throw FlexRpcFailure.unknownMethod
    }
    return call.args
  }

  func close() async throws { try await flex.close() }
}
