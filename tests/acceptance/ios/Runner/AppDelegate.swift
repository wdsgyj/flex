import Flutter
import UIKit

@main
@objc class AppDelegate: FlutterAppDelegate, FlutterPluginRegistrant {
  func register(with registry: FlutterPluginRegistry) {
    GeneratedPluginRegistrant.register(with: registry)
    if benchmark, let registrar = registry.registrar(forPlugin: "FlexBenchmark") {
      installBenchmarkChannels(registrar.messenger())
    }
  }

  private let benchmark =
    ProcessInfo.processInfo.environment["FLEX_RPC_BENCHMARK"] == "1"
    || Bundle.main.object(forInfoDictionaryKey: "FlexRpcBenchmark") as? Bool == true
  private var benchmarkChannel: FlutterMethodChannel?
  private var benchmarkBinary: FlutterBasicMessageChannel?
  private var primaryOwner: Task<BootstrapContext, Error>?
  private var secondaryOwner: Task<BootstrapContext, Error>?
  private var second: FlutterEngine?
  private var nativeRpc: Flex?
  private var nativeContext: BootstrapContext?

  override func application(
    _ application: UIApplication,
    didFinishLaunchingWithOptions options: [UIApplication.LaunchOptionsKey: Any]?
  ) -> Bool {
    if benchmark {
      application.isIdleTimerDisabled = true
      pluginRegistrant = self
      Task {
        do {
          let binding = try BootstrapBinding()
          let config: [String: Any] = [
            "realm": "flex.benchmark", "role": "host", "backend": "local",
            "credential": (0..<32).map { _ in Int(UInt8.random(in: 0...255)) },
            "resources": ["storage": ["budget_bytes": 512 << 20, "session_bytes": 128 << 20]],
          ]
          _ = try await binding.command(
            1, json: String(decoding: JSONSerialization.data(withJSONObject: config), as: UTF8.self)
          )
          let flex = try Flex()
          nativeRpc = flex
          _ = try await flex.registerCall("bench.local") { call in
            guard try call.args.getInt64("n") == 42 else { throw FlexRpcFailure(36) }
            return call.args
          }
        } catch { print("FLEX_BENCHMARK_FAIL \(error)") }
      }
      return super.application(application, didFinishLaunchingWithOptions: options)
    }
    primaryOwner = Task { try await AcceptanceBootstrap.attach() }
    secondaryOwner = Task { try await AcceptanceBootstrap.attach() }
    pluginRegistrant = self
    let engine = FlutterEngine(name: "flex.secondary", project: nil, allowHeadlessExecution: true)
    engine.run(withEntrypoint: "secondary")
    GeneratedPluginRegistrant.register(with: engine)
    second = engine
    DispatchQueue.main.asyncAfter(deadline: .now() + 10) {
      self.second?.destroyContext()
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
    return super.application(application, didFinishLaunchingWithOptions: options)
  }

  private func installBenchmarkChannels(_ messenger: FlutterBinaryMessenger) {
    benchmarkChannel = FlutterMethodChannel(name: "flex.bench.method", binaryMessenger: messenger)
    benchmarkChannel?.setMethodCallHandler { call, reply in
      if call.method == "caseBoundary" {
        // Test-only VM collection request between cases, outside every timer.
        NotificationCenter.default.post(
          name: UIApplication.didReceiveMemoryWarningNotification, object: nil)
        reply(nil)
      } else if call.method == "trial" {
        let path = FileManager.default.temporaryDirectory.appendingPathComponent(
          "flex-benchmark-trial")
        let trial =
          ProcessInfo.processInfo.environment["FLEX_BENCH_TRIAL"]
          ?? (try? String(contentsOf: path, encoding: .utf8)) ?? "0"
        reply(Int(trial.trimmingCharacters(in: .whitespacesAndNewlines)) ?? 0)
      } else if call.method == "metrics" {
        var usage = rusage()
        getrusage(RUSAGE_SELF, &usage)
        var stats = malloc_statistics_t()
        malloc_zone_statistics(nil, &stats)
        reply([
          "rss_peak_bytes": usage.ru_maxrss, "native_live_bytes": stats.size_in_use,
          "native_allocated_bytes": stats.size_allocated,
        ])
      } else if let args = call.arguments as? [String: Any], let n = args["n"] as? Int, n == 42 {
        reply(args)
      } else {
        reply(FlutterError(code: "fixture", message: nil, details: nil))
      }
    }
    benchmarkBinary = FlutterBasicMessageChannel(
      name: "flex.bench.binary", binaryMessenger: messenger,
      codec: FlutterBinaryCodec.sharedInstance())
    benchmarkBinary?.setMessageHandler { [weak self] message, reply in
      do {
        guard let data = message as? Data, let flex = self?.nativeRpc else {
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

}
