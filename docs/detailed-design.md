# Flex 跨语言数据与 RPC 详细设计

日期：2026-12-08  
状态：P0～P9 已完成并验收，本地 SDK 已交付。公开通信接口为 `register / lookup / FlexConnection`；平台与协议的实际边界以 [bootstrap](bootstrap-abi.md)、[RPC](rpc-wire.md) 和[发布说明](release.md)为准。

## 1. 目标、范围与设计状态

提供 Dart、Kotlin/JVM 和 Swift 之间的统一结构化数据与 RPC API。普通用户无需理解数据来自堆还是共享内存、调用经过函数桥接还是 socket、底层是否发生复制以及存储何时回收。

文中的状态含义：

- **已确认方向**：来自当前讨论，实施时应遵守。
- **建议默认值**：为使方案完整而提出，仍可调整。
- **待验证**：需要平台原型、性能测量或互通测试支撑，不能作为现有能力宣传。

### 1.1 已确认方向

1. 参考 FlexBuffers，优先优化访问 API 与实现，降低学习自定义 Schema 的负担。
2. Swift、Kotlin 和 Dart 的数据模型、主要方法及行为大体相同。
3. 不公开 `Document` 概念；用户直接操作 Map、List、字符串和二进制数据。
4. 数据存储由运行库管理，不公开释放、引用计数或归还内存池的操作，不承诺回收时间。
5. Unix socket 提供中心化注册与服务发现；client 以长连接会话作为存活依据。
6. 同进程直接调用并使用堆缓冲区；跨进程使用 socket 控制通路，数据可内联或置于共享内存。
7. 公开 API 隐藏路由和存储策略；不承诺零拷贝。
8. Dart 调用 native 返回 `FutureOr`，native 决定立即完成或异步完成。
9. native 调用 Dart 始终异步，在目标 isolate 中执行。
10. Endpoint 注册只建立路由，不强制绑定事件循环；native handler 默认由调用入口直接进入，按需自行调度。
11. 保留独立的只读 Debug API，展示资源、归属、持有关系及近期事件。
12. iOS 仅做同进程通信。支持跨进程的平台使用 socket 与共享内存后端，不扩大 iOS 范围。
13. 使用 `register` 注册 Endpoint，`lookup` 查询并取得 `FlexConnection`；查询不公开可调用方法列表。
14. RPC 参数与结果统一为 `FlexMap`；不提供公共 Dynamic Value，也不提供 `getValue/putValue`。
15. Map 重复 key 报错，不覆盖；native handler 允许并发进入，业务自行调度。
16. 查询不保证后续调用时可用；call 对已知不可用目标立即报错，不等待服务恢复或隐式重连。
17. sessionId/requestId/上下文等内部消化；普通 API 不要求填写或处理它们。
18. App 内每个进程仅一份共享 native runtime 实例，所有语言绑定和多个 Engine/isolate 均接入它；不同进程运行同一份 Core 实现，各自持有实例。
19. Core 使用 Rust 实现，iOS、Android、macOS 均以动态库交付；Apple 平台显式保留 C ABI 导出，Android 在 `JNI_OnLoad` 中完成 JNI native 方法注册。

### 1.2 第一版范围建议

- 支持命名服务、双向请求响应、单次调用取消请求、结构化错误和调试快照。
- 优先保持 FlexBuffers 数据格式兼容，不修改 key 索引或加入自定义字段 ID 格式。
- 第一版不提供流式 RPC、自动业务重试、旧 Connection 透明重绑定、分布式对象能力系统。
- 暂不支持接收进程将收到的共享区域直接导出给第三进程；转发时由发送后端准备自己的载荷。
- iOS 仅支持 App 内同进程通信，不纳入跨进程、app extension 通信或 Unix socket/共享内存后端。Android 优先验证跨进程后端；macOS 使用平台后端单独验证。

### 1.3 设计演进原则

默认只维护最新设计，不追求历史兼容。除非用户明确要求兼容，设计与实现变更直接替换旧方案，无需另行确认；主动清理被替代的代码、入口、别名、配置转换、迁移分支和预留占位，不保留 legacy 层或并行版本，不使用 v1/v2 等 API、符号或文件后缀。各语言绑定、测试和文档同步统一到当前契约。

明确要求兼容时，仅实现指定范围并记录退出条件。上游 FlexBuffers 格式互操作仍是独立的既定要求，不意味着保留项目内部历史实现。后续修改遵循 [项目约定](../AGENTS.md)。

## 2. 抽象分层

```mermaid
flowchart TD
    A[公开 API：Flex / FlexConnection / 数据集合] --> B[统一 RPC：请求、完成、错误、取消]
    B --> C[路由与绑定：发现、Endpoint、会话]
    C --> D[LocalTransport：直接调用与运行时桥接]
    C --> E[SocketTransport：控制帧与载荷描述]
    D --> F[内部存储与持有关系]
    E --> F
    F --> G[堆分配 / 共享区域 / 内存池]
    H[Debug：快照、资源关系、事件] -.观测.-> B
    H -.观测.-> C
    H -.观测.-> F
```

| 层 | 负责 | 不负责 |
| --- | --- | --- |
| 公开数据 API | 类型访问、构建、集合遍历、显式值转换 | 暴露地址、分配器、传输方式 |
| 统一 RPC | 一次完成、错误、请求期限、取消、未完成请求保活 | 平台线程调度细节 |
| 路由与绑定 | 名称解析、实例识别、Endpoint 绑定、后端选择 | 业务重试、字段解析 |
| 传输 | 请求和结果送达、连接状态、帧解析、载荷交付 | 更改业务错误语义 |
| 存储 | 地址有效性、持有关系、共享区域发布、复用条件 | 规定业务对象的使用期限 |
| 语言适配 | C ABI、JNI、Swift 桥接、Dart isolate 通知 | 对业务隐式转为平台主线程 |

所有语言适配器必须接入同一个进程内 Rust Core 实例，通过统一 C ABI 接入 Dart FFI、Kotlin JNI 和 Swift。Core 自行实现 FlexBuffers 格式的受支持子集，不集成整套上游库；官方实现仅作格式参考与临时独立互通测试。实现契约见 [P3 数据核心](data-core.md)。各语言只保留语法包装、运行时通知与必要的访问优化，不各自实现一套服务路由或持有协议。

三个平台均由唯一 Rust 动态库提供 Core，不在语言包装库中重复静态链接 Core。默认首次通信惰性初始化 local，重复主动初始化报错；local 可原地升级为 server/client，同有效配置升级幂等且并发共享结果。Engine/isolate 销毁不直接销毁仍被其他上下文使用的 Core。Swift 和 Kotlin 通常运行在不同平台，“共享”指使用同一 Core 代码及所在进程的唯一实例，不表示一个实例跨操作系统或跨进程存在。动态库的装载、符号与 ABI 规则见第 13 节。

本地和跨进程后端共用数据与错误契约；调用耗时、是否同步完成、执行线程、对象包装身份和底层存储身份不属于等价保证。

## 3. 统一数据模型与公开 API

本节数据方法名为工作草案；已确认不提供通用动态值对象。

### 3.1 数据类型

| 类型 | 公共表达 | 说明 |
| --- | --- | --- |
| Null | 显式 null 值 | 与 Map 中字段缺失分开 |
| Bool | `Bool` | 不自动转换为数值 |
| Int64 | Dart `int`、Kotlin `Long`、Swift `Int64` | 第一版原生平台采用有符号 64 位范围 |
| Float64 | Dart `double`、Kotlin/Swift `Double` | 不隐式转换字符串或整数 |
| String | 各语言 String；可选 `FlexString` | 按需创建语言字符串 |
| Bytes | `FlexBytes` | 不默认暴露裸指针 |
| List | `FlexList` | 可混合受支持类型，通过明确类型 getter 读取 |
| Map | `FlexMap` | 第一版仅 String key |
| Typed list | 同类型数值列表 | 具体数值类型与布局支持需验证 |

不是所有 FlexBuffers 类型都必须暴露为公共类型。遇到未支持的类型应报告错误，不静默截断无符号整数或窄化数值。

公共层不提供 Dynamic Value。Map/List 的嵌套足以表达复杂业务数据，读取时显式使用 `getMap/getList/getString/getInt64` 等。为遍历混合列表，可提供有限的 `typeOf(key/index) → FlexType` 枚举（Null/Bool/Int64/Float64/String/Bytes/Map/List/受支持数值列表），它不返回动态载荷，不提供隐式转换。内部仍需解释 FlexBuffers 类型标签，不将上游 Reference 暴露给业务。

### 3.2 构建和读取

已实现 API、装载方式与基线见[数据 API](data-api.md)。以下代码使用同一适配器实例 `flex`。

```dart
final player = flex.buildMap((map) {
  map.putString('name', 'Alice');
  map.putInt64('health', 100);
  map.putList('tags', (tags) {
    tags.addString('online');
  });
});

final health = player.getInt64('health');
final tags = player.getList('tags');
final tag = tags.getString(0);
```

```kotlin
val player = flex.buildMap { map ->
    map.putString("name", "Alice")
    map.putInt64("health", 100L)
}
val health = player.getInt64("health")
```

```swift
let player = try flex.buildMap { map in
    try map.putString("name", "Alice")
    try map.putInt64("health", 100)
}
let health = try player.getInt64("health")
```

共同命名：Map 使用 `putX`，List 使用 `addX`，读取使用 `getX`。Swift 的 `try` 和 Kotlin/Dart 的异常形式遵循各语言习惯，不强行消除语言语法差异。

Builder 在构建回调中有效，回调结束后禁止继续修改。返回值只读，不提供改变已发布消息的 setter。构建既有数据时是否复制或共享属于内部策略。

### 3.3 一致的访问语义

建议采用严格 getter：

- `getInt64(key)`：缺失报 `MissingKey`，null 或其他类型报 `TypeMismatch`。
- `getInt64Or(key, fallback)`：仅缺失返回 fallback，类型错误仍报告。
- `containsKey(key)`：显式 null 也算存在。
- `isNull(key)`：缺失报错，存在则检查是否 null。
- List 越界报 `IndexOutOfRange`。
- key 大小写敏感，按合法 UTF-8 字节精确匹配，不隐式执行 Unicode 规范化。
- 为兼容 FlexBuffers 的零结尾 key，拒绝包含 U+0000 的 key；空 key 应正常支持。
- Map 重复 key 必须报 `DuplicateKey`，不能覆盖；跨语言输入校验也拒绝重复 key。
- 不承诺 Map 的插入顺序；遍历依据实际格式的 key 排序。
- 建议不为集合提供隐式深度相等；显式深度比较可后续增加。
- 拒绝 API 实际收到的未配对 UTF-16 surrogate，报告 `InvalidString`；Swift String 创建时已修复的输入按修复后的内容处理。

### 3.4 Dart Map 优化

1. String 查询增加 ASCII 直接比较路径，避免每次 `utf8.encode`。
2. Unicode 查询采用与格式排序一致的流式 UTF-8 比较；明确代理对与非法字符串输入的处理。
3. 提供可选 `FlexKey`，在初始化阶段处理 key，供重复查询复用；不承诺内部采用哪种存储。
4. `getInt64` 等直接定位并读取标量，不创建通用动态值包装。
5. `FlexMap` 包装缓存索引起点、索引宽度、元素数量等元数据。
6. 移除成功访问路径中的诊断路径拼接，出错或开启详细追踪时再收集。
7. 提供按索引读取 key 的能力；按 key/index 使用类型 getter，遍历不必创建全部 key 字符串。
8. 不将消息自动还原成 Dart 内置 Map/List。

正常路径无临时 key 编码数组、无诊断字符串是实现目标；是否实现零分配必须用 AOT 分配测量确认。

Swift 优先借用 String 的连续 UTF-8，短字符串的临时栈搬运允许存在。Kotlin/JVM 可以直接比较 ASCII，Unicode 使用流式比较或可复用 key。三种实现共享匹配语义，不要求代码结构相同。

同类型数组需要单独验证格式的元素宽度与布局，不能把任意 FlexBuffers vector 无条件视为固定宽度原生数组。

实现用法与当前限制见 [RPC API](rpc-api.md)；本地请求状态机和三语言绑定已在 P5 验收。

## 4. 服务与 Connection API

### 4.1 名称和角色

- **Endpoint**：可接收调用的服务实例。
- **Connection**：调用方持有的 Endpoint 绑定。
- **Context**：内部通信域中的语言接入上下文；Dart 接入上下文包含 isolate 归属。
- **Session**：长连接对应的内部会话。

名称描述能力，例如 `app.storage`，不包含 Kotlin、Swift 或 Dart。名称在通信域内唯一。

### 4.2 调用示例

```dart
final storage = await Flex.lookup('app.storage');
final args = flex.buildMap((map) {
  map.putString('key', 'theme');
});
final result = await storage.call('read', args);
final value = result.getString('value');
```

`register` 和 `lookup` 均异步完成。`lookup` 返回绑定某个具体 Endpoint 实例的 `FlexConnection`，必要的路由解析和链路准备由内部完成，用户不调用 `connect`。它不保证该 Endpoint 在未来依然可用。查询完成后：

```dart
FutureOr<FlexMap> call(String method, FlexMap args);
```

普通调用方使用 `await`。不得依赖某个方法永久同步完成，部署变化可以使其返回 Future。

接收方示意：

```dart
final registration = await Flex.registerCall('app.settings', (call) {
  return flex.buildMap((result) {
    result.putString('theme', 'dark');
  });
});
```

`call` 仅公开 `method` 和 `args`，按需附加期限和协作取消能力。不公开请求 ID、会话 ID、进程上下文、路由标识和载荷句柄；处理函数也不需要将这些信息带入响应。

建议 Kotlin 以 `suspend`、Swift 以 `async throws` 提供调用接口。Dart 使用 `FutureOr` 保留同步完成路径。native handler 的立即/异步完成适配接口需要平台原型后定稿，保证一次完成，不要求三种语言在异步语法上完全一致。

RPC 参数与结果均为 `FlexMap`，空结果返回空 Map，不支持任意根值或 Dynamic Value。

### 4.3 注册与查询行为

- 重复名称注册报错，不覆盖现有实例。
- `lookup` 在目标不存在时报 `ServiceNotFound`，不隐式等待其出现；未来若增加等待服务，使用单独的显式接口。
- `registerCall` / `registerStream` 返回注册对象，可 `unregister()` 撤销服务；该动作只表达停止接收新请求，不表达释放内存。
- 撤销后，在途调用建议允许继续完成；上下文结束或连接断开则按对应错误处理。
- 旧 Connection 不自动绑定到后来注册的同名服务。
- 同进程注册也需参与中心化命名仲裁；本地调用入口在注册成功后才公开可见。

### 4.4 查询边界与 Endpoint 信息

单个 `lookup(name)` 返回 `FlexConnection`；若提供 `listEndpoints()`，仅返回当前域内允许看到的 Endpoint 名称及最小必要状态，不返回方法列表、参数结构、返回结构、注册上下文或会话信息。

协议不提供 ListMethods、反射或方法枚举功能。调用者按双方事先约定的 method 名称调用，未知方法返回 `UnknownMethod`，不能在错误中附带支持的方法清单。Debug 也不自动枚举支持的方法；已发生请求的方法名可以按诊断授权策略观测。隐藏方法清单是减少暴露，不替代服务访问权限检查。

### 4.5 call 的可用性检查与快速失败

`lookup` 的成功只确认当时解析并准备了目标绑定，不作为调用成功保证。每次 call 在排队和准备大载荷前检查：

1. 绑定是否已撤销、所属上下文是否退出、Endpoint 代次是否仍有效。
2. 所需会话是否已关闭，或底层连接是否发生已知终止错误。
3. 请求能否提交；发送/握手失败时立即结束，不为等待服务恢复而重试。

已知失败时 Dart 可直接抛出异常，Kotlin/Swift 按其异步 API 立即失败；错误使用稳定 code 和可读原因，不暴露 socket 路径、内部 ID 或地址。远端才知道的 EndpointGone、拒绝调用等，在收到通知时立即完成失败。

call 不隐式重新 lookup、不替换 Endpoint、不等待重连、不做健康探测后再发送。操作系统尚未通知的断连、进程卡死或请求送达后的崩溃无法在入口瞬间获知，由首个 I/O 错误、对端拒绝或请求期限结束调用；“第一时间”定义为运行库获知失败后立即报告，不承诺瞬时判断远端存活。

## 5. 标识、作用域与状态机

以下标识仅由 runtime 管理。普通调用、注册参数、响应与业务错误不公开这些字段；授权 Debug 接口可提供只用于诊断的不透明标识：

| 标识 | 含义 |
| --- | --- |
| RealmId | 应用实例或显式通信域 |
| BrokerEpoch | 注册中心当前运行代次 |
| ProcessInstanceId | 本次进程运行实例，不等于 PID |
| ContextId | Engine、isolate 或原生接入上下文 |
| SessionId | 当前注册会话或进程间会话 |
| EndpointId + generation | 具体服务实例，防止编号复用 |
| RequestId | 会话内唯一的请求标识，双向调用需区分发起方 |
| StorageId / RegionId + generation | 数据存储和共享区域实例 |

标识均不包含可直接解引用的跨进程地址。对端 PID/UID 由平台凭据获取，作为身份信息，不用 PID 单独承担实例唯一性。

状态机建议：

```text
注册会话：Connecting → Handshaking → Active → Closed
Endpoint：Registering → Active → Withdrawn
Connection：Connecting → Ready → Unavailable
调用方请求：Created → Submitted → Completed / Failed / TimedOut / Canceled
接收方执行：Accepted → Running → Finished
共享区域：Building → Published → Reusable 或 Retired
```

调用方超时/取消不直接令接收方进入 Finished；接收方可能继续执行。每侧请求状态和数据持有关系分别管理。

## 6. 注册中心与服务发现

初始化事务、独占启动、状态机、关闭顺序、异常恢复与当前实现范围详见[注册中心生命周期设计](registry-lifecycle.md)。该文档是本节的实施细化；P6/P7 已实现私有路由发布和 Inline/Shared 能力握手，具体实现边界见 [RPC](rpc-wire.md)。

### 6.1 启动与握手

1. 首次通信惰性初始化唯一 local Core，或由 App 主动指定策略；跨进程必须由 App 显式选择 server/client，并可从 local 原地升级。iOS 只使用进程内注册表。
2. 通过平台 socket credentials 获取对端身份，并实施通信域访问检查。
3. 交换协议标识、能力、消息上限、运行实例和会话标识。
4. 建立长期注册会话；该会话负责注册、发现、变更通知和撤销。
5. 注册中心为 Endpoint 分配实例标识，维护其所属 Process/Context。

注册中心由宿主进程持有，第一版不实现独立守护进程和自动选主。socket 地址、文件权限和发现凭证由平台启动层设置，不进入业务 register/lookup 参数。

### 6.2 固定名称与短地址

可以使用固定的逻辑名称，默认 `flex.registry`。它只在指定应用通信域中固定，不能是全系统共享且无隔离的唯一名字。具体 socket 地址由同一平台解析器生成，client/server 共用相同规则，并加入应用域隔离信息；隔离值来自启动配置，不依赖客户端可随意声明的字符串。

默认后端策略：

- Android/Linux 优先使用受支持的 abstract namespace，地址为固定短前缀加应用/用户/通信域的固定长度摘要。abstract 地址不受文件系统目录长度影响，但仍受 `sockaddr_un.sun_path` 容量限制，也不靠文件权限提供隔离，须校验对端身份与域凭证。
- 使用 pathname socket 的平台，采用宿主选择的私有短目录加固定 basename `r.sock`；完整地址必须满足当前平台 sockaddr 限制，并为必要终止符预留空间。Linux 常见容量 108 字节、Darwin 常见 104 字节，实际按平台结构和地址长度规则处理，不把数字写死为统一限制。
- App 数据目录可能很长，不将完整沙箱路径或服务名直接拼入 socket 地址。平台层可以选择允许访问的短运行目录，或在启动时交付已连接 fd 等受支持方案；所有实例必须使用相同的地址解析规则。
- 路径上限按编码后的字节数检查，禁止静默截断，否则可能连接到不同域。
- iOS 没有 socket 地址：固定逻辑名映射到 App 内唯一注册表。

相对路径可以缩短 pathname，但只有 client/server 对同一工作目录有明确约定时才指向同一个 socket。普通 `bind/connect` 没有可移植的 dirfd 相对解析接口；不能只把两端都改成 `r.sock` 就认为地址一致。App runtime 不得为绑定或连接调用进程级 `chdir/fchdir`，它会影响并发代码。仅在宿主已经提供固定工作目录的受控环境中启用相对地址；其他环境使用平台短地址方案。

地址不可用、过长或权限不满足时，初始化/lookup 返回明确错误，不截断、不改变全局 cwd。启动锁、路径创建与清理归宿主 runtime；发现已存在路径时先区分活动 broker 和陈旧文件，不直接 unlink 可能属于活动实例的 socket。

相同的地址长度校验也适用于进程间 RPC listener，不仅用于注册中心。后端若采用 broker 协助交付 socketpair/已连接句柄，可避免为每个服务创建额外的 pathname；无论具体后端如何选择，client/server 不自行拼接路径。

### 6.3 注册与查询

```mermaid
sequenceDiagram
    participant Provider as 服务方
    participant Broker as 注册中心
    participant Caller as 调用方
    Provider->>Broker: Register(name, context, capabilities)
    Broker-->>Provider: EndpointId + generation
    Caller->>Broker: Lookup(name)
    Broker-->>Caller: 内部 Endpoint 绑定（不含方法清单）
    alt 同一进程
        Caller->>Caller: 绑定本地 Endpoint
    else 不同进程
        Caller->>Provider: 建立或复用进程间 socket，校验会话
        Provider-->>Caller: 连接握手成功
    end
```

注册中心只做控制与发现，不默认中转所有业务调用。同进程判断使用当前 Core 的进程实例与已登记 Endpoint，不依赖对方自行填写的 PID。

进程间连接建议按进程对复用，双向请求复用全双工连接。连接同时建立时，使用进程实例排序等确定性规则消除重复连接。实际是交换连接地址还是由 broker 协助交付已连接句柄，由平台后端决定。

### 6.4 两种连接生命周期

必须区分：

- **注册连接**：关闭时，撤销该 client 会话登记的 Endpoint，不再提供新的发现结果。
- **进程间 RPC 连接**：关闭时，终止该连接上的调用与导出持有关系，执行共享区域退役流程。

注册中心单独失败时，已经建立的直连 RPC 不立即中断；新的发现暂不可用。宿主可恢复注册连接和重新注册，但不会把旧 Connection 偷换成新实例。注册表条目撤销与已有直连的有效性分开处理：broker 会话丢失本身不代表服务 handler 已退出；提供方显式撤销或终止实际 Endpoint 时，现有调用绑定才按对应状态结束。

## 7. RPC 传输与调用流程

### 7.1 内部统一提交结果

本地适配器使用稳定 C ABI，提交结果在逻辑上为：

```text
Completed(payload)
Failed(error)
Pending(requestToken)
```

ABI 不直接传递 Dart Future、Swift 对象布局或 JVM 对象指针。载荷通过 Core 管理的不透明引用交付给各语言适配器。具体结构对齐、错误码和符号版本在 ABI 实施文档中定稿。

### 7.2 同进程调用

1. Connection 已持有本地 Endpoint 绑定，执行第 4.5 节的快速可用性检查。
2. 保持参数数据有效，建立一次完成的请求记录。
3. Dart 通过 FFI 进入 Core，Core 经 C ABI/Swift 或 JNI/Kotlin 适配器调用 handler。
4. handler 立即完成，返回结果/错误；Dart 直接得到值或抛出错误。
5. handler 异步完成，返回 Pending；Dart 获得 Future，之后由目标 isolate 完成。

请求记录必须先于启动 handler 可见，处理异步操作抢先完成的竞争。可以在内部合并入口返回前收到的完成结果，但不得丢失或重复完成。

native → Dart 不内联执行 Dart handler，即便当前调用栈来自该 isolate。始终投递给目标 isolate，再经 FFI 交付完成结果。

### 7.3 跨进程调用

1. 执行第 4.5 节的快速可用性检查，分配内部请求标识并保留参数。
2. 发送后端准备 Inline 或 Shared 载荷。
3. 将控制帧加入有界写队列，接收方 socket I/O 层解析帧。
4. 验证 Endpoint 代次、载荷范围、资源限制和格式。
5. 建立接收侧数据持有对象，进入对应语言 handler；Dart 接收则投递 isolate。
6. 结果使用相同规则作为 Response 发送。
7. 调用方按请求 ID 完成结果；跨进程调用始终异步。

I/O 线程不得因耗时业务被长时间占用。P6 使用独立 reader/writer、4 个 native worker 和有界派发队列；Dart 始终 post 到 isolate。native 的耗时、主线程或串行处理仍自行调度；具体线程不构成公共保证。当前协议与预算以 [RPC](rpc-wire.md) 为准。

### 7.4 帧与控制消息

Unix stream socket 需要显式分帧，并处理部分读取、部分写入和连接关闭。

建议公共帧头包含：长度、版本、消息类型、flags、请求 ID；消息体包含目标 Endpoint、方法标识或 UTF-8 方法名、期限信息和载荷描述。头长、字节序与最大帧长需编码规格定稿。

控制消息至少包括：

| 消息 | 用途 |
| --- | --- |
| Hello / HelloAck | 版本、能力、会话握手 |
| Register / Lookup / ListEndpoints / Unregister | 注册与发现，仅 broker 连接，不枚举方法 |
| Request / Response / Error | 请求、结果、错误 |
| Cancel | 协作取消 |
| RegionOffer / RegionAck | 共享区域句柄交付及可用确认 |
| DropExport | 正常结束远端持有关系，可批量发送 |
| EndpointGone / Goodbye | 服务变更和正常关闭通知 |

请求交付与数据持有交接必须有清楚的提交点。发送队列持有载荷；接收方未获准使用前不能发布用户视图；重复/迟到的持有通知必须可识别，不造成计数下溢。

### 7.5 Inline 和 Shared

- Inline：小载荷附在 socket 帧内；接收侧仍按 Flex 数据格式访问。
- Shared：控制帧携带 `regionId + offset + length + generation + exportId`。
- 首次 RegionOffer 使用平台句柄传递，后续只传区域标识；不能把发送方 fd 数字当作接收方 fd。
- 共享内存只存储数据，socket 通知负责唤醒；第一版不引入共享环形队列。
- 阈值和池化方式使用第 15 节初始内部配置，再按实测调优。
- 普通堆数据首次跨进程发送允许复制到共享区域。

## 8. 线程、并发与顺序

### 8.1 已确认执行原则

| 方向 | 原则 |
| --- | --- |
| Dart → native | 默认直接在当前调用线程进入；native 自行切线程时转为异步 |
| native → Dart | 始终异步，由目标 isolate 执行 handler |
| Dart 完成 → native 底层回调 | 可直接在执行该 isolate 的当前线程经 FFI 调用，回调应快速返回 |
| native 异步完成 → Dart | 通知 isolate，由 isolate 完成对应 Future，工作线程不能任意进入 Dart |
| native → native | 允许直接进入，业务自行满足线程要求 |

isolate 当前执行线程不等于永久固定线程 ID，也不保证是平台主线程。Kotlin `suspend` 恢复遵循协程上下文，Swift `async` 恢复遵循 actor/executor 规则；不承诺 await 后业务代码在 Dart 线程继续执行。

native-call-Dart 的桥接约束也适用于 Swift actor 隔离和 Kotlin 平台线程访问。FFI 不豁免语言并发与 UI 线程约束。

### 8.2 已确认并发契约

- native Endpoint 默认允许多调用方并发进入，不隐式串行化。
- Dart handler 在 isolate 中执行，但异步等待时其他请求可交错进入。
- 不保证全局顺序、不同 Connection 的顺序或响应完成顺序。
- socket 帧有序不等于业务执行有序。
- 需要串行语义的 native 服务自行调度；未来可增加统一的串行适配器。
- 同步 native handler 不得阻塞等待需要当前 Dart isolate 处理的请求。
- native → Dart 始终投递，减少通用 RPC 中的同步 Dart 重入。

底层区域在发布前完成写入，并由后端执行适当的线程/进程间发布与获取同步。不能把普通共享指针写入或一次 socket 写入当作适用于所有存储布局的完整同步协议。

### 8.3 独立 Dart VM 与 DM 接入

目标包含 DM Dart 与 Flutter Dart 的通信，不要求属于同一 VM。进程内仍共享唯一 Rust Core；跨进程沿用 Socket/Inline/Shared。两端始终异步投递自己的 isolate；不跨 VM 传 Dart 对象、SendPort 或 Dart_Handle，只交付 Core 持有的数据及接收端新建的包装对象。

每个接入保存目标 VM 提供的 PostCObject 地址及端口，禁止全局缓存一份 Dart API/DL 表、按裸端口号路由或通过 RTLD_DEFAULT 猜测 VM。端口号可在不同 VM 重复，函数地址也不能充当唯一 VM 身份。拟由宿主内部 VM attachment 归属多个 Context，业务 register/lookup/call 不增加 VM 参数。

任意 VM 强制关闭/卸载需要宿主生命周期屏障：停止该 attachment 接入及通知 → 关闭所属 Context、撤销服务并结束请求 → 等待在途通知退出 → 由宿主关闭 VM。超时保持关闭中，不能据此卸载通知入口。不能只依赖 VM 内的 isolate 退出监视器或 finalizer；通知失败需使接入有界结束。宿主同时协调本 VM 的 FFI/finalizer，不破坏其他接入已经取得的数据，也不关闭共享 Core/broker。此通用屏障尚未实现，普通 Context close 不能替代它，因为通知可能已被复制到其他线程。

DM 公开扩展允许宿主直接使用 Dart API 创建独立 isolate/group，并负责 make runnable、消息通知、pump 和微任务；独立 isolate 不等于独立 VM。DM_InitializeEmbedder 的单 VM 约定及 FM 复用同一 VM 约束其集成方案，不否定独立 isolate 或与 Flutter 通信。Flex 不接管 DM/Flutter 的 VM 初始化/清理，也不要求取得完整 Embedder API 动态导出。

2026-12-09，scripts/verify_dm.py 在 macOS arm64 Release 沙箱 App 通过真实独立双 VM 验收：DM Dart 3.14.2 / Flutter Dart 3.9.2，校验同 PID、同 Core instance、不同 PostCObject 地址。覆盖双向及嵌套回调、Unicode/嵌套 Map/256 KiB 字节、32 并发、未知方法、取消/期限、关闭未完成请求、旧 Connection 失效、DM 正常关闭 VM 后 Flutter 和保留子视图存续，以及请求/连接归零。发布到最终路径后再次运行通过。

Android 真机通过 `scripts/verify_dm_android.py --dm-sdk <SDK目录>` 验收相同双 VM 场景；测试宿主在 root 启动前以 `flex-dm-root` 附着 JNI，验证 2000 次同步 Kotlin echo、异常恢复及挂起后的线程身份。`scripts/check_android_jni.py --device SERIAL` 直接执行生产通知代码，覆盖 JVM 已附着线程、12 个原生线程的 60037 次通知、重入、Java 异常及 TLS 退出回收。两项脚本不修改外部 DM 工程。

测试宿主仅消费现有 DM SDK 的 internal session ABI 8 来启动/泵送其独立 VM；DM 静态归档重链接为测试动态库，仅导出三个测试入口，VM 符号全部隐藏。DM 先 close Flex、完成请求再关闭 session/VM，库保持装载到进程退出；未修改 DM 工程。runtime/tests/rpc_vm.rs 另以 native 入口覆盖相同端口号。待补通用 attachment/退出屏障竞争、DM VM 重建/强制退出/卸载及 iOS DM 组合；现有有限用例不代表任意两个 VM/系统版本的全局状态均可共存。

## 9. 内存与资源管理

### 9.1 公共契约

1. 构建完成的数据只读。
2. 子视图可以独立保存，不要求用户保留根 Map。
3. 异步调用期间，运行库保持使用中的参数和结果有效。
4. 已获得的数据不因 Connection 撤销或连接断开而突然失效。
5. 不提供公共 `free/release/dispose` 数据内存操作。
6. 不承诺对象不可达后立即回收、不承诺归还 OS、不承诺零拷贝。

存储可以释放、进入池、缓存或延迟回收。视图持有整块底层存储，保留小子视图可能保留较大区域；需要独立数据时可提供显式值复制能力，但不将某种回收结果作为其承诺。

### 9.2 进程内持有关系

```text
FlexMap / FlexList / FlexString / FlexBytes
                     ↓
           语言内部 Owner
                     ↓
           Core 存储引用
                     ↓
       堆 / 共享映射 / 池化区域
```

普通子视图共享语言 Owner，不为每个字段单独 malloc，也不在每次 getter 上执行 Core retain/release。

Swift 使用 ARC；Dart 使用 NativeFinalizer 等平台清理机制；Kotlin/JVM 使用按目标版本适配的清理机制。它们负责结束本地持有关系，不决定存储最终归还方式。Dart 适配器应合理报告外部内存，监测 GC 清理延迟造成的压力。

Builder 扩容期间内部使用偏移，不暴露可逃逸的裸地址。完成构建后禁止写入，尽量复用已有分配，不为缩小容量强制复制。

普通 API 不返回可绕过生命周期管理的裸 native 数组、指针或 ByteBuffer。后续若增加互操作入口，需要验证派生切片的保活链，不能仅靠闭包约定假装实现静态借用检查。

### 9.3 跨进程持有关系

- 本地视图共同持有一个本地 Owner。
- 本地 Owner 对应发送方登记的一份导出持有关系，而不是每个字段一份。
- 区域管理方记录 `exportId → peerSession + storage/range + generation`。
- 接收方不再持有时，运行库发送 DropExport，可批量合并。
- RPC 完成与 DropExport 分离；接收方可以长期保留请求中的子视图。
- 第一版建议一个外部会话一个导出池或可独立退役的池代次。
- 不要求共享内存中存在一个跨进程全局原子引用计数。

正常路径只有在本地和全部远端持有条件都结束后，区域才具备复用条件；具备条件不等于必须立即释放。

### 9.4 异常断连与池退役

socket 关闭定义会话结束，不等价于确认进程死亡。进程可能还活着，并继续读取已经收到的数据。

因此断连时：

1. Connection 和在途 RPC 按断连语义结束。
2. 撤销会话能力，停止接受该会话新请求。
3. 对仍可能被对端映射的存储，不能简单清零引用后覆盖复用。
4. 退役有关共享区域/池代次，停止重新分配其内容。
5. 本端未结束的视图保持有效；远端既有映射由平台存储对象机制保持有效。
6. 结束本端不再需要的映射和句柄引用；物理回收时机由平台机制决定。

退役不能通过截断 backing object、覆盖旧槽位或重新命名同一个存储对象来破坏旧视图。平台若无法提供所需存续保证，需使用复制后端或限制该平台能力，而非更改普通 getter 的数据有效性。

Unix socket 在进程退出且无其他持有者保留连接时会报告关闭，但没有实时发现上限。控制 socket 默认不跨进程继承/转交；配置 close-on-exec 等生命周期约束。

### 9.5 内存预算

预算至少覆盖：构建中容量、发送队列载荷、接收中载荷、活跃共享区、退役区和空闲池。

长期保存的数据不能为回收预算而被静默破坏。超预算时限制新分配、退役池增长和新请求；报告资源错误并在 Debug 中给出持有来源。GC/ARC 不提供确定的低内存峰值，需要实测与配额机制。

## 10. 错误、期限、取消与生命周期

建议错误分类：

| 分类 | 示例 |
| --- | --- |
| 发现/绑定 | ServiceNotFound、DuplicateService、EndpointGone、RegistryUnavailable |
| 通信 | PeerUnavailable、ConnectionRefused、Disconnected、ProtocolMismatch、MalformedFrame、AddressTooLong、AddressUnavailable |
| 调用 | UnknownMethod、RemoteFailure、DeadlineExceeded、Canceled |
| 数据 | MissingKey、DuplicateKey、TypeMismatch、IndexOutOfRange、InvalidData、InvalidString |
| 资源 | ResourceExhausted、PayloadTooLarge |

错误结构为 code、message、remoteStackTrace；不要求业务读取 requestId/sessionId/上下文信息。适配器捕获 handler 同步/异步异常并传递原因与调用栈，原生异常不跨 C ABI 展开；Swift 普通 Error 仅能提供带标记的捕获点栈。原因/栈长度由初始化资源配置限制，转发保留原始栈；错误处理资源不足时尽量退化为仅错误码。发现不公开方法列表，Debug 不记录错误正文或栈。具体契约见 [RPC API](rpc-api.md)。

- 请求在调用方只完成一次。
- 不自动重试业务 RPC，尤其不能因响应丢失重做有副作用的操作。
- 超时表示调用方停止等待，不保证对端未执行或停止执行。
- 取消是协作请求，不撤销已发生的副作用。
- 迟到响应仍需消费并结束其载荷持有关系，不能因为没有待完成请求就泄漏存储。
- 连接断开时，结果可能属于“已经执行但结果未知”，错误应支持表达这一事实。
- 跨进程期限不直接比较未同步的墙钟；使用调用方计时与传递剩余预算等方式，具体编码需定稿。
- 正常关闭先停止新注册/新请求，可选等待在途请求，超过期限后结束会话。

## 11. 背压、身份与协议校验

### 11.1 背压

为每会话/进程设置待完成请求数、发送队列字节数、最大载荷和共享存储预算。采用第 15 节的初始默认值，并允许运行库启动配置覆盖，之后按基线测量调优。

默认容量不足立即报 ResourceExhausted，不建立无界等待，不阻塞 Dart isolate。后续如启用异步等待容量，等待队列本身也必须有界，且被请求期限和取消覆盖。

第一版建议为取消、归还持有关系和错误通知预留控制通路容量，避免数据流量满载后无法归还资源。

### 11.2 身份与平台边界

- 使用 Unix socket 平台凭据，结合通信域 token/连接握手验证对端，不信任消息中的 PID 声明。
- 连接交换的端点标识只能在所属会话中解释，验证目标实例和代次。
- 共享描述验证区域归属、offset/length 溢出、范围、代次和导出状态。
- 句柄接收失败、帧截断、握手拒绝时关闭未接纳句柄，处理资源泄漏。
- 限制帧长度、嵌套深度、集合大小以及待导入区域数量。
- 第一版建议信任边界为同一应用的合作进程，不把共享内存中的可写对端视为完全恶意参与者。

只读 API 不代表生产方无法修改 backing memory。对于互不信任的进程，需要额外的封存/只读发布能力或复制校验路径；不能仅依靠一次验证防止后续修改。

## 12. Debug 与可观测性

三语言统一从 `flex.debug` 获取 `FlexDebug`，提供异步只读操作：

| 操作 | 用途 |
| --- | --- |
| `snapshot` | 分页资源、事件、容量；可选已有对端汇总 |
| `inspect(resourceId)` | 单项资源与关系；资源已消失返回空 |
| `explainRetention(storageId)` | 存储的持有图，过宽/过深返回 partial |

Dart 使用 Future，Swift 使用 async throws，Kotlin 使用 kotlinx.coroutines 的 suspend。资源统一为 id、kind、state、detailsJson、links；关系为 createdBy/managedBy/belongsTo/holds。ID 仅为 Debug 标识，包含资源类别与序号，必须与进程 source 一起使用；无 native 地址，不用于业务路由。detailsJson 是诊断元数据，允许后续扩展。

宿主 bootstrap 的 `debug.enabled` 默认 false；`debug.remote` 另行默认 false。远端查询要求双方开启 remote，并复用已认证直连的独立控制协议；不注册公开 Debug 服务，不自动查找/连接进程。iOS 只有本进程。启动失败或 shutdown 后仍可使用最近授权读取遗留诊断。权限仅隔离未授权对端和普通业务入口，不把同进程代码视为安全边界。

snapshot 默认 limit=12（1～16），每个 source 独立 nextCursor；后续分页指定该 source。includePeers 只汇总已有直连，默认关闭；指定 source 只查询该来源。对端查询默认 250ms、最大 1000ms，所有对端共享一次绝对截止时间；无业务重试。missingSources 分别报告权限拒绝 5、容量限制 13、超时 14、不可达 37；complete 表示此次请求来源收集完整，不表示已读完所有分页。不能对不同进程的单调时钟做大小比较，快照也不是全局原子视图。

资源目录包括 Process、Registry（含失败回滚资源）、Context、注册会话/Endpoint、Registration、Connection、Request、语言句柄/Owner、Storage、Region、Export、Pool/缓存及派发队列。注册会话标注内核提供的 PID（不可得时为空）；本地 Session 与 Context 关联。请求记录归属、年龄、期限、终态；语言取得参数/结果后，其句柄保留原请求和 Context 的诊断归属。共享区记录代次、提交/Ack/归还条件与退役原因；断连后仍存在的读者可继续追踪。启动/关闭阶段、错误与 rollback_pending 由 Process 记录承载。

目录只保存值与 Weak 元数据；快照/检查/持有图复制元数据，不取得业务 View 或映射的强持有，不跟踪每个 getter 包装器。语言对象共享同一 Core 句柄时，显示该持有者及 Owner 引用数量，不枚举每个语言对象。归还池、空闲、容量下降均不代表内存已归还 OS。

事件环 128 条、单页 8 条，带 sequence、进程内单调时间及累计 dropped；eventAfter 从最后读到的 sequence 继续。错误计数最多 64 个桶，较大的业务错误聚合到 64。不采集正文、字符串 key、方法名/列表、凭证、路由地址或密钥。资源已结束时 inspect 返回空，可结合有界终结事件定位；不保留无限历史。

单次来源报告最多 12KB，聚合输出受 C ABI 16KB 约束；过大来源显式列入 missingSources，可缩小页面并单独查询。持有图最多 16 项、8 层、32 个访问 ID，达到边界返回 partial，再用 inspect 沿关系查看。并发本地收集最多 4 个，远端请求在独立 worker/8 项队列执行，8 个待响应槽及每链路 8 个 Debug 发送槽独立限额。Debug 不能消耗 Cancel/DropExport 的保留队列。

定位示例（三语言概念相同）：

```dart
final page = await flex.debug.snapshot(limit: 8);
final process = await flex.debug.inspect('process:0'); // 启动阶段/错误/回滚
for (final r in page.sources.single.resources) {
  if (r.kind == 'storage') {
    final graph = await flex.debug.explainRetention(r.id);
    print(graph.resources.map((r) => '${r.kind}: ${r.state}'));
  }
}
```

启动失败看 Process 的 stage/last_error/rollback_pending；33/37 看 Connection、所属 Endpoint/Context 和 peer_lost；38 结合 request_terminal 判断请求可能已执行，必须由业务决定是否重新发起；13 看 pool 容量、queue_rejected/storage_budget_rejected 及持有图。调试接口没有释放、回收、重试或修改资源的操作。

## 13. 平台接入与待验证事项

| 平台 | 需要验证 |
| --- | --- |
| Dart/Flutter | FFI 入口、NativeCallable/消息通知、isolate 退出、外部内存清理、AOT 分配行为 |
| Kotlin/Android | Rust `.so`、JNI_OnLoad/RegisterNatives、JNI 线程附着、JVM 引用保活、共享映射与内核能力 |
| Swift/iOS | 仅同进程：Rust 动态 framework、导出符号保留、签名嵌入、ARC、Swift 并发隔离和多 isolate 接入 |
| Swift/macOS | Rust 动态 framework/dylib、导出符号保留、签名与装载路径，以及 pathname/socket/共享句柄权限 |
| 全平台 | 多 Engine/多 isolate、单 Core 实例、动态库打包、协议校验和当前 ABI 一致性 |

共享内存是后端抽象，不规定所有平台必须采用同一个系统调用。iOS 直接裁剪跨进程后端，保留相同的 register/lookup/call 公共 API。Kotlin/JVM 不等于 Kotlin/Native，后者第一版不纳入范围。

只维护当前协议、ABI 与语言 API，所有组件同步升级，不保留旧实现或降级路径。握手校验协议标识和能力交集，拒绝不匹配数据；FlexBuffers 受支持子集继续做上游互操作测试。

### 13.1 Rust Core 与稳定 ABI

- Rust 产物使用 `crate-type = ["cdylib"]`，对外只提供统一 C ABI，不导出 Rust ABI、Vec/String/Arc 布局或 Rust trait 对象。
- 共享头文件可用 cbindgen 生成；结构使用明确整数宽度、长度与 `repr(C)`，复杂对象使用内部不透明 handle。跨 ABI 分配的数据由 Core 对应入口管理，不让各语言自行调用不同分配器释放。
- 对外入口使用 `extern "C"`，以固定、无改编名称导出；Rust 2024 edition 使用 `#[unsafe(no_mangle)]` 等相应写法。该属性不能替代链接器导出清单和最终产物检查。
- 普通失败转为状态码与错误结构，禁止 Rust panic 或外语异常跨 ABI 展开。unwind 构建在可捕获边界使用 catch_unwind 并转换为内部错误；abort 构建的 panic 会终止进程，不能宣称可以转换所有 panic。不得在无效内部状态下继续处理请求。
- native 线程保存 JavaVM 但不跨线程复用 JNIEnv；已有 attachment 直接复用，首次通知的 daemon attachment 保留到线程退出，每次回调使用独立局部引用 frame 并清理异常。DM 宿主固定 root 线程可在 session 启动前附着，VM 清理后再解除，仅解除自身拥有的 attachment。不得持有 Core 全局锁进入外语 handler，避免回调重入死锁。
- 动态库在 App 进程存活期间保持装载，不随单个 Engine、isolate 或语言包装对象销毁而卸载，避免悬空回调和 finalizer。各绑定内部检查 ABI 版本与 Core 实例标识，确保复用相同实例，不把此检查暴露到业务 API。

### 13.2 iOS/macOS 动态库与符号保留

- iOS 将 Rust Mach-O 动态库封装成动态 framework，并通过 XCFramework 交付真机与模拟器等独立 slice；XCFramework 是分发容器，其内部必须是动态 framework，不能改成静态 Core。macOS 使用动态 framework 或 dylib，统一由包集成层定位并装载。
- framework/dylib 随 App 一起打包并按平台要求签名；通过正常依赖、embed 配置和正确的 install name/rpath 装载。iOS 不下载运行时代码，也不依赖运行时从任意路径发现库。
- 显式维护 C ABI 导出清单，覆盖 Dart FFI 使用的入口、Swift 绑定入口、回调与 finalizer 函数，以及 ABI/实例检查入口。Mach-O 清单按工具链要求使用带前导下划线的符号；Dart lookup 使用实际 C 函数名。
- 通过 exported symbols 配置和必要的链接保留规则保证函数在 LTO、dead stripping 和 release strip 后仍可动态查找。动态查找引用不一定被静态链接分析识别；不能只验证 debug 构建。
- 宿主/插件通过显式依赖确保动态库实际装载，不能只保留一个无人装载的 framework 文件。Apple App 默认使用 `DynamicLibrary.process()`，构建保留 Core 导出符号，并在 iOS/macOS App 中验收进程查找、后台 isolate 和 RPC。Android 内部使用固定库名 `libflex_runtime.so`；独立 CLI 可显式指定 libraryPath。
- Swift 与 Dart 复用同一个动态镜像，不分别嵌入或加载改名副本。Apple archive、真机 release、模拟器和 macOS 分别检查导出与加载；保留匹配版本的 dSYM 供诊断。

### 13.3 Android 动态库与 JNI_OnLoad

- 统一交付 `libflex_runtime.so`，按支持的 Android ABI 打包进同一 AAR/插件产物，并验证最低 API 和目标设备的页大小/对齐兼容性。
- Kotlin 包装入口使用 `System.loadLibrary("flex_runtime")`，在加载完成前不允许使用 JNI 方法。Dart 绑定由内部启动层接入已经装载的同一 `.so`，不自行加载改名或复制的 Core。
- Rust 动态库导出 `JNI_OnLoad`。在其中获取当前 JNIEnv、解析已知桥接类，并使用 `RegisterNatives` 注册 Kotlin/Java `external/native` 方法，保存 JavaVM；成功返回支持的 JNI 版本，任一步骤失败返回 JNI_ERR，不留部分可用的桥接层。
- `JNI_OnLoad` 只完成 JNI 接入和轻量初始化，不阻塞启动 broker、不等待 isolate、不启动依赖 App 启动配置的业务流程；完整 runtime 初始化由后续内部初始化入口执行。
- JNI 方法可以动态注册，不必逐个导出 `Java_package_Class_method` 名称。桥接类及 native 方法名/签名须配套 R8/ProGuard keep 规则，使用 consumer rules 随库分发，验证混淆后的 release 包。
- `RegisterNatives` 只建立 JVM 方法与函数地址的映射，不会把 C ABI 符号注册到 Dart 或 ELF 动态符号表。另用 ELF version script/导出清单保留 `JNI_OnLoad` 和全部 FFI/回调/finalizer 所需 `flex_*` 符号，其他内部符号尽量隐藏。
- 如果 Dart 先单独 dlopen `.so`，Android 不会因此自动执行 JNI_OnLoad。启动层必须先确保 JVM 加载/注册已完成，才开放 Kotlin 相关能力；不得依赖 dlopen 的副作用完成 JNI 注册。纯原生测试和无 Kotlin 场景可使用独立内部初始化路径。
- 保留匹配 build 的未剥离调试符号供诊断；发布包可以 strip 调试信息，但不得移除约定的动态导出。JNI 注册失败、ABI 不匹配或发现第二 Core 实例时，初始化明确失败。

### 13.4 产物验收

1. Rust 单元测试之外，在实际 release 构建中验证 C ABI lookup、JNI 动态注册及 Swift 调用。
2. Apple 使用 nm/导出检查和 otool 检查符号、依赖、install name/rpath；Android 使用 llvm-readelf/llvm-nm 检查动态导出和 ELF 布局。
3. LTO、dead stripping、release strip、R8 启用后运行端到端调用、异步回调和 finalizer 测试。
4. 验证三语言/多 Engine 观测到同一个 Core 实例，装载顺序变化不创建重复 runtime，Engine 退出不卸载仍在使用的镜像。
5. 锁定 Rust 工具链、上游 FlexBuffers crate/commit 和 ABI 头文件版本，CI 校验导出清单一致性；内部运行时标识仍只供诊断使用。

## 14. 实施顺序与验证

### 14.1 实施计划与当前状态

阶段、依赖、任务状态和验收条件统一维护在[完整实现计划](implementation-plan.md)。当前 P0～P9 已完成，本地 SDK 已交付；[实现计划](implementation-plan.md) 简记验收结果与限制。三平台仅支持 arm64，iOS 包含设备和模拟器；发布及交付要求见[发布说明](release.md)。

推进顺序为：注册中心平台接入与最小动态库/ABI → FlexBuffers 数据核心 → 三语言数据 API 与 Map 优化 → 同进程 RPC → 跨进程 Inline RPC → 共享存储 → 性能、一致性与发布验收。Debug 资源 ID、关系、预算和故障测试贯穿各阶段。

### 14.2 正确性检查

- 三种语言使用同一数据样例和错误语义；包括 ASCII/Unicode/emoji/空 key/前缀/未命中。
- 缺失、null、数值边界、重复 key、非法输入、嵌套深度和长度溢出。
- 本地和 socket 后端运行同一组 RPC 契约测试。
- 参数/结果中子视图长期存活，根对象不可达、请求完成和断连后仍能读取。
- 抢先完成、重复完成、取消与完成竞争、迟到响应、Endpoint 撤销与编号复用。
- 服务进程退出、主动断连但继续读映射、broker 单独退出、共享句柄接收失败。
- 慢消费者、队列满、持续分配与 GC 延迟、正常关闭和超时关闭。
- Debug 查询不保活资源，部分快照与观测缺失可识别。
- lookup 后服务立即撤销、旧绑定代次不匹配、断连已知/未知两种情况，以及 call 快速报告原因且不等待重连。
- Android 长沙箱路径、abstract 名称长度、pathname 字节边界、相对 cwd 不同、活动/陈旧 socket、两个域使用相同逻辑名称。
- 三语言绑定指向同一个 Core 实例，多 Engine 初始化不产生重复 runtime；iOS 构建不启用跨进程功能。
- 服务发现和错误均不返回可调用方法清单，普通 RPC API 不暴露内部请求/会话标识。
- Rust cdylib 在三个平台的 release 产物通过第 13.4 节检查，Apple 保留动态查找符号，Android JNI_OnLoad 注册在 R8 后仍有效。

### 14.3 性能基线

至少比较：MethodChannel 普通集合、Binary Channel + FlexBuffers、本地 FFI + FlexBuffers、socket Inline、socket Shared。

数据场景覆盖小请求、大 Map 局部读取、完整遍历、重复 key 查询、同类型数组和高频双向通知。在真机 release/AOT 下测量端到端延迟分布、吞吐、分配、GC/ARC、线程切换、内存峰值与退役容量。

构建、扩容、发送准备、必要复制、映射、读取和最终语言字符串转换均计入相关成本。区分预创建 FlexKey 和每次临时创建，避免只测理想路径。

## 15. 决策记录与可配置默认值

以下为实现默认值；完整资源输入、逐项注释与超限语义见[配置模板](../config/runtime.example.jsonc)和 [bootstrap](bootstrap-abi.md)。所有资源策略通过初始化的 `resources` 覆盖，固定结构边界另行校验；P9 根据 macOS 实测调整 Shared 阈值，其余预算不构成性能或回收承诺。

### 15.1 决策记录

| ID | 项目 | 当前决定 |
| --- | --- | --- |
| D1 | 首版平台 | Dart 原生、Kotlin/JVM、Swift；iOS 只支持同进程；Android 优先实现跨进程，macOS 后端单独验证 |
| D2 | runtime 与通信域 | 每进程一份共享 Rust cdylib Core；Apple 保留 C ABI 符号，Android JNI_OnLoad 动态注册 JNI；每个应用运行实例一个默认域，宿主持有 broker |
| D3 | 公共通信 API | `register / lookup / FlexConnection.call`；注册和查询异步，Dart call 返回 FutureOr |
| D4 | 数据模型 | RPC 参数/结果均为 FlexMap；严格 getter；Map 重复 key 报错；不提供 Dynamic Value |
| D5 | 并发 | native 允许并发进入，不强制串行或切线程；native→Dart 始终异步 |
| D6 | 发现与存活 | lookup 不保证后续可用；call 对已知失效快速报错，不等待恢复、重连或重新绑定 |
| D7 | 恢复 | broker 失败不终止现有直连；新注册/发现失败；旧 Connection 不透明重绑定 |
| D8 | 格式 | 保持 FlexBuffers 兼容的受支持类型子集，暂不修改 key 索引格式 |
| D9 | 协议暴露 | 只发现 Endpoint，不发现方法列表；sessionId/requestId 等留在内部，Debug 可受控关联 |
| D10 | 注册中心命名 | 固定逻辑名 `flex.registry`；平台生成域内短地址；iOS 映射进程内注册表 |
| D11 | 信任范围 | 同一应用合作进程，不默认开放跨应用或互不信任的共享内存 |
| D12 | 对外名称 | Flex；统一包名与 ABI 前缀 |

### 15.2 默认值与边界

| 参数 | 默认值 | 说明 |
| --- | --- | --- |
| 注册/查询与链路准备期限 | 5 秒 | 已知缺失或不可用立即失败，不刻意等满期限 |
| 注册中心启动就绪等待 | 5 秒 | 就绪确认后发布；失败回滚等待使用关闭预算 |
| RPC 期限 | 无期限 | 单次调用可设置，最多 24 小时；不强制中断同步 native handler |
| Debug 查询期限 | 250 ms | 最大 1000 ms，超时返回部分结果与缺失来源 |
| 正常关闭等待期限 | 5 秒 | 超过后结束会话，不承诺对端业务停止执行 |
| 自动业务重试/自动重新绑定 | 关闭 | 不通过配置静默改变副作用语义；未来须显式 API |
| Inline 载荷阈值 | 64 KiB | P9 macOS AOT 实测调优；宿主可覆盖 |
| 单次请求/响应最大数据量 | 16 MiB | 发送前与接收前检查；大数据分块/流式能力未来另行设计 |
| 控制帧边界 | 按 kind 校验 | Debug 响应最多 12000 字节；metadata 最多 1024；详见 RPC |
| 每条传输连接待完成请求数 | 1,024 | 入站与出站合计记账，超限立即报 ResourceExhausted |
| 每条连接普通发送队列 | 64 帧 / 32 MiB | 包括内联帧和描述元数据；共享区实际容量另计 |
| 每进程 runtime 存储预算 | 128 MiB | 统计活跃/构建/空闲/退役等占用，超限拒绝新分配；不是整个 App RSS 上限 |
| 每会话共享存储预算 | 32 MiB | 与进程预算共同限制，超限不复用仍被持有的区域 |
| 每进程空闲池保留上限 | 16 MiB | 控制缓存增长，不承诺何时归还 OS |
| 每链路控制通路保留容量 | 64 帧；Debug 另 8 帧 | 为取消、归还持有和错误保留，避免被数据队列挤满 |
| 最大数据嵌套深度 | 64 | 构建与输入验证一致 |
| 单个集合元素数量上限 | 1,000,000 | 同时受总字节与遍历预算限制 |
| 单次消息校验/访问遍历预算 | 64 MiB | 限制异常放大访问，具体适配上游能力 |
| 每链路导出 / 未消费 Offer | 4096 / 64 | 同时受句柄、映射及字节预算限制 |
| Debug 近期事件容量 | 每进程 128 条 | 每页最多 8 条，记录丢弃数量；默认不采集正文/堆栈 |
| 远端 RPC 执行 | 每链路 reader/writer；4 个业务 worker | 派发队列最多 64 项，native 业务自行切 UI/串行线程 |

配置只调整容量、期限和观测深度，不允许启用 iOS 跨进程、不改变 Map 重复 key 策略或数据有效性等公共语义。不同配置可能导致请求在运行期收到明确的资源/期限错误。

启动配置跨语言通过同一 Core 汇合，先初始化的宿主配置作为进程级配置；后续绑定重复初始化幂等，配置冲突应明确报错，不让多个语言分别覆盖。同一存储被多个内部视图持有时，不重复按视图数量记容量；共享映射与物理内存的实际使用另由 Debug 指标区分。

### 15.3 已收敛的实现

ABI、各平台 socket/句柄/共享存储、Kotlin/Swift handler 包装和三语言数据查询已完成。使用及限制分别见 bootstrap、RPC 与数据 API；只保留当前设计及接口一致性测试，不维护历史兼容基线。

## 16. 参考资料

- [FlexBuffers 格式与使用说明](https://flatbuffers.dev/flexbuffers/)
- [FlexBuffers C++ 实现](https://github.com/google/flatbuffers/blob/master/include/flatbuffers/flexbuffers.h)
- [FlexBuffers Rust 实现](https://github.com/google/flatbuffers/tree/master/rust/flexbuffers)
- [FlexBuffers Dart 访问实现](https://github.com/google/flatbuffers/blob/master/dart/lib/src/reference.dart)
- [FlexBuffers Java 实现](https://github.com/google/flatbuffers/blob/master/java/src/main/java/com/google/flatbuffers/FlexBuffers.java)
- [Swift UTF-8 String 说明](https://www.swift.org/blog/utf8-string/)
- [Dart NativeCallable.listener](https://api.dart.dev/dart-ffi/NativeCallable/NativeCallable.listener.html)

实施时应锁定上游 commit 与发布版本，保留对应许可证和修改记录。以上上游主分支链接用于定位资料，不是构建依赖锁定。

流式 RPC 使用 `registerStream` 与 `openStream`，输入单个 Map、输出 Map 广播流；普通 RPC 统一 `registerCall`，不保留旧别名。首次订阅启动、显式 close、异步 output 作用域及语言标准流差异见 [RPC API](rpc-api.md#单向流式-rpc)，传输和资源规则见 [RPC wire](rpc-wire.md#流会话)。
