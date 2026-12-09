import Foundation

/// Private connection credentials. Use encode only for App-controlled transfer.
public struct ClientConfiguration: Sendable, CustomStringConvertible {
  fileprivate let encoded: String

  public static func decode(_ encoded: String) -> ClientConfiguration {
    ClientConfiguration(encoded: encoded)
  }

  public func encode() -> String { encoded }

  public var description: String { "ClientConfiguration(<private>)" }
}

public struct CrossProcessOptions: Sendable, CustomStringConvertible {
  public var description: String { "CrossProcessOptions(<private>)" }

  fileprivate let input: String

  public static func server(realm: String? = nil, backend: String? = nil, directory: String? = nil)
    throws -> CrossProcessOptions
  {
    var input: [String: Any] = ["role": "server"]
    if let realm { input["realm"] = realm }
    if let backend { input["backend"] = backend }
    if let directory { input["directory"] = directory }
    return CrossProcessOptions(
      input: String(decoding: try JSONSerialization.data(withJSONObject: input), as: UTF8.self))
  }

  public static func client(host: ClientConfiguration) throws -> CrossProcessOptions {
    guard let bytes = host.encoded.data(using: .utf8),
      let input = try JSONSerialization.jsonObject(with: bytes) as? [String: Any],
      input["role"] as? String == "client"
    else { throw BootstrapFailure(code: 1, message: "Invalid client configuration") }
    return CrossProcessOptions(input: host.encoded)
  }
}

/// Process-wide lifecycle shared by all language bindings and Flex adapters.
public final class FlexRuntime: Sendable {
  private let binding: BootstrapBinding

  public init() throws { binding = try BootstrapBinding() }

  /// Optional; first communication otherwise initializes local mode lazily.
  public func initialize(
    resources: [String: Any] = [:], debugEnabled: Bool = false, debugRemote: Bool = false,
    crossProcess: CrossProcessOptions? = nil
  ) async throws {
    let input: [String: Any] = [
      "resources": resources, "debug": ["enabled": debugEnabled, "remote": debugRemote],
    ]
    let json = String(decoding: try JSONSerialization.data(withJSONObject: input), as: UTF8.self)
    _ = try await binding.command(1, json: json)
    if let crossProcess { try await enableCrossProcess(crossProcess) }
  }

  /// Equal effective settings join the same upgrade and are idempotent after success.
  public func enableCrossProcess(_ options: CrossProcessOptions) async throws {
    _ = try await binding.command(15, json: options.input)
  }

  public func exportClientConfiguration() async throws -> ClientConfiguration {
    ClientConfiguration.decode(try await binding.command(16).json)
  }

  /// Process-wide; independent of closing an individual Flex adapter.
  public func shutdown() async throws { _ = try await binding.command(17) }
}
