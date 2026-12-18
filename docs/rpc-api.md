# 跨语言 RPC

三语言共享同一份动态 Core；首次通信默认惰性初始化 local，无需宿主预先初始化。业务只使用 `Flex.registerCall / registerStream / lookup / FlexConnection.call`，参数和返回值均为 `FlexMap`。Dart 包不依赖 Flutter。

```dart
final flex = Flex();
final registration = await flex.registerCall('app.echo', (call) {
  if (call.method != 'echo') throw FlexRpcFailure.unknownMethod;
  return call.args;
});
final connection = await flex.lookup('app.echo');
final result = await connection.call('echo', flex.buildMap((b) {
  b.putString('text', 'hello');
}), timeout: const Duration(seconds: 1));
await registration.unregister();
await flex.close();
```

```swift
let flex = try Flex()
let registration = try await flex.registerCall("app.echo") { call in
  guard call.method == "echo" else { throw FlexRpcFailure.unknownMethod }
  return call.args
}
let connection = try await flex.lookup("app.echo")
let result = try await connection.call("echo", args, timeoutMillis: 1000)
try await registration.unregister()
try await flex.close()
```

```kotlin
// Activity/Fragment 的 lifecycleScope，或 ViewModel 的 viewModelScope。
lifecycleScope.launch {
    val flex = Flex()
    try {
        val registration = flex.registerCall("app.echo", lifecycleScope) { call ->
            if (call.method != "echo") throw FlexRpcFailure.unknownMethod
            // 继承 scope 的 dispatcher；耗时工作可用 withContext(Dispatchers.Default)。
            call.args
        }
        val connection = flex.lookup("app.echo")
        val result = withTimeout(1000) { connection.call("echo", args) }
        registration.unregister()
    } finally {
        flex.close() // 关闭操作即使在已取消的协程中也会完成。
    }
}
```

| 能力 | Dart | Swift | Kotlin |
| --- | --- | --- | --- |
| handler | `FutureOr<FlexMap>` | `registerCall` 同步/async 重载 | 同步 `registerCall`、协程 `registerCall(name, scope)` |
| 调用 | `FutureOr<FlexMap>` | `async throws` | `suspend call` |
| 取消 | `FlexCancellation` | `FlexCancellation`、Task 取消 | 标准 Job 取消、`withTimeout` |
| handler 检查 | `call.isCanceled` | `call.isCanceled` | `call.isCanceled`、协程 `ensureActive()` |

Kotlin 使用官方 `kotlinx.coroutines` 1.10.2；注册、发现、调用、注销、关闭、初始化与诊断均为 suspend，不阻塞 UI 等待。`registerCall` 的同步业务在 native 调用线程直接执行；协程重载 `registerCall(name, scope)` 要求带 Job 的 CoroutineScope，为每个注册建立受该 scope 管理的 SupervisorJob，每次调用是独立子协程，单次异常转为 RPC 错误，不取消其他调用或业务 scope。dispatcher 由 scope 决定，支持 lifecycleScope/viewModelScope；无指定 dispatcher 的 scope 遵循标准协程默认调度。Swift async handler 可自行调用 actor。

Kotlin 调用 Job 取消立即停止本地等待并通知 Rust，抛出 CancellationException；`withTimeout` 抛出 TimeoutCancellationException。RPC `timeoutMillis` 到期或对方取消 handler 则抛出 FlexRpcFailure（32/31），不取消调用方 Job。调用方取消/期限不能保证中断对方执行。注销/关闭会取消所管理的异步 handler；业务 scope 取消也会取消所属 handler，但不自动注销名称，注册仍由 unregister/close 管理。已取消 scope 上尚未启动的调用也返回 31，不会悬挂。

发现与诊断支持取消等待，取消中返回的 Connection 由内部回收。注册变更及生命周期命令一旦进入执行便完成提交，防止取消遗留 Context 或错误报告已经完成的升级；取消中的注册在提交后回滚。close/unregister 使用不可取消的清理段，完成撤销而不等待不合作的业务代码退出。Kotlin 公共接口不保留 Future、手动取消令牌或额外 suspend 适配入口。

默认 native handler 在调用线程进入，允许并发和重入；不隐式切主线程。Dart handler 始终投递到注册所在 isolate。同步 native handler 不得阻塞等待当前 isolate 的回调。Native 完成通知应快速返回，耗时 continuation 自行调度。超时不能抢占正在执行的同步 handler。

Android 通知复用线程已有的 JNI attachment；未附着的原生线程首次通知时以 daemon 附着，由 TLS 在线程退出时解除，不逐次 attach/detach。每次回调建立局部引用 frame 并清理 Java 异常，不跨线程保存 JNIEnv。DM 宿主在固定 root 线程启动 session 前附着、完成 VM 清理后再解除；JVM 已附着的线程保留原有归属。可运行的宿主示例见 `tests/dm/host.cc`，不修改外部 DM SDK。

Flutter 标准宿主默认合并 root isolate 与平台主线程：Android/iOS 从 3.29 起，macOS 从 3.35 起。因此 Android root 的同步 Kotlin 调用复用 JVM 主线程已有的 attachment；后台 isolate 不因此变成主线程，同步 native handler 仍在调用线程执行。后台 MethodChannel 默认经 Engine 投递平台主线程并通过端口回包，不要求业务在 Dart root isolate 手动转发；Android 创建 channel 时可指定后台 TaskQueue，将 native handler 调度到其线程池，默认串行但不保证固定 OS 线程。需要 UI/指定 actor 的业务仍须自行调度。

事件循环属于宿主 executor 的选择。Android 的 `ALooper` 不等于 `android.os.Looper`，单独 prepare 不能支持 Kotlin Handler；需要 Handler 时可让 DM executor 驻留 HandlerThread，wake 用 Handler.post，pump 始终回到同一线程。Apple 可用 CFRunLoopSource/Dispatch 唤醒固定 executor；Swift actor 的隔离仍遵循语言规则。此选择适用于宿主可控的 DM executor，不能据此迁移 Flutter Engine 管理的 root 线程。两者都不能自动消除指定其他线程/actor 的切换，亦不能通过阻塞或嵌套循环等待 Dart 回调。当前保留调用线程直接进入同步 native handler 的路径，不自动绑定 UI 线程。

注册与发现异步。不存在的名称立即失败；lookup 成功也不保证调用时仍可用。撤销停止新调用，已投递的调用可以完成；旧 Connection 不绑定同名替代服务。`Flex.close()` 结束该接入的服务和待完成调用，已取得的 Map/子视图仍可读取。Native 宿主在其通信作用域结束时调用 close；Dart isolate 退出由内部监视器清理。

`FlexRpcFailure` 提供 `code`、`message`、`remoteStackTrace`。普通同步/异步 handler 异常转为 36 HandlerFailure，并传递异常原因和调用栈；显式抛出 FlexRpcFailure 保留错误码与自定义原因。转发已经收到的错误保留原始远端栈，不用当前转发点替换；本地捕获栈仍由调用方语言管理。Dart 的 `toString`、Kotlin 的异常打印和 Swift 的 `description` 包含远端栈。

Dart 从 catch/Future 错误取得原始 StackTrace；Kotlin 从 Throwable 取得含 cause 的栈。Swift 普通 Error 不保存 throw-site：自动返回明确标注 `Swift handler catch (throw-site unavailable)` 的捕获点栈；FlexRpcFailure 在创建时捕获调用栈，或显式指定 `remoteStackTrace`。Release 栈可能需要对应 Dart symbols、R8 mapping、Apple dSYM 符号化。

```dart
// 显式业务失败；普通 throw StateError(...) 也会自动传递原因和调用栈。
throw FlexRpcFailure(9001, message: '余额不足');
// 调用端
try {
  await connection.call('pay', args);
} on FlexRpcFailure catch (error) {
  print(error); // code、message、remoteStackTrace
}
```

Swift：`throw FlexRpcFailure(9001, message: "余额不足")`；Kotlin：`throw FlexRpcFailure(9001, message = "余额不足")`。三语言均允许传 `remoteStackTrace`。错误详情通过内部 Map 承载，业务无需构造结果包装。`resources.call.error_message_bytes` 默认 4096，`error_stack_bytes` 默认 32768，均为 UTF-8 字节数，在完整字符边界截断；双端按各自配置校验，通信双方应配置一致。生成/传递详情还受数据与传输配额约束；生成、发布或发送队列无法容纳详情时尽量降为仅错误码，避免错误处理导致请求悬挂。Runtime 自身产生的取消、断连等错误通常没有远端栈（空字符串）。异常正文与栈会传给通信对端，业务不要将凭据写入异常；发现结果仍不公开方法列表，Debug 不采集错误正文或栈。

主要代码：10 DuplicateService、11 ServiceNotFound、13 ResourceExhausted、31 Canceled、32 DeadlineExceeded、33 EndpointGone、34 ContextClosed、35 UnknownMethod、36 HandlerFailure、37 PeerUnavailable、38 OutcomeUnknown（请求已提交但断连，可能已经执行）。其他运行时错误沿用 ABI 代码；自定义业务错误使用非零 u32，30 为内部 Pending，不可用作终态错误。取消/期限表示停止等待，不保证停止对方执行；迟到结果被消费，不自动重试。

## 单向流式 RPC

流式 RPC 只支持服务端输出：调用方使用 `connection.openStream(method, args)`，生产方使用 `registerStream` 注册异步 handler。输入仍是一个 `FlexMap`，输出是零个或多个 `FlexMap`；没有输入流和双向流。

```dart
final registration = await flex.registerStream('app.events', (call, output) async {
  for (var i = 0; i < 3; i++) {
    await output.send(flex.buildMap((b) => b.putInt64('index', i)));
  }
});
final connection = await flex.lookup('app.events');
final stream = await connection.openStream('events', args);
final subscription = stream.messages.listen((map) { /* broadcast, no replay */ });
await stream.done;
await subscription.cancel();
stream.close();
```

Swift 对应 `registerStream` 的 `async throws` handler、`stream.messages: AnyPublisher<FlexMap, FlexRpcFailure>` 与 `waitUntilDone()`；Kotlin 对应 `registerStream(name, scope) { call, output -> output.send(map) }`、`messages: Flow<FlexMap>` 与 `awaitDone()`。三种语言的 `FlexOutput.send` 都必须在 handler 的异步代码块中等待完成，handler 返回或抛错后 output 立即失效。

首次完整订阅才启动 handler；只等待 `done` 不启动。多个订阅者共享同一生产会话，取消订阅不会关闭会话；消息不回放，迟到订阅者只看到后续消息。`close()` 幂等地结束整个会话，关闭后再次订阅得到 `StreamClosed`。正常完成结束消息流，handler 异常同时结束消息流和完成等待，并携带错误码、message、远端调用栈。监听者抛出的异常留在语言层，不影响生产者。

期限从 `openStream` 起计算，包含等待首次监听的时间；缺省无期限。Prepared/Running 流均占 RPC 请求配额。每个输出同时等待的 send 数由 `resources.rpc.stream_sends` 控制，默认 64，含正在交付的一条；超限立即报 13，不积压到 Rust。没有额外隐式 idle/ACK 超时，业务应为可能永久暂停的操作指定期限。调用失败不自动重试；39 为调用模式不匹配，40 为 output/stream 已关闭。

Rust 不建立流消息 backlog，只在语言绑定中串行化 send，并等待语言入口接受当前消息；Kotlin 使用无 replay、无额外容量的 SharedFlow，Swift 遵循 Combine demand 可能丢弃消息，Dart 使用 broadcast StreamController。`send` 完成表示消费语言入口接受，不能理解为用户 listener 已处理。Dart 的标准 StreamController 可以内部排队，Kotlin collector 的异常不会回传给 emit，Swift listener/demand 遵循 Combine。Swift 数据交付在语言侧串行队列执行，不阻塞 Rust reader/worker；Kotlin 由绑定 coroutine 交给 SharedFlow。

跨进程使用独立的 StreamOpen/Ready/Start/Data/Accepted/End 控制，仍由相同 Inline/Shared 数据平面传输。

## 内部约束

发现操作与路由发布通过管理锁串行；业务调用不持有该锁。Handler 在发布前安装，注册失败回滚。请求先 prepare，再安装调用方 waiter，最后 start；结果只取一次。立即完成可在 start 返回前发生，Dart 随后直接取值；其他路径通过通知完成。

Native 使用进程存续的 C/JNI trampoline 和数字标识；Dart 使用 `Dart_PostCObject` 投递关闭安全的端口。没有跨 ABI 保存语言对象裸指针。撤销通知等到已投递调用取得 handler 后才移除绑定；上下文关闭会使 pending 调用以 ContextClosed 结束。一次 Core 期限 worker 管理所有请求。

多 Engine 及 Android/macOS 同进程 DM↔Flutter 独立 VM 已验收；每 Context 独立保存通知入口与端口，相同端口号另有 native 契约测试。DM 测试先 close 并结束请求，再关闭其 VM，动态库保留到进程退出；强制关闭/卸载仍需宿主解绑及通知屏障，不能从本测试推导通用安全性。具体边界见[独立 Dart VM](detailed-design.md#83-独立-dart-vm-与-dm-接入)。

消息复用数据 Core 的不可变 Owner，数据寿命独立于请求。根 Map 直接传递视图；语言中的嵌套 Map 作为独立 RPC 根发送时，当前实现可能重新编码。不承诺复制次数、回收时机或归还 OS 的行为。

当前默认上限：1024 个注册、4096 个 Connection、4096 个未取走的请求、方法 UTF-8 长度 256 字节、最长期限 24 小时。宿主可配置进程、Context 和 Session 配额，各层共同约束；见 [bootstrap](bootstrap-abi.md)。统一只读 `flex.debug` 查询数量、归属和持有关系，默认关闭，不采集正文/方法。

流式测试入口：`runtime/tests/stream.rs`、`rpc_vm.rs`、`rpc::stream::tests`；Dart `stream_contract.dart` 复用于 CLI、Flutter App 和跨进程 helper，Swift `StreamTests`，Android 真机/模拟器 `StreamAcceptance`。`verify.py apple` 包含 JIT/AOT 流回归与 helper 退出；`smoke_app.py` 要求流验收标记。`verify_dm.py / verify_dm_android.py` 验证真实独立 VM 间的双向流、大对象及远端异常。

P5 交付同进程 RPC，P6 增加 Android/macOS 直连，P7 自动选择 Inline/Shared 并保持视图存续；公共 API 不暴露传输和回收操作。

Android/macOS 的跨进程调用沿用相同 API，lookup 内部准备认证直连，call 异步完成。旧 Connection 不随服务替换或进程恢复重绑定；broker 单独停止不影响既有直连。协议、线程池及预算见 [RPC](rpc-wire.md)。iOS 始终仅同进程。

Runtime 统一使用 `flex.runtime` 或独立 `FlexRuntime`：Dart `FlexRuntime()`、Swift `try FlexRuntime()`、Kotlin `FlexRuntime()`。三者均提供异步 `initialize`、`enableCrossProcess`、`exportClientConfiguration`、`shutdown`。初始化可选 `resources`、Debug 权限和 `crossProcess`；省略资源使用[注释默认值](../config/runtime.example.jsonc)。

```dart
// 可选：在首次通信前主动指定策略；也可省略，使用惰性 local。
await flex.runtime.initialize(resources: {'registry': {'session_endpoints': 512}});
// 已开始本地通信也能升级；macOS 指定现有私有短目录，Android 可省略目录。
await flex.runtime.enableCrossProcess(CrossProcessOptions.server(directory: privateDirectory));
final privateConfig = await flex.runtime.exportClientConfiguration();
// App 经可信通路传递 privateConfig.encode()，client 进程：
await client.runtime.enableCrossProcess(CrossProcessOptions.client(
  host: ClientConfiguration.decode(received),
));
```

Swift 使用 `.server(directory:)` / `.client(host:)`；Kotlin 使用 `CrossProcessOptions.server(directory = …)` / `.client(host)`。不要记录配置的 encode 内容。重复主动 initialize 报错；相同有效配置的升级共享结果、成功后幂等，失败保留 local。无降级或角色切换。`shutdown` 作用于整个进程，与单个 `Flex.close()` 区分；关闭后只能显式初始化。完整并发和退出契约见[生命周期](registry-lifecycle.md)。
