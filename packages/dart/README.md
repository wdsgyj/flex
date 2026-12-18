# Flex Dart

Pure Dart immutable Map/List and RPC bindings for the shared Rust dynamic runtime. Requires Dart >=3.9 and a host configured with the matching Flex Core release and the current unversioned ABI. Supports arm64 iOS >=15, macOS >=12 and Android API >=26. No Flutter plugin is required.

```dart
import 'package:flex_bootstrap/flex.dart';

final flex = Flex(); // host embeds the dynamic Core; first RPC lazily starts local mode
final args = flex.buildMap((b) => b.putInt64('n', 42));
await flex.registerCall('app.echo', (call) => call.args);
final echo = await flex.lookup('app.echo');
final result = await echo.call('echo', args);
print(result.getInt64('n'));
await flex.close();
```

Calls return `FutureOr<FlexMap>`. Native handlers may complete synchronously; Dart handlers run asynchronously on their isolate. Registration does not choose a business executor. Use deadlines/cancellation for bounded work; unavailable connections fail and never rebind or retry automatically. Data views remain readable independently of RPC and context lifetime; there is no public data disposal operation. Map keys are exact UTF-8 String matches, duplicate keys are errors, and reusable `FlexKey` avoids preparing a repeated query key. Final String/bytes conversion allocates a language value.

Server streaming uses `registerStream` with an async `(call, output)` handler and
`await output.send(map)` inside its lifetime. `connection.openStream` returns a
session with broadcast `messages`, `done`, and explicit `close()`. The first
subscription starts production; canceling subscriptions does not close the
session. Messages are not replayed. Rust holds one language handoff at a time;
waiting sends are bounded by `resources.rpc.stream_sends` (default 64).

App constructors need no library name: Android uses `libflex_runtime.so` internally, and Apple resolves the startup-loaded framework through `DynamicLibrary.process()`. A standalone Dart CLI can pass `Flex(libraryPath: path)` or `FlexRuntime(libraryPath: path)`.

Host setup and all three language examples are in the SDK `docs/` directory. Debug is opt-in and read-only (`flex.debug`). Use the Core and bindings from one release, and keep its symbols for crash analysis.

`flex.runtime.initialize(resources: …)` optionally selects process policy before
first communication; duplicate active initialization fails. Android/macOS may
upgrade local communication in place with `enableCrossProcess` and explicit
`CrossProcessOptions.server(...)` / `.client(host: ...)`. Equal effective upgrades
share one result and are idempotent after success; conflicts fail. A server exports
private `ClientConfiguration` for App-controlled transfer. `runtime.shutdown()`
closes process communication; individual `flex.close()` does not. After shutdown,
explicit initialize is required. See SDK `docs/registry-lifecycle.md`.
