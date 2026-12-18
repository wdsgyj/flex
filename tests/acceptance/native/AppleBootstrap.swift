import Foundation

// App host glue, compiled alongside the shared Swift binding.
enum AcceptanceBootstrap {
  static let state = State()
  static func attach() async throws -> BootstrapContext {
    let (core, id) = try await state.attach()
    return try await core.openContext("flutter.engine.\(id)")
  }
  actor State {
    private var count = 0
    private let ready: Task<BootstrapBinding, Error>

    init() {
      ready = Task {
        let binding = try BootstrapBinding()
        let credential = (0..<32).map { _ in Int(UInt8.random(in: 0...255)) }
        var config: [String: Any] = [
          "realm": "app.flex.default", "role": "host", "backend": "local", "credential": credential,
          "debug": ["enabled": true, "remote": true],
          "resources": ["data": ["validate_data": true]],
        ]
        #if os(macOS)
          let directory = NSHomeDirectory() + "/tmp/fr"
          try FileManager.default.createDirectory(
            atPath: directory, withIntermediateDirectories: true,
            attributes: [.posixPermissions: 0o700])
          config["backend"] = "pathname"
          config["directory"] = directory
        #endif
        let json = String(
          decoding: try JSONSerialization.data(withJSONObject: config), as: UTF8.self)
        let host = try await binding.command(1, json: json)
        try DataContract.run { name in
          let base = Bundle.main.resourceURL!.appendingPathComponent("data")
          return try Data(contentsOf: base.appendingPathComponent(name))
        }
        try DataContract.lifetime()
        print("FLEX_SWIFT_DATA_PASS")
        #if os(macOS)
          try RemoteAcceptance.start(config, host: host.handle)
        #else
          _ = host
          do {
            try await FlexRuntime().enableCrossProcess(.server())
            throw BootstrapFailure(code: 16, message: "iOS enabled cross-process")
          } catch let error as BootstrapFailure {
            guard error.code == 1 else { throw error }
          }
        #endif
        return binding
      }
    }

    func attach() async throws -> (BootstrapBinding, Int) {
      let core = try await ready.value
      count += 1
      return (core, count)
    }
  }
}

#if os(macOS)
  // Test-host lifecycle only. No process configuration enters the public Flex API.
  enum RemoteAcceptance {
    private static let lock = NSLock()
    private static var process: Process?
    private static var config: [String: Any] = [:]
    private static var host: UInt64 = 0
    static func start(_ settings: [String: Any], host: UInt64) throws {
      lock.lock()
      defer { lock.unlock() }
      self.config = settings
      self.host = host
      try launch()
    }
    private static func launch() throws {
      let p = Process()
      p.executableURL = Bundle.main.executableURL!.deletingLastPathComponent()
        .appendingPathComponent("FlexRpcHelper")
      let input = Pipe()
      p.standardInput = input
      p.standardOutput = FileHandle.standardOutput
      p.standardError = FileHandle.standardError
      var client = config
      client["role"] = "client"
      let bytes = try JSONSerialization.data(withJSONObject: client) + Data([10])
      try p.run()
      try input.fileHandleForWriting.write(contentsOf: bytes)
      process = p
    }
    static func restart() throws {
      lock.lock()
      defer { lock.unlock() }
      try launch()
    }
    static func stopBroker() async throws {
      let handle = lock.withLock { host }
      _ = try await BootstrapBinding().command(12, handle: handle)
    }
  }
#endif
