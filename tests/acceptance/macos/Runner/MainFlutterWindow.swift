import Cocoa
import FlutterMacOS

class MainFlutterWindow: NSWindow {
  private var primaryOwner: Task<BootstrapContext, Error>?
  private var secondaryOwner: Task<BootstrapContext, Error>?
  private var second: FlutterEngine?
  private var nativeRpc: Flex?
  private var nativeContext: BootstrapContext?
  private var benchmarkChannel: FlutterMethodChannel?
  private var benchmarkBinary: FlutterBasicMessageChannel?

  override func awakeFromNib() {
    if ProcessInfo.processInfo.environment["FLEX_DM_E2E"] == "1" {
      let controller = FlutterViewController()
      contentViewController = controller
      RegisterGeneratedPlugins(registry: controller)
      super.awakeFromNib()
      return
    }
    if ProcessInfo.processInfo.environment["FLEX_RPC_BENCHMARK"] == "1" {
      startBenchmark()
      super.awakeFromNib()
      return
    }
    primaryOwner = Task { try await AcceptanceBootstrap.attach() }
    secondaryOwner = Task { try await AcceptanceBootstrap.attach() }
    let controller = FlutterViewController()
    let frame = self.frame
    contentViewController = controller
    setFrame(frame, display: true)
    RegisterGeneratedPlugins(registry: controller)
    let engine = FlutterEngine(name: "flex.secondary", project: nil, allowHeadlessExecution: true)
    engine.run(withEntrypoint: "secondary")
    RegisterGeneratedPlugins(registry: engine)
    second = engine
    DispatchQueue.main.asyncAfter(deadline: .now() + 10) {
      self.second?.shutDownEngine()
      self.second = nil
      if let owner = self.secondaryOwner { Task { try? await owner.value.close() } }
      self.secondaryOwner = nil
    }
    Task {
      do {
        // Explicit host policy must win before any passive Context opens.
        _ = try await primaryOwner?.value
        let binding = try BootstrapBinding()
        for _ in 0..<100 {
          do {
            nativeContext = try await binding.openContext("acceptance.swift")
            break
          } catch { try await Task.sleep(nanoseconds: 50_000_000) }
        }
        guard let context = nativeContext else {
          throw BootstrapFailure(code: 6, message: "native context startup deadline")
        }
        _ = try await context.register("platform.native")
        nativeRpc = try await RpcAcceptance.install()
      } catch { print("FLEX_NATIVE_FAIL \(error)") }
    }
    super.awakeFromNib()
  }

  private func startBenchmark() {
    let controller = FlutterViewController()
    contentViewController = controller
    benchmarkChannel = FlutterMethodChannel(
      name: "flex.bench.method", binaryMessenger: controller.engine.binaryMessenger)
    benchmarkChannel?.setMethodCallHandler { call, reply in
      if call.method == "caseBoundary" {
        reply(nil)
      } else if call.method == "metrics" {
        var usage = rusage()
        getrusage(RUSAGE_SELF, &usage)
        var stats = malloc_statistics_t()
        malloc_zone_statistics(nil, &stats)
        reply([
          "rss_peak_bytes": usage.ru_maxrss, "voluntary_switches": usage.ru_nvcsw,
          "involuntary_switches": usage.ru_nivcsw, "native_live_bytes": stats.size_in_use,
          "native_allocated_bytes": stats.size_allocated,
        ])
      } else if let args = call.arguments as? [String: Any], let n = args["n"] as? Int, n == 42 {
        reply(args)
      } else {
        reply(FlutterError(code: "fixture", message: nil, details: nil))
      }
    }
    benchmarkBinary = FlutterBasicMessageChannel(
      name: "flex.bench.binary", binaryMessenger: controller.engine.binaryMessenger,
      codec: FlutterBinaryCodec.sharedInstance())
    Task {
      do {
        let binding = try BootstrapBinding()
        let dir = NSHomeDirectory() + "/tmp/b" + String(UUID().uuidString.prefix(6))
        try FileManager.default.createDirectory(
          atPath: dir, withIntermediateDirectories: true, attributes: [.posixPermissions: 0o700])
        var settings: [String: Any] = [
          "realm": "flex.benchmark", "role": "host", "backend": "pathname", "directory": dir,
          "credential": (0..<32).map { _ in Int(UInt8.random(in: 0...255)) },
          "resources": [
            "storage": ["shared": ProcessInfo.processInfo.environment["FLEX_BENCH_INLINE"] != "1"]
          ],
        ]
        if let threshold = ProcessInfo.processInfo.environment["FLEX_BENCH_THRESHOLD"],
          let bytes = Int(threshold)
        {
          settings["resources"] = ["storage": ["shared": true, "inline_bytes": bytes]]
        }
        let host = try await binding.command(
          1, json: String(decoding: JSONSerialization.data(withJSONObject: settings), as: UTF8.self)
        )
        try RemoteAcceptance.start(settings, host: host.handle)
        let flex = try Flex()
        nativeRpc = flex
        _ = try await flex.registerCall("bench.local") { call in
          guard try call.args.getInt64("n") == 42 else { throw FlexRpcFailure(36) }
          return call.args
        }
        let reverse = BenchmarkReverse()
        _ = try await flex.registerCall("bench.reverse") { call in
          try await reverse.invoke(call, flex: flex)
        }
        // Both endpoints validate and read the same field; binary channels also
        // materialize an independent response encoding, as their API requires.
        await MainActor.run {
          self.benchmarkBinary?.setMessageHandler { message, reply in
            do {
              guard let data = message as? Data else {
                reply(nil)
                return
              }
              let map = try flex.readMap(Array(data))
              guard try map.getInt64("n") == 42 else {
                reply(nil)
                return
              }
              reply(Data(try map.toBytes()))
            } catch { reply(nil) }
          }
        }
      } catch { print("FLEX_BENCHMARK_FAIL \(error)") }
    }
  }
}

private actor BenchmarkReverse {
  private var connection: FlexConnection?

  func invoke(_ call: FlexCall, flex: Flex) async throws -> FlexMap {
    if connection == nil { connection = try await flex.lookup("dart.remote") }
    return try await connection!.call("echo", call.args)
  }
}
