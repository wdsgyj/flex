import Foundation

#if canImport(FlexRuntime)
  import FlexRuntime
#else
  import CFlexRuntime
#endif

public struct FlexRpcFailure: Error, Sendable, Equatable, CustomStringConvertible {
  public let code: UInt32

  public let message: String
  public let remoteStackTrace: String
  // Swift Error has no throw-site stack. Typed failures capture construction;
  // ordinary Error uses an explicitly labelled catch-site stack instead.
  private let capturedStackTrace: String

  public init(_ code: UInt32, message: String? = nil, remoteStackTrace: String = "") {
    self.code = code
    self.message = message ?? Self.messageFor(code)
    self.remoteStackTrace = remoteStackTrace
    self.capturedStackTrace =
      remoteStackTrace.isEmpty ? Thread.callStackSymbols.joined(separator: "\n") : ""
  }

  public var description: String {
    "FlexRpcFailure(\(message), \(code))"
      + (remoteStackTrace.isEmpty ? "" : "\nRemote stack:\n\(remoteStackTrace)")
  }

  public static func == (lhs: Self, rhs: Self) -> Bool {
    lhs.code == rhs.code && lhs.message == rhs.message
      && lhs.remoteStackTrace == rhs.remoteStackTrace
  }

  fileprivate var sourceStackTrace: String {
    remoteStackTrace.isEmpty ? capturedStackTrace : remoteStackTrace
  }

  private static func messageFor(_ code: UInt32) -> String {
    [
      1: "InvalidConfig", 6: "RegistryUnavailable", 10: "DuplicateService", 11: "ServiceNotFound",
      12: "EndpointGone", 13: "ResourceExhausted", 14: "DeadlineExceeded", 15: "ShuttingDown",
      19: "AbiOrCoreMismatch",
      31: "Canceled", 32: "DeadlineExceeded", 33: "EndpointGone", 34: "ContextClosed",
      35: "UnknownMethod", 36: "HandlerFailure", 37: "PeerUnavailable", 38: "OutcomeUnknown",
      39: "InvocationModeMismatch", 40: "StreamClosed",
    ][code] ?? "RuntimeFailure"
  }

  public static var unknownMethod: Self { Self(35) }
}

public final class FlexCancellation: @unchecked Sendable {
  private let lock = NSLock()
  private var canceled = false
  private var listeners: [UUID: @Sendable () -> Void] = [:]

  public init() {}

  public var isCanceled: Bool { lock.withLock { canceled } }

  public func cancel() {
    let callbacks = lock.withLock { () -> [@Sendable () -> Void] in
      if canceled { return [] }
      canceled = true
      let v = Array(listeners.values)
      listeners.removeAll()
      return v
    }
    for callback in callbacks { callback() }
  }

  fileprivate func add(_ id: UUID, _ callback: @escaping @Sendable () -> Void) {
    let now = lock.withLock {
      if canceled { return true }
      listeners[id] = callback
      return false
    }
    if now { callback() }
  }

  fileprivate func remove(_ id: UUID) { _ = lock.withLock { listeners.removeValue(forKey: id) } }
}

public struct FlexCall: Sendable {
  public let method: String
  public let args: FlexMap
  private let request: UInt64

  init(_ method: String, _ args: FlexMap, _ request: UInt64) {
    self.method = method
    self.args = args
    self.request = request
  }

  public var isCanceled: Bool { rpcRaw(9, request).0 != 0 }
}

func rpcRaw(
  _ op: UInt32, _ a: UInt64, _ b: UInt64 = 0, _ c: UInt64 = 0, _ text: String = ""
) -> (UInt32, UInt64) {
  var out: UInt64 = 0
  let bytes = Array(text.utf8)
  if bytes.count > Int(UInt32.max) { return (1, 0) }
  let code = bytes.withUnsafeBufferPointer {
    flex_rpc(op, a, b, c, $0.baseAddress, UInt32($0.count), &out)
  }
  return (code, out)
}

@discardableResult private func rpc(
  _ op: UInt32, _ a: UInt64, _ b: UInt64 = 0, _ c: UInt64 = 0, _ text: String = ""
) throws -> UInt64 {
  let (code, out) = rpcRaw(op, a, b, c, text)
  if code != 0 { throw FlexRpcFailure(code) }
  return out
}

private func receivedFailure(_ code: UInt32, _ token: UInt64) -> FlexRpcFailure {
  guard token != 0 else { return FlexRpcFailure(code) }
  do {
    let map = try FlexMap.rpcAdopt(token)
    return FlexRpcFailure(
      code, message: try map.getString("message").toString(),
      remoteStackTrace: try map.getString("stackTrace").toString())
  } catch { return FlexRpcFailure(code) }
}

private func errorPrefix(_ text: String, _ limit: Int) -> String {
  var bytes = Array(text.utf8.prefix(limit))
  // String(decoding:) would add a replacement character beyond the byte limit.
  while !bytes.isEmpty && String(bytes: bytes, encoding: .utf8) == nil { bytes.removeLast() }
  return String(decoding: bytes, as: UTF8.self)
}

private func failRequest(_ request: UInt64, _ error: any Error) {
  let failure = error as? FlexRpcFailure
  let requested = failure?.code ?? 36
  let code: UInt32 = requested == 0 || requested == 30 ? 36 : requested
  do {
    let limits = ResourceLimits()
    let message = failure?.message ?? String(reflecting: error)
    let stack =
      failure?.sourceStackTrace ?? "Swift handler catch (throw-site unavailable)\n"
      + Thread.callStackSymbols.joined(separator: "\n")
    let details = try Flex().buildMap {
      try $0.putString("message", errorPrefix(message, limits.errorMessage))
      try $0.putString("stackTrace", errorPrefix(stack, limits.errorStack))
    }
    let status = try details.rpcBorrow { rpcRaw(7, request, UInt64(code), $0).0 }
    if status == 0 { return }
  } catch { /* Error reporting must still complete when storage admission fails. */  }
  _ = rpcRaw(7, request, UInt64(code))
}

private enum DispatchTable {
  static let lock = NSLock()
  nonisolated(unsafe) static var clients: [UInt64: RpcClient] = [:]
}

private func swiftRpcNotify(_ context: UInt64, _ request: UInt64) {
  let client = DispatchTable.lock.withLock { DispatchTable.clients[context] }
  if request == 0 { client?.invalidate() } else { client?.drain(request) }
}

public final class Registration: @unchecked Sendable {
  private let client: RpcClient, endpoint: BootstrapReply

  fileprivate init(_ client: RpcClient, _ endpoint: BootstrapReply) {
    self.client = client
    self.endpoint = endpoint
  }

  public func unregister() async throws {
    do { try await client.context.unregister(endpoint) } catch let error as BootstrapFailure {
      throw FlexRpcFailure(error.code)
    }
  }
}

public final class FlexConnection: @unchecked Sendable {
  private let client: RpcClient, token: UInt64

  fileprivate init(_ client: RpcClient, _ token: UInt64) {
    self.client = client
    self.token = token
  }

  deinit { _ = rpcRaw(3, token) }

  public func openStream(_ method: String, _ args: FlexMap, timeoutMillis: UInt64 = 0) async throws
    -> FlexStream
  {
    try await client.openStream(token, method, args, timeoutMillis)
  }

  public func call(
    _ method: String, _ args: FlexMap, timeoutMillis: UInt64 = 0,
    cancellation: FlexCancellation? = nil
  ) async throws -> FlexMap {
    let operation = FlexCancellation()
    if let cancellation, cancellation.isCanceled { throw FlexRpcFailure(31) }
    let listener = UUID()
    cancellation?.add(listener) { operation.cancel() }
    defer { cancellation?.remove(listener) }
    return try await withTaskCancellationHandler {
      if Task.isCancelled { operation.cancel() }
      return try await client.call(token, method, args, timeoutMillis, operation)
    } onCancel: {
      operation.cancel()
    }
  }
}

private struct Waiter: Sendable {
  let continuation: CheckedContinuation<FlexMap, any Error>
  let cancellation: FlexCancellation, listener: UUID
}

final class RpcClient: @unchecked Sendable {
  let context: BootstrapContext
  private let lock = NSLock()
  private var handlers: [UInt64: @Sendable (FlexCall) throws -> Void] = [:]
  private var waiters: [UInt64: Waiter] = [:]
  private var streams: [UInt64: FlexStream] = [:]
  private var opening: [UInt64: CheckedContinuation<FlexStream, any Error>] = [:]
  private var outputs: [UInt64: FlexOutput] = [:]
  private var closed = false

  init(_ context: BootstrapContext) throws {
    self.context = context
    DispatchTable.lock.withLock { DispatchTable.clients[context.handle] = self }
    let callback: @convention(c) (UInt64, UInt64) -> Void = swiftRpcNotify
    let code = flex_rpc_attach(
      context.handle, unsafeBitCast(callback, to: UInt.self), context.handle, 0)
    if code != 0 {
      _ = DispatchTable.lock.withLock { DispatchTable.clients.removeValue(forKey: context.handle) }
      throw FlexRpcFailure(code)
    }
  }

  func registerCall(_ name: String, _ handler: @escaping @Sendable (FlexCall) throws -> FlexMap)
    async throws -> Registration
  {
    try await registerImpl(name) { call, request in
      do {
        let result = try handler(call)
        try result.rpcBorrow { _ = try rpc(7, request, 0, $0) }
      } catch { failRequest(request, error) }
    }
  }

  func registerCall(
    _ name: String, _ handler: @escaping @Sendable (FlexCall) async throws -> FlexMap
  ) async throws -> Registration {
    try await registerImpl(name) { call, request in
      Task {
        do {
          let result = try await handler(call)
          try result.rpcBorrow { _ = try rpc(7, request, 0, $0) }
        } catch { failRequest(request, error) }
      }
    }
  }

  private func registerImpl(
    _ name: String, streaming: Bool = false,
    _ handler: @escaping @Sendable (FlexCall, UInt64) -> Void
  ) async throws -> Registration {
    let token = try rpc(1, context.handle, streaming ? 1 : 0)
    lock.withLock { handlers[token] = { call in handler(call, call.requestToken) } }
    do {
      let data = try JSONSerialization.data(withJSONObject: ["name": name, "registration": token])
      let endpoint = try await context.binding.command(
        10, handle: context.handle, json: String(decoding: data, as: UTF8.self))
      return Registration(self, endpoint)
    } catch {
      _ = lock.withLock { handlers.removeValue(forKey: token) }
      _ = rpcRaw(2, context.handle, token)
      if let error = error as? BootstrapFailure { throw FlexRpcFailure(error.code) }
      throw error
    }
  }

  func registerStream(
    _ name: String, _ handler: @escaping @Sendable (FlexCall, FlexOutput) async throws -> Void
  ) async throws -> Registration {
    try await registerImpl(name, streaming: true) { [self] call, request in
      let output = FlexOutput(request)
      lock.withLock { outputs[request] = output }
      let task = Task {
        do {
          try Task.checkCancellation()
          try await handler(call, output)
          output.stop()
          _ = rpcRaw(17, request)
        } catch {
          output.stop()
          failRequest(request, error)
        }
        _ = lock.withLock { outputs.removeValue(forKey: request) }
      }
      output.setTask(task)
      if rpcRaw(9, request).0 != 0 { output.stop() }
    }
  }

  func openStream(_ connection: UInt64, _ method: String, _ args: FlexMap, _ timeout: UInt64)
    async throws -> FlexStream
  {
    try Task.checkCancellation()
    guard !method.isEmpty, !method.utf8.contains(0), method.utf8.count <= ResourceLimits().method,
      timeout <= ResourceLimits().timeout
    else { throw FlexRpcFailure(1) }
    let request = try args.rpcBorrow { try rpc(11, context.handle, connection, $0) }
    let stream = FlexStream(request, method)
    return try await withTaskCancellationHandler {
      try await withCheckedThrowingContinuation { continuation in
        let inserted = lock.withLock {
          if closed { return false }
          streams[request] = stream
          opening[request] = continuation
          return true
        }
        if !inserted {
          _ = rpcRaw(8, request)
          _ = rpcRaw(6, request)
          continuation.resume(throwing: FlexRpcFailure(34))
          return
        }
        let status = rpcRaw(12, request, timeout, 0, method).0
        if status != 0 || Task.isCancelled { _ = rpcRaw(8, request) }
      }
    } onCancel: {
      _ = rpcRaw(8, request)
    }
  }

  func lookup(_ name: String) async throws -> FlexConnection {
    let text = String(decoding: try JSONEncoder().encode(name), as: UTF8.self)
    do {
      let endpoint = try await context.binding.command(11, handle: context.handle, json: text)
      if lock.withLock({ closed }) {
        _ = rpcRaw(3, endpoint.handle)
        throw FlexRpcFailure(34)
      }
      return FlexConnection(self, endpoint.handle)
    } catch let error as BootstrapFailure {
      throw FlexRpcFailure(lock.withLock { closed } ? 34 : error.code)
    }
  }

  func call(
    _ connection: UInt64, _ method: String, _ args: FlexMap, _ timeoutMillis: UInt64,
    _ cancellation: FlexCancellation
  ) async throws -> FlexMap {
    guard !method.isEmpty, !method.utf8.contains(0), method.utf8.count <= ResourceLimits().method
    else {
      throw FlexRpcFailure(1)
    }
    guard timeoutMillis <= ResourceLimits().timeout else { throw FlexRpcFailure(1) }
    let ms = timeoutMillis
    let request = try args.rpcBorrow { try rpc(4, context.handle, connection, $0) }
    return try await withCheckedThrowingContinuation { continuation in
      let listener = UUID()
      let inserted = lock.withLock {
        if closed { return false }
        waiters[request] = Waiter(
          continuation: continuation, cancellation: cancellation, listener: listener)
        return true
      }
      if !inserted {
        _ = rpcRaw(8, request)
        _ = rpcRaw(6, request)
        continuation.resume(throwing: FlexRpcFailure(34))
        return
      }
      cancellation.add(listener) { _ = rpcRaw(8, request) }
      let result = rpcRaw(5, request, ms, 0, method)
      if result.0 != 0 { _ = rpcRaw(7, request, UInt64(result.0 >= 31 ? result.0 : 36)) }
    }
  }

  fileprivate func drain(_ request: UInt64) {
    var event = FlexRpcEvent()
    var methodBytes = [UInt8](repeating: 0, count: ResourceLimits().method)
    let code = methodBytes.withUnsafeMutableBufferPointer {
      flex_rpc_event(context.handle, request, &event, $0.baseAddress, UInt64($0.count))
    }
    guard code == 0, event.kind != 0 else { return }
    if event.kind == 3 {
      _ = lock.withLock { handlers.removeValue(forKey: event.registration) }
      return
    }
    if event.kind == 8 {
      let ready = lock.withLock {
        (opening.removeValue(forKey: event.request), streams[event.request])
      }
      if let stream = ready.1 { ready.0?.resume(returning: stream) }
      return
    }
    if event.kind == 6 {
      lock.withLock { outputs[event.request] }?.accepted()
      return
    }
    if event.kind == 7 {
      lock.withLock { outputs.removeValue(forKey: event.request) }?.stop()
      return
    }
    if event.kind == 5 {
      do {
        let map = try FlexMap.rpcAdopt(event.args)
        lock.withLock { streams[event.request] }?.accept(map)
      } catch { _ = rpcRaw(8, event.request) }
      return
    }
    if event.kind == 2 {
      let stream = lock.withLock { streams.removeValue(forKey: event.request) }
      if let stream {
        let result = rpcRaw(6, event.request)
        let error = result.0 == 0 ? nil : receivedFailure(result.0, result.1)
        stream.finish(error)
        let ready = lock.withLock { opening.removeValue(forKey: event.request) }
        if let error { ready?.resume(throwing: error) } else { ready?.resume(returning: stream) }
        return
      }
      guard let waiter = lock.withLock({ waiters.removeValue(forKey: event.request) }) else {
        return
      }
      waiter.cancellation.remove(waiter.listener)
      let result = rpcRaw(6, event.request)
      if result.0 == 0 {
        do { waiter.continuation.resume(returning: try FlexMap.rpcAdopt(result.1)) } catch {
          waiter.continuation.resume(throwing: error)
        }
      } else {
        waiter.continuation.resume(throwing: receivedFailure(result.0, result.1))
      }
    } else {
      do {
        let args = try FlexMap.rpcAdopt(event.args)
        let method = String(decoding: methodBytes.prefix(Int(event.length)), as: UTF8.self)
        guard let handler = lock.withLock({ handlers[event.registration] }) else {
          throw FlexRpcFailure(33)
        }
        _ = rpcRaw(10, event.request)
        try handler(FlexCall(method, args, event.request))
      } catch { failRequest(event.request, error) }
    }
  }

  fileprivate func invalidate() {
    let streamState = lock.withLock {
      closed = true
      let values = (Array(streams.values), Array(opening.values), Array(outputs.values))
      streams.removeAll()
      opening.removeAll()
      outputs.removeAll()
      return values
    }
    streamState.0.forEach { $0.finish(FlexRpcFailure(34)) }
    streamState.1.forEach { $0.resume(throwing: FlexRpcFailure(34)) }
    streamState.2.forEach { $0.stop() }
    let pending = lock.withLock {
      closed = true
      let p = Array(waiters.values)
      waiters.removeAll()
      handlers.removeAll()
      return p
    }
    for w in pending {
      w.cancellation.remove(w.listener)
      w.continuation.resume(throwing: FlexRpcFailure(34))
    }
    _ = DispatchTable.lock.withLock { DispatchTable.clients.removeValue(forKey: context.handle) }
  }

  func close() async throws {
    invalidate()
    try await context.close()
  }

}

extension FlexCall { fileprivate var requestToken: UInt64 { request } }

extension Flex {
  public func registerCall(
    _ name: String, _ handler: @escaping @Sendable (FlexCall) throws -> FlexMap
  )
    async throws -> Registration
  { try await rpcClient().registerCall(name, handler) }

  public func registerCall(
    _ name: String, _ handler: @escaping @Sendable (FlexCall) async throws -> FlexMap
  ) async throws -> Registration { try await rpcClient().registerCall(name, handler) }

  public func registerStream(
    _ name: String, _ handler: @escaping @Sendable (FlexCall, FlexOutput) async throws -> Void
  ) async throws -> Registration {
    try await rpcClient().registerStream(name, handler)
  }

  public func lookup(_ name: String) async throws -> FlexConnection {
    try await rpcClient().lookup(name)
  }

  public func close() async throws {
    if let task = rpcLock.withLock({
      rpcClosed = true
      return rpcTask
    }) {
      try await task.value.close()
    }
  }
}
