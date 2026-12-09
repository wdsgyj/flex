import Foundation

#if canImport(FlexRuntime)
  import FlexRuntime
#else
  import CFlexRuntime
#endif

public struct BootstrapFailure: Error, Sendable {
  public let code: UInt32
  public let message: String

  public init(code: UInt32, message: String) {
    self.code = code
    self.message = message
  }
}

public struct BootstrapReply: Sendable {
  public let handle: UInt64
  public let json: String
}

/// Platform-internal adapter. Public Flex data/RPC is implemented in later phases.
public final class BootstrapBinding: @unchecked Sendable {
  public let instance: [UInt8]
  private static let worker: OperationQueue = {
    let q = OperationQueue()
    q.name = "dev.flex.bootstrap"
    return q
  }()

  public init(expectedInstance: [UInt8]? = nil) throws {
    guard flex_runtime_abi_version() == 1 else {
      throw BootstrapFailure(code: 19, message: "Unsupported ABI")
    }
    var id = [UInt8](repeating: 0, count: 16)
    let code = flex_runtime_info(&id)
    guard code == 0 else {
      throw BootstrapFailure(code: code, message: "Core identity unavailable")
    }
    guard expectedInstance == nil || expectedInstance == id else {
      throw BootstrapFailure(code: 19, message: "Core instance mismatch")
    }
    instance = id
  }

  public func command(_ operation: UInt32, handle: UInt64 = 0, json: String = "null") async throws
    -> BootstrapReply
  {
    let instance = instance
    Self.worker.maxConcurrentOperationCount = Int(ResourceLimits().values[10])
    return try await withCheckedThrowingContinuation { continuation in
      Self.worker.addOperation {
        do {
          continuation.resume(
            returning: try Self.execute(operation, handle: handle, json: json, instance: instance))
        } catch { continuation.resume(throwing: error) }
      }
    }
  }

  private static func execute(_ operation: UInt32, handle: UInt64, json: String, instance: [UInt8])
    throws -> BootstrapReply
  {
    let bytes = Array(json.utf8)
    var result = FlexReply()
    defer { flex_reply_release(&result) }
    let code = instance.withUnsafeBufferPointer { id in
      bytes.withUnsafeBufferPointer { data in
        flex_command(
          id.baseAddress, operation, handle, data.baseAddress, UInt64(data.count), &result)
      }
    }
    let length = Int(result.length)
    let body = String(
      decoding: UnsafeBufferPointer(start: result.data, count: length), as: UTF8.self)
    guard code == 0 else { throw BootstrapFailure(code: code, message: body) }
    return BootstrapReply(handle: result.handle, json: body)
  }

  public func openContext(_ label: String) async throws -> BootstrapContext {
    let encoded = String(decoding: try JSONEncoder().encode(label), as: UTF8.self)
    let reply = try await command(2, json: encoded)
    return BootstrapContext(binding: self, handle: reply.handle)
  }
}

public final class BootstrapContext: @unchecked Sendable {
  let binding: BootstrapBinding
  let handle: UInt64

  init(binding: BootstrapBinding, handle: UInt64) {
    self.binding = binding
    self.handle = handle
  }

  public func register(_ name: String) async throws -> BootstrapReply { try await named(4, name) }

  public func lookup(_ name: String) async throws -> BootstrapReply { try await named(5, name) }

  private func named(_ op: UInt32, _ name: String) async throws -> BootstrapReply {
    let json = String(decoding: try JSONEncoder().encode(name), as: UTF8.self)
    return try await binding.command(op, handle: handle, json: json)
  }

  public func unregister(_ endpoint: BootstrapReply) async throws {
    _ = try await binding.command(6, handle: handle, json: endpoint.json)
  }

  public func close() async throws { _ = try await binding.command(3, handle: handle) }

  deinit {
    let binding = binding
    let handle = handle
    Task { _ = try? await binding.command(3, handle: handle) }
  }
}
